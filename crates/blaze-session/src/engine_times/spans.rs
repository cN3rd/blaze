//! Coordinator phase spans used for the phase summary.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use tracing::{Dispatch, Id, Metadata, Subscriber, subscriber::Interest};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

#[derive(Clone, Default)]
pub(crate) struct SpanTimes {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    entered: HashMap<Id, Instant>,
    completed: Vec<(&'static str, Instant, Instant)>,
}

static TRACE_SPANS: OnceLock<SpanTimes> = OnceLock::new();

pub(crate) fn install_trace(file: std::fs::File) -> Result<tracing_chrome::FlushGuard, String> {
    let spans = SpanTimes::default();
    let (layer, guard) =
        tracing_chrome::ChromeLayerBuilder::new().include_args(true).writer(file).build();
    tracing::subscriber::set_global_default(Registry::default().with(spans.clone()).with(layer))
        .map_err(|error| format!("could not install trace subscriber: {error}"))?;
    let _ = TRACE_SPANS.set(spans);
    tracing::callsite::rebuild_interest_cache();
    Ok(guard)
}

impl SpanTimes {
    pub(crate) fn new() -> Self {
        TRACE_SPANS.get().cloned().unwrap_or_default()
    }

    pub(crate) fn dispatch(&self) -> Dispatch {
        if TRACE_SPANS.get().is_some() {
            tracing::dispatcher::get_default(Clone::clone)
        } else {
            Dispatch::new(Registry::default().with(self.clone()))
        }
    }

    pub(crate) fn take(&self, name: &'static str, clock: &Instant) -> Option<(u64, u64)> {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let at = state.completed.iter().rposition(|entry| entry.0 == name)?;
        let (_, begin, end) = state.completed.swap_remove(at);
        Some((
            super::ns(begin.saturating_duration_since(*clock)),
            super::ns(end.saturating_duration_since(*clock)),
        ))
    }

    pub(crate) fn write(
        &self,
        phases: &[super::PhaseTime],
        out: &mut impl core::fmt::Write,
    ) -> core::fmt::Result {
        writeln!(
            out,
            "engine phase times (stage, wave: wall ms, task ms summed, merge ms, put ms, tasks timed)"
        )?;
        for one in phases {
            writeln!(
                out,
                "  {:?} {:>4}: {:>10.1} {:>10.1} {:>8.1} {:>8.1} {:>7}",
                one.phase.stage,
                one.phase.wave,
                one.wall as f64 / 1e6,
                one.cpu as f64 / 1e6,
                one.merge as f64 / 1e6,
                one.put as f64 / 1e6,
                one.timed,
            )?;
        }
        Ok(())
    }
}

impl<S: Subscriber + for<'lookup> LookupSpan<'lookup>> Layer<S> for SpanTimes {
    fn register_callsite(&self, metadata: &'static Metadata<'static>) -> Interest {
        if metadata.target() == "blaze::phase" || TRACE_SPANS.get().is_some() {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn on_enter(&self, id: &Id, ctx: Context<'_, S>) {
        if ctx.span(id).is_some_and(|span| span.metadata().target() == "blaze::phase") {
            self.state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .entered
                .insert(id.clone(), Instant::now());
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
