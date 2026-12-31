//! Store operations shared by Blaze command drivers.

#![forbid(unsafe_code)]
#![feature(random)]

pub mod bin_shelf;
pub mod bootstrap_tags;
pub mod code_store;
pub mod env_secret;
pub mod head_inspect;
pub mod record_codec;
pub mod single_flight;
pub mod store_consts;
pub mod util;

/// Only a CLI built for publication may write public records.
pub const TRUSTED_BUILDER: bool = cfg!(feature = "publish");
