//! The waits of a process that runs where io_uring is refused (Linux): the same sans-IO cores
//! as the ring's (`parking::park` over [`Futex`], `reaping::reap` over [`Children`], the retry
//! loop of [`super::until`]) over direct system calls, one per wait:
//!
//! - a park is `futex(FUTEX_WAIT_BITSET | FUTEX_PRIVATE_FLAG)` to an absolute `CLOCK_MONOTONIC`
//!   time, and its wake `futex(FUTEX_WAKE | FUTEX_PRIVATE_FLAG)`;
//! - a child's exit is `waitid(P_PID, WEXITED | WNOHANG | WNOWAIT)` to look, then
//!   `pidfd_open` and `ppoll` of the pidfd to wait with a deadline, then the look again;
//! - a poll of one descriptor is `ppoll`;
//! - a sleep is `clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME)`.
//!
//! Every call is given the time [`super::until`] recomputed from the wait's clock just before
//! it, as the ring's enter is: an absolute time is `CLOCK_MONOTONIC` now plus what is left, and
//! `ppoll`'s relative one is what is left; neither is carried across a retry. `ppoll` runs
//! under the ring's signal mask ([`WAITING_MASK`]); a futex wait and a sleep take no mask, and
//! a signal that ends one (`EINTR`) is a retry.
//!
//! Who uses it: a process blaze's sandbox launched (`blaze-cargo/src/sandbox/linux.rs`), whose
//! seccomp filter answers `io_uring_setup` with `ENOSYS`: blaze as the `rustc` or `rustdoc` a
//! build script runs, and any other blaze tool there. The filter refuses only `io_uring_setup`,
//! two terminal ioctls and another architecture's calls, so each call above is allowed in it;
//! of them a recorded run asks its supervisor about none (`clock_gettime` is asked about for the
//! realtime clocks alone, and this reads `CLOCK_MONOTONIC`). Which driver a process uses is
//! chosen once, in `main` ([`super::choose`]), never by trying the ring.
//!
//! The calls are behind two traits ([`FutexCalls`], [`ChildCalls`]) so the DST in
//! `wait/tests.rs` runs this driver, its absolute times and its reading of each call's error,
//! against the simulated kernel the cores are proven on; [`Kernel`] is the real one.

use rustix::io::Errno;
use core::ffi::{c_int, c_short};
use std::{
    io,
    os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd},
    time::Duration,
};

use super::{
    CallError, Clock, Deadline, Once, WaitError, Waited,
    linux::WAITING_MASK,
    parking::Futex,
    reaping::Children,
    until,
};
use crate::atomic::AtomicU32;

/// `FUTEX_BITSET_MATCH_ANY`: a wake of any bit ends the wait.
const FUTEX_ANY: u32 = u32::MAX;

/// The futex calls of a park.
pub(crate) trait FutexCalls {
    /// `CLOCK_MONOTONIC` now: the clock a futex wait's absolute time is on.
    fn monotonic(&self) -> io::Result<Duration>;

    /// One `FUTEX_WAIT_BITSET` on `word` while it holds `expected`, until `at` on
    /// `CLOCK_MONOTONIC` (no limit for `None`): `Ok` when woken or returned with nothing, the
    /// call's own error otherwise (`EAGAIN`: the word held something else; `EINTR`; `ETIMEDOUT`).
    fn futex_wait(&self, word: &AtomicU32, expected: u32, at: Option<Duration>) -> io::Result<()>;

    /// One `FUTEX_WAKE` of one waiter on `word`.
    fn futex_wake(&self, word: &AtomicU32);

    /// [`Futex::switch`], for the DST's kernel; nothing on the real one.
    fn between(&self) {}
}

/// The child calls of a reap.
pub(crate) trait ChildCalls {
    /// What a reap says of a child.
    type Reaped;
    /// A descriptor of a child that polls readable once the child has exited.
    type Pidfd;

