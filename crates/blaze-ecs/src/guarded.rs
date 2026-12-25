//! Allocation guards and fallible formatting for clients of the ECS.
//!
//! Use [`guard_in`] for a lifetime-bound owner such as a world, [`guard`] for an
//! independent value, and [`guard_vec_linear`] for a vector of linear elements.

use blaze_own::cap::VecCompat;
use core::fmt::{self, Write as _};

use blaze_own::cap::{
    self, BTreeMap, BTreeSet, BitCol as CapBitCol, FlatMap as CapFlatMap, String as CapString, VecIdx,
};
use blaze_own::{Alloc, AllocFailure, Arena, Bump, DropWith, FixedString, LenIdx, LinearGuard};

use super::error::EcsError;

/// Covariant linear teardown guard pairing a `` value with its owning `Alloc<'a>`.
///
/// Matches Blaze's canonical `Guarded<'a, T>` pattern with zero `as` casts.
pub type Guarded<'a, T> = (T, Alloc<'a>);

/// Lifetime-bound linear teardown guard for types that implement `DropWith<Alloc<'a>>` (for
/// example `World<'a>`, `Table<'a>`, `cap::Vec<Table<'a>>`, `cap::Vec<DeferredOp<'a>>`).
pub type GuardedIn<'a, T> = (T, Alloc<'a>);

/// Wrap a `` value in a [`Guarded`] so early `?` returns always tear it down.
#[inline]
pub fn guard<'a, T>(
     value: T,
    alloc: Alloc<'a>,
) -> Guarded<'a, T> {
    fn release<T>( (value, alloc): (T, Alloc<'_>)) {
        drop(value);
    }
    let release_fn: for<'b> fn((T, Alloc<'b>)) = release::<T>;
    (value, alloc)
}

/// Dismiss a [`Guarded`] without running teardown, returning the linear value.
#[inline]
pub fn dismiss<'a, T>( g: Guarded<'a, T>) -> T {
    let (value, _alloc) = g;
    value
}

/// Wrap a `'a`-bound `` value in a [`GuardedIn`] so early `?` returns always tear
/// it down via `DropWith<Alloc<'a>>`.
#[inline]
pub fn guard_in<'a, T>(
     value: T,
    alloc: Alloc<'a>,
) -> GuardedIn<'a, T> {
    let release_fn: fn((T, Alloc<'a>)) = |(value, alloc)| drop(value);
    (value, alloc)
}

/// Dismiss a [`GuardedIn`] without running teardown, returning the linear value.
#[inline]
pub fn dismiss_in<'a, T>( g: GuardedIn<'a, T>) -> T {
    let (value, _alloc) = g;
    value
}

/// Guard a [`cap::Vec`] of `` elements so early `?` returns run `T::drop_with(alloc)`
/// on every pushed element before freeing the vector buffer.
#[inline]
pub fn guard_vec_linear<'a, T>(
     value: cap::Vec<T>,
    alloc: Alloc<'a>,
) -> cap::Vec<T> {
    let release_fn: fn((cap::Vec<T>, Alloc<'a>)) = |(value, alloc)| alloc.elements(value);
    value
}

/// Guard a [`CapFlatMap`] with `` keys so early `?` returns run `K::drop_with(alloc)`
/// on every entry before freeing the map buffer.
#[inline]
pub(crate) fn guard_flatmap_linear_key<'a, K, V>(
     value: CapFlatMap<K, V>,
    alloc: Alloc<'a>,
) -> GuardedIn<'a, CapFlatMap<K, V>> {
    let release_fn: fn((CapFlatMap<K, V>, Alloc<'a>)) = |(value, alloc)| alloc.keys(value);
    (value, alloc)
}

/// Push a `` element onto a [`cap::Vec`], properly consuming the element via
/// [`DropWith`] if allocation is refused.
#[inline]

pub(crate) fn push_linear<T>(
     vec: &mut cap::Vec<T>,
     value: T
) -> Result<(), EcsError>
{
    push_linear_in(vec, value)
}

/// Push a `` element onto a [`cap::Vec`] where `T: DropWith<Alloc<'a>>` (for `'a`-bound
/// linear structs such as `Table<'a>` or `Observer<'a>`).
#[inline]

pub(crate) fn push_linear_in<'a, T>(
     vec: &mut cap::Vec<T>,
     value: T
) -> Result<(), EcsError>
{
    vec.push(value);
    Ok(())
}

/// Insert `(key, value)` into a [`CapFlatMap`] with a `` key and non-linear value,
/// guaranteeing `key` is never dropped implicitly on overwrite or refusal.
#[inline]

pub(crate) fn insert_linear_key<'a, K: Ord, V>(
     map: &mut CapFlatMap<K, V>,
     key: K,
    value: V,
    alloc: Alloc<'a>,
) -> Result<Option<V>, EcsError>
{
    if let Some(slot) = map.get_mut(&key) {
        let prev = core::mem::replace(slot, value);
        drop(key);
        return Ok(Some(prev));
    }
    match map.try_insert(key, value) {
        Ok(prev) => Ok(prev),
        Err(refused) => {
            drop(refused.value.0);
            Err(EcsError::Alloc(refused.why))
        }
    }
}

