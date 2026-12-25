//! JIT progress notifications, without a terminal-owning PTY.

use core::time::Duration;

use blaze_sys::Fd;
use bstd::Deadline;

use crate::status::JitTier;

pub trait JitDock {
    fn wants_labels(&self) -> bool;
    fn handles_jit_ui(&self) -> bool;
    fn set_total_workers(&mut self, total: u16);
    fn begin_worker(&mut self, worker_id: u16, tier: JitTier, symbol: &str, now_ms: u64);
    fn end_worker(&mut self, worker_id: u16, tier: JitTier, compiled: bool, now_ms: u64);
    fn record_symbol(&mut self, tier: JitTier, now_ms: u64);
    fn pty_master_fd(&self) -> Option<Fd>;
    fn next_deadline(&self, origin: Duration) -> Deadline;
    fn pump(&mut self, now_ms: u64, winch: bool);
    fn finish(&mut self);
}

/// Child streams are inherited directly; the old terminal-owning split pane is gone.
pub struct NoopJitDock;

impl JitDock for NoopJitDock {
    fn wants_labels(&self) -> bool {
        false
    }
    fn handles_jit_ui(&self) -> bool {
        false
    }
    fn set_total_workers(&mut self, _total: u16) {}
    fn begin_worker(&mut self, _worker_id: u16, _tier: JitTier, _symbol: &str, _now_ms: u64) {}
    fn end_worker(&mut self, _worker_id: u16, _tier: JitTier, _compiled: bool, _now_ms: u64) {}
    fn record_symbol(&mut self, _tier: JitTier, _now_ms: u64) {}
    fn pty_master_fd(&self) -> Option<Fd> {
        None
    }
    fn next_deadline(&self, _origin: Duration) -> Deadline {
        Deadline::NEVER
    }
    fn pump(&mut self, _now_ms: u64, _winch: bool) {}
    fn finish(&mut self) {}
}
