//! Capability-threaded (`using alloc: Alloc<'_>`) zero-stored-allocator containers
//! (`docs/plan/design/using-alloc-unification.md`, Option A Wave 1).
//!
//! The containers store **zero allocator bytes** and free their global-heap blocks in `Drop`.
//! The allocator parameters remain for callers migrating away from capability allocation.
//!
//! | type | `I` | size (64-bit) | `Option<Self>` | notes |
//! |---|---|---|---|---|
//! | [`Vec<T>`] / [`String`] | `usize` | **24 B** (`3 * usize`) | **24 B** (`NonNull` niche) | zero stored allocator; drop-in 3-word layout |
//! | [`CompactVec<T>`] / [`CompactString`] | `u32` | **16 B** | **16 B** | 2 AAPCS64 registers, 4 per cache line |
//! | [`SmallVec<T>`] / [`SmallString`] | `u16` | **12 B** (align 4) | **12 B** | packs `(u32, SmallVec<T>)` into **16 B** |
//! | [`Box<T>`] | — | **8 B** (`1 * usize`) | **8 B** | single owned heap/arena value |
//!
//! Unbranded containers implement `DropWith` for compatibility; all contexts now run
//! ordinary `Drop`, including the former bump-specific teardown paths. Branded
//! vectors and boxes retain contextual methods but own self-freeing Global storage.

use crate::make::CloneIn;
use alloc::alloc::Global;
use core::alloc::{Allocator, Layout};
use core::{
    any::type_name,
    borrow::{Borrow, BorrowMut},
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    iter::FusedIterator,
    marker::PhantomData,
    mem::{self, DropGuard, ManuallyDrop, MaybeUninit, align_of, size_of},
    ops::{Bound, Deref, DerefMut, Index, IndexMut, RangeBounds},
    ptr::{self, NonNull},
    slice::{self, SliceIndex},
    str,
    sync::atomic::{
        self, AtomicBool, AtomicPtr, AtomicU32, AtomicUsize,
        Ordering::{Acquire, Relaxed, Release},
    },
};

mod compat;
mod owned;
pub use compat::{BTreeMapCompat, SharedSliceIn, SharedStrIn, BTreeSetCompat, DequeCompat, DequeInCompat, TryAlloc, VecBytesCompat, VecCompat, VecInCompat, try_from_elem, try_to_owned, try_to_vec};
pub(crate) use owned::{Owned, OwnedBox, OwnedSoa, OwnedString, OwnedVec, Owner, OwnerAlloc, SharedOwned};
pub(crate) use crate::MayDangleDropWith;

use crate::{
    Alloc, Arena, BrandedAlloc, Bump, DropWith, Heap4Plant, LenIdx, Pack,
    blaze_int::Cast,
    error::{AllocFailure, fail, fail_in},
    indexed_vec::RawParts,
    packed,
    planted::{NoPlant, Planted},
    raw::groups_for,
    raw_soa::RawSoa,
    segs,
    soa::{CloneColumns, ColumnAt, Columns, Iter as SoaIter},
    sorted::{self, NotSorted},
    vec::{Refused, out_of_bounds},
};

/// Panic-safe backing-block deallocation guard for parametric element teardown.
/// `None` means no block was allocated (zero capacity or zero-sized values).
struct DeallocGuard<A: Allocator> {
    ptr: NonNull<u8>,
    layout: Option<Layout>,
    alloc: A,
}

impl<A: Allocator> Drop for DeallocGuard<A> {
    #[inline]
    fn drop(&mut self) {
        if let Some(layout) = self.layout {
            // SAFETY: The consumed owner transfers the block and its layout to this guard
            // for a single release after teardown. Allocator identity relies on the
            // enclosing operation's provenance contract.
            unsafe { self.alloc.deallocate(self.ptr, layout) };
        }
    }
}

// Keep three concrete compatibility impls so no unrelated context acquires DropWith.
macro_rules! impl_container_drop {
    ([$($params:tt)+] $ty:ty) => {
        impl<'a, $($params)+> DropWith<Alloc<'a>> for $ty {
            #[inline]
                        fn drop_with(self, _cx: Alloc<'a>) {
                drop(self)
            }
        }

        impl<'a, $($params)+> DropWith<Bump<'a>> for $ty {
            #[inline(always)]
                        fn drop_with(self, _cx: Bump<'a>) {
                drop(self);
            }
        }

        impl<'a, $($params)+> DropWith<Arena<'a>> for $ty {
            #[inline(always)]
                        fn drop_with(self, _cx: Arena<'a>) {
                drop(self);
            }
        }
    };
}

// Wrappers with one self-freeing owning field ignore the legacy teardown context.
macro_rules! impl_field_drop {
    ([$($params:tt)*] $ty:ty, $field:ident) => {
        impl<'a, $($params)*> DropWith<Alloc<'a>> for $ty {
            #[inline]
                        fn drop_with(self, cx: Alloc<'a>) {
                let _ = cx;
                drop(self);
            }
        }

        impl<'a, $($params)*> DropWith<Bump<'a>> for $ty {
            #[inline]
                        fn drop_with(self, cx: Bump<'a>) {
                let _ = cx;
                drop(self);
            }
        }

        impl<'a, $($params)*> DropWith<Arena<'a>> for $ty {
            #[inline]
                        fn drop_with(self, cx: Arena<'a>) {
                let _ = cx;
                drop(self);
            }
        }
    };
}

/// Panic-safe reverse-order element teardown guard for custom teardown closures.
struct DrainFnGuard<T, F: FnMut(T)> {
    ptr: NonNull<T>,
    rem: usize,
    teardown: F,
}

impl<T, F: FnMut(T)> Drop for DrainFnGuard<T, F> {
    #[inline]
    fn drop(&mut self) {
        self.finish();
    }
}

impl<T, F: FnMut(T)> DrainFnGuard<T, F> {
    // Run explicitly first so Drop resumes at the next slot if teardown unwinds.
    #[inline]
    fn finish(&mut self) {
        while self.rem > 0 {
            self.rem -= 1;
            // SAFETY: before decrement, 0..rem was initialized and owned. The new rem is
            // the last of those slots, now excluded from any drain resumed on unwind.
            // For a ZST, the aligned pointer stays fixed and rem counts logical values.
            let elem = unsafe { self.ptr.as_ptr().add(self.rem).read() };
            (self.teardown)(elem);
        }
    }
}

/// Zero-stored-allocator bit-packed boolean column.
///
/// Word-wide operations ignore padding that indexed mutable views may have modified.
#[repr(transparent)]
pub struct BitCol {
    tags: SmallTagCol<1>,
}

impl BitCol {
    pub const fn new() -> Self {
        Self { tags: SmallTagCol::new() }
    }

    pub fn try_with_capacity(bits: usize) -> Result<Self, AllocFailure> {
        Ok(Self { tags: SmallTagCol::try_with_capacity_for(bits, "BitCol")? })
    }

    #[track_caller]
    pub fn with_capacity(bits: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(bits) {
            Ok(col) => col,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    pub fn try_from_elem(val: bool, len: usize) -> Result<Self, AllocFailure>
    {
        let len_idx = packed_col_len("BitCol", 0, len)?;
        let word_count = groups_for(len, 64);
        let fill = if val { u64::MAX } else { 0 };
        let mut words = crate::cap::try_from_elem(fill, word_count)?;
        let tail = len % 64;
        if val && tail != 0 {
            if let Some(last) = words.as_mut_slice().last_mut() {
                *last = u64::MAX >> (64 - tail);
            }
        }
        Ok(Self { tags: SmallTagCol { words, len: len_idx } })
    }

    #[track_caller]
    pub fn from_elem(val: bool, len: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_from_elem(val, len) {
            Ok(col) => col,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tags.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.tags.capacity()
    }

    #[inline]
    pub fn words(&self) -> &[u64] {
        self.tags.words()
    }

    /// Indexed views may modify padding above the final bit. Logical reads mask it out.
    #[inline]
    pub(crate) fn words_mut(&mut self) -> &mut [u64] {
        self.tags.words.as_mut_slice()
    }

    #[inline]
    pub fn get(&self, i: usize) -> Option<bool> {
        self.tags.get(i).map(|tag| tag != 0)
    }

    #[inline]
    #[track_caller]
    pub fn set( &mut self, i: usize, val: bool) {
        assert!(i < self.len(), "BitCol::set: index {i} out of bounds for len {}", self.len());
        self.tags.set_in_bounds(i, u8::from(val));
    }

    #[inline]
    pub fn try_push( &mut self, val: bool) -> Result<(), AllocFailure>
    {
        self.tags.try_push_tag(u8::from(val), "BitCol")
    }

    #[inline]
    #[track_caller]
    pub fn push( &mut self, val: bool, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_push(val) {
            fail_in(failure, &alloc);
        }
    }

    #[inline]
    pub fn pop( &mut self) -> Option<bool> {
        self.tags.pop().map(|tag| tag != 0)
    }

    #[inline]
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), AllocFailure>
    {
        self.tags.try_reserve_for(additional, "BitCol")
    }

    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_reserve(additional) {
            fail_in(failure, &alloc);
        }
    }

    #[inline]
    pub fn clear( &mut self) {
        self.tags.clear();
    }

    #[inline]
    pub fn truncate( &mut self, new_len: usize) {
        self.tags.truncate(new_len);
    }

    pub fn count_ones(&self) -> usize {
        crate::bit_col::bit_count_ones_in(self.words(), self.len())
    }

    pub(crate) fn count_zeros(&self) -> usize {
        self.len() - self.count_ones()
    }

    /// Visits the ascending indices of set bits, skipping zero words.
    pub fn ones(&self) -> impl Iterator<Item = usize> + '_ {
        crate::bit_col::masked_words(self.words(), self.len()).enumerate().flat_map(|(i, mut word)| {
            core::iter::from_fn(move || {
                if word == 0 {
                    return None;
                }
                let bit = Cast::<u32, usize>::widen(word.trailing_zeros());
                word &= word - 1;
                Some(i * 64 + bit)
            })
        })
    }

    pub fn iter_ones(&self) -> impl Iterator<Item = usize> + '_ {
        self.ones()
    }

    #[track_caller]
    pub(crate) fn and_with( &mut self, other: &Self) {
        assert_eq!(self.len(), other.len(), "BitCol::and_with: length mismatch");
        for (lhs, rhs) in self.tags.words.as_mut_slice().iter_mut().zip(other.words()) {
            *lhs &= *rhs;
        }
    }

    #[track_caller]
    pub(crate) fn or_with( &mut self, other: &Self) {
        assert_eq!(self.len(), other.len(), "BitCol::or_with: length mismatch");
        for (lhs, rhs) in self.tags.words.as_mut_slice().iter_mut().zip(other.words()) {
            *lhs |= *rhs;
        }
    }

    #[inline]
    pub fn try_clone_in(&self, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        Ok(Self { tags: self.tags.try_clone_in(alloc)? })
    }

    #[inline]
    #[track_caller]
    pub fn clone_in(&self) -> Self {
        Self { tags: self.tags.clone_in() }
    }

    #[inline]
    
    pub fn free(self) {
        let Self { tags } = self;
        tags.free();
    }
}

impl PartialEq for BitCol {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && crate::bit_col::bit_eq(self.words(), other.words(), self.len())
    }
}

impl Eq for BitCol {}

impl core::fmt::Debug for BitCol {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BitCol")
            .field("len", &self.len())
            .field("ones", &self.count_ones())
            .finish()
    }
}

/// Zero-stored-allocator column of packed 1-, 2-, or 4-bit tags.
pub(crate) struct SmallTagCol<const BITS: u32> {
    words: CompactVec<u64>,
    len: u32,
}

fn packed_col_len(what: &'static str, len: u32, additional: usize) -> Result<u32, AllocFailure> {
    u32::try_from(additional)
        .ok()
        .and_then(|additional| len.checked_add(additional))
        .ok_or(AllocFailure::CapacityOverflow { what, len: Cast::<u32, usize>::widen(len), additional })
}

impl<const BITS: u32> SmallTagCol<BITS> {
    const VALID_BITS: () = assert!(
        BITS == 1 || BITS == 2 || BITS == 4,
        "SmallTagCol: BITS must be 1, 2, or 4"
    );

    pub(crate) const TAGS_PER_WORD: usize = {
        let () = Self::VALID_BITS;
        Cast::<u32, usize>::widen(64 / BITS)
    };

    pub(crate) const MAX_TAG: u8 = {
        let () = Self::VALID_BITS;
        (1u8 << BITS) - 1
    };

    pub const fn new() -> Self {
        let () = Self::VALID_BITS;
        Self { words: CompactVec::new(), len: 0 }
    }

    fn try_with_capacity_for(tags: usize, what: &'static str) -> Result<Self, AllocFailure>
    {
        packed_col_len(what, 0, tags)?;
        let words = <CompactVec<_> as crate::cap::TryAlloc>::try_reserved(groups_for(tags, Self::TAGS_PER_WORD))?;
        Ok(Self { words, len: 0 })
    }

    pub fn try_with_capacity(tags: usize) -> Result<Self, AllocFailure> {
        Self::try_with_capacity_for(tags, "SmallTagCol")
    }

    #[track_caller]
    pub fn with_capacity(tags: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(tags) {
            Ok(col) => col,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        Cast::<u32, usize>::widen(self.len)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.words.capacity().saturating_mul(Self::TAGS_PER_WORD).min(Cast::<u32, usize>::widen(u32::MAX))
    }

    #[inline]
    pub fn words(&self) -> &[u64] {
        self.words.as_slice()
    }

    #[inline]
    pub fn get(&self, i: usize) -> Option<u8> {
        if i >= self.len() {
            return None;
        }
        let shift = (i % Self::TAGS_PER_WORD) * Cast::<u32, usize>::widen(BITS);
        let word = *self.words.as_slice().get(i / Self::TAGS_PER_WORD)?;
        let [tag, ..] = (word >> shift).to_le_bytes();
        Some(tag & Self::MAX_TAG)
    }

    #[inline]
    fn set_in_bounds(&mut self, i: usize, tag: u8) {
        let shift = (i % Self::TAGS_PER_WORD) * Cast::<u32, usize>::widen(BITS);
        let mask = u64::from(Self::MAX_TAG) << shift;
        let Some(word) = self.words.as_mut_slice().get_mut(i / Self::TAGS_PER_WORD) else {
            out_of_bounds("SmallTagCol", i, self.len());
        };
        *word = (*word & !mask) | (u64::from(tag) << shift);
    }

    #[inline]
    #[track_caller]
    pub fn set( &mut self, i: usize, tag: u8) {
        assert!(i < self.len(), "SmallTagCol::set: index {i} out of bounds for len {}", self.len());
        assert!(tag <= Self::MAX_TAG, "SmallTagCol::set: tag {tag} out of range");
        self.set_in_bounds(i, tag);
    }

    #[inline]
    fn try_push_tag(&mut self, tag: u8, what: &'static str) -> Result<(), AllocFailure>
    {
        let next_len = packed_col_len(what, self.len, 1)?;
        let i = self.len();
        let lane = i % Self::TAGS_PER_WORD;
        if lane == 0 {
            self.words.push(u64::from(tag));
        } else {
            self.set_in_bounds(i, tag);
        }
        self.len = next_len;
        Ok(())
    }

    #[inline]
    #[track_caller]
    pub fn try_push( &mut self, tag: u8) -> Result<(), AllocFailure>
    {
        assert!(tag <= Self::MAX_TAG, "SmallTagCol::push: tag {tag} out of range");
        self.try_push_tag(tag, "SmallTagCol")
    }

    #[inline]
    #[track_caller]
    pub fn push( &mut self, tag: u8, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_push(tag) {
            fail_in(failure, &alloc);
        }
    }

    #[inline]
    pub fn pop( &mut self) -> Option<u8> {
        let last = self.len().checked_sub(1)?;
        let tag = self.get(last);
        self.truncate(last);
        tag
    }

    #[inline]
    fn try_reserve_for(&mut self, additional: usize, what: &'static str) -> Result<(), AllocFailure>
    {
        let len = Cast::<u32, usize>::widen(packed_col_len(what, self.len, additional)?);
        let words = groups_for(len, Self::TAGS_PER_WORD);
        let additional_words = words - self.words.len();
        self.words.try_reserve(additional_words).map_err(crate::AllocFailure::from)
    }

    #[inline]
    pub fn try_reserve(&mut self, additional: usize) -> Result<(), AllocFailure>
    {
        self.try_reserve_for(additional, "SmallTagCol")
    }

    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_reserve(additional) {
            fail_in(failure, &alloc);
        }
    }

    #[inline]
    pub fn clear( &mut self) {
        self.words.clear();
        self.len = 0;
    }

    #[inline]
    pub fn truncate( &mut self, new_len: usize) {
        let Ok(len) = u32::try_from(new_len) else { return };
        if len >= self.len {
            return;
        }
        let words = groups_for(new_len, Self::TAGS_PER_WORD);
        self.words.truncate(words);
        let tail_bits = (new_len % Self::TAGS_PER_WORD) * Cast::<u32, usize>::widen(BITS);
        if tail_bits != 0 {
            if let Some(last) = self.words.as_mut_slice().last_mut() {
                *last &= u64::MAX >> (64 - tail_bits);
            }
        }
        self.len = len;
    }

    #[inline]
    pub fn try_clone_in(&self, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let _ = alloc;
        Ok(Self { words: self.words.clone(), len: self.len })
    }

    #[inline]
    #[track_caller]
    pub fn clone_in(&self) -> Self {
        Self { words: self.words.clone(), len: self.len }
    }

    #[inline]
    
    pub fn free(self) {
        let Self { words, .. } = self;
        drop(words);
    }
}

impl<const BITS: u32> PartialEq for SmallTagCol<BITS> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.words() == other.words()
    }
}

impl<const BITS: u32> Eq for SmallTagCol<BITS> {}

impl<const BITS: u32> core::fmt::Debug for SmallTagCol<BITS> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SmallTagCol")
            .field("bits", &BITS)
            .field("len", &self.len)
            .finish()
    }
}



/// Zero-stored-allocator capability-threaded vector parameterized by index width `I: LenIdx`.
///
/// Use the fixed-width aliases so `Vec::new()` infers `I` with zero turbofish:
/// - [`Vec<T>`] (`I = usize`, `3 * size_of::<usize>()` = 24 B on 64-bit),
/// - [`CompactVec<T>`] (`I = u32`, 16 B),
/// - [`SmallVec<T>`] (`I = u16`, 12 B).
// #[blaze::holds]
// #[blaze::covariant(T)]
pub(crate) struct VecIdx<T, I: LenIdx> {
    raw: RawParts<T, I>,
}

/// Canonical 3-word zero-stored-allocator vector (`size_of::<Vec<T>>() == 3 * size_of::<usize>()`).
pub type Vec<T> = alloc::vec::Vec<T>;

/// Compact 16-byte zero-stored-allocator vector (`u32` len/cap, up to `u32::MAX` elements).
pub type CompactVec<T> = alloc::vec::Vec<T>;

/// Small 12-byte (align 4) zero-stored-allocator vector (`u16` len/cap, up to `65,535` elements).
pub type SmallVec<T> = alloc::vec::Vec<T>;

// Compile-time layout proofs: zero stored allocator overhead, NonNull niche preserved.
const _: () = assert!(size_of::<Vec<u8>>() == 3 * size_of::<usize>());
const _: () = assert!(size_of::<Option<Vec<u8>>>() == 3 * size_of::<usize>());
const _: () = assert!(size_of::<Vec<u64>>() == 3 * size_of::<usize>());

// SAFETY: `VecIdx` uniquely owns its initialized `T` elements (`T: Send`) and stores no allocator.
unsafe impl<T: Send, I: LenIdx> Send for VecIdx<T, I> {}
// SAFETY: `&VecIdx<T, I>` exposes only `&[T]` (`T: Sync`).
unsafe impl<T: Sync, I: LenIdx> Sync for VecIdx<T, I> {}

impl<T> VecIdx<T, usize> {
    /// Transfer the pointer, initialized length and capacity without dropping or freeing.
    /// The caller must keep the original allocation grant for teardown.
    #[inline]
    
    pub(crate) fn into_raw_parts(self) -> (NonNull<T>, usize, usize) {
        let raw = self.into_raw();
        (raw.ptr_non_null(), raw.len, raw.cap)
    }
}

impl<'a, T, I: LenIdx> IntoIterator for &'a VecIdx<T, I> {
    type Item = &'a T;
    type IntoIter = core::slice::Iter<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

impl<'a, T, I: LenIdx> IntoIterator for &'a mut VecIdx<T, I> {
    type Item = &'a mut T;
    type IntoIter = core::slice::IterMut<'a, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.as_mut_slice().iter_mut()
    }
}

impl<T, I: LenIdx> VecIdx<T, I> {
    /// Creates an empty vector with zero allocations (requires no `Alloc` capability).
    #[inline]
    pub const fn new() -> Self {
        Self { raw: RawParts::new() }
    }

