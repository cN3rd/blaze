use std::{
    collections::VecDeque,
    ffi::CStr,
    fmt,
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::Duration,
};

use notify::{
    Event, EventKind, RecursiveMode, Watcher,
    event::{ModifyKind, RenameMode},
};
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

#[derive(Debug)]
pub(crate) enum WatchError {
    TableFull { capacity: usize },
    Sys { op: &'static str, errno: Errno },
    Notify(notify::Error),
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TableFull { capacity } => write!(f, "watch table full ({capacity})"),
            Self::Sys { op, errno } => write!(f, "{op}: {errno}"),
            Self::Notify(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WatchError {}

pub(crate) struct FsWatcher {
    watcher: notify::RecommendedWatcher,
    events: Receiver<notify::Result<Event>>,
    entries: Vec<(PathBuf, WatchToken)>,
    pending: VecDeque<WatchEvent>,
}

impl FsWatcher {
    pub(crate) fn new() -> Result<Self, WatchError> {
        let (tx, events) = mpsc::channel();
        let watcher = notify::recommended_watcher(tx).map_err(WatchError::Notify)?;
        Ok(Self { watcher, events, entries: Vec::new(), pending: VecDeque::new() })
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn watch_path(&mut self, path: &CStr, token: WatchToken) -> Result<(), WatchError> {
        let path = watch_path(path);
        let old = self.entries.iter().position(|(_, current)| *current == token);
        if old.is_none() && self.entries.len() >= MAX_WATCHED_FDS {
            return Err(WatchError::TableFull { capacity: MAX_WATCHED_FDS });
        }
        if let Some(index) = old {
            let _ = self.watcher.unwatch(&self.entries[index].0);
        }
        self.watcher.watch(&path, RecursiveMode::NonRecursive).map_err(|error| {
            if matches!(error.kind, notify::ErrorKind::PathNotFound)
                || matches!(&error.kind, notify::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::NotFound)
            {
                WatchError::Sys { op: "watch", errno: Errno::NOENT }
            } else {
                WatchError::Notify(error)
            }
        })?;
        if let Some(index) = old {
            self.entries[index] = (path, token);
        } else {
            self.entries.push((path, token));
        }
        Ok(())
    }

    pub(crate) fn unwatch(&mut self, token: WatchToken) -> bool {
        let Some(index) = self.entries.iter().position(|(_, current)| *current == token) else {
            return false;
        };
        if let Err(error) = self.watcher.unwatch(&self.entries[index].0)
            && !matches!(
                error.kind,
                notify::ErrorKind::WatchNotFound | notify::ErrorKind::PathNotFound
            )
        {
            return false;
        }
        self.entries.swap_remove(index);
        true
    }

    pub(crate) fn wait(
        &mut self,
        timeout: Duration,
        out: &mut [WatchEvent],
    ) -> Result<usize, WatchError> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pending.is_empty() {
            match self.events.recv_timeout(timeout) {
                Ok(event) => self.record(event.map_err(WatchError::Notify)?)?,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(0),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(WatchError::Notify(notify::Error::generic("watcher disconnected")));
                }
            }
        }
        loop {
            match self.events.try_recv() {
                Ok(event) => self.record(event.map_err(WatchError::Notify)?)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    return Err(WatchError::Notify(notify::Error::generic("watcher disconnected")));
                }
            }
            if self.pending.len() >= out.len() {
                break;
            }
        }
        let count = out.len().min(self.pending.len());
        for slot in &mut out[..count] {
            *slot = self.pending.pop_front().expect("count bounded by pending events");
        }
        Ok(count)
    }

    fn record(&mut self, event: Event) -> Result<(), WatchError> {
        if event.need_rescan() {
            return Err(WatchError::Notify(notify::Error::generic(
                "watch events lost; rescan required",
            )));
        }
        let rearm = matches!(
            event.kind,
            EventKind::Remove(_)
                | EventKind::Modify(ModifyKind::Name(RenameMode::From | RenameMode::Both))
        );
        for (path, token) in &self.entries {
            let exact = event.paths.iter().any(|changed| changed == path);
            if exact || event.paths.iter().any(|changed| changed.parent() == Some(path.as_path())) {
                self.pending.push_back(WatchEvent { token: *token, needs_rearm: exact && rearm });
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn watch_path(path: &CStr) -> PathBuf {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    PathBuf::from(OsStr::from_bytes(path.to_bytes()))
}

#[cfg(not(unix))]
fn watch_path(path: &CStr) -> PathBuf {
    PathBuf::from(String::from_utf8_lossy(path.to_bytes()).into_owned())
}

#[cfg(test)]
mod tests {
    use super::{ChangedToken, DebounceOpts, FsWatcher, WatchDebouncer, WatchEvent, WatchToken};
    use notify::{
        Event, EventKind,
        event::{ModifyKind, RenameMode},
    };
    use std::path::PathBuf;

    #[cfg(target_os = "linux")]
    #[test]
    fn replaced_file_can_be_rearmed_and_watched_again() {
        use std::{ffi::CString, fs, time::Duration};
        let dir = std::env::temp_dir().join(format!("blaze-notify-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("create watcher directory");
        let path = dir.join("main.rs");
        let next = dir.join("next.rs");
        fs::write(&path, "old").expect("write original");
        let mut watcher = FsWatcher::new().expect("watcher");
        let cpath = CString::new(path.to_str().expect("utf8 path")).expect("path");
        watcher.watch_path(&cpath, WatchToken(7)).expect("watch original");
        fs::write(&next, "new").expect("write replacement");
        fs::rename(&next, &path).expect("replace watched file");
        let mut events = [WatchEvent::EMPTY; 8];
        let mut saw_rearm = false;
        for _ in 0..20 {
            let count = watcher.wait(Duration::from_millis(100), &mut events).expect("event");
            saw_rearm |= events[..count]
                .iter()
                .any(|event| event.needs_rearm && event.token == WatchToken(7));
            if saw_rearm {
                break;
            }
        }
        assert!(saw_rearm, "replacement must trigger a rearm");
        watcher.watch_path(&cpath, WatchToken(7)).expect("rearm replacement");
        while watcher.wait(Duration::ZERO, &mut events).expect("drain") != 0 {}
        fs::write(&path, "edited").expect("edit replacement");
        let mut saw_edit = false;
        for _ in 0..20 {
            let count = watcher.wait(Duration::from_millis(100), &mut events).expect("event");
            saw_edit |= events[..count].iter().any(|event| event.token == WatchToken(7));
            if saw_edit {
                break;
            }
        }
        assert!(saw_edit, "rearmed watch must see edits");
        drop(watcher);
        fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn rename_rearms_only_the_exact_watch_not_its_parent() {
        let mut watcher = FsWatcher::new().expect("watcher");
        watcher.entries = vec![
            (PathBuf::from("/workspace/src"), WatchToken(1)),
            (PathBuf::from("/workspace/src/main.rs"), WatchToken(2)),
        ];
        watcher
            .record(
                Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
                    .add_path(PathBuf::from("/workspace/src/main.rs")),
            )
            .expect("record");
        let events: Vec<_> = watcher.pending.drain(..).collect();
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].token.0, events[0].needs_rearm), (1, false));
        assert_eq!((events[1].token.0, events[1].needs_rearm), (2, true));
    }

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
