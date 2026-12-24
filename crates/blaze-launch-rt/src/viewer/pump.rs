//! The viewer's state machine: which runs and builds it knows, who watches, and when it must
//! drain the rings. Events in (a viewer joined or left, the runs directory changed, a listing,
//! a ring attached, a build read, a run's process exited, the clock), [`Action`]s out (list the
//! directory, attach a ring, read a build, watch a process, delete a dead run's files, send a
//! frame, stop). It does no IO and reads no clock: the driver (`viewer.rs`) waits on the
//! descriptors and on [`Pump::next_deadline`], and carries the actions out.
//!
//! THE FLOOR (rule 67). Idle, the viewer makes no wakeup at all: with no viewer there is no
//! timer, so the only deadlines are the idle expiry and a dead run's file collection, one each
//! and once; with a viewer and no live ring there is no deadline. The one timer is the drain
//! tick, armed exactly while a viewer is connected and some run's ring may still hold events
//! (it is live, or dead and not yet drained), at [`TICK`] (16 ms, one frame of a 60 Hz display:
//! the page cannot show a batch sooner, and the events wait in the ring meanwhile), and at once
//! again when a drain filled its bound. A ring is shared memory a program writes without a
//! system call, so no descriptor says it advanced: the tick is the one way to see it, and it
//! runs only while someone looks.

#![blaze::sans_io]
#![deny(blaze::sans_io_core)]

use blaze_own::cap::VecCompat;
use core::time::Duration;

use blaze_own::{Alloc, cap::{String, Vec}};

use crate::guarded::{Covariant, Guarded, guard, write_fmt};

use super::resources::push_json_text;

/// The drain tick while a viewer watches a run that may have events.
pub(super) const TICK: Duration = Duration::from_millis(16);

/// A binary batch frame's first byte (`site/explore/main.ts` parses it).
pub(super) const BIN_EVENT_MAGIC: u8 = b'B';

/// A binary batch frame's version.
pub(super) const BIN_EVENT_VERSION: u8 = 1;

/// The bytes of one telemetry event in a batch.
pub(super) const EVENT_BYTES: usize = 64;

/// A ring's counters, as `/api/runs` shows them.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct RingStats {
    pub cap: u32,
    pub pushed: u64,
    pub popped: u64,
    pub dropped: u64,
    pub shadow_overflows: u64,
    pub unwound_spans: u64,
}

/// A run's telemetry ring, as the core reads it: shared memory, no system call (the driver's
/// is a mapped `.telem` file, the simulation's a queue).
pub(super) trait Ring {
    /// Pops up to `most` events, each appended to `into` as its [`EVENT_BYTES`]; how many.
    fn drain_into(&mut self, most: usize, into: &mut Vec<u8>) -> usize;
    /// Its counters now.
    fn stats(&self) -> RingStats;
}

/// A viewer's connection, the driver's number for it.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub(super) struct ConnId(pub u64);

/// What `<run_id>.meta` says (`blaze-launcher` writes it before the ring): `pid=`, `package=`,
/// `started_ms=` and `slot=<id>:<name>` lines.
pub(super) struct RunMeta {
    /// 0 when the file says none: the run is then taken as live until it is collected by hand.
    pub pid: u32,
    pub package: String,
    pub started_ms: u64,
    /// By slot id, each once (the last line for an id wins).
    pub slots: Vec<(u32, String)>,
}

