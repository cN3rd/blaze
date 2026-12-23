//! Transitional (Phase 5, `docs/plan/design/allocator-model.md`): [`crate::cap::Vec`] and
//! [`crate::cap::String`] are std's `Vec` and `String` on the global heap, and [`crate::Vec`] is
//! std's `Vec<T, A>` in a named allocator (option A). These are the arena vector's methods std
//! lacks, kept so callers compile; each goes once no caller names it.

use alloc::{
    rc::Rc as StdRc,
    sync::Arc as StdArc,
    collections::{BTreeMap, BTreeSet, TryReserveError, TryReserveErrorKind, VecDeque, btree_map::VacantEntry},
    string::String,
    vec::Vec,
};
use core::{
    alloc::{Allocator, AllocatorClone},
    any::type_name,
    borrow::Borrow,
    cmp::Ordering,
    mem::ManuallyDrop,
    ops::{Range, RangeBounds},
};

use crate::{
    AllocFailure, DropWith, MayDangleDropWith,
    error::fail,
    make::CloneIn,
    spec::Find,
    vec::{Refused, out_of_bounds, range_of},
};

impl From<TryReserveError> for AllocFailure {
    fn from(failure: TryReserveError) -> AllocFailure {
        refused_as(failure, "std collection", 0)
    }
}

/// `failure` kept as what it was: a size past `isize::MAX`, or the global allocator refusing.
fn refused_as(failure: TryReserveError, what: &'static str, additional: usize) -> AllocFailure {
    match failure.kind() {
        TryReserveErrorKind::CapacityOverflow => AllocFailure::CapacityOverflow { what, len: 0, additional },
        TryReserveErrorKind::AllocError { layout, .. } => AllocFailure::Refused { what, layout },
    }
}

fn refused<T>(failure: TryReserveError, additional: usize) -> AllocFailure {
    refused_as(failure, type_name::<T>(), additional)
}

/// As [`refused`], the vector's length kept too, as the arena vector's refusals said.
fn refused_at<T>(failure: TryReserveError, len: usize, additional: usize) -> AllocFailure {
    match refused::<T>(failure, additional) {
        AllocFailure::CapacityOverflow { what, additional, .. } => AllocFailure::CapacityOverflow { what, len, additional },
        other => other,
    }
}

impl<T, C> DropWith<C> for Vec<T> {
    #[inline]
    fn drop_with(self, _: C) {}
}

impl<C> DropWith<C> for String {
    #[inline]
    fn drop_with(self, _: C) {}
}

// SAFETY: `drop_with` is a no-op; the value's ordinary drop glue is std's, which is `#[may_dangle]`
// over `T` and never touches a payload but to drop it.
unsafe impl<T, C> MayDangleDropWith<C> for Vec<T> {}
// SAFETY: as for `Vec<T>`; a string holds no borrowed payload.
unsafe impl<C> MayDangleDropWith<C> for String {}

/// Tears down what is left of `items` with `teardown` if a teardown unwinds, as the arena
/// vector's guard did: every element reaches `teardown` once.
struct Resume<'v, T, A: Allocator, F: FnMut(T)> {
    items: &'v mut Vec<T, A>,
    teardown: &'v mut F,
}

impl<T, A: Allocator, F: FnMut(T)> Drop for Resume<'_, T, A, F> {
    fn drop(&mut self) {
        while let Some(value) = self.items.pop() {
            (self.teardown)(value);
        }
    }
}

fn tear_down<T, A: Allocator>(mut items: Vec<T, A>, mut teardown: impl FnMut(T)) {
    // Last to first, as the arena vector tore down; the guard resumes only if one unwinds.
    let guard = Resume { items: &mut items, teardown: &mut teardown };
    while let Some(value) = guard.items.pop() {
        (guard.teardown)(value);
    }
}

/// Rotates the values appended past `end` down to `index`, on drop: an insert that finishes,
/// or unwinds out of a clone, leaves what it inserted at `index..`.
struct RotateBack<'v, T, A: Allocator> {
    vec: &'v mut Vec<T, A>,
    index: usize,
    end: usize,
}

impl<T, A: Allocator> Drop for RotateBack<'_, T, A> {
    fn drop(&mut self) {
        let tail = self.end - self.index;
        self.vec[self.index..].rotate_left(tail);
    }
}

