//! [`Child`]: one forked test process, from the fork to its one report (docs/plan/design/test.md,
//! "End state", "One process per test"; piece 9). The zygote forks; the child takes its
//! [`Step`]s in order from [`Child::next`] (its driver makes the system call each names), calls
//! the test's row, and ends with ONE report on descriptor 3 ([`Child::report`]) and `_exit(0)`.
//! A child that exits any other way has no report, and the parent fails the test for it.
//!
//! The steps, and why in this order:
//!
//! 1. [`Step::OwnGroup`]: a process group of its own, first, so the parent's kill at the
//!    deadline reaches everything the test starts (the parent also sets it, so neither order of
//!    the two races).
//! 2. [`Step::Signals`]: every disposition back to its default and the mask empty (the zygote's
//!    own `SIGCHLD` handler must never run here), then the stacks handler on `SIGQUIT`, which
//!    writes a `Stacks` message (wire.rs) when the parent asks past the deadline.
//! 3. [`Step::Descriptors`]: the report pipe on 3, the output pipe on 1 and 2 (one pipe, so the
//!    two streams keep their order), stdin from `/dev/null`, and every other descriptor closed:
//!    the zygote's ends of its other children's pipes too, or their ends would never be seen.
//! 4. [`Step::TempFolder`]: the test's own temporary folder, made (mode 0700).
//! 5. [`Step::Environment`]: the process's environment replaced by the run spec's, plus `TMPDIR`
//!    naming the temporary folder (run.md, "What a program is given").
//! 6. [`Step::Control`]: the launcher's control thread for this child, so a function the zygote
//!    had not placed can be asked for (launcher.md; table.rs stops a child that reaches one
//!    until the launcher serves a fork). The child's first thread: from here it is not one
//!    thread, so nothing above may come after it.
//! 7. [`Step::Call`]: the test's row.
//!
//! Between the fork and [`Step::Call`] the child calls only what is sound there: the zygote was
//! one thread at the fork (`zygote::Gate`), so no lock is held by a thread that is gone, and
//! the allocator and the C library are usable; what is not usable is any state of a system
//! framework with its own threads or Mach ports (zygote.rs says which).
//!
//! While the test runs, the launcher's recording wrappers call [`Observe::saw`] on the child:
//! each operation is classified (oscall.rs) into an ask kept for the report, a not-kept reason
//! (the least by [`NotKept`]'s order, so the call order does not choose it), or a refusal, which
//! ends the test as refused naming the thing.

// #![blaze::sans_io]

use core::fmt;

use foldhash::fast::FixedState;
use hashbrown::HashSet as Set;

use crate::guarded::{GuardedString, GuardedVec};
use crate::oscall::{
    Allowed, Asked, Class, MAX_READS_PER_TEST, Observe, Op, classify, first_reason,
};
use crate::plan::NotKept;
use crate::postings::{FnName, ReadName};
use crate::result::{Place, Refusal, capped};
use crate::wire::{self, Outcome, Report, WireError};

/// The exit code of a child whose step `n` (0-based, in [`Step`]'s order) failed: `SETUP + n`.
/// It writes the step and the error to its output (captured) and no report.
pub const SETUP: i32 = 120;

/// One test's child, as the zygote's plan gives it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Spec<'s> {
    /// The test's row in its unit's tests record.
    pub row: u32,
    /// The test's own temporary folder: absolute, canonical, not yet made.
    pub temp: &'s str,
    /// The run spec's environment, sorted by name and each name once; never `TMPDIR`.
    pub env: &'s [(&'s str, &'s str)],
    /// The launcher's socket, when the child is to start a control thread.
    pub control: Option<&'s str>,
}

/// One thing the child's driver does, in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step<'c> {
    OwnGroup,
    Signals,
    Descriptors,
    TempFolder {
        path: &'c str,
    },
    Environment {
        vars: &'c [(&'c str, &'c str)],
        temp: &'c str,
    },
    /// Start the launcher's control thread (only when the spec names a socket).
    Control {
        socket: &'c str,
    },
    Call {
        row: u32,
    },
}