    /// `wait4(WNOHANG)`: as [`Children::reap_now`].
    fn reap_now(&self, pid: i32) -> io::Result<Option<Self::Reaped>>;

    /// `waitid(P_PID, WEXITED | WNOHANG)`, with `WNOWAIT` when `keep`: whether `pid` has exited
    /// (and, without `keep`, was reaped by this call); `ECHILD` for a pid that is no child.
    fn exited_now(&self, pid: i32, keep: bool) -> io::Result<bool>;

    /// `pidfd_open(pid)`.
    fn pidfd(&self, pid: i32) -> io::Result<Self::Pidfd>;

    /// One `ppoll` of `fd` for up to `left` (no limit for `None`): `Ready` once the child has
    /// exited.
    fn poll_exit(&self, fd: &Self::Pidfd, left: Option<Duration>) -> io::Result<Once<()>>;
}

/// The direct driver over the calls `S`: [`Kernel`], or the DST's simulated kernel.
pub(crate) struct Direct<'a, S>(pub(crate) &'a S);

impl<S: FutexCalls> Futex for Direct<'_, S> {
    fn wait<C: Clock>(
        &self,
        what: &'static str,
        word: &AtomicU32,
        expected: u32,
        deadline: Option<Deadline>,
        clock: &C,
    ) -> Result<Waited<()>, WaitError> {
        until(what, clock, deadline, |left| futex_once(self.0, word, expected, left))
    }

    fn wake(&self, word: &AtomicU32) {
        self.0.futex_wake(word);
    }

    fn switch(&self) {
        self.0.between();
    }
}

/// One `FUTEX_WAIT_BITSET` of `calls` on `word` while it holds `expected`, for at most `left`
/// (no limit for `None`): the call of a park and of a lock's word alike.
fn futex_once<S: FutexCalls>(
    calls: &S,
    word: &AtomicU32,
    expected: u32,
    left: Option<Duration>,
) -> io::Result<Once<()>> {
    // The absolute time of this call alone, from what is left now.
    let at = match left {
        Some(left) => Some(calls.monotonic()?.saturating_add(left)),
        None => None,
    };
    match calls.futex_wait(word, expected, at) {
        // Woken, or returned with nothing: the waiter looks at the word again.
        Ok(()) => Ok(Once::Ready(())),
        Err(error) => match error.raw_os_error() {
            // The word no longer held `expected`: a wake came before the wait.
            Some(code) if code == Errno::AGAIN.raw_os_error() => Ok(Once::Ready(())),
            Some(code) if code == Errno::INTR.raw_os_error() => Ok(Once::Interrupted),
            Some(code) if code == Errno::TIMEDOUT.raw_os_error() => Ok(Once::TimedOut),
            Some(_) | None => Err(error),
        },
    }
}

/// The wait of a lock's word ([`super::word_wait`]), on either driver: a direct
/// `FUTEX_WAIT_BITSET`, never the thread's ring, so a lock waited for while the ring is in use
/// (or in a thread that has none) needs no ring; and no row of its own in the wait-for graph
/// (the lock's is the row).
pub(crate) fn word_wait(
    what: &'static str,
    word: &AtomicU32,
    expected: u32,
    deadline: Option<Deadline>,
    clock: &impl Clock,
) -> Result<Waited<()>, WaitError> {
    super::unlisted(what, clock, deadline, |left| futex_once(&Kernel, word, expected, left))
}

/// The wake of a lock's word: one `FUTEX_WAKE | FUTEX_PRIVATE_FLAG` of one waiter, or of every
/// one (`all`).
pub(crate) fn word_wake(word: &AtomicU32, all: bool) {
    let count = match all {
        true => i32::MAX.unsigned_abs(),
        false => 1,
    };
    // A wake of a live aligned word cannot fail; the count woken is not needed.
    #[cfg(test)]
    // SAFETY: the test wrapper's as_ptr borrows its live aligned AtomicU32; every access is atomic.
    let word = unsafe { core::sync::atomic::AtomicU32::from_ptr(word.as_ptr()) };
    _ = futex_wake(word.as_ptr(), count, false);
}

