//! `blaze test`'s own arguments into the plan's settings (docs/plan/design/test.md, "End
//! state", "Filters"; piece 7): a pure function from the argument list to [`TestArgs`] (which
//! gives [`blaze_run::plan::Config`]) or a typed [`TestWordError`] naming the word.
//!
//! The words are the ones after `--` (`blaze test [dir] -- <these>`), in libtest's spelling, the
//! one the design keeps, plus blaze's own:
//!
//! | word | what |
//! |---|---|
//! | `FILTER` | a test runs when its path (`module::name`) holds this text; one at most |
//! | `--exact` | the filter is the whole path |
//! | `--skip FILTER`, `--skip=FILTER` | a test whose path holds this text is left out; repeatable |
//! | `--ignored` | only the `#[ignore]` tests run |
//! | `--include-ignored` | the `#[ignore]` tests run too |
//! | `--list` | the tests the filters let through are listed, none runs |
//! | `--format json`, `--format pretty` | one JSON object a line, or lines (the default) |
//! | `--test-threads N` | at most N tests at once (the default: the machine's cores) |
//! | `--nocapture`, `--no-capture` | one test at a time, showing its output |
//! | `--show-output` | show output from passing and cached tests |
//! | `--benches` | blaze's: each `#[bench]` runs once as a test |
//! | `--deadline D` | blaze's: each test's bound from its start: `30`, `30s` or `500ms` (default 60 s) |
//!
//! Every other word that starts with `-` is refused BY NAME, with its text: libtest's
//! `--shuffle`, `-q`, `--format terse`, `--bench`, `--logfile`, `--color` (a
//! flag of blaze's before `--`), `-Z ..` and any other; nothing is ignored (rule 3). A
//! `harness = false` target is given the same words as its own arguments ([`TestArgs::passed`]),
//! which are in its result's key.

use blaze_run::Nanos;
use blaze_run::plan::{Config, FailFast, Filter, Ignored};
use blaze_run::report::Format;
use blaze_run::zygote::{self, PoolError, ProcessMode};

/// A test's bound when `--deadline` is not given (test.md, "One process per test": 60 s).
pub(crate) const DEFAULT_DEADLINE: Nanos = Nanos(60_000_000_000);

/// Target-level filter for `blaze test` before `--` (`--lib`, `--doc`, `--test <name>`, `--bin <name>`).
/// Empty (`!lib && !doc && tests.is_empty() && bins.is_empty()`) selects every test target and
/// library doctest of the chosen package(s); non-empty selects ONLY the union of the named
/// target(s) so unchecked sibling targets in the same package are never checked, walked, or built.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct TestTargetFilter<'w> {
    pub(crate) lib: bool,
    pub(crate) doc: bool,
    pub(crate) tests: &'w [&'w str],
    pub(crate) bins: &'w [&'w str],
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<TestTargetFilter<'_>>() == 40);

impl<'w> TestTargetFilter<'w> {
    #[cfg(test)]
    pub(crate) const ALL: TestTargetFilter<'static> =
        TestTargetFilter { lib: false, doc: false, tests: &[], bins: &[] };

    pub(crate) const fn is_empty(self) -> bool {
        !self.lib && !self.doc && self.tests.is_empty() && self.bins.is_empty()
    }

    /// Whether doctests for selected library crates should run: true by default (when no explicit
    /// target flag narrows the run) or whenever `--doc` is passed. Explicitly passing `--lib`,
    /// `--test <name>`, or `--bin <name>` without `--doc` excludes doctests.
    pub(crate) const fn include_doctests(self) -> bool {
        self.is_empty() || self.doc
    }

    /// Whether ONLY doctests were requested (`--doc` without `--lib`, `--test`, or `--bin`).
    pub(crate) const fn doc_only(self) -> bool {
        self.doc && !self.lib && self.tests.is_empty() && self.bins.is_empty()
    }

    /// Single `--bin <name>` tag preserved for `CheckScope::Test::bin` when only one binary target
    /// is asked (no `--lib`, no `--doc`, no `--test`, one `--bin`); `None` otherwise (where
    /// `bin_roots` carries the exact sorted target root paths).
    pub(crate) const fn single_bin(self) -> Option<&'w str> {
        let [bin] = self.bins else { return None };
        if !self.lib && !self.doc && self.tests.is_empty() { Some(*bin) } else { None }
    }

    #[cfg(test)]
    /// Whether a Cargo test target `(kind, name)` (`"lib"`, `"bin"`, `"test"`, `"example"`,
    /// `"bench"`) passes this target filter.
    pub(crate) fn matches_target(self, kind: &str, name: &str) -> bool {
        if self.is_empty() {
            return true;
        }
        match kind {
            "lib" => self.lib || self.doc,
            "test" => self.tests.contains(&name),
            "bin" => self.bins.contains(&name),
            _ => false,
        }
    }
}

