//! The flow, one mid-level form per body, and the move and borrow checks over it
//! (docs/plan/design/flow.md, decision D61).
//!
//! - [`flow`]: typed ids, the body as flat tables (places interned by parent, statements in one
//!   array, blocks as ranges of it), a builder for hand-made flows and a printer with a stable text.
//! - [`moves`]: the move check: maybe-initialized and maybe-uninitialized as forward bitset
//!   dataflows, the three findings, and the drop kind the builder's drop elaboration reads.
//! - [`loans`]: the borrow check: accesses and their conflicts, liveness, two-phase activation,
//!   tier one (location-insensitive) and tier two (the Polonius rules, as stated).
//! - [`semiring`]: packed relation closure and gen/kill propagation for cyclic dataflow.
//! - [`record`]: one body's record: findings, and the [`record::Checked`] proof the builder takes.
//! - [`view_borrows`]: field-level split-borrow view loan checker for partial-borrow views
//!   (`&mut S.{a, b}` + `&S.{c}`) and `Soa<T>` split-column borrows.
//!
//! Every analysis is a sans-IO function of a flow; every loop
//! over a graph is bounded. Tier two counts deterministic work and refuses the body
//! with [`flow::Bound::TierTwo`] if its budget is exhausted.

#![forbid(unsafe_code)]

#[cfg(test)]
#[track_caller]
fn must_ok<T, E: core::fmt::Debug>(result: Result<T, E>, msg: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{msg}: {error:?}"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_err<T: core::fmt::Debug, E>(result: Result<T, E>, msg: &str) -> E {
    match result {
        Err(error) => error,
        Ok(value) => panic!("{msg}: unexpected success {value:?}"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_some<T>(value: Option<T>, msg: &str) -> T {
    match value {
        Some(value) => value,
        None => panic!("{msg}"),
    }
}

#[inline]
pub const fn wide(index: u32) -> usize {
    index as usize
}

#[inline]
fn low32(index: usize) -> u32 {
    index as u32
}

#[inline]
fn count64(count: usize) -> u64 {
    count as u64
}

pub mod bits;
pub mod cert;
pub mod flow;
pub mod loans;
pub mod moves;
pub mod record;
pub mod semiring;
#[cfg(test)]
#[path = "tests/soundness_oracle.rs"]
mod soundness_oracle;
pub mod suspend;
pub mod view_borrows;

#[cfg(test)]
mod dst_tests;
#[cfg(test)]
mod operand_order_tests;
#[cfg(test)]
mod place_mark_tests;
#[cfg(test)]
mod suspend_tests;
#[cfg(test)]
mod tests;

pub use flow::{
    Block, BorrowKind, Bound, Flow, FlowBuilder, FlowError, Loan, Local, Operand, Origin, Place,
    PlaceMark, Point, Proj, Span, Stmt, StmtKind, Value,
};
pub use loans::{BorrowFinding, Kept, LoanParts, LocalBorrowQueries, LocalBorrowState, TierOne};
pub use moves::{DropKind, MoveFinding, MoveFindingKind, MoveOut};
pub use record::{Checked, Record, check, check_named};
pub use suspend::{Saved, SavedPlan, saved, saved_plan};
pub use view_borrows::{
    FieldMask, ViewLoan, ViewLoanConflict, ViewLoanCounter, ViewLoanKind, ViewLoanSet,
};