impl<S: ChildCalls> Children for Direct<'_, S> {
    type Reaped = S::Reaped;

    fn reap_now(&mut self, pid: i32) -> Result<Option<Self::Reaped>, CallError> {
        self.0.reap_now(pid).map_err(CallError::Os)
    }

    fn exited<C: Clock>(
        &mut self,
        what: &'static str,
        pid: i32,
        keep: bool,
        deadline: Option<Deadline>,
        clock: &C,
    ) -> Result<Waited<()>, WaitError> {
        // Looked at first: a pid that is no child fails here (`ECHILD`), before a pidfd of
        // some other process is waited on, and one that has exited needs no wait.
        if self.0.exited_now(pid, keep).map_err(|error| WaitError::io(what, error))? {
            return Ok(Waited::Ready(()));
        }
        // A child not yet reaped keeps its pid, so the pidfd is this child's.
        let fd = self.0.pidfd(pid).map_err(|error| WaitError::io(what, error))?;
        match until(what, clock, deadline, |left| self.0.poll_exit(&fd, left))? {
            Waited::Deadline => Ok(Waited::Deadline),
            Waited::Ready(()) => {
                match self.0.exited_now(pid, keep).map_err(|error| WaitError::io(what, error))? {
                    true => Ok(Waited::Ready(())),
                    false => Err(WaitError::io(
                        what,
                        io::Error::other(
                            // alloc: an error path.
                            format!(
                                "process {pid}: its pidfd polled readable, and waitid after found it running"
                            ),
                        ),
                    )),
                }
            }
        }
    }
}

/// The real kernel's calls.
pub(crate) struct Kernel;

/// `CLOCK_MONOTONIC` now.
pub(super) fn monotonic() -> io::Result<Duration> {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Ok(Duration::new(
        u64::try_from(now.tv_sec).map_err(|_| io::Error::other("clock_gettime: negative seconds"))?,
        u32::try_from(now.tv_nsec).ok().filter(|&ns| ns < 1_000_000_000)
            .ok_or_else(|| io::Error::other("clock_gettime: invalid nanoseconds"))?,
    ))
}