    /// Creates an empty vector with room for at least `capacity` elements from the active
    /// `using alloc: Alloc<'_>` capability.
    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let mut vec = Self::new();
        match vec.try_reserve_exact(capacity, alloc) {
            Ok(()) => Ok(vec),
            Err(failure) => {
                vec.free(alloc);
                Err(failure)
            }
        }
    }

    /// [`Self::try_with_capacity`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        let mut vec = Self::new();
        if let Err(failure) = vec.try_reserve_exact(capacity, alloc) {
            vec.free(alloc);
            fail_in(failure, &alloc);
        }
        vec
    }

    /// Creates a vector containing clones of `slice` in the active `using alloc: Alloc<'_>`.
    pub(crate) fn try_from_slice(slice: &[T], alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        T: Clone,
    {
        let mut raw = RawParts::new();
        if raw.needs_to_grow(slice.len()) {
            // SAFETY: `raw` is empty (no prior block).
            unsafe { raw.try_grow_in(&Global, slice.len(), true)? };
        }
        let mut guard = DropGuard::new(raw, |raw| {
            // SAFETY: `raw` was allocated by Global above.
            unsafe { raw.free_in(&Global) };
        });
        // SAFETY: `try_grow_in` reserved at least `slice.len()` elements.
        unsafe { guard.extend_from_slice_unchecked(slice) };
        Ok(Self { raw: DropGuard::dismiss(guard) })
    }

    /// [`Self::try_from_slice`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn from_slice(slice: &[T], alloc: Alloc<'_>) -> Self
    where
        T: Clone,
    {
        let mut raw = RawParts::new();
        if raw.needs_to_grow(slice.len()) {
            // SAFETY: `raw` is empty (no prior block).
            if let Err(failure) = unsafe { raw.try_grow_in(&Global, slice.len(), true) } {
                fail_in(failure, &alloc);
            }
        }
        let mut guard = DropGuard::new(raw, |raw| {
            // SAFETY: `raw` was allocated by Global above.
            unsafe { raw.free_in(&Global) };
        });
        // SAFETY: `try_grow_in` reserved at least `slice.len()` elements.
        unsafe { guard.extend_from_slice_unchecked(slice) };
        Self { raw: DropGuard::dismiss(guard) }
    }

    /// Creates a vector containing `n` clones of `value` in the active `using alloc: Alloc<'_>`.
    pub fn try_from_elem(value: T, n: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        T: Clone,
    {
        let mut raw = RawParts::new();
        if raw.needs_to_grow(n) {
            // SAFETY: `raw` is empty (no prior block).
            unsafe { raw.try_grow_in(&Global, n, true)? };
        }
        let mut guard = DropGuard::new(raw, |raw| {
            // SAFETY: `raw` was allocated by Global above.
            unsafe { raw.free_in(&Global) };
        });
        // SAFETY: `guard` is empty and has capacity >= `n`.
        unsafe { guard.extend_elem_unchecked(value, n) };
        Ok(Self { raw: DropGuard::dismiss(guard) })
    }

    /// [`Self::try_from_elem`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn from_elem(value: T, n: usize, alloc: Alloc<'_>) -> Self
    where
        T: Clone,
    {
        let mut raw = RawParts::new();
        if raw.needs_to_grow(n) {
            // SAFETY: `raw` is empty (no prior block).
            if let Err(failure) = unsafe { raw.try_grow_in(&Global, n, true) } {
                fail_in(failure, &alloc);
            }
        }
        let mut guard = DropGuard::new(raw, |raw| {
            // SAFETY: `raw` was allocated by Global above.
            unsafe { raw.free_in(&Global) };
        });
        // SAFETY: `guard` is empty and has capacity >= `n`.
        unsafe { guard.extend_elem_unchecked(value, n) };
        Self { raw: DropGuard::dismiss(guard) }
    }

    #[inline]
    
    fn into_raw(self) -> RawParts<T, I> {
        let mut this = ManuallyDrop::new(self);
        mem::replace(&mut this.raw, RawParts::new())
    }

    /// Number of initialized elements.
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Returns `true` if the vector contains no elements.
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.raw.len() == 0
    }

    /// Number of elements the current backing buffer can hold without reallocating.
    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.raw.capacity()
    }

    /// Raw pointer to the backing buffer (aligned dangling when unallocated or ZST).
    #[inline(always)]
    pub(crate) fn as_ptr(&self) -> *const T {
        self.raw.as_ptr()
    }

    /// Mutable raw pointer to the backing buffer.
    #[inline(always)]
    pub(crate) fn as_mut_ptr( &mut self) -> *mut T {
        self.raw.as_mut_ptr()
    }

    /// Borrows the initialized elements as a slice.
    #[inline(always)]
    pub fn as_slice(&self) -> &[T] {
        self.raw.as_slice()
    }

    /// Mutably borrows the initialized elements as a slice.
    #[inline(always)]
    pub fn as_mut_slice( &mut self) -> &mut [T] {
        self.raw.as_mut_slice()
    }

    /// Mutably borrows the element at `index`, returning `None` if out of bounds.
    ///
    /// Named `get_mut_at` rather than `get_mut` so `DerefMut<[T]>::get_mut<I: SliceIndex<[T]>>`
    /// remains unshadowed for range indexing (`v.get_mut(start..end)`).
    #[inline(always)]
    pub(crate) fn get_mut_at( &mut self, index: usize) -> Option<&mut T> {
        if index < self.len() {
            // SAFETY: `index < self.len()`, so the element is initialized and uniquely borrowed.
            Some(unsafe { &mut *self.raw.as_mut_ptr().add(index) })
        } else {
            None
        }
    }

    /// Reserves room for at least `additional` more elements (amortized doubling).
    #[inline]
    pub fn try_reserve( &mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        if !self.raw.needs_to_grow(additional) {
            return Ok(());
        }
        // SAFETY: this vector's backing block was allocated by Global.
        unsafe { self.raw.try_grow_in(&Global, additional, false) }
    }

    /// [`Self::try_reserve`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn reserve( &mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_reserve(additional, alloc) {
            fail_in(failure, &alloc);
        }
    }

    /// Reserves room for at least `additional` more elements without exponential over-allocation.
    #[inline]
    pub(crate) fn try_reserve_exact( &mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        if !self.raw.needs_to_grow(additional) {
            return Ok(());
        }
        // SAFETY: this vector's backing block was allocated by Global.
        unsafe { self.raw.try_grow_in(&Global, additional, true) }
    }

    /// [`Self::try_reserve_exact`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn reserve_exact( &mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_reserve_exact(additional, alloc) {
            fail_in(failure, &alloc);
        }
    }

    /// Appends `value` to the end, returning `Err(Refused { value, why })` without modifying
    /// `self` if allocation fails or overflows `I::MAX`.
    #[inline]
    pub fn try_push( &mut self,  value: T, alloc: Alloc<'_>) -> Result<(), Refused<T>> {
        if self.raw.len() == self.raw.capacity() {
            if let Err(why) = self.try_reserve(1, alloc) {
                return Err(Refused { value, why });
            }
        }
        // SAFETY: `self.raw.len() < self.raw.capacity()` after reserving at least 1 slot.
        unsafe { self.raw.push_unchecked(value) };
        Ok(())
    }

    /// Appends `value` to the end; panics with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn push( &mut self,  value: T, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_push(value, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Appends clones of `other` to the end.
    #[inline]
    pub fn try_extend_from_slice(&mut self, other: &[T], alloc: Alloc<'_>) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        if other.is_empty() {
            return Ok(());
        }
        self.try_reserve(other.len(), alloc)?;
        // SAFETY: `try_reserve` guaranteed room for `other.len()` elements.
        unsafe { self.raw.extend_from_slice_unchecked(other) };
        Ok(())
    }

    /// [`Self::try_extend_from_slice`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn extend_from_slice(&mut self, other: &[T], alloc: Alloc<'_>)
    where
        T: Clone,
    {
        if let Err(failure) = self.try_extend_from_slice(other, alloc) {
            fail_in(failure, &alloc);
        }
    }

    /// Extends `self` with all items yielded by `iter`.
    pub(crate) fn try_extend_from_iter<It: IntoIterator<Item = T>>(
        &mut self,
        iter: It,
        alloc: Alloc<'_>,
    ) -> Result<(), AllocFailure> {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.try_reserve(lower, alloc)?;
        }
        for item in iter {
            self.try_push(item, alloc).map_err(|r| r.why)?;
        }
        Ok(())
    }

    /// [`Self::try_extend_from_iter`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn extend_from_iter<It: IntoIterator<Item = T>>(&mut self, iter: It, alloc: Alloc<'_>) {
        if let Err(failure) = self.try_extend_from_iter(iter, alloc) {
            fail_in(failure, &alloc);
        }
    }

    /// Resizes `self` to `new_len`, truncating or appending clones of `value`.
    pub(crate) fn try_resize(&mut self, new_len: usize, value: T, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        let cur = self.raw.len();
        if new_len <= cur {
            self.raw.truncate(new_len);
            return Ok(());
        }
        let more = new_len - cur;
        self.try_reserve(more, alloc)?;
        // SAFETY: `try_reserve` guaranteed room for `more` elements.
        unsafe { self.raw.extend_elem_unchecked(value, more) };
        Ok(())
    }

    /// [`Self::try_resize`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn resize(&mut self, new_len: usize, value: T, alloc: Alloc<'_>)
    where
        T: Clone,
    {
        if let Err(failure) = self.try_resize(new_len, value, alloc) {
            fail_in(failure, &alloc);
        }
    }

    /// Inserts `value` at `index`, shifting elements `index..len` right by one.
    pub(crate) fn try_insert_shift( &mut self, index: usize,  value: T, alloc: Alloc<'_>) -> Result<(), Refused<T>> {
        let len = self.raw.len();
        assert!(index <= len, "insert_shift index (is {index}) should be <= len (is {len})");
        let Some(new_len) = len.checked_add(1).and_then(I::from_usize) else {
            let why = AllocFailure::CapacityOverflow { what: type_name::<T>(), len, additional: 1 };
            return Err(Refused { value, why });
        };
        if len == self.raw.capacity() {
            if let Err(why) = self.try_reserve(1, alloc) {
                return Err(Refused { value, why });
            }
        }
        let base = self.raw.as_mut_ptr();
        // SAFETY: index <= len < capacity <= I::MAX_USIZE. The overlapping move
        // opens one slot and no user code runs before the new length is published.
        // ZST moves touch zero bytes and the base retains T's alignment.
        unsafe {
            let at = base.add(index);
            if index < len {
                ptr::copy(at, at.add(1), len - index);
            }
            at.write(value);
        }
        self.raw.len = new_len;
        Ok(())
    }

    /// [`Self::try_insert_shift`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn insert_shift( &mut self, index: usize,  value: T, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_insert_shift(index, value, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Clones `self` into a new vector backed by the active `using alloc: Alloc<'_>`.
    #[inline]
    pub fn try_clone_in(&self, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        T: Clone,
    {
        Self::try_from_slice(self.as_slice(), alloc)
    }

    /// [`Self::try_clone_in`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self
    where
        T: Clone,
    {
        Self::from_slice(self.as_slice(), alloc)
    }

    /// Removes and returns the last element, or `None` if empty (needs no allocator).
    #[inline]
    pub fn pop( &mut self) -> Option<T> {
        self.raw.pop()
    }

    /// Shortens the vector to at most `len` elements, dropping the tail (needs no allocator).
    #[inline]
    pub fn truncate(&mut self, len: usize) {
        self.raw.truncate(len);
    }

    /// Keeps the first element of each consecutive run of equal, copyable values.
    #[inline]
    pub(crate) fn dedup(&mut self)
    where
        T: Copy + PartialEq,
    {
        self.dedup();
    }

    /// Keeps the first element of each consecutive run and hands duplicates to `teardown`.
    pub(crate) fn dedup_with( &mut self, mut teardown: impl FnMut(T))
    where
        T: PartialEq,
    {
        let items = self.as_mut_slice();
        if items.is_empty() {
            return;
        }
        // Swapping keeps all slots initialized even if a comparison panics.
        let mut kept = 1;
        for read in 1..items.len() {
            let Some(current) = items.get(read) else { break };
            let Some(previous) = items.get(kept - 1) else { break };
            if current != previous {
                if read != kept {
                    items.swap(read, kept);
                }
                kept += 1;
            }
        }
        while self.len() > kept {
            let Some(duplicate) = self.pop() else { break };
            teardown(duplicate);
        }
    }

    /// Drops all elements while keeping the backing allocation (needs no allocator).
    #[inline]
    pub fn clear(&mut self) {
        self.raw.truncate(0);
    }

    /// Keeps the elements accepted by `keep` in order. If a predicate or destructor panics,
    /// the elements it has yet to visit remain in the vector.
    pub(crate) fn retain_mut(&mut self, mut keep: impl FnMut(&mut T) -> bool) {
        let len = self.raw.len();
        let base = self.raw.as_mut_ptr();
        self.raw.len = I::ZERO;
        let mut walk = DropGuard::new((0usize, 0usize), |(read, write)| {
            let rest = len - read;
            if read != write && rest != 0 {
                // SAFETY: the unvisited suffix is initialized and fits over the gap.
                unsafe { ptr::copy(base.add(read), base.add(write), rest) };
            }
            // The retained prefix and unvisited suffix fit the original index width.
            self.raw.len = I::from_usize(write + rest).unwrap_or_else(|| {
                fail(AllocFailure::CapacityOverflow { what: type_name::<T>(), len: write, additional: rest })
            });
        });
        while walk.0 < len {
            let (read, write) = *walk;
            // SAFETY: `read` is the index of the next initialized element.
            let current = unsafe { base.add(read) };
            // SAFETY: the current element is initialized and exclusively borrowed.
            if keep(unsafe { &mut *current }) {
                if read != write {
                    // SAFETY: write < read, so the vacated destination and source
                    // have disjoint byte ranges, both empty for a ZST.
                    unsafe { ptr::copy_nonoverlapping(current, base.add(write), 1) };
                }
                walk.0 += 1;
                walk.1 += 1;
            } else {
                walk.0 += 1;
                // SAFETY: the element was removed from the initialized suffix before its drop.
                unsafe { ptr::drop_in_place(current) };
            }
        }
    }

    /// Drops all elements and releases the backing allocation, leaving an empty vector.
    #[inline]
    pub(crate) fn clear_and_free( &mut self, alloc: Alloc<'_>) {
        let raw = core::mem::replace(&mut self.raw, RawParts::new());
        // SAFETY: the old Global backing block is uniquely owned.
        unsafe { raw.free_in(&Global) };
    }

    /// Removes and returns the element at `index` in O(1) by swapping with the last element.
    #[inline]
    pub fn remove_swap( &mut self, index: usize) -> T {
        self.raw.remove_swap(index)
    }

    /// Removes and returns the element at `index`, shifting subsequent elements left.
    #[inline]
    #[track_caller]
    pub fn remove_shift( &mut self, index: usize) -> T {
        self.raw.remove_shift(index)
    }

    /// Drops all initialized elements and deallocates the backing block via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        drop(self);
    }

    /// Compatibility teardown; drops the initialized elements and their Global backing block.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }

    /// Consumes the vector, draining every initialized element in reverse (LIFO) order through
    /// `teardown`, and then deallocating the backing block in `alloc`.
    ///
    /// `alloc` must own the buffer and remain live through teardown.
    /// If `teardown` unwinds, the drain resumes with the preceding element before the
    /// buffer is freed. A second panic during unwinding can abort the process.
    #[inline(never)]
    
    pub(crate) fn drop_with_fn<A: Allocator, F: FnMut(T)>(self, alloc: A, teardown: F) {
        // The drain and its closure must finish before this guard frees the buffer.
        // RawParts has no Drop. Transfer the initialized prefix directly to the guard.
        let raw = self.into_raw();
        let _dealloc = DeallocGuard {
            ptr: raw.ptr_non_null().cast(),
            layout: raw.current_layout(),
            alloc: Global,
        };
        let mut drain = DrainFnGuard { ptr: raw.ptr_non_null(), rem: raw.len(), teardown };
        drain.finish();
    }

    /// Consumes the vector, tearing down every element `T: DropWith<C>` in reverse order using
    /// copyable element context `elem_cx`, then freeing the backing block in `alloc`.
    ///
    /// Use this for nested linear containers (`Vec<Vec<T>>`, `Vec<String>`, `Vec<GpuBuf>`) whose
    /// elements tear down with a shared/copyable context (`Alloc<'a>`, `&GpuDevice`, etc.).
    /// `alloc` must own the outer buffer.
    #[inline]
    
    pub(crate) fn drop_with_each<A: Allocator, C: Copy>(self, alloc: A, elem_cx: C)
    {
        self.drop_with_fn(alloc, |elem| drop(elem));
    }

    /// Convenience teardown for nested allocator-owned containers (`Vec<Vec<T>>`, `Vec<String>`,
    /// `Vec<Box<T>>`) where every element implements `DropWith<Alloc<'a>>` under the same
    /// `Alloc<'a>` that owns the outer backing buffer. Use this only when `alloc` also owns
    /// every nested block released through the element context.
    #[inline]
    
    pub(crate) fn drop_with_alloc_elems<'a>(self, alloc: Alloc<'a>)
    {
        drop(self);
    }
}

impl<T, I: LenIdx> VecIdx<MaybeUninit<T>, I> {
    fn try_with_uninit_len(len: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let count = I::from_usize(len).ok_or(AllocFailure::CapacityOverflow {
            what: type_name::<T>(), len: 0, additional: len,
        })?;
        let mut slots = Self::try_with_capacity(len, alloc)?;
        slots.raw.len = count;
        Ok(slots)
    }

    /// Reinterprets the vector as initialized elements in O(1) without copying.
    ///
    /// # Safety
    ///
    /// Every element in `0..self.len()` must hold an initialized `T`.
    #[inline]
    
    pub(crate) unsafe fn assume_init(self) -> VecIdx<T, I> {
        let raw = self.into_raw();
        let ptr = raw.ptr;
        VecIdx { raw: RawParts { ptr, len: raw.len, cap: raw.cap, _owns: PhantomData } }
    }
}

unsafe impl<#[may_dangle] T, I: LenIdx> Drop for VecIdx<T, I> {
    fn drop(&mut self) {
        let raw = mem::replace(&mut self.raw, RawParts::new());
        // SAFETY: the vector exclusively owns its initialized elements and Global allocation.
        unsafe { raw.free_in(&Global) };
    }
}

impl_container_drop!([T, I: LenIdx] VecIdx<T, I>);

impl_vec_slice_traits!(LenIdx, VecIdx<T, I>, VecIdx<U, J>);

/// The scoped counterpart of [`VecIdx`]. Its invariant brand binds every allocation,
/// growth and release to one [`BrandedAlloc::scope`]. No allocator is stored.
pub use crate::indexed_vec::BrandedVecIdx;

/// The scoped counterpart of [`Vec`] with native-width lengths.
pub type BrandedVec<'id, T> = BrandedVecIdx<'id, T, usize>;

impl<'id, T, I: LenIdx> BrandedVecIdx<'id, T, I> {
    /// Insert before `index`, returning the value unchanged on growth failure.
    /// Panics if `index > len`.
    #[track_caller]
    pub fn try_insert<A: Allocator>(
         &mut self,
        alloc: &BrandedAlloc<'id, A>,
        index: usize,
         value: T,
    ) -> Result<(), Refused<T>> {
        assert!(index <= self.len(), "insertion index exceeds length");
        self.try_push(alloc, value)?;
        if let Some(suffix) = self.as_mut_slice().get_mut(index..) {
            suffix.rotate_right(1);
        }
        Ok(())
    }

    /// Like [`Self::try_insert`], panicking on allocation failure.
    #[track_caller]
    pub fn insert<A: Allocator>(
         &mut self,
        alloc: &BrandedAlloc<'id, A>,
        index: usize,
         value: T,
    ) {
        if let Err(refused) = self.try_insert(alloc, index, value) {
            fail_in(refused.why, alloc.alloc());
        }
    }

    /// Append in iteration order, reserving the iterator's lower bound up front.
    pub fn extend_from_iter<A: Allocator>(
         &mut self,
        alloc: &BrandedAlloc<'id, A>,
        items: impl IntoIterator<Item = T>,
    ) {
        let iter = items.into_iter();
        self.reserve(alloc, iter.size_hint().0);
        for item in iter {
            self.push(alloc, item);
        }
    }

    /// Drain in reverse order. The inner guard resumes the drain on unwind
    /// before the outer guard releases the now-empty buffer.
    
    pub(crate) fn drop_with_fn<A: Allocator>(self, alloc: &BrandedAlloc<'id, A>, mut teardown: impl FnMut(T)) {
        let mut guard = crate::LinearGuard::new(self, |v| v.free(alloc));
        guard.clear_elements_with(alloc, |elem, _| teardown(elem));
    }

    /// Pass `alloc` as the element context for nested owners of this brand.
    
    pub(crate) fn drop_with_each<A: Allocator, C: Copy>(self, alloc: &BrandedAlloc<'id, A>, elem_cx: C)
    {
        self.drop_with_fn(alloc, |elem| drop(elem));
    }
}

/// Zero-stored-allocator capability-threaded UTF-8 string parameterized by index width `I: LenIdx`.
pub(crate) struct StringIdx<I: LenIdx> {
    /// Always valid UTF-8: only `&str` slices and UTF-8-encoded `char`s are appended, and
    /// truncation enforces char boundaries.
    bytes: VecIdx<u8, I>,
}

/// Canonical 3-word zero-stored-allocator UTF-8 string (`size_of::<String>() == 3 * size_of::<usize>()`).
pub type String = alloc::string::String;

/// Compact 16-byte zero-stored-allocator UTF-8 string (`u32` len/cap).
pub type CompactString = alloc::string::String;

/// Small 12-byte zero-stored-allocator UTF-8 string (`u16` len/cap, up to `65,535` bytes).
pub(crate) type SmallString = alloc::string::String;

const _: () = assert!(size_of::<String>() == 3 * size_of::<usize>());
const _: () = assert!(size_of::<Option<String>>() == 3 * size_of::<usize>());

impl<I: LenIdx> StringIdx<I> {
    /// Creates an empty string with zero allocations (requires no `Alloc` capability).
    #[inline]
    pub const fn new() -> Self {
        Self { bytes: VecIdx::new() }
    }

    /// Creates an empty string with room for at least `capacity` bytes.
    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        Ok(Self { bytes: VecIdx::try_with_capacity(capacity, alloc)? })
    }

    /// [`Self::try_with_capacity`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        Self { bytes: VecIdx::with_capacity(capacity, alloc) }
    }

    /// Creates a string holding a copy of `text`.
    #[inline]
    pub fn try_from_str(text: &str, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        Ok(Self { bytes: VecIdx::try_from_slice(text.as_bytes(), alloc)? })
    }

    /// [`Self::try_from_str`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn from_str(text: &str, alloc: Alloc<'_>) -> Self {
        Self { bytes: VecIdx::from_slice(text.as_bytes(), alloc) }
    }

    utf8_buffer_methods!();

    /// Reserves room for at least `additional` more bytes.
    #[inline]
    pub fn try_reserve(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        self.bytes.try_reserve(additional, alloc)
    }

    /// [`Self::try_reserve`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        self.bytes.reserve(additional, alloc);
    }

    /// Appends `text` to the end of the string.
    #[inline]
    pub(crate) fn try_push_str(&mut self, text: &str, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        self.bytes.try_extend_from_slice(text.as_bytes(), alloc)
    }

    /// [`Self::try_push_str`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn push_str(&mut self, text: &str, alloc: Alloc<'_>) {
        self.bytes.extend_from_slice(text.as_bytes(), alloc);
    }

    /// Appends a single Unicode scalar `ch`.
    #[inline]
    pub fn try_push(&mut self, ch: char, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        let mut buf = [0u8; 4];
        self.try_push_str(ch.encode_utf8(&mut buf), alloc)
    }

    /// [`Self::try_push`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn push(&mut self, ch: char, alloc: Alloc<'_>) {
        let mut buf = [0u8; 4];
        self.push_str(ch.encode_utf8(&mut buf), alloc);
    }

    /// Truncates the string to `new_len` bytes, panicking if `new_len` is not a char boundary.
    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.len() {
            assert!(self.as_str().is_char_boundary(new_len), "truncate index {new_len} is not a UTF-8 char boundary");
            self.bytes.truncate(new_len);
        }
    }

    /// Converts the string into its underlying byte vector with zero copy.
    #[inline]
    
    pub fn into_bytes(self) -> VecIdx<u8, I> {
        let Self { bytes } = self;
        bytes
    }

    /// Deallocates the string's backing buffer via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        self.into_bytes().free(alloc);
    }

    /// Compatibility teardown; drops the string and its Global backing block.
    #[inline]
    
    pub fn drop_in_bump(self) {
        self.into_bytes().drop_in_bump();
    }
}

impl_field_drop!([I: LenIdx] StringIdx<I>, bytes);
impl_str_traits!(I, J: LenIdx, StringIdx<I>, StringIdx<J>);

impl<I: LenIdx> DerefMut for StringIdx<I> {
    #[inline]
    fn deref_mut(&mut self) -> &mut str {
        self.as_mut_str()
    }
}

/// Single owned heap/arena value with **zero stored allocator** (`size_of::<Box<T>>() == size_of::<usize>()`).
// #[blaze::holds]
// #[blaze::covariant(T)]
pub struct Box<T> {
    ptr: NonNull<T>,
    _owns: PhantomData<T>,
}

const _: () = assert!(size_of::<Box<u64>>() == size_of::<usize>());
const _: () = assert!(size_of::<Option<Box<u64>>>() == size_of::<usize>());

// SAFETY: `Box<T>` uniquely owns its `T` and stores no allocator handle.
unsafe impl<T: Send> Send for Box<T> {}
// SAFETY: `&Box<T>` exposes only `&T`.
unsafe impl<T: Sync> Sync for Box<T> {}

impl<T> Box<T> {
    /// Allocates space for `value` from the active `using alloc: Alloc<'_>` capability.
    #[inline]
    pub fn try_new( value: T, alloc: Alloc<'_>) -> Result<Self, Refused<T>> {
        Self::try_new_in(&alloc, value)
    }

    #[inline]
    fn try_new_in<A: Allocator>(alloc: &A,  value: T) -> Result<Self, Refused<T>> {
        let layout = Layout::new::<T>();
        if layout.size() == 0 {
            let ptr = NonNull::<T>::dangling();
            // SAFETY: writing a ZST to a dangling aligned pointer is a no-op and takes ownership of `value`.
            unsafe { ptr.as_ptr().write(value) };
            return Ok(Self { ptr, _owns: PhantomData });
        }
        let Ok(block) = Global.allocate(layout) else {
            return Err(Refused {
                value,
                why: AllocFailure::Refused { what: type_name::<T>(), layout },
            });
        };
        let ptr: NonNull<T> = block.cast();
        // SAFETY: `block` is freshly allocated for `Layout::new::<T>()`, properly aligned and valid for writes.
        unsafe { ptr.as_ptr().write(value) };
        Ok(Self { ptr, _owns: PhantomData })
    }

