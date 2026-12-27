//! Batch content IDs under one prehashed domain key, without scratch allocation.

use crate::{
    ContentId,
    b3::{self, ContextKey},
};

pub struct ManyScratch;

impl ManyScratch {
    pub fn new() -> Self {
        Self
    }
}

pub(super) fn of_many_into(
    key: &ContextKey,
    inputs: &[&[u8]],
    out: &mut [ContentId],
    _scratch: &mut ManyScratch,
) {
    for (slot, input) in out.iter_mut().zip(inputs) {
        *slot = ContentId(b3::derive_key_with(key, input));
    }
}
