//! [`VecDeque`]: std's ring buffer in an allocator the caller names (Phase 5 option A,
//! docs/plan/design/allocator-model.md): `alloc::collections::VecDeque<T, A>`, the arena kept as
//! `A`. The arena deque's methods std lacks are [`crate::cap::DequeCompat`] and
//! [`crate::cap::DequeInCompat`].

/// A double-ended queue of `T` in `A`: std's.
pub type VecDeque<T, A> = alloc::collections::VecDeque<T, A>;
pub(crate) use alloc::collections::vec_deque::{Drain, IntoIter, Iter, IterMut};