    /// [`Self::try_new`], panicking with [`AllocFailure`] on OOM.
    #[inline]
    #[track_caller]
    pub fn new( value: T, alloc: Alloc<'_>) -> Self {
        match Self::try_new_in(&alloc, value) {
            Ok(owner) => owner,
            Err(refused) => fail_in(refused.why, &alloc),
        }
    }

    /// Moves the value out of the box and frees the backing block via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn into_inner(self, alloc: Alloc<'_>) -> T {
        self.into_inner_in(&alloc)
    }

    
    fn into_inner_in<A: Allocator>(self, alloc: &A) -> T {
        let this = ManuallyDrop::new(self);
        let ptr = this.ptr;
        // SAFETY: `ptr` holds an initialized `T` uniquely owned by `self`.
        let value = unsafe { ptr.as_ptr().read() };
        let layout = Layout::new::<T>();
        if layout.size() > 0 {
            // SAFETY: `ptr` was allocated by Global with `layout`, and `self` is consumed once.
            unsafe { Global.deallocate(ptr.cast(), layout) };
        }
        value
    }

    /// Drops the inner value and frees the backing block via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    
    fn free_in<A: Allocator>(self, alloc: &A) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; drops the value and its Global backing block.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] T> Drop for Box<T> {
    fn drop(&mut self) {
        let layout = Layout::new::<T>();
        let _dealloc = DeallocGuard {
            ptr: self.ptr.cast(),
            layout: (layout.size() > 0).then_some(layout),
            alloc: Global,
        };
        // SAFETY: this box exclusively owns its initialized value; the guard frees the block on unwind.
        unsafe { ptr::drop_in_place(self.ptr.as_ptr()) };
    }
}

impl_container_drop!([T] Box<T>);

/// One scoped value. The private owner carries drop-check ownership of `T`;
/// the zero-sized invariant brand prevents escape and allocator substitution.
///
/// Borrow a boxed vector in place, then release its buffer before the box.
///
/// ```
/// use blaze_own::{BrandedAlloc, Inline, cap::{BrandedBox, BrandedVec}};
/// let storage = Inline::<256>::new();
/// BrandedAlloc::scope(&storage, |cx| {
///     let mut values = BrandedVec::with_capacity_in(cx, 2);
///     values.push(cx, 7u32);
///     let slot = Some(BrandedBox::new(cx, values));
///     if let Some(mut owner) = slot {
///         if let Some(first) = owner.get_mut_at(0) {
///             *first += 1;
///         }
///         assert_eq!(owner.as_ref().as_slice(), &[8]);
///         owner.drop_with_alloc_inner(cx);
///     }
/// });
/// ```
///
/// ```compile_fail
/// use blaze_own::{BrandedAlloc, Inline, cap::BrandedBox};
/// let storage = Inline::<256>::new();
/// let escaped = BrandedAlloc::scope(&storage, |cx| BrandedBox::new(cx, 1u32));
/// ```
///
/// ```compile_fail
/// use blaze_own::{BrandedAlloc, Inline, cap::BrandedBox};
/// let a = Inline::<256>::new();
/// let b = Inline::<256>::new();
/// BrandedAlloc::scope(&a, |cx| {
///     let owner = BrandedBox::new(cx, 1u32);
///     BrandedAlloc::scope(&b, |other| owner.free(other));
/// });
/// ```
#[repr(transparent)]
// #[blaze::holds]
pub(crate) struct BrandedBox<'id, T> {
    inner: Box<T>,
    // Invariant in `'id`, like `Brand<'id>`. Stored as `PhantomData` because a foreign
    // type with private fields is not allowed beside the field of a transparent struct.
    _brand: PhantomData<fn(&'id ()) -> &'id ()>,
}

const _: () = assert!(size_of::<Option<BrandedBox<'static, u64>>>() == size_of::<usize>());

impl<'id, T> BrandedBox<'id, T> {
    /// Allocate in this scope, handing the value back on refusal.
    pub fn try_new<A: Allocator>(
        alloc: &BrandedAlloc<'id, A>,
         value: T,
    ) -> Result<Self, Refused<T>> {
        let inner = Box::try_new_in(alloc.alloc(), value)?;
        Ok(Self { inner, _brand: PhantomData })
    }

    #[track_caller]
    pub fn new<A: Allocator>(alloc: &BrandedAlloc<'id, A>,  value: T) -> Self {
        match Self::try_new(alloc, value) {
            Ok(owner) => owner,
            Err(refused) => fail_in(refused.why, alloc.alloc()),
        }
    }

    /// Release the block and transfer the payload to the caller.
    
    pub fn into_inner<A: Allocator>(self, alloc: &BrandedAlloc<'id, A>) -> T {
        self.inner.into_inner_in(alloc.alloc())
    }

    /// Run ordinary drop glue and release the block, including on unwind.
    
    pub fn free<A: Allocator>(self, alloc: &BrandedAlloc<'id, A>) {
        self.inner.free_in(alloc.alloc());
    }

    /// Use the same capability for nested contextual teardown and release.
    
    pub(crate) fn drop_with_alloc_inner<'a, A: Allocator>(self, alloc: &'a BrandedAlloc<'id, A>)
    {
        let inner = ManuallyDrop::new(self.inner);
        let ptr = inner.ptr;
        let layout = Layout::new::<T>();
        let _dealloc = DeallocGuard {
            ptr: ptr.cast(),
            layout: (layout.size() > 0).then_some(layout),
            alloc: Global,
        };
        // SAFETY: The box uniquely owns this initialized value and its Global allocation
        // remains live through contextual teardown. Even a dangling ZST pointer is aligned.
        let value = unsafe { ptr.as_ptr().read() };
        drop(value);
    }
}

impl<T> Deref for BrandedBox<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

impl<T> DerefMut for BrandedBox<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.inner
    }
}

impl<T> AsRef<T> for BrandedBox<'_, T> {
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: fmt::Debug> fmt::Debug for BrandedBox<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

impl<T> Deref for Box<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: `self.ptr` points to an initialized `T` live for `&self`.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> DerefMut for Box<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: `self.ptr` points to an initialized `T` uniquely owned for `&mut self`.
        unsafe { self.ptr.as_mut() }
    }
}

// =================================================================================================
// RawBuf<T> — zero-stored-allocator uninitialized buffer (16 B on 64-bit)
// =================================================================================================

/// Reconstructs a previously allocated array layout. Empty and ZST buffers own no block.
#[inline]
fn allocated_array_layout<T>(cap: usize) -> Option<Layout> {
    if size_of::<T>() == 0 || cap == 0 {
        return None;
    }
    match Layout::array::<T>(cap) {
        Ok(layout) => Some(layout),
        Err(_) => fail(AllocFailure::CapacityOverflow { what: type_name::<T>(), len: cap, additional: 0 }),
    }
}

/// Zero-stored-allocator uninitialized buffer of `T` (`2 * size_of::<usize>()` = 16 B on 64-bit).
///
/// Frees the backing block only (drops no `T` values): the owning container tracks initialized
/// slots. Replaces [`crate::RawBuf<T, A>`].
pub(crate) struct RawBuf<T> {
    ptr: NonNull<T>,
    cap: usize,
    _owns: PhantomData<T>,
}

const _: () = assert!(size_of::<RawBuf<u64>>() == 2 * size_of::<usize>());
const _: () = assert!(size_of::<Option<RawBuf<u64>>>() == 2 * size_of::<usize>());

// SAFETY: `RawBuf` uniquely owns its backing allocation and stores no allocator handle.
unsafe impl<T: Send> Send for RawBuf<T> {}
// SAFETY: `&RawBuf` exposes only raw pointers that owners borrow as `&T`.
unsafe impl<T: Sync> Sync for RawBuf<T> {}

impl<T> RawBuf<T> {
    /// Empty buffer with zero allocations (`capacity() == usize::MAX` for ZSTs).
    #[inline]
    pub const fn new() -> Self {
        Self {
            ptr: NonNull::dangling(),
            cap: if size_of::<T>() == 0 { usize::MAX } else { 0 },
            _owns: PhantomData,
        }
    }

    /// Allocates room for at least `capacity` uninitialized `T` values from `using alloc: Alloc<'_>`.
    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let mut buf = Self::new();
        if let Err(err) = buf.try_reserve_exact(0, capacity, alloc) {
            buf.free(alloc);
            return Err(err);
        }
        Ok(buf)
    }

    /// [`Self::try_with_capacity`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(capacity, alloc) {
            Ok(buf) => buf,
            Err(err) => fail_in(err, &alloc),
        }
    }

    /// Reconstructs a `RawBuf` from raw parts previously returned by [`Self::into_raw_parts`].
    ///
    /// # Safety
    /// Transfer exclusive ownership of a still-live pair from [`Self::into_raw_parts`]
    /// for the same T and allocator, exactly once. No outstanding borrow may be
    /// invalidated by growing or freeing the block. For zero capacity an aligned
    /// dangling pointer suffices. ZSTs never carry an allocation.
    #[inline]
    pub(crate) const unsafe fn from_raw_parts(ptr: NonNull<T>, cap: usize) -> Self {
        Self {
            ptr,
            cap: if size_of::<T>() == 0 { usize::MAX } else { cap },
            _owns: PhantomData,
        }
    }

    /// Decomposes the buffer into `(ptr, cap)` without freeing.
    #[inline]
    
    pub(crate) fn into_raw_parts(self) -> (NonNull<T>, usize) {
        let this = ManuallyDrop::new(self);
        (this.ptr, this.cap)
    }

    #[inline(always)]
    pub(crate) const fn ptr(&self) -> *mut T {
        self.ptr.as_ptr()
    }

    #[inline(always)]
    pub(crate) const fn non_null(&self) -> NonNull<T> {
        self.ptr
    }

    #[inline(always)]
    pub const fn capacity(&self) -> usize {
        self.cap
    }

    #[inline(always)]
    pub(crate) const fn needs_to_grow(&self, len: usize, additional: usize) -> bool {
        len > self.cap || additional > self.cap - len
    }

    #[inline]
    fn current_layout(&self) -> Option<Layout> {
        allocated_array_layout::<T>(self.cap)
    }

    #[cold]
    #[inline(never)]
    fn grow_to(&mut self, cap: usize, overflow: AllocFailure, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        debug_assert!(size_of::<T>() != 0 && cap > self.cap);
        let Ok(layout) = Layout::array::<T>(cap) else {
            return Err(overflow);
        };
        let refused = AllocFailure::Refused { what: type_name::<T>(), layout };
        let block = match self.current_layout() {
            None => Global.allocate(layout),
            // SAFETY: `self.ptr` was allocated by Global with `old`; `layout` has the same alignment.
            Some(old) => unsafe { Global.grow(self.ptr.cast(), old, layout) },
        };
        let block = block.map_err(|_| refused)?;
        self.ptr = block.cast();
        self.cap = cap;
        Ok(())
    }

    /// Reserves room for at least `additional` more elements past `len` (amortized doubling).
    #[inline]
    pub fn try_reserve(&mut self, len: usize, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        if !self.needs_to_grow(len, additional) {
            return Ok(());
        }
        let overflow = AllocFailure::CapacityOverflow { what: type_name::<T>(), len, additional };
        let Some(required) = len.checked_add(additional) else {
            return Err(overflow);
        };
        let target = crate::raw::growth_capacity::<T>(self.cap, required);
        self.grow_to(target, overflow, alloc)
    }

    /// [`Self::try_reserve`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, len: usize, additional: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_reserve(len, additional, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Reserves room for at least `additional` more elements past `len` without doubling.
    #[inline]
    pub(crate) fn try_reserve_exact(&mut self, len: usize, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        if !self.needs_to_grow(len, additional) {
            return Ok(());
        }
        let overflow = AllocFailure::CapacityOverflow { what: type_name::<T>(), len, additional };
        let Some(required) = len.checked_add(additional) else {
            return Err(overflow);
        };
        self.grow_to(required, overflow, alloc)
    }

    /// [`Self::try_reserve_exact`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn reserve_exact(&mut self, len: usize, additional: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_reserve_exact(len, additional, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Shrinks the buffer to `cap` elements (`0` frees the backing block).
    pub(crate) fn try_shrink_to(&mut self, cap: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        let Some(old) = self.current_layout() else {
            return Ok(());
        };
        if cap >= self.cap {
            return Ok(());
        }
        if cap == 0 {
            let old_ptr = self.ptr;
            self.ptr = NonNull::dangling();
            self.cap = 0;
            // SAFETY: `old_ptr` was allocated by Global with `old`, and `self` is detached
            // before deallocation so subsequent cleanup cannot free it again.
            unsafe { Global.deallocate(old_ptr.cast(), old) };
            #[cfg(test)]
            crate::plant::after_free();
            return Ok(());
        }
        let layout = Layout::array::<T>(cap).map_err(|_| AllocFailure::CapacityOverflow {
            what: type_name::<T>(), len: cap, additional: 0,
        })?;
        // SAFETY: `self.ptr` was allocated by Global with `old` and the new layout is smaller.
        let block = unsafe { Global.shrink(self.ptr.cast(), old, layout) }
            .map_err(|_| AllocFailure::Refused { what: type_name::<T>(), layout })?;
        self.ptr = block.cast();
        self.cap = cap;
        Ok(())
    }

    /// [`Self::try_shrink_to`], panicking with [`AllocFailure`] on failure.
    #[inline]
    #[track_caller]
    pub(crate) fn shrink_to(&mut self, cap: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_shrink_to(cap, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Deallocates the backing block via `using alloc: Alloc<'_>` without dropping any `T`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; frees the Global backing block.
    #[inline(always)]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] T> Drop for RawBuf<T> {
    fn drop(&mut self) {
        if let Some(layout) = self.current_layout() {
            // SAFETY: this buffer exclusively owns a block allocated by Global with this layout.
            unsafe { Global.deallocate(self.ptr.cast(), layout) };
        }
    }
}

impl_container_drop!([T] RawBuf<T>);

// =================================================================================================
// Soa<C> — zero-stored-allocator struct-of-arrays vector (16 B on 64-bit)
// =================================================================================================

pub(crate) use crate::soa::SoaSlab;

/// Zero-stored-allocator capability-threaded struct-of-arrays vector (**16 B** on 64-bit,
/// `Option<Soa<C>>` = **16 B**).
///
/// The tuple owner handles element drops and delegates storage to [`SoaSlab`].
pub struct Soa<C: Columns> {
    pub(crate) raw: RawSoa<C>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Soa<(u64, u32, u8)>>() == 16);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Option<Soa<(u64, u32, u8)>>>() == 16);

// SAFETY: `Soa` uniquely owns its initialized column rows and stores no allocator handle.
unsafe impl<C: Columns + Send> Send for Soa<C> {}
// SAFETY: `&Soa` exposes only shared column references.
unsafe impl<C: Columns + Sync> Sync for Soa<C> {}

impl<C: Columns> Soa<C> {
    /// Creates an empty `Soa` with zero allocations (requires no `Alloc` capability).
    #[inline]
    pub const fn new() -> Self {
        Self { raw: RawSoa::new() }
    }

    /// Creates an empty `Soa` with room for at least `capacity` rows in `using alloc: Alloc<'_>`.
    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let mut soa = Self::new();
        if let Err(err) = soa.try_reserve_exact(capacity, alloc) {
            soa.free(alloc);
            return Err(err);
        }
        Ok(soa)
    }

    /// [`Self::try_with_capacity`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(capacity, alloc) {
            Ok(soa) => soa,
            Err(err) => fail_in(err, &alloc),
        }
    }

    /// Creates an `Soa` holding `len` copies of `row`, filling one contiguous column at a time.
    pub fn try_from_elem(row: C, len: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        C: Copy,
    {
        let mut soa = Self::try_with_capacity(len, alloc)?;
        if len != 0 {
            let cols = soa.raw.cols();
            // SAFETY: each column has len vacant aligned slots. The sealed tuple
            // fill copies fields directly without invoking user Clone code.
            unsafe {
                C::fill(row, cols, 0, len);
                soa.raw.slab.set_len(len);
            }
        }
        Ok(soa)
    }

    /// [`Self::try_from_elem`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn from_elem(row: C, len: usize, alloc: Alloc<'_>) -> Self
    where
        C: Copy,
    {
        match Self::try_from_elem(row, len, alloc) {
            Ok(soa) => soa,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.raw.capacity()
    }

    /// Reserves room for at least `additional` more rows (amortized doubling).
    #[inline]
    pub fn try_reserve(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        if !self.raw.needs_to_grow(additional) {
            return Ok(());
        }
        // SAFETY: this slab was allocated by Global.
        unsafe { self.raw.try_grow_in(&Global, additional, false) }
    }

    /// [`Self::try_reserve`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_reserve(additional, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Reserves room for at least `additional` more rows without exponential over-allocation.
    #[inline]
    pub(crate) fn try_reserve_exact(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        if !self.raw.needs_to_grow(additional) {
            return Ok(());
        }
        // SAFETY: this slab was allocated by Global.
        unsafe { self.raw.try_grow_in(&Global, additional, true) }
    }

    /// [`Self::try_reserve_exact`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn reserve_exact(&mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_reserve_exact(additional, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Appends `row`, returning `Err(Refused { value, why })` if growing fails.
    #[inline]
    pub fn try_push(&mut self, row: C, alloc: Alloc<'_>) -> Result<(), Refused<C>> {
        if self.raw.needs_to_grow(1) {
            // SAFETY: this slab was allocated by Global.
            if let Err(why) = unsafe { self.raw.try_grow_in(&Global, 1, false) } {
                return Err(Refused { value: row, why });
            }
        }
        // SAFETY: the slab has a vacant row.
        unsafe { self.raw.push_unchecked(row) };
        Ok(())
    }

    /// Appends `row`, panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn push(&mut self, row: C, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_push(row, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Inserts `row` at `index`, shifting subsequent rows right by one.
    #[track_caller]
    pub(crate) fn try_insert_shift(&mut self, index: usize, row: C, alloc: Alloc<'_>) -> Result<(), Refused<C>>
    {
        if index > self.raw.len() {
            out_of_bounds("cap::Soa::insert_shift", index, self.raw.len());
        }
        if self.raw.needs_to_grow(1) {
            // SAFETY: this slab was allocated by Global.
            if let Err(why) = unsafe { self.raw.try_grow_in(&Global, 1, false) } {
                return Err(Refused { value: row, why });
            }
        }
        // SAFETY: `index <= len < cap`.
        unsafe { self.raw.insert_shift_unchecked(index, row) };
        Ok(())
    }

    /// [`Self::try_insert_shift`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn insert_shift(&mut self, index: usize, row: C, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_insert_shift(index, row, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Shrinks the slab to at most `max(min_cap, self.len())` rows.
    #[inline]
    pub(crate) fn try_shrink_to(&mut self, min_cap: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        // SAFETY: this slab was allocated by Global.
        unsafe { self.raw.try_shrink_to_in(&Global, min_cap) }
    }

    /// [`Self::try_shrink_to`], panicking on allocation failure.
    #[inline]
    #[track_caller]
    pub(crate) fn shrink_to(&mut self, min_cap: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_shrink_to(min_cap, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Shrinks the slab to fit `self.len()`.
    #[inline]
    #[track_caller]
    pub(crate) fn shrink_to_fit(&mut self, alloc: Alloc<'_>) {
        self.shrink_to(0, alloc);
    }

    /// Clones `self` into a fresh `Soa` backed by `using alloc: Alloc<'_>`.
    pub fn try_clone_in(&self, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        C: CloneColumns,
    {
        let mut raw = RawSoa::<C>::new();
        if raw.needs_to_grow(self.len()) {
            // SAFETY: `raw` is empty (no prior slab).
            unsafe { raw.try_grow_in(&Global, self.len(), true)? };
        }
        let mut guard = DropGuard::new(raw, |r| {
            // SAFETY: `r` was allocated by Global above.
            unsafe { r.free_in(&Global) };
        });
        // SAFETY: `guard` is empty with `capacity >= self.len()`.
        unsafe { guard.clone_rows_from(&self.raw) };
        Ok(Self { raw: DropGuard::dismiss(guard) })
    }

    /// [`Self::try_clone_in`], panicking with [`AllocFailure`] on failure.
    #[inline]
    #[track_caller]
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self
    where
        C: CloneColumns,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline]
    pub fn pop(&mut self) -> Option<C> {
        self.raw.pop()
    }

    #[inline]
    pub fn get(&self, row: usize) -> Option<C::Ref<'_>> {
        self.raw.get(row)
    }

    #[inline]
    pub fn get_mut(&mut self, row: usize) -> Option<C::Mut<'_>> {
        self.raw.get_mut(row)
    }

    #[inline]
    #[track_caller]
    pub fn replace(&mut self, row: usize, new: C) -> C {
        self.raw.replace(row, new)
    }

    #[inline]
    #[track_caller]
    pub fn set(&mut self, row: usize, new: C) {
        self.raw.set(row, new)
    }

    #[inline]
    #[track_caller]
    pub fn remove_swap(&mut self, row: usize) -> C {
        self.raw.remove_swap(row)
    }

    #[inline]
    #[track_caller]
    pub fn remove_shift(&mut self, row: usize) -> C {
        self.raw.remove_shift(row)
    }

    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        self.raw.truncate(new_len)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.raw.truncate(0)
    }

    #[inline]
    pub fn column<const I: usize>(&self) -> &[<C as ColumnAt<I>>::T]
    where
        C: ColumnAt<I>,
    {
        self.raw.column::<I>()
    }

    #[inline]
    pub fn column_mut<const I: usize>(&mut self) -> &mut [<C as ColumnAt<I>>::T]
    where
        C: ColumnAt<I>,
    {
        self.raw.column_mut::<I>()
    }

    #[inline]
    pub fn columns(&self) -> C::Slices<'_> {
        self.raw.columns()
    }

    #[inline]
    pub fn columns_mut(&mut self) -> C::SlicesMut<'_> {
        self.raw.columns_mut()
    }

    #[inline]
    pub fn iter(&self) -> SoaIter<'_, C> {
        self.raw.iter()
    }

    /// Drops all live rows and deallocates the single slab via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; drops live rows and frees the Global slab.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] C: Columns> Drop for Soa<C> {
    fn drop(&mut self) {
        let raw = mem::replace(&mut self.raw, RawSoa::new());
        // SAFETY: all live rows and the slab are exclusively owned and were allocated by Global.
        unsafe { raw.free_in(&Global) };
    }
}

impl_container_drop!([C: Columns] Soa<C>);

// =================================================================================================
// VecDeque<T> — zero-stored-allocator power-of-two ring buffer (24 B on 64-bit)
// =================================================================================================

const DEQUE_MAX_CAP: u32 = 1 << 31;
const DEQUE_MIN_CAP: u32 = 4;

/// Zero-stored-allocator capability-threaded ring buffer (**24 B** on 64-bit, `Option<Self>` =
/// **24 B**).
pub struct VecDeque<T> {
    ptr: NonNull<T>,
    head: u32,
    len: u32,
    cap: u32,
    _owns: PhantomData<T>,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<VecDeque<u64>>() == 24);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Option<VecDeque<u64>>>() == 24);

// SAFETY: `VecDeque` uniquely owns its initialized elements and stores no allocator handle.
unsafe impl<T: Send> Send for VecDeque<T> {}
// SAFETY: `&VecDeque` exposes only `&T`.
unsafe impl<T: Sync> Sync for VecDeque<T> {}