/// The arena vector's methods std's `Vec` lacks (see the module).
pub trait VecCompat<T> {
    fn try_push(&mut self, value: T) -> Result<(), Refused<T>>;
    /// `try_reserve`, refusing with an [`AllocFailure`] that names the type, the length and the
    /// room asked for, as the arena vector's `try_reserve` did (std's error carries neither).
    fn try_grow(&mut self, additional: usize) -> Result<(), AllocFailure>;
    /// [`VecCompat::try_grow`] for `try_reserve_exact`.
    fn try_grow_exact(&mut self, additional: usize) -> Result<(), AllocFailure>;
    fn try_extend_from_slice(&mut self, items: &[T]) -> Result<(), AllocFailure>
    where
        T: Clone;
    fn try_resize(&mut self, len: usize, value: T) -> Result<(), AllocFailure>
    where
        T: Clone;
    fn insert_shift(&mut self, index: usize, value: T);
    fn insert_slice_shift(&mut self, index: usize, values: &[T])
    where
        T: Clone;
    fn try_insert_slice_shift(&mut self, index: usize, values: &[T]) -> Result<(), AllocFailure>
    where
        T: Clone;
    fn remove_shift(&mut self, index: usize) -> T;
    fn remove_swap(&mut self, index: usize) -> T;
    fn scan_for(&self, needle: &T) -> Option<usize>
    where
        T: PartialEq;
    fn sort_stable_by<B: Allocator>(&mut self, cmp: impl FnMut(&T, &T) -> Ordering, scratch: B);
    fn try_sort_stable_by<B: Allocator>(&mut self, cmp: impl FnMut(&T, &T) -> Ordering, scratch: B) -> Result<(), AllocFailure>;
    fn dedup_range_by<R: RangeBounds<usize>>(&mut self, range: R, same: impl FnMut(&mut T, &mut T) -> bool);
    fn dedup_range<R: RangeBounds<usize>>(&mut self, range: R)
    where
        T: PartialEq;
    /// Drops the values in `range`, the rest shifting down: `drain(range)` without std's
    /// `AllocatorNightly` bound on the allocator.
    fn remove_range<R: RangeBounds<usize>>(&mut self, range: R);
    fn drop_with_each<C: Copy>(self, elem_cx: C)
    where
        T: DropWith<C>;
    fn drop_with_alloc_elems<C: Copy>(self, alloc: C)
    where
        T: DropWith<C>;
    fn dedup_with(&mut self, teardown: impl FnMut(T))
    where
        T: PartialEq;
}

impl<T, A: Allocator> VecCompat<T> for Vec<T, A> {
    fn try_grow(&mut self, additional: usize) -> Result<(), AllocFailure> {
        self.try_reserve(additional).map_err(|failure| refused_at::<T>(failure, self.len(), additional))
    }

    fn try_grow_exact(&mut self, additional: usize) -> Result<(), AllocFailure> {
        self.try_reserve_exact(additional).map_err(|failure| refused_at::<T>(failure, self.len(), additional))
    }

    fn try_push(&mut self, value: T) -> Result<(), Refused<T>> {
        match self.try_reserve(1) {
            Ok(()) => {
                self.push(value);
                Ok(())
            }
            Err(failure) => Err(Refused { value, why: refused::<T>(failure, 1) }),
        }
    }

