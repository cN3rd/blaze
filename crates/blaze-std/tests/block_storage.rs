//! Integration test entry point running `bstd::block`'s TigerBeetle-style storage engine DSTs
//! (`src/block/storage_tests.rs`) directly against the public `bstd::block` API.


pub use bstd::block::*;
// `storage_tests.rs` names `crate::int`, which is `bstd::int` in bstd itself.
use bstd::int;

#[path = "../src/block/storage_tests.rs"]
mod storage_tests;