/// Drops `len` elements starting at `head` in a power-of-two ring of `cap` slots.
///
/// # Safety
/// For nonempty rings, `head < cap`, `len <= cap`, and `ptr` is aligned and valid for
/// `cap` slots (aligned dangling suffices for ZSTs). Slots `(head + i) & (cap - 1)`
/// for `i < len` hold initialized, exclusively owned values removed from the ring.
#[inline]
unsafe fn drop_ring_elements<T>(ptr: NonNull<T>, head: u32, len: u32, cap: u32) {
    if !mem::needs_drop::<T>() || len == 0 {
        return;
    }
    let first_len = Cast::<u32, usize>::widen((cap - head).min(len));
    let second_len = Cast::<u32, usize>::widen(len) - first_len;
    let second_guard = DropGuard::new(second_len, |n| {
        if n > 0 {
            // SAFETY: slots `0..n` hold initialized tail elements of the wrapped ring.
            unsafe { ptr::drop_in_place(ptr::slice_from_raw_parts_mut(ptr.as_ptr(), n)) };
        }
    });
    let head = Cast::<u32, usize>::widen(head);
    // SAFETY: slots `head..head + first_len` hold initialized front elements of the ring.
    unsafe { ptr::drop_in_place(ptr::slice_from_raw_parts_mut(ptr.as_ptr().add(head), first_len)) };
    drop(second_guard);
}

/// Drops all elements and frees the ring's backing block in `alloc` (panic-safe).
///
/// # Safety
/// Same as [`drop_ring_elements`], and when `size_of::<T>() > 0 && cap > 0`, `ptr` was allocated
/// in `alloc` with a layout for `cap` elements of type `T`.
#[inline]
unsafe fn free_ring_parts<T>(ptr: NonNull<T>, head: u32, len: u32, cap: u32, alloc: &Global) {
    let layout = allocated_array_layout::<T>(Cast::<u32, usize>::widen(cap));
    let _dealloc = DropGuard::new(layout, |layout| {
        if let Some(layout) = layout {
            // SAFETY: `ptr` was allocated in `alloc` with `layout`, freed once.
            unsafe { alloc.deallocate(ptr.cast(), layout) };
        }
    });
    // SAFETY: the consumed ring transfers its two initialized segments here. The guard
    // keeps the backing storage live through both drops, including during unwinding.
    unsafe { drop_ring_elements(ptr, head, len, cap) };
}

impl<T> VecDeque<T> {
    /// Creates an empty ring buffer with zero allocations (requires no `Alloc` capability).
    #[inline]
    pub const fn new() -> Self {
        Self {
            ptr: NonNull::dangling(),
            head: 0,
            len: 0,
            cap: if size_of::<T>() == 0 { DEQUE_MAX_CAP } else { 0 },
            _owns: PhantomData,
        }
    }

    /// Creates an empty ring with room for at least `capacity` elements in `using alloc: Alloc<'_>`.
    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let mut q = Self::new();
        if let Err(err) = q.try_reserve(capacity, alloc) {
            q.free(alloc);
            return Err(err);
        }
        Ok(q)
    }

    /// [`Self::try_with_capacity`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(capacity, alloc) {
            Ok(q) => q,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline(always)]
    pub const fn len(&self) -> usize {
        Cast::<u32, usize>::widen(self.len)
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub const fn capacity(&self) -> usize {
        Cast::<u32, usize>::widen(self.cap)
    }

    #[inline(always)]
    fn slot(&self, i: u32) -> *mut T {
        let at = self.head.wrapping_add(i) & self.cap.wrapping_sub(1);
        // SAFETY: callers have a live slot or reserved space, so cap is a nonzero
        // power of two. The mask bounds the offset, zero bytes for aligned ZSTs.
        unsafe { self.ptr.as_ptr().add(Cast::<u32, usize>::widen(at)) }
    }

    #[cold]
    #[inline(never)]
    fn try_grow_to(&mut self, wanted: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        let overflow = AllocFailure::CapacityOverflow {
            what: type_name::<T>(),
            len: self.len(),
            additional: wanted.saturating_sub(self.len()),
        };
        let wanted = u32::try_from(wanted).map_err(|_| overflow)?;
        if wanted > DEQUE_MAX_CAP || size_of::<T>() == 0 {
            return Err(overflow);
        }
        let new_cap = wanted.max(DEQUE_MIN_CAP).next_power_of_two();
        let layout = Layout::array::<T>(Cast::<u32, usize>::widen(new_cap)).map_err(|_| overflow)?;
        let refused = AllocFailure::Refused { what: type_name::<T>(), layout };
        let block = Global.allocate(layout).map_err(|_| refused)?;
        let fresh: NonNull<T> = block.cast();
        let len = self.len();
        if len > 0 {
            let first = Cast::<u32, usize>::widen((self.cap - self.head).min(self.len));
            let head = Cast::<u32, usize>::widen(self.head);
            // SAFETY: front segment `head..head + first` and wrapped segment `0..len - first`
            // hold all `len` initialized values; `fresh` is disjoint with room for `new_cap >= len`.
            unsafe {
                ptr::copy_nonoverlapping(self.ptr.as_ptr().add(head), fresh.as_ptr(), first);
                ptr::copy_nonoverlapping(self.ptr.as_ptr(), fresh.as_ptr().add(first), len - first);
            }
        }
        let old_ptr = self.ptr;
        let old_cap = self.cap;
        self.ptr = fresh;
        self.head = 0;
        self.cap = new_cap;
        if let Some(old_layout) = allocated_array_layout::<T>(Cast::<u32, usize>::widen(old_cap)) {
            // SAFETY: all elements moved into `fresh`; `old_ptr` was allocated by Global.
            unsafe { Global.deallocate(old_ptr.cast(), old_layout) };
        }
        Ok(())
    }

    #[inline]
    fn try_room(&mut self, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        if self.len < self.cap {
            return Ok(());
        }
        self.try_grow_to(self.len() + 1, alloc)
    }

    /// Reserves room for at least `additional` more elements.
    #[inline]
    pub fn try_reserve(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        let wanted = self.len().checked_add(additional).ok_or(AllocFailure::CapacityOverflow {
            what: type_name::<T>(),
            len: self.len(),
            additional,
        })?;
        if wanted <= self.capacity() {
            return Ok(());
        }
        self.try_grow_to(wanted, alloc)
    }

    /// [`Self::try_reserve`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        if let Err(err) = self.try_reserve(additional, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Appends `value` to the back; returns `Err(Refused { value, why })` on failure.
    #[inline]
    pub fn try_push_back(&mut self, value: T, alloc: Alloc<'_>) -> Result<(), Refused<T>> {
        if let Err(why) = self.try_room(alloc) {
            return Err(Refused { value, why });
        }
        // SAFETY: `self.len < self.cap`, so back slot is empty and in bounds.
        unsafe { self.slot(self.len).write(value) };
        self.len += 1;
        Ok(())
    }

    /// [`Self::try_push_back`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn push_back(&mut self, value: T, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_push_back(value, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Prepends `value` to the front; returns `Err(Refused { value, why })` on failure.
    #[inline]
    pub(crate) fn try_push_front(&mut self, value: T, alloc: Alloc<'_>) -> Result<(), Refused<T>> {
        if let Err(why) = self.try_room(alloc) {
            return Err(Refused { value, why });
        }
        self.head = self.head.wrapping_sub(1) & self.cap.wrapping_sub(1);
        // SAFETY: `self.len < self.cap`, so new front slot is empty and in bounds.
        unsafe { self.slot(0).write(value) };
        self.len += 1;
        Ok(())
    }

    /// [`Self::try_push_front`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn push_front(&mut self, value: T, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_push_front(value, alloc) {
            fail_in(refused.why, &alloc);
        }
    }

    /// Extends the back with items yielded by `iter`.
    pub fn try_extend(&mut self, iter: impl IntoIterator<Item = T>, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        if lower > 0 {
            self.try_reserve(lower, alloc)?;
        }
        for item in iter {
            self.try_push_back(item, alloc).map_err(|r| r.why)?;
        }
        Ok(())
    }

    /// [`Self::try_extend`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn extend(&mut self, iter: impl IntoIterator<Item = T>, alloc: Alloc<'_>) {
        if let Err(err) = self.try_extend(iter, alloc) {
            fail_in(err, &alloc);
        }
    }

    /// Removes and returns the front element, or `None` if empty.
    #[inline]
    pub fn pop_front(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        // SAFETY: slot `0` is initialized and live.
        let value = unsafe { self.slot(0).read() };
        self.head = self.head.wrapping_add(1) & self.cap.wrapping_sub(1);
        self.len -= 1;
        Some(value)
    }

    /// Removes and returns the back element, or `None` if empty.
    #[inline]
    pub fn pop_back(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: slot `self.len` (old `len - 1`) is initialized and live.
        Some(unsafe { self.slot(self.len).read() })
    }

    #[inline]
    pub fn front(&self) -> Option<&T> {
        self.get(0)
    }

    #[inline]
    pub fn front_mut(&mut self) -> Option<&mut T> {
        self.get_mut(0)
    }

    #[inline]
    pub(crate) fn back(&self) -> Option<&T> {
        if self.len == 0 { None } else { self.get(self.len() - 1) }
    }

    #[inline]
    pub(crate) fn back_mut(&mut self) -> Option<&mut T> {
        if self.len == 0 { None } else { self.get_mut(self.len() - 1) }
    }

    #[inline]
    pub fn get(&self, index: usize) -> Option<&T> {
        let Ok(index) = u32::try_from(index) else { return None };
        if index >= self.len {
            return None;
        }
        // SAFETY: `index < self.len`, initialized slot borrowed for `&self`.
        Some(unsafe { &*self.slot(index) })
    }

    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        let Ok(index) = u32::try_from(index) else { return None };
        if index >= self.len {
            return None;
        }
        // SAFETY: `index < self.len`, initialized slot uniquely borrowed for `&mut self`.
        Some(unsafe { &mut *self.slot(index) })
    }

    /// Returns the front and wrapped back contiguous slices of the ring.
    #[inline]
    pub(crate) fn as_slices(&self) -> (&[T], &[T]) {
        if self.len == 0 {
            return (&[], &[]);
        }
        let first_len = Cast::<u32, usize>::widen((self.cap - self.head).min(self.len));
        let second_len = self.len() - first_len;
        // SAFETY: front segment `head..head + first_len` and wrapped `0..second_len` are disjoint
        // initialized slices inside `self.ptr[..self.cap]`.
        unsafe {
            let first = slice::from_raw_parts(self.ptr.as_ptr().add(Cast::<u32, usize>::widen(self.head)), first_len);
            let second = if second_len == 0 {
                &[]
            } else {
                slice::from_raw_parts(self.ptr.as_ptr(), second_len)
            };
            (first, second)
        }
    }

    /// Returns mutable front and wrapped back contiguous slices of the ring.
    #[inline]
    pub(crate) fn as_mut_slices(&mut self) -> (&mut [T], &mut [T]) {
        if self.len == 0 {
            return (&mut [], &mut []);
        }
        let first_len = Cast::<u32, usize>::widen((self.cap - self.head).min(self.len));
        let second_len = self.len() - first_len;
        // SAFETY: `head + first_len <= cap` and `second_len <= head`, so the two slices are
        // strictly non-overlapping initialized regions of `self.ptr`.
        unsafe {
            let first = slice::from_raw_parts_mut(self.ptr.as_ptr().add(Cast::<u32, usize>::widen(self.head)), first_len);
            let second = if second_len == 0 {
                &mut []
            } else {
                slice::from_raw_parts_mut(self.ptr.as_ptr(), second_len)
            };
            (first, second)
        }
    }

    /// Drops all elements while retaining the backing allocation.
    #[inline]
    pub fn clear(&mut self) {
        let head = self.head;
        let len = self.len;
        let cap = self.cap;
        self.head = 0;
        self.len = 0;
        // SAFETY: `len` slots starting at `head` held initialized values no longer counted.
        unsafe { drop_ring_elements(self.ptr, head, len, cap) };
    }

    /// Shortens the ring to at most `new_len` elements from the back.
    #[inline]
    pub fn truncate(&mut self, new_len: usize) {
        while self.len() > new_len {
            let _ = self.pop_back();
        }
    }

    #[inline]
    pub fn iter(&self) -> DequeIter<'_, T> {
        let (front, back) = self.as_slices();
        DequeIter { front: front.iter(), back: back.iter() }
    }

    #[inline]
    pub(crate) fn iter_mut(&mut self) -> DequeIterMut<'_, T> {
        let (front, back) = self.as_mut_slices();
        DequeIterMut { front: front.iter_mut(), back: back.iter_mut() }
    }

    /// Drops all elements and frees the backing block via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; drops live elements and frees the Global backing block.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] T> Drop for VecDeque<T> {
    fn drop(&mut self) {
        // SAFETY: this ring exclusively owns the initialized slots and its Global block.
        unsafe { free_ring_parts(self.ptr, self.head, self.len, self.cap, &Global) };
    }
}

impl_container_drop!([T] VecDeque<T>);

impl<T> Index<usize> for VecDeque<T> {
    type Output = T;

    #[inline]
    #[track_caller]
    fn index(&self, index: usize) -> &T {
        match self.get(index) {
            Some(v) => v,
            None => out_of_bounds("cap::VecDeque::index", index, self.len()),
        }
    }
}

impl<T> IndexMut<usize> for VecDeque<T> {
    #[inline]
    #[track_caller]
    fn index_mut(&mut self, index: usize) -> &mut T {
        let len = self.len();
        match self.get_mut(index) {
            Some(v) => v,
            None => out_of_bounds("cap::VecDeque::index_mut", index, len),
        }
    }
}

impl<T: PartialEq> PartialEq for VecDeque<T> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().eq(other.iter())
    }
}

impl<T: Eq> Eq for VecDeque<T> {}

/// Shared iterator over a [`VecDeque`] from front to back.
pub struct DequeIter<'a, T> {
    front: slice::Iter<'a, T>,
    back: slice::Iter<'a, T>,
}

impl<'a, T> Iterator for DequeIter<'a, T> {
    type Item = &'a T;

    #[inline]
    fn next(&mut self) -> Option<&'a T> {
        self.front.next().or_else(|| self.back.next())
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.front.len() + self.back.len();
        (len, Some(len))
    }
}

impl<'a, T> DoubleEndedIterator for DequeIter<'a, T> {
    #[inline]
    fn next_back(&mut self) -> Option<&'a T> {
        self.back.next_back().or_else(|| self.front.next_back())
    }
}

impl<T> ExactSizeIterator for DequeIter<'_, T> {}
impl<T> FusedIterator for DequeIter<'_, T> {}

/// Mutable iterator over a [`VecDeque`] from front to back.
pub struct DequeIterMut<'a, T> {
    front: slice::IterMut<'a, T>,
    back: slice::IterMut<'a, T>,
}

impl<'a, T> Iterator for DequeIterMut<'a, T> {
    type Item = &'a mut T;

    #[inline]
    fn next(&mut self) -> Option<&'a mut T> {
        self.front.next().or_else(|| self.back.next())
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.front.len() + self.back.len();
        (len, Some(len))
    }
}

impl<'a, T> DoubleEndedIterator for DequeIterMut<'a, T> {
    #[inline]
    fn next_back(&mut self) -> Option<&'a mut T> {
        self.back.next_back().or_else(|| self.front.next_back())
    }
}

impl<T> ExactSizeIterator for DequeIterMut<'_, T> {}
impl<T> FusedIterator for DequeIterMut<'_, T> {}

// =================================================================================================
// BTreeMap<K, V> & BTreeSet<T>: std's, on the global heap (like `cap::Vec`)
// =================================================================================================

/// An ordered map on the global heap: std's.
pub type BTreeMap<K, V> = alloc::collections::BTreeMap<K, V>;
/// An ordered set on the global heap: std's.
pub type BTreeSet<T> = alloc::collections::BTreeSet<T>;

// =================================================================================================
// Arc<T> & Rc<T>: std's, on the global heap (like `cap::Vec`)
// =================================================================================================

/// An atomically counted shared value on the global heap: std's.
pub type Arc<T> = alloc::sync::Arc<T>;
/// A counted shared value on one thread, on the global heap: std's.
pub(crate) type Rc<T> = alloc::rc::Rc<T>;

// =================================================================================================
// ThinArc<H, T>, ThinArcSlice<T>, ThinStr — zero-stored-allocator 1-word header + inline slice
// =================================================================================================

use crate::thin_arc::{IMMORTAL_COUNT, IMMORTAL_MARK, block_layout, clone_count, is_immortal_count};

#[repr(C)]
struct CapThinPrefix {
    strong: AtomicU32,
    len: u32,
}

#[repr(C)]
struct CapThinHeader<H> {
    prefix: CapThinPrefix,
    header: H,
}

static CAP_EMPTY_THIN_STR: CapThinPrefix = CapThinPrefix {
    strong: AtomicU32::new(u32::MAX),
    len: 0,
};

#[inline(always)]
const fn thin_data_offset<H, T>() -> usize {
    crate::arc::header_offset(size_of::<CapThinHeader<H>>(), align_of::<T>())
}

/// Zero-stored-allocator single-word atomically reference-counted header `H` + inline `[T]` slice
/// (**8 B** on 64-bit, `Option<Self>` = **8 B**; stores **zero allocator bytes** in either the
/// handle or the heap header). Replaces `ThinArc<H, T, A>`.
pub struct ThinArc<H, T> {
    ptr: NonNull<u8>,
    _owns: PhantomData<(H, T)>,
}

/// Zero-stored-allocator single-word atomically reference-counted `[T]` slice.
pub type ThinArcSlice<T> = ThinArc<(), T>;

/// Zero-stored-allocator single-word atomically reference-counted UTF-8 string (**8 B** on 64-bit,
/// `Option<ThinStr>` = **8 B**; empty strings point to a static immortal sentinel with zero
/// allocations). Replaces `ThinStr<A>`.
pub struct ThinStr {
    inner: ThinArc<(), u8>,
}

const _: () = assert!(size_of::<ThinArc<u64, u8>>() == size_of::<usize>());
const _: () = assert!(size_of::<Option<ThinArc<u64, u8>>>() == size_of::<usize>());
const _: () = assert!(size_of::<ThinArcSlice<u32>>() == size_of::<usize>());
const _: () = assert!(size_of::<ThinStr>() == size_of::<usize>());
const _: () = assert!(size_of::<Option<ThinStr>>() == size_of::<usize>());

// SAFETY: `ThinArc` shares `&H` and `&[T]` across threads (`Sync`) and last handle drops both (`Send`).
unsafe impl<H: Send + Sync, T: Send + Sync> Send for ThinArc<H, T> {}
// SAFETY: `&ThinArc` can create a new handle via `share()` on another thread.
unsafe impl<H: Send + Sync, T: Send + Sync> Sync for ThinArc<H, T> {}

impl<H, T> ThinArc<H, T> {
    /// Allocates a `ThinArc` holding `header` and the elements yielded by `items`.
    pub fn try_new<I>(header: H, items: I, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let mut iter = items.into_iter();
        let len = iter.len();
        let (layout, offset, count) = block_layout::<CapThinHeader<H>, T>(len)?;
        let block = Global
            .allocate(layout)
            .map_err(|_| AllocFailure::Refused { what: type_name::<Self>(), layout })?
            .cast::<u8>();
        // SAFETY: Layout::extend aligned the tail to `T` and reserved space for
        // `len` elements. The offset can be one-past only for a zero-byte tail.
        let data_ptr = unsafe { block.as_ptr().add(offset).cast::<T>() };
        let mut written = DropGuard::new(0usize, |n| {
            // SAFETY: `data_ptr[..n]` are initialized; `block` was allocated by Global with `layout`.
            unsafe {
                ptr::drop_in_place(ptr::slice_from_raw_parts_mut(data_ptr, n));
                Global.deallocate(block, layout);
            }
        });
        for i in 0..len {
            let Some(item) = iter.next() else {
                panic!("blaze_own::cap::ThinArc: ExactSizeIterator yielded fewer items than len()");
            };
            // SAFETY: `i < len` is within the allocated `[T; len]` tail.
            unsafe { data_ptr.add(i).write(item) };
            *written = i + 1;
        }
        assert!(iter.next().is_none(), "blaze_own::cap::ThinArc: ExactSizeIterator exceeded len()");
        drop(iter);
        DropGuard::dismiss(written);
        // SAFETY: `block` is aligned to `CapThinHeader<H>` and uninitialized in its header prefix.
        unsafe {
            block.as_ptr().cast::<CapThinHeader<H>>().write(CapThinHeader {
                prefix: CapThinPrefix { strong: AtomicU32::new(1), len: count },
                header,
            });
        }
        Ok(Self { ptr: block, _owns: PhantomData })
    }

    /// [`Self::try_new`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub fn new<I>(header: H, items: I, alloc: Alloc<'_>) -> Self
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        match Self::try_new(header, items, alloc) {
            Ok(arc) => arc,
            Err(err) => fail_in(err, &alloc),
        }
    }

    /// Allocates a `ThinArc` holding `header` and clones of `slice`.
    pub fn try_from_header_and_slice(header: H, slice: &[T], alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        T: Clone,
    {
        Self::try_new(header, slice.iter().cloned(), alloc)
    }

    /// [`Self::try_from_header_and_slice`], panicking with [`AllocFailure`] on overflow or OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn from_header_and_slice(header: H, slice: &[T], alloc: Alloc<'_>) -> Self
    where
        T: Clone,
    {
        match Self::try_from_header_and_slice(header, slice, alloc) {
            Ok(arc) => arc,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline(always)]
    fn prefix(&self) -> &CapThinPrefix {
        // SAFETY: offset 0 of every `ThinArc` (and `CAP_EMPTY_THIN_STR`) is `CapThinPrefix`.
        unsafe { &*self.ptr.as_ptr().cast::<CapThinPrefix>() }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        Cast::<u32, usize>::widen(self.prefix().len)
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.prefix().len == 0
    }

    #[inline(always)]
    pub(crate) fn header(&self) -> &H {
        // SAFETY: construction initializes the header at offset zero. The only
        // sentinel has H = (), aligned and valid at the end of its prefix.
        unsafe { &(*self.ptr.as_ptr().cast::<CapThinHeader<H>>()).header }
    }

    #[inline(always)]
    pub fn slice(&self) -> &[T] {
        let len = self.len();
        if len == 0 {
            return &[];
        }
        // SAFETY: block_layout reserved the aligned tail at this offset, and
        // construction wrote all len elements. For ZSTs it can be one-past.
        unsafe {
            let data = self.ptr.as_ptr().add(thin_data_offset::<H, T>()).cast::<T>();
            slice::from_raw_parts(data, len)
        }
    }

    #[inline]
    pub(crate) fn strong_count(&self) -> usize {
        let raw = self.prefix().strong.load(Acquire);
        if is_immortal_count(raw) { IMMORTAL_COUNT } else { Cast::<u32, usize>::widen(raw) }
    }

    #[inline]
    pub(crate) fn is_immortal(&self) -> bool {
        is_immortal_count(self.prefix().strong.load(Relaxed))
    }

    /// Marks this allocation immortal so future `share`/`free` calls skip atomic RMWs.
    #[inline]
    pub(crate) fn make_immortal(&self) {
        if !self.is_immortal() {
            self.prefix().strong.store(IMMORTAL_MARK, Release);
        }
    }

    #[inline]
    pub(crate) fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.ptr == b.ptr
    }

    /// Creates another owned handle to the same allocation (needs no allocator).
    #[inline]
    pub fn share(&self) -> Self {
        clone_count::<Self>(&self.prefix().strong);
        Self { ptr: self.ptr, _owns: PhantomData }
    }

    /// Releases this handle, dropping `H` and `[T]` and freeing the block via `using alloc` if last.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; releases this reference and frees its Global block if last.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] H, #[may_dangle] T> Drop for ThinArc<H, T> {
    fn drop(&mut self) {
        // SAFETY: each handle owns one count; the immortal sentinel is never released.
        unsafe { release_thin_arc::<H, T>(self.ptr) };
    }
}

