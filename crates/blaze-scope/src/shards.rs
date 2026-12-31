//! Shared cache-line-padded lookup tables for macro preparation and resolution.

use core::sync::atomic::{AtomicUsize, Ordering};

use alloc::vec::Vec;
use blaze_ids::id::ItemKey;
use hashbrown::HashMap;
use parking_lot::RwLock;

/// Power of two so selection uses a single mask.
pub(crate) const SHARDS: usize = 64;

#[repr(align(128))]
pub(crate) struct CachePadded<T>(pub(crate) T);

impl<T> CachePadded<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }
}

#[inline]
pub(crate) fn shard_of_item_key(key: ItemKey) -> usize {
    // Bytes 0..8 are crate prefix; bytes 8..32 are item hash.
    (usize::from(key.0.0[8]) ^ (usize::from(key.0.0[9]) << 1) ^ (usize::from(key.0.0[10]) << 2))
        & (SHARDS - 1)
}

struct ReadMapShard<K, V> {
    map: RwLock<HashMap<K, V, foldhash::fast::FixedState>>,
    count: AtomicUsize,
}

/// 64-way cache-line-padded `RwLock`-sharded lookup map (Rules 11, 12, 86).
pub(crate) struct ShardedReadMap<K, V> {
    shards: Vec<CachePadded<ReadMapShard<K, V>>>,
}

impl<K: Eq + core::hash::Hash, V> ShardedReadMap<K, V> {
    pub(crate) fn new() -> Self {
        let mut shards = Vec::with_capacity(SHARDS);
        for _ in 0..SHARDS {
            shards.push(CachePadded::new(ReadMapShard {
                map: RwLock::new(HashMap::with_hasher(foldhash::fast::FixedState::default())),
                count: AtomicUsize::new(0),
            }));
        }
        Self { shards }
    }

    // Construction fills every slot. A missing shard would be an invariant violation,
    // never a cache miss or a successful insertion.
    #[inline]
    fn shard(&self, index: usize) -> &ReadMapShard<K, V> {
        &self.shards[index & (SHARDS - 1)].0
    }

    #[inline]
    pub(crate) fn get_with<Q: ?Sized + Eq + core::hash::Hash, R>(
        &self,
        shard: usize,
        key: &Q,
        f: impl FnOnce(&V) -> R,
    ) -> Option<R>
    where
        K: core::borrow::Borrow<Q>,
    {
        self.with_opt(shard, key, |value| value.map(f))
    }

    #[inline]
    pub(crate) fn with_opt<Q: ?Sized + Eq + core::hash::Hash, R>(
        &self,
        shard: usize,
        key: &Q,
        f: impl FnOnce(Option<&V>) -> R,
    ) -> R
    where
        K: core::borrow::Borrow<Q>,
    {
        let guard = self.shard(shard).map.read();
        f(guard.get(key))
    }

    #[inline]
    pub(crate) fn get_copied<Q: ?Sized + Eq + core::hash::Hash>(
        &self,
        shard: usize,
        key: &Q,
    ) -> Option<V>
    where
        K: core::borrow::Borrow<Q>,
        V: Copy,
    {
        self.get_with(shard, key, |value| *value)
    }

    #[inline]
    pub(crate) fn contains_key<Q: ?Sized + Eq + core::hash::Hash>(
        &self,
        shard: usize,
        key: &Q,
    ) -> bool
    where
        K: core::borrow::Borrow<Q>,
    {
        self.shard(shard).map.read().contains_key(key)
    }

    #[inline]
    pub(crate) fn insert(&self, shard: usize, key: K, value: V) {
        let entry = self.shard(shard);
        let mut guard = entry.map.write();
        if guard.insert(key, value).is_none() {
            entry.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.shards.iter().map(|s| s.0.count.load(Ordering::Relaxed)).sum()
    }

    pub(crate) fn for_each_value(&self, mut f: impl FnMut(&V)) {
        for s in self.shards.iter() {
            if s.0.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let guard = s.0.map.read();
            for v in guard.values() {
                f(v);
            }
        }
    }

    pub(crate) fn for_each_entry(&self, mut f: impl FnMut(&K, &V)) {
        for s in self.shards.iter() {
            if s.0.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let guard = s.0.map.read();
            for (k, v) in guard.iter() {
                f(k, v);
            }
        }
    }

    pub(crate) fn any_value(&self, mut f: impl FnMut(&V) -> bool) -> bool {
        for s in self.shards.iter() {
            if s.0.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            let guard = s.0.map.read();
            if guard.values().any(&mut f) {
                return true;
            }
        }
        false
    }

    pub(crate) fn drain_into(self, dst: &mut HashMap<K, V, foldhash::fast::FixedState>) {
        let extra = self.len();
        if extra > 0 {
            dst.reserve(extra);
        }
        for s in self.shards {
            if s.0.count.load(Ordering::Relaxed) == 0 {
                continue;
            }
            for (k, v) in s.0.map.into_inner() {
                dst.insert(k, v);
            }
        }
    }

    pub(crate) fn into_map(self) -> HashMap<K, V, foldhash::fast::FixedState> {
        let total = self.len();
        let mut out =
            HashMap::with_capacity_and_hasher(total, foldhash::fast::FixedState::default());
        self.drain_into(&mut out);
        out
    }
}

impl<V: Copy> ShardedReadMap<ItemKey, V> {
    #[inline]
    pub(crate) fn get(&self, item: ItemKey) -> Option<V> {
        self.get_copied(shard_of_item_key(item), &item)
    }

    pub(crate) fn get_or_insert(&self, item: ItemKey, value: V) -> V {
        let shard = self.shard(shard_of_item_key(item));
        let mut guard = shard.map.write();
        if let Some(&existing) = guard.get(&item) {
            return existing;
        }
        guard.insert(item, value);
        shard.count.fetch_add(1, Ordering::Relaxed);
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blaze_ids::id::ContentId;

    #[test]
    fn first_insert_replacement_and_drain_agree_across_shards() {
        let map = ShardedReadMap::new();
        let key = |index: usize| {
            let mut bytes = [0; 32];
            bytes[8] = u8::try_from(index).expect("test shard index");
            ItemKey(ContentId(bytes))
        };
        for i in 0..SHARDS {
            let item = key(i);
            assert_eq!(shard_of_item_key(item), i);
            assert_eq!(map.get_or_insert(item, i), i);
            assert_eq!(map.get_or_insert(item, SHARDS), i);
            map.insert(i, item, i + 1);
            assert_eq!(map.get(item), Some(i + 1));
        }
        assert_eq!(map.len(), SHARDS);
        let drained = map.into_map();
        assert_eq!(drained.len(), SHARDS);
        for i in 0..SHARDS {
            assert_eq!(drained.get(&key(i)).copied(), Some(i + 1));
        }
    }
}
