//! [`UnmanagedMap`]: zero-stored-allocator branded linear SwissTable (`24 B` with zero-sized
//! hasher), allocated in the global heap and released by `Drop`.
//!
//! Uses [`crate::raw`]'s allocator-free SwissTable core (`allocate`, `deallocate`, `fill`,
//! `removal`, `growth_plan`, `rehash`, `Live`) so probes, load factor, and slot order match
//! [`crate::Map`] and [`crate::FrameMap`] identically, while storing zero allocator handle and
//! freeing replaced/dropped slabs in the global heap.

extern crate alloc;

use alloc::alloc::Global;
use core::{
    alloc::Allocator,
    fmt,
    iter::FusedIterator,
    mem,
    ptr::NonNull,
};

use blaze_own::{AllocFailure, Brand, BrandedAlloc, DropWith, Refused};

use crate::{
    cap::Compact,
    DropGuard,
    Equivalent, FixedState, KeyHash,
    raw::{self, SLOTS, WHAT, fail},
};

/// Zero-stored-allocator branded linear hash map of `K` to `V` hashed by `S` (`24 B` with
/// zero-sized `S` such as [`FixedState`] or [`crate::BuildKeyHasher`]).
///
/// Mutating operations retain their branded capability argument; storage is released in `Drop`.
///
/// Invariants: `groups` is 0 (`ctrl` dangling, nothing allocated, `items == 0`,
/// `growth_left == 0`) or a power of two whose `limit` fits `u32`; `ctrl` points to a block
/// allocated via `raw::allocate::<(K, V), _>` in `Global`; a slot is
/// initialized iff its control tag is live; `items + growth_left + dead == limit(groups)`.
pub struct UnmanagedMap<'id, K, V, S = FixedState> {
    table: Compact<K, V, S, false>,
    _brand: Brand<'id>,
}

// SAFETY: moving transfers exclusive ownership of the Send entries and hasher.
// No allocator moves with them; the slab is freed in Global.
unsafe impl<K: Send, V: Send, S: Send> Send for UnmanagedMap<'_, K, V, S> {}
// SAFETY: shared access only reads tags and borrows Sync entries and the Sync hasher.
unsafe impl<K: Sync, V: Sync, S: Sync> Sync for UnmanagedMap<'_, K, V, S> {}

impl<'id, K, V> UnmanagedMap<'id, K, V, FixedState> {
    /// An empty map on [`FixedState`]: no allocation, no allocator needed.
    #[inline]
    pub const fn new() -> UnmanagedMap<'id, K, V, FixedState> {
        UnmanagedMap::with_hasher(FixedState)
    }
}

impl<'id, K: Eq, V> UnmanagedMap<'id, K, V, FixedState>
where
    FixedState: KeyHash<K>,
{
    /// An empty map on [`FixedState`] with room for `capacity` entries.
    pub fn try_with_capacity_in<A: Allocator>(
        alloc: &BrandedAlloc<'id, A>,
        capacity: usize,
    ) -> Result<UnmanagedMap<'id, K, V, FixedState>, AllocFailure> {
        UnmanagedMap::try_with_capacity_and_hasher_in(alloc, capacity, FixedState)
    }

    /// [`Self::try_with_capacity_in`], panicking on allocation failure.
    #[track_caller]
    pub fn with_capacity_in<A: Allocator>(
        alloc: &BrandedAlloc<'id, A>,
        capacity: usize,
    ) -> UnmanagedMap<'id, K, V, FixedState> {
        UnmanagedMap::with_capacity_and_hasher_in(alloc, capacity, FixedState)
    }
}

impl<'id, K, V, S> UnmanagedMap<'id, K, V, S> {
    /// An empty map on `hasher`: no allocation, no allocator needed.
    #[inline]
    pub const fn with_hasher(hasher: S) -> UnmanagedMap<'id, K, V, S> {
        UnmanagedMap {
            table: Compact::new(hasher),
            _brand: Brand::PHANTOM,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        // Both counts are bounded by the slab limit validated in usize and u32.
        crate::cap::u32_usize(self.table.items)
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.table.items == 0
    }

    #[inline]
    pub const fn capacity(&self) -> usize {
        // Live and available slots partition the limit with tombstones.
        crate::cap::u32_usize(self.table.items + self.table.growth_left)
    }

    #[inline]
    pub const fn hasher(&self) -> &S {
        &self.table.hasher
    }

