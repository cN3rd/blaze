//! The kernel's word that the runs directory changed or a run's process exited, as
//! descriptors the viewer's one wait polls: on macOS one kqueue holding the directory's
//! `EVFILT_VNODE` (`NOTE_WRITE`: an entry added, removed or renamed; `NOTE_DELETE` and
//! `NOTE_RENAME`: the directory itself went) and an `EVFILT_PROC` `NOTE_EXIT` per process; on
//! Linux an inotify descriptor on the directory and a pidfd per process. Nothing here waits
//! or reads a clock: [`Watch::poll_fds`] says what to poll, [`Watch::take`] reads what is
//! ready without blocking. It holds no memory of its own (a fixed table of pidfds on Linux),
//! so it is made before the viewer's thread and moved into it.

use core::fmt;
use std::os::fd::RawFd;

use blaze_core::wait::{Clock, Deadline, WaitError, Waited};
use rustix::io::Errno;

pub(super) type PollEvents = rustix::event::PollFlags;

#[repr(C)]
pub(super) struct PollFd {
    fd: RawFd,
    events: libc::c_short,
    revents: libc::c_short,
}

impl PollFd {
    pub(super) fn new(fd: RawFd, events: PollEvents) -> Self {
        Self { fd, events: events.bits() as libc::c_short, revents: 0 }
    }

    pub(super) fn found(&self) -> PollEvents {
        PollEvents::from_bits_retain(self.revents as _)
    }
}

pub(super) fn readable(
    what: &'static str,
    fds: &mut [PollFd],
    deadline: Deadline,
    clock: &impl Clock,
) -> Result<Waited<usize>, WaitError> {
    let count = libc::nfds_t::try_from(fds.len())
        .map_err(|_| WaitError::io(what, std::io::Error::from(std::io::ErrorKind::InvalidInput)))?;
    loop {
        let left = deadline.left(clock.now());
        let timeout =
            left.as_millis().saturating_add(u128::from(left.subsec_nanos() % 1_000_000 != 0));
        let timeout = if deadline == Deadline::NEVER {
            -1
        } else {
            i32::try_from(timeout).unwrap_or(i32::MAX)
        };
        // SAFETY: PollFd has the libc pollfd layout and `fds` is exclusively borrowed.
        let ready = unsafe { libc::poll(fds.as_mut_ptr().cast(), count, timeout) };
        if ready > 0 {
            return Ok(Waited::Ready(ready as usize));
        }
        if ready == 0 && deadline.passed(clock.now()) {
            return Ok(Waited::Deadline);
        }
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted
                && error.raw_os_error() != Some(libc::EAGAIN)
            {
                return Err(WaitError::io(what, error));
            }
        }
    }
}

/// What the kernel said.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Seen {
    /// An entry of the runs directory was added, removed, renamed or written and closed.
    DirChanged,
    /// The runs directory itself was deleted or moved.
    DirGone,
    /// Process `pid` exited.
    Exited(u32),
}

/// A watch call refused: which, and its errno.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WatchError {
    pub call: &'static str,
    pub errno: u16,
    pub name: &'static str,
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} refused: {} ({})", self.call, self.name, self.errno)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn refused(call: &'static str, errno: Errno) -> WatchError {
    WatchError { call, errno: errno.raw_os_error() as u16, name: "OS error" }
}

/// How a process's exit is watched.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Exit {
    /// Its exit will be [`Seen::Exited`].
    Watched,
    /// It is gone already.
    Gone,
}

/// The pollfd of descriptor `fd`, for its reads.
pub(super) fn pollin(fd: RawFd) -> PollFd {
    PollFd::new(fd, PollEvents::IN)
}

#[cfg(target_os = "macos")]
pub use self::macos::Watch;

#[cfg(target_os = "linux")]
pub(super) use self::linux::Watch;

#[cfg(target_os = "macos")]
mod macos {
    use rustix::{fs, io::Errno};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::vec::Vec;

    use super::{Exit, PollEvents, PollFd, Seen, WatchError, pollin, refused};

    /// The events one [`Watch::take`] call reads at a time.
    const EVENTS: usize = 32;
    const NOW: libc::timespec = libc::timespec { tv_sec: 0, tv_nsec: 0 };

    fn kevent(
        kq: &OwnedFd,
        changes: &[libc::kevent],
        events: &mut [libc::kevent],
    ) -> Result<usize, Errno> {
        // SAFETY: both slices are valid for their lengths, and the timeout is initialized.
        let got = unsafe {
            libc::kevent(
                kq.as_raw_fd(),
                changes.as_ptr(),
                changes.len() as i32,
                events.as_mut_ptr(),
                events.len() as i32,
                &NOW,
            )
        };
        if got < 0 {
            Err(Errno::from_raw_os_error(
                std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
            ))
        } else {
            Ok(got as usize)
        }
    }