/// The words the design takes, for the refusal's text.
const TAKEN: &str = "FILTER, --exact, --skip, --ignored, --include-ignored, --list, --format json|pretty, --test-threads, --nocapture, --show-output, --benches, --deadline, --fail-fast, --no-fail-fast";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum OutputMode {
    Quiet,
    Show,
    NoCapture,
}

/// `blaze test`'s arguments, parsed. Borrows the words (`'w`); the skip list is in `'a`.
#[derive(Debug)]
pub(crate) struct TestArgs<'w> {
    pub(crate) filter: Filter<'w>,
    pub(crate) skip: Vec<&'w str>,
    pub(crate) ignored: Ignored,
    pub(crate) benches: bool,
    pub(crate) list: bool,
    pub(crate) format: Format,
    /// `--test-threads`: at most this many at once.
    pub(crate) threads: Option<u32>,
    /// `--nocapture`: one at a time, showing output.
    pub(crate) nocapture: bool,
    /// `--show-output`: show output from passing tests.
    pub(crate) show_output: bool,
    pub(crate) deadline: Nanos,
    /// Whether `--deadline` was explicitly given on the command line (overrides `BLAZE_TEST_TIMEOUT`).
    pub(crate) deadline_explicit: bool,
    /// `--fail-fast` / `--no-fail-fast`: whether a failure stops starting queued tests.
    pub(crate) fail_fast: FailFast,
    /// Explicitly chosen `--fail-fast` / `--no-fail-fast` after `--`, for cross-checking against
    /// pre-`--` CLI flags.
    pub(crate) fail_fast_explicit: Option<FailFast>,
    /// Process isolation mode (default: [`ProcessMode::PerTest`]; `BLAZE_TEST_PROCESSES=one` opts out).
    pub(crate) process_mode: ProcessMode,
    /// An explicit nonempty process-mode environment value.
    pub(crate) explicit_process_mode: bool,
    /// Every word, as given: a `harness = false` target's own arguments, in its key.
    pub(crate) passed: &'w [&'w str],
}

impl TestArgs<'_> {
    pub(crate) fn output_mode(&self) -> OutputMode {
        match (self.nocapture, self.show_output) {
            (true, _) => OutputMode::NoCapture,
            (false, true) => OutputMode::Show,
            (false, false) => OutputMode::Quiet,
        }
    }

    /// The width asked for: `--nocapture` or `BLAZE_TEST_PROCESSES=one` asks for one at a time,
    /// `--test-threads N` for `N`, else nothing (`parse` / `apply_env` refuse conflicting settings).
    pub(crate) fn asked_width(&self) -> Option<u32> {
        if self.nocapture || (self.explicit_process_mode && self.process_mode == ProcessMode::One) {
            Some(1)
        } else {
            self.threads
        }
    }

    /// The plan's settings on a machine of `cores` performance cores. The width is
    /// [`zygote::width`]'s, the one rule the test pool uses too.
    pub(crate) fn config(&self, cores: u32) -> Result<Config<'_>, PoolError> {
        Ok(Config {
            width: zygote::width(cores, self.asked_width())?,
            deadline: self.deadline,
            run_all: true,
            ignored: self.ignored,
            benches: self.benches,
            filter: self.filter,
            skip: self.skip.as_slice(),
            fail_fast: self.fail_fast,
        })
    }
}