impl Step<'_> {
    /// The step's index, for [`SETUP`].
    pub const fn index(&self) -> i32 {
        match self {
            Step::OwnGroup => 0,
            Step::Signals => 1,
            Step::Descriptors => 2,
            Step::TempFolder { .. } => 3,
            Step::Environment { .. } => 4,
            Step::Control { .. } => 5,
            Step::Call { .. } => 6,
        }
    }

    pub const fn name(&self) -> &'static str {
        match self {
            Step::OwnGroup => "its own process group",
            Step::Signals => "default signal dispositions",
            Step::Descriptors => "descriptors 1, 2 and 3",
            Step::TempFolder { .. } => "its temporary folder",
            Step::Environment { .. } => "its environment",
            Step::Control { .. } => "its control thread",
            Step::Call { .. } => "the test's call",
        }
    }
}

/// A spec refused before anything runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChildError<'s> {
    /// A temporary folder path must be absolute and canonical.
    NotCanonical { path: &'s str },
    /// The environment is not sorted by name, each once, at this index.
    EnvOrder { at: usize },
    /// The environment names `TMPDIR`, which is the child's to set.
    EnvTemp,
    /// [`Child::report`] called twice.
    Reported,
}

impl fmt::Display for ChildError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            ChildError::NotCanonical { path } => {
                write!(
                    f,
                    "{path}: a test's temporary folder must be absolute without `.`, `..` or `//`"
                )
            }
            ChildError::EnvOrder { at } => {
                write!(f, "a test's environment is not sorted by name, each once, at {at}")
            }
            ChildError::EnvTemp => {
                f.write_str("a test's environment names TMPDIR, which names the test's own folder")
            }
            ChildError::Reported => f.write_str("a test child reports once"),
        }
    }
}

impl core::error::Error for ChildError<'_> {}

/// A temporary path checked to be absolute and canonical.
pub fn checked(path: &str) -> Result<&str, ChildError<'_>> {
    let Some(rest) = path.strip_prefix('/') else { return Err(ChildError::NotCanonical { path }) };
    if rest.is_empty() || rest.split('/').any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(ChildError::NotCanonical { path });
    }
    Ok(path)
}

/// The name of an outside read: BLAKE3 in its own domain over the kind's tag and the text, so a
/// file and a variable of one name are two reads. Equal on every machine for equal text.
pub fn read_name(asked: &Asked<'_>) -> ReadName {
    let (tag, text): (u8, &str) = match *asked {
        Asked::File(path) => (0, path),
        Asked::Facts(path) => (1, path),
        Asked::Listing(path) => (2, path),
        Asked::OutsideFile(path) => (3, path),
        Asked::OutsideFacts(path) => (4, path),
        Asked::OutsideListing(path) => (5, path),
        Asked::Var(name) => (6, name),
    };
    let mut hasher = blake3::Hasher::new_derive_key(crate::oscall::READ_NAME_DOMAIN);
    hasher.update(&[tag]);
    hasher.update(text.as_bytes());
    ReadName(*hasher.finalize().as_bytes())
}

/// How the test's function ended, as the child's panic path or its return says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ending<'m> {
    Returned,
    Panicked { message: &'m str, at: Option<Place> },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum At {
    Step(u8),
    Running,
    Reported,
}

/// One forked child's machine.
pub struct Child<'s> {
    spec: Spec<'s>,
    at: At,
    reads: Set<ReadName, FixedState>,
    keep: Result<(), NotKept>,
    refused: Option<(Refusal, GuardedString)>,
}

impl<'s> Child<'s> {
    /// The child of `spec`, its temporary path and environment checked: called in the zygote
    /// BEFORE the fork, so a refused spec fails before any process is made, and the child
    /// allocates nothing before its test runs.
    pub fn new(spec: Spec<'s>) -> Result<Child<'s>, ChildError<'s>> {
        checked(spec.temp)?;
        for (at, (a, b)) in spec.env.iter().zip(spec.env.iter().skip(1)).enumerate() {
            if a.0 >= b.0 {
                return Err(ChildError::EnvOrder { at: at + 1 });
            }
        }
        if spec.env.iter().any(|(name, _)| *name == "TMPDIR") {
            return Err(ChildError::EnvTemp);
        }
        Ok(Child {
            spec,
            at: At::Step(0),
            reads: Set::with_hasher(FixedState::default()),
            keep: Ok(()),
            refused: None,
        })
    }

