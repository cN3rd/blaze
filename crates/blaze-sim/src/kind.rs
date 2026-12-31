//! Test-kind leaves used by Blaze's test runner.

use crate::check::Outcome;
use crate::observe::ObserveMode;
use crate::{Config, Tape, check};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Unit,
    Simulation,
    World,
    Scale,
    Process,
}
impl Kind {
    pub const ALL: [Self; 5] =
        [Self::Unit, Self::Simulation, Self::World, Self::Scale, Self::Process];
    pub const fn leaf(self) -> &'static str {
        match self {
            Self::Unit => "kind_unit",
            Self::Simulation => "kind_simulation",
            Self::World => "kind_world",
            Self::Scale => "kind_scale",
            Self::Process => "kind_process",
        }
    }
    pub fn of_test(test: &str) -> Option<Self> {
        let last = test.rsplit("::").next()?;
        Self::ALL.into_iter().find(|kind| kind.leaf() == last)
    }
}
#[track_caller]
pub fn simulate<O: Outcome>(config: Config, body: impl FnMut(&Tape) -> O) {
    check(config.observe(ObserveMode::Enforce), body);
}

#[macro_export]
macro_rules! kind_test {
    ($(#[$meta:meta])* unit fn $name:ident() $body:block) => {
        $(#[$meta])* fn $name() $body
        mod $name { #[test] fn kind_unit() { super::$name() } }
    };
    ($(#[$meta:meta])* simulation fn $name:ident() $body:block) => {
        $(#[$meta])* fn $name() $body
        mod $name { #[test] fn kind_simulation() { super::$name() } }
    };
    ($(#[$meta:meta])* world fn $name:ident() $body:block) => {
        $(#[$meta])* fn $name() $body
        mod $name { #[test] fn kind_world() { super::$name() } }
    };
    ($(#[$meta:meta])* scale fn $name:ident() $body:block) => {
        $(#[$meta])* fn $name() $body
        mod $name { #[test] fn kind_scale() { super::$name() } }
    };
    ($(#[$meta:meta])* process fn $name:ident() $body:block) => {
        $(#[$meta])* fn $name() $body
        mod $name { #[test] fn kind_process() { super::$name() } }
    };
}