    /// Iterates live entries in slot order.
    #[inline]
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter(self.table.iter())
    }

    /// Drops every entry, keeping the allocation.
    #[inline]
    pub fn clear(&mut self) {
        self.table.clear();
    }

    /// Keeps entries where `keep(&k, &mut v)` returns `true`, dropping the rest.
    #[inline]
    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.table.retain(keep);
    }

    /// Iterates live keys in slot order.
    #[inline]
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> + FusedIterator + '_ {
        self.iter().map(|(k, _)| k)
    }

    /// Iterates live values in slot order.
    #[inline]
    pub fn values(&self) -> impl ExactSizeIterator<Item = &V> + FusedIterator + '_ {
        self.iter().map(|(_, v)| v)
    }

    /// Drops every live entry and frees the backing slab.
    
    pub fn free<A: Allocator>(self, _alloc: &BrandedAlloc<'id, A>) {
        drop(self);
    }
}

impl<K, V, S> Drop for UnmanagedMap<'_, K, V, S> {
    fn drop(&mut self) {
        let ctrl = mem::replace(&mut self.table.ctrl, NonNull::dangling());
        let groups = mem::replace(&mut self.table.groups, 0);
        let items = mem::replace(&mut self.table.items, 0);
        let _slab = DropGuard::new((ctrl, groups), |(c, g)| {
            // SAFETY: the table owns its Global allocation until all entries finish dropping.
            unsafe { raw::deallocate::<(K, V), _>(c, crate::cap::u32_usize(g), &Global) };
        });
        // SAFETY: the saved count and tags identify precisely the initialized entries.
        unsafe {
            crate::cap::drop_live_entries::<K, V>(
                ctrl,
                crate::cap::u32_usize(groups),
                crate::cap::u32_usize(items),
            )
        };
    }
}