/// Why `blaze test`'s arguments were refused. Each names the word and the rule.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TestWordError<'w> {
    /// A flag the design does not take: refused by name, never ignored (rule 3).
    NotTaken { flag: &'w str },
    /// A flag that takes a value came last.
    MissingValue { flag: &'static str },
    /// A flag's value is not one it takes.
    BadValue { flag: &'static str, value: &'w str, want: &'static str },
    /// An environment variable's value is not one it takes (rule 3: never silently ignored).
    BadEnv { var: &'static str, value: &'w str, want: &'static str },
    /// A flag that takes one value was given twice.
    TwoValues { flag: &'static str },
    /// Two filters: the plan takes one (libtest's "any of them" is not taken).
    TwoFilters { first: &'w str, second: &'w str },
    /// `--exact` with no filter to be exact about.
    ExactWithoutFilter,
    /// `--ignored` and `--include-ignored` together: one says only, the other says too.
    IgnoredBoth,
    /// `--fail-fast` and `--no-fail-fast` together.
    FailFastBoth,
    /// `--nocapture` runs one at a time, and `--test-threads` asked for more.
    NocaptureThreads { threads: u32 },
    /// `BLAZE_TEST_PROCESSES=one` caps execution to one process slot, and `--test-threads` asked for more.
    ProcessesOneThreads { threads: u32 },
}

impl core::fmt::Display for TestWordError<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            TestWordError::NotTaken { flag } => write!(f, "`blaze test` does not take `{flag}`: it takes {TAKEN} (test.md, \"Filters\"; rule 3: no flag is ignored)"),
            TestWordError::MissingValue { flag } => write!(f, "`blaze test`'s `{flag}` takes a value, and none follows it"),
            TestWordError::BadValue { flag, value, want } => write!(f, "`blaze test`'s `{flag}` takes {want}, not `{value}`"),
            TestWordError::BadEnv { var, value, want } => write!(f, "`{var}` takes {want}, not `{value}` (rule 3: no setting is ignored)"),
            TestWordError::TwoValues { flag } => write!(f, "`blaze test`'s `{flag}` is given twice; it takes one value"),
            TestWordError::TwoFilters { first, second } => {
                write!(f, "`blaze test` takes one filter, and was given `{first}` and `{second}` (test.md, \"Filters\")")
            }
            TestWordError::ExactWithoutFilter => f.write_str("`blaze test`'s `--exact` needs a filter to match exactly"),
            TestWordError::IgnoredBoth => f.write_str("`blaze test` takes `--ignored` (only the ignored tests) or `--include-ignored` (them too), not both"),
            TestWordError::FailFastBoth => f.write_str("`blaze test` takes `--fail-fast` or `--no-fail-fast`, not both"),
            TestWordError::NocaptureThreads { threads } => {
                write!(f, "`blaze test`'s `--nocapture` runs one test at a time, and `--test-threads {threads}` asks for more")
            }
            TestWordError::ProcessesOneThreads { threads } => {
                write!(f, "`BLAZE_TEST_PROCESSES=one` runs one test process at a time, and `--test-threads {threads}` asks for more")
            }
        }
    }
}

impl core::error::Error for TestWordError<'_> {}

/// A flag's value: `--flag=value` in one word, or `--flag value` in two.
fn value<'w>(
    rest: &mut impl Iterator<Item = &'w str>,
    word: &'w str,
    flag: &'static str,
) -> Result<Option<&'w str>, TestWordError<'w>> {
    if word == flag {
        // An option-like filter must use `--skip=...` so it cannot hide another flag.
        return rest
            .next()
            .filter(|next| !next.starts_with('-'))
            .map(Some)
            .ok_or(TestWordError::MissingValue { flag });
    }
    Ok(word.strip_prefix(flag).and_then(|suffix| suffix.strip_prefix('=')))
}

/// `30`, `30s` (seconds) or `500ms`: at least one millisecond.
pub(crate) fn parse_deadline(text: &str) -> Option<Nanos> {
    let (digits, unit) = match (text.strip_suffix("ms"), text.strip_suffix('s')) {
        (Some(digits), _) => (digits, 1_000_000u64),
        (None, Some(digits)) => (digits, 1_000_000_000),
        (None, None) => (text, 1_000_000_000),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let Ok(n) = digits.parse::<u64>() else { return None };
    let nanos = n.checked_mul(unit)?;
    (nanos > 0).then_some(Nanos(nanos))
}

/// Sets a one-value flag once.
fn once<'w, T>(
    slot: &mut Option<T>,
    value: T,
    flag: &'static str,
) -> Result<(), TestWordError<'w>> {
    match slot {
        Some(_) => Err(TestWordError::TwoValues { flag }),
        None => {
            *slot = Some(value);
            Ok(())
        }
    }
}