    fn try_extend_from_slice(&mut self, items: &[T]) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        self.try_reserve(items.len()).map_err(|failure| refused::<T>(failure, items.len()))?;
        self.extend_from_slice(items);
        Ok(())
    }

    fn try_resize(&mut self, len: usize, value: T) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        let more = len.saturating_sub(self.len());
        self.try_reserve(more).map_err(|failure| refused::<T>(failure, more))?;
        self.resize(len, value);
        Ok(())
    }

    #[track_caller]
    fn insert_shift(&mut self, index: usize, value: T) {
        if index > self.len() {
            out_of_bounds("Vec::insert_shift", index, self.len());
        }
        self.insert(index, value);
    }

    #[track_caller]
    fn insert_slice_shift(&mut self, index: usize, values: &[T])
    where
        T: Clone,
    {
        if let Err(failure) = self.try_insert_slice_shift(index, values) {
            fail(failure)
        }
    }

    #[track_caller]
    fn try_insert_slice_shift(&mut self, index: usize, values: &[T]) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        if index > self.len() {
            out_of_bounds("Vec::insert_slice_shift", index, self.len());
        }
        self.try_reserve(values.len()).map_err(|failure| refused::<T>(failure, values.len()))?;
        // Room is reserved: the clones land at the end, then rotate into place, also when a
        // clone panics (the clones made stay at `index..`, the tail closes up behind them).
        let end = self.len();
        let into = RotateBack { vec: self, index, end };
        into.vec.extend_from_slice(values);
        Ok(())
    }

    #[track_caller]
    fn remove_shift(&mut self, index: usize) -> T {
        if index >= self.len() {
            out_of_bounds("Vec::remove_shift", index, self.len());
        }
        self.remove(index)
    }

    #[track_caller]
    fn remove_swap(&mut self, index: usize) -> T {
        if index >= self.len() {
            out_of_bounds("Vec::remove_swap", index, self.len());
        }
        self.swap_remove(index)
    }

    fn scan_for(&self, needle: &T) -> Option<usize>
    where
        T: PartialEq,
    {
        <T as Find>::find(self.as_slice(), needle)
    }

    fn sort_stable_by<B: Allocator>(&mut self, cmp: impl FnMut(&T, &T) -> Ordering, scratch: B) {
        if let Err(failure) = self.try_sort_stable_by(cmp, scratch) {
            fail(failure)
        }
    }

    fn try_sort_stable_by<B: Allocator>(&mut self, mut cmp: impl FnMut(&T, &T) -> Ordering, scratch: B) -> Result<(), AllocFailure> {
        let values = self.as_mut_slice();
        let n = values.len();
        if n <= 20 {
            // Insertion by adjacent swaps: the slice is a permutation of itself after every step.
            for end in 1..n {
                for at in (1..=end).rev() {
                    let (before, after) = values.split_at_mut(at);
                    let (Some(prev), Some(curr)) = (before.last_mut(), after.first_mut()) else { break };
                    if cmp(curr, prev) != Ordering::Less {
                        break;
                    }
                    core::mem::swap(prev, curr);
                }
            }
            return Ok(());
        }
        let Some(cells) = n.checked_mul(2) else {
            return Err(AllocFailure::CapacityOverflow { what: type_name::<usize>(), len: n, additional: n });
        };
        let mut positions: Vec<usize, B> = Vec::try_with_capacity_in(cells, scratch)?;
        positions.extend((0..n).chain(0..n));
        let (order, spare) = positions.as_mut_slice().split_at_mut(n);
        // Bottom-up merge sort of the positions by their values; `cmp` sees only `values`, which
        // nothing moves until the order is known.
        let (mut from, mut into) = (order, spare);
        let mut width = 1;
        while width < n {
            for (runs, output) in from.chunks(2 * width).zip(into.chunks_mut(2 * width)) {
                let (mut left, mut right) = runs.split_at(width.min(runs.len()));
                let mut out = output.iter_mut();
                while let (Some((&l, ls)), Some((&r, rs))) = (left.split_first(), right.split_first()) {
                    let (Some(a), Some(b)) = (values.get(l), values.get(r)) else { break };
                    let Some(slot) = out.next() else { break };
                    // Stable: the right run's value goes first only when strictly less.
                    if cmp(b, a) == Ordering::Less {
                        *slot = r;
                        right = rs;
                    } else {
                        *slot = l;
                        left = ls;
                    }
                }
                for (slot, &source) in out.zip(left.iter().chain(right.iter())) {
                    *slot = source;
                }
            }
            core::mem::swap(&mut from, &mut into);
            width *= 2;
        }
        // `from[k]` is the position of the value that goes to `k`: follow each cycle once.
        const DONE: usize = usize::MAX;
        for first in 0..n {
            let mut at = first;
            while let Some(slot) = from.get_mut(at) {
                let source = core::mem::replace(slot, DONE);
                if source == DONE || source == first {
                    break;
                }
                values.swap(at, source);
                at = source;
            }
        }
        Ok(())
    }

    #[track_caller]
    fn dedup_range_by<R: RangeBounds<usize>>(&mut self, range: R, mut same: impl FnMut(&mut T, &mut T) -> bool) {
        let Range { start, end } = range_of(&range, self.len(), "Vec::dedup_range_by");
        if end - start <= 1 {
            return;
        }
        // Kept values move down to `..write` in order; the duplicates collect in `write..end`.
        let mut write = start + 1;
        for read in start + 1..end {
            let (kept, rest) = self.split_at_mut(read);
            let (Some(kept), Some(value)) = (kept.get_mut(write - 1), rest.first_mut()) else { break };
            if same(value, kept) {
                continue;
            }
            self.swap(read, write);
            write += 1;
        }
        // Drop the duplicates in `write..end`: rotate them to the back, then truncate.
        let dropped = end - write;
        self[write..].rotate_left(dropped);
        self.truncate(self.len() - dropped);
    }

    #[track_caller]
    fn dedup_range<R: RangeBounds<usize>>(&mut self, range: R)
    where
        T: PartialEq,
    {
        self.dedup_range_by(range, |value, kept| *value == *kept);
    }

    #[track_caller]
    fn remove_range<R: RangeBounds<usize>>(&mut self, range: R) {
        let Range { start, end } = range_of(&range, self.len(), "Vec::remove_range");
        let dropped = end - start;
        self[start..].rotate_left(dropped);
        self.truncate(self.len() - dropped);
    }

    fn drop_with_each<C: Copy>(self, elem_cx: C)
    where
        T: DropWith<C>,
    {
        tear_down(self, |value| value.drop_with(elem_cx));
    }

    fn drop_with_alloc_elems<C: Copy>(self, alloc: C)
    where
        T: DropWith<C>,
    {
        tear_down(self, |value| value.drop_with(alloc));
    }

    fn dedup_with(&mut self, mut teardown: impl FnMut(T))
    where
        T: PartialEq,
    {
        let n = self.len();
        if n <= 1 {
            return;
        }
        let mut write = 1;
        for read in 1..n {
            if self[read] == self[write - 1] {
                continue;
            }
            self.swap(read, write);
            write += 1;
        }
        while self.len() > write {
            if let Some(value) = self.pop() {
                teardown(value);
            }
        }
    }
}

