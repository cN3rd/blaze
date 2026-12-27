//! Seeded property checks and planted-bug controls over labelled [`Tape`] draws.
//! `check(Config::cases(n), body)` runs `n` deterministic seeds. Failures report the
//! seed (`BLAZE_SIM_SEED` replays it) and every recorded choice; no shrink search runs.

#![forbid(unsafe_code)]
// `variant_count`: `controls` checks that a plant enum's `ALL` lists every variant but `NONE`.
#![feature(variant_count)]
#![feature(allocator_ext)]

/// Test allocator for diagnostic buffers.
pub type Root = blaze_own::testing::TestHeap;

pub mod check;
#[macro_use]
pub mod control;
pub mod draw;
pub mod flight;
#[macro_use]
pub mod kind;
#[macro_use]
pub mod limits;
pub mod observe;
#[macro_use]
pub mod search;
pub mod storage;
pub mod tape;
pub mod text;
pub use check::{Outcome, check, check_given, search};
/// Run a property in a plain `#[test]` using the same configuration and caller location as `check`.
/// Name the test `kind_simulation` inside a module named after the property for tier selection.
pub use check::check as check_prop;
pub use control::{
    ControlsFailed, Expect, MOST_PLANTS, NoPlant, Plant, Planted, Plants, Refusal, control,
    controls,
};
pub use kind::{Kind, simulate};
pub use limits::{Limits, Point, PointId, SimLimits, tiny_cap};
pub use observe::ObserveMode;
pub use storage::{
    STORAGE_SECTOR_BYTES, StorageFault, StorageFaultKind, StorageFaultPoint, StorageFaultState,
    StorageFaultSwarm, StorageFaultTarget, TearGranularity,
};
pub use flight::{Flight, Nanos};
pub use search::{
    Broke, Broken, Config, Ended, Failed, Failure, Given, GivenError, Origin, Passed, Verdict,
};
pub use tape::{Choice, Int, Note, Record, Tail, Tape};

