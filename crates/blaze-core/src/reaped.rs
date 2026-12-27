//! What each child process cost, said once it is reaped: the one place a profiler learns of
//! every child a driver started.
//!
//! A spawner names what it asks for with [`label`], keyed by its spawn effect's [`Tag`], before
//! it hands the effect to its driver; the driver's reap ([`crate::process`]) takes the label
//! back and hands a [`Reaped`] to the observer [`observe`] installed. With no observer, nothing
//! is kept: a label is dropped at once and a reap reads no extra state.
//!
//! The labels are a bounded list ([`MOST_LABELS`]): a label whose spawn never started (the
//! driver failed it before it ran) is never taken back, so the oldest are let go once the list
//! is full, and such a child, were it to run after all, is reaped unlabelled.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use parking_lot::Mutex;

use crate::Tag;

/// What a spawner says of a child it asks for: what it is, for which unit, and where in the
/// build it was asked for.
#[derive(Clone, Debug, PartialEq, Eq)] // clone: none; taken by value once per reap
pub(crate) struct Label {
    /// `build_script`, `test`, `run`, `proc_macro_host`, `linker`, `wrapper`.
    pub(crate) kind: &'static str,
    /// The unit or test binary it runs for, as the spawner names it.
    pub(crate) unit: Option<String>,
    /// The build it works for, 0 for none: what the installed context said as it was labelled.
    pub(crate) build: u64,
    /// The span it was asked for inside, 0 for none: as the build.
    pub(crate) span: u64,
}

/// A child, reaped: what it was and what the OS says it cost.
#[derive(Debug)]
pub(crate) struct Reaped<'a> {
    pub(crate) pid: u32,
    pub(crate) program: &'a std::path::Path,
    /// What its spawner said of it; `None` for a spawn no one labelled.
    pub(crate) label: Option<Label>,
    /// When the driver began to start it, before its sandbox was made.
    pub(crate) spawned: Instant,
    /// When the spawn call returned, the child having exec'd.
    pub(crate) executed: Instant,
    /// When it was reaped.
    pub(crate) exited: Instant,
    /// How long making its sandbox took; `None` for a child run without one.
    pub(crate) sandbox: Option<Duration>,
    pub(crate) user: Duration,
    pub(crate) system: Duration,
    /// Its peak resident set, in bytes.
    pub(crate) peak_rss: u64,
    pub(crate) minor_faults: u64,
    pub(crate) major_faults: u64,
    pub(crate) voluntary_switches: u64,
    pub(crate) involuntary_switches: u64,
    pub(crate) code: Option<i32>,
    pub(crate) signal: Option<i32>,
}


/// The labels no reap has taken yet, oldest first: each a field update under the lock.
// #[expect(
//     blaze::process_static,
//     reason = "capped at MOST_LABELS, each taken by its reap; the process's one reaper owns the children it labels"
// )]
static LABELS: Mutex<Vec<(Tag, Label)>> = Mutex::new(Vec::new());

/// Where a reaped child goes, and what says the build and span a label is asked inside.
struct Observer {
    context: fn() -> (u64, u64),
    reaped: fn(&Reaped<'_>),
}

static OBSERVER: OnceLock<Observer> = OnceLock::new();


/// Whether an observer is installed: a reap reads its child's label only then.
pub(crate) fn observed() -> bool {
    OBSERVER.get().is_some()
}


/// The label of `tag`, taken: `None` when it has none.
pub(crate) fn take(tag: Tag) -> Option<Label> {
    let mut labels = LABELS.lock();
    let at = labels.iter().position(|it| it.0 == tag)?;
    Some(labels.remove(at).1)
}

/// Hands `reaped` to the observer, if one is installed.
pub(crate) fn report(reaped: &Reaped<'_>) {
    if let Some(observer) = OBSERVER.get() {
        (observer.reaped)(reaped);
    }
}