/// The arena vector's constructors in a named allocator std lacks (see the module).
pub trait VecInCompat<T, A: Allocator>: Sized {
    fn from_iter_in<I: IntoIterator<Item = T>>(iter: I, alloc: A) -> Self;
    fn from_array_in<const N: usize>(array: [T; N], alloc: A) -> Self;
    fn from_elem_in(value: T, n: usize, alloc: A) -> Self
    where
        T: Clone;
    fn from_slice_in(values: &[T], alloc: A) -> Self
    where
        T: Clone;
    /// Freezes this bump-allocated vector into a slice that lives as long as the arena; nothing
    /// is freed or dropped (the arena reclaims the block in bulk).
    fn into_bump_slice<'a>(self) -> &'a mut [T]
    where
        A: crate::BumpAlloc + 'a;
    /// Leaks this `'static`-backed vector for the rest of the process.
    fn leak_static(self) -> &'static mut [T]
    where
        A: 'static;
    /// A deep copy in another allocator: room for exactly the length in `alloc`, each value
    /// copied with [`CloneIn`] into `alloc` too. A refusal drops what was copied.
    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Vec<T::In, B>, AllocFailure>
    where
        T: CloneIn<B>;
    /// [`VecInCompat::try_clone_in`], panicking with the [`AllocFailure`].
    #[track_caller]
    fn clone_in<B: Allocator + Clone>(&self, alloc: B) -> Vec<T::In, B>
    where
        T: CloneIn<B>,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => fail(failure),
        }
    }
}

impl<T, A: Allocator> VecInCompat<T, A> for Vec<T, A> {
    fn from_iter_in<I: IntoIterator<Item = T>>(iter: I, alloc: A) -> Self {
        let mut out = Vec::new_in(alloc);
        out.extend(iter);
        out
    }

    fn from_array_in<const N: usize>(array: [T; N], alloc: A) -> Self {
        let mut out = Vec::with_capacity_in(N, alloc);
        out.extend(array);
        out
    }

    fn from_elem_in(value: T, n: usize, alloc: A) -> Self
    where
        T: Clone,
    {
        let mut out = Vec::with_capacity_in(n, alloc);
        out.resize(n, value);
        out
    }

    fn from_slice_in(values: &[T], alloc: A) -> Self
    where
        T: Clone,
    {
        let mut out = Vec::with_capacity_in(values.len(), alloc);
        out.extend_from_slice(values);
        out
    }

