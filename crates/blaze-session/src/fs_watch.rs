use std::ffi::CStr;
use std::fmt;
#[cfg(unix)]
use std::os::fd::OwnedFd;

use rustix::io::Errno;

pub(crate) const MAX_WATCHED_FDS: usize = if cfg!(windows) { 16 } else { 256 };

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct WatchToken(pub(crate) u32);

#[derive(Clone, Copy, Debug)]
pub(crate) struct WatchEvent {
    pub(crate) token: WatchToken,
    pub(crate) needs_rearm: bool,
}

impl WatchEvent {
    pub(crate) const EMPTY: Self = Self { token: WatchToken(0), needs_rearm: false };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ChangedToken {
    pub(crate) token: WatchToken,
}

impl ChangedToken {
    pub(crate) const EMPTY: Self = Self { token: WatchToken(0) };
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DebounceOpts {
    pub(crate) quiet_window_ns: u64,
    pub(crate) max_latency_ns: u64,
}

impl DebounceOpts {
    pub(crate) const DEFAULT: Self =
        Self { quiet_window_ns: 40_000_000, max_latency_ns: 250_000_000 };
}

pub(crate) struct WatchDebouncer {
    opts: DebounceOpts,
    pending: [Option<WatchToken>; MAX_WATCHED_FDS],
    first: Option<u64>,
    last: Option<u64>,
    overflowed: bool,
}

impl WatchDebouncer {
    pub(crate) fn new(opts: DebounceOpts) -> Self {
        Self { opts, pending: [None; MAX_WATCHED_FDS], first: None, last: None, overflowed: false }
    }

    pub(crate) fn next_deadline_ns(&self) -> Option<u64> {
        Some(
            self.first?
                .saturating_add(self.opts.max_latency_ns)
                .min(self.last?.saturating_add(self.opts.quiet_window_ns)),
        )
    }

    pub(crate) fn record(&mut self, event: WatchEvent, now: u64) {
        self.first.get_or_insert(now);
        self.last = Some(self.last.unwrap_or(now).max(now));
        if self.pending.iter().any(|slot| *slot == Some(event.token)) {
            return;
        }
        match self.pending.iter_mut().find(|slot| slot.is_none()) {
            Some(slot) => *slot = Some(event.token),
            None => self.overflowed = true,
        }
    }

    pub(crate) fn drain_ready(&mut self, now: u64, out: &mut [ChangedToken]) -> (usize, bool) {
        if self.next_deadline_ns().is_none_or(|deadline| now < deadline) {
            return (0, false);
        }
        let mut tokens: std::vec::Vec<_> =
            self.pending.iter_mut().filter_map(Option::take).collect();
        tokens.sort_unstable_by_key(|token| token.0);
        let overflowed = std::mem::take(&mut self.overflowed) || tokens.len() > out.len();
        self.first = None;
        self.last = None;
        let len = tokens.len().min(out.len());
        for (dst, token) in out.iter_mut().zip(tokens) {
            *dst = ChangedToken { token };
        }
        (len, overflowed)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum WatchError {
    TableFull {
        capacity: usize,
    },
    Sys {
        op: &'static str,
        errno: Errno,
    },
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Unsupported,
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TableFull { capacity } => write!(f, "watch table full ({capacity})"),
            Self::Sys { op, errno } => write!(f, "{op}: {errno}"),
            #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
            Self::Unsupported => f.write_str("file watcher unsupported on this platform"),
        }
    }
}

impl std::error::Error for WatchError {}

#[cfg(target_os = "linux")]
pub(crate) struct FsWatcher {
    fd: OwnedFd,
    entries: [Option<(i32, WatchToken)>; MAX_WATCHED_FDS],
    buf: [u8; 4096],
    offset: usize,
    filled: usize,
}

#[cfg(target_os = "linux")]
impl FsWatcher {
    pub(crate) fn new() -> Result<Self, WatchError> {
        use rustix::fs::inotify::{self, CreateFlags};
        let fd = inotify::init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC)
            .map_err(|errno| WatchError::Sys { op: "inotify_init1", errno })?;
        Ok(Self { fd, entries: [None; MAX_WATCHED_FDS], buf: [0; 4096], offset: 0, filled: 0 })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.iter().filter(|entry| entry.is_some()).count()
    }

