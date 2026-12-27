//! Leaf record types, instruction encodings, unwind/EH tables, and data records for blaze
//! (docs/plan/design/run.md, "End state").
//!
//! The unified code record format (`bzcode10`: `Emitted`, `Sealed`, `RecordView`, `seal`,
//! `encode`, `read`, `place`) lives in `blaze-tier::record`.

#![no_std]
// #![blaze::sans_io]
// #![deny(blaze::sans_io_core)]
// #![deny(blaze::std_use)]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod a64;
pub mod datum;
pub mod eh;
pub mod image;
pub mod place;
pub mod record;
pub mod tls;
pub mod trap;
pub mod unwind;

pub use record::{CodeId, InstanceKey, Read};

/// Output for datum and unwind encoders. Unwind entries patch lengths and
/// addresses in place.
pub trait ByteSink {
    fn bytes_mut(&mut self) -> &mut [u8];
    fn clear(&mut self);
    fn extend_from_slice(&mut self, bytes: &[u8]);

    fn push(&mut self, byte: u8) {
        self.extend_from_slice(&[byte]);
    }
}

impl ByteSink for alloc::vec::Vec<u8> {
    fn bytes_mut(&mut self) -> &mut [u8] {
        self.as_mut_slice()
    }

    fn clear(&mut self) {
        alloc::vec::Vec::clear(self);
    }

    fn extend_from_slice(&mut self, bytes: &[u8]) {
        alloc::vec::Vec::extend_from_slice(self, bytes);
    }
}

#[cfg(test)]
mod datum_tests;
#[cfg(test)]
mod eh_tests;
