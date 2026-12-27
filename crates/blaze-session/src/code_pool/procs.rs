//! Unified worker-to-coordinator proc-macro runner relay (`ProcsByNeed`), replacing the three
//! duplicated channel relays across `build/walk.rs`, `own_process.rs`, and `test_drive.rs`
//! (Rules 3, 18, 30, 75).
//!
//! Each worker asks the coordinator thread at most once per epoch (memoized in a [`OnceCell`])
//! over bounded channels with explicit deadlines and named spans. Closing the relay unblocks
//! every waiting worker immediately so early exits or panics never deadlock.

use core::cell::OnceCell;
use core::fmt::{self, Write as _};
use core::num::NonZeroUsize;
use core::time::Duration;

use std::sync::Arc;
use blaze_own::SharedAlloc;
use blaze_own::String;
use std::vec::Vec;
use blaze_mem::Frame;
use blaze_core::linked::channel::WakePipe;
use std::time::Instant;

use super::channel::SendError;

use super::{PoolQueue, pool_queue};
use crate::job_texts::{MadeProcs, Procs, ProcsByNeed};
use crate::proc_runner::ProcRunner;

/// Maximum worker slots supported by [`WorkerProcsRelay`] (bounded per Rule 18).
pub(crate) const MAX_RELAY_SLOTS: usize = 512;

/// Default bounded wait for a worker awaiting the coordinator's proc-macro runner (Rule 18).
pub(crate) const PROCS_WAIT: Duration = Duration::from_secs(60);

/// Default bounded wait for the coordinator handing a proc-macro runner reply to a worker (Rule 18).
pub(crate) const PROCS_HAND_WAIT: Duration = Duration::from_secs(5);

/// `'static` answer transmitted from coordinator to worker over [`WorkerProcsRelay`].
pub(crate) type ProcsAnswer = Result<&'static ProcRunner<'static>, String<SharedAlloc<'static>>>;

#[derive(Clone, Copy)]
pub(crate) struct PoolClock(Instant);

impl PoolClock {
    pub(crate) fn new() -> Self { Self(Instant::now()) }

    #[inline]
    pub(crate) fn since_start(self) -> Duration {
        self.0.elapsed()
    }

    #[inline]
    pub(crate) fn deadline_after(self, wait: Duration) -> Instant {
        Instant::now() + wait
    }

    #[inline]
    pub(crate) fn now_ns(self) -> u64 {
        u64::try_from(self.since_start().as_nanos()).unwrap_or(u64::MAX)
    }
}

/// How the command's proc-macro runner is exposed to worker threads:
/// - `None`: no proc-macro runner configured.
/// - `Made`: pre-built `Sync` runner handed directly to every worker without coordinator round-trips.
/// - `ByNeed`: lazily built on the coordinator thread on the first worker ask via
///   [`WorkerProcsRelay`].
#[derive(Clone, Copy)]
pub(crate) enum ProcsSide<'p> {
    None,
    Made(&'p ProcRunner<'p>),
    ByNeed,
}

impl<'p> ProcsSide<'p> {
    #[inline]
    pub(crate) fn of(procs: Procs<'p>) -> Self {
        match procs {
            Procs::None => ProcsSide::None,
            Procs::Made(made) => ProcsSide::Made(made),
            Procs::ByNeed(_) => ProcsSide::ByNeed,
        }
    }
}

/// Typed coordinator-side failure while answering a worker's proc-macro runner ask (Rule 3, 19).
#[derive(Debug)]
pub(crate) struct ProcsRelayError {
    pub(crate) worker: usize,
    pub(crate) why: &'static str,
}

impl fmt::Display for ProcsRelayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "code_pool proc-macro runner relay for worker {}: {}",
            self.worker, self.why
        )
    }
}

impl core::error::Error for ProcsRelayError {}

fn shared_fmt(args: fmt::Arguments<'_>, alloc: SharedAlloc<'static>) -> String<SharedAlloc<'static>> {
    let mut s = String::new_in(alloc);
    let _ = write!(s, "{args}");
    s
}

/// Bounded, lifetime-free channel relay bridging `ProcsByNeed` asks from any pool worker thread
/// (walk, Tier-0 JIT, Tier-1 opt, or multi-suite test) onto the coordinator thread.
pub(crate) struct WorkerProcsRelay {
    asked: PoolQueue<usize>,
    answers: Vec<PoolQueue<ProcsAnswer>, SharedAlloc<'static>>,
    wake: Option<Arc<WakePipe, SharedAlloc<'static>>>,
    shared: SharedAlloc<'static>,
}

