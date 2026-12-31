//! A compile-time program's side of the launcher (D175, docs/plan/design/comptime-native.md):
//! the `comptime:` entry form. The process is a compile-time child: its code records run
//! natively as any program's do (run_mode, the parent's socket on descriptor 3), and every C
//! name they bind goes through blaze-comptime-sys's table ([`blaze_launch_rt::run_mode::Table`]),
//! whose functions answer from the layer installed here, speaking blaze-comptime's protocol to
//! the compile-time host on descriptor [`FD`] (4).
//!
//! The order: [`install`] (the layer, its `Hello`, the arguments the host sends), then the
//! run with [`Handed::Comptime`](blaze_launch_rt::run_mode::Handed) of [`argv`] and
//! [`End::Return`](blaze_launch_rt::run_mode::End) (G5: the run returns the entry's status),
//! then [`exit`]: a C `main`'s return is the layer's `exit`, which sends `Exit` and ends the
//! process through [`Pipe`]'s `end`. The launcher owns the process from first to last.
//!
//! [`real`] hands the compile-time layer libSystem's `mmap`, `mprotect`,
//! `dlsym` and errno cell on macOS. Linux still refuses execution until its
//! compile-time guest confinement is established.

use core::ffi::{c_char, c_int};
use core::time::Duration;

use blaze_comptime_sys::child::{
    self, Binding, ChildFault, ChildOpts, InstallError, Real, Transport, TransportError,
};
use blaze_comptime_sys::comptime::wire::split_frame;
use blaze_comptime_sys::comptime::{Nanos, WireLimits};
use blaze_comptime_sys::{Limits, Os};
use rustix::{
    event::{PollFd, PollFlags},
    io::Errno,
    time::{ClockId, Timespec},
};
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd};
use std::vec::Vec;
use std::{alloc::AllocError, collections::TryReserveError};

use super::unix::retry_rustix;

/// The compile-time host's descriptor: the parent opens it beside the run's socket (3).
pub(crate) const FD: i32 = 4;

/// The longest the child waits for one frame of the host (rule 18): an answer to a call the
/// host serves from its own state or a file it reads. A host that has not answered in this long
/// is a hang, and the child ends with a fault naming it.
const ANSWER_WITHIN_NS: u64 = 120 * 1_000_000_000;

/// The bytes one `read` takes off the descriptor.
const CHUNK: usize = 16 << 10;

/// Why the compile-time child could not start: each names what is missing.
#[derive(Debug)]
pub(crate) enum ComptimeError {
    /// Descriptor 4 is not open: the child was not started by a compile-time host.
    NoHost,
    /// The host page size is not a valid power of two.
    Page(usize),
    NoReal {
        missing: &'static str,
    },
    TransportAlloc(AllocError),
    Install(InstallError),
    Args(ChildFault),
    /// The table has no `exit` of the layer: a bug of blaze-comptime-sys (every row has a
    /// function, its test says).
    NoExit,
}

impl core::fmt::Display for ComptimeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ComptimeError::NoHost => {
                f.write_str("BLAZE_LAUNCH_ENTRY names a compile-time entry and descriptor 4 (the compile-time host) is not open")
            }
            ComptimeError::Page(size) => write!(f, "the host reported invalid page size {size}"),
            ComptimeError::NoReal { missing } => write!(f, "compile-time execution refused: {missing}"),
            ComptimeError::TransportAlloc(why) => write!(f, "allocating the compile-time host transport failed: {why}"),
            ComptimeError::Install(why) => write!(f, "the compile-time layer did not install (blaze-comptime-sys child::install): {why:?}"),
            ComptimeError::Args(why) => write!(f, "the compile-time host's arguments did not arrive (child::argv): {why:?}"),
            ComptimeError::NoExit => f.write_str("blaze-comptime-sys's table binds no `exit` of the layer (child::binding)"),
        }
    }
}

/// The system the compile-time code was built for: this process's, as the layer answers it.
pub(crate) const OS: Os = if cfg!(target_os = "macos") { Os::Mac } else { Os::Linux };

/// The transport over [`FD`]: whole frames out, whole frames in (a u32 big-endian length and
/// the body, blaze-comptime wire.rs), each wait to a deadline.
pub(crate) struct Pipe {
    fd: OwnedFd,
    /// Unconsumed suffix of the last read. A partial frame accumulates in the caller's buffer.
    pending: core::ops::Range<usize>,
    chunk: [u8; CHUNK],
}

/// Monotonic nanoseconds, or the errno of the clock.
fn mono() -> Result<u64, Errno> {
    let now = rustix::time::clock_gettime(ClockId::Monotonic);
    if now.tv_sec < 0 || now.tv_nsec < 0 {
        return Err(Errno::INVAL);
    }
    now.tv_sec
        .unsigned_abs()
        .checked_mul(1_000_000_000)
        .and_then(|s| s.checked_add(now.tv_nsec.unsigned_abs()))
        .ok_or(Errno::INVAL)
}

fn io(errno: Errno) -> TransportError {
    TransportError::Io { errno: errno.raw_os_error() }
}

