//! [`Carried`]: a table that outlives a snapshot.

#![forbid(unsafe_code)]

use core::{fmt, hash::Hash};

use foldhash::fast::FixedState;
use hashbrown::HashMap as Map;
use hashbrown::hash_map;

use super::Portable;

/// A table that outlives a snapshot (it is kept across `Memo::next`, or for a session): a map
/// that can only be keyed by a [`Portable`] key, so it never holds an id of a dead arena. An
/// item is its [`crate::id::ItemKey`] here, never its interned id.
///
/// It is a single-owner map (`hashbrown::HashMap` on `FixedState`).
/// Shared between threads, it sits behind a `parking_lot::Mutex`.
pub struct Carried<K: Portable, V> {
    map: Map<K, V, FixedState>,
}

impl<K: Portable + Eq + Hash, V> Carried<K, V> {
    /// An empty table. It allocates nothing until its first insert.
    pub fn new() -> Self {
        Self { map: Map::with_hasher(FixedState::default()) }
    }

    /// An empty table with room for `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self { map: Map::with_capacity_and_hasher(capacity, FixedState::default()) }
    }

    /// Puts `value` under `key`, giving back the value it held before, if any.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.map.insert(key, value)
    }

    /// The value under `key`, if any.
    pub fn get(&self, key: &K) -> Option<&V> {
        self.map.get(key)
    }

    /// The value under `key`, to change in place, if any.
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.map.get_mut(key)
    }

    /// Whether a value is under `key`.
    pub fn contains_key(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    /// Takes the value under `key` out, if any.
    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.map.remove(key)
    }

    /// Keeps only the entries `keep` says yes to.
    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(keep);
    }

    /// The entries, in no order a caller may rely on: an output or a key made from them sorts
    /// them by key first (docs/plan/design/bottom.md section 3).
    pub fn iter(&self) -> hash_map::Iter<'_, K, V> {
        self.map.iter()
    }

    /// How many entries it holds.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether it holds no entry.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl<'a, K: Portable, V> IntoIterator for &'a Carried<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = hash_map::Iter<'a, K, V>;

    fn into_iter(self) -> hash_map::Iter<'a, K, V> {
        self.map.iter()
    }
}

impl<K: Portable + fmt::Debug, V: fmt::Debug> fmt::Debug for Carried<K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Bucket order depends on insertion history and keys need not implement Ord.
        f.debug_struct("Carried").field("len", &self.map.len()).finish_non_exhaustive()
    }
}