/// Parses the words after `--`, borrowing their text.
pub(crate) fn parse<'w>(words: &'w [&'w str]) -> Result<TestArgs<'w>, TestWordError<'w>> {
    let mut filter: Option<&'w str> = None;
    let mut exact = false;
    let mut skip = Vec::new();
    let (mut only_ignored, mut include_ignored) = (false, false);
    let (mut fail_fast, mut no_fail_fast) = (false, false);
    let (mut benches, mut list, mut nocapture) = (false, false, false);
    let mut show_output = false;
    let mut format: Option<Format> = None;
    let mut threads: Option<u32> = None;
    let mut bound: Option<Nanos> = None;
    let mut rest = words.iter().copied();
    while let Some(word) = rest.next() {
        match word {
            "--exact" => exact = true,
            "--ignored" => only_ignored = true,
            "--include-ignored" => include_ignored = true,
            "--fail-fast" => fail_fast = true,
            "--no-fail-fast" => no_fail_fast = true,
            "--list" => list = true,
            "--nocapture" | "--no-capture" => nocapture = true,
            "--show-output" => show_output = true,
            "--benches" => benches = true,
            _ if !word.starts_with('-') => match filter {
                Some(first) => return Err(TestWordError::TwoFilters { first, second: word }),
                None => filter = Some(word),
            },
            _ => {
                if let Some(text) = value(&mut rest, word, "--skip")? {
                    if text.is_empty() {
                        return Err(TestWordError::MissingValue { flag: "--skip" });
                    }
                    {
                        skip.push(text);
                    }
                } else if let Some(text) = value(&mut rest, word, "--format")? {
                    let chosen = match text {
                        "json" => Format::Json,
                        "pretty" => Format::Text,
                        _ => {
                            return Err(TestWordError::BadValue {
                                flag: "--format",
                                value: text,
                                want: "`json` or `pretty`",
                            });
                        }
                    };
                    once(&mut format, chosen, "--format")?;
                } else if let Some(text) = value(&mut rest, word, "--test-threads")? {
                    let n = match text.parse::<u32>() {
                        Ok(n) if n > 0 && text.bytes().all(|b| b.is_ascii_digit()) => n,
                        Ok(_) | Err(_) => {
                            return Err(TestWordError::BadValue {
                                flag: "--test-threads",
                                value: text,
                                want: "a count of at least 1",
                            });
                        }
                    };
                    once(&mut threads, n, "--test-threads")?;
                } else if let Some(text) = value(&mut rest, word, "--deadline")? {
                    let Some(nanos) = parse_deadline(text) else {
                        return Err(TestWordError::BadValue {
                            flag: "--deadline",
                            value: text,
                            want: "a time of at least 1 ms: `30`, `30s` or `500ms`",
                        });
                    };
                    once(&mut bound, nanos, "--deadline")?;
                } else {
                    return Err(TestWordError::NotTaken { flag: word });
                }
            }
        }
    }
    let ignored = match (only_ignored, include_ignored) {
        (true, true) => return Err(TestWordError::IgnoredBoth),
        (true, false) => Ignored::Only,
        (false, true) => Ignored::Include,
        (false, false) => Ignored::Skip,
    };
    let fail_fast_explicit = match (fail_fast, no_fail_fast) {
        (true, true) => return Err(TestWordError::FailFastBoth),
        (true, false) => Some(FailFast::On),
        (false, true) => Some(FailFast::Off),
        (false, false) => None,
    };
    let filter = match (filter, exact) {
        (None, true) => return Err(TestWordError::ExactWithoutFilter),
        (None, false) => Filter::All,
        (Some(text), false) => Filter::Substring(text),
        (Some(text), true) => Filter::Exact(text),
    };
    if let (true, Some(n)) = (nocapture, threads.filter(|&n| n > 1)) {
        return Err(TestWordError::NocaptureThreads { threads: n });
    }
    Ok(TestArgs {
        filter,
        skip,
        ignored,
        benches,
        list,
        format: format.unwrap_or(Format::Text),
        threads,
        nocapture,
        show_output,
        deadline: bound.unwrap_or(DEFAULT_DEADLINE),
        deadline_explicit: bound.is_some(),
        fail_fast: fail_fast_explicit.unwrap_or(FailFast::Off),
        fail_fast_explicit,
        process_mode: ProcessMode::PerTest,
        explicit_process_mode: false,
        passed: words,
    })
}