// The child transport carries only a category or errno. Report the underlying
// failure here, before it crosses that boundary.
fn malformed_frame(why: blaze_comptime_sys::comptime::wire::WireError) -> TransportError {
    crate::write_stderr_line("blaze: invalid compile-time host frame: ", &format_args!("{why:?}"));
    TransportError::Frame
}

fn frame_alloc(why: TryReserveError) -> TransportError {
    crate::write_stderr_line("blaze: allocating compile-time host frame failed: ", &why);
    io(Errno::NOMEM)
}

fn append_frame(into: &mut Vec<u8>, bytes: &[u8]) -> Result<(), TransportError> {
    into.try_reserve(bytes.len()).map_err(frame_alloc)?;
    into.extend_from_slice(bytes);
    Ok(())
}

impl Pipe {
    /// Takes at most one body, leaving later frames in the read buffer. While a frame is
    /// incomplete, `into` holds its prefix and all bytes seen so far.
    fn take_frame(&mut self, into: &mut Vec<u8>) -> Result<bool, TransportError> {
        if self.pending.is_empty() {
            return Ok(false);
        }
        let bytes = self.chunk.get(self.pending.clone()).ok_or(TransportError::Frame)?;
        if into.is_empty() {
            // Coalesced whole frames need only one copy.
            if let Some((body, took)) =
                split_frame(bytes, WireLimits::SHIPPED).map_err(malformed_frame)?
            {
                append_frame(into, body)?;
                self.pending.start = self
                    .pending
                    .start
                    .checked_add(took)
                    .filter(|end| *end <= self.pending.end)
                    .ok_or(TransportError::Frame)?;
                return Ok(true);
            }
            append_frame(into, bytes)?;
            self.pending.start = self.pending.end;
            return Ok(false);
        }
        append_frame(into, bytes)?;
        self.pending.start = self.pending.end;
        let frame = into.as_mut_slice();
        let Some((body, took)) =
            split_frame(frame, WireLimits::SHIPPED).map_err(malformed_frame)?
        else {
            return Ok(false);
        };
        // The previous read did not complete this frame. All trailing bytes still live
        // in the current chunk, so the next call can start there.
        let len = body.len();
        let trailing = frame.len().checked_sub(took).ok_or(TransportError::Frame)?;
        self.pending.start =
            self.pending.start.checked_sub(trailing).ok_or(TransportError::Frame)?;
        let start = took.checked_sub(len).ok_or(TransportError::Frame)?;
        frame.copy_within(start..took, 0);
        into.truncate(len);
        Ok(true)
    }
}

impl Transport for Pipe {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        let mut left = frame;
        while !left.is_empty() {
            match retry_rustix(|| rustix::io::write(&self.fd, left)) {
                Ok(0) => return Err(TransportError::Closed),
                Ok(wrote) => left = left.get(wrote..).ok_or(TransportError::Closed)?,
                Err(errno) => return Err(io(errno)),
            }
        }
        Ok(())
    }

    fn receive(&mut self, into: &mut Vec<u8>) -> Result<(), TransportError> {
        into.clear();
        let deadline = mono().map_err(io)?.saturating_add(ANSWER_WITHIN_NS);
        loop {
            if self.take_frame(into)? {
                return Ok(());
            }
            // Recheck the frame deadline and readiness after either syscall is interrupted.
            let received = retry_rustix(|| {
                let left = deadline
                    .checked_sub(mono()?)
                    .filter(|&left| left > 0)
                    .ok_or(Errno::TIMEDOUT)?;
                let timeout =
                    Timespec::try_from(Duration::from_nanos(left)).map_err(|_| Errno::INVAL)?;
                let mut fds = [PollFd::new(&self.fd, PollFlags::IN)];
                if rustix::event::poll(&mut fds, Some(&timeout))? == 0 {
                    return Ok(None);
                }
                rustix::io::read(&self.fd, &mut self.chunk).map(Some)
            })
            .map_err(io)?;
            match received {
                None => continue,
                Some(0) => return Err(TransportError::Closed),
                Some(got) => self.pending = 0..got,
            }
        }
    }

    fn now(&mut self) -> Nanos {
        match mono() {
            Ok(now) => Nanos(now),
            Err(errno) => self.fault(ChildFault::Transport(io(errno))),
        }
    }

    fn end(&mut self, code: c_int) -> ! {
        // SAFETY: the layer's `exit` sent `Exit` and the host has it; the
        // process must terminate without running buffered IO or destructors.
        unsafe { libc::_exit(code) }
    }

    fn fault(&mut self, fault: ChildFault) -> ! {
        // The process ends below whether or not its last words could be written.
        crate::write_stderr_line(
            "blaze: the compile-time program stopped: ",
            &format_args!("{fault:?}"),
        );
        // SAFETY: this child must terminate immediately even when reporting
        // the fault failed; flushing or running destructors would reenter it.
        unsafe { libc::_exit(blaze_launch_rt::run_mode::STOPPED) }
    }
}

