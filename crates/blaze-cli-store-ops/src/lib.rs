//! Store operations shared by Blaze command drivers.

#![feature(register_tool)]
#![register_tool(blaze)]
#![forbid(unsafe_code)]
#![feature(allocator_ext)]

pub mod bin_shelf;
pub mod bootstrap_tags;
pub mod code_store;
pub mod env_secret;
pub mod git_replay;
pub mod record_codec;
pub mod remote_cas_client;
pub mod singleflight;
pub mod store_usage;

/// Only a CLI built for publication may write public records.
pub const TRUSTED_BUILDER: bool = cfg!(feature = "publish");