    pub(crate) fn watch_path(&mut self, path: &CStr, token: WatchToken) -> Result<(), WatchError> {
        use rustix::fs::inotify::{self, WatchFlags as W};
        let slot = self
            .entries
            .iter()
            .position(|entry| entry.is_some_and(|(_, t)| t == token))
            .or_else(|| self.entries.iter().position(Option::is_none))
            .ok_or(WatchError::TableFull { capacity: MAX_WATCHED_FDS })?;
        let mask = W::MODIFY
            | W::CLOSE_WRITE
            | W::MOVED_FROM
            | W::MOVED_TO
            | W::DELETE
            | W::CREATE
            | W::DELETE_SELF
            | W::MOVE_SELF
            | W::ATTRIB;
        let wd = inotify::add_watch(&self.fd, path, mask)
            .map_err(|errno| WatchError::Sys { op: "inotify_add_watch", errno })?;
        if self
            .entries
            .iter()
            .any(|entry| entry.is_some_and(|(existing, owner)| existing == wd && owner != token))
        {
            return Err(WatchError::Sys { op: "inotify_add_watch(alias)", errno: Errno::EXIST });
        }
        if let Some((old, _)) = self.entries[slot] {
            if old != wd {
                let _ = inotify::remove_watch(&self.fd, old);
            }
        }
        self.entries[slot] = Some((wd, token));
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, token: WatchToken) -> bool {
        let Some(slot) =
            self.entries.iter().position(|entry| entry.is_some_and(|(_, t)| t == token))
        else {
            return false;
        };
        let Some((wd, _)) = self.entries[slot] else { return false };
        match rustix::fs::inotify::remove_watch(&self.fd, wd) {
            Ok(()) | Err(Errno::INVAL) => {
                self.entries[slot] = None;
                true
            }
            Err(_) => false,
        }
    }

