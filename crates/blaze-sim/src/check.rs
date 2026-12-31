//! Run deterministic seeds and report the first failing seed and its choices.

use std::cell::Cell;
use std::panic::{self, AssertUnwindSafe, Location};
use std::sync::Once;

use crate::observe::{self, ObserveMode};
use crate::search::{
    Broke, Broken, Config, Ended, Failure, Given, Next, Origin, SEED, SEEDS, Search, TAPE, Verdict,
};
use crate::tape::{Record, Tail, Tape};

pub trait Outcome {
    fn ended(self) -> Ended;
}

impl Outcome for () {
    fn ended(self) -> Ended {
        Ended::Passed
    }
}
impl Outcome for Result<(), Broke> {
    fn ended(self) -> Ended {
        match self {
            Ok(()) => Ended::Passed,
            Err(Broke::Oracle(text)) => Ended::Failed(Failure { origin: Origin::Oracle, text }),
            Err(Broke::Harness(text)) => Ended::Failed(Failure { origin: Origin::Harness, text }),
        }
    }
}
impl<E: std::fmt::Display> Outcome for Result<(), Broken<E>> {
    fn ended(self) -> Ended {
        match self {
            Ok(()) => Ended::Passed,
            Err(Broken::Oracle(error)) => {
                Ended::Failed(Failure { origin: Origin::Oracle, text: error.to_string() })
            }
            Err(Broken::Harness(text)) => Ended::Failed(Failure { origin: Origin::Harness, text }),
        }
    }
}
impl Outcome for Result<(), String> {
    fn ended(self) -> Ended {
        match self {
            Ok(()) => Ended::Passed,
            Err(text) => Ended::Failed(Failure { origin: Origin::Error, text }),
        }
    }
}

thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    static PANIC: Cell<Option<(String, String)>> = const { Cell::new(None) };
}
struct Inside;
impl Inside {
    fn enter() -> Self {
        DEPTH.with(|depth| depth.set(depth.get() + 1));
        Inside
    }
}
impl Drop for Inside {
    fn drop(&mut self) {
        DEPTH.with(|depth| depth.set(depth.get() - 1));
    }
}

fn install_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            if DEPTH.try_with(Cell::get).unwrap_or(0) == 0 {
                previous(info);
                return;
            }
            let at = info.location().map_or_else(
                || "unknown".to_owned(),
                |at| format!("{}:{}:{}", at.file(), at.line(), at.column()),
            );
            let text = info
                .payload()
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| info.payload().downcast_ref::<&str>().map(|text| (*text).to_owned()))
                .unwrap_or_else(|| "non-text panic".to_owned());
            let _ = PANIC.try_with(|kept| kept.set(Some((at, text))));
        }));
    });
}

pub fn search<O: Outcome>(config: Config, body: impl FnMut(&Tape) -> O) -> Verdict {
    config.observe.refused_without_driver();
    search_observing(config, body).0
}

pub(crate) fn search_observing<O: Outcome>(
    config: Config,
    body: impl FnMut(&Tape) -> O,
) -> (Verdict, Search) {
    run(config, body)
}

fn run<O: Outcome>(config: Config, mut body: impl FnMut(&Tape) -> O) -> (Verdict, Search) {
    install_hook();
    let _inside = Inside::enter();
    let mut search = Search::new(config);
    let tape = Tape::new(&[], Tail::Calm, search.most_choices());
    let mut record = Record::new();
    let most_runs = search.most_runs();
    for count in 0..=most_runs {
        let proposal = match search.next() {
            Next::Done(verdict) => return (verdict.clone(), search),
            Next::Run(_) if count == most_runs => break,
            Next::Run(proposal) => proposal,
        };
        tape.reset(proposal.prefix, proposal.tail);
        PANIC.with(|kept| kept.set(None));
        let result = panic::catch_unwind(AssertUnwindSafe(|| body(&tape)));
        let caught = PANIC.with(Cell::take);
        tape.finish(&mut record);
        let ended = if record.overran {
            Ended::Failed(Failure {
                origin: Origin::Overran,
                text: caught.map_or_else(
                    || "the case drew more than its bound of choices".to_owned(),
                    |(_, text)| text,
                ),
            })
        } else if record.discarded {
            Ended::Discarded
        } else {
            match result {
                Ok(value) => value.ended(),
                Err(_) => {
                    let (at, text) = caught
                        .unwrap_or_else(|| ("unknown".to_owned(), "non-text panic".to_owned()));
                    Ended::Failed(Failure { origin: Origin::Panic { at }, text })
                }
            }
        };
        search.ran(&record, ended);
    }
    (search.run_limit(), search)
}

