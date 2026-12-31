//! Coordinator phase spans; task counters stay in `Times` rather than tracing each task.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tracing::{Dispatch, Id, Metadata, Subscriber, subscriber::Interest};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

#[derive(Clone, Default)]
pub struct SpanTimes {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    entered: HashMap<Id, Instant>,
    completed: Vec<(&'static str, Instant, Instant)>,
}

impl SpanTimes {
    pub fn new() -> Self {
        Self::default()
    }

    /// Install once around one drive; nested spans are measured on the coordinator thread.
    pub fn dispatch(&self) -> Dispatch {
        Dispatch::new(Registry::default().with(self.clone()))
    }

    /// Remove the last completed phase/merge/put span, measured against the drive's clock.
    pub fn take(&self, name: &'static str, clock: &Instant) -> Option<(u64, u64)> {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let at = state.completed.iter().rposition(|entry| entry.0 == name)?;
        let (_, begin, end) = state.completed.swap_remove(at);
        Some((
            super::ns(begin.saturating_duration_since(*clock)),
            super::ns(end.saturating_duration_since(*clock)),
        ))
    }

    /// Write the existing phase and task summaries with span-derived phase durations.
    pub fn write(
        &self,
        phases: &[super::PhaseTime],
        accounts: &super::Accounts,
        workers: NonZeroU32,
        label: &super::Label<'_>,
        out: &mut impl core::fmt::Write,
    ) -> core::fmt::Result {
        super::write(phases, accounts, workers, label, out)
    }
}

impl<S: Subscriber + for<'lookup> LookupSpan<'lookup>> Layer<S> for SpanTimes {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if metadata.target() == "blaze::phase" { Interest::always() } else { Interest::never() }
    }

    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        if ctx.span(id).is_some_and(|span| span.metadata().target() == "blaze::phase") {
            let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
            state.entered.insert(id.clone(), Instant::now());
        }
    }

    fn on_exit(&self, id: &Id, ctx: Context<'_, S>) {
        if let Some(span) = ctx.span(id).filter(|span| span.metadata().target() == "blaze::phase") {
            let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some(start) = state.entered.remove(id) {
                state.completed.push((span.metadata().name(), start, Instant::now()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_phase_spans_are_timed_independently() {
        let clock = Instant::now();
        let times = SpanTimes::new();
        let dispatch = times.dispatch();
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        let outer = tracing::info_span!(target: "blaze::phase", "phase");
        let _outer = outer.enter();
        {
            let inner = tracing::info_span!(target: "blaze::phase", "merge");
            let _inner = inner.enter();
        }
        assert!(times.take("merge", &clock).is_some());
        assert!(times.take("phase", &clock).is_none());
        drop(_outer);
        assert!(times.take("phase", &clock).is_some());
    }
}