    /// The kqueue and the runs directory's descriptor it watches.
    pub struct Watch {
        kq: OwnedFd,
        /// Held open for its `EVFILT_VNODE`: the filter lasts while the descriptor does.
        _dir: OwnedFd,
    }

    impl Watch {
        /// A watch on the directory `dir`.
        pub fn new(dir: &core::ffi::CStr) -> Result<Watch, WatchError> {
            // SAFETY: kqueue returns a new descriptor on success.
            let raw = unsafe { libc::kqueue() };
            if raw < 0 {
                return Err(refused(
                    "kqueue()",
                    Errno::from_raw_os_error(
                        std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
                    ),
                ));
            }
            let kq = unsafe { OwnedFd::from_raw_fd(raw) };
            let dir = fs::openat(
                fs::CWD,
                dir,
                fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::CLOEXEC,
                fs::Mode::empty(),
            )
            .map_err(|errno| refused("open(the runs directory)", errno))?;
            let ident = usize::try_from(dir.as_raw_fd())
                .map_err(|_| refused("open(the runs directory)", Errno::BADF))?;
            let change = libc::kevent {
                ident,
                filter: libc::EVFILT_VNODE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME,
                data: 0,
                udata: core::ptr::null_mut(),
            };
            kevent(&kq, &[change], &mut [])
                .map_err(|errno| refused("kevent(EVFILT_VNODE, the runs directory)", errno))?;
            Ok(Watch { kq, _dir: dir })
        }

        /// The descriptors to poll for reads: the kqueue's alone (it polls readable while it
        /// holds an event).
        pub fn poll_fds(&self, into: &mut Vec<PollFd>) {
            into.push(pollin(self.kq.as_raw_fd()));
        }

        /// Process `pid`'s exit watched: an `EVFILT_PROC` `NOTE_EXIT`, one shot.
        pub fn watch_exit(&mut self, pid: u32) -> Result<Exit, Errno> {
            let ident = (pid as usize);
            let change = libc::kevent {
                ident,
                filter: libc::EVFILT_PROC,
                flags: libc::EV_ADD | libc::EV_ONESHOT,
                fflags: libc::NOTE_EXIT,
                data: 0,
                udata: core::ptr::null_mut(),
            };
            // With no room for events, a change that fails is the call's error.
            match kevent(&self.kq, &[change], &mut []) {
                Ok(_) => Ok(Exit::Watched),
                Err(Errno::SRCH) => Ok(Exit::Gone),
                Err(errno) => Err(errno),
            }
        }