    fn into_bump_slice<'a>(self) -> &'a mut [T]
    where
        A: crate::BumpAlloc + 'a,
    {
        let mut me = ManuallyDrop::new(self);
        let len = me.len();
        // SAFETY: `A: BumpAlloc + 'a` keeps the block alive for `'a`, reclaimed in bulk; `me` is
        // never dropped and its first `len` slots hold values.
        unsafe { core::slice::from_raw_parts_mut(me.as_mut_ptr(), len) }
    }

    fn leak_static(self) -> &'static mut [T]
    where
        A: 'static,
    {
        let mut me = ManuallyDrop::new(self);
        let len = me.len();
        // SAFETY: the vector is forgotten, so its block lives for the process; `len` slots hold values.
        unsafe { core::slice::from_raw_parts_mut(me.as_mut_ptr(), len) }
    }

    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Vec<T::In, B>, AllocFailure>
    where
        T: CloneIn<B>,
    {
        crate::vec::clone_slice_in(self.as_slice(), alloc)
    }
}

/// [`crate::ByteCursor`] over a byte vector in a named allocator.
pub trait VecBytesCompat<A: Allocator> {
    fn byte_cursor(&mut self) -> crate::ByteCursor<'_, A>;
}

impl<A: Allocator> VecBytesCompat<A> for Vec<u8, A> {
    fn byte_cursor(&mut self) -> crate::ByteCursor<'_, A> {
        crate::ByteCursor::new(self)
    }
}

/// The arena string's methods std's `String` lacks (see the module).
pub trait StringCompat {
}

impl StringCompat for String {
}

/// Fallible construction where the arena collections refused rather than aborted: an input-size
/// boundary keeps refusing a size the heap cannot give (see the module).
pub trait TryAlloc: Sized {
    /// Empty, with room for `capacity` elements (bytes, for a string) reserved exactly.
    fn try_reserved(capacity: usize) -> Result<Self, AllocFailure>;
}

impl<T> TryAlloc for Vec<T> {
    fn try_reserved(capacity: usize) -> Result<Self, AllocFailure> {
        let mut vec = Vec::new();
        vec.try_reserve_exact(capacity).map_err(|failure| refused::<T>(failure, capacity))?;
        Ok(vec)
    }
}

impl TryAlloc for String {
    fn try_reserved(capacity: usize) -> Result<Self, AllocFailure> {
        let mut text = String::new();
        text.try_reserve_exact(capacity).map_err(|failure| refused::<u8>(failure, capacity))?;
        Ok(text)
    }
}

/// `count` clones of `value`, or the refusal of their room.
pub fn try_from_elem<T: Clone>(value: T, count: usize) -> Result<Vec<T>, AllocFailure> {
    let mut vec = <Vec<T> as TryAlloc>::try_reserved(count)?;
    vec.resize(count, value);
    Ok(vec)
}

/// `items` copied into a new vector, or the refusal of its room.
pub fn try_to_vec<T: Clone>(items: &[T]) -> Result<Vec<T>, AllocFailure> {
    let mut vec = <Vec<T> as TryAlloc>::try_reserved(items.len())?;
    vec.extend_from_slice(items);
    Ok(vec)
}

/// `text` copied into a new string, or the refusal of its room.
pub fn try_to_owned(text: &str) -> Result<String, AllocFailure> {
    let mut owned = <String as TryAlloc>::try_reserved(text.len())?;
    owned.push_str(text);
    Ok(owned)
}

/// The arena deque's methods std's `VecDeque` lacks (see the module).
pub trait DequeCompat<T> {
    fn try_push_back(&mut self, value: T) -> Result<(), Refused<T>>;
    fn try_push_front(&mut self, value: T) -> Result<(), Refused<T>>;
    fn insert_shift(&mut self, index: usize, value: T);
    fn remove_shift(&mut self, index: usize) -> Option<T>;
    /// `try_reserve`, refusing with an [`AllocFailure`] (see [`VecCompat::try_grow`]).
    fn try_grow(&mut self, additional: usize) -> Result<(), AllocFailure>;
}

impl<T, A: Allocator> DequeCompat<T> for VecDeque<T, A> {
    fn try_push_back(&mut self, value: T) -> Result<(), Refused<T>> {
        match self.try_reserve(1) {
            Ok(()) => {
                self.push_back(value);
                Ok(())
            }
            Err(failure) => Err(Refused { value, why: refused::<T>(failure, 1) }),
        }
    }

