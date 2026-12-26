//! Shelf inspection used by doctor and garbage collection.

pub(crate) use blaze_cli_store_ops::bin_shelf::{
    DEFAULT_KEEP_RECENT, ShelfGc, doctor_history, is_snapshot_hash_name,
};