    #[expect(unsafe_code, reason = "read_unaligned copies a bounds-checked inotify event header")]
    pub(crate) fn wait(
        &mut self,
        timeout: std::time::Duration,
        out: &mut [WatchEvent],
    ) -> Result<usize, WatchError> {
        use std::mem::size_of;
        if out.is_empty() {
            return Ok(0);
        }
        if self.offset == self.filled {
            let ts = rustix::time::Timespec {
                tv_sec: timeout.as_secs().try_into().unwrap_or(i64::MAX),
                tv_nsec: timeout.subsec_nanos().into(),
            };
            let mut fds = [rustix::event::PollFd::new(&self.fd, rustix::event::PollFlags::IN)];
            match rustix::event::poll(&mut fds, Some(&ts)) {
                Ok(0) => return Ok(0),
                Ok(_) => {}
                Err(errno) => return Err(WatchError::Sys { op: "poll(inotify)", errno }),
            }
            self.filled = rustix::io::read(&self.fd, &mut self.buf)
                .map_err(|errno| WatchError::Sys { op: "read(inotify)", errno })?;
            self.offset = 0;
            if self.filled == 0 {
                return Err(WatchError::Sys { op: "read(inotify EOF)", errno: Errno::IO });
            }
        }
        let mut count = 0;
        while self.offset < self.filled && count < out.len() {
            let remaining = &self.buf[self.offset..self.filled];
            if remaining.len() < size_of::<libc::inotify_event>() {
                return Err(WatchError::Sys { op: "inotify(short event)", errno: Errno::INVAL });
            }
            // SAFETY: bounds checked above; kernel event headers need not be aligned to a Rust reference.
            let ev = unsafe { remaining.as_ptr().cast::<libc::inotify_event>().read_unaligned() };
            let size = size_of::<libc::inotify_event>().saturating_add(ev.len as usize);
            if size > remaining.len() {
                return Err(WatchError::Sys { op: "inotify(short name)", errno: Errno::INVAL });
            }
            self.offset += size;
            if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                return Err(WatchError::Sys {
                    op: "inotify(queue overflow)",
                    errno: Errno::OVERFLOW,
                });
            }
            if let Some((_, token)) = self.entries.iter().flatten().find(|(wd, _)| *wd == ev.wd) {
                out[count] = WatchEvent {
                    token: *token,
                    needs_rearm: ev.mask
                        & (libc::IN_DELETE_SELF
                            | libc::IN_MOVE_SELF
                            | libc::IN_UNMOUNT
                            | libc::IN_IGNORED)
                        != 0,
                };
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(target_os = "macos")]
pub(crate) struct FsWatcher {
    queue: OwnedFd,
    entries: [Option<(OwnedFd, WatchToken)>; MAX_WATCHED_FDS],
}

#[cfg(target_os = "macos")]
impl FsWatcher {
    pub(crate) fn new() -> Result<Self, WatchError> {
        let queue = rustix::event::kqueue::kqueue()
            .map_err(|errno| WatchError::Sys { op: "kqueue", errno })?;
        Ok(Self { queue, entries: std::array::from_fn(|_| None) })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.iter().filter(|entry| entry.is_some()).count()
    }

    #[expect(
        unsafe_code,
        reason = "open returns an owned descriptor; kevent registers it while it is live"
    )]
    pub(crate) fn watch_path(&mut self, path: &CStr, token: WatchToken) -> Result<(), WatchError> {
        use rustix::event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents};
        use std::os::fd::{AsRawFd, FromRawFd};
        let slot = self
            .entries
            .iter()
            .position(|entry| entry.as_ref().is_some_and(|(_, t)| *t == token))
            .or_else(|| self.entries.iter().position(Option::is_none))
            .ok_or(WatchError::TableFull { capacity: MAX_WATCHED_FDS })?;
        // SAFETY: the path is a live NUL-terminated string.
        let raw = unsafe { libc::open(path.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
        if raw < 0 {
            let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            return Err(WatchError::Sys {
                op: "open(O_EVTONLY)",
                errno: Errno::from_raw_os_error(errno),
            });
        }
        // SAFETY: open returned this newly owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let notes = VnodeEvents::WRITE
            | VnodeEvents::RENAME
            | VnodeEvents::ATTRIBUTES
            | VnodeEvents::EXTEND
            | VnodeEvents::DELETE
            | VnodeEvents::REVOKE;
        let change = Event::new(
            EventFilter::Vnode { vnode: fd.as_raw_fd(), flags: notes },
            EventFlags::ADD | EventFlags::CLEAR | EventFlags::ENABLE | EventFlags::RECEIPT,
            std::ptr::null_mut(),
        );
        let mut receipt = [std::mem::MaybeUninit::uninit()];
        // SAFETY: fd remains owned by the watcher until the queue registration is removed.
        let events = unsafe {
            rustix::event::kqueue::kevent(
                &self.queue,
                &[change],
                &mut receipt,
                Some(std::time::Duration::ZERO),
            )
        }
        .map_err(|errno| WatchError::Sys { op: "kevent(register)", errno })?;
        if events.len() != 1 || !events[0].flags().contains(EventFlags::ERROR) {
            return Err(WatchError::Sys { op: "kevent(receipt)", errno: Errno::IO });
        }
        if events[0].data() != 0 {
            return Err(WatchError::Sys {
                op: "kevent(vnode)",
                errno: Errno::from_raw_os_error(events[0].data() as i32),
            });
        }
        self.entries[slot] = Some((fd, token));
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, token: WatchToken) -> bool {
        let Some(slot) =
            self.entries.iter().position(|entry| entry.as_ref().is_some_and(|(_, t)| *t == token))
        else {
            return false;
        };
        self.entries[slot] = None;
        true
    }

    #[expect(unsafe_code, reason = "kevent polls only the watcher's live vnode descriptors")]
    pub(crate) fn wait(
        &mut self,
        timeout: std::time::Duration,
        out: &mut [WatchEvent],
    ) -> Result<usize, WatchError> {
        use rustix::event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents};
        use std::os::fd::AsRawFd;
        if out.is_empty() {
            return Ok(0);
        }
        let mut raw: [std::mem::MaybeUninit<Event>; 64] = [std::mem::MaybeUninit::uninit(); 64];
        // SAFETY: all registered vnode descriptors remain owned by self.entries.
        let cap = out.len().min(raw.len());
        let events = unsafe {
            rustix::event::kqueue::kevent(&self.queue, &[], &mut raw[..cap], Some(timeout))
        }
        .map_err(|errno| WatchError::Sys { op: "kevent(wait)", errno })?;
        let mut count = 0;
        for event in events {
            let EventFilter::Vnode { vnode, flags } = event.filter() else {
                return Err(WatchError::Sys { op: "kevent(filter)", errno: Errno::IO });
            };
            if event.flags().contains(EventFlags::ERROR) {
                return Err(WatchError::Sys { op: "kevent(vnode)", errno: Errno::IO });
            }
            if let Some((_, token)) =
                self.entries.iter().flatten().find(|(fd, _)| fd.as_raw_fd() == vnode)
            {
                out[count] = WatchEvent {
                    token: *token,
                    needs_rearm: flags.intersects(
                        VnodeEvents::RENAME | VnodeEvents::DELETE | VnodeEvents::REVOKE,
                    ) || event.flags().contains(EventFlags::EOF),
                };
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(windows)]
pub(crate) struct FsWatcher {
    // ponytail: bounded metadata polling avoids another watcher dependency; replace with
    // ReadDirectoryChangesW if edits preserving both timestamp and length must be detected.
    entries: std::vec::Vec<(std::path::PathBuf, WatchToken, Option<(std::time::SystemTime, u64)>)>,
}

#[cfg(windows)]
impl FsWatcher {
    pub(crate) fn new() -> Result<Self, WatchError> {
        Ok(Self { entries: std::vec::Vec::new() })
    }
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn watch_path(&mut self, path: &CStr, token: WatchToken) -> Result<(), WatchError> {
        let path = std::path::PathBuf::from(String::from_utf8_lossy(path.to_bytes()).into_owned());
        let metadata = std::fs::metadata(&path).map_err(|error| WatchError::Sys {
            op: "metadata(watch)",
            errno: Errno::from_raw_os_error(error.raw_os_error().unwrap_or(1)),
        })?;
        let stamp = metadata.modified().ok().map(|modified| (modified, metadata.len()));
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.1 == token) {
            *entry = (path, token, stamp);
        } else {
            if self.entries.len() >= MAX_WATCHED_FDS {
                return Err(WatchError::TableFull { capacity: MAX_WATCHED_FDS });
            }
            self.entries.push((path, token, stamp));
        }
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, token: WatchToken) -> bool {
        if let Some(index) = self.entries.iter().position(|entry| entry.1 == token) {
            self.entries.remove(index);
            true
        } else {
            false
        }
    }

    pub(crate) fn wait(
        &mut self,
        _: std::time::Duration,
        out: &mut [WatchEvent],
    ) -> Result<usize, WatchError> {
        let mut count = 0;
        for (path, token, previous) in &mut self.entries {
            let current = match std::fs::metadata(&*path) {
                Ok(meta) => meta.modified().ok().map(|modified| (modified, meta.len())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(WatchError::Sys {
                        op: "metadata(watch)",
                        errno: Errno::from_raw_os_error(error.raw_os_error().unwrap_or(1)),
                    });
                }
            };
            if *previous != current {
                if count == out.len() {
                    return Err(WatchError::TableFull { capacity: out.len() });
                }
                out[count] = WatchEvent { token: *token, needs_rearm: current.is_none() };
                *previous = current;
                count += 1;
            }
        }
        Ok(count)
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub(crate) struct FsWatcher;

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
impl FsWatcher {
    pub(crate) fn new() -> Result<Self, WatchError> {
        Err(WatchError::Unsupported)
    }
    pub(crate) fn len(&self) -> usize {
        0
    }
    pub(crate) fn watch_path(&mut self, _: &CStr, _: WatchToken) -> Result<(), WatchError> {
        Err(WatchError::Unsupported)
    }
    pub(crate) fn unwatch(&mut self, _: WatchToken) -> bool {
        false
    }
    pub(crate) fn wait(
        &mut self,
        _: std::time::Duration,
        _: &mut [WatchEvent],
    ) -> Result<usize, WatchError> {
        Err(WatchError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::{ChangedToken, DebounceOpts, WatchDebouncer, WatchEvent, WatchToken};

    #[test]
    fn coalesces_bursts_in_token_order_and_bounds_latency() {
        let mut debouncer = WatchDebouncer::new(DebounceOpts::DEFAULT);
        for token in [9, 2, 9] {
            debouncer
                .record(WatchEvent { token: WatchToken(token), needs_rearm: false }, token as u64);
        }
        assert_eq!(debouncer.next_deadline_ns(), Some(40_000_009));
        let mut batch = [ChangedToken::EMPTY; 2];
        assert_eq!(debouncer.drain_ready(40_000_008, &mut batch), (0, false));
        assert_eq!(debouncer.drain_ready(40_000_009, &mut batch), (2, false));
        assert_eq!([batch[0].token.0, batch[1].token.0], [2, 9]);
        assert_eq!(debouncer.next_deadline_ns(), None);
    }

    #[test]
    fn reports_overflow_instead_of_silently_dropping_a_watch() {
        let mut debouncer = WatchDebouncer::new(DebounceOpts::DEFAULT);
        for token in 0..3 {
            debouncer.record(WatchEvent { token: WatchToken(token), needs_rearm: false }, 0);
        }
        let mut batch = [ChangedToken::EMPTY; 2];
        assert_eq!(debouncer.drain_ready(40_000_000, &mut batch), (2, true));
    }
}
