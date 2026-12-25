use blaze_own::cap::VecCompat;
use core::ops::{Deref, DerefMut};

use hashbrown::HashMap as Map;
use blaze_own::cap::{BrandedVecIdx, String, Vec};
use blaze_own::{Alloc, BrandedAlloc, DropWith, LinearGuard};

/// Temporary columns never leave the writer's allocator scope. Keep cleanup
/// armed across fallible row conversion and release through that same brand.
pub(crate) fn scoped_vec<'cx, 'id, 'a, T>(
    cx: &'cx BrandedAlloc<'id, Alloc<'a>>,
    capacity: usize,
) -> BrandedVecIdx<'id, T, usize> {
    let mut values = BrandedVecIdx::<T, usize>::new();
    values.reserve(cx, capacity);
    values
}

// Keep the allocation grant with the cleanup callback for owners that may be dropped.
type WithAlloc<'a, T> = (T, Alloc<'a>);
type Cleanup<'a, T> = WithAlloc<'a, T>;

pub(crate) type ScratchMap<'a, K, V> = Cleanup<'a, Map<K, V, foldhash::fast::FixedState>>;
pub(crate) type ScratchString<'a> = Cleanup<'a, String>;

pub(crate) fn scratch_map<'a, K, V>(alloc: Alloc<'a>) -> ScratchMap<'a, K, V> {
    fn release<K, V>( (map, _alloc): WithAlloc<'_, Map<K, V, foldhash::fast::FixedState>>) {
        drop(map);
    }
    (Map::with_hasher(foldhash::fast::FixedState::with_seed(0)), alloc)
}

pub(crate) fn scratch_string(alloc: Alloc<'_>) -> ScratchString<'_> {
    fn release( (text, alloc): WithAlloc<'_, String>) {
        drop(text);
    }
    (String::new(), alloc)
}

pub(crate) struct ScratchVec<'a, T>(Cleanup<'a, Vec<T>>);

impl<'a, T> ScratchVec<'a, T> {
    pub(crate) fn new_in(alloc: Alloc<'a>) -> Self {
        Self::guard(Vec::new(), alloc)
    }

    pub(crate) fn with_capacity_in(capacity: usize, alloc: Alloc<'a>) -> Self {
        Self::guard(Vec::with_capacity(capacity), alloc)
    }

    pub(crate) fn from_elem_in(value: T, len: usize, alloc: Alloc<'a>) -> Self
    where
        T: Clone,
    {
        Self::guard(Vec::from_iter(core::iter::repeat_n(value, len)), alloc)
    }

    pub(crate) fn from_slice_in(values: &[T], alloc: Alloc<'a>) -> Self
    where
        T: Clone,
    {
        Self::guard(<[_]>::to_vec(values), alloc)
    }

    pub(crate) fn from_iter_in(values: impl IntoIterator<Item = T>, alloc: Alloc<'a>) -> Self {
        let mut out = Self::new_in(alloc);
        out.extend(values);
        out
    }

    pub(crate) fn free( self) {
        let (values, alloc) = self.0;
        drop(values);
    }

    pub(crate) fn alloc(&self) -> Alloc<'a> {
        self.0.1
    }

    pub(crate) fn dedup(&mut self)
    where
        T: Copy + PartialEq,
    {
        self.dedup_by(|a, b| a == b);
    }

    fn guard( values: Vec<T>, alloc: Alloc<'a>) -> Self {
        fn release<T>( (values, alloc): (Vec<T>, Alloc<'_>)) {
            drop(values);
        }
        Self((values, alloc))
    }

    pub(crate) fn dedup_by(&mut self, same: impl FnMut(&T, &T) -> bool)
    where
        T: Copy,
    {
        let kept = dedup_prefix(self, same);
        self.truncate(kept);
    }
}

pub(crate) fn dedup_prefix<T: Copy>(values: &mut [T], mut same: impl FnMut(&T, &T) -> bool) -> usize {
    let mut kept = 0;
    for i in 0..values.len() {
        if kept == 0 || !same(&values[i], &values[kept - 1]) {
            values[kept] = values[i];
            kept += 1;
        }
    }
    kept
}

impl<T> Deref for ScratchVec<'_, T> {
    type Target = Vec<T>;

    fn deref(&self) -> &Vec<T> {
        &self.0.0
    }
}

impl<T> DerefMut for ScratchVec<'_, T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.0.0
    }
}