/// # Safety
/// `ptr` must point to the immortal empty string prefix or a live `ThinArc<H, T>`
/// block with an initialized header and the recorded tail. For a mortal block,
/// the caller must surrender one strong count and any supplied allocator must own
/// the block with the layout computed by `block_layout::<CapThinHeader<H>, T>` for that length.
#[inline]
unsafe fn release_thin_arc<H, T>(ptr: NonNull<u8>) {
    // SAFETY: offset 0 is always a live `CapThinPrefix`.
    let prefix = unsafe { &*ptr.as_ptr().cast::<CapThinPrefix>() };
    if is_immortal_count(prefix.strong.load(Relaxed)) {
        return;
    }
    let prev = prefix.strong.fetch_sub(1, Release);
    if prev != 1 {
        return;
    }
    atomic::fence(Acquire);
    let len = Cast::<u32, usize>::widen(prefix.len);
    let layout = block_layout::<CapThinHeader<H>, T>(len).unwrap_or_else(|why| fail(why)).0;
    let _dealloc = DropGuard::new(layout, |layout| {
        // SAFETY: last handle owns the Global block until header and tail are dropped.
        unsafe { Global.deallocate(ptr, layout) };
    });
    // Drop the header after the tail, even when an element unwinds.
    let _header = DropGuard::new(ptr, |ptr| {
        // SAFETY: the initialized header stays live until the deallocation guard runs.
        unsafe { ptr::drop_in_place(&raw mut (*ptr.as_ptr().cast::<CapThinHeader<H>>()).header) };
    });
    if mem::needs_drop::<T>() && len > 0 {
        // SAFETY: `len` trailing `T` elements are initialized at `thin_data_offset::<H, T>()`.
        unsafe {
            let data = ptr.as_ptr().add(thin_data_offset::<H, T>()).cast::<T>();
            ptr::drop_in_place(ptr::slice_from_raw_parts_mut(data, len));
        }
    }
}

impl_container_drop!([H, T] ThinArc<H, T>);

impl<H, T> Deref for ThinArc<H, T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.slice()
    }
}

impl<H: PartialEq, T: PartialEq> PartialEq for ThinArc<H, T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.header() == other.header() && self.slice() == other.slice()
    }
}

impl<H: Eq, T: Eq> Eq for ThinArc<H, T> {}

impl ThinStr {
    /// Returns an empty `ThinStr` pointing at the static immortal sentinel (zero allocations).
    #[inline]
    pub const fn empty() -> Self {
        let ptr = (&raw const CAP_EMPTY_THIN_STR).cast::<u8>().cast_mut();
        // SAFETY: `CAP_EMPTY_THIN_STR` is a static, non-null, immortal `CapThinPrefix` with `len == 0`.
        Self { inner: ThinArc { ptr: unsafe { NonNull::new_unchecked(ptr) }, _owns: PhantomData } }
    }

    /// Allocates a `ThinStr` holding a copy of `text` (returns [`Self::empty`] without allocating
    /// when `text.is_empty()`).
    #[inline]
    pub fn try_from_str(text: &str, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        if text.is_empty() {
            return Ok(Self::empty());
        }
        Ok(Self { inner: ThinArc::try_from_header_and_slice((), text.as_bytes(), alloc)? })
    }

    /// [`Self::try_from_str`], panicking with [`AllocFailure`] on OOM.
    #[inline]
    #[track_caller]
    pub(crate) fn from_str(text: &str, alloc: Alloc<'_>) -> Self {
        match Self::try_from_str(text, alloc) {
            Ok(s) => s,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        self.inner.slice()
    }

    #[inline(always)]
    pub fn as_str(&self) -> &str {
        // SAFETY: `ThinStr` is only ever constructed from valid `&str` bytes or empty sentinel.
        unsafe { str::from_utf8_unchecked(self.inner.slice()) }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    #[inline]
    pub(crate) fn strong_count(&self) -> usize {
        self.inner.strong_count()
    }

    #[inline]
    pub(crate) fn is_immortal(&self) -> bool {
        self.inner.is_immortal()
    }

    #[inline]
    pub(crate) fn make_immortal(&self) {
        self.inner.make_immortal();
    }

    #[inline]
    pub fn share(&self) -> Self {
        Self { inner: self.inner.share() }
    }

    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let Self { inner } = self;
        inner.free(alloc);
    }

    #[inline]
    
    pub fn drop_in_bump(self) {
        let Self { inner } = self;
        inner.drop_in_bump();
    }
}

impl_field_drop!([] ThinStr, inner);

impl Deref for ThinStr {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for ThinStr {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for ThinStr {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq for ThinStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<str> for ThinStr {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for ThinStr {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl Eq for ThinStr {}

impl PartialOrd for ThinStr {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ThinStr {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl Hash for ThinStr {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

// =================================================================================================
// Heap4<T> — zero-stored-allocator 4-ary min-heap (24 B on 64-bit)
// =================================================================================================

const HEAP4_ARITY: usize = 4;

struct CapHeapHole<'a, T> {
    data: NonNull<T>,
    #[cfg(debug_assertions)]
    len: usize,
    element: ManuallyDrop<T>,
    at: usize,
    _borrow: PhantomData<&'a mut [T]>,
}

impl<'a, T> CapHeapHole<'a, T> {
    /// # Safety
    /// `at` must be in bounds. The caller must let the guard restore the held
    /// element before using the slice again, including during unwinding.
    unsafe fn new(data: &'a mut [T], at: usize) -> Self {
        debug_assert!(at < data.len());
        #[cfg(debug_assertions)]
        let len = data.len();
        // SAFETY: `data.as_mut_ptr()` is non-null and aligned for `T`, carrying exclusive
        // provenance over the slice for `'a`.
        let ptr = unsafe { NonNull::new_unchecked(data.as_mut_ptr()) };
        // SAFETY: `at < data.len()` guaranteed by caller; using raw pointers avoids creating
        // `&mut [T]` or `&mut T` covering the vacated hole slot.
        let element = unsafe { ptr::read(ptr.as_ptr().add(at)) };
        Self {
            data: ptr,
            #[cfg(debug_assertions)]
            len,
            element: ManuallyDrop::new(element),
            at,
            _borrow: PhantomData,
        }
    }

    #[inline(always)]
    fn element(&self) -> &T {
        &self.element
    }

    /// # Safety
    /// `index` must be in bounds and distinct from the current hole `self.at`.
    #[inline(always)]
    unsafe fn get(&self, index: usize) -> &T {
        #[cfg(debug_assertions)]
        debug_assert!(index < self.len && index != self.at);
        // SAFETY: `index` is in bounds and distinct from `self.at`, so the slot holds an
        // initialized `T` disjoint from the vacated hole.
        unsafe { &*self.data.as_ptr().add(index) }
    }

    /// # Safety
    /// `index` must name an initialized slot in the slice distinct from `self.at`.
    #[inline(always)]
    unsafe fn move_to(&mut self, index: usize) {
        #[cfg(debug_assertions)]
        debug_assert!(index < self.len && index != self.at);
        // SAFETY: `index` is in bounds and distinct from `self.at`; raw pointer copy avoids
        // constructing any reference covering the vacated hole.
        unsafe {
            let base = self.data.as_ptr();
            ptr::copy_nonoverlapping(base.add(index), base.add(self.at), 1);
        }
        self.at = index;
    }
}

impl<T> Drop for CapHeapHole<'_, T> {
    fn drop(&mut self) {
        // SAFETY: `self.at` is the live hole slot; write `element` back once via raw pointer
        // without constructing `&mut T` over the vacated duplicate slot.
        unsafe {
            ptr::copy_nonoverlapping(&raw const *self.element, self.data.as_ptr().add(self.at), 1);
        }
    }
}

/// Zero-stored-allocator 4-ary min-heap over [`Vec<T>`] (**24 B** on 64-bit, `Option<Self>` =
/// **24 B**). Replaces [`crate::Heap4<T, A>`].
pub struct Heap4<T: Ord> {
    data: Vec<T>,
}

const _: () = assert!(size_of::<Heap4<u64>>() == 3 * size_of::<usize>());
const _: () = assert!(size_of::<Option<Heap4<u64>>>() == 3 * size_of::<usize>());

impl<T: Ord> Heap4<T> {
    /// Creates an empty min-heap with zero allocations.
    #[inline]
    pub const fn new() -> Self {
        Self { data: Vec::new() }
    }

    #[inline]
    pub fn try_with_capacity(capacity: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let _ = alloc;
        let mut data = Vec::new();
        data.try_reserve(capacity)?;
        Ok(Self { data })
    }

    #[inline]
    #[track_caller]
    pub fn with_capacity(capacity: usize, alloc: Alloc<'_>) -> Self {
        let _ = alloc;
        Self { data: Vec::with_capacity(capacity) }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline(always)]
    pub fn capacity(&self) -> usize {
        self.data.capacity()
    }

    #[inline]
    pub fn try_reserve(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        let _ = alloc;
        Ok(self.data.try_reserve(additional)?)
    }

    #[inline]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        let _ = alloc;
        self.data.reserve(additional);
    }

    #[inline]
    pub fn peek(&self) -> Option<&T> {
        self.data.as_slice().first()
    }

    #[inline]
    pub fn try_push(&mut self, value: T) -> Result<(), Refused<T>> {
        self.data.push(value);
        let last = self.data.len() - 1;
        // SAFETY: `last < self.data.len()`.
        unsafe { self.sift_up(last) };
        Ok(())
    }

    #[inline]
    #[track_caller]
    pub fn push(&mut self, value: T, alloc: Alloc<'_>) {
        if let Err(refused) = self.try_push(value) {
            fail_in(refused.why, &alloc);
        }
    }

    #[inline]
    pub fn pop(&mut self) -> Option<T> {
        self.pop_planted(NoPlant)
    }

    pub(crate) fn pop_planted(&mut self, plant: impl Planted<Heap4Plant>) -> Option<T> {
        let mut last = self.data.pop()?;
        if let Some(top) = self.data.as_mut_slice().first_mut() {
            mem::swap(&mut last, top);
            // SAFETY: heap is non-empty.
            unsafe { self.sift_down(0, plant) };
        }
        Some(last)
    }

    #[inline]
    pub fn push_pop(&mut self, value: T) -> T {
        self.push_pop_planted(value, NoPlant)
    }

    pub(crate) fn push_pop_planted(&mut self, mut value: T, plant: impl Planted<Heap4Plant>) -> T {
        match self.data.as_mut_slice().first_mut() {
            Some(top) if *top < value => {
                mem::swap(top, &mut value);
                // SAFETY: heap is non-empty.
                unsafe { self.sift_down(0, plant) };
                value
            }
            Some(_) | None => value,
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.data.clear();
    }

    #[inline]
    pub fn as_slice(&self) -> &[T] {
        self.data.as_slice()
    }

    #[inline]
    pub(crate) fn drain_unordered(&mut self) -> impl Iterator<Item = T> + '_ {
        core::iter::from_fn(move || self.data.pop())
    }

    /// # Safety
    /// `at` must be less than `self.data.len()` so the initial hole is in bounds.
    unsafe fn sift_up(&mut self, at: usize) {
        // SAFETY: `at < self.data.len()`.
        let mut hole = unsafe { CapHeapHole::new(self.data.as_mut_slice(), at) };
        while hole.at > 0 {
            let parent = (hole.at - 1) / HEAP4_ARITY;
            // SAFETY: `parent < hole.at < len`.
            if hole.element() >= unsafe { hole.get(parent) } {
                break;
            }
            // SAFETY: parent is strictly before the hole and still initialized.
            unsafe { hole.move_to(parent) };
        }
    }

    /// # Safety
    /// `at` must be less than `self.data.len()` so the initial hole is in bounds.
    unsafe fn sift_down(&mut self, at: usize, plant: impl Planted<Heap4Plant>) {
        let len = self.data.len();
        let checked = if plant.has(Heap4Plant::SkipsFourthChild) { HEAP4_ARITY - 1 } else { HEAP4_ARITY };
        // SAFETY: `at < len`.
        let mut hole = unsafe { CapHeapHole::new(self.data.as_mut_slice(), at) };
        loop {
            if hole.at >= groups_for(len - 1, HEAP4_ARITY) {
                break;
            }
            // The group bound gives at * arity < len - 1. Both first and
            // first + 1 fit even for a ZST heap with len == usize::MAX.
            let first = hole.at * HEAP4_ARITY + 1;
            let end = first.saturating_add(checked).min(len);
            let mut best = first;
            for child in (first + 1)..end {
                // SAFETY: `child` and `best` are in bounds and `> hole.at`.
                if unsafe { hole.get(child) < hole.get(best) } {
                    best = child;
                }
            }
            // SAFETY: `best` is in bounds and `> hole.at`.
            if hole.element() <= unsafe { hole.get(best) } {
                break;
            }
            // SAFETY: best is an initialized child strictly after the hole.
            unsafe { hole.move_to(best) };
        }
    }

    #[inline]
    
    pub fn free(self) {
        let Self { data } = self;
        drop(data);
    }

    #[inline]
    
    pub fn drop_in_bump(self) {
        let Self { data } = self;
        drop(data);
    }
}


// =================================================================================================
// Buckets<T, K> — fixed partitions in one backing allocation
// =================================================================================================

/// Fixed-count buckets stored consecutively in one allocation.
// #[blaze::holds]
pub(crate) struct Buckets<T, const K: usize> {
    items: CompactVec<T>,
    ends: [u32; K],
}

impl<T, const K: usize> Buckets<T, K> {
    pub const fn new() -> Self {
        Self { items: CompactVec::new(), ends: [0; K] }
    }

    /// Counts and scatters items in two passes, preserving order within each bucket.
    #[track_caller]
    pub(crate) fn try_from_tagged_slice(pairs: &[(usize, T)], alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    where
        T: Clone,
    {
        let mut counts = crate::buckets::BucketCounts::new();
        for &(bucket, _) in pairs {
            counts.try_inc(bucket)?;
        }
        let writer = BucketWriter::try_begin(counts, alloc)?;
        let mut guard = crate::LinearGuard::new(writer, |writer| drop(writer));
        for (bucket, item) in pairs {
            guard.push(*bucket, item.clone());
        }
        Ok(crate::LinearGuard::dismiss(guard).finish(alloc))
    }

    #[track_caller]
    pub(crate) fn from_tagged_slice(pairs: &[(usize, T)], alloc: Alloc<'_>) -> Self
    where
        T: Clone,
    {
        match Self::try_from_tagged_slice(pairs, alloc) {
            Ok(buckets) => buckets,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    pub(crate) const fn num_buckets(&self) -> usize {
        K
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[track_caller]
    pub(crate) fn bucket(&self, k: usize) -> &[T] {
        crate::buckets::bucket_range(&self.ends, k)
            .and_then(|range| self.items.as_slice().get(range))
            .unwrap_or_else(|| out_of_bounds("Buckets::bucket", k, K))
    }

    #[track_caller]
    pub(crate) fn bucket_mut( &mut self, k: usize) -> &mut [T] {
        let items = self.items.as_mut_slice();
        crate::buckets::bucket_range(&self.ends, k)
            .and_then(|range| items.get_mut(range))
            .unwrap_or_else(|| out_of_bounds("Buckets::bucket_mut", k, K))
    }

    pub fn as_slice(&self) -> &[T] {
        self.items.as_slice()
    }

    pub fn as_mut_slice( &mut self) -> &mut [T] {
        self.items.as_mut_slice()
    }

    pub(crate) const fn ends(&self) -> &[u32; K] {
        &self.ends
    }

    pub fn iter(&self) -> crate::lists::Iter<'_, T> {
        crate::lists::Iter::over(self.as_slice(), &self.ends)
    }

    
    pub fn free(self, alloc: Alloc<'_>) {
        drop(self);
    }
}

impl<T: core::fmt::Debug, const K: usize> core::fmt::Debug for Buckets<T, K> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}


/// Scatters items directly into the final slots of a fixed set of buckets.
// #[blaze::holds]
pub(crate) struct BucketWriter<T, const K: usize> {
    slots: CompactVec<MaybeUninit<T>>,
    // Initialized prefixes own T even though MaybeUninit suppresses drop glue.
    _owns: PhantomData<T>,
    write_at: [u32; K],
    ends: [u32; K],
}

impl<T, const K: usize> BucketWriter<T, K> {
    pub(crate) fn try_begin(counts: crate::buckets::BucketCounts<K>, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
{
        let mut write_at = [0; K];
        let mut ends = [0; K];
        let mut total = 0u32;
        for ((start, end), &count) in write_at.iter_mut().zip(ends.iter_mut()).zip(counts.counts().iter()) {
            *start = total;
            total = total.checked_add(count).ok_or(AllocFailure::CapacityOverflow {
                what: "Buckets items",
                len: Cast::<u32, usize>::widen(total),
                additional: Cast::<u32, usize>::widen(count),
            })?;
            *end = total;
        }
        let _ = alloc;
        let len = Cast::<u32, usize>::widen(total);
        let mut slots = CompactVec::new();
        slots.try_reserve_exact(len)?;
        slots.resize_with(len, MaybeUninit::uninit);
        Ok(Self { slots, write_at, ends, _owns: PhantomData })
    }

    #[track_caller]
    pub(crate) fn begin(counts: crate::buckets::BucketCounts<K>, alloc: Alloc<'_>) -> Self {
        match Self::try_begin(counts, alloc) {
            Ok(writer) => writer,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    #[track_caller]
    pub fn push( &mut self, bucket: usize,  item: T) {
        let (Some(pos), Some(&end)) = (self.write_at.get_mut(bucket), self.ends.get(bucket)) else {
            out_of_bounds("BucketWriter::push", bucket, K);
        };
        assert!(*pos < end, "BucketWriter::push: bucket {bucket} is full");
        let len = self.slots.len();
        let index = Cast::<u32, usize>::widen(*pos);
        self.slots.as_mut_slice().get_mut(index)
            .unwrap_or_else(|| out_of_bounds("BucketWriter::push", index, len))
            .write(item);
        *pos += 1;
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.write_at == self.ends
    }

    /// Returns the writer unchanged if any bucket is still underfilled.
    
    pub(crate) fn try_finish(self) -> Result<Buckets<T, K>, Self> {
        if !self.is_complete() {
            return Err(self);
        }
        let mut this = ManuallyDrop::new(self);
        let slots = mem::take(&mut this.slots);
        let ends = this.ends;
        // SAFETY: Checked prefix sums partition 0..slots.len(). Each cursor advances
        // only after writing its next T, so equality with all ends proves full
        // initialization, including the logical count of zero-sized values.
        let mut slots = mem::ManuallyDrop::new(slots);
        let items = unsafe { CompactVec::from_raw_parts(slots.as_mut_ptr().cast::<T>(), slots.len(), slots.capacity()) };
        Ok(Buckets { items, ends })
    }

    #[track_caller]
    
    pub(crate) fn finish(self, alloc: Alloc<'_>) -> Buckets<T, K> {
        match self.try_finish() {
            Ok(buckets) => buckets,
            Err(writer) => {
                writer.abort(alloc);
                panic!("BucketWriter::finish: not all buckets reached their promised count");
            }
        }
    }

    
    pub(crate) fn abort(self, alloc: Alloc<'_>) {
        drop(self);
    }

    /// # Safety
    /// `slots` must point to the consumed writer's exclusive storage. Its matching
    /// cursors and ends must identify disjoint, initialized prefixes still owed drop.
    #[inline]
    unsafe fn drop_written(slots: *mut MaybeUninit<T>, write_at: &[u32; K], ends: &[u32; K]) {
        if !mem::needs_drop::<T>() {
            return;
        }
        let ptr = slots.cast::<T>();
        let drop_bucket = |(start, written): (u32, u32)| {
            let start = Cast::<u32, usize>::widen(start);
            let len = Cast::<u32, usize>::widen(written) - start;
            // SAFETY: start..written is the initialized prefix of one disjoint bucket.
            // MaybeUninit<T> has T's size and alignment, including for ZSTs. The
            // iterator advances before drop, so slice glue owns this whole prefix
            // on unwind and the guard visits only subsequent buckets.
            unsafe { ptr::drop_in_place(ptr::slice_from_raw_parts_mut(ptr.add(start), len)) };
        };
        let starts = core::iter::once(0).chain(ends.iter().copied());
        let prefixes = starts.zip(write_at.iter().copied());
        let mut remaining = DropGuard::new(prefixes, |rest| rest.for_each(drop_bucket));
        for prefix in &mut *remaining {
            drop_bucket(prefix);
        }
    }
}

impl<T, const K: usize> Drop for BucketWriter<T, K> {
    fn drop(&mut self) {
        // SAFETY: cursors identify exactly the initialized prefixes of these exclusive slots.
        unsafe { Self::drop_written(self.slots.as_mut_ptr(), &self.write_at, &self.ends) };
    }
}

// =================================================================================================
// FlatMap and FlatSet — ordered collections backed by one compact vector
// =================================================================================================

/// A map with strictly increasing keys. Lookup takes logarithmic time, and insertion and
/// removal may shift the entries after the affected key.
#[must_use]
pub(crate) struct FlatMap<K, V> {
    entries: CompactVec<(K, V)>,
}

impl<K, V> FlatMap<K, V> {
    pub const fn new() -> Self {
        Self { entries: CompactVec::new() }
    }

    pub fn try_with_capacity(capacity: usize) -> Result<Self, AllocFailure> {
        Ok(Self { entries: <CompactVec<_> as crate::cap::TryAlloc>::try_reserved(capacity)? })
    }

    #[track_caller]
    pub fn with_capacity(capacity: usize) -> Self {
        Self { entries: CompactVec::with_capacity(capacity) }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> sorted::Iter<'_, K, V> {
        sorted::Iter::over(self.as_slice())
    }

    pub(crate) fn iter_mut(&mut self) -> sorted::IterMut<'_, K, V> {
        sorted::IterMut::over(self.entries.as_mut_slice())
    }

    pub(crate) fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator + '_ {
        self.iter().map(|(key, _)| key)
    }

    pub(crate) fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator + '_ {
        self.iter().map(|(_, value)| value)
    }

    pub fn as_slice(&self) -> &[(K, V)] {
        self.entries.as_slice()
    }

    
    pub(crate) fn into_vec(self) -> CompactVec<(K, V)> {
        let Self { entries } = self;
        entries
    }

    pub(crate) fn first_key_value(&self) -> Option<(&K, &V)> {
        self.iter().next()
    }

    pub(crate) fn last_key_value(&self) -> Option<(&K, &V)> {
        self.iter().next_back()
    }

    pub(crate) fn pop_first(&mut self) -> Option<(K, V)> {
        if self.is_empty() { None } else { Some(self.entries.remove(0)) }
    }

    pub(crate) fn pop_last(&mut self) -> Option<(K, V)> {
        self.entries.pop()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.entries.retain_mut(|(key, value)| keep(key, value));
    }

    #[inline]
    
    pub fn free(self) {
        let Self { entries } = self;
        drop(entries);
    }
}

impl<K: Ord, V> FlatMap<K, V> {
    /// Takes over a strictly increasing vector. On an ordering error, frees the vector using
    /// the capability that allocated it.
    pub(crate) fn from_sorted( entries: CompactVec<(K, V)>, alloc: Alloc<'_>) -> Result<Self, NotSorted>
{
        let guard = crate::LinearGuard::new(entries, |entries| drop(entries));
        if let Some(error) = sorted::first_unsorted(guard.as_slice()) {
            drop(guard);
            return Err(error);
        }
        Ok(Self { entries: crate::LinearGuard::dismiss(guard) })
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.get_key_value(key).map(|(_, value)| value)
    }

    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        let at = sorted::search(self.as_slice(), key).ok()?;
        Some(&mut self.entries.as_mut_slice().get_mut(at)?.1)
    }

    pub(crate) fn get_key_value<Q: Ord + ?Sized>(&self, key: &Q) -> Option<(&K, &V)>
    where
        K: Borrow<Q>,
    {
        let at = sorted::search(self.as_slice(), key).ok()?;
        let (key, value) = self.as_slice().get(at)?;
        Some((key, value))
    }

    pub(crate) fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        sorted::search(self.as_slice(), key).is_ok()
    }

    /// On allocation failure, returns the key and value and leaves the map unchanged.
    pub fn try_insert(&mut self, key: K, value: V) -> Result<Option<V>, Refused<(K, V)>>
{
        match sorted::search(self.as_slice(), &key) {
            Ok(at) => {
                let len = self.entries.len();
                let entry = self.entries.as_mut_slice().get_mut(at)
                    .unwrap_or_else(|| out_of_bounds("FlatMap::try_insert", at, len));
                Ok(Some(mem::replace(&mut entry.1, value)))
            }
            Err(at) => Ok(self.entries.insert(at, (key, value))).map(|()| None),
        }
    }

    #[track_caller]
    pub fn insert(&mut self, key: K, value: V, alloc: Alloc<'_>) -> Option<V> {
        match self.try_insert(key, value) {
            Ok(old) => old,
            Err(refused) => fail_in(refused.why, &alloc),
        }
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }

    pub(crate) fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        let at = sorted::search(self.as_slice(), key).ok()?;
        Some(self.entries.remove(at))
    }

    pub(crate) fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> sorted::Iter<'_, K, V>
    where
        K: Borrow<Q>,
    {
        let entries = self.as_slice();
        sorted::Iter::over(entries.get(sorted::range_of(entries, range)).unwrap_or(&[]))
    }
}


impl<K: core::fmt::Debug, V: core::fmt::Debug> core::fmt::Debug for FlatMap<K, V> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// A set with strictly increasing values. It has the same lookup and movement costs as
/// [`FlatMap`].
#[must_use]
pub(crate) struct FlatSet<K> {
    values: CompactVec<K>,
}

impl<K> FlatSet<K> {
    pub const fn new() -> Self {
        Self { values: CompactVec::new() }
    }

