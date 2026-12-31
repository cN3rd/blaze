//! Bounded seeded property runs. A failed seed and its recorded choices are the reproduction.

use rand_xoshiro::{SplitMix64, rand_core::SeedableRng};

use crate::limits::{Point, PointId};
use crate::observe::{ObserveMode, Tally};
use crate::tape::{Record, Tail, Tape};
use crate::text::{self, TextError};

pub const SEED: &str = "BLAZE_SIM_SEED";
pub const SEEDS: &str = "BLAZE_SIM_SEEDS";
pub const TAPE: &str = "BLAZE_SIM_TAPE";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub cases: u32,
    pub first: u64,
    pub shrink_runs: u32,
    pub most_choices: u32,
    pub given: Given,
    pub must_reach: &'static [&'static str],
    pub must_reach_points: &'static [PointId],
    pub observe: ObserveMode,
}

impl Config {
    pub const DEFAULT: Config = Config {
        cases: 256,
        first: 0,
        shrink_runs: 1000,
        most_choices: Tape::MOST_CHOICES,
        given: Given::NOTHING,
        must_reach: &[],
        must_reach_points: &[],
        observe: ObserveMode::Observe,
    };

    pub const fn cases(cases: u32) -> Self {
        Self { cases, ..Self::DEFAULT }
    }
    pub const fn first(mut self, first: u64) -> Self {
        self.first = first;
        self
    }
    // The runner's optional case board still uses this limit; local checks do not shrink.
    pub const fn shrink_runs(mut self, runs: u32) -> Self {
        self.shrink_runs = runs;
        self
    }
    pub const fn most_choices(mut self, most: u32) -> Self {
        self.most_choices = most;
        self
    }
    pub const fn must_reach(mut self, points: &'static [&'static str]) -> Self {
        self.must_reach = points;
        self
    }
    pub const fn must_reach_points(mut self, points: &'static [PointId]) -> Self {
        self.must_reach_points = points;
        self
    }
    pub const fn observe(mut self, mode: ObserveMode) -> Self {
        self.observe = mode;
        self
    }
    pub fn given(mut self, given: Given) -> Self {
        self.given = given;
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Given {
    pub seed: Option<u64>,
    pub seeds: Option<u32>,
    pub tape: Option<Vec<u64>>,
}

impl Given {
    pub const NOTHING: Given = Given { seed: None, seeds: None, tape: None };

    pub fn parse(
        seed: Option<&str>,
        seeds: Option<&str>,
        tape: Option<&str>,
    ) -> Result<Self, GivenError> {
        fn number(setting: &'static str, value: &str) -> Result<u64, GivenError> {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(GivenError::NotANumber { setting, value: value.into() });
            }
            value.parse().map_err(|_| GivenError::NotANumber { setting, value: value.into() })
        }
        let seed = seed.map(|value| number(SEED, value)).transpose()?;
        let seeds = seeds
            .map(|value| {
                let parsed = number(SEEDS, value)?;
                u32::try_from(parsed)
                    .map_err(|_| GivenError::NotANumber { setting: SEEDS, value: value.into() })
            })
            .transpose()?;
        Self::validate_selection(seed, seeds, tape.is_some())?;
        let tape = tape
            .map(|value| text::parse(value).map_err(|error| GivenError::Tape { error }))
            .transpose()?;
        Ok(Self { seed, seeds, tape })
    }

    fn validate_selection(
        seed: Option<u64>,
        seeds: Option<u32>,
        tape: bool,
    ) -> Result<(), GivenError> {
        if seeds == Some(0) {
            return Err(GivenError::ZeroSeeds);
        }
        if tape && seed.is_some() {
            return Err(GivenError::TapeWith { setting: SEED });
        }
        if tape && seeds.is_some() {
            return Err(GivenError::TapeWith { setting: SEEDS });
        }
        if seed.is_some() && seeds.is_some() {
            return Err(GivenError::SeedWithSeeds);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GivenError {
    NotANumber { setting: &'static str, value: String },
    Tape { error: TextError },
    TapeWith { setting: &'static str },
    ZeroSeeds,
    SeedWithSeeds,
}

impl core::fmt::Display for GivenError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotANumber { setting, value } => {
                write!(f, "`{setting}` is `{value}`, which is not a decimal number in range")
            }
            Self::Tape { error } => write!(f, "`{TAPE}`: {error}"),
            Self::TapeWith { setting } => write!(f, "`{TAPE}` cannot be given with `{setting}`"),
            Self::ZeroSeeds => write!(f, "`{SEEDS}` must be positive"),
            Self::SeedWithSeeds => write!(f, "`{SEED}` cannot be given with `{SEEDS}`"),
        }
    }
}
impl core::error::Error for GivenError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    Passed,
    Failed(Failure),
    Discarded,
}
impl Ended {
    pub(crate) fn check_record(&self, record: &Record, most: u32) -> Result<(), &'static str> {
        if !matches!(u32::try_from(record.choices.len()), Ok(len) if len <= most) {
            return Err("blaze-sim: record exceeds the configured choice bound");
        }
        if record.overran && !matches!(self, Ended::Failed(_)) {
            return Err("blaze-sim: a choice overrun must be reported as a failure");
        }
        if record.discarded && matches!(self, Ended::Passed) {
            return Err("blaze-sim: a discarded case cannot pass");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub origin: Origin,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Broke {
    Oracle(String),
    Harness(String),
}
impl core::fmt::Display for Broke {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Oracle(text) => write!(f, "the oracle: {text}"),
            Self::Harness(text) => write!(f, "the harness: {text}"),
        }
    }
}
impl core::error::Error for Broke {}

pub type SaidPart<'a> = &'a dyn core::fmt::Display;
#[doc(hidden)]
pub fn said(parts: &[SaidPart<'_>]) -> String {
    use core::fmt::Write;
    let mut text = String::new();
    for part in parts {
        write!(text, "{part}").expect("writing to String cannot fail");
    }
    text
}
#[macro_export]
macro_rules! broke {
    (oracle: $($part:expr),+ $(,)?) => {
        $crate::Broke::oracle_parts(&[$(&$part as &dyn core::fmt::Display),+])
    };
    (harness: $($part:expr),+ $(,)?) => {
        $crate::Broke::harness_parts(&[$(&$part as &dyn core::fmt::Display),+])
    };
}
impl Broke {
    pub fn oracle_parts(parts: &[SaidPart<'_>]) -> Self {
        Self::Oracle(said(parts))
    }
    pub fn harness_parts(parts: &[SaidPart<'_>]) -> Self {
        Self::Harness(said(parts))
    }
    pub fn oracle(why: impl AsRef<str>) -> Self {
        Self::Oracle(why.as_ref().into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Broken<E> {
    Oracle(E),
    Harness(String),
}
impl<E: core::fmt::Display> core::fmt::Display for Broken<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Oracle(error) => write!(f, "the oracle: {error}"),
            Self::Harness(text) => write!(f, "the harness: {text}"),
        }
    }
}
impl<E: core::fmt::Display + core::fmt::Debug> core::error::Error for Broken<E> {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Panic { at: String },
    Oracle,
    Harness,
    Error,
    Overran,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    Given,
    Generate,
}
pub struct Proposal<'a> {
    pub phase: Phase,
    pub prefix: &'a [u64],
    pub tail: Tail,
}
pub enum Next<'a> {
    Run(Proposal<'a>),
    Done(&'a Verdict),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passed {
    pub cases: u32,
    pub discarded: u32,
    pub choices: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed {
    pub seed: Option<u64>,
    pub case: u32,
    pub cases: u32,
    pub failure: Failure,
    pub first_len: u32,
    pub least: Record,
    pub shrink_runs: u32,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Passed(Passed),
    Failed(Failed),
    NotAFunction { seed: Option<u64>, tape: Vec<u64>, first: Failure, again: Ended },
    DrewNothing { cases: u32 },
    AllDiscarded { cases: u32 },
    Unreached { cases: u32, missing: Vec<&'static str> },
    Misfit { clamped: u32, unused: u32, ended: Ended },
}

/// A seed proposes one case; no candidate tapes or shrink passes are generated.
pub struct Search {
    config: Config,
    first: u64,
    count: u32,
    ran: u32,
    discarded: u32,
    choices: u64,
    drew: bool,
    reached: Vec<&'static str>,
    tally: Tally,
    result: Option<Verdict>,
}
impl Search {
    pub fn new(config: Config) -> Self {
        if let Err(error) = Given::validate_selection(
            config.given.seed,
            config.given.seeds,
            config.given.tape.is_some(),
        ) {
            panic!("blaze-sim: {error}");
        }

        let count = if config.given.seed.is_some() || config.given.tape.is_some() {
            1
        } else {
            config.given.seeds.unwrap_or(config.cases)
        };
        let first = config.given.seed.unwrap_or(config.first);
        Self {
            config,
            first,
            count,
            ran: 0,
            discarded: 0,
            choices: 0,
            drew: false,
            reached: Vec::new(),
            tally: Tally::new(),
            result: None,
        }
    }
    pub fn tally(&self) -> &Tally {
        &self.tally
    }
    pub fn reached(&self) -> &[&'static str] {
        &self.reached
    }
    pub fn reached_point<P: Point>(&self, point: P) -> bool {
        self.reached.contains(&point.id().path())
    }
    pub(crate) fn most_choices(&self) -> u32 {
        self.config.most_choices
    }
    pub(crate) fn most_runs(&self) -> u64 {
        u64::from(self.count)
    }
    pub fn next(&mut self) -> Next<'_> {
        if self.result.is_none() && self.ran >= self.count {
            let missing = self
                .config
                .must_reach
                .iter()
                .copied()
                .chain(self.config.must_reach_points.iter().map(|point| point.path()))
                .filter(|point| !self.reached.contains(point))
                .collect::<Vec<_>>();
            self.result = Some(if !missing.is_empty() {
                Verdict::Unreached { cases: self.count, missing }
            } else if self.count == 0 || self.discarded == self.count {
                Verdict::AllDiscarded { cases: self.count }
            } else if !self.drew {
                Verdict::DrewNothing { cases: self.count }
            } else {
                Verdict::Passed(Passed {
                    cases: self.count,
                    discarded: self.discarded,
                    choices: self.choices,
                })
            });
        }
        if let Some(result) = &self.result {
            return Next::Done(result);
        }
        let (phase, prefix, tail) = if let Some(values) = self.config.given.tape.as_deref() {
            (Phase::Given, values, Tail::Calm)
        } else {
            (
                Phase::Generate,
                &[][..],
                Tail::Seeded(SplitMix64::seed_from_u64(
                    self.first.wrapping_add(u64::from(self.ran)),
                )),
            )
        };
        Next::Run(Proposal { phase, prefix, tail })
    }
    pub fn ran(&mut self, record: &Record, ended: Ended) {
        if self.result.is_some() || self.ran >= self.count {
            panic!("blaze-sim: no case pending");
        }
        let ended = if let Err(error) = ended.check_record(record, self.config.most_choices) {
            Ended::Failed(Failure { origin: Origin::Harness, text: error.into() })
        } else {
            ended
        };
        self.ran += 1;
        self.choices += record.choices.len() as u64;
        self.drew |= !record.choices.is_empty();
        if self.config.given.tape.is_some() && (record.clamped != 0 || record.unused != 0) {
            self.result =
                Some(Verdict::Misfit { clamped: record.clamped, unused: record.unused, ended });
            return;
        }
        match ended {
            Ended::Failed(failure) => {
                self.result = Some(Verdict::Failed(Failed {
                    seed: self
                        .config
                        .given
                        .tape
                        .is_none()
                        .then(|| self.first.wrapping_add(u64::from(self.ran - 1))),
                    case: self.ran,
                    cases: self.count,
                    failure,
                    first_len: record.choices.len().try_into().unwrap_or(u32::MAX),
                    least: record.clone(),
                    shrink_runs: 0,
                }))
            }
            Ended::Discarded => self.discarded += 1,
            Ended::Passed => {
                self.tally.case(record);
                for point in record.reached.as_slice() {
                    if !self.reached.contains(point) {
                        self.reached.push(point);
                    }
                }
            }
        }
    }
    pub(crate) fn run_limit(&mut self) -> Verdict {
        let result = Verdict::Failed(Failed {
            seed: None,
            case: self.ran,
            cases: self.count,
            failure: Failure {
                origin: Origin::Harness,
                text: "blaze-sim: the search exceeded its run limit".into(),
            },
            first_len: 0,
            least: Record::new(),
            shrink_runs: 0,
        });
        self.result = Some(result.clone());
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broke_parts_keep_their_display_order() {
        assert_eq!(crate::broke!(oracle: "value ", 42).to_string(), "the oracle: value 42");
        assert_eq!(crate::broke!(harness: "step ", 7).to_string(), "the harness: step 7");
    }

    #[test]
    fn failing_seed_replays_with_its_recorded_choices() {
        let body = |tape: &Tape| {
            let value = tape.index(17, "choice");
            if value == 3 { Err(Broke::oracle("failure")) } else { Ok(()) }
        };
        let first = crate::check::search(Config::cases(128), body);
        let Verdict::Failed(failed) = first else {
            panic!("failing seed was not found: {first:?}")
        };
        let seed = failed.seed.expect("a seeded failure");
        assert_eq!(failed.failure.origin, Origin::Oracle);
        assert_eq!(failed.shrink_runs, 0);
        assert_eq!(
            crate::check::search(
                Config::cases(128).given(Given { seed: Some(seed), ..Given::NOTHING }),
                body
            ),
            Verdict::Failed(Failed { case: 1, cases: 1, ..failed })
        );
    }

    #[test]
    fn missing_reach_point_fails_after_all_seeds() {
        let verdict = crate::check::search(Config::cases(4).must_reach(&["never"]), |tape| {
            tape.reached("elsewhere");
        });
        assert_eq!(verdict, Verdict::Unreached { cases: 4, missing: vec!["never"] });
    }
}
