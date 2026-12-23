//! Where a request's head or a response's body is written: a std vector, or a blaze-own arena
//! vector a caller still holds.

#![blaze::sans_io]

use blaze_own::cap::VecCompat;
use core::alloc::Allocator;

use alloc::vec::Vec;

use blaze_own::AllocFailure;

use crate::Why;

/// A byte buffer the writer and the parser append to.
pub trait Out {
    /// Room for `more` bytes, or why there is none.
    fn try_reserve_more(&mut self, more: usize) -> Result<(), Why>;
    /// `bytes` appended, or why they could not be.
    fn try_put(&mut self, bytes: &[u8]) -> Result<(), Why>;
}

impl Out for Vec<u8> {
    fn try_reserve_more(&mut self, more: usize) -> Result<(), Why> {
        self.try_reserve(more).map_err(|_| Why::Reserve { bytes: more })
    }

    fn try_put(&mut self, bytes: &[u8]) -> Result<(), Why> {
        self.try_reserve(bytes.len()).map_err(|_| Why::Reserve { bytes: bytes.len() })?;
        self.extend_from_slice(bytes);
        Ok(())
    }
}

impl<B: Allocator> Out for blaze_own::Vec<u8, B> {
    fn try_reserve_more(&mut self, more: usize) -> Result<(), Why> {
        self.try_reserve(more).map_err(blaze_own::AllocFailure::from).map_err(Why::Alloc)
    }

    fn try_put(&mut self, bytes: &[u8]) -> Result<(), Why> {
        self.try_extend_from_slice(bytes).map_err(|e: AllocFailure| Why::Alloc(e))
    }
}
