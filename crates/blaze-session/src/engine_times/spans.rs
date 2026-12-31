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
pub(crate) struct SpanTimes {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    entered: HashMap<Id, Instant>,
    completed: Vec<(&'static str, Instant, Instant)>,
    coordinator: Vec<(super::Coordinator, Instant, Instant)>,
}

impl SpanTimes {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Install once around one drive; nested spans are measured on the coordinator thread.
    pub(crate) fn dispatch(&self) -> Dispatch {
        Dispatch::new(Registry::default().with(self.clone()))
    }

    /// Remove the last completed phase/merge/put span, measured against the drive's clock.
    pub(crate) fn take(&self, name: &'static str, clock: &Instant) -> Option<(u64, u64)> {
        let mut state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        let at = state.completed.iter().rposition(|entry| entry.0 == name)?;
        let (_, begin, end) = state.completed.swap_remove(at);
        Some((
            super::ns(begin.saturating_duration_since(*clock)),
            super::ns(end.saturating_duration_since(*clock)),
        ))
    }

    pub(super) fn coordinator(
        &self,
        clock: &Instant,
    ) -> Vec<(super::Coordinator, super::Interval)> {
        let state = self.state.lock().unwrap_or_else(|poison| poison.into_inner());
        state
            .coordinator
            .iter()
            .map(|&(what, begin, end)| {
                (
                    what,
                    super::Interval {
                        start: super::ns(begin.saturating_duration_since(*clock)),
                        end: super::ns(end.saturating_duration_since(*clock)),
                    },
                )
            })
            .collect()
    }

    /// Write the existing phase and task summaries with span-derived phase durations.
    pub(crate) fn write(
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

pub(super) fn write_phases(
    times: &[super::PhaseTime],
    label: &super::Label<'_>,
    text: &mut impl core::fmt::Write,
) -> core::fmt::Result {
    writeln!(
        text,
        "engine phase times (stage, wave: wall ms, task ms summed, merge ms, put ms, tasks timed; task ms / wall ms)"
    )?;
    for one in times {
        writeln!(
            text,
            "  {:?} {:>4}: {:>10.1} {:>10.1} {:>8.1} {:>8.1} {:>7}; {:.1}",
            one.phase.stage,
            one.phase.wave,
            super::ms(one.wall),
            super::ms(one.cpu),
            super::ms(one.merge),
            super::ms(one.put),
            one.timed,
            if one.wall == 0 {
                0.0
            } else {
                blaze_cli_store_ops::util::metric(one.cpu)
                    / blaze_cli_store_ops::util::metric(one.wall)
            }
        )?;
        for (name, ns) in one.slowest.iter().flatten() {
            write!(text, "        {:>10.1} ms ", super::ms(*ns))?;
            super::shown(text, label, *name)?;
            writeln!(text)?;
        }
        if let Some(account) = &one.account {
            let stage = one.phase.stage;
            write!(
                text,
                "        wall {:.1} ms = its tasks {:.1} + other {stage:?} tasks {:.1} + {:?} tasks {:.1}",
                super::ms(account.sum()),
                super::ms(account.own),
                super::ms(account.same),
                super::other_of(stage),
                super::ms(account.other)
            )?;
            super::named_rows(text, label, &account.waits)?;
            write!(text, " + coordinator {:.1}", super::ms(account.coordinated()))?;
            super::coordinator_parts(text, account)?;
            write!(text, " + unaccounted {:.1}", super::ms(account.unaccounted))?;
            if let Some((name, ns)) = one.queued_most.filter(|_| one.queued > 0) {
                write!(
                    text,
                    "; its tasks queued for a worker {:.1} ms in all, the most `",
                    super::ms(one.queued)
                )?;
                super::shown(text, label, name)?;
                write!(text, "` {:.1} ms", super::ms(ns))?;
            }
            writeln!(text)?;
        }
    }
    Ok(())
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
                let end = Instant::now();
                let name = span.metadata().name();
                let kind = match name {
                    "planning" => Some(super::Coordinator::Planning),
                    "filing" => Some(super::Coordinator::Filing),
                    "phase" => Some(super::Coordinator::Phase),
                    "merge" => Some(super::Coordinator::Merge),
                    "put" => Some(super::Coordinator::Put),
                    "ready_phase" | "compile_walk" => None,
                    _ => None,
                };
                if let Some(kind) = kind {
                    state.coordinator.push((kind, start, end));
                }
                state.completed.push((name, start, end));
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

    #[test]
    fn coordinator_accounts_follow_spans_after_phase_times_are_taken() {
        let clock = Instant::now();
        let times = SpanTimes::new();
        let dispatch = times.dispatch();
        let _subscriber = tracing::dispatcher::set_default(&dispatch);
        for name in ["planning", "filing", "merge", "put"] {
            let span = match name {
                "planning" => tracing::info_span!(target: "blaze::phase", "planning"),
                "filing" => tracing::info_span!(target: "blaze::phase", "filing"),
                "merge" => tracing::info_span!(target: "blaze::phase", "merge"),
                _ => tracing::info_span!(target: "blaze::phase", "put"),
            };
            let _entered = span.enter();
        }
        for name in ["planning", "filing", "merge", "put"] {
            assert!(times.take(name, &clock).is_some());
        }
        let kinds: Vec<_> = times.coordinator(&clock).into_iter().map(|row| row.0).collect();
        assert_eq!(
            kinds,
            [
                super::super::Coordinator::Planning,
                super::super::Coordinator::Filing,
                super::super::Coordinator::Merge,
                super::super::Coordinator::Put
            ]
        );
    }
}
