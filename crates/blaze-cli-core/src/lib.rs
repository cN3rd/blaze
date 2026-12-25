//! Shared host-side services for Blaze command drivers.

#![feature(register_tool)]
#![register_tool(blaze)]
#![forbid(unsafe_code)]
#![feature(btreemap_alloc)]

extern crate alloc;

pub mod env;
pub mod failure;
pub mod fast_run;
pub mod item_name;
pub mod list_name;
pub mod native_cc_cache;
pub mod proc_callers;
pub mod proc_env;
#[cfg(test)]
mod proc_env_pkg_meta_tests;
#[cfg(test)]
mod proc_env_unknown_tests;
pub mod seal;
pub mod single_flight;
pub mod jit_progress;
pub mod status;
pub mod store_consts;
pub mod telemetry;
pub mod test_sandbox;