impl WorkerProcsRelay {
    /// Allocates relay channels for `worker_slots` workers (clamped to `1..=MAX_RELAY_SLOTS`).
    pub(crate) fn new(worker_slots: usize, shared: SharedAlloc<'static>) -> Self {
        Self::with_wake(worker_slots, None, shared)
    }

    /// Allocates relay channels with an optional coalesced [`WakePipe`] notified whenever a worker
    /// enqueues a proc-macro runner ask so the coordinator wakes immediately from `poll()`.
    pub(crate) fn with_wake(
        worker_slots: usize,
        wake: Option<Arc<WakePipe, SharedAlloc<'static>>>,
        shared: SharedAlloc<'static>,
    ) -> Self {
        let cap = worker_slots.clamp(1, MAX_RELAY_SLOTS);
        let cap_nz = NonZeroUsize::new(cap).unwrap_or(NonZeroUsize::MIN);
        let asked = pool_queue("blaze code_pool: worker procs asks", cap_nz, shared);
        let mut answers = Vec::with_capacity_in(cap, shared);
        for _ in 0..cap {
            answers.push(pool_queue(
                "blaze code_pool: worker procs answer",
                NonZeroUsize::MIN,
                shared,
            ));
        }
        Self { asked, answers, wake, shared }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn slots(&self) -> usize {
        self.answers.len()
    }

    /// Creates a worker-side memoized [`WorkerProcsClient`] for slot `worker`, copying any
    /// coordinator refusal string into `frame`.
    #[inline]
    pub(crate) fn client<'r, 'f>(
        &'r self,
        worker: usize,
        clock: PoolClock,
        wait: Duration,
        frame: &'f Frame,
    ) -> WorkerProcsClient<'r, 'f> {
        WorkerProcsClient { worker, clock, wait, frame, relay: self, got: OnceCell::new() }
    }

    /// Resolves `side` into the [`Procs`] handle handed to `run_names::names_in` on a worker.
    #[inline]
    pub(crate) fn procs_for<'r, 'f>(
        &'r self,
        side: ProcsSide<'r>,
        client: &'f WorkerProcsClient<'r, 'f>,
    ) -> Procs<'f>
    where
        'r: 'f,
    {
        match side {
            ProcsSide::None => Procs::None,
            ProcsSide::Made(made) => Procs::Made(made),
            ProcsSide::ByNeed => Procs::ByNeed(client),
        }
    }

    /// Non-blockingly drains all pending worker proc-macro runner asks and answers each from
    /// `procs`. Returns the number of asks answered.
    pub(crate) fn poll_coordinator(
        &self,
        clock: PoolClock,
        hand_wait: Duration,
        procs: Procs<'_>,
    ) -> Result<usize, ProcsRelayError> {
        let mut answered = 0usize;
        while let Ok(worker) = self.asked.try_recv() {
            let reply: ProcsAnswer = match procs {
                Procs::ByNeed(maker) => {
                    maker.procs().map_err(|why| shared_fmt(format_args!("{why}"), self.shared))
                }
                Procs::Made(_) => Err(shared_fmt(
                    format_args!(
                        "proc-macro runner already handed directly to workers via ProcsSide::Made (code_pool/procs.rs)"
                    ),
                    self.shared,
                )),
                Procs::None => Err(shared_fmt(
                    format_args!("no proc-macro runner configured for this command (code_pool/procs.rs)"),
                    self.shared,
                )),
            };
            let Some(ch) = self.answers.get(worker) else {
                return Err(ProcsRelayError { worker, why: "answer channel slot out of range" });
            };
            match ch.send(clock.deadline_after(hand_wait), reply) {
                Ok(()) => answered = answered.saturating_add(1),
                Err(SendError::Stopped { value, .. }) => {
                    drop(value);
                    return Err(ProcsRelayError {
                        worker,
                        why: "bounded send timed out before worker read proc-macro reply",
                    });
                }
                Err(SendError::Closed(value)) => {
                    drop(value);
                    return Err(ProcsRelayError {
                        worker,
                        why: "answer channel was closed before reply was sent",
                    });
                }
                Err(SendError::Full { value, .. }) => {
                    drop(value);
                    return Err(ProcsRelayError {
                        worker,
                        why: "answer channel had no room (invariant violation)",
                    });
                }
            }
        }
        Ok(answered)
    }

    #[cfg(test)]
    /// Convenience wrapper for callers that always hold `&dyn ProcsByNeed`.
    #[inline]
    pub(crate) fn poll_coordinator_by_need<'p>(
        &self,
        clock: PoolClock,
        hand_wait: Duration,
        procs: &'p dyn ProcsByNeed<'p>,
    ) -> Result<usize, ProcsRelayError> {
        self.poll_coordinator(clock, hand_wait, Procs::ByNeed(procs))
    }