/// The real libSystem functions the compile-time layer needs.
#[cfg(target_os = "macos")]
fn real() -> Result<Real, ComptimeError> {
    Ok(Real {
        errno: libc::__error,
        mmap: libc::mmap,
        mprotect: libc::mprotect,
        dlsym: libc::dlsym,
        default_handle: libc::RTLD_DEFAULT,
    })
}

#[cfg(target_os = "linux")]
fn real() -> Result<Real, ComptimeError> {
    Err(ComptimeError::NoReal {
        missing: "Linux compile-time guest execution has no established sandbox; it cannot receive libc's unrestricted host function table",
    })
}

/// Installs the layer on [`FD`]: the host's `Hello`, the working directory and the arguments
/// cross now.
pub(crate) fn install() -> Result<(), ComptimeError> {
    // Inherited across the launcher's exec only. A later exec must not keep
    // the host waiting for EOF on this child's transport.
    // SAFETY: F_GETFD probes an untrusted inherited number without borrowing it.
    let flags = unsafe { libc::fcntl(FD, libc::F_GETFD) };
    if flags < 0 {
        let errno = rustix::io::Errno::from_raw_os_error(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
        );
        if errno == Errno::BADF {
            return Err(ComptimeError::NoHost);
        }
        return Err(ComptimeError::Install(InstallError::Fault(ChildFault::Transport(io(errno)))));
    }
    // SAFETY: the checked descriptor is exclusively inherited before guest threads exist.
    let borrowed = unsafe { BorrowedFd::borrow_raw(FD) };
    if let Err(errno) =
        retry_rustix(|| rustix::io::fcntl_setfd(borrowed, rustix::io::FdFlags::CLOEXEC))
    {
        return Err(ComptimeError::Install(InstallError::Fault(ChildFault::Transport(io(errno)))));
    }
    let page = rustix::param::page_size();
    if page == 0 || !page.is_power_of_two() {
        return Err(ComptimeError::Page(page));
    }
    let page = page as u64;
    let real = real()?;
    // SAFETY: F_GETFD proved ownership of the inherited transport descriptor.
    let pipe = Pipe { fd: unsafe { OwnedFd::from_raw_fd(FD) }, pending: 0..0, chunk: [0; CHUNK] };
    // The layer keeps its transport for the process's life.
    let pipe = Box::try_new(pipe).map_err(ComptimeError::TransportAlloc)?;
    let transport: &'static mut dyn Transport = Box::leak(pipe);
    let opts = ChildOpts { os: OS, limits: Limits { page, .. }, transport, real };
    child::install(opts).map_err(ComptimeError::Install)
}

/// The arguments the host sent, for the entry.
pub(crate) fn argv() -> Result<(c_int, *const *const c_char), ComptimeError> {
    child::argv().map_err(ComptimeError::Args)
}

/// Ends the process as a C `main`'s return does: the layer's `exit` with `status`, which sends
/// `Exit` and ends through [`Pipe`]'s `end`. Returns only when the table has no such function.
pub(crate) fn exit(status: c_int) -> ComptimeError {
    const _: () = assert!(
        core::mem::size_of::<usize>() == core::mem::size_of::<unsafe extern "C" fn(c_int) -> !>()
    );
    let Ok(Binding::Here(at)) = child::binding("exit", OS) else {
        return ComptimeError::NoExit;
    };
    if at == 0 {
        return ComptimeError::NoExit;
    }
    // SAFETY: `at` is non-zero and is the layer's `exit` (blaze-comptime-sys child.rs `c_exit`),
    // an `unsafe extern "C" fn(c_int) -> !` by the table's row, installed above; `usize` and the
    // function pointer have identical size (asserted above) and `c_exit` ends the process on every
    // path.
    let exit: unsafe extern "C" fn(c_int) -> ! = unsafe { core::mem::transmute(at) };
    // SAFETY: called on the program's one thread after its entry returned, as C's `exit` is.
    unsafe { exit(status) }
}

#[cfg(test)]
mod tests {
    #![forbid(unsafe_code)]

    use super::*;

    #[test]
    fn frames_survive_split_and_coalesced_reads() {
        let wire = b"\0\0\0\x03abc\0\0\0\0\0\0\0\x02de";
        let expected: [&[u8]; 3] = [b"abc", b"", b"de"];
        let mut body = Vec::new();
        let (fd, _writer) = rustix::pipe::pipe().expect("test transport pipe");
        let mut pipe = Pipe { fd, pending: 0..0, chunk: [0; CHUNK] };
        for width in 1..=wire.len() {
            let mut seen = 0;
            for chunk in wire.chunks(width) {
                pipe.chunk[..chunk.len()].copy_from_slice(chunk);
                pipe.pending = 0..chunk.len();
                while pipe.take_frame(&mut body).expect("valid frame") {
                    assert_eq!(body.as_slice(), expected[seen]);
                    seen += 1;
                    body.clear();
                }

                assert!(pipe.pending.is_empty());
            }
            assert_eq!(seen, expected.len());
            assert!(body.is_empty());
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn linux_comptime_refuses_until_confined() {
    let error = real().err().expect("Linux comptime must refuse without confinement");
    assert!(error.to_string().contains("sandbox"));
}
