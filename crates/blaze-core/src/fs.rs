//! File mappings and directory privacy helpers.

#[expect(unsafe_code, reason = "mmap and MapViewOfFile, and the byte view of what they map")]
mod mapped;

mod private;

pub use mapped::{Advice, MapOptions, Mapped, MappedWrite, granularity};
pub(crate) use mapped::{map, map_extent, map_write};
pub use private::{check_dir_private, check_home_dir_private};