    pub fn try_with_capacity(capacity: usize) -> Result<Self, AllocFailure> {
        Ok(Self { values: <CompactVec<_> as crate::cap::TryAlloc>::try_reserved(capacity)? })
    }

    #[track_caller]
    pub fn with_capacity(capacity: usize) -> Self {
        Self { values: CompactVec::with_capacity(capacity) }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn iter(&self) -> slice::Iter<'_, K> {
        self.as_slice().iter()
    }

    pub fn as_slice(&self) -> &[K] {
        self.values.as_slice()
    }

    
    pub(crate) fn into_vec(self) -> CompactVec<K> {
        let Self { values } = self;
        values
    }

    pub(crate) fn first(&self) -> Option<&K> {
        self.as_slice().first()
    }

    pub(crate) fn last(&self) -> Option<&K> {
        self.as_slice().last()
    }

    pub(crate) fn pop_first(&mut self) -> Option<K> {
        if self.is_empty() { None } else { Some(self.values.remove(0)) }
    }

    pub(crate) fn pop_last(&mut self) -> Option<K> {
        self.values.pop()
    }

    pub fn clear(&mut self) {
        self.values.clear();
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&K) -> bool) {
        self.values.retain_mut(|value| keep(value));
    }

    #[inline]
    
    pub fn free(self) {
        let Self { values } = self;
        drop(values);
    }
}

impl<K: Ord> FlatSet<K> {
    /// Takes over a strictly increasing vector. On an ordering error, frees the vector using
    /// the capability that allocated it.
    pub(crate) fn from_sorted( values: CompactVec<K>, alloc: Alloc<'_>) -> Result<Self, NotSorted>
{
        let guard = crate::LinearGuard::new(values, |values| drop(values));
        let values = guard.as_slice();
        if let Some(at) = values.iter().zip(values.iter().skip(1)).position(|(a, b)| a >= b) {
            drop(guard);
            return Err(NotSorted { at: at + 1 });
        }
        Ok(Self { values: crate::LinearGuard::dismiss(guard) })
    }

    fn find<Q: Ord + ?Sized>(&self, value: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
    {
        self.as_slice().binary_search_by(|held| held.borrow().cmp(value))
    }

    pub fn get<Q: Ord + ?Sized>(&self, value: &Q) -> Option<&K>
    where
        K: Borrow<Q>,
    {
        let at = self.find(value).ok()?;
        self.as_slice().get(at)
    }

    pub(crate) fn contains<Q: Ord + ?Sized>(&self, value: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.find(value).is_ok()
    }

    /// On allocation failure, returns the value and leaves the set unchanged.
    pub fn try_insert(&mut self, value: K) -> Result<bool, Refused<K>> {
        match self.find(&value) {
            Ok(_) => Ok(false),
            Err(at) => Ok(self.values.insert(at, value)).map(|()| true),
        }
    }

    #[track_caller]
    pub fn insert(&mut self, value: K, alloc: Alloc<'_>) -> bool {
        match self.try_insert(value) {
            Ok(inserted) => inserted,
            Err(refused) => fail_in(refused.why, &alloc),
        }
    }

    pub fn remove<Q: Ord + ?Sized>(&mut self, value: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.take(value).is_some()
    }

    pub(crate) fn take<Q: Ord + ?Sized>(&mut self, value: &Q) -> Option<K>
    where
        K: Borrow<Q>,
    {
        let at = self.find(value).ok()?;
        Some(self.values.remove(at))
    }

    pub(crate) fn range<Q: Ord + ?Sized, R: RangeBounds<Q>>(&self, range: R) -> slice::Iter<'_, K>
    where
        K: Borrow<Q>,
    {
        let values = self.as_slice();
        let start = match range.start_bound() {
            Bound::Included(value) => values.partition_point(|held| held.borrow() < value),
            Bound::Excluded(value) => values.partition_point(|held| held.borrow() <= value),
            Bound::Unbounded => 0,
        };
        let end = match range.end_bound() {
            Bound::Included(value) => values.partition_point(|held| held.borrow() <= value),
            Bound::Excluded(value) => values.partition_point(|held| held.borrow() < value),
            Bound::Unbounded => values.len(),
        };
        values.get(start..end).unwrap_or(&[]).iter()
    }
}


impl<K: core::fmt::Debug> core::fmt::Debug for FlatSet<K> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

// =================================================================================================
// Packed<T, K> — zero-stored-allocator variable-width packed byte sequence
// =================================================================================================

/// Zero-stored-allocator variable-width packed sequence of `T: Pack` with optional seek
/// checkpoints every `K` values (`K = 0` disables the checkpoint index). Replaces `Packed<T, A, K>`.
pub(crate) struct Packed<T: Pack, const K: usize = 0> {
    bytes: RawParts<u8, usize>,
    index: RawParts<usize, usize>,
    len: usize,
    _values: PhantomData<fn() -> T>,
}

impl<T: Pack, const K: usize> Packed<T, K> {
    /// Creates an empty `Packed` sequence with zero allocations.
    #[inline]
    pub const fn new() -> Self {
        Self { bytes: RawParts::new(), index: RawParts::new(), len: 0, _values: PhantomData }
    }

    /// Creates an empty `Packed` with room for `bytes` payload bytes and `values` checkpoints.
    pub fn try_with_capacity(bytes: usize, values: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    {
        let mut out = crate::LinearGuard::new(Self::new(), |out| drop(out));
        if out.bytes.needs_to_grow(bytes) {
            // SAFETY: `out.bytes` is empty (no prior block).
            unsafe { out.bytes.try_grow_in(&Global, bytes, true)? };
        }
        if K > 0 {
            let checkpoints = groups_for(values, K);
            if out.index.needs_to_grow(checkpoints) {
                // SAFETY: `out.index` is empty (no prior block).
                unsafe { out.index.try_grow_in(&Global, checkpoints, true)? };
            }
        }
        Ok(crate::LinearGuard::dismiss(out))
    }

    #[inline]
    #[track_caller]
    pub fn with_capacity(bytes: usize, values: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(bytes, values, alloc) {
            Ok(out) => out,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline(always)]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub(crate) fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// Appends `value` packed end-to-end; on allocation refusal nothing changes.
    pub fn try_push(&mut self, value: &T, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
        let next_len = self.len.checked_add(1).ok_or(AllocFailure::CapacityOverflow {
            what: type_name::<T>(), len: self.len, additional: 1,
        })?;
        let size = value.packed_len();
        let checkpoint = K > 0 && self.len % K == 0;
        if self.bytes.needs_to_grow(size) {
            // SAFETY: this buffer was allocated by Global.
            unsafe { self.bytes.try_grow_in(&Global, size, false)? };
        }
        if checkpoint && self.index.needs_to_grow(1) {
            // SAFETY: this buffer was allocated by Global.
            unsafe { self.index.try_grow_in(&Global, 1, false)? };
        }
        let start = self.bytes.len();
        let mut bytes = DropGuard::new(&mut self.bytes, |bytes| bytes.truncate(start));
        // SAFETY: the reservation above ensured space for the entire encoding.
        unsafe { bytes.extend_elem_unchecked(0u8, size) };
        let dst = bytes.as_mut_slice().get_mut(start..).ok_or(AllocFailure::CapacityOverflow {
            what: type_name::<T>(), len: start, additional: size,
        })?;
        value.pack(dst);
        let _ = DropGuard::dismiss(bytes);
        if checkpoint {
            // SAFETY: `self.index` has room for 1 more element.
            unsafe { self.index.push_unchecked(start) };
        }
        self.len = next_len;
        Ok(())
    }

    #[inline]
    #[track_caller]
    pub fn push(&mut self, value: &T, alloc: Alloc<'_>) {
        if let Err(err) = self.try_push(value, alloc) {
            fail_in(err, &alloc);
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.bytes.truncate(0);
        self.index.truncate(0);
        self.len = 0;
    }

    #[inline]
    pub fn iter(&self) -> packed::Iter<'_, T> {
        packed::Iter::new(self.bytes.as_slice(), self.len)
    }

    pub(crate) fn seek(&self, at: usize) -> Option<packed::Iter<'_, T>> {
        if at > self.len {
            return None;
        }
        let (start, skip) = if K == 0 {
            (0, at)
        } else {
            match self.index.as_slice().get(at / K) {
                Some(&start) => (start, at % K),
                None => (self.bytes.len(), 0),
            }
        };
        let first = at - skip;
        let mut iter = packed::Iter::new(self.bytes.as_slice().get(start..)?, self.len - first);
        for _ in 0..skip {
            let _ = iter.next();
        }
        Some(iter)
    }

    pub fn try_clone_in(&self, alloc: Alloc<'_>) -> Result<Self, AllocFailure> {
        let mut bytes = DropGuard::new(RawParts::<u8, usize>::new(), |bytes| {
            // SAFETY: `bytes` was allocated by Global below (or is empty).
            unsafe { bytes.free_in(&Global) };
        });
        if bytes.needs_to_grow(self.bytes.len()) {
            // SAFETY: `bytes` is empty.
            unsafe { bytes.try_grow_in(&Global, self.bytes.len(), true)? };
        }
        // SAFETY: `bytes` has room for `self.bytes.len()` bytes.
        unsafe { bytes.extend_from_slice_unchecked(self.bytes.as_slice()) };

        let mut index = RawParts::<usize, usize>::new();
        if index.needs_to_grow(self.index.len()) {
            // SAFETY: `index` is empty.
            unsafe { index.try_grow_in(&Global, self.index.len(), true)? };
        }
        // SAFETY: `index` has room for `self.index.len()` elements.
        unsafe { index.extend_from_slice_unchecked(self.index.as_slice()) };
        let bytes = DropGuard::dismiss(bytes);
        Ok(Self { bytes, index, len: self.len, _values: PhantomData })
    }

    #[inline]
    #[track_caller]
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(err) => fail_in(err, &alloc),
        }
    }

    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; frees both Global backing blocks.
    #[inline(always)]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

impl<T: Pack, const K: usize> Drop for Packed<T, K> {
    fn drop(&mut self) {
        let bytes = mem::replace(&mut self.bytes, RawParts::new());
        let index = mem::replace(&mut self.index, RawParts::new());
        // SAFETY: both buffers were allocated by Global and contain only plain bytes and indices.
        unsafe {
            bytes.free_in(&Global);
            index.free_in(&Global);
        }
    }
}

impl_container_drop!([T: Pack, const K: usize] Packed<T, K>);

// =================================================================================================
// SharedSegs<T> & Appender<'a, T> — zero-stored-allocator lock-free doubling segmented vector
// =================================================================================================

/// Zero-stored-allocator append-only vector of doubling segments: one [`Appender`] pushes via
/// `using alloc: Alloc<'_>` while any thread reads below the published length lock-free.
/// Replaces [`crate::SharedSegs<T, A>`].
pub struct SharedSegs<T> {
    segs: [AtomicPtr<T>; segs::SEGMENTS],
    len: AtomicUsize,
    appending: AtomicBool,
    _owns: PhantomData<T>,
}

// SAFETY: moving the owner transfers all its values. Shared access across
// threads additionally requires the Sync impl below.
unsafe impl<T: Send> Send for SharedSegs<T> {}
// SAFETY: readers observe `&T` (`T: Sync`), appender inserts from its thread (`T: Send`), and
// every slot below `len` is written before the `Release` publish of `len`.
unsafe impl<T: Send + Sync> Sync for SharedSegs<T> {}

impl<T> SharedSegs<T> {
    /// Creates an empty `SharedSegs` with zero allocations.
    pub fn new() -> Self {
        Self {
            segs: core::array::from_fn(|_| AtomicPtr::new(ptr::null_mut())),
            len: AtomicUsize::new(0),
            appending: AtomicBool::new(false),
            _owns: PhantomData,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len.load(Acquire)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Acquires the unique [`Appender`] if none is currently live.
    pub fn appender(&self) -> Option<Appender<'_, T>> {
        match self.appending.compare_exchange(false, true, Acquire, Relaxed) {
            Ok(_) => Some(Appender { segs: self, len: self.len.load(Relaxed) }),
            Err(_) => None,
        }
    }

    /// Lock-free read of slot `i` if `i < self.len()`.
    #[inline]
    pub fn get(&self, i: usize) -> Option<&T> {
        if i >= self.len.load(Acquire) {
            return None;
        }
        let (s, at) = segs::locate(i);
        let seg = self.segs.get(s)?.load(Relaxed);
        assert!(!seg.is_null(), "cap::SharedSegs: published index has null segment");
        // SAFETY: acquiring len observes both the segment pointer and the
        // initialized slot. Clearing or freeing requires exclusive ownership.
        Some(unsafe { &*seg.add(at) })
    }

    /// Drops all published values and resets length to 0, freeing segments `1..` via `using alloc`
    /// while keeping segment `0` allocated for reuse.
    pub fn clear_keep_first(&mut self, alloc: Alloc<'_>) {
        // Detach `len` and segments `1..` before running any destructor so a panicking `T::drop`
        // can never leave dropped slots published (UAF / double-drop on subsequent read or teardown).
        let len = core::mem::replace(self.len.get_mut(), 0);
        let mut detached = [ptr::null_mut::<T>(); segs::SEGMENTS];
        for (s, (slot, saved)) in self.segs.iter_mut().zip(detached.iter_mut()).enumerate() {
            let seg = *slot.get_mut();
            if seg.is_null() {
                break;
            }
            *saved = seg;
            if s > 0 {
                *slot.get_mut() = ptr::null_mut();
            }
        }
        // SAFETY: exclusive access unpublished all len values. Sequential appends
        // populated a dense prefix of alloc's segments (aligned dangling for
        // ZSTs). Only segment zero remains attached and keep_first retains it.
        unsafe { segs::clear_detached(&detached, len, true, &Global) };
    }

    /// Drops all published values and frees every allocated segment via `using alloc: Alloc<'_>`.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        let _ = alloc;
        drop(self);
    }

    /// Compatibility teardown; drops published values and frees their Global segments.
    #[inline]
    
    pub fn drop_in_bump(self) {
        drop(self);
    }
}

unsafe impl<#[may_dangle] T> Drop for SharedSegs<T> {
    fn drop(&mut self) {
        // SAFETY: exclusive teardown owns the published prefix and all Global segments.
        unsafe {
            segs::drop_and_free(
                self.segs.iter().map(|p| p.load(Relaxed)),
                self.len.load(Relaxed),
                &Global,
            )
        };
    }
}

impl_container_drop!([T] SharedSegs<T>);

/// Unique appender handle for [`SharedSegs<T>`]; releases exclusivity on drop.
pub struct Appender<'a, T> {
    segs: &'a SharedSegs<T>,
    len: usize,
}

impl<T> Appender<'_, T> {
    /// Appends and publishes `value`, allocating a new doubling segment from `using alloc` as needed.
    #[inline]
    pub fn try_push(&mut self, value: T, alloc: Alloc<'_>) -> Result<usize, Refused<T>> {
        let i = self.len;
        let (s, at) = match segs::locate_append::<T>(i) {
            Ok(slot) => slot,
            Err(why) => return Err(Refused { value, why }),
        };
        let Some(slot) = self.segs.segs.get(s) else {
            let why = AllocFailure::CapacityOverflow { what: type_name::<T>(), len: i, additional: 1 };
            return Err(Refused { value, why });
        };
        let mut seg = slot.load(Relaxed);
        if seg.is_null() {
            seg = match segs::allocate_segment::<T, _>(&Global, s, i) {
                Ok(ptr) => ptr.as_ptr(),
                Err(why) => return Err(Refused { value, why }),
            };
            slot.store(seg, Relaxed);
        }
        // SAFETY: locate_append bounds at within the segment (aligned dangling
        // for ZSTs). Only this appender may write the next unpublished slot.
        unsafe { seg.add(at).write(value) };
        self.len = i + 1;
        self.segs.len.store(self.len, Release);
        Ok(i)
    }

    /// [`Self::try_push`], panicking with [`AllocFailure`] on OOM.
    #[inline]
    #[track_caller]
    pub fn push(&mut self, value: T, alloc: Alloc<'_>) -> usize {
        match self.try_push(value, alloc) {
            Ok(i) => i,
            Err(refused) => fail(refused.why),
        }
    }
}

impl<T> Drop for Appender<'_, T> {
    fn drop(&mut self) {
        self.segs.appending.store(false, Release);
    }
}

// =================================================================================================
// Lists<T> — flat CSR ragged rows
// =================================================================================================

/// Ragged rows stored as concatenated items and exclusive `u32` row ends.
///
/// The ends are non-decreasing and never exceed the number of initialized items.
/// An open row may append items beyond the last committed end.
// #[blaze::holds]
pub struct Lists<T> {
    items: CompactVec<T>,
    ends: CompactVec<u32>,
}


impl<T> Lists<T> {
    /// Creates an empty list of rows without allocating.
    #[inline]
    pub const fn new() -> Self {
        Self { items: CompactVec::new(), ends: CompactVec::new() }
    }