impl<'id, K: Eq, V, S: KeyHash<K>> UnmanagedMap<'id, K, V, S> {
    /// An empty map on `hasher` with room for `capacity` entries.
    pub fn try_with_capacity_and_hasher_in<A: Allocator>(
        alloc: &BrandedAlloc<'id, A>,
        capacity: usize,
        hasher: S,
    ) -> Result<UnmanagedMap<'id, K, V, S>, AllocFailure> {
        let mut map = UnmanagedMap::with_hasher(hasher);
        match map.try_reserve(alloc, capacity) {
            Ok(()) => Ok(map),
            Err(failure) => {
                map.free(alloc);
                Err(failure)
            }
        }
    }

    /// [`Self::try_with_capacity_and_hasher_in`], panicking on allocation failure.
    #[track_caller]
    pub fn with_capacity_and_hasher_in<A: Allocator>(
        alloc: &BrandedAlloc<'id, A>,
        capacity: usize,
        hasher: S,
    ) -> UnmanagedMap<'id, K, V, S> {
        match UnmanagedMap::try_with_capacity_and_hasher_in(alloc, capacity, hasher) {
            Ok(map) => map,
            Err(failure) => fail(failure),
        }
    }

    /// Looks up `key` without requiring an allocator.
    #[inline]
    pub fn get<Q: ?Sized + Equivalent<K>>(&self, key: &Q) -> Option<&V>
    where
        S: KeyHash<Q>,
    {
        self.table.get(key)
    }

    /// Looks up `key` mutably without requiring an allocator.
    #[inline]
    pub fn get_mut<Q: ?Sized + Equivalent<K>>(&mut self, key: &Q) -> Option<&mut V>
    where
        S: KeyHash<Q>,
    {
        self.table.get_mut(key)
    }

    /// Returns `true` if `key` is present.
    #[inline]
    pub fn contains_key<Q: ?Sized + Equivalent<K>>(&self, key: &Q) -> bool
    where
        S: KeyHash<Q>,
    {
        self.table.contains_key(key)
    }

    /// Reserves room for `additional` more entries without reallocating.
    pub fn try_reserve<A: Allocator>(
        &mut self,
        alloc: &BrandedAlloc<'id, A>,
        additional: usize,
    ) -> Result<(), AllocFailure> {
        let left = crate::cap::u32_usize(self.table.growth_left);
        match raw::growth_plan(self.len(), left, self.table.groups_usize(), additional)? {
            None => Ok(()),
            Some(capacity) => self.try_resize(alloc, capacity),
        }
    }

    /// [`Self::try_reserve`], panicking on allocation failure.
    #[track_caller]
    pub fn reserve<A: Allocator>(&mut self, alloc: &BrandedAlloc<'id, A>, additional: usize) {
        if let Err(failure) = self.try_reserve(alloc, additional) {
            fail(failure);
        }
    }

    #[cold]
    #[inline(never)]
    fn try_resize<A: Allocator>(
        &mut self,
        _alloc: &BrandedAlloc<'id, A>,
        capacity: usize,
    ) -> Result<(), AllocFailure> {
        let overflow = AllocFailure::CapacityOverflow {
            what: WHAT,
            len: self.len(),
            additional: capacity.saturating_sub(self.len()),
        };
        if capacity <= self.len() {
            return Err(overflow);
        }
        let groups = raw::groups_for(capacity)?;
        let Ok(groups32) = u32::try_from(groups) else {
            return Err(overflow);
        };
        let growth_left = crate::cap::group_limit(groups32)?.checked_sub(self.table.items).ok_or(overflow)?;
        let (ctrl, slots) = raw::allocate::<(K, V), _>(&Global, groups)?;
        // SAFETY: this block was just allocated for these groups of pairs.
        debug_assert_eq!(slots, unsafe { crate::cap::slots_of::<(K, V)>(ctrl, groups) });
        // If `hash_of` panics during rehash, `self` still owns every entry and the fresh slab
        // owns nothing, so free the fresh slab on unwind.
        let fresh_guard = DropGuard::new((ctrl, groups), |(c, g)| {
            // SAFETY: fresh block allocated above in Global, owns no live values on panic.
            unsafe { raw::deallocate::<(K, V), _>(c, g, &Global) };
        });
        // SAFETY: `self.table.parts()` holds `self.len()` live values; fresh block has `limit(groups) >= capacity > len`
        // and does not overlap `self`.
        let moved = unsafe {
            raw::rehash(
                self.table.parts(),
                self.len(),
                raw::Parts { ctrl, slots, groups },
                |entry: &(K, V)| self.table.hash_of(&entry.0),
            )
        };
        debug_assert_eq!(moved, self.len());
        let _ = DropGuard::dismiss(fresh_guard);
        let old_ctrl = self.table.ctrl;
        let old_groups = self.table.groups_usize();
        self.table.ctrl = ctrl;
        self.table.groups = groups32;
        self.table.growth_left = growth_left;
        // SAFETY: the saved pointer and group count describe the old slab in this
        // Global heap (or zero groups). The new slab now owns every entry.
        unsafe { raw::deallocate::<(K, V), _>(old_ctrl, old_groups, &Global) };
        Ok(())
    }

    fn slot_for<A: Allocator>(
        &mut self,
        alloc: &BrandedAlloc<'id, A>,
        hash: u64,
        key: &K,
    ) -> Result<Result<usize, blaze_swiss::At<SLOTS>>, AllocFailure> {
        if self.table.growth_left > 0 {
            return Ok(self.table.probe(hash, key));
        }
        if let Some(index) = self.table.find(hash, key) {
            return Ok(Ok(index));
        }
        self.try_reserve(alloc, 1)?;
        Ok(Err(blaze_swiss::vacant(hash, self.table.groups_usize(), |group| self.table.word(group))))
    }

    /// Inserts `(key, value)`, returning the previous value if `key` was present.
    pub fn try_insert<A: Allocator>(
        &mut self,
        alloc: &BrandedAlloc<'id, A>,
        key: K,
        value: V,
    ) -> Result<Option<V>, Refused<(K, V)>> {
        let hash = self.table.hash_of(&key);
        match self.slot_for(alloc, hash, &key) {
            Ok(Ok(index)) => Ok(Some(mem::replace(&mut self.table.slot_entry_mut(index).1, value))),
            Ok(Err(at)) => {
                self.table.put(at, hash, (key, value));
                Ok(None)
            }
            Err(why) => Err(Refused { value: (key, value), why }),
        }
    }

    /// [`Self::try_insert`], panicking on allocation failure.
    #[track_caller]
    pub fn insert<A: Allocator>(
        &mut self,
        alloc: &BrandedAlloc<'id, A>,
        key: K,
        value: V,
    ) -> Option<V> {
        match self.try_insert(alloc, key, value) {
            Ok(old) => old,
            Err(refused) => fail(refused.why),
        }
    }

    /// Removes `key`, returning its value if present.
    pub fn remove<Q: ?Sized + Equivalent<K>>(&mut self, key: &Q) -> Option<V>
    where
        S: KeyHash<Q>,
    {
        let index = self.table.find_key(key)?;
        Some(self.table.take(index).1)
    }
}

impl<K: fmt::Debug, V: fmt::Debug, S> fmt::Debug for UnmanagedMap<'_, K, V, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// Iterator over live `(&K, &V)` entries of an [`UnmanagedMap`].
pub struct Iter<'a, K, V>(crate::cap::Iter<'a, K, V>);

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.0.next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {}
impl<K, V> FusedIterator for Iter<'_, K, V> {}

#[cfg(test)]
mod tests {
    use core::cell::Cell;
    use core::mem::size_of;

