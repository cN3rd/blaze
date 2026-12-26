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

/// How long ago this process began: `starttime`, field 22 of `/proc/self/stat`, is clock ticks
/// (`sysconf(_SC_CLK_TCK)`, 100 on every kernel blaze runs on, so 10 ms steps) since boot, on
/// `CLOCK_BOOTTIME`, which is read beside it. Linux has no finer public record of an exec's
/// instant; the drivers' `CLOCK_MONOTONIC` differs from `CLOCK_BOOTTIME` only by time
/// suspended, none in the moment between a start and its first stamp.
pub(crate) fn process_age() -> io::Result<Duration> {
    // alloc: once per process, the stat line.
    let line = std::fs::read_to_string("/proc/self/stat")
        .map_err(|error| io::Error::new(error.kind(), format!("/proc/self/stat: {error}")))?;
    // The command name, field 2, is in parentheses and may hold spaces: fields count after
    // its last `)`, the state being field 3.
    let after = line.rsplit_once(')').map(|(_, rest)| rest);
    let ticks = after.and_then(|rest| rest.split_ascii_whitespace().nth(22 - 3)).and_then(|it| it.parse::<u64>().ok());
    let Some(ticks) = ticks else {
        // alloc: an error.
        return Err(io::Error::other(format!("/proc/self/stat: no starttime in {line:?}")));
    };
    // SAFETY: sysconf reads only the standard clock-ticks selector.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let hz = u64::try_from(hz).ok().filter(|&hz| hz > 0)
        .ok_or_else(|| io::Error::other("sysconf(_SC_CLK_TCK): invalid clock rate"))?;
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Boottime);
    let now = Duration::new(
        u64::try_from(now.tv_sec).map_err(|_| io::Error::other("clock_gettime(CLOCK_BOOTTIME): negative seconds"))?,
        u32::try_from(now.tv_nsec).ok().filter(|&ns| ns < 1_000_000_000)
            .ok_or_else(|| io::Error::other("clock_gettime(CLOCK_BOOTTIME): invalid nanoseconds"))?,
    );
    // Aux validates that hz is nonzero. Scale only the fractional second, in wide arithmetic.
    let nanos = u128::from(ticks % hz) * 1_000_000_000 / u128::from(hz);
    let nanos = u32::try_from(nanos).map_err(|_| io::Error::other("/proc/self/stat: invalid starttime fraction"))?;
    let began = Duration::new(ticks / hz, nanos);
    now.checked_sub(began).ok_or_else(|| {
        // alloc: an error.
        io::Error::other(format!("/proc/self/stat: the process began at {began:?} after boot, after now ({now:?})"))
    })
}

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