        /// What the kqueue holds, read without waiting, appended to `seen`; `polled` is what
        /// [`Watch::poll_fds`] pushed, after the poll.
        pub fn take(&mut self, polled: &[PollFd], seen: &mut Vec<Seen>) -> Result<(), WatchError> {
            if !polled.iter().any(|fd| fd.found() != PollEvents::empty()) {
                return Ok(());
            }
            let empty: libc::kevent = unsafe { core::mem::zeroed() };
            let mut events = [empty; EVENTS];
            let gone = libc::NOTE_DELETE | libc::NOTE_RENAME;
            // Bounded by what the queue holds: each round takes up to EVENTS of them, and only
            // a full round asks again.
            loop {
                let got = kevent(&self.kq, &[], &mut events)
                    .map_err(|errno| refused("kevent(the viewer's kqueue)", errno))?;
                for event in events.iter().take(got) {
                    // By value: the struct is packed.
                    let (filter, fflags, ident) = (event.filter, event.fflags, event.ident);
                    if filter == libc::EVFILT_VNODE {
                        seen.push(if fflags & gone != 0 {
                            Seen::DirGone
                        } else {
                            Seen::DirChanged
                        });
                    } else if filter == libc::EVFILT_PROC {
                        let pid = u32::try_from(ident)
                            .map_err(|_| refused("kevent(EVFILT_PROC pid)", Errno::INVAL))?;
                        seen.push(Seen::Exited(pid));
                    }
                }
                if got < EVENTS {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use rustix::io::Errno;
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    use std::vec::Vec;

    use super::{Exit, PollEvents, PollFd, Seen, WatchError, pollin, refused};

    /// The most processes watched at once: the viewer tracks at most 64 runs.
    const MOST_EXITS: usize = 64;

    /// The inotify descriptor on the runs directory, and a pidfd per watched process.
    pub(crate) struct Watch {
        inotify: OwnedFd,
        exits: [Option<(u32, OwnedFd)>; MOST_EXITS],
    }

    impl Watch {
        /// A watch on the directory `dir`.
        pub(crate) fn new(dir: &core::ffi::CStr) -> Result<Watch, WatchError> {
            // SAFETY: libc returns a new owned descriptor or -1.
            let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if raw < 0 {
                return Err(refused(
                    "inotify_init1()",
                    Errno::from_raw_os_error(
                        std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
                    ),
                ));
            }
            let inotify = unsafe { OwnedFd::from_raw_fd(raw) };
            let mask = libc::IN_CREATE
                | libc::IN_DELETE
                | libc::IN_MOVED_TO
                | libc::IN_MOVED_FROM
                | libc::IN_CLOSE_WRITE
                | libc::IN_DELETE_SELF
                | libc::IN_MOVE_SELF
                | libc::IN_ONLYDIR;
            // SAFETY: `dir` is NUL-terminated and `inotify` remains open.
            if unsafe { libc::inotify_add_watch(inotify.as_raw_fd(), dir.as_ptr(), mask) } < 0 {
                return Err(refused(
                    "inotify_add_watch(the runs directory)",
                    Errno::from_raw_os_error(
                        std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
                    ),
                ));
            }
            Ok(Watch { inotify, exits: [const { None }; MOST_EXITS] })
        }

        /// The descriptors to poll for reads: the inotify descriptor, then each pidfd.
        pub(crate) fn poll_fds(&self, into: &mut Vec<PollFd>) {
            into.push(pollin(self.inotify.as_raw_fd()));
            for (_, pidfd) in self.exits.iter().flatten() {
                into.push(pollin(pidfd.as_raw_fd()));
            }
        }

        /// Process `pid`'s exit watched: a pidfd, readable once it has exited. [`Errno::MFile`]
        /// past [`MOST_EXITS`] processes at once.
        pub(crate) fn watch_exit(&mut self, pid: u32) -> Result<Exit, Errno> {
            let raw = i32::try_from(pid).map_err(|_| Errno::INVAL)?;
            let Some(slot) = self.exits.iter_mut().find(|slot| slot.is_none()) else {
                return Err(Errno::MFILE);
            };
            // SAFETY: pidfd_open returns a new owned descriptor, or a negated errno.
            let opened = unsafe { libc::syscall(libc::SYS_pidfd_open, raw, 0u32) };
            match opened {
                fd if fd >= 0 => {
                    let pidfd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
                    *slot = Some((pid, pidfd));
                    Ok(Exit::Watched)
                }
                _ => {
                    let errno = Errno::from_raw_os_error(
                        std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
                    );
                    if errno == Errno::SRCH { Ok(Exit::Gone) } else { Err(errno) }
                }
            }
        }

        /// What is ready, read without waiting, appended to `seen`; `polled` is what
        /// [`Watch::poll_fds`] pushed, after the poll.
        pub(crate) fn take(
            &mut self,
            polled: &[PollFd],
            seen: &mut Vec<Seen>,
        ) -> Result<(), WatchError> {
            let Some((inotify, pidfds)) = polled.split_first() else {
                return Ok(());
            };
            if inotify.found() != PollEvents::empty() {
                let gone =
                    libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_IGNORED | libc::IN_UNMOUNT;
                let mut bytes = [0u8; 4096];
                // One batch per wake. Continuous directory writes must not starve
                // pidfds or grow the event queue. Unread bytes remain pollable.
                let got = match rustix::io::read(self.inotify.as_fd(), &mut bytes) {
                    Err(Errno::AGAIN | Errno::INTR) => 0,
                    Ok(got) => got,
                    Err(errno) => return Err(refused("read(the runs directory's inotify)", errno)),
                };
                if got != 0 {
                    let batch = bytes
                        .get(..got)
                        .ok_or_else(|| refused("inotify read length", Errno::INVAL))?;
                    let mut lost_dir = false;
                    let mut offset = 0;
                    while batch.len().saturating_sub(offset)
                        >= core::mem::size_of::<libc::inotify_event>()
                    {
                        // SAFETY: bounds checked above; inotify records need not be aligned.
                        let event = unsafe {
                            core::ptr::read_unaligned(
                                batch.as_ptr().add(offset).cast::<libc::inotify_event>(),
                            )
                        };
                        let Some(next) = offset
                            .checked_add(core::mem::size_of::<libc::inotify_event>())
                            .and_then(|n| n.checked_add(event.len as usize))
                        else {
                            break;
                        };
                        if next > batch.len() {
                            break;
                        }
                        lost_dir |= event.mask & gone != 0;
                        offset = next;
                    }
                    seen.push(if lost_dir { Seen::DirGone } else { Seen::DirChanged });
                }
            }
            // A pidfd polls readable once its process has exited: reported, and closed. The
            // pidfds were pushed in the slots' order.
            let mut ready = pidfds.iter();
            for slot in self.exits.iter_mut().filter(|slot| slot.is_some()) {
                if ready.next().is_some_and(|fd| fd.found() != PollEvents::empty()) {
                    if let Some((pid, _closed)) = slot.take() {
                        seen.push(Seen::Exited(pid));
                    }
                }
            }
            Ok(())
        }
    }
}
