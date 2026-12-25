//! Batch content IDs under one prehashed domain key, without scratch allocation.

use core::{alloc::Allocator, marker::PhantomData};

use crate::{ContentId, b3::{self, ContextKey}};

pub struct ManyScratch<A: Allocator + Clone>(PhantomData<A>);

impl<A: Allocator + Clone> ManyScratch<A> {
    pub fn new_in(_alloc: A) -> Self {
        Self(PhantomData)
    }
}

pub(super) fn of_many_into<A: Allocator + Clone>(
    key: &ContextKey,
    inputs: &[&[u8]],
    out: &mut [ContentId],
    _scratch: &mut ManyScratch<A>,
) {
    crate::hashed_many(inputs);
    for (slot, input) in out.iter_mut().zip(inputs) {
        *slot = ContentId(b3::derive_key_with(key, input));
    }
}