    /// Creates an empty list with room for `rows` rows and `items` total elements.
    pub fn try_with_capacity(rows: usize, items: usize, alloc: Alloc<'_>) -> Result<Self, AllocFailure>
    {
        let items = <CompactVec<_> as crate::cap::TryAlloc>::try_reserved(items)?;
        let guard = crate::LinearGuard::new(items, |items| drop(items));
        let ends = <CompactVec<_> as crate::cap::TryAlloc>::try_reserved(rows)?;
        Ok(Self { items: crate::LinearGuard::dismiss(guard), ends })
    }

    /// Creates an empty list with the requested capacity, panicking on overflow or OOM.
    #[track_caller]
    pub fn with_capacity(rows: usize, items: usize, alloc: Alloc<'_>) -> Self {
        match Self::try_with_capacity(rows, items, alloc) {
            Ok(lists) => lists,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    /// Number of committed rows.
    #[inline]
    pub fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Number of items across committed rows.
    #[inline]
    pub fn items_len(&self) -> usize {
        self.ends.last().map_or(0, |&end| Cast::<u32, usize>::widen(end))
    }

    #[inline]
    pub(crate) fn items(&self) -> &[T] {
        let len = self.items_len();
        self.items.as_slice().get(..len)
            .unwrap_or_else(|| out_of_bounds("Lists::items", len, self.items.len()))
    }

    #[inline]
    pub(crate) fn items_mut( &mut self) -> &mut [T] {
        let len = self.items_len();
        let available = self.items.len();
        self.items.as_mut_slice().get_mut(..len)
            .unwrap_or_else(|| out_of_bounds("Lists::items_mut", len, available))
    }

    #[inline]
    pub(crate) fn ends(&self) -> &[u32] {
        self.ends.as_slice()
    }

    /// Returns the row at `row`, if present.
    #[inline]
    pub fn get(&self, row: usize) -> Option<&[T]> {
        let end = Cast::<u32, usize>::widen(*self.ends.get(row)?);
        let start = if row == 0 { 0 } else { Cast::<u32, usize>::widen(*self.ends.get(row - 1)?) };
        self.items.as_slice().get(start..end)
    }

    /// Returns the row at `row`, panicking if the index is out of bounds.
    #[inline]
    #[track_caller]
    pub fn row(&self, row: usize) -> &[T] {
        match self.get(row) {
            Some(items) => items,
            None => out_of_bounds("Lists::row", row, self.len()),
        }
    }

    #[inline]
    pub fn iter(&self) -> crate::lists::Iter<'_, T> {
        crate::lists::Iter::over(self.items(), self.ends())
    }

    /// Appends a row from an iterator. The row is committed after all items have been appended.
    pub(crate) fn try_push_row(
        &mut self,
        items: impl IntoIterator<Item = T>
    ) -> Result<usize, AllocFailure> {
        self.ends.try_reserve(1)?;
        let row = self.open_row();
        row.lists.items.extend(items);
        row.try_finish()
    }

    #[track_caller]
    pub fn push_row(&mut self, items: impl IntoIterator<Item = T>, alloc: Alloc<'_>) -> usize {
        match self.try_push_row(items) {
            Ok(row) => row,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    /// Appends a row cloned from a slice.
    pub(crate) fn try_push_slice(&mut self, items: &[T]) -> Result<usize, AllocFailure>
    where
        T: Clone,
    {
        self.ends.try_reserve(1)?;
        let mut row = self.open_row();
        row.try_extend_from_slice(items)?;
        row.try_finish()
    }

    #[track_caller]
    pub fn push_slice(&mut self, items: &[T], alloc: Alloc<'_>) -> usize
    where
        T: Clone,
    {
        match self.try_push_slice(items) {
            Ok(row) => row,
            Err(failure) => fail_in(failure, &alloc),
        }
    }

    /// Starts appending a row without allocating. Finish the row to publish it, or drop it
    /// to roll back the appended items.
    #[inline]
    pub(crate) fn open_row( &mut self) -> OpenRow<'_, T> {
        self.discard_unfinished_row();
        OpenRow { lists: self }
    }

    #[inline]
    fn discard_unfinished_row(&mut self) {
        let committed_len = self.items_len();
        self.items.truncate(committed_len);
    }

    /// Drops all items and clears all rows, retaining both backing buffers.
    pub fn clear(&mut self) {
        self.ends.clear();
        self.items.clear();
    }

    /// Drops all items and releases both backing buffers.
    #[inline]
    
    pub fn free(self, alloc: Alloc<'_>) {
        drop(self);
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for Lists<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// An unfinished row. Dropping it rolls back any uncommitted items.
#[must_use]
pub(crate) struct OpenRow<'a, T> {
    lists: &'a mut Lists<T>,
}

impl<T> OpenRow<'_, T> {
    #[inline]
    pub fn len(&self) -> usize {
        self.lists.items.len() - self.lists.items_len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn try_push(
         &mut self,
         item: T
    ) -> Result<(), Refused<T>> {
        Ok(self.lists.items.push(item))
    }

    #[inline]
    #[track_caller]
    pub fn push( &mut self,  item: T)
    {
        self.lists.items.push(item);
    }

    #[inline]
    pub fn try_extend_from_slice(&mut self, items: &[T]) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        self.lists.items.try_extend_from_slice(items)
    }

    #[inline]
    #[track_caller]
    pub fn extend_from_slice(&mut self, items: &[T])
    where
        T: Clone,
    {
        self.lists.items.extend_from_slice(items);
    }

    /// Commits the row and returns its index. Rolls it back if publishing the row end fails.
    #[inline]
    
    pub(crate) fn try_finish(self) -> Result<usize, AllocFailure> {
        let row = self.lists.len();
        let len = self.lists.items.len();
        let end = u32::try_from(len).map_err(|_| AllocFailure::CapacityOverflow { what: "Lists items", len, additional: 0 })?;
        self.lists.ends.push(end);
        Ok(row)
    }

    #[inline]
    #[track_caller]
    
    pub(crate) fn finish(self, alloc: Alloc<'_>) -> usize {
        match self.try_finish() {
            Ok(row) => row,
            Err(failure) => fail_in(failure, &alloc),
        }
    }
}

impl<T> Drop for OpenRow<'_, T> {
    #[inline]
    fn drop(&mut self) {
        self.lists.discard_unfinished_row();
    }
}

// =================================================================================================
// ByteCursor<'a> — zero-stored-allocator byte append cursor over `&'a mut cap::Vec<u8>`
// =================================================================================================

/// Safe, zero-pre-zeroing append cursor over a zero-stored-allocator [`Vec<u8>`].
/// Replaces [`crate::ByteCursor<'a, A>`].
pub(crate) struct ByteCursor<'a> {
    vec: &'a mut Vec<u8>,
}

impl<'a> ByteCursor<'a> {
    /// Opens a [`ByteCursor`] appending at the current end of `vec`.
    #[inline]
    pub fn new(vec: &'a mut Vec<u8>) -> Self {
        Self { vec }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.vec.len()
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.vec.is_empty()
    }

    #[inline(always)]
    pub(crate) fn cap(&self) -> usize {
        self.vec.capacity()
    }

    #[inline(always)]
    pub(crate) fn spare(&self) -> usize {
        self.vec.capacity() - self.vec.len()
    }

    #[inline(always)]
    pub fn as_slice(&self) -> &[u8] {
        self.vec.as_slice()
    }

    #[inline(always)]
    pub fn try_reserve(&mut self, additional: usize, alloc: Alloc<'_>) -> Result<(), AllocFailure>
    {
        let _ = alloc;
        Ok(self.vec.try_reserve(additional)?)
    }

    #[inline(always)]
    #[track_caller]
    pub fn reserve(&mut self, additional: usize, alloc: Alloc<'_>) {
        let _ = alloc;
        self.vec.reserve(additional);
    }

    /// Appends a single byte if at least 1 spare byte is available without allocating.
    #[inline(always)]
    pub(crate) fn push_within_cap(&mut self, byte: u8) -> bool {
        if self.vec.len() >= self.vec.capacity() {
            return false;
        }
        // SAFETY: The exclusive cursor has one spare slot at len, checked above.
        self.vec.push(byte);
        true
    }

    /// Appends a single byte, reserving from `using alloc: Alloc<'_>` if needed.
    #[inline(always)]
    pub fn try_push(&mut self, byte: u8) -> Result<(), AllocFailure> {
        self.vec.push(byte);
        Ok(())
    }

    #[inline(always)]
    #[track_caller]
    pub fn push(&mut self, byte: u8, alloc: Alloc<'_>) {
        let _ = alloc;
        self.vec.push(byte);
    }

    /// Appends `bytes` if enough spare capacity is already reserved without allocating.
    #[inline(always)]
    pub(crate) fn write_array_within_cap<const N: usize>(&mut self, bytes: [u8; N]) -> bool {
        if N > self.spare() {
            return false;
        }
        // SAFETY: N fits in the spare tail and the local array is disjoint from it.
        self.vec.extend_from_slice(&bytes);
        true
    }

    /// Appends all bytes of `src`, reserving from `using alloc: Alloc<'_>` if needed.
    #[inline(always)]
    pub(crate) fn try_write_slice(&mut self, src: &[u8]) -> Result<(), AllocFailure>
    {
        self.vec.try_extend_from_slice(src)
    }

    #[inline(always)]
    #[track_caller]
    pub(crate) fn write_slice(&mut self, src: &[u8], alloc: Alloc<'_>) {
        let _ = alloc;
        self.vec.extend_from_slice(src);
    }

    /// Appends `count` copies of `byte`, reserving from `using alloc: Alloc<'_>` if needed.
    #[inline]
    pub(crate) fn try_fill_bytes(&mut self, byte: u8, count: usize) -> Result<(), AllocFailure>
    {
        let len = self.vec.len();
        let end = len.checked_add(count).ok_or(AllocFailure::CapacityOverflow {
            what: type_name::<u8>(), len, additional: count,
        })?;
        self.vec.try_resize(end, byte)
    }

    /// Copies an LZ77 back-reference of `match_len` bytes from `self.len() - offset` into spare
    /// capacity without allocating.
    #[inline]
    pub(crate) fn copy_match_within_cap(&mut self, offset: usize, match_len: usize) -> bool {
        if offset == 0 || offset > self.vec.len() || match_len > self.spare() {
            return false;
        }
        let mut remaining = match_len;
        while remaining > 0 {
            let cur_len = self.vec.len();
            let src_start = cur_len - offset;
            let step = remaining.min(offset);
            let base = self.vec.as_mut_ptr();
            // SAFETY: Each step reads only initialized bytes (step <= offset <=
            // cur_len) and writes to disjoint spare slots (step <= remaining).
            // Publish those bytes before using them as a source in the next step.
            unsafe {
                ptr::copy_nonoverlapping(base.add(src_start), base.add(cur_len), step);
                self.vec.set_len(cur_len + step);
            }
            remaining -= step;
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::cap::BTreeMapCompat;
    use core::str::FromStr;
    use core::mem::size_of;

    use crate::{
        Alloc, Erased, FixedVec, Inline, Provide,
        cap::{Box, CompactVec, SmallVec, String, Vec, VecIdx},
        testing::{Counting, heap},
    };

    #[track_caller]
    pub(crate) fn require_success<T, E: core::fmt::Debug>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("ownership check failed: {error:?}"),
        }
    }

    #[test]
    fn indexed_elements_shorten_and_dangling_pointers_keep_alignment() {
        fn shorten<'s, 'l: 's, I: crate::LenIdx>(v: &'s VecIdx<&'l &'l u8, I>) -> &'s VecIdx<&'s &'s u8, I> {
            v
        }

        #[repr(align(256))]
        struct Aligned;

        fn check<I: crate::LenIdx>(alloc: Alloc<'_>) {
            let mut refs = VecIdx::<&'static &'static u8, I>::new();
            refs.push(&&7, alloc);
            assert_eq!(**shorten(&refs)[0], 7);
            refs.free(alloc);

            let mut aligned = VecIdx::<Aligned, I>::new();
            assert_eq!(aligned.as_ptr().addr() % core::mem::align_of::<Aligned>(), 0);
            aligned.push(Aligned, alloc);
            assert_eq!(aligned.as_ptr().addr() % core::mem::align_of::<Aligned>(), 0);
            aligned.free(alloc);
        }

        { let alloc = heap().alloc();
            check::<u16>(alloc);
            check::<u32>(alloc);
            check::<usize>(alloc);
        }
    }

    #[test]
    fn cap_flat_map_and_set_roundtrip() {
        use crate::cap::{FlatMap, FlatSet};

        assert_eq!(size_of::<FlatMap<u32, u32>>(), size_of::<CompactVec<(u32, u32)>>());
        assert_eq!(size_of::<FlatSet<u32>>(), size_of::<CompactVec<u32>>());

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        {
            let entries = <[_]>::to_vec(&[(1, 10), (3, 30)]);
            let mut map = match FlatMap::from_sorted(entries, handle) {
                Ok(map) => map,
                Err(error) => panic!("{error}"),
            };
            assert_eq!(require_success(map.try_insert(2, 20)), None);
            assert_eq!(map.insert(2, 21, handle), Some(20));
            let Some(value) = map.get_mut(&1) else { panic!("missing key 1") };
            *value += 1;
            assert_eq!(map.range(1..3).last(), Some((&2, &21)));
            map.retain(|key, value| {
                *value += 1;
                *key != 2
            });
            assert_eq!(map.as_slice(), &[(1, 12), (3, 31)]);
            assert_eq!(map.pop_first(), Some((1, 12)));
            drop(map.into_vec());

            let mut set = FlatSet::with_capacity(2);
            assert!(require_success(set.try_insert(3)));
            assert!(set.insert(1, handle));
            assert!(set.insert(2, handle));
            assert!(!set.insert(2, handle));
            assert_eq!(set.range(2..=3).next(), Some(&2));
            assert!(set.remove(&1));
            assert_eq!(set.pop_last(), Some(3));
            assert_eq!(set.as_slice(), &[2]);
            drop(set);

            let entries = <[_]>::to_vec(&[(2, 20), (1, 10)]);
            match FlatMap::from_sorted(entries, handle) {
                Err(error) => assert_eq!(error.at, 1),
                Ok(map) => {
                    map.free();
                    panic!("out-of-order map entries were accepted");
                }
            }
            let values = <[_]>::to_vec(&[1, 1]);
            match FlatSet::from_sorted(values, handle) {
                Err(error) => assert_eq!(error.at, 1),
                Ok(set) => {
                    set.free();
                    panic!("duplicate set values were accepted");
                }
            }
        };
        counting.assert_empty();
    }

    #[test]
    fn cap_flat_map_and_set_bump_drop_elision() {
        use crate::cap::{FlatMap, FlatSet};

        let mut inline = Inline::<1024>::new();
        {
            let erased = Erased::new(&inline);
            let bump = erased.bump();
            let map = { let alloc = erased.handle();
                let mut map = FlatMap::new();
                assert_eq!(map.insert(3, 5, alloc), None);
                map
            };
            let set = { let alloc = erased.handle();
                match FlatSet::from_sorted(<[_]>::to_vec(&[2, 4]), alloc) {
                    Ok(set) => set,
                    Err(error) => panic!("{error}"),
                }
            };
            drop(map);
            drop(set);
        }
        inline.reset();
    }

    #[test]
    fn cap_packed_columns_keep_tails_clear_and_free_storage() {
        use crate::cap::{BitCol, SmallTagCol};

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        {
            let mut bits = BitCol::from_elem(true, 130, handle);
            assert_eq!(bits.words(), &[u64::MAX, u64::MAX, 3]);
            bits.truncate(65);
            bits.set(63, false);
            bits.reserve(64, handle);
            assert!(bits.capacity() >= 129);
            bits.push(false, handle);
            bits.push(true, handle);
            assert!(bits.ones().eq((0..63).chain([64, 66])));
            assert_eq!(bits.count_ones(), 65);
            assert_eq!(bits.pop(), Some(true));
            assert_eq!(bits.get(66), None);
            drop(bits);

            let mut tags = SmallTagCol::<2>::with_capacity(33, handle);
            for i in 0u8..33 {
                tags.push(i % 4, handle);
            }
            tags.set(32, 3);
            assert_eq!(tags.words()[1], 3);
            tags.reserve(33, handle);
            assert!(tags.capacity() >= 66);
            tags.truncate(31);
            tags.push(0, handle);
            assert_eq!(tags.get(31), Some(0));
            assert_eq!(tags.pop(), Some(0));
            tags.clear();
            assert!(tags.words().is_empty());
            tags.free();
        };
        counting.assert_empty();
    }

    #[test]
    fn cap_packed_columns_drop_in_bump() {
        use crate::cap::{BitCol, SmallTagCol};

        let mut inline = Inline::<1024>::new();
        {
            let erased = Erased::new(&inline);
            let (bits, tags) = { let alloc = erased.handle();
                let bits = BitCol::from_elem(false, 65, alloc);
                let mut tags = SmallTagCol::<4>::new();
                tags.push(15, alloc);
                (bits, tags)
            };
            drop(bits);
            drop(tags);
        }
        inline.reset();
    }

    #[test]
    fn cap_buckets_scatter_finish_and_abort() {
        use super::{BucketWriter, Buckets};
        use crate::BucketCounts;

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let drops = core::cell::Cell::new(0);
        { let alloc = erased.handle();
            let mut buckets = Buckets::<_, 3>::from_tagged_slice(&[(2, 4), (0, 1), (2, 5)], alloc);
            assert_eq!(buckets.ends(), &[1, 1, 3]);
            assert_eq!(buckets.iter().next_back(), Some(&[4, 5][..]));
            buckets.bucket_mut(2)[0] = 3;
            assert_eq!(buckets.as_slice(), &[1, 3, 5]);
            buckets.free(alloc);

            let mut writer = BucketWriter::begin(BucketCounts::from_array([1, 0, 2]), alloc);
            writer.push(2, 5);
            let mut writer = match writer.try_finish() {
                Err(writer) => writer,
                Ok(buckets) => {
                    buckets.free(alloc);
                    panic!("incomplete writer was sealed");
                }
            };
            writer.push(0, 1);
            writer.push(2, 6);
            assert!(writer.is_complete());
            let buckets = writer.finish(alloc);
            assert_eq!(buckets.bucket(2), &[5, 6]);
            buckets.free(alloc);

            let mut writer = BucketWriter::begin(BucketCounts::from_array([2, 2]), alloc);
            writer.push(0, CountDrop(&drops));
            writer.push(1, CountDrop(&drops));
            writer.abort(alloc);

            match BucketWriter::<u8, 2>::try_begin(BucketCounts::from_array([u32::MAX, 1]), alloc) {
                Err(crate::AllocFailure::CapacityOverflow { .. }) => {}
                Err(failure) => panic!("unexpected failure: {failure:?}"),
                Ok(writer) => {
                    writer.abort(alloc);
                    panic!("overflowing bucket counts were accepted");
                }
            }
        };
        assert_eq!(drops.get(), 2);
        counting.assert_empty();
    }

    #[test]
    fn cap_buckets_bump_drop_elision() {
        use super::{BucketWriter, Buckets};
        use crate::BucketCounts;

        let mut inline = Inline::<1024>::new();
        let drops = core::cell::Cell::new(0);
        {
            let erased = Erased::new(&inline);
            let bump = erased.bump();
            let (buckets, writer) = { let alloc = erased.handle();
                let buckets = Buckets::<_, 2>::from_tagged_slice(&[(1, 42u64)], alloc);
                let mut writer = BucketWriter::begin(BucketCounts::from_array([1, 2]), alloc);
                writer.push(1, CountDrop(&drops));
                (buckets, writer)
            };
            drop(buckets);
            drop(writer);
        }
        assert_eq!(drops.get(), 1);
        inline.reset();
    }

    fn build_msg() -> Vec<u8> {
        let mut v = Vec::with_capacity(64);
        v.push(1);
        v.push(2);
        v.extend_from_slice(&[3, 4, 5]);
        v
    }

    fn build_greeting(who: &str) -> String {
        let mut s = String::with_capacity(16);
        s.push_str("hello, ");
        s.push_str(who);
        s.push('!');
        s
    }

    fn run_vec_roundtrip() -> (bool, bool, bool, bool, u8) {
        let mut v = build_msg();
        let ok0 = v.as_slice() == [1, 2, 3, 4, 5];
        v.insert(0, 0);
        let ok1 = v.as_slice() == [0, 1, 2, 3, 4, 5];
        let removed = v.remove(1);
        let ok2 = v.as_slice() == [0, 2, 3, 4, 5];
        v.resize(8, 9);
        let ok3 = v.as_slice() == [0, 2, 3, 4, 5, 9, 9, 9];
        drop(v);
        (ok0, ok1, ok2, ok3, removed)
    }

    fn run_vec_clone_roundtrip() -> bool {
        let v = <[_]>::to_vec(&[10u32, 20, 30]);
        let ok = v.as_slice() == [10, 20, 30];
        drop(v);
        ok
    }

    fn run_string_roundtrip() -> (bool, bool) {
        let mut s = build_greeting("blaze");
        let ok0 = s.as_str() == "hello, blaze!";
        s.truncate(5);
        let ok1 = s.as_str() == "hello";
        drop(s);
        (ok0, ok1)
    }

    fn run_box_roundtrip(alloc: Alloc<'_>) -> (u64, u64) {
        let b = Box::new(42u64, alloc);
        let deref_val = *b;
        let inner = b.into_inner(alloc);
        (deref_val, inner)
    }

    fn run_inline_arena_growth() -> (usize, u8, u8) {
        let mut v = build_msg();
        for i in 6u8..=40 {
            v.push(i);
        }
        let summary = (v.len(), v[0], v[39]);
        drop(v);
        summary
    }

    fn run_fallible_growth() -> Result<usize, crate::AllocFailure> {
        let mut v = Vec::<u32>::new();
        if let Err(why) = v.try_reserve_exact(4) {
            drop(v);
            return Err(why.into());
        }
        for i in 0..32u32 {
            v.push(i);
        }
        let n = v.len();
        drop(v);
        Ok(n)
    }

    #[test]
    fn cap_vec_dedup_releases_only_adjacent_repeats() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let cx = erased.handle();
        {
            let mut names = CompactVec::<&str>::new();
            names.dedup();
            assert!(names.is_empty());
            names.extend_from_slice(&["a", "a", "b", "a"]);
            names.dedup();
            assert_eq!(names.as_slice(), &["a", "b", "a"]);
            drop(names);

            let mut values = Vec::<String>::new();
            for name in ["a", "a", "b", "b", "b", "a", "c", "c"] {
                values.push(String::from(name));
            }
            values.dedup();
            assert_eq!(values.len(), 4);
            for (value, expected) in values.iter().zip(["a", "b", "a", "c"]) {
                assert_eq!(value.as_str(), expected);
            }
            drop(values);
        }
        counting.assert_empty();
    }

    #[test]
    fn cap_vec_string_box_using_alloc_zero_leaks() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let (vec_res, clone_ok, str_res, box_res) = { let alloc = erased.provide();
            (run_vec_roundtrip(), run_vec_clone_roundtrip(), run_string_roundtrip(), run_box_roundtrip(alloc))
        };
        assert_eq!(vec_res, (true, true, true, true, 1));
        assert!(clone_ok);
        assert_eq!(str_res, (true, true));
        assert_eq!(box_res, (42, 42));
        assert_eq!(counting.live_bytes(), 0);

        // Also exercise `with_alloc` scoped binding helper.
        let (vec_res2, str_res2, box_res2) = crate::with_alloc(&erased, |a| {
            (run_vec_roundtrip(), run_string_roundtrip(), run_box_roundtrip(a))
        });
        assert_eq!(vec_res2, (true, true, true, true, 1));
        assert_eq!(str_res2, (true, true));
        assert_eq!(box_res2, (42, 42));
        assert_eq!(counting.live_bytes(), 0);
    }

    struct CustomLinearHandle {
        id: u32,
        _meta: [u64; 3],
    }

    impl CustomLinearHandle {
        const fn new(id: u32) -> Self {
            Self { id, _meta: [0; 3] }
        }
    }

    struct HandleRegistry {
        closed: FixedVec<u32, 16>,
    }

    impl HandleRegistry {
        const fn new() -> Self {
            Self { closed: FixedVec::new() }
        }
    }

    struct LinearZst;

    struct SharedLinearHandle {
        id: u32,
        _meta: [u64; 3],
    }

    impl SharedLinearHandle {
        const fn new(id: u32) -> Self {
            Self { id, _meta: [0; 3] }
        }
    }

    struct SharedLog {
        count: core::cell::Cell<u32>,
        weighted_order: core::cell::Cell<u32>,
    }

    impl SharedLog {
        const fn new() -> Self {
            Self { count: core::cell::Cell::new(0), weighted_order: core::cell::Cell::new(0) }
        }
    }

    fn build_nested_vec_u32() -> Vec<Vec<u32>> {
        let mut outer: Vec<Vec<u32>> = Vec::with_capacity(4);
        for row in 0..4u32 {
            let mut inner: Vec<u32> = Vec::with_capacity(8);
            for col in 0..=row {
                inner.push(row * 10 + col);
            }
            outer.push(inner);
        }
        outer
    }

    fn build_nested_strings() -> CompactVec<String> {
        let mut names: CompactVec<String> = CompactVec::with_capacity(3);
        names.push(String::from("alpha"));
        names.push(String::from("beta"));
        names.push(String::from("gamma"));
        names
    }

    fn build_nested_boxes(alloc: Alloc<'_>) -> Vec<Box<u64>> {
        let mut items: Vec<Box<u64>> = Vec::new();
        for k in 1..=3u64 {
            items.push(Box::new(k * 10, alloc));
        }
        items
    }

    fn run_nested_boxes_drop_with_alloc(alloc: Alloc<'_>) -> u64 {
        let boxed = build_nested_boxes(alloc);
        let sum = *boxed[0] + *boxed[1] + *boxed[2];
        drop(boxed);
        sum
    }

    fn run_box_of_vec_into_inner(alloc: Alloc<'_>) -> u32 {
        let inner = <[_]>::to_vec(&[3u32, 6, 9]);
        let b = Box::new(inner, alloc);
        let sum: u32 = b.iter().copied().sum();
        drop(b.into_inner(alloc));
        sum
    }

    fn run_fallible_nested_vec(alloc: Alloc<'_>) -> Result<usize, crate::AllocFailure> {
        let mut outer: Vec<Vec<u32>> = Vec::new();
        for row in 0..3u32 {
            let mut inner: Vec<u32> = Vec::new();
            for col in 0..4u32 {
                inner.push(row * 10 + col);
            }
            outer.push(inner);
        }
        let total = outer.len();
        drop(outer);
        Ok(total)
    }

    fn run_nested_vec_alloc_elems(alloc: Alloc<'_>) -> (usize, u32) {
        let outer = build_nested_vec_u32();
        let outer_len = outer.len();
        let row3_sum: u32 = outer[3].iter().copied().sum();
        drop(outer);
        (outer_len, row3_sum)
    }

    fn run_nested_strings_alloc_elems(alloc: Alloc<'_>) -> bool {
        let names = build_nested_strings();
        let second_ok = names[1].as_str() == "beta" && names.len() == 3;
        drop(names);
        second_ok
    }

    fn run_custom_handles_reverse_drop(registry: &mut HandleRegistry) -> usize {
        let mut handles: Vec<CustomLinearHandle> = Vec::with_capacity(4);
        handles.push(CustomLinearHandle::new(10));
        handles.push(CustomLinearHandle::new(20));
        handles.push(CustomLinearHandle::new(30));
        let n = handles.len();
        handles.into_iter().rev().for_each(|elem| {
            registry.closed.push(elem.id).expect("handle registry capacity");
        });
        n
    }

    fn run_shared_handles_reverse_drop(log: &SharedLog) {
        let mut handles: SmallVec<SharedLinearHandle> = SmallVec::new();
        handles.push(SharedLinearHandle::new(1));
        handles.push(SharedLinearHandle::new(2));
        handles.push(SharedLinearHandle::new(3));
        handles.into_iter().rev().for_each(|elem| {
            log.count.set(log.count.get() + 1);
            log.weighted_order.set(log.weighted_order.get() * 10 + elem.id);
        });
    }

    fn run_empty_and_zst_linear_handles(empty_reg: &mut HandleRegistry, zst_drops: &mut u32) {
        let empty: Vec<CustomLinearHandle> = Vec::new();
        empty.into_iter().rev().for_each(|elem| drop(elem));

        let mut zsts: Vec<LinearZst> = Vec::new();
        for _ in 0..3 {
            zsts.push(LinearZst);
        }
        zsts.into_iter().rev().for_each(|_| *zst_drops += 1);
    }

    #[test]
    fn cap_nested_vec_and_string_drop_with_alloc_elems_zero_leaks() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);

        let (outer_len, row3_sum) = { let alloc = erased.provide();
            run_nested_vec_alloc_elems(alloc)
        };
        assert_eq!(outer_len, 4);
        assert_eq!(row3_sum, 30 + 31 + 32 + 33);
        counting.assert_empty();