/// Insert a self-freeing key; discarded keys and refused entries drop normally.
#[inline]
pub(crate) fn insert_owned_key<K: Ord, V>(
    map: &mut CapFlatMap<K, V>,
    key: K,
    value: V,
) -> Result<Option<V>, EcsError> {
    map.try_insert(key, value).map_err(|refused| EcsError::Alloc(refused.why))
}

/// Insert `(key, value)` into a [`CapFlatMap`] with a non-linear key and a ``
/// value, properly consuming any replaced previous value or refused value via [`DropWith`].
#[inline]

pub(crate) fn insert_linear_val<'a, K: Ord, V>(
     map: &mut CapFlatMap<K, V>,
    key: K,
     value: V,
    alloc: Alloc<'a>,
) -> Result<(), EcsError>
{
    match map.try_insert(key, value) {
        Ok(Some(prev)) => {
            drop(prev);
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(refused) => {
            drop(refused.value.1);
            Err(EcsError::Alloc(refused.why))
        }
    }
}

/// Insert a self-freeing value; overwritten and refused entries drop normally.
#[inline]
pub(crate) fn insert_owned_val<K: Ord, V>(
    map: &mut CapFlatMap<K, V>,
    key: K,
    value: V,
) -> Result<(), EcsError> {
    map.try_insert(key, value).map_err(|refused| EcsError::Alloc(refused.why))?;
    Ok(())
}

#[inline]

pub(crate) fn flatmap_get_mut<'m, K: Ord, V>(
     map: &'m mut CapFlatMap<K, V>,
    key: &K,
) -> Option<&'m mut V> {
    map.get_mut(key)
}

#[inline]

pub(crate) fn flatmap_remove_entry<K: Ord + core::borrow::Borrow<Q>, V, Q: Ord + ?Sized>(
     map: &mut CapFlatMap<K, V>,
    key: &Q,
) -> Option<(K, V)> {
    map.remove_entry(key)
}

#[inline]

pub(crate) fn flatmap_iter_mut<K, V>(
     map: &mut CapFlatMap<K, V>,
) -> blaze_own::sorted::IterMut<'_, K, V> {
    map.iter_mut()
}

#[inline]

pub(crate) fn flatmap_pop_last<K, V>(
     map: &mut CapFlatMap<K, V>,
) -> Option<(K, V)> {
    map.pop_last()
}

#[inline]

pub(crate) fn get_two_mut<T>(
     values: &mut cap::Vec<T>,
    lower: usize,
    upper: usize,
) -> Option<(&mut T, &mut T)> {
    if lower >= upper || upper >= values.len() {
        return None;
    }
    let (left, right) = values.as_mut_slice().split_at_mut(upper);
    Some((left.get_mut(lower)?, right.get_mut(0)?))
}

mod sealed {
    pub trait Context {}
    impl Context for super::Alloc<'_> {}
    impl Context for super::Bump<'_> {}
    impl Context for super::Arena<'_> {}
}

/// Teardown context for ECS owners. Only `Alloc`, `Bump` and `Arena` can
/// determine whether a drained buffer needs a separate deallocation.
pub trait Release: Copy + sealed::Context {
    
    fn buffer<T>(self, items: cap::Vec<T>);

    
    fn drain<T>(self, items: cap::Vec<T>, mut release: impl FnMut(T)) {
        // Pop before calling user teardown. If it unwinds, the guard resumes
        // at the preceding element and returns the empty buffer to its context.
        let mut pending = items;
        while let Some(item) = pending.pop() {
            release(item);
        }
    }

    
    fn tree<K, V>(self, items: BTreeMap<K, V>);

    
    fn set<T>(self, items: BTreeSet<T>);

    
    fn toggles(self, bits: Option<CapBitCol>);

    
    fn elements<T>(self, items: cap::Vec<T>) {
        self.drain(items, |item| drop(item));
    }

    
    fn keys<K, V>(self, map: CapFlatMap<K, V>) {
        self.drain(map.into_vec(), |(key, _)| drop(key));
    }

    
    fn values<K, V>(self, map: CapFlatMap<K, V>) {
        self.drain(map.into_vec(), |(_, value)| drop(value));
    }
}

/// Ties lifetime-bound owners to the same lifetime as their teardown context.
pub trait ReleaseIn<'a>: Release {}

impl<'a> ReleaseIn<'a> for Alloc<'a> {}

