//! File mappings and directory privacy helpers.
#![deny(unsafe_code)]

#[expect(unsafe_code, reason = "mmap and MapViewOfFile, and the byte view of what they map")]
mod mapped;

mod private;

pub(crate) use mapped::map;
pub use mapped::{Advice, MapOptions, Mapped, granularity};
pub use private::{check_dir_private, check_home_dir_private};
