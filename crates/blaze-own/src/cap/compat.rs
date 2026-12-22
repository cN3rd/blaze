//! Transitional (Phase 5, `docs/plan/design/allocator-model.md`): [`crate::cap::Vec`] and
//! [`crate::cap::String`] are std's `Vec` and `String`, on the global heap. These are the
//! arena-vector methods std lacks, kept so callers compile while codemods delete the
//! allocator arguments they pass; the allocator argument is ignored. Each goes once no caller
//! names it.

use alloc::{
    collections::{TryReserveError, TryReserveErrorKind},
    string::String,
    vec::Vec,
};
use core::any::type_name;

use crate::{AllocFailure, DropWith, MayDangleDropWith, vec::Refused};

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
struct Resume<'v, T, F: FnMut(T)> {
    items: &'v mut Vec<T>,
    teardown: &'v mut F,
}

impl<T, F: FnMut(T)> Drop for Resume<'_, T, F> {
    fn drop(&mut self) {
        while let Some(value) = self.items.pop() {
            (self.teardown)(value);
        }
    }
}

fn tear_down<T>(mut items: Vec<T>, mut teardown: impl FnMut(T)) {
    // Last to first, as the arena vector tore down; the guard resumes only if one unwinds.
    let guard = Resume { items: &mut items, teardown: &mut teardown };
    while let Some(value) = guard.items.pop() {
        (guard.teardown)(value);
    }
}

/// The arena vector's methods std's `Vec` lacks (see the module).
pub trait VecCompat<T> {
    fn try_push<C>(&mut self, value: T, alloc: C) -> Result<(), Refused<T>>;
    fn try_extend_from_slice<C>(&mut self, items: &[T], alloc: C) -> Result<(), AllocFailure>
    where
        T: Clone;
    fn try_resize<C>(&mut self, len: usize, value: T, alloc: C) -> Result<(), AllocFailure>
    where
        T: Clone;
    fn clear_and_free<C>(&mut self, alloc: C);
    fn free<C>(self, alloc: C);
    fn drop_in_bump(self);
    fn drop_with_fn<C, F: FnMut(T)>(self, alloc: C, teardown: F);
    fn drop_with_each<A, C: Copy>(self, alloc: A, elem_cx: C)
    where
        T: DropWith<C>;
    fn drop_with_alloc_elems<C: Copy>(self, alloc: C)
    where
        T: DropWith<C>;
    fn get_mut_at(&mut self, index: usize) -> Option<&mut T>;
    fn remove_shift(&mut self, index: usize) -> T;
    fn remove_swap(&mut self, index: usize) -> T;
    fn insert_shift<C>(&mut self, index: usize, value: T, alloc: C);
    fn try_insert_shift<C>(&mut self, index: usize, value: T, alloc: C) -> Result<(), Refused<T>>;
    fn extend_from_iter<C, I: IntoIterator<Item = T>>(&mut self, iter: I, alloc: C);
    fn try_extend_from_iter<C, I: IntoIterator<Item = T>>(&mut self, iter: I, alloc: C) -> Result<(), AllocFailure>;
    fn dedup_with(&mut self, teardown: impl FnMut(T))
    where
        T: PartialEq;
    fn clone_in<C>(&self, alloc: C) -> Self
    where
        T: Clone;
}

impl<T> VecCompat<T> for Vec<T> {
    fn try_push<C>(&mut self, value: T, _: C) -> Result<(), Refused<T>> {
        match self.try_reserve(1) {
            Ok(()) => {
                self.push(value);
                Ok(())
            }
            Err(failure) => Err(Refused { value, why: refused::<T>(failure, 1) }),
        }
    }

