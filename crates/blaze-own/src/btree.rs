//! [`BTreeMap`] and [`BTreeSet`]: std's B-trees in an allocator the caller names (Phase 5 option
//! A, docs/plan/design/allocator-model.md): `alloc::collections::BTreeMap<K, V, A>` and
//! `BTreeSet<T, A>`, the arena kept as `A`. The arena map's methods std lacks are
//! [`crate::cap::BTreeMapCompat`] and [`crate::cap::BTreeSetCompat`]
//! (their `try_` growth forms went: std's B-trees cannot refuse a block).

/// An ordered map in `A`: std's.
pub type BTreeMap<K, V, A> = alloc::collections::BTreeMap<K, V, A>;
/// An ordered set in `A`: std's.
pub type BTreeSet<T, A> = alloc::collections::BTreeSet<T, A>;
pub use alloc::collections::btree_map::{
    Entry, IntoIter, Iter, IterMut, Keys, OccupiedEntry, Range, RangeMut, VacantEntry, Values, ValuesMut,
};
pub(crate) use alloc::collections::btree_set::{IntoIter as SetIntoIter, Iter as SetIter, Range as SetRange};
