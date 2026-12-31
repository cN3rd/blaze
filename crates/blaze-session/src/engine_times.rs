//! Phase summary for the engine profile. Detailed task timing belongs in `BLAZE_TRACE`.

use blaze_drive::Name;
use blaze_engine::Phase;

mod spans;
pub(crate) use spans::{SpanTimes, install_trace};

pub(crate) fn ns(d: core::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Default)]
pub(crate) struct Times {
    cpu: u64,
    timed: u32,
}

impl Times {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn push(&mut self, _: Name, ns: u64) {
        self.cpu = self.cpu.saturating_add(ns);
        self.timed = self.timed.saturating_add(1);
    }

    pub(crate) fn interval(&mut self, name: Name, start: u64, end: u64) {
        self.push(name, end.saturating_sub(start));
    }

    pub(crate) fn fold(
        &mut self,
        phase: Phase,
        begin: u64,
        end: u64,
        merge: u64,
        put: u64,
    ) -> PhaseTime {
        let row = PhaseTime {
            phase,
            wall: end.saturating_sub(begin),
            cpu: self.cpu,
            merge,
            put,
            timed: self.timed,
        };
        *self = Self::default();
        row
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PhaseTime {
    pub(crate) phase: Phase,
    pub(crate) wall: u64,
    pub(crate) cpu: u64,
    pub(crate) merge: u64,
    pub(crate) put: u64,
    pub(crate) timed: u32,
}