    fn try_extend_from_slice<C>(&mut self, items: &[T], _: C) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        self.try_reserve(items.len()).map_err(|failure| refused::<T>(failure, items.len()))?;
        self.extend_from_slice(items);
        Ok(())
    }

    fn try_resize<C>(&mut self, len: usize, value: T, _: C) -> Result<(), AllocFailure>
    where
        T: Clone,
    {
        let more = len.saturating_sub(self.len());
        self.try_reserve(more).map_err(|failure| refused::<T>(failure, more))?;
        self.resize(len, value);
        Ok(())
    }

    fn clear_and_free<C>(&mut self, _: C) {
        *self = Vec::new();
    }

    fn free<C>(self, _: C) {}

    fn drop_in_bump(self) {
        // A bump arena's value was never freed: callers may still point into it. Leaking keeps
        // those pointers valid, as the arena did until its reset.
        core::mem::forget(self);
    }

    fn drop_with_fn<C, F: FnMut(T)>(self, _: C, teardown: F) {
        tear_down(self, teardown);
    }

    fn drop_with_each<A, C: Copy>(self, _: A, elem_cx: C)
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

    fn get_mut_at(&mut self, index: usize) -> Option<&mut T> {
        self.get_mut(index)
    }

    fn remove_shift(&mut self, index: usize) -> T {
        self.remove(index)
    }

    fn remove_swap(&mut self, index: usize) -> T {
        self.swap_remove(index)
    }

    fn insert_shift<C>(&mut self, index: usize, value: T, _: C) {
        self.insert(index, value);
    }

    fn try_insert_shift<C>(&mut self, index: usize, value: T, _: C) -> Result<(), Refused<T>> {
        match self.try_reserve(1) {
            Ok(()) => {
                self.insert(index, value);
                Ok(())
            }
            Err(failure) => Err(Refused { value, why: refused::<T>(failure, 1) }),
        }
    }

    fn extend_from_iter<C, I: IntoIterator<Item = T>>(&mut self, iter: I, _: C) {
        self.extend(iter);
    }

    fn try_extend_from_iter<C, I: IntoIterator<Item = T>>(&mut self, iter: I, _: C) -> Result<(), AllocFailure> {
        self.extend(iter);
        Ok(())
    }

    fn dedup_with(&mut self, mut teardown: impl FnMut(T))
    where
        T: PartialEq,
    {
        let mut kept: Vec<T> = Vec::with_capacity(self.len());
        for value in self.drain(..) {
            if kept.last() == Some(&value) {
                teardown(value);
            } else {
                kept.push(value);
            }
        }
        *self = kept;
    }

    fn clone_in<C>(&self, _: C) -> Self
    where
        T: Clone,
    {
        self.clone()
    }
}

/// The arena string's methods std's `String` lacks (see the module).
pub trait StringCompat {
    fn try_push_str<C>(&mut self, text: &str, alloc: C) -> Result<(), AllocFailure>;
    fn try_push<C>(&mut self, ch: char, alloc: C) -> Result<(), AllocFailure>;
    fn clear_and_free<C>(&mut self, alloc: C);
    fn free<C>(self, alloc: C);
    fn drop_in_bump(self);
    fn clone_in<C>(&self, alloc: C) -> Self;
}

impl StringCompat for String {
    fn try_push_str<C>(&mut self, text: &str, _: C) -> Result<(), AllocFailure> {
        self.try_reserve(text.len()).map_err(|failure| refused::<u8>(failure, text.len()))?;
        self.push_str(text);
        Ok(())
    }

    fn try_push<C>(&mut self, ch: char, _: C) -> Result<(), AllocFailure> {
        self.try_reserve(ch.len_utf8()).map_err(|failure| refused::<u8>(failure, ch.len_utf8()))?;
        self.push(ch);
        Ok(())
    }

    fn clear_and_free<C>(&mut self, _: C) {
        *self = String::new();
    }

    fn free<C>(self, _: C) {}

    fn drop_in_bump(self) {
        // As for `Vec`: never freed in a bump arena, so callers may still point into it.
        core::mem::forget(self);
    }

    fn clone_in<C>(&self, _: C) -> Self {
        self.clone()
    }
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