pub(crate) fn enforced(
    mode: ObserveMode,
    verdict: &Verdict,
    tally: &observe::Tally,
    place: &str,
) -> Option<String> {
    if mode != ObserveMode::Enforce || !matches!(verdict, Verdict::Passed(_)) {
        return None;
    }
    let mut lines = observed_lines();
    (tally.never_varied_into(&mut lines) != 0)
        .then(|| format!("blaze-sim: `{place}`: never varied:\n{lines}"))
}

#[track_caller]
pub fn check<O: Outcome>(config: Config, body: impl FnMut(&Tape) -> O) {
    if let Err(error) = check_declared(config, body) {
        panic!("{error}");
    }
}

#[track_caller]
pub(crate) fn check_declared<O: Outcome>(
    config: Config,
    body: impl FnMut(&Tape) -> O,
) -> Result<bool, String> {
    let given = environment();
    let given = if given == Given::NOTHING { config.given.clone() } else { given };
    let declared = given.seed.is_none()
        && given.tape.is_none()
        && given.seeds.unwrap_or(config.cases) == config.cases;
    check_given(config, given, body)?;
    Ok(declared)
}

#[track_caller]
pub fn check_given<O: Outcome>(
    config: Config,
    given: Given,
    body: impl FnMut(&Tape) -> O,
) -> Result<(), String> {
    let at = Location::caller();
    let mode = config.observe;
    let (verdict, searched) = search_observing(config.given(given), body);
    let mut lines = observed_lines();
    searched.tally().lines_into(&mut lines);
    say_observed(at, &lines);
    let here = with_test_name(|test| place(at, test));
    if let Some(error) = enforced(mode, &verdict, searched.tally(), &here) {
        return Err(error);
    }
    match verdict {
        Verdict::Passed(passed) => {
            println!("blaze-sim: {here}: {} cases, {} choices", passed.cases, passed.choices);
            Ok(())
        }
        _ => Err(report_here(&verdict, at)),
    }
}

#[expect(clippy::disallowed_methods, reason = "the test driver reads replay settings")]
fn environment() -> Given {
    let read = |key| {
        std::env::var(key).unwrap_or_else(|error| match error {
            std::env::VarError::NotPresent => String::new(),
            std::env::VarError::NotUnicode(value) => {
                panic!("blaze-sim: `{key}` is not Unicode ({value:?})")
            }
        })
    };
    let seed = read(SEED);
    let seeds = read(SEEDS);
    let tape = read(TAPE);
    Given::parse(
        (!seed.is_empty()).then_some(seed.as_str()),
        (!seeds.is_empty()).then_some(seeds.as_str()),
        (!tape.is_empty()).then_some(tape.as_str()),
    )
    .unwrap_or_else(|error| panic!("blaze-sim: {error}"))
}

pub(crate) fn observed_lines() -> String {
    String::new()
}
#[expect(clippy::print_stderr, reason = "test harness diagnostics")]
pub(crate) fn say_observed(at: &Location<'_>, lines: &str) {
    if !lines.is_empty() {
        let mut block = observed_lines();
        observe::block(&with_test_name(|test| place(at, test)), lines, &mut block);
        eprint!("{block}");
    }
}
pub(crate) fn with_test_name<R>(then: impl FnOnce(Option<&str>) -> R) -> R {
    let thread = std::thread::current();
    then(thread.name().filter(|name| *name != "main"))
}
pub(crate) fn place(at: &Location<'_>, test: Option<&str>) -> String {
    test.map_or_else(|| format!("{}:{}", at.file(), at.line()), str::to_owned)
}
pub(crate) fn report_here(verdict: &Verdict, at: &Location<'_>) -> String {
    with_test_name(|test| report(verdict, at, test))
}
pub fn report(verdict: &Verdict, at: &Location<'_>, test: Option<&str>) -> String {
    let name = place(at, test);
    match verdict {
        Verdict::Passed(passed) => format!("blaze-sim: `{name}` passed: {} cases", passed.cases),
        Verdict::Failed(failed) => {
            let mut out = format!(
                "blaze-sim: `{name}` failed at seed {:?} (case {} of {}): {}\n",
                failed.seed, failed.case, failed.cases, failed.failure.text
            );
            for choice in &failed.least.choices {
                out.push_str(&format!(
                    "  {} = {} of 0..={}\n",
                    choice.label, choice.value, choice.most
                ));
            }
            for note in &failed.least.notes {
                out.push_str(&format!("  note [{}] {}\n", note.at, note.text));
            }
            if let Some(seed) = failed.seed {
                out.push_str(&format!("replay: {SEED}={seed}\n"));
            }
            out
        }
        Verdict::Unreached { missing, .. } => {
            format!("blaze-sim: `{name}`: unreached: {missing:?}")
        }
        other => format!("blaze-sim: `{name}`: {other:?}"),
    }
}