fn os_errno() -> Errno {
    Errno::from_raw_os_error(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

fn at_time(at: Duration) -> io::Result<libc::timespec> {
    Ok(libc::timespec {
        tv_sec: libc::time_t::try_from(at.as_secs())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
        tv_nsec: libc::c_long::from(at.subsec_nanos()),
    })
}

fn futex_wait(word: *const u32, expected: u32, at: Option<Duration>, shared: bool) -> io::Result<()> {
    let timeout = at.map(at_time).transpose()?;
    let timeout_ptr = timeout.as_ref().map_or(core::ptr::null(), core::ptr::from_ref);
    let op = libc::FUTEX_WAIT_BITSET | if shared { 0 } else { libc::FUTEX_PRIVATE_FLAG };
    // SAFETY: the caller lends a live, aligned atomic word; the kernel reads it atomically,
    // and the optional timespec remains live throughout this syscall.
    let result = unsafe {
        libc::syscall(libc::SYS_futex, word, op, expected, timeout_ptr, 0, FUTEX_ANY)
    };
    if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn futex_wake(word: *const u32, count: u32, shared: bool) -> io::Result<()> {
    let op = libc::FUTEX_WAKE | if shared { 0 } else { libc::FUTEX_PRIVATE_FLAG };
    // SAFETY: the kernel accesses this live aligned atomic word by address only.
    let result = unsafe { libc::syscall(libc::SYS_futex, word, op, count) };
    if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// One `ppoll` of `fd` for `events`, for up to `left` (no limit for `None`), under
/// [`WAITING_MASK`]: its `revents` when it is ready.
fn ppoll_one(
    fd: RawFd,
    events: c_short,
    left: Option<Duration>,
) -> io::Result<Once<c_short>> {
    let mut fds = [libc::pollfd { fd, events, revents: 0 }];
    let timeout = left.map(at_time).transpose()?;
    // SAFETY: the sigset_t is initialized before ppoll copies it.
    let mut mask: libc::sigset_t = unsafe { core::mem::zeroed() };
    // SAFETY: libc's ppoll wrapper handles the kernel's shorter sigset size.
    unsafe { libc::sigemptyset(&mut mask) };
    for signal in 1..=64 {
        if WAITING_MASK & (1 << (signal - 1)) != 0 {
            // SAFETY: signal is a valid signal number except for kernel-reserved entries,
            // which sigaddset ignores.
            unsafe { libc::sigaddset(&mut mask, signal) };
        }
    }
    // SAFETY: fds, timeout and the signal mask remain live and valid for the call.
    match unsafe { libc::ppoll(fds.as_mut_ptr(), 1, timeout.as_ref().map_or(core::ptr::null(), core::ptr::from_ref), &mask) } {
        0 => Ok(Once::TimedOut),
        n if n > 0 => Ok(Once::Ready(fds[0].revents)),
        _ => match os_errno() {
            Errno::INTR => Ok(Once::Interrupted),
            Errno::AGAIN => Ok(Once::Spurious),
            error => Err(io::Error::from(error)),
        },
    }
}

impl FutexCalls for Kernel {
    fn monotonic(&self) -> io::Result<Duration> {
        monotonic()
    }

    fn futex_wait(&self, word: &AtomicU32, expected: u32, at: Option<Duration>) -> io::Result<()> {
        #[cfg(test)]
        // SAFETY: the test wrapper's as_ptr borrows its live aligned AtomicU32; every access is atomic.
        let word = unsafe { core::sync::atomic::AtomicU32::from_ptr(word.as_ptr()) };
        futex_wait(word.as_ptr(), expected, at, false)
    }

    fn futex_wake(&self, word: &AtomicU32) {
        word_wake(word, false);
    }
}

/// The shared-address wait of [`super::wait_shared`] on the direct driver: one
/// `futex(FUTEX_WAIT_BITSET)` without `FUTEX_PRIVATE_FLAG` per call, so the kernel keys the wait
/// by the mapped file's page and a wake from another process's mapping finds it, to the
/// absolute `CLOCK_MONOTONIC` time of what is left of `deadline` on `clock` now.
pub(crate) fn wait_shared(
    what: &'static str,
    word: &core::sync::atomic::AtomicU64,
    expected: u32,
    deadline: Deadline,
    clock: &impl Clock,
) -> Result<Waited<()>, WaitError> {
    // SAFETY: the low half of a little-endian word is at its address, 4-aligned since the
    // word is 8-aligned, and live as long as `word` is lent. The reference is only handed to
    // the kernel by address (blaze-sys reads no value through it), so no Rust access of a
    // second size meets the word's own.
    let low = unsafe { core::sync::atomic::AtomicU32::from_ptr(word.as_ptr().cast::<u32>()) };
    until(what, clock, Some(deadline), |left| {
        let at = monotonic()?.saturating_add(left.unwrap_or_default());
        // An absolute `CLOCK_MONOTONIC` time, so a retry after an interruption waits only for
        // what is left.
        match futex_wait(low.as_ptr(), expected, Some(at), true) {
            Ok(()) => Ok(Once::Ready(())),
            // The word no longer held `expected`: the caller looks again.
            Err(error) if error.raw_os_error() == Some(Errno::AGAIN.raw_os_error()) => Ok(Once::Ready(())),
            Err(error) if error.raw_os_error() == Some(Errno::INTR.raw_os_error()) => Ok(Once::Interrupted),
            Err(error) if error.raw_os_error() == Some(Errno::TIMEDOUT.raw_os_error()) => Ok(Once::TimedOut),
            Err(error) => {
                // alloc: an error.
                Err(io::Error::new(error.kind(), format!("futex(FUTEX_WAIT_BITSET), shared: {error}")))
            }
        }
    })
}

/// The wake of [`super::wake_shared`], on either driver: one `futex(FUTEX_WAKE)` without
/// `FUTEX_PRIVATE_FLAG` of every waiter on `word`'s low half, in any process.
pub(crate) fn wake_shared(word: &core::sync::atomic::AtomicU64) {
    // SAFETY: as `wait_shared`'s: the 4-aligned low half of the live word, only named to the
    // kernel by its address.
    let low = unsafe { core::sync::atomic::AtomicU32::from_ptr(word.as_ptr().cast::<u32>()) };
    // A wake of a live aligned word cannot fail; the count woken is not needed.
    _ = futex_wake(low.as_ptr(), i32::MAX as u32, true);
}

impl ChildCalls for Kernel {
    type Reaped = (c_int, libc::rusage);
    type Pidfd = OwnedFd;

    fn reap_now(&self, pid: i32) -> io::Result<Option<Self::Reaped>> {
        // `WNOHANG` never blocks; an interruption is retried a few times, then is the error.
        for _ in 0..4 {
            let mut status = 0;
            // SAFETY: wait4 fills the live status and rusage records and retains neither.
            let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
            // SAFETY: status and usage are writable and pid names the child.
            match unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) } {
                0 => return Ok(None),
                found if found == pid => return Ok(Some((status, usage))),
                _ if os_errno() == Errno::INTR => {}
                _ => return Err(io::Error::last_os_error()),
            }
        }
        Err(io::Error::from(Errno::INTR))
    }

    fn exited_now(&self, pid: i32, keep: bool) -> io::Result<bool> {
        let mut options = libc::WEXITED | libc::WNOHANG;
        if keep {
            options |= libc::WNOWAIT;
        }
        if pid < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a negative process id"));
        }
        // As `reap_now`: `WNOHANG` never blocks.
        for _ in 0..4 {
            // SAFETY: waitid writes into this initialized siginfo_t and retains no pointer.
            let mut info: libc::siginfo_t = unsafe { core::mem::zeroed() };
            // SAFETY: the child PID and option flags follow the waitid ABI.
            if unsafe { libc::waitid(libc::P_PID, pid as _, &mut info, options) } == 0 {
                // SAFETY: libc provides this accessor for SIGCHLD siginfo_t.
                return Ok(unsafe { info.si_pid() } == pid);
            }
            if os_errno() != Errno::INTR {
                return Err(io::Error::last_os_error());
            }
        }
        Err(io::Error::from(Errno::INTR))
    }

    fn pidfd(&self, pid: i32) -> io::Result<OwnedFd> {
        // SAFETY: pidfd_open reads only PID and flags and returns a fresh fd on success.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if fd == -1 { Err(io::Error::last_os_error()) } else {
            // SAFETY: this is a freshly returned, solely owned descriptor.
            Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
        }
    }

    fn poll_exit(&self, fd: &OwnedFd, left: Option<Duration>) -> io::Result<Once<()>> {
        Ok(match ppoll_one(fd.as_raw_fd(), libc::POLLIN, left)? {
            Once::Ready(_) => Once::Ready(()),
            Once::Interrupted => Once::Interrupted,
            Once::Spurious => Once::Spurious,
            Once::TimedOut => Once::TimedOut,
        })
    }
}

