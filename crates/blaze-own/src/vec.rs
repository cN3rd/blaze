//! [`Vec`]: std's growable array in an allocator the caller names (Phase 5 option A,
//! docs/plan/design/allocator-model.md): `alloc::vec::Vec<T, A>`, the arena kept as `A`. The
//! arena vector's methods std lacks are [`crate::cap::VecCompat`] and
//! [`crate::cap::VecInCompat`].

use core::{
    alloc::Allocator,
    ops::{Bound, Range, RangeBounds},
};

use crate::{error::AllocFailure, make::CloneIn};

/// A growable array of `T` in `A`: std's.
pub type Vec<T, A> = alloc::vec::Vec<T, A>;
pub(crate) use alloc::vec::{Drain, IntoIter};

/// A value [`crate::cap::VecCompat::try_push`] could not push, given back with why.
#[derive(Debug)]
pub struct Refused<T> {
    pub value: T,
    pub why: AllocFailure,
}

#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn out_of_bounds(what: &'static str, index: usize, len: usize) -> ! {
    panic!("blaze_own::{what}: index {index} is out of bounds of the length {len}")
}

/// `range` as a start and an end within `len`.
#[track_caller]
pub(crate) fn range_of(range: &impl RangeBounds<usize>, len: usize, what: &'static str) -> Range<usize> {
    let start = match range.start_bound() {
        Bound::Included(&start) => start,
        Bound::Excluded(&start) => match start.checked_add(1) {
            Some(start) => start,
            None => panic!("blaze_own::{what}: the range starts after usize::MAX"),
        },
        Bound::Unbounded => 0,
    };
    let end = match range.end_bound() {
        Bound::Included(&end) => match end.checked_add(1) {
            Some(end) => end,
            None => panic!("blaze_own::{what}: the range ends at usize::MAX inclusive"),
        },
        Bound::Excluded(&end) => end,
        Bound::Unbounded => len,
    };
    if start > end {
        panic!("blaze_own::{what}: the range starts at {start}, after its end {end}");
    }
    if end > len {
        panic!("blaze_own::{what}: the range ends at {end}, past the length {len}");
    }
    start..end
}

/// `collect` with the allocator named: `iter.collect_in(alloc)`.
pub trait CollectIn: Iterator + Sized {
    fn collect_in<A: Allocator>(self, alloc: A) -> Vec<Self::Item, A> {
        let mut out = Vec::new_in(alloc);
        out.extend(self);
        out
    }
}

impl<I: Iterator> CollectIn for I {}

/// Copies of `values` in a vector of exactly their length in `alloc`. A refusal drops
/// the initialized prefix.
pub(crate) fn clone_slice_in<T: CloneIn<B>, B: Allocator + Clone>(values: &[T], alloc: B) -> Result<Vec<T::In, B>, AllocFailure> {
    let mut out = Vec::try_with_capacity_in(values.len(), alloc.clone())?;
    let mut len = 0;
    // SAFETY: `out` has room for `values.len()` values and holds none; it is a new block, apart
    // from `values` and `len`. `len` counts each copy as it lands.
    let copied = unsafe { crate::make::try_clone_slice_in(values, out.as_mut_ptr(), &mut len, &alloc) };
    // SAFETY: the first `len` slots were written by the copy, a refusal or not.
    unsafe { out.set_len(len) };
    copied.map(|()| out)
}