        let second = { let alloc = erased.provide();
            run_nested_strings_alloc_elems(alloc)
        };
        assert!(second);
        counting.assert_empty();

        let (box_u64_sum, box_vec_sum) = { let alloc = erased.provide();
            (run_nested_boxes_drop_with_alloc(alloc), run_box_of_vec_into_inner(alloc))
        };
        assert_eq!(box_u64_sum, 60);
        assert_eq!(box_vec_sum, 3 + 6 + 9);
        counting.assert_empty();
    }

    #[test]
    fn cap_custom_handles_reverse_teardown_zero_leaks() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);

        // Exclusive registry receives each handle in reverse order.
        let mut registry = HandleRegistry::new();
        let n = { let alloc = erased.provide();
            run_custom_handles_reverse_drop(&mut registry)
        };
        assert_eq!(n, 3);
        assert_eq!(registry.closed.as_slice(), &[30, 20, 10]);
        counting.assert_empty();

        // Shared log receives each handle in reverse order.
        let log = SharedLog::new();
        { let alloc = erased.provide();
            run_shared_handles_reverse_drop(&log);
        };
        assert_eq!(log.count.get(), 3);
        assert_eq!(log.weighted_order.get(), 321);
        counting.assert_empty();

        // Empty and ZST linear elements tear down cleanly with zero allocations.
        let mut empty_reg = HandleRegistry::new();
        let mut zst_drops = 0u32;
        { let alloc = erased.provide();
            run_empty_and_zst_linear_handles(&mut empty_reg, &mut zst_drops);
        };
        assert!(empty_reg.closed.is_empty());
        assert_eq!(zst_drops, 3);
        counting.assert_empty();
    }

    // ---------------------------------------------------------------------------------------------
    // Wave 2 complete `cap` container tests (creation, growth, DropWith, BumpAlloc elision)
    // ---------------------------------------------------------------------------------------------

    struct CountDrop<'a>(&'a core::cell::Cell<u32>);

    impl Drop for CountDrop<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    #[test]
    fn cap_lists_open_and_committed_rows_leave_no_leaks() {
        use crate::cap::Lists;

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        { let alloc = erased.handle();
            let mut lists = Lists::with_capacity(2, 4, alloc);
            assert_eq!(lists.push_slice(&[1u32, 2], alloc), 0);
            assert_eq!(lists.push_row([], alloc), 1);
            {
                let mut row = lists.open_row();
                assert!(row.is_empty());
                require_success(row.try_push(3));
                row.extend_from_slice(&[4, 5]);
                assert_eq!(row.len(), 3);
                assert_eq!(require_success(row.try_finish()), 2);
            }
            {
                let mut unfinished = lists.open_row();
                unfinished.push(6);
            }
            assert_eq!(lists.ends(), &[2, 2, 5]);
            assert_eq!(lists.row(0), &[1, 2]);
            assert_eq!(lists.get(3), None);
            assert_eq!(lists.iter().next_back(), Some(&[3, 4, 5][..]));
            lists.items_mut()[0] = 9;
            assert_eq!(lists.items(), &[9, 2, 3, 4, 5]);
            lists.clear();
            assert!(lists.is_empty());
            assert!(lists.items().is_empty());
            lists.free(alloc);

            let mut nested = Lists::new();
            let mut row = nested.open_row();
            row.push(<[_]>::to_vec(&[7u32, 8]));
            assert_eq!(row.finish(alloc), 0);
            assert_eq!(nested.row(0)[0].as_slice(), &[7, 8]);
            let Lists { items, ends } = nested;
            drop(items);
            drop(ends);
        };
        counting.assert_empty();
    }

    fn run_raw_buf_roundtrip(alloc: Alloc<'_>) -> (usize, usize) {
        let mut buf = crate::cap::RawBuf::<u64>::with_capacity(4, alloc);
        let cap0 = buf.capacity();
        buf.reserve(cap0, 12, alloc);
        let cap1 = buf.capacity();
        buf.shrink_to(8, alloc);
        let cap2 = buf.capacity();
        buf.free(alloc);
        (cap0, cap1.min(cap2) + (cap1 - cap2))
    }

    #[test]
    fn cap_raw_buf_growth_drop_with_and_bump_elision() {
        {
            let counting = Counting::new(heap().alloc());
            let erased = Erased::new(&counting);
            let handle = erased.handle();
            let (cap0, cap1) = {
                run_raw_buf_roundtrip(handle)
            };
            assert_eq!(cap0, 4);
            assert!(cap1 >= 16);
            counting.assert_empty();

            // DropWith<Alloc> frees all bytes.
            let buf = {
                crate::cap::RawBuf::<u32>::with_capacity(16, handle)
            };
            drop(buf);
            counting.assert_empty();
        }

        // BumpAlloc drop_with performs 0 deallocations.
        let mut inline = Inline::<512>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let b = { let alloc = erased_bump.handle();
                crate::cap::RawBuf::<u64>::with_capacity(8, alloc)
            };
            drop(b);
        }
        inline.reset();
        assert_eq!(inline.used(), 0);
    }

    fn run_soa_roundtrip(alloc: Alloc<'_>) -> (usize, u64, u32) {
        let mut soa = crate::cap::Soa::<(u64, u32, u8)>::with_capacity(2, alloc);
        for i in 0u8..32 {
            soa.push((u64::from(i) * 10, u32::from(i), i % 7), alloc);
        }
        soa.insert_shift(0, (999, 77, 1), alloc);
        let popped = soa.remove_shift(0);
        assert_eq!(popped, (999, 77, 1));
        let col0_sum: u64 = soa.column::<0>().iter().copied().sum();
        let Some(&col1_last) = soa.column::<1>().last() else { panic!("empty SoA column") };
        let cloned = soa.clone_in(alloc);
        assert_eq!(cloned.len(), soa.len());
        cloned.free(alloc);
        soa.shrink_to_fit(alloc);
        let len = soa.len();
        soa.free(alloc);
        (len, col0_sum, col1_last)
    }

    fn build_soa_drops<'a>(drops: &'a core::cell::Cell<u32>, n: u32, alloc: Alloc<'_>) -> crate::cap::Soa<(u32, CountDrop<'a>)>
    {
        let mut s = crate::cap::Soa::new();
        for i in 0..n {
            s.push((i, CountDrop(drops)), alloc);
        }
        s
    }

    #[test]
    fn cap_soa_growth_drop_with_and_bump_elision() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let (len, sum, last) = {
            run_soa_roundtrip(handle)
        };
        assert_eq!(len, 32);
        assert_eq!(sum, (0u64..32).map(|i| i * 10).sum::<u64>());
        assert_eq!(last, 31);
        counting.assert_empty();

        // DropWith<Alloc> runs destructors and frees slab.
        let drops = core::cell::Cell::new(0u32);
        let soa = {
            build_soa_drops(&drops, 10, handle)
        };
        assert_eq!(drops.get(), 0);
        drop(soa);
        assert_eq!(drops.get(), 10);
        counting.assert_empty();
    }

    #[test]
    fn cap_soa_bump_drop_elision() {
        let mut inline = Inline::<2048>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let copy_soa = { let alloc = erased_bump.handle();
                crate::cap::Soa::<(u64, u32)>::from_elem((7, 3), 16, alloc)
            };
            drop(copy_soa);

            let drop_count = core::cell::Cell::new(0u32);
            let drop_soa = { let alloc = erased_bump.handle();
                build_soa_drops(&drop_count, 5, alloc)
            };
            drop(drop_soa);
            assert_eq!(drop_count.get(), 5);
        }
        inline.reset();
        assert_eq!(inline.used(), 0);
    }

    fn run_deque_roundtrip(alloc: Alloc<'_>) -> (usize, i32, i32) {
        let mut q = crate::cap::VecDeque::<i32>::with_capacity(2, alloc);
        for i in 0..20 {
            q.push_back(i, alloc);
            q.push_front(-i - 1, alloc);
        }
        let Some(first) = q.pop_front() else { panic!("missing front element") };
        let Some(last) = q.pop_back() else { panic!("missing back element") };
        assert_eq!(q.iter().count(), q.len());
        let len = q.len();
        q.free(alloc);
        (len, first, last)
    }

    fn build_deque_drops<'a>(drops: &'a core::cell::Cell<u32>, pairs: usize, alloc: Alloc<'_>) -> crate::cap::VecDeque<CountDrop<'a>>
    {
        let mut d = crate::cap::VecDeque::new();
        for _ in 0..pairs {
            d.push_back(CountDrop(drops), alloc);
            d.push_front(CountDrop(drops), alloc);
        }
        d
    }

    fn build_deque_u32(n: u32, alloc: Alloc<'_>) -> crate::cap::VecDeque<u32> {
        let mut d = crate::cap::VecDeque::new();
        d.extend(0..n, alloc);
        d
    }

    #[test]
    fn cap_vec_deque_growth_wrap_drop_with_and_bump_elision() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let (len, first, last) = {
            run_deque_roundtrip(handle)
        };
        assert_eq!(len, 38);
        assert_eq!(first, -20);
        assert_eq!(last, 19);
        counting.assert_empty();

        // DropWith<Alloc> frees all elements on wrapped ring.
        let drops = core::cell::Cell::new(0u32);
        let q = {
            build_deque_drops(&drops, 6, handle)
        };
        drop(q);
        assert_eq!(drops.get(), 12);
        counting.assert_empty();
    }

    #[test]
    fn cap_vec_deque_bump_drop_elision() {
        let mut inline = Inline::<1024>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let q_copy = { let alloc = erased_bump.handle();
                build_deque_u32(32, alloc)
            };
            drop(q_copy);

            let bump_drops = core::cell::Cell::new(0u32);
            let q_drop = { let alloc = erased_bump.handle();
                build_deque_drops(&bump_drops, 4, alloc)
            };
            drop(q_drop);
            assert_eq!(bump_drops.get(), 8);
        }
        inline.reset();
    }

    fn run_btree_roundtrip(alloc: Alloc<'_>) -> (usize, usize, u32) {
        let mut map = crate::cap::BTreeMap::<u32, u32>::new();
        for i in (0..100u32).rev() {
            assert_eq!(map.insert(i, i * 10), None);
        }
        assert_eq!(map.first_key_value(), Some((&0, &0)));
        assert_eq!(map.last_key_value(), Some((&99, &990)));
        assert_eq!(map.get(&42), Some(&420));
        let Some(removed) = map.remove(&42) else { panic!("missing key 42") };
        let range_count = map.range(10..20).count();
        assert_eq!(range_count, 10);
        let cloned = map.clone_in(alloc);
        assert_eq!(cloned.len(), map.len());
        drop(cloned);
        let map_len = map.len();
        drop(map);

        let mut set = crate::cap::BTreeSet::<u32>::new();
        for i in 0..50u32 {
            assert!(set.insert(i * 2));
        }
        assert!(!set.insert(10));
        assert!(set.contains(&10));
        assert!(set.remove(&10));
        let set_len = set.len();
        drop(set);
        (map_len, set_len, removed)
    }

    fn build_btree_u64(n: u32, alloc: Alloc<'_>) -> crate::cap::BTreeMap<u32, u64> {
        let mut m = crate::cap::BTreeMap::new();
        for i in 0..n {
            m.insert(i, u64::from(i));
        }
        m
    }

    fn build_btree_drops<'a>(drops: &'a core::cell::Cell<u32>, n: u32, alloc: Alloc<'_>) -> crate::cap::BTreeMap<u32, CountDrop<'a>>
    {
        let mut m = crate::cap::BTreeMap::new();
        for i in 0..n {
            m.insert(i, CountDrop(drops));
        }
        m
    }

    #[test]
    fn cap_btree_map_and_set_growth_drop_with_and_bump_elision() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let (map_len, set_len, removed) = {
            run_btree_roundtrip(handle)
        };
        assert_eq!(map_len, 99);
        assert_eq!(set_len, 49);
        assert_eq!(removed, 420);
        counting.assert_empty();

        // DropWith<Alloc> frees all nodes and runs value destructors.
        let drops = core::cell::Cell::new(0u32);
        let map = {
            build_btree_drops(&drops, 40, handle)
        };
        drop(map);
        assert_eq!(drops.get(), 40);
        counting.assert_empty();
    }

    #[test]
    fn cap_btree_bump_drop_elision() {
        let mut inline = Inline::<16384>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let m_copy = { let alloc = erased_bump.handle();
                build_btree_u64(32, alloc)
            };
            drop(m_copy);

            let bump_drops = core::cell::Cell::new(0u32);
            let m_drop = { let alloc = erased_bump.handle();
                build_btree_drops(&bump_drops, 20, alloc)
            };
            drop(m_drop);
            assert_eq!(bump_drops.get(), 20);
        }
        inline.reset();
    }

    fn run_thin_roundtrip(alloc: Alloc<'_>) -> bool {
        let mut ok = true;
        // ThinArc<H, T>, ThinArcSlice<T>, ThinStr
        let ta = crate::cap::ThinArc::from_header_and_slice(11u32, &[1u64, 2, 3, 4], alloc);
        ok &= *ta.header() == 11 && ta.slice() == [1, 2, 3, 4];
        let ta2 = ta.share();
        ok &= ta.strong_count() == 2;
        ta.free(alloc);
        ok &= ta2.strong_count() == 1;
        ta2.free(alloc);

        let ts: crate::cap::ThinArcSlice<u16> =
            crate::cap::ThinArcSlice::from_header_and_slice((), &[9, 8, 7], alloc);
        ok &= ts.slice() == [9, 8, 7];
        ts.free(alloc);

        let empty = crate::cap::ThinStr::empty();
        ok &= empty.is_empty() && empty.is_immortal();
        empty.free(alloc);

        let s1 = crate::cap::ThinStr::from_str("blaze-cap", alloc);
        ok &= s1.as_str() == "blaze-cap";
        let s2 = s1.share();
        s1.free(alloc);
        s2.free(alloc);
        ok
    }

    #[test]
    fn cap_thin_arc_and_thin_str_drop_with_and_bump() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let ok = run_thin_roundtrip(handle);
        assert!(ok);
        counting.assert_empty();

        // Explicit DropWith<Alloc> on each handle type.
        let t = { crate::cap::ThinArc::from_header_and_slice(1u8, &[2u8, 3], handle) };
        drop(t);
        let s = { crate::cap::ThinStr::from_str("drop-with", handle) };
        drop(s);
        counting.assert_empty();
    }

    #[test]
    fn cap_arc_rc_thin_bump_drop_elision() {
        let mut inline = Inline::<1024>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let a = { let alloc = erased_bump.handle(); crate::cap::Arc::new(5u64) };
            drop(a);
            let r = { let alloc = erased_bump.handle(); crate::cap::Rc::new(6u64) };
            drop(r);
            let t = { let alloc = erased_bump.handle();
                crate::cap::ThinArc::from_header_and_slice(1u8, &[2u8, 3, 4], alloc)
            };
            drop(t);
            let s = { let alloc = erased_bump.handle(); crate::cap::ThinStr::from_str("arena-str", alloc) };
            drop(s);
        }
        inline.reset();
    }

    fn run_heap4_packed_segs_cursor_roundtrip(alloc: Alloc<'_>) {
        // Heap4<T>
        let mut h = crate::cap::Heap4::<u32>::new();
        for &x in &[40u32, 10, 30, 5, 25, 15, 35, 20] {
            h.push(x, alloc);
        }
        assert_eq!(h.peek(), Some(&5));
        let mut out = Vec::<u32>::new();
        while let Some(v) = h.pop() {
            out.push(v);
        }
        assert_eq!(out.as_slice(), &[5, 10, 15, 20, 25, 30, 35, 40]);
        drop(out);
        h.free();

        // Packed<T, K>
        let mut p = crate::cap::Packed::<u32, 4>::with_capacity(64, 16, alloc);
        for i in 0..16u32 {
            p.push(&(i * 3), alloc);
        }
        assert_eq!(p.len(), 16);
        assert_eq!(p.byte_len(), 64);
        assert_eq!(p.seek(10).and_then(|mut iter| iter.next()), Some(30));
        let copy = p.clone_in(alloc);
        assert_eq!(copy.as_bytes(), p.as_bytes());
        copy.free(alloc);
        p.free(alloc);

        // SharedSegs<T> + Appender
        let mut segs = crate::cap::SharedSegs::<u32>::new();
        {
            let Some(mut app) = segs.appender() else { panic!("first appender unavailable") };
            assert!(segs.appender().is_none());
            for i in 0u8..40 {
                let idx = app.push(u32::from(i) * 5, alloc);
                assert_eq!(idx, usize::from(i));
            }
        }
        assert_eq!(segs.len(), 40);
        for i in 0u8..40 {
            assert_eq!(segs.get(usize::from(i)), Some(&(u32::from(i) * 5)));
        }
        segs.clear_keep_first(alloc);
        assert!(segs.is_empty());
        segs.free(alloc);

        // ByteCursor over cap::Vec<u8>
        let mut buf = Vec::<u8>::with_capacity(4);
        {
            let mut cur = crate::cap::ByteCursor::new(&mut buf);
            cur.write_slice(b"abc", alloc);
            cur.reserve(16, alloc);
            assert!(cur.push_within_cap(b'd'));
            assert!(cur.copy_match_within_cap(4, 8));
            require_success(cur.try_fill_bytes(b'!', 3));
        }
        assert_eq!(buf.as_slice(), b"abcdabcdabcd!!!");
        drop(buf);
    }

    fn build_heap_sample(alloc: Alloc<'_>) -> crate::cap::Heap4<u32> {
        let mut h = crate::cap::Heap4::new();
        h.push(3, alloc);
        h.push(1, alloc);
        h.push(2, alloc);
        h
    }

    fn build_packed_sample(alloc: Alloc<'_>) -> crate::cap::Packed<u16, 2> {
        let mut p = crate::cap::Packed::new();
        p.push(&7, alloc);
        p.push(&9, alloc);
        p
    }

    fn build_segs_sample(alloc: Alloc<'_>) -> crate::cap::SharedSegs<u64> {
        let s = crate::cap::SharedSegs::new();
        if let Some(mut app) = s.appender() {
            app.push(100, alloc);
            app.push(200, alloc);
        }
        s
    }

    #[test]
    fn cap_heap4_packed_shared_segs_and_byte_cursor() {
        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();

        run_heap4_packed_segs_cursor_roundtrip(handle);
        counting.assert_empty();

        // Explicit DropWith<Alloc> on Heap4, Packed, SharedSegs.
        let h = { build_heap_sample(handle) };
        let p = { build_packed_sample(handle) };
        let s = { build_segs_sample(handle) };
        drop(h);
        drop(p);
        drop(s);
        counting.assert_empty();
    }

    #[test]
    fn cap_heap4_packed_shared_segs_bump_drop_elision() {
        let mut inline = Inline::<4096>::new();
        {
            let erased_bump = Erased::new(&inline);
            let bump = erased_bump.bump();
            let h = { let alloc = erased_bump.handle(); build_heap_sample(alloc) };
            drop(h);
            let p = { let alloc = erased_bump.handle(); build_packed_sample(alloc) };
            drop(p);
            let s = { let alloc = erased_bump.handle(); build_segs_sample(alloc) };
            drop(s);
        }
        inline.reset();
    }

    #[test]
    fn cap_raw_buf_shrink_to_zero_detaches_before_dealloc() {
        let alloc = Counting::new(crate::testing::TestHeap);
        let erased = Erased::new(&alloc);
        let handle = erased.handle();
        let mut buf = { crate::cap::RawBuf::<u32>::with_capacity(8, handle) };
        crate::plant::expect_unwind_after_free(|| {
            {
                let _ = buf.try_shrink_to(0, handle);
            }
        });
        assert_eq!(buf.capacity(), 0);
        assert_eq!(buf.non_null(), core::ptr::NonNull::dangling());
        drop(buf);
        alloc.assert_empty();
    }

    #[test]
    fn cap_heap4_unique_mut_refs_and_panicking_cmp_preserve_soundness() {
        struct MutOrd<'a>(&'a mut u32);
        impl PartialEq for MutOrd<'_> {
            fn eq(&self, other: &Self) -> bool {
                *self.0 == *other.0
            }
        }
        impl Eq for MutOrd<'_> {}
        impl PartialOrd for MutOrd<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for MutOrd<'_> {
            fn cmp(&self, other: &Self) -> core::cmp::Ordering {
                (*self.0).cmp(&*other.0)
            }
        }

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let mut vals = [40u32, 10, 30, 5, 25, 15, 35, 20];
        {
            let mut h = crate::cap::Heap4::<MutOrd<'_>>::new();
            for slot in &mut vals {
                h.push(MutOrd(slot), handle);
            }
            let mut prev = 0u32;
            while let Some(item) = h.pop() {
                *item.0 += 1;
                assert!(*item.0 > prev);
                prev = *item.0;
            }
            h.free();
        };
        counting.assert_empty();

        // Panicking Ord during sift_down must still restore the hole with zero double-drops.
        struct PanicCmp<'a> {
            key: u32,
            armed: &'a core::cell::Cell<bool>,
            drops: &'a core::cell::Cell<u32>,
        }
        impl Drop for PanicCmp<'_> {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }
        impl PartialEq for PanicCmp<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.key == other.key
            }
        }
        impl Eq for PanicCmp<'_> {}
        impl PartialOrd for PanicCmp<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for PanicCmp<'_> {
            fn cmp(&self, other: &Self) -> core::cmp::Ordering {
                assert!(!self.armed.get(), "injected Ord panic");
                self.key.cmp(&other.key)
            }
        }

        let armed = core::cell::Cell::new(false);
        let drops = core::cell::Cell::new(0u32);
        let mut h = {
            let mut h = crate::cap::Heap4::<PanicCmp<'_>>::new();
            for k in [5u32, 1, 4, 2, 3, 6] {
                h.push(PanicCmp { key: k, armed: &armed, drops: &drops }, handle);
            }
            h
        };
        armed.set(true);
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = h.pop();
        }));
        assert!(unwound.is_err());
        armed.set(false);
        drop(h);
        assert_eq!(drops.get(), 6);
        counting.assert_empty();
    }

    #[test]
    fn cap_flat_from_sorted_panicking_ord_zero_leaks() {
        use crate::cap::{FlatMap, FlatSet};

        struct PanicKey<'a> {
            id: u32,
            drops: &'a core::cell::Cell<u32>,
        }
        impl Drop for PanicKey<'_> {
            fn drop(&mut self) {
                self.drops.set(self.drops.get() + 1);
            }
        }
        impl PartialEq for PanicKey<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.id == other.id
            }
        }
        impl Eq for PanicKey<'_> {}
        impl PartialOrd for PanicKey<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        impl Ord for PanicKey<'_> {
            fn cmp(&self, _other: &Self) -> core::cmp::Ordering {
                panic!("injected key cmp panic");
            }
        }

        let counting = Counting::new(heap().alloc());
        let erased = Erased::new(&counting);
        let handle = erased.handle();
        let drops = core::cell::Cell::new(0u32);

        let map_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            {
                let mut entries = CompactVec::new();
                entries.push((PanicKey { id: 1, drops: &drops }, CountDrop(&drops)));
                entries.push((PanicKey { id: 2, drops: &drops }, CountDrop(&drops)));
                if let Ok(map) = FlatMap::from_sorted(entries, handle) {
                    map.free();
                }
            }
        }));
        assert!(map_res.is_err());
        assert_eq!(drops.get(), 4);
        counting.assert_empty();

        let set_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            {
                let mut values = CompactVec::new();
                values.push(PanicKey { id: 1, drops: &drops });
                values.push(PanicKey { id: 2, drops: &drops });
                if let Ok(set) = FlatSet::from_sorted(values, handle) {
                    set.free();
                }
            }
        }));
        assert!(set_res.is_err());
        assert_eq!(drops.get(), 6);
        counting.assert_empty();
    }
}
