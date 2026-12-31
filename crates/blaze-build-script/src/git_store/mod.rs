//! Checked local git object ids, loose objects, pack indexes, entries and deltas for the
//! build-script `git` emulation in `git.rs` and `git_objects.rs`.

mod oid;
mod pack;
pub(crate) mod store;

pub use oid::Oid;
pub(crate) use oid::{Kind, oid_of};
#[cfg(test)]
pub(crate) use pack::DeltaWhy;
pub(crate) use pack::PackWhy;