    fn try_push_front(&mut self, value: T) -> Result<(), Refused<T>> {
        match self.try_reserve(1) {
            Ok(()) => {
                self.push_front(value);
                Ok(())
            }
            Err(failure) => Err(Refused { value, why: refused::<T>(failure, 1) }),
        }
    }

    #[track_caller]
    fn insert_shift(&mut self, index: usize, value: T) {
        if index > self.len() {
            out_of_bounds("VecDeque::insert_shift", index, self.len());
        }
        self.insert(index, value);
    }

    fn remove_shift(&mut self, index: usize) -> Option<T> {
        self.remove(index)
    }

    fn try_grow(&mut self, additional: usize) -> Result<(), AllocFailure> {
        self.try_reserve(additional).map_err(|failure| refused_at::<T>(failure, self.len(), additional))
    }
}

/// The arena deque's constructors and copies in a named allocator std lacks.
pub trait DequeInCompat<T, A: Allocator>: Sized {
    fn try_with_capacity_in(capacity: usize, alloc: A) -> Result<Self, AllocFailure>;
    /// A deep copy in another allocator, front first: room for exactly the length in `alloc`,
    /// each value copied with [`CloneIn`] into `alloc` too.
    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<VecDeque<T::In, B>, AllocFailure>
    where
        T: CloneIn<B>;
    /// [`DequeInCompat::try_clone_in`], panicking with the [`AllocFailure`].
    #[track_caller]
    fn clone_in<B: Allocator + Clone>(&self, alloc: B) -> VecDeque<T::In, B>
    where
        T: CloneIn<B>,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => fail(failure),
        }
    }
}

impl<T, A: Allocator> DequeInCompat<T, A> for VecDeque<T, A> {
    fn try_with_capacity_in(capacity: usize, alloc: A) -> Result<Self, AllocFailure> {
        let mut out = VecDeque::new_in(alloc);
        out.try_reserve(capacity).map_err(|failure| refused::<T>(failure, capacity))?;
        Ok(out)
    }

    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<VecDeque<T::In, B>, AllocFailure>
    where
        T: CloneIn<B>,
    {
        let mut out = VecDeque::new_in(alloc.clone());
        out.try_reserve_exact(self.len()).map_err(|failure| refused::<T>(failure, self.len()))?;
        for value in self.iter() {
            // Room is reserved: each push lands without growing.
            out.push_back(value.try_clone_in(alloc.clone())?);
        }
        Ok(out)
    }
}

impl<K, V, C> DropWith<C> for BTreeMap<K, V> {
    fn drop_with(self, _cx: C) {}
}

impl<T, C> DropWith<C> for BTreeSet<T> {
    fn drop_with(self, _cx: C) {}
}

/// The arena map's methods std's `BTreeMap` lacks (see the module). std's nodes come from the
/// allocator with no way to refuse (an out-of-memory unwinds through the hook), so the `try_`
/// forms always succeed; they keep the callers' shape until those callers drop the `try_`.
pub trait BTreeMapCompat<K, V, A: AllocatorClone>: Sized {
    fn try_insert(&mut self, key: K, value: V) -> Result<Option<V>, Refused<(K, V)>>;
    /// The value under `key`; on a miss, `make(key)` gives the owned key and its value. So the
    /// owned key is made only on a miss, where `map.entry(key.to_owned())` makes it on every hit.
    ///
    /// # Panics
    ///
    /// When `make` gives a key not equal to `key`.
    #[track_caller]
    fn get_or_insert_with<Q: Ord + ?Sized>(&mut self, key: &Q, make: impl FnOnce(&Q) -> (K, V)) -> &mut V
    where
        K: Borrow<Q>;
    fn try_get_or_insert_with<Q: Ord + ?Sized>(
        &mut self,
        key: &Q,
        make: impl FnOnce(&Q) -> (K, V),
    ) -> Result<&mut V, Refused<(K, V)>>
    where
        K: Borrow<Q>,
    {
        Ok(self.get_or_insert_with(key, make))
    }
    fn try_split_off<Q: Ord + ?Sized>(&mut self, key: &Q) -> Result<Self, AllocFailure>
    where
        K: Borrow<Q>;
    /// A deep copy in another allocator, each key and value copied with [`CloneIn`].
    fn try_clone_in<B: AllocatorClone>(&self, alloc: B) -> Result<BTreeMap<K::In, V::In, B>, AllocFailure>
    where
        K: CloneIn<B, In: Ord>,
        V: CloneIn<B>;
    /// [`BTreeMapCompat::try_clone_in`], panicking with the [`AllocFailure`].
    #[track_caller]
    fn clone_in<B: AllocatorClone>(&self, alloc: B) -> BTreeMap<K::In, V::In, B>
    where
        K: CloneIn<B, In: Ord>,
        V: CloneIn<B>,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => fail(failure),
        }
    }
}