/// Applies command-edge environment variables (`BLAZE_TEST_PROCESSES`, `BLAZE_TEST_TIMEOUT`) and
/// pre-`--` CLI `--fail-fast` / `--no-fail-fast` flags to parsed [`TestArgs`] (Rule 75: read once
/// at the command edge, never ambiently). Refuses invalid env values and conflicting flags by name
/// (Rule 3).
pub(crate) fn apply_env<'w>(
    args: &mut TestArgs<'_>,
    processes_env: Option<&'w str>,
    timeout_env: Option<&'w str>,
    cli_fail_fast: Option<FailFast>,
) -> Result<ProcessMode, TestWordError<'w>> {
    let mode = match processes_env {
        None => ProcessMode::PerTest,
        Some(raw) => ProcessMode::parse(raw).ok_or(TestWordError::BadEnv {
            var: "BLAZE_TEST_PROCESSES",
            value: raw,
            want: "`per-test` or `one`",
        })?,
    };
    if mode == ProcessMode::One {
        if let Some(n) = args.threads.filter(|&n| n > 1) {
            return Err(TestWordError::ProcessesOneThreads { threads: n });
        }
    }
    args.process_mode = mode;
    args.explicit_process_mode = processes_env.map_or(false, |raw| !raw.is_empty());
    if let Some(raw) = timeout_env.filter(|raw| !raw.is_empty()) {
        let nanos = parse_deadline(raw).ok_or(TestWordError::BadEnv {
            var: "BLAZE_TEST_TIMEOUT",
            value: raw,
            want: "a time of at least 1 ms: `30`, `30s` or `500ms`",
        })?;
        if !args.deadline_explicit {
            args.deadline = nanos;
        }
    }
    match (cli_fail_fast, args.fail_fast_explicit) {
        (Some(a), Some(b)) if a != b => return Err(TestWordError::FailFastBoth),
        (Some(chosen), _) | (None, Some(chosen)) => args.fail_fast = chosen,
        (None, None) => {}
    }
    Ok(mode)
}

#[cfg(test)]
mod tests {
    use blaze_run::Nanos;
    use blaze_run::plan::{FailFast, Filter, Ignored};
    use blaze_run::report::Format;
    use blaze_run::zygote::ProcessMode;

    use super::{DEFAULT_DEADLINE, OutputMode, TestWordError, apply_env, parse};