/// Waits until `fd` is ready for `events` with `ppoll`: its `revents`.
pub(crate) fn poll(
    what: &'static str,
    fd: RawFd,
    events: c_short,
    deadline: Option<Deadline>,
    clock: &impl Clock,
) -> Result<Waited<c_short>, WaitError> {
    until(what, clock, deadline, |left| ppoll_one(fd, events, left))
}

/// Sleeps until `deadline` on `clock`: `clock_nanosleep` to the absolute `CLOCK_MONOTONIC` time
/// that is now plus what is left, recomputed after a signal ended it early.
pub(crate) fn sleep_until(
    what: &'static str,
    deadline: Deadline,
    clock: &impl Clock,
) -> Result<(), WaitError> {
    // Never ready: it ends as its deadline passes on `clock`.
    until(what, clock, Some(deadline), |left| {
        let at = monotonic()?.saturating_add(left.unwrap_or(Duration::ZERO));
        let at = at_time(at)?;
        // SAFETY: absolute timespec lives until clock_nanosleep returns; no remainder is used.
        match unsafe { libc::clock_nanosleep(libc::CLOCK_MONOTONIC, libc::TIMER_ABSTIME, &at, core::ptr::null_mut()) } {
            // The kernel's time came: the wait ends once the deadline has passed on its clock.
            0 => Ok(Once::<()>::TimedOut),
            code if code == libc::EINTR => Ok(Once::Interrupted),
            code => Err(io::Error::from_raw_os_error(code)),
        }
    })
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    //! The direct driver on the real kernel, called as itself (the test binary's own waits are
    //! the ring's): a park woken, one that ends at its deadline, one a signal interrupts, a
    //! child's exit waited for past a deadline and to its end, a poll and a sleep.

    use libc::{SIGKILL, SIGUSR2};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::{
        AtomicU32, Children, Clock, Deadline, Direct, Duration, Errno, FutexCalls, Kernel, Waited,
        c_int, io, poll, sleep_until,
    };
    use crate::ok;
    use crate::wait::{
        Monotonic,
        parking::{self, ParkPlant},
        reaping::{self, ReapPlant},
    };

    const LONG: Duration = Duration::from_secs(60);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Sleeps `wait` on the direct driver.
    fn nap(wait: Duration) {
        let clock = Monotonic::new();
        ok(sleep_until("a test's pause", Deadline::after(clock.now(), wait), &clock));
    }

    fn thread(name: &str, run: impl FnOnce() + Send + 'static) -> std::thread::JoinHandle<()> {
        // alloc: a test's thread.
        ok(std::thread::Builder::new().name(name.to_owned()).spawn(run))
    }

    #[test]
    fn a_park_is_woken_by_an_unpark() {
        let word = Arc::new(AtomicU32::new(parking::EMPTY));
        let waker = {
            let word = Arc::clone(&word); // clone: a reference count, for the waking thread
            thread("direct-unpark", move || {
                nap(ms(30));
                parking::unpark(&word, &Direct(&Kernel));
            })
        };
        let clock = Monotonic::new();
        let deadline = Some(Deadline::after(clock.now(), LONG));
        let (what, plant) = ("a test's park", ParkPlant::None);
        let parked = parking::park(&word, &Direct(&Kernel), what, deadline, &clock, plant);
        assert_eq!(ok(parked), Waited::Ready(()));
        assert!(clock.now() < LONG, "woken by the unpark, not the deadline");
        ok(waker.join());
        assert_eq!(word.load(Ordering::SeqCst), parking::EMPTY);
    }

    #[test]
    fn an_unpark_before_the_park_is_taken_at_once() {
        let word = AtomicU32::new(parking::EMPTY);
        parking::unpark(&word, &Direct(&Kernel));
        let clock = Monotonic::new();
        let parked =
            parking::park(&word, &Direct(&Kernel), "a test's park", None, &clock, ParkPlant::None);
        assert_eq!(ok(parked), Waited::Ready(()));
    }

    #[test]
    fn a_park_ends_at_its_deadline() {
        let word = AtomicU32::new(parking::EMPTY);
        let clock = Monotonic::new();
        let deadline = Deadline::after(clock.now(), ms(40));
        let parked = parking::park(
            &word,
            &Direct(&Kernel),
            "a test's park",
            Some(deadline),
            &clock,
            ParkPlant::None,
        );
        assert_eq!(ok(parked), Waited::Deadline);
        let end = clock.now();
        assert!(deadline.passed(end), "it said its deadline passed at {end:?}, before it");
        assert!(end < LONG, "it ended {end:?} in, far past its 40 ms");
        assert_eq!(word.load(Ordering::SeqCst), parking::EMPTY);
    }

    /// The kernel's calls, counting the futex waits a signal ended.
    struct Counting(AtomicUsize);

    impl FutexCalls for Counting {
        fn monotonic(&self) -> io::Result<Duration> {
            Kernel.monotonic()
        }

        fn futex_wait(
            &self,
            word: &AtomicU32,
            expected: u32,
            at: Option<Duration>,
        ) -> io::Result<()> {
            let waited = Kernel.futex_wait(word, expected, at);
            if waited.as_ref().is_err_and(|it| it.raw_os_error() == Some(Errno::INTR.raw_os_error())) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            waited
        }

        fn futex_wake(&self, word: &AtomicU32) {
            Kernel.futex_wake(word);
        }
    }

    extern "C" fn nothing(_: c_int) {}

    /// A park whose thread is signalled every few milliseconds is interrupted, waits again for
    /// what is left, and ends at its deadline, not a whole wait after the last signal.
    #[test]
    fn a_park_interrupted_by_signals_ends_at_its_deadline() {
        // A handler that does nothing, so the signal ends the wait and not the process. The
        // one place a blaze thread is signalled: a test of what an interruption does.
        // SAFETY: all-zero sigaction is valid before setting its handler.
        let mut action: libc::sigaction = unsafe { core::mem::zeroed() };
        let signal = SIGUSR2;
        action.sa_sigaction = nothing as extern "C" fn(c_int) as usize;
        // SAFETY: nothing is a static one-argument handler, has no effects and needs no alternate stack.
        assert_eq!(unsafe { libc::sigaction(signal, &action, core::ptr::null_mut()) }, 0);
        // SAFETY: gettid and getpid have no pointer arguments.
        let me = unsafe { libc::syscall(libc::SYS_gettid) };
        let process = unsafe { libc::getpid() };
        let parked = Arc::new(AtomicU32::new(0));
        let signaller = {
            let parked = Arc::clone(&parked); // clone: a reference count, for the signalling thread
            thread("direct-signal", move || {
                for _ in 0..40 {
                    if parked.load(Ordering::SeqCst) != 0 {
                        return;
                    }
                    nap(ms(5));
                    // SAFETY: target the specific live test thread and the test handler.
                    _ = unsafe { libc::syscall(libc::SYS_tgkill, process, me, signal) };
                }
            })
        };
        let calls = Counting(AtomicUsize::new(0));
        let word = AtomicU32::new(parking::EMPTY);
        let clock = Monotonic::new();
        let deadline = Deadline::after(clock.now(), ms(120));
        let ended = parking::park(
            &word,
            &Direct(&calls),
            "a test's park under signals",
            Some(deadline),
            &clock,
            ParkPlant::None,
        );
        let end = clock.now();
        parked.store(1, Ordering::SeqCst);
        ok(signaller.join());
        assert_eq!(ok(ended), Waited::Deadline);
        assert!(deadline.passed(end), "it said its deadline passed at {end:?}, before it");
        assert!(end < ms(120) + Duration::from_secs(5), "it ended {end:?} in, far past its 120 ms");
        assert!(
            calls.0.load(Ordering::SeqCst) > 0,
            "no futex wait was interrupted: the test signalled nothing"
        );
    }

    fn child(script: &str) -> std::process::Child {
        ok(std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .stdin(std::process::Stdio::null())
            .spawn())
    }

    #[test]
    // #[expect(
//         blaze::untied_child,
//         reason = "reaped by pid through `reaping::reap`, which is what is tested: a guard's kill on drop would signal a pid already reaped"
//     )]
    fn a_childs_exit_waited_for_past_a_deadline_leaves_it_to_be_reaped() {
        let mut running = child("exec sleep 600");
        let pid = ok(i32::try_from(running.id()));
        let clock = Monotonic::new();
        let deadline = Deadline::after(clock.now(), ms(50));
        let waited = Direct(&Kernel).exited("a test's child", pid, true, Some(deadline), &clock);
        assert_eq!(ok(waited), Waited::Deadline);
        assert!(deadline.passed(clock.now()));
        ok(running.kill());
        let deadline = Some(Deadline::after(clock.now(), LONG));
        let (what, plant) = ("a test's child", ReapPlant::None);
        let reaped = reaping::reap(what, &mut Direct(&Kernel), pid, deadline, &clock, plant);
        match ok(reaped) {
            Waited::Ready((status, _)) => {
                assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == SIGKILL);
            }
            Waited::Deadline => panic!("a killed child was not reaped within 60 s"),
        }
        // Reaped: it is no child any more.
        let deadline = Some(Deadline::after(clock.now(), LONG));
        let again = Direct(&Kernel).exited("a test's child", pid, true, deadline, &clock);
        let error = again.expect_err("a reaped child was waited for again");
        assert_eq!(error.io_error().and_then(io::Error::raw_os_error), Some(Errno::CHILD.raw_os_error()));
    }

    #[test]
    // #[expect(