impl<K: Ord, V, A: AllocatorClone> BTreeMapCompat<K, V, A> for BTreeMap<K, V, A> {
    fn try_insert(&mut self, key: K, value: V) -> Result<Option<V>, Refused<(K, V)>> {
        Ok(self.insert(key, value))
    }

    #[track_caller]
    fn get_or_insert_with<Q: Ord + ?Sized>(&mut self, key: &Q, make: impl FnOnce(&Q) -> (K, V)) -> &mut V
    where
        K: Borrow<Q>,
    {
        if !self.contains_key(key) {
            let (owned, value) = make(key);
            assert!(owned.borrow() == key, "BTreeMap::get_or_insert_with: `make` gave a key not equal to the probe");
            self.insert(owned, value);
        }
        match self.get_mut(key) {
            Some(value) => value,
            None => unreachable!("the key was just found or inserted"),
        }
    }

    fn try_split_off<Q: Ord + ?Sized>(&mut self, key: &Q) -> Result<Self, AllocFailure>
    where
        K: Borrow<Q>,
    {
        Ok(self.split_off(key))
    }

    fn try_clone_in<B: AllocatorClone>(&self, alloc: B) -> Result<BTreeMap<K::In, V::In, B>, AllocFailure>
    where
        K: CloneIn<B, In: Ord>,
        V: CloneIn<B>,
    {
        let mut out = BTreeMap::new_in(alloc.clone());
        for (key, value) in self {
            out.insert(key.try_clone_in(alloc.clone())?, value.try_clone_in(alloc.clone())?);
        }
        Ok(out)
    }
}

/// The arena set's methods std's `BTreeSet` lacks (see [`BTreeMapCompat`]).
pub trait BTreeSetCompat<T, A: AllocatorClone>: Sized {
    fn try_insert(&mut self, value: T) -> Result<bool, Refused<T>>;
    fn try_split_off<Q: Ord + ?Sized>(&mut self, value: &Q) -> Result<Self, AllocFailure>
    where
        T: Borrow<Q>;
    fn try_clone_in<B: AllocatorClone>(&self, alloc: B) -> Result<BTreeSet<T::In, B>, AllocFailure>
    where
        T: CloneIn<B, In: Ord>;
    #[track_caller]
    fn clone_in<B: AllocatorClone>(&self, alloc: B) -> BTreeSet<T::In, B>
    where
        T: CloneIn<B, In: Ord>,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => fail(failure),
        }
    }
}

impl<T: Ord, A: AllocatorClone> BTreeSetCompat<T, A> for BTreeSet<T, A> {
    fn try_insert(&mut self, value: T) -> Result<bool, Refused<T>> {
        Ok(self.insert(value))
    }

    fn try_split_off<Q: Ord + ?Sized>(&mut self, value: &Q) -> Result<Self, AllocFailure>
    where
        T: Borrow<Q>,
    {
        Ok(self.split_off(value))
    }

    fn try_clone_in<B: AllocatorClone>(&self, alloc: B) -> Result<BTreeSet<T::In, B>, AllocFailure>
    where
        T: CloneIn<B, In: Ord>,
    {
        let mut out = BTreeSet::new_in(alloc.clone());
        for value in self {
            out.insert(value.try_clone_in(alloc.clone())?);
        }
        Ok(out)
    }
}

/// The arena map's `VacantEntry::try_insert` (see [`BTreeMapCompat`]).
pub trait VacantEntryCompat<'a, K, V> {
    fn try_insert(self, value: V) -> Result<&'a mut V, Refused<(K, V)>>;
}

impl<'a, K: Ord, V, A: AllocatorClone> VacantEntryCompat<'a, K, V> for VacantEntry<'a, K, V, A> {
    fn try_insert(self, value: V) -> Result<&'a mut V, Refused<(K, V)>> {
        Ok(self.insert(value))
    }
}