    /// What one argument list must give: the settings that matter, or the refusal.
    struct Row {
        words: &'static [&'static str],
        want: Result<Want, TestWordError<'static>>,
    }

    #[derive(PartialEq, Eq, Debug)]
    struct Want {
        filter: Filter<'static>,
        skip: &'static [&'static str],
        ignored: Ignored,
        benches: bool,
        run_all: bool,
        list: bool,
        format: Format,
        output: OutputMode,
        /// The plan's width on an 8-core machine.
        width: u32,
        deadline: Nanos,
        fail_fast: FailFast,
    }

    const PLAIN: Want = Want {
        filter: Filter::All,
        skip: &[],
        ignored: Ignored::Skip,
        benches: false,
        run_all: true,
        list: false,
        format: Format::Text,
        output: OutputMode::Quiet,
        width: 8,
        deadline: DEFAULT_DEADLINE,
        fail_fast: FailFast::Off,
    };

    /// The table: every word the design takes, in each spelling, and a refusal by name for each
    /// libtest or cargo flag it does not take (test.md, "End state", "Filters": "libtest's flags
    /// (`--nocapture` runs one at a time, `--test-threads`, `--list`, `--format json`) are
    /// blaze's; any other is refused by name"). A parser that ignores an unknown flag fails the
    /// `--shuffle` row; one that takes the last of two filters fails the `TwoFilters` row.
    #[test]
    fn the_argument_table() {
        // The test's one frame, made at its top (its memory the OS's), handed down as a handle.
        let rows = [
            Row { words: &[], want: Ok(PLAIN) },
            Row {
                words: &["parse"],
                want: Ok(Want { filter: Filter::Substring("parse"), ..PLAIN }),
            },
            Row {
                words: &["m::a", "--exact"],
                want: Ok(Want { filter: Filter::Exact("m::a"), ..PLAIN }),
            },
            Row {
                words: &["--exact", "m::a"],
                want: Ok(Want { filter: Filter::Exact("m::a"), ..PLAIN }),
            },
            Row {
                words: &["--skip", "slow", "--skip=net"],
                want: Ok(Want { skip: &["slow", "net"], ..PLAIN }),
            },
            Row { words: &["--ignored"], want: Ok(Want { ignored: Ignored::Only, ..PLAIN }) },
            Row {
                words: &["--include-ignored"],
                want: Ok(Want { ignored: Ignored::Include, ..PLAIN }),
            },
            Row { words: &["--list"], want: Ok(Want { list: true, ..PLAIN }) },
            Row { words: &["--format", "json"], want: Ok(Want { format: Format::Json, ..PLAIN }) },
            Row { words: &["--format=pretty"], want: Ok(PLAIN) },
            Row { words: &["--test-threads", "3"], want: Ok(Want { width: 3, ..PLAIN }) },
            Row { words: &["--test-threads=1"], want: Ok(Want { width: 1, ..PLAIN }) },
            Row {
                words: &["--nocapture"],
                want: Ok(Want { width: 1, output: OutputMode::NoCapture, ..PLAIN }),
            },
            Row { words: &["--show-output"], want: Ok(Want { output: OutputMode::Show, ..PLAIN }) },
            Row {
                words: &["--no-capture", "--test-threads", "1"],
                want: Ok(Want { width: 1, output: OutputMode::NoCapture, ..PLAIN }),
            },
            Row { words: &["--benches"], want: Ok(Want { benches: true, ..PLAIN }) },
            Row {
                words: &["--deadline", "5"],
                want: Ok(Want { deadline: Nanos(5_000_000_000), ..PLAIN }),
            },
            Row {
                words: &["--deadline=2s"],
                want: Ok(Want { deadline: Nanos(2_000_000_000), ..PLAIN }),
            },
            Row {
                words: &["--deadline", "250ms"],
                want: Ok(Want { deadline: Nanos(250_000_000), ..PLAIN }),
            },
            Row { words: &["--fail-fast"], want: Ok(Want { fail_fast: FailFast::On, ..PLAIN }) },
            Row {
                words: &["--no-fail-fast"],
                want: Ok(Want { fail_fast: FailFast::Off, ..PLAIN }),
            },
            // Refused by name, each with its own text.
            Row {
                words: &["--affected"],
                want: Err(TestWordError::NotTaken { flag: "--affected" }),
            },
            Row { words: &["--all"], want: Err(TestWordError::NotTaken { flag: "--all" }) },
            Row { words: &["--run-all"], want: Err(TestWordError::NotTaken { flag: "--run-all" }) },
            Row {
                words: &["--no-cache"],
                want: Err(TestWordError::NotTaken { flag: "--no-cache" }),
            },
            Row { words: &["--shuffle"], want: Err(TestWordError::NotTaken { flag: "--shuffle" }) },
            Row { words: &["-q"], want: Err(TestWordError::NotTaken { flag: "-q" }) },
            Row {
                words: &["--color", "never"],
                want: Err(TestWordError::NotTaken { flag: "--color" }),
            },
            Row {
                words: &["-Zunstable-options"],
                want: Err(TestWordError::NotTaken { flag: "-Zunstable-options" }),
            },
            Row { words: &["--bench"], want: Err(TestWordError::NotTaken { flag: "--bench" }) },
            Row { words: &["--skipper"], want: Err(TestWordError::NotTaken { flag: "--skipper" }) },
            Row { words: &["--lib"], want: Err(TestWordError::NotTaken { flag: "--lib" }) },
            Row {
                words: &["--test", "smoke"],
                want: Err(TestWordError::NotTaken { flag: "--test" }),
            },
            Row { words: &["--bin", "app"], want: Err(TestWordError::NotTaken { flag: "--bin" }) },
            Row {
                words: &["--format", "terse"],
                want: Err(TestWordError::BadValue {
                    flag: "--format",
                    value: "terse",
                    want: "`json` or `pretty`",
                }),
            },
            Row {
                words: &["--format=junit"],
                want: Err(TestWordError::BadValue {
                    flag: "--format",
                    value: "junit",
                    want: "`json` or `pretty`",
                }),
            },
            Row {
                words: &["--format", "json", "--format", "json"],
                want: Err(TestWordError::TwoValues { flag: "--format" }),
            },
            Row { words: &["--skip"], want: Err(TestWordError::MissingValue { flag: "--skip" }) },
            Row {
                words: &["--test-threads", "0"],
                want: Err(TestWordError::BadValue {
                    flag: "--test-threads",
                    value: "0",
                    want: "a count of at least 1",
                }),
            },
            Row {
                words: &["--test-threads", "+2"],
                want: Err(TestWordError::BadValue {
                    flag: "--test-threads",
                    value: "+2",
                    want: "a count of at least 1",
                }),
            },
            Row {
                words: &["--deadline", "0ms"],
                want: Err(TestWordError::BadValue {
                    flag: "--deadline",
                    value: "0ms",
                    want: "a time of at least 1 ms: `30`, `30s` or `500ms`",
                }),
            },
            Row {
                words: &["--deadline", "1m"],
                want: Err(TestWordError::BadValue {
                    flag: "--deadline",
                    value: "1m",
                    want: "a time of at least 1 ms: `30`, `30s` or `500ms`",
                }),
            },
            Row {
                words: &["a", "b"],
                want: Err(TestWordError::TwoFilters { first: "a", second: "b" }),
            },
            Row { words: &["--exact"], want: Err(TestWordError::ExactWithoutFilter) },
            Row {
                words: &["--ignored", "--include-ignored"],
                want: Err(TestWordError::IgnoredBoth),
            },
            Row {
                words: &["--fail-fast", "--no-fail-fast"],
                want: Err(TestWordError::FailFastBoth),
            },
            Row {
                words: &["--nocapture", "--test-threads", "4"],
                want: Err(TestWordError::NocaptureThreads { threads: 4 }),
            },
        ];
        for row in rows {
            let got = parse(row.words).map(|args| {
                let config = args.config(8).unwrap();
                Want {
                    // `args.filter` is `Filter<'static>`; `config.filter` would borrow `args`,
                    // which ends with this closure.
                    filter: args.filter,
                    skip: &[],
                    ignored: config.ignored,
                    benches: config.benches,
                    run_all: config.run_all,
                    list: args.list,
                    format: args.format,
                    output: args.output_mode(),
                    width: config.width,
                    deadline: config.deadline,
                    fail_fast: config.fail_fast,
                }
                .with_skip(args.skip.as_slice(), row.words)
            });
            assert_eq!(got, row.want, "the words {:?}", row.words);
        }
        // Every word is handed on as given, for a `harness = false` target's key.
        let words: &'static [&'static str] = &["x", "--list"];
        let args = parse(words).unwrap();
        assert_eq!(args.passed, words);
        // A refusal's words name the flag.
        let refused = parse(&["--shuffle"]).unwrap_err();
        let text = std::fmt::format(format_args!("{refused}"));
        let text = text.as_str();
        assert!(text.starts_with("`blaze test` does not take `--shuffle`"), "{text}");
    }

    impl Want {
        /// The parsed skip list, checked against the row's words: equal values are given the
        /// row's static slice so the whole `Want` compares with `==`.
        fn with_skip(self, got: &[&str], words: &'static [&'static str]) -> Want {
            const SKIPS: [&[&str]; 2] = [&["slow", "net"], &[]];
            for skips in SKIPS {
                if skips == got {
                    return Want { skip: skips, ..self };
                }
            }
            panic!("the words {words:?} gave the skip list {got:?}, which no row expects")
        }
    }

    #[test]
    fn test_target_filter_parses_cli_flags_and_matches_targets() {
        use super::TestTargetFilter;

        let filter =
            TestTargetFilter { lib: true, doc: false, tests: &["it_a", "it_b"], bins: &["tool"] };
        assert!(!filter.is_empty());
        assert!(!filter.include_doctests());
        assert!(!filter.doc_only());
        assert_eq!(filter.single_bin(), None);
        assert!(filter.matches_target("lib", ""));
        assert!(filter.matches_target("test", "it_a"));
        assert!(filter.matches_target("test", "it_b"));
        assert!(!filter.matches_target("test", "it_other"));
        assert!(filter.matches_target("bin", "tool"));
        assert!(!filter.matches_target("bin", "other"));
        assert!(!filter.matches_target("example", "ex"));

        let only_lib = TestTargetFilter { lib: true, doc: false, tests: &[], bins: &[] };
        assert!(only_lib.matches_target("lib", ""));
        assert!(!only_lib.matches_target("test", "it_a"));
        assert!(!only_lib.matches_target("bin", "tool"));
        assert!(!only_lib.include_doctests());
        assert!(!only_lib.doc_only());
        assert_eq!(only_lib.single_bin(), None);

        let only_doc = TestTargetFilter { lib: false, doc: true, tests: &[], bins: &[] };
        assert!(only_doc.matches_target("lib", ""));
        assert!(!only_doc.matches_target("test", "it_a"));
        assert!(!only_doc.matches_target("bin", "tool"));
        assert!(only_doc.include_doctests());
        assert!(only_doc.doc_only());

        let only_bin = TestTargetFilter { lib: false, doc: false, tests: &[], bins: &["tool"] };
        assert_eq!(only_bin.single_bin(), Some("tool"));
        assert!(only_bin.matches_target("bin", "tool"));
        assert!(!only_bin.matches_target("lib", ""));
        assert!(!only_bin.include_doctests());

        assert!(TestTargetFilter::ALL.is_empty());
        assert!(TestTargetFilter::ALL.include_doctests());
        assert!(!TestTargetFilter::ALL.doc_only());
        assert!(TestTargetFilter::ALL.matches_target("lib", ""));
        assert!(TestTargetFilter::ALL.matches_target("test", "anything"));
        assert!(TestTargetFilter::ALL.matches_target("example", "ex"));
    }

    #[test]
    fn blaze_test_processes_and_timeout_env_apply_and_refuse_conflicts() {
        // Default: process-per-test across all 8 cores, keep-going (FailFast::Off).
        let mut args = parse(&[]).unwrap();
        let mode = apply_env(&mut args, None, None, None).unwrap();
        assert_eq!(mode, ProcessMode::PerTest);
        assert!(!args.explicit_process_mode);
        let cfg = args.config(8).unwrap();
        assert_eq!(cfg.width, 8);
        assert_eq!(cfg.fail_fast, FailFast::Off);
        assert_eq!(cfg.deadline, DEFAULT_DEADLINE);

        // Explicit `BLAZE_TEST_PROCESSES=per-test` keeps full multi-core width.
        let mut args = parse(&[]).unwrap();
        let mode = apply_env(&mut args, Some("per-test"), None, None).unwrap();
        assert_eq!(mode, ProcessMode::PerTest);
        assert!(args.explicit_process_mode);
        assert_eq!(args.config(8).unwrap().width, 8);

        // Opt-out `BLAZE_TEST_PROCESSES=one` caps execution to width 1.
        let mut args = parse(&[]).unwrap();
        let mode = apply_env(&mut args, Some("one"), Some("15s"), Some(FailFast::On)).unwrap();
        assert_eq!(mode, ProcessMode::One);
        let cfg = args.config(8).unwrap();
        assert_eq!(cfg.width, 1);
        assert_eq!(cfg.deadline, Nanos(15_000_000_000));
        assert_eq!(cfg.fail_fast, FailFast::On);

        let mode = apply_env(&mut args, Some(""), None, None).unwrap();
        assert_eq!(mode, ProcessMode::PerTest);
        assert!(!args.explicit_process_mode);
        assert_eq!(args.config(8).unwrap().width, 8);

        // Explicit `--deadline` overrides `BLAZE_TEST_TIMEOUT`, while invalid `BLAZE_TEST_TIMEOUT` is still refused (Rule 3).
        let mut args = parse(&["--deadline", "500ms"]).unwrap();
        apply_env(&mut args, None, Some("15s"), None).unwrap();
        assert_eq!(args.deadline, Nanos(500_000_000));
        assert_eq!(
            apply_env(&mut args, None, Some("0ms"), None),
            Err(TestWordError::BadEnv {
                var: "BLAZE_TEST_TIMEOUT",
                value: "0ms",
                want: "a time of at least 1 ms: `30`, `30s` or `500ms`",
            })
        );

        // `BLAZE_TEST_PROCESSES=one` + `--test-threads 4` is refused by name, never silently ignored.
        let mut args = parse(&["--test-threads", "4"]).unwrap();
        assert_eq!(
            apply_env(&mut args, Some("one"), None, None),
            Err(TestWordError::ProcessesOneThreads { threads: 4 })
        );

        // Unknown `BLAZE_TEST_PROCESSES` value is refused by name.
        let mut args = parse(&[]).unwrap();
        assert_eq!(
            apply_env(&mut args, Some("threads"), None, None),
            Err(TestWordError::BadEnv {
                var: "BLAZE_TEST_PROCESSES",
                value: "threads",
                want: "`per-test` or `one`",
            })
        );

        // Conflicting pre-`--` `--fail-fast` and post-`--` `--no-fail-fast` is refused by name.
        let mut args = parse(&["--no-fail-fast"]).unwrap();
        assert_eq!(
            apply_env(&mut args, None, None, Some(FailFast::On)),
            Err(TestWordError::FailFastBoth)
        );
    }
}