    /// The next step, `None` once the call is given (the test runs; then [`Child::report`]).
    pub fn next(&mut self) -> Option<Step<'_>> {
        loop {
            let At::Step(n) = self.at else { return None };
            self.at = match n {
                6 => At::Running,
                _ => At::Step(n + 1),
            };
            let step = match n {
                0 => Step::OwnGroup,
                1 => Step::Signals,
                2 => Step::Descriptors,
                3 => Step::TempFolder { path: self.spec.temp },
                4 => Step::Environment { vars: self.spec.env, temp: self.spec.temp },
                5 => match self.spec.control {
                    Some(socket) => Step::Control { socket },
                    // No socket: the step is not taken (the loop goes on to the call).
                    None => continue,
                },
                _ => Step::Call { row: self.spec.row },
            };
            return Some(step);
        }
    }

    /// Whether the test is running (its call given, its report not yet written).
    pub const fn running(&self) -> bool {
        matches!(self.at, At::Running)
    }

    /// The run's not-kept reason so far.
    pub const fn keep(&self) -> Result<(), NotKept> {
        self.keep
    }

    /// The one report's bytes. `entered` is the functions the run entered, read from the
    /// launcher's marks (any order, repeats allowed: sorted here). A refusal a wrapper saw
    /// decides the outcome whatever the function did after its call failed.
    pub fn report<'b>(
        &mut self,
        ending: Ending<'_>,
        entered: &mut [FnName],
    ) -> Result<GuardedVec<u8>, ReportError<'s>> {
        if matches!(self.at, At::Reported) {
            return Err(ReportError::Child(ChildError::Reported));
        }
        self.at = At::Reported;
        entered.sort_unstable();
        let mut unique = 0;
        let mut previous = None;
        let mut at = 0;
        while let Some(&name) = entered.get(at) {
            if previous != Some(name) {
                let len = entered.len();
                let dst = entered
                    .get_mut(unique)
                    .ok_or(ReportError::Wire(WireError::Buffer { len, least: unique + 1 }))?;
                *dst = name;
                previous = Some(name);
                unique += 1;
            }
            at += 1;
        }
        let entered = entered
            .get(..unique)
            .ok_or(ReportError::Wire(WireError::Buffer { len: entered.len(), least: unique }))?;
        let mut reads = GuardedVec::new();
        reads.try_reserve(self.reads.len()).map_err(|_| {
            ReportError::Wire(WireError::Buffer {
                len: 0,
                least: self.reads.len().saturating_mul(core::mem::size_of::<ReadName>()),
            })
        })?;
        reads.extend(self.reads.iter().copied());
        reads.sort_unstable();
        let outcome = match (&self.refused, ending) {
            (Some((refusal, what)), _) => {
                Outcome::Refused { refusal: *refusal, what: capped(what.as_str()) }
            }
            (None, Ending::Returned) => Outcome::Returned,
            (None, Ending::Panicked { message, at }) => {
                Outcome::Panicked { message: capped(message), at }
            }
        };
        let report = Report {
            row: self.spec.row,
            outcome,
            keep: self.keep,
            entered,
            reads: reads.as_slice(),
        };
        wire::encode(&report).map_err(ReportError::Wire)
    }
}

/// Why a report was not made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ReportError<'s> {
    Child(ChildError<'s>),
    Wire(WireError),
}

impl fmt::Display for ReportError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReportError::Child(error) => error.fmt(f),
            ReportError::Wire(error) => error.fmt(f),
        }
    }
}

impl core::error::Error for ReportError<'_> {}

impl Observe for Child<'_> {
    fn saw(&mut self, op: Op<'_>) -> Allowed {
        let why = match classify(&op) {
            Class::Ask(asked) => {
                let name = read_name(&asked);
                if self.reads.len() < MAX_READS_PER_TEST {
                    self.reads.insert(name);
                    return Allowed::Go;
                }
                if self.reads.contains(&name) {
                    return Allowed::Go;
                }
                NotKept::Untraced
            }
            Class::Own => return Allowed::Go,
            Class::NotKept(why) => why,
            Class::Refused { refusal, what } => {
                // The first refusal names the run; the test is ending.
                if self.refused.is_none() {
                    let text = GuardedString::from_str(capped(what));
                    self.refused = Some((refusal, text));
                }
                return Allowed::Stop;
            }
        };
        self.keep = match self.keep {
            Ok(()) => Err(why),
            Err(was) => Err(first_reason(was, why)),
        };
        Allowed::Go
    }
}