/// A shared slice copied in a named allocator: the arena `Arc`'s and `Rc`'s `from_slice_in`.
pub trait SharedSliceIn<T: Clone, A: Allocator>: Sized {
    fn try_from_slice_in(values: &[T], alloc: A) -> Result<Self, AllocFailure>;
    #[track_caller]
    fn from_slice_in(values: &[T], alloc: A) -> Self {
        match Self::try_from_slice_in(values, alloc) {
            Ok(shared) => shared,
            Err(failure) => fail(failure),
        }
    }
}

/// A shared string copied in a named allocator: the arena `Arc`'s and `Rc`'s `from_str_in`.
pub trait SharedStrIn<A: Allocator>: Sized {
    fn try_from_str_in(text: &str, alloc: A) -> Result<Self, AllocFailure>;
    #[track_caller]
    fn from_str_in(text: &str, alloc: A) -> Self {
        match Self::try_from_str_in(text, alloc) {
            Ok(shared) => shared,
            Err(failure) => fail(failure),
        }
    }
}

macro_rules! shared_in {
    ($Shared:ident) => {
        impl<T: Clone, A: Allocator> SharedSliceIn<T, A> for $Shared<[T], A> {
            fn try_from_slice_in(values: &[T], alloc: A) -> Result<Self, AllocFailure> {
                // std has no fallible form: an over-large slice is refused here, a refused block
                // unwinds through the hook (`testing::unwind_refusals`).
                if core::alloc::Layout::array::<T>(values.len()).is_err() {
                    return Err(refused_as_layout::<T>(values.len()));
                }
                let mut uninit = $Shared::<[T], A>::new_uninit_slice_in(values.len(), alloc);
                let Some(slots) = $Shared::get_mut(&mut uninit) else {
                    unreachable!("a fresh shared slice has one owner")
                };
                // A panicking `clone` drops the values written so far (the guard) and frees the
                // block (`uninit`'s own drop).
                let mut written = DropPrefix { slots, len: 0 };
                for value in values {
                    let Some(slot) = written.slots.get_mut(written.len) else { unreachable!("one slot per value") };
                    slot.write(value.clone());
                    written.len += 1;
                }
                core::mem::forget(written);
                // SAFETY: every slot was written above.
                Ok(unsafe { uninit.assume_init() })
            }
        }

        impl<A: Allocator> SharedStrIn<A> for $Shared<str, A> {
            fn try_from_str_in(text: &str, alloc: A) -> Result<Self, AllocFailure> {
                let bytes = <$Shared<[u8], A> as SharedSliceIn<u8, A>>::try_from_slice_in(text.as_bytes(), alloc)?;
                let (ptr, alloc) = $Shared::into_raw_with_allocator(bytes);
                // SAFETY: the bytes are a copy of a `str`, so valid UTF-8, and `str` has the
                // layout of `[u8]`; the block came from this allocator.
                Ok(unsafe { $Shared::from_raw_in(ptr as *const str, alloc) })
            }
        }
    };
}

shared_in!(StdArc);
shared_in!(StdRc);

/// The first `len` of `slots`, written, dropped if a clone unwinds before they are all written.
struct DropPrefix<'s, T> {
    slots: &'s mut [core::mem::MaybeUninit<T>],
    len: usize,
}

impl<T> Drop for DropPrefix<'_, T> {
    fn drop(&mut self) {
        if let Some(written) = self.slots.get_mut(..self.len) {
            for slot in written {
                // SAFETY: the first `len` slots were written and are dropped only here, once.
                unsafe { slot.assume_init_drop() };
            }
        }
    }
}

/// The failure for a refused block of `len` values of `T`.
fn refused_as_layout<T>(len: usize) -> AllocFailure {
    match core::alloc::Layout::array::<T>(len) {
        Ok(layout) => AllocFailure::Refused { what: type_name::<T>(), layout },
        Err(_) => AllocFailure::CapacityOverflow { what: type_name::<T>(), len: 0, additional: len },
    }
}

impl<T: ?Sized, C> DropWith<C> for StdArc<T> {
    fn drop_with(self, _cx: C) {}
}

impl<T: ?Sized, C> DropWith<C> for StdRc<T> {
    fn drop_with(self, _cx: C) {}
}