    /// Closes the request channel and every per-worker answer channel so no worker remains
    /// parked waiting for a reply during shutdown or unwind.
    pub(crate) fn close(&self) {
        self.asked.close();
        for ch in self.answers.iter() {
            ch.close();
        }
    }
}

/// Worker-side [`ProcsByNeed`] client backed by [`WorkerProcsRelay`].
///
/// Memoizes the coordinator's answer in a [`OnceCell`] so each worker epoch asks at most once.
pub(crate) struct WorkerProcsClient<'r, 'f> {
    worker: usize,
    clock: PoolClock,
    wait: Duration,
    frame: &'f Frame,
    relay: &'r WorkerProcsRelay,
    got: OnceCell<MadeProcs<'f>>,
}

impl<'f> ProcsByNeed<'f> for WorkerProcsClient<'_, 'f> {
    fn procs(&self) -> MadeProcs<'f> {
        *self.got.get_or_init(|| {
            let Some(answer_ch) = self.relay.answers.get(self.worker) else {
                return Err(
                    "no proc-macro runner: worker slot has no answer channel (code_pool/procs.rs)",
                );
            };
            if self.relay.asked.send(self.clock.deadline_after(self.wait), self.worker).is_err() {
                return Err(
                    "no proc-macro runner: worker relay channel closed or timed out before request was taken (code_pool/procs.rs)",
                );
            }
            if let Some(wake) = self.relay.wake.as_ref() {
                wake.notify();
            }
            match answer_ch.recv(self.clock.deadline_after(self.wait)) {
                Ok(Ok(runner)) => Ok(runner),
                Ok(Err(why)) => Err(self.frame.alloc_str(why.as_str())),
                Err(_) => Err(
                    "no proc-macro runner: worker relay channel closed or timed out awaiting answer (code_pool/procs.rs)",
                ),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use blaze_own::testing::heap;
    use blaze_mem::Tag;

    use super::{
        Frame, MadeProcs, PROCS_HAND_WAIT, PROCS_WAIT, PoolClock, Procs, ProcsByNeed, ProcsSide,
        WorkerProcsRelay,
    };

    struct CountingFailProcs {
        calls: Cell<usize>,
    }

    impl<'a> ProcsByNeed<'a> for CountingFailProcs {
        fn procs(&self) -> MadeProcs<'a> {
            self.calls.set(self.calls.get().saturating_add(1));
            Err("simulated proc-macro runner refusal")
        }
    }

    #[test]
    fn procs_relay_memoizes_and_propagates_refusal_words() {
        let pool_clock = PoolClock::new();
        let shared = heap().shared();

        let relay = WorkerProcsRelay::new(2, shared);
        assert_eq!(relay.slots(), 2);

        // Pre-enqueue one ask from slot 1, service it on the coordinator, then verify memoization.
        let frame = Frame::new(Tag::Other).expect("frame");
        let client = relay.client(1, pool_clock, PROCS_WAIT, &frame);
        let counting = CountingFailProcs { calls: Cell::new(0) };

        // Queue ask directly and poll coordinator before client reads answer (single-threaded sim).
        relay.asked.try_send(1).expect("enqueue ask");
        let served = relay
            .poll_coordinator_by_need(pool_clock, PROCS_HAND_WAIT, &counting)
            .expect("poll_coordinator");
        assert_eq!(served, 1);
        assert_eq!(counting.calls.get(), 1);

        // First client.procs() sends slot 1 again (buffered in asked of cap 2) and receives the
        // pre-populated refusal from answers[1]; second call hits OnceCell with zero extra asks.
        let first = client.procs();
        let second = client.procs();
        assert_eq!(first.err(), Some("simulated proc-macro runner refusal"));
        assert_eq!(second.err(), Some("simulated proc-macro runner refusal"));

        // Drain the queued ask from first call and verify no second ask was ever enqueued.
        assert_eq!(relay.asked.try_recv().ok(), Some(1));
        assert!(relay.asked.try_recv().is_err());

        relay.close();
    }

    #[test]
    fn procs_side_maps_none_and_by_need() {
        let counting = CountingFailProcs { calls: Cell::new(0) };
        assert!(matches!(ProcsSide::of(Procs::None), ProcsSide::None));
        assert!(matches!(ProcsSide::of(Procs::ByNeed(&counting)), ProcsSide::ByNeed));
    }
}
