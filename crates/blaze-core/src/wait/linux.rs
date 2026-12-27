//! Linux's waits: `io_uring_enter` for the io_uring driver, and a sleep on the thread's wait
//! ring (`wait/ring.rs`) or, on the direct driver, `clock_nanosleep` (`wait/direct.rs`).

use std::{io, time::Duration};
use super::{Clock, Deadline, WaitError};

/// The size of the kernel's sigset (distinct from libc's larger userspace sigset_t).
pub(super) const KERNEL_SIGSET: usize = 8;

const fn bit(signal: core::ffi::c_int) -> u64 {
    1 << (signal - 1)
}

/// The mask an io_uring wait runs under: every asynchronous signal blocked but the stop
/// signals (SIGINT, SIGTERM, SIGHUP, SIGQUIT), so a signal meant for the process goes to a
/// thread that does not block it and only a stop interrupts the driver's wait; the
/// synchronous fault signals are never blocked, as a fault while blocked kills the process.
/// SIGKILL and SIGSTOP the kernel never blocks.
pub(super) const WAITING_MASK: u64 = !(bit(libc::SIGINT)
    | bit(libc::SIGTERM)
    | bit(libc::SIGHUP)
    | bit(libc::SIGQUIT)
    | bit(libc::SIGSEGV)
    | bit(libc::SIGBUS)
    | bit(libc::SIGILL)
    | bit(libc::SIGFPE)
    | bit(libc::SIGTRAP)
    | bit(libc::SIGSYS));


/// Sleeps until `deadline` on `clock`: a ring timeout (`IORING_OP_TIMEOUT` to an absolute
/// `CLOCK_MONOTONIC` time) on this thread's wait ring, its deadline in the ring's registered
/// wait region, so a signal that ends the wait early waits again for only what is left; on the
/// direct driver, `clock_nanosleep` to an absolute time recomputed the same way.
pub fn sleep_until(
    what: &'static str,
    deadline: Deadline,
    clock: &impl Clock,
) -> Result<(), WaitError> {
    match super::choice::chosen() {
        super::Waits::Ring => super::ring::sleep_until(what, deadline, clock),
        super::Waits::Direct => super::direct::sleep_until(what, deadline, clock),
    }
}

#[cfg(test)]
mod tests {
    use super::{WAITING_MASK, bit};

    /// The mask the io_uring wait runs under lets the stop and fault signals through and
    /// blocks the profile sampler's real-time signals and SIGCHLD.
    #[test]
    fn the_waiting_mask_blocks_all_but_stop_and_fault_signals() {
        for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT, libc::SIGSEGV] {
            assert_eq!(WAITING_MASK & bit(signal), 0, "signal {signal} is blocked");
        }
        let realtime = [libc::SIGRTMIN(), libc::SIGRTMIN() + 6];
        for signal in realtime.into_iter().chain([libc::SIGCHLD, libc::SIGPROF]) {
            assert_ne!(WAITING_MASK & bit(signal), 0, "signal {signal} is not blocked");
        }
    }
}