//         blaze::untied_child,
//         reason = "reaped by pid through `reaping::reap`, which is what is tested: a guard's kill on drop would signal a pid already reaped"
//     )]
    fn a_child_that_exits_is_reaped_with_its_status() {
        let exiting = child("sleep 0.05; exit 7");
        let pid = ok(i32::try_from(exiting.id()));
        let clock = Monotonic::new();
        let deadline = Some(Deadline::after(clock.now(), LONG));
        let (what, plant) = ("a test's child", ReapPlant::None);
        let reaped = reaping::reap(what, &mut Direct(&Kernel), pid, deadline, &clock, plant);
        match ok(reaped) {
            Waited::Ready((status, _)) => {
                assert!(libc::WIFEXITED(status));
                assert_eq!(libc::WEXITSTATUS(status), 7);
            }
            Waited::Deadline => panic!("a child that exits at once was not reaped within 60 s"),
        }
    }

    #[test]
    fn a_poll_ends_at_its_deadline_and_is_ready_once_written() {
        use std::os::fd::{AsFd as _, AsRawFd as _};
        let (read, write) = ok(crate::raw::pipe());
        let clock = Monotonic::new();
        let deadline = Deadline::after(clock.now(), ms(30));
        let events = libc::POLLIN;
        let polled = poll("a test's pipe", read.as_raw_fd(), events, Some(deadline), &clock);
        assert_eq!(ok(polled), Waited::Deadline);
        assert!(deadline.passed(clock.now()));
        assert_eq!(crate::raw::retry_intr(|| rustix::io::write(write.as_fd(), &[1])), Ok(1));
        let deadline = Some(Deadline::after(clock.now(), LONG));
        match ok(poll("a test's pipe", read.as_raw_fd(), events, deadline, &clock)) {
            Waited::Ready(revents) => assert_ne!(revents & events, 0),
            Waited::Deadline => panic!("a written pipe did not poll readable within 60 s"),
        }
    }

    #[test]
    fn a_sleep_ends_once_its_deadline_has_passed() {
        let clock = Monotonic::new();
        let deadline = Deadline::after(clock.now(), ms(25));
        ok(sleep_until("a test's sleep", deadline, &clock));
        let end = clock.now();
        assert!(deadline.passed(end) && end < LONG, "slept until {end:?}");
    }
}