    use blaze_own::testing::Counting;
    use blaze_own::{BrandedAlloc, DropWith};

    use crate::BuildKeyHasher;

    use super::UnmanagedMap;

    struct DropTrack<'a>(&'a Cell<usize>);

    impl Drop for DropTrack<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    struct PanickingDrop<'a> {
        drops: &'a Cell<usize>,
        panic: bool,
    }

    impl Drop for PanickingDrop<'_> {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
            assert!(!self.panic, "deliberate destructor panic");
        }
    }

    #[test]
    fn unmanaged_map_releases_all_entries_on_destructor_panic() {
        let drops = Cell::new(0);
        let counting = Counting::new(blaze_own::testing::heap().alloc());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            BrandedAlloc::scope(&counting, |alloc| {
                let mut map = UnmanagedMap::<u32, PanickingDrop<'_>>::new();
                for key in 0..8 {
                    map.insert(alloc, key, PanickingDrop { drops: &drops, panic: key == 3 });
                }
            });
        }));
        assert!(result.is_err());
        assert_eq!(drops.get(), 8);
        counting.assert_empty();
    }

    #[test]
    fn unmanaged_map_implicit_drop_and_clear_drop_entries_once() {
        let drops = Cell::new(0);
        let counting = Counting::new(blaze_own::testing::heap().alloc());
        BrandedAlloc::scope(&counting, |alloc| {
            let mut map = UnmanagedMap::<u32, DropTrack<'_>>::new();
            map.insert(alloc, 1, DropTrack(&drops));
            map.insert(alloc, 2, DropTrack(&drops));
            map.clear();
            assert_eq!(drops.get(), 2);
            map.insert(alloc, 3, DropTrack(&drops));
        });
        assert_eq!(drops.get(), 3);
        counting.assert_empty();
    }

    #[test]
    fn unmanaged_map_size_is_24_bytes_and_zero_leak_on_counting() {
        assert_eq!(size_of::<UnmanagedMap<'_, [u8; 32], u32, BuildKeyHasher>>(), 24);
        assert_eq!(size_of::<UnmanagedMap<'_, u64, u32>>(), 24);

        let counting = Counting::new(blaze_own::testing::heap().alloc());
        BrandedAlloc::scope(&counting, |alloc| {
            let mut map: UnmanagedMap<'_, [u8; 32], u32, BuildKeyHasher> =
                UnmanagedMap::with_hasher(BuildKeyHasher::default());
            assert!(map.is_empty());

            for i in 0u32..512 {
                let mut k = [0u8; 32];
                k[..4].copy_from_slice(&i.to_le_bytes());
                assert_eq!(map.insert(alloc, k, i * 3), None);
            }
            assert_eq!(map.len(), 512);

            for i in 0u32..512 {
                let mut k = [0u8; 32];
                k[..4].copy_from_slice(&i.to_le_bytes());
                assert_eq!(map.get(&k), Some(&(i * 3)));
                if i % 2 == 0 {
                    assert_eq!(map.insert(alloc, k, i * 7), Some(i * 3));
                }
            }
            for i in (0u32..512).step_by(3) {
                let mut k = [0u8; 32];
                k[..4].copy_from_slice(&i.to_le_bytes());
                assert!(map.remove(&k).is_some());
                assert!(!map.contains_key(&k));
            }
            map.retain(|_, v| *v % 5 != 0);
            assert_eq!(map.iter().count(), map.len());
            map.clear();
            assert!(map.is_empty());

            let k = [0xAAu8; 32];
            map.insert(alloc, k, 99);
            let Some(value) = map.get_mut(&k) else { panic!("inserted key missing") };
            *value = 100;
            assert_eq!(map.get(&k), Some(&100));

            drop(map);
        });
        counting.assert_empty();
    }

    #[test]
    fn unmanaged_map_try_with_capacity_consumes_linear_map_on_error() {
        let counting = Counting::new(blaze_own::testing::heap().alloc());
        BrandedAlloc::scope(&counting, |alloc| {
            match UnmanagedMap::<u64, u32>::try_with_capacity_in(alloc, usize::MAX) {
                Ok(m) => {
                    m.free(alloc);
                    panic!("usize::MAX capacity must fail");
                }
                Err(_) => {}
            }

            let mut map = match UnmanagedMap::<u64, u32>::try_with_capacity_in(alloc, 16) {
                Ok(map) => map,
                Err(error) => panic!("small capacity failed: {error:?}"),
            };
            assert!(map.capacity() >= 16);
            assert_eq!(map.insert(alloc, 42, 7), None);
            assert_eq!(map.get(&42), Some(&7));
            map.free(alloc);
        });
        counting.assert_empty();
    }
}