impl Release for Alloc<'_> {
    #[inline]
    
    fn buffer<T>(self, items: cap::Vec<T>) {
        drop(items);
    }

    #[inline]
    
    fn drain<T>(self, items: cap::Vec<T>, release: impl FnMut(T)) {
        items.into_iter().rev().for_each(release);
    }

    #[inline]
    
    fn tree<K, V>(self, items: BTreeMap<K, V>) {
        drop(items);
    }

    #[inline]
    
    fn set<T>(self, items: BTreeSet<T>) {
        drop(items);
    }

    #[inline]
    
    fn toggles(self, bits: Option<CapBitCol>) {
        drop(bits);
    }
}

impl<'a> ReleaseIn<'a> for Bump<'a> {}

impl Release for Bump<'_> {
    #[inline]
    
    fn buffer<T>(self, items: cap::Vec<T>) {
        drop(items);
    }

    #[inline]
    
    fn tree<K, V>(self, items: BTreeMap<K, V>) {
        drop(items);
    }

    #[inline]
    
    fn set<T>(self, items: BTreeSet<T>) {
        drop(items);
    }

    #[inline]
    
    fn toggles(self, bits: Option<CapBitCol>) {
        drop(bits);
    }
}

impl<'a> ReleaseIn<'a> for Arena<'a> {}

impl Release for Arena<'_> {
    #[inline]
    
    fn buffer<T>(self, items: cap::Vec<T>) {
        drop(items);
    }

    #[inline]
    
    fn tree<K, V>(self, items: BTreeMap<K, V>) {
        drop(items);
    }

    #[inline]
    
    fn set<T>(self, items: BTreeSet<T>) {
        drop(items);
    }

    #[inline]
    
    fn toggles(self, bits: Option<CapBitCol>) {
        drop(bits);
    }
}

/// O(1) swap-remove of bit `row` inside a [`CapBitCol`], preserving alignment with a table's
/// swap-removed entity slice. Returns the removed bit value if `row < len`.
#[inline]
pub(crate) fn bitcol_swap_remove(bits: &mut CapBitCol, row: usize) -> Option<bool> {
    let len = bits.len();
    if row >= len {
        return None;
    }
    let last = bits.pop()?;
    if row < bits.len() {
        let prev = bits.get(row)?;
        bits.set(row, last);
        Some(prev)
    } else {
        Some(last)
    }
}

/// Safe `fmt::Write` adapter over [`CapString`] that records any [`AllocFailure`] instead of
/// panicking or silently swallowing allocation refusal.
pub struct CapStringWriter<'s, 'a> {
    out: &'s mut CapString,
    alloc: Alloc<'a>,
    err: Option<AllocFailure>,
}

impl<'s, 'a> CapStringWriter<'s, 'a> {
    #[inline]
    pub fn new(out: &'s mut CapString, alloc: Alloc<'a>) -> Self {
        Self { out, alloc, err: None }
    }

    #[inline]
    pub fn finish(self) -> Result<(), AllocFailure> {
        match self.err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl fmt::Write for CapStringWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.err.is_some() {
            return Err(fmt::Error);
        }
        {
            if let Err(e) = Ok::<_, blaze_own::AllocFailure>(self.out.push_str(s)) {
                self.err = Some(e);
                return Err(fmt::Error);
            }
        }
        Ok(())
    }
}

/// Convert a finite `f64` to `f32` without integer/float `as` casts (Rule 106) by formatting to a
/// stack buffer and parsing via Eisel-Lemire exact rounding.
#[inline]
pub fn f64_to_f32_no_cast(v: f64) -> Option<f32> {
    if !v.is_finite() {
        return None;
    }
    // Every binary32 midpoint has at most 113 significant decimal digits
    // (25-bit numerator times at most 5^150). Preserve exact ties, even
    // for subnormals, and bound output length independently of exponent.
    let mut buf = FixedString::<128>::new();
    if write!(buf, "{v:.113e}").is_err() {
        return None;
    }
    match buf.as_str().parse::<f32>() {
        Ok(parsed) if parsed.is_finite() => Some(parsed),
        Ok(_) | Err(_) => None,
    }
}

#[cfg(test)]
#[test]
fn bump_and_arena_drain_each_element_once_in_reverse() -> Result<(), AllocFailure> {
    blaze_own::testing::with_arena(|arena| {
        { 
            let items = blaze_own::cap::try_to_vec(&[1, 2, 3])?;
            let mut expected = [3, 2, 1].into_iter();
            arena.bump().drain(items, |item| assert_eq!(expected.next(), Some(item)));
            assert_eq!(expected.next(), None);

            let items = <[_]>::to_vec(&[4u8, 5, 6]);
            let mut expected = [6, 5, 4].into_iter();
            arena.drain(items, |item| assert_eq!(expected.next(), Some(item)));
            assert_eq!(expected.next(), None);
        }
        Ok(())
    })
}