impl<'a> RunMeta {
    /// The meta of run `stem` from the file's `text`; for a field the text lacks (or no text:
    /// the file is missing), the package is the stem and the start `now_ms`.
    pub(super) fn parse(text: Option<&str>, stem: &str, now_ms: u64, alloc: Alloc<'a>) -> RunMeta {
        {
            let mut meta = RunMeta {
                pid: 0,
                package: String::from(stem),
                started_ms: now_ms,
                slots: Covariant::new(Vec::new(), alloc),
            };
            let mut slots = Vec::new();
            for (line_no, line) in text.unwrap_or("").lines().enumerate() {
                if let Some(value) = line.strip_prefix("pid=") {
                    if let Ok(pid) = value.trim().parse::<u32>() {
                        meta.pid = pid;
                    }
                } else if let Some(value) = line.strip_prefix("package=") {
                    meta.package = String::from(value.trim());
                } else if let Some(value) = line.strip_prefix("started_ms=") {
                    if let Ok(at) = value.trim().parse::<u64>() {
                        meta.started_ms = at;
                    }
                } else if let Some((id, name)) = line.strip_prefix("slot=").and_then(|value| value.split_once(':')) {
                    if let Ok(id) = id.trim().parse::<u32>() {
                        slots.push((id, line_no, name.trim()));
                    }
                }
            }
            // Sort borrowed names once, then own only the last name for each id.
            slots.as_mut_slice().sort_unstable_by_key(|&(id, line_no, _)| (id, line_no));
            for (at, &(id, _, name)) in slots.as_slice().iter().enumerate() {
                if slots.as_slice().get(at + 1).is_some_and(|next| next.0 == id) {
                    continue;
                }
                meta.slots.push((id, String::from(name)));
            }
            meta
        }
    }
}

/// One entry of a runs-directory listing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Listed<'n> {
    pub name: &'n str,
    /// Its modification time (nanoseconds since the epoch, as the file system says): a build
    /// is read again when it changes.
    pub modified: u64,
}

/// The core's bounds and periods.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Config {
    /// With no viewer and no live run this long, the viewer stops (rule 70).
    pub idle_expiry: Duration,
    /// The drain tick ([`TICK`]).
    pub tick: Duration,
    /// A dead run's `.telem` and `.meta` are deleted this long after its process exited.
    pub collect_after: Duration,
    /// A ring that does not attach yet is tried again this long after.
    pub attach_wait: Duration,
    /// ... at most this many times, then reported.
    pub attach_tries: u32,
    /// The most events one run's drain takes per tick.
    pub drain_most: usize,
    /// The most runs tracked, and the most builds.
    pub runs_most: usize,
    pub builds_most: usize,
    /// Every this many ticks the runs list (with the rings' counters) is sent again.
    pub runs_every: u32,
}

impl Config {
    /// The viewer's: 16 ms ticks, 256 events a run a tick, 64 runs and 64 builds, files
    /// collected 15 s after their run, a ring attached within 25 tries 20 ms apart (half a
    /// second: `MappedRing::create` publishes a file in three steps, and nothing says when the
    /// last is done), the runs list sent again every 32 ticks (about twice a second).
    pub(super) fn new(idle_expiry: Duration) -> Config {
        Config {
            idle_expiry,
            tick: TICK,
            collect_after: Duration::from_secs(15),
            attach_wait: Duration::from_millis(20),
            attach_tries: 25,
            drain_most: 256,
            runs_most: 64,
            builds_most: 64,
            runs_every: 32,
        }
    }
}

/// What the driver is asked to do.
pub(super) enum Action<'a> {
    /// List the runs directory and answer [`Pump::listed`].
    ListDir,
    /// Attach `<stem>.telem` and read `<stem>.meta`; answer [`Pump::attached`] or
    /// [`Pump::attach_failed`].
    Attach { stem: Guarded<'a, String> },
    /// Read the build `<name>`; answer [`Pump::build_read`].
    ReadBuild { name: Guarded<'a, String>, modified: u64 },
    /// Watch process `pid` for its exit; answer [`Pump::exited`] when it exits (at once if it
    /// is gone already) or [`Pump::watch_failed`].
    WatchExit { pid: u32 },
    /// Delete `<stem>.telem` and `<stem>.meta`: its run is dead and collected.
    Remove { stem: Guarded<'a, String> },
    /// A text frame to one viewer.
    SendText { to: ConnId, text: Guarded<'a, String> },
    /// A text frame to every viewer.
    BroadcastText { text: Guarded<'a, String> },
    /// A binary frame to every viewer.
    BroadcastBinary { bytes: Guarded<'a, Vec<u8>> },
    /// Something refused, for the viewer's log.
    Report { error: PumpError<'a> },
    /// The idle expiry passed: stop serving.
    Stop,
}

/// What the core refused, by what it is about.
#[derive(Debug)]
pub(super) enum PumpError<'a> {
    /// `<stem>.telem` did not attach in `tries` tries; `why` is the last refusal.
    AttachRefused { stem: Guarded<'a, String>, tries: u32, why: Guarded<'a, String> },
    /// Run `stem`'s process `pid` could not be watched for its exit: `errno`. The run stays
    /// live (nothing says it ended), so the viewer does not expire while it is listed.
    WatchRefused { stem: Guarded<'a, String>, pid: u32, errno: u16, name: &'static str },
    /// The runs directory holds more runs than [`Config::runs_most`]: `stem` is not tracked.
    TooManyRuns { stem: Guarded<'a, String> },
    /// ... or more builds than [`Config::builds_most`]: `name` is not read.
    TooManyBuilds { name: Guarded<'a, String> },
}

impl core::fmt::Display for PumpError<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            PumpError::AttachRefused { stem, tries, why } => {
                write!(f, "blaze viewer: {stem}.telem did not attach in {tries} tries: {why}")
            }
            PumpError::WatchRefused { stem, pid, errno, name } => {
                write!(f, "blaze viewer: run {stem}: cannot watch process {pid} for its exit: {name} ({errno})")
            }
            PumpError::TooManyRuns { stem } => write!(f, "blaze viewer: run {stem}: over the bound of runs tracked"),
            PumpError::TooManyBuilds { name } => write!(f, "blaze viewer: build {name}: over the bound of builds read"),
        }
    }
}

struct Run<R> {
    id: String,
    meta: RunMeta,
    ring: R,
    alive: bool,
    /// Its `run_ended` is sent (or there was no viewer to send it to): nothing is drained.
    ended: bool,
    dead_since: Option<Duration>,
}

struct Build {
    name: String,
    modified: u64,
    json: String,
}

/// A ring to attach: `tries` made so far, the next at `at` (`None`: an [`Action::Attach`] is
/// out).
struct Attaching {
    stem: String,
    tries: u32,
    at: Option<Duration>,
}

/// The listing in flight: none, one, or one and another wanted after it (a change seen while
/// one was out, however many: they coalesce).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Listing {
    Idle,
    Out,
    OutAgain,
}

/// The core. `R` is the ring the driver attaches.
pub(super) struct Pump<'a, R: Ring> {
    alloc: Alloc<'a>,
    config: Config,
    now: Duration,
    /// By id.
    runs: Vec<Run<R>>,
    /// By name.
    builds: Vec<Build>,
    viewers: Vec<ConnId>,
    attaching: Vec<Attaching>,
    listing: Listing,
    next_tick: Option<Duration>,
    idle_since: Option<Duration>,
    ticks: u32,
    stopped: bool,
    actions: Vec<Action<'a>>,
    runs_changed: bool,
    builds_changed: bool,
    scratch: Vec<u8>,
}

impl<'a, R: Ring> Pump<'a, R> {
    /// A viewer that knows nothing yet at `now`: its first action lists the directory.
    pub(super) fn new(config: Config, now: Duration, alloc: Alloc<'a>) -> Pump<'a, R> {
        let mut pump = Pump {
            alloc,
            config,
            now,
            runs: Covariant::new(Vec::new(), alloc),
            builds: Covariant::new(Vec::new(), alloc),
            viewers: Vec::new(),
            attaching: Covariant::new(Vec::new(), alloc),
            listing: Listing::Idle,
            next_tick: None,
            idle_since: None,
            ticks: 0,
            stopped: false,
            actions: Covariant::new(Vec::new(), alloc),
            runs_changed: false,
            builds_changed: false,
            scratch: Vec::new(),
        };
        pump.dir_changed();
        pump.settle();
        pump
    }

    /// Emit each full snapshot once after its batch of changes. Queuing every
    /// intermediate prefix would retain quadratic bytes until the next take.
    pub(super) fn take_actions(&mut self) -> Vec<Action<'a>> {
        { 
            if self.runs_changed {
                let text = self.runs_json();
                self.actions.push(Action::BroadcastText { text });
                self.runs_changed = false;
            }
            if self.builds_changed {
                let text = self.builds_json();
                self.actions.push(Action::BroadcastText { text });
                self.builds_changed = false;
            }
        }
        blaze_own::replace_linear(&mut self.actions, Vec::new())
    }

    /// Whether actions are waiting to be taken.
    pub(super) fn has_actions(&self) -> bool {
        self.runs_changed || self.builds_changed || !self.actions.is_empty()
    }

    /// When the driver must call [`Pump::advance`] next, if nothing else happens first:
    /// `None` for never (a viewer is connected and no ring is live).
    pub(super) fn next_deadline(&self) -> Option<Duration> {
        let mut next = self.next_tick;
        let mut take = |at: Duration| next = Some(next.map_or(at, |next: Duration| next.min(at)));
        for attaching in self.attaching.iter() {
            if let Some(at) = attaching.at {
                take(at);
            }
        }
        for run in self.runs.iter() {
            if let Some(dead) = run.dead_since {
                take(dead.saturating_add(self.config.collect_after));
            }
        }
        if let Some(idle) = self.idle_since.filter(|_| !self.stopped) {
            take(idle.saturating_add(self.config.idle_expiry));
        }
        next
    }

    /// Whether the drain tick is armed (the one timer): the simulation's question (the driver
    /// asks [`Pump::next_deadline`]).
    #[cfg(test)]
    pub fn ticking(&self) -> bool {
        self.next_tick.is_some()
    }

    /// The viewers connected.
    pub(super) fn viewers(&self) -> usize {
        self.viewers.len()
    }

    /// Whether it asked to stop.
    pub(super) fn stopped(&self) -> bool {
        self.stopped
    }

    /// Timestamp ready events after a potentially long wait, before handling them.
    /// Timers run separately so a simultaneous viewer join can cancel expiry.
    pub(super) fn woke(&mut self, now: Duration) {
        self.now = self.now.max(now);
    }

    /// The clock is at `now`: what is due runs (attach retries, the tick, collection, expiry).
    pub(super) fn advance(&mut self, now: Duration) {
        { 
            self.woke(now);
            let now = self.now;
            for attaching in self.attaching.iter_mut() {
                if attaching.at.is_some_and(|at| at <= now) {
                    attaching.at = None;
                    let stem = String::from(attaching.stem.as_str());
                    self.actions.push(Action::Attach { stem });
                }
            }
            if self.next_tick.is_some_and(|at| at <= now) {
                self.tick();
            }
            let collect_after = self.config.collect_after;
            let runs = &mut self.runs;
            let before = runs.len();
            let actions = &mut self.actions;
            let owner = self.alloc;
            runs.retain_mut(|run| {
                if run.dead_since.is_some_and(|dead| dead.saturating_add(collect_after) <= now) {
                    let stem = core::mem::replace(&mut run.id, String::new());
                    actions.push(Action::Remove { stem });
                    false
                } else {
                    true
                }
            });
            if before != runs.len() {
                self.runs_changed = true;
            }
            self.settle();
        }
    }

    /// Viewer `conn` connected (its handshake is out): it is sent the runs and the builds. The
    /// first viewer drops what the rings hold, so a view starts live, as the viewer always
    /// has (with nobody watching the events went nowhere).
    pub(super) fn viewer_joined(&mut self, conn: ConnId) {
        { 
            if self.viewers.is_empty() {
                for run in self.runs.iter_mut().filter(|run| !run.ended) {
                    let cap = usize::try_from(run.ring.stats().cap).unwrap_or(usize::MAX);
                    let mut dropped = 0;
                    // At most a ring's worth: a writer faster than the drop cannot hold it here.
                    while dropped < cap {
                        self.scratch.clear();
                        let took = run.ring.drain_into(self.config.drain_most, &mut self.scratch);
                        dropped += took;
                        if took < self.config.drain_most {
                            break;
                        }
                    }
                    self.scratch.clear();
                }
            }
            self.viewers.push(conn);
            let runs = self.runs_json();
            self.actions.push(Action::SendText { to: conn, text: runs });
            let builds = self.builds_json();
            self.actions.push(Action::SendText { to: conn, text: builds });
            self.settle();
        }
    }

    /// Viewer `conn` is gone.
    pub(super) fn viewer_left(&mut self, conn: ConnId) {
        let viewers = &mut self.viewers;
        viewers.retain_mut(|id| *id != conn);
        self.settle();
    }

    /// The runs directory changed: one listing is asked, or, with one out, one more after it.
    pub(super) fn dir_changed(&mut self) {
        { 
            self.listing = match self.listing {
                Listing::Idle => {
                    self.actions.push(Action::ListDir);
                    Listing::Out
                }
                Listing::Out | Listing::OutAgain => Listing::OutAgain,
            };
        }
    }

    /// The listing asked: new and changed builds are read, new rings attached.
    pub(super) fn listed(&mut self, entries: &[Listed<'_>]) {
        { 
            // Reads are answered only after this listing returns.
            let mut room = self.config.builds_most.saturating_sub(self.builds.len());
            for entry in entries {
                if entry.name.ends_with(".build.json") {
                    let found = self.builds.binary_search_by(|build| build.name.as_str().cmp(entry.name));
                    let read = match found {
                        Ok(at) => self.builds.get(at).is_some_and(|build| build.modified != entry.modified),
                        Err(_) if room != 0 => {
                            room -= 1;
                            true
                        }
                        Err(_) => {
                            let name = String::from(entry.name);
                            self.actions.push(Action::Report { error: PumpError::TooManyBuilds { name } });
                            false
                        }
                    };
                    if read {
                        let name = String::from(entry.name);
                        self.actions.push(Action::ReadBuild { name, modified: entry.modified });
                    }
                    continue;
                }
                let Some(stem) = entry.name.strip_suffix(".telem") else {
                    continue;
                };
                if self.run_at(stem).is_ok() || self.attaching.iter().any(|it| it.stem.as_str() == stem) {
                    continue;
                }
                if self.runs.len() + self.attaching.len() >= self.config.runs_most {
                    let stem = String::from(stem);
                    self.actions.push(Action::Report { error: PumpError::TooManyRuns { stem } });
                    continue;
                }
                self.actions.push(Action::Attach { stem: String::from(stem) });
                let stem = String::from(stem);
                self.attaching.push(Attaching { stem, tries: 0, at: None });
            }
            self.listing = match self.listing {
                Listing::OutAgain => {
                    self.actions.push(Action::ListDir);
                    Listing::Out
                }
                Listing::Idle | Listing::Out => Listing::Idle,
            };
            self.settle();
        }
    }

    /// The build `name` as read at `modified`: kept and sent when it is one JSON object. A
    /// file read half-written is not kept, and is read again at the next change (the writer,
    /// `own_process.rs`, publishes by rename, so a reader sees all or nothing).
    pub(super) fn build_read(&mut self, name: &str, modified: u64, bytes: &[u8]) {
        { 
            let Ok(text) = core::str::from_utf8(bytes) else {
                return;
            };
            let text = text.trim();
            if !(text.starts_with('{') && text.ends_with('}')) {
                return;
            }
            let json = String::from(text);
            match self.builds.binary_search_by(|build| build.name.as_str().cmp(name)) {
                Ok(at) => {
                    if let Some(build) = self.builds.get_mut(at) {
                        build.modified = modified;
                        build.json = json;
                    }
                }
                Err(at) => {
                    let name = String::from(name);
                    // A reply from an earlier listing can arrive after a later
                    // listing filled the last slot. Updates still fit above.
                    if self.builds.len() >= self.config.builds_most {
                        self.actions.push(Action::Report { error: PumpError::TooManyBuilds { name } });
                        return;
                    }
                    self.builds.insert(at, Build { name, modified, json });
                }
            }
            self.builds_changed = true;
        }
    }

    /// `<stem>.telem` attached as `ring`, its meta `meta`: tracked, announced, and its process
    /// watched.
    pub(super) fn attached(&mut self, stem: &str, ring: R, meta: RunMeta) {
        { let alloc = self.alloc;
            let attaching = &mut self.attaching;
            attaching.retain_mut(|entry| entry.stem.as_str() != stem);
            let Err(at) = self.run_at(stem) else {
                return;
            };
            if meta.pid != 0 {
                self.actions.push(Action::WatchExit { pid: meta.pid });
            }
            let id = String::from(stem);
            self.runs.insert(at, Run { id, meta, ring, alive: true, ended: false, dead_since: None });
            let mut text = String::new();
            text.push_str(r#"{"type":"run_started","run":"#);
            if let Some(run) = self.runs.get(at) {
                write_run(&mut text, run, alloc);
            }
            text.push('}');
            self.actions.push(Action::BroadcastText { text });
            self.runs_changed = true;
            self.settle();
        }
    }

    /// `<stem>.telem` did not attach (`why`): tried again after [`Config::attach_wait`], or
    /// reported after [`Config::attach_tries`] (and tried again at the next listing).
    pub(super) fn attach_failed(&mut self, stem: &str, why: &str) {
        { 
            let Some(at) = self.attaching.iter().position(|it| it.stem.as_str() == stem) else {
                return;
            };
            let wait = self.config.attach_wait;
            let most = self.config.attach_tries;
            let now = self.now;
            let Some(attaching) = self.attaching.get_mut(at) else {
                return;
            };
            attaching.tries = attaching.tries.saturating_add(1);
            if attaching.tries < most {
                attaching.at = Some(now.saturating_add(wait));
            } else {
                let attaching = self.attaching.remove(at);
                let why = String::from(why);
                let stem = attaching.stem;
                let error = PumpError::AttachRefused { stem, tries: attaching.tries, why };
                self.actions.push(Action::Report { error });
            }
            self.settle();
        }
    }

    /// Process `pid` exited: its runs are dead (collected after [`Config::collect_after`]);
    /// with no viewer, ended at once, since nobody is there to be told.
    pub(super) fn exited(&mut self, pid: u32) {
        let now = self.now;
        let alone = self.viewers.is_empty();
        let mut changed = false;
        for run in self.runs.iter_mut().filter(|run| run.alive && run.meta.pid == pid) {
            run.alive = false;
            run.dead_since = Some(now);
            run.ended |= alone;
            changed = true;
        }
        self.runs_changed |= changed;
        self.settle();
    }

    /// Process `pid` could not be watched (`errno`, named `name`): reported for each of its runs.
    pub(super) fn watch_failed(&mut self, pid: u32, errno: u16, name: &'static str) {
        { 
            for run in self.runs.iter().filter(|run| run.meta.pid == pid) {
                let stem = String::from(run.id.as_str());
                self.actions.push(Action::Report { error: PumpError::WatchRefused { stem, pid, errno, name } });
            }
        }
    }

    /// `{"type":"runs","runs":[...]}`, what `/api/runs` answers.
    pub(super) fn runs_json(&self) -> String {
        { let alloc = self.alloc;
            let mut out = String::new();
            out.push_str(r#"{"type":"runs","runs":["#);
            for (at, run) in self.runs.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                write_run(&mut out, run, alloc);
            }
            out.push_str("]}");
            out
        }
    }

    /// `{"type":"builds","builds":[...]}`, what `/api/builds` answers.
    pub(super) fn builds_json(&self) -> String {
        { 
            let mut out = String::new();
            out.push_str(r#"{"type":"builds","builds":["#);
            for (at, build) in self.builds.iter().enumerate() {
                if at > 0 {
                    out.push(',');
                }
                out.push_str(build.json.as_str());
            }
            out.push_str("]}");
            out
        }
    }

    fn run_at(&self, stem: &str) -> Result<usize, usize> {
        self.runs.binary_search_by(|run| run.id.as_str().cmp(stem))
    }

    /// One drain: each run's events to every viewer as one binary frame, a dead run's
    /// `run_ended` once its ring is empty, the runs list every [`Config::runs_every`] ticks.
    fn tick(&mut self) {
        { let alloc = self.alloc;
            self.ticks = self.ticks.wrapping_add(1);
            let most = self.config.drain_most;
            let mut full = false;
            let mut changed = false;
            for run in self.runs.iter_mut().filter(|run| !run.ended) {
                self.scratch.clear();
                batch_header(&mut self.scratch, run.id.as_str());
                let drained = run.ring.drain_into(most, &mut self.scratch);
                if drained > 0 {
                    full |= drained >= most;
                    let bytes = <[_]>::to_vec(self.scratch.as_slice());
                    self.actions.push(Action::BroadcastBinary { bytes });
                } else if !run.alive {
                    run.ended = true;
                    let mut text = String::new();
                    text.push_str(r#"{"type":"run_ended","id":""#);
                    push_json_text(&mut text, run.id.as_str(), alloc);
                    text.push_str(r#"","status":0}"#);
                    self.actions.push(Action::BroadcastText { text });
                    changed = true;
                }
            }
            if changed || self.ticks % self.config.runs_every.max(1) == 0 {
                self.runs_changed = true;
            }
            let next = if full { self.now } else { self.now.saturating_add(self.config.tick) };
            self.next_tick = Some(next);
        }
    }

    /// The tick armed exactly while a viewer watches a run that may have events, and the idle
    /// expiry run.
    fn settle(&mut self) {
        { 
            let watched = !self.viewers.is_empty() && self.runs.iter().any(|run| !run.ended);
            if !watched {
                self.next_tick = None;
            } else if self.next_tick.is_none() {
                self.next_tick = Some(self.now);
            }
            let idle = self.viewers.is_empty() && !self.runs.iter().any(|run| run.alive);
            if !idle {
                self.idle_since = None;
                return;
            }
            let since = *self.idle_since.get_or_insert(self.now);
            if !self.stopped && self.now.saturating_sub(since) >= self.config.idle_expiry {
                self.stopped = true;
                self.actions.push(Action::Stop);
            }
        }
    }
}

/// `[B, 1, id length (u16, little-endian), id, zeros to a multiple of 8]`, then the events.
fn batch_header(frame: &mut Vec<u8>, id: &str) {
    let id = id.as_bytes();
    let id = id.get(..usize::from(u16::MAX)).unwrap_or(id);
    let len = u16::try_from(id.len()).unwrap_or(u16::MAX);
    frame.push(BIN_EVENT_MAGIC);
    frame.push(BIN_EVENT_VERSION);
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(id);
    let header = (4 + id.len()).next_multiple_of(8);
    frame.resize(header, 0);
}

/// One run as `/api/runs` lists it.
fn write_run<R: Ring>(out: &mut String, run: &Run<R>, alloc: Alloc<'_>) {
    let stats = run.ring.stats();
    out.push_str(r#"{"id":""#);
    push_json_text(out, run.id.as_str(), alloc);
    write_fmt(out, format_args!(r#"","pid":{},"package":""#, run.meta.pid), alloc);
    push_json_text(out, run.meta.package.as_str(), alloc);
    write_fmt(out, format_args!(
        r#"","alive":{},"started_ms":{},"stats":{{"cap":{},"pushed":{},"popped":{},"dropped":{},"shadow_overflows":{},"unwound_spans":{}}},"slots":{{"#,
        run.alive,
        run.meta.started_ms,
        stats.cap,
        stats.pushed,
        stats.popped,
        stats.dropped,
        stats.shadow_overflows,
        stats.unwound_spans,
    ),
    alloc);
    for (at, (id, name)) in run.meta.slots.iter().enumerate() {
        if at > 0 {
            out.push(',');
        }
        write_fmt(out, format_args!(r#""{id}":""#), alloc);
        push_json_text(out, name.as_str(), alloc);
        out.push('"');
    }
    out.push_str("}}");
}

#[cfg(test)]
#[path = "pump_tests.rs"]
mod tests;
