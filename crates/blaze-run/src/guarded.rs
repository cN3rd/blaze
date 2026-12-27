//! Owned buffers with normal element drop glue.
use core::fmt;
use core::ops::{Deref, DerefMut};

use alloc::{string::String, vec::Vec};
/// An owned sequence. Only the slice is exposed.
pub struct GuardedVec<T>(Vec<T>);

impl<T> GuardedVec<T> {
    pub fn new() -> Self {
        Self(Vec::new())
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self(Vec::with_capacity(capacity))
    }

    pub fn as_slice(&self) -> &[T] {
        self.0.as_slice()
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        self.0.as_mut_slice()
    }

    pub fn push(&mut self, value: T) {
        { self.0.push(value) }
    }

    pub fn pop(&mut self) -> Option<T> {
        self.0.pop()
    }

    pub fn remove_shift(&mut self, index: usize) -> Option<T> {
        self.as_slice().get(index)?;
        Some(self.0.remove(index))
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    // Move retained items into the prefix without cloning. The displaced
    // elements stay initialized until truncate, including on predicate panic.
    fn compact(&mut self, mut keep: impl FnMut(&T, Option<&T>) -> bool) {
        let mut kept: usize = 0;
        let mut i = 0;
        while let Some(item) = self.get(i) {
            if keep(item, kept.checked_sub(1).and_then(|last| self.get(last))) {
                if kept != i {
                    self.swap(kept, i);
                }
                kept += 1;
            }
            i += 1;
        }
        self.truncate(kept);
    }

    pub fn dedup_by(&mut self, mut same: impl FnMut(&T, &T) -> bool) {
        self.compact(|item, previous| previous.is_none_or(|first| !same(item, first)));
    }

    pub fn dedup(&mut self)
    where
        T: PartialEq,
    {
        self.dedup_by(|later, first| later == first);
    }
}

impl<T: Clone> GuardedVec<T> {
    pub fn from_slice(values: &[T]) -> Self {
        Self(<[_]>::to_vec(values))
    }

    pub fn from_elem(value: T, len: usize) -> Self {
        Self(Vec::from_iter(core::iter::repeat_n(value, len)))
    }

    pub fn extend_from_slice(&mut self, values: &[T]) {
        { self.0.extend_from_slice(values) }
    }

    pub fn resize(&mut self, len: usize, value: T) {
        { self.0.resize(len, value) }
    }
}

impl<T> Extend<T> for GuardedVec<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        { self.0.extend(iter) }
    }
}

impl<T> Deref for GuardedVec<T> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<T> DerefMut for GuardedVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        self.as_mut_slice()
    }
}

impl<'s, T> IntoIterator for &'s GuardedVec<T> {
    type Item = &'s T;
    type IntoIter = core::slice::Iter<'s, T>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Pops in original order. Dropping the iterator releases all unread elements.
pub struct IntoIter<T>(GuardedVec<T>);

impl<T> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.pop()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.0.len();
        (len, Some(len))
    }
}

impl<T> IntoIterator for GuardedVec<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(mut self) -> Self::IntoIter {
        self.reverse();
        IntoIter(self)
    }
}

impl<T: Clone> Clone for GuardedVec<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: fmt::Debug> fmt::Debug for GuardedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: PartialEq> PartialEq for GuardedVec<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for GuardedVec<T> {}

impl<T> From<Vec<T>> for GuardedVec<T> {
    fn from(values: Vec<T>) -> Self {
        Self(values)
    }
}

/// Owned UTF-8.
pub struct GuardedString(String);

impl GuardedString {
    pub fn new() -> Self {
        Self(String::new())
    }

    pub fn from_str(text: &str) -> Self {
        Self(String::from(text))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn push_str(&mut self, text: &str) {
        { self.0.push_str(text) }
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl<T> GuardedVec<T> {
    pub fn reserve(&mut self, additional: usize) {
        { self.0.reserve(additional) }
    }

    pub fn try_reserve(
        &mut self,
        additional: usize,
    ) -> Result<(), alloc::collections::TryReserveError> {
        self.0.try_reserve(additional)
    }

    pub fn remove_swap(&mut self, index: usize) -> Option<T> {
        self.as_slice().get(index)?;
        Some(self.0.swap_remove(index))
    }

    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.compact(|item, _| keep(item));
    }

    /// Drain the whole sequence in insertion order, retaining the allocation.
    pub fn drain(&mut self, _: core::ops::RangeFull) -> Drain<'_, T> {
        self.reverse();
        Drain(self)
    }
}

pub struct Drain<'s, T>(&'s mut GuardedVec<T>);

impl<T> Iterator for Drain<'_, T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.pop()
    }
}

impl<T> Drop for Drain<'_, T> {
    fn drop(&mut self) {
        self.0.clear();
    }
}

impl<T> Default for GuardedVec<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
impl<T> FromIterator<T> for GuardedVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut values = Self::default();
        values.extend(iter);
        values
    }
}

#[cfg(test)]
#[test]
fn invalid_removals_leave_the_sequence_intact() {
    let mut items = GuardedVec::from_iter([1, 2, 3]);
    assert_eq!(items.remove_swap(3), None);
    assert_eq!(items.remove_shift(usize::MAX), None);
    assert_eq!(items.as_slice(), &[1, 2, 3]);
    assert_eq!(items.remove_swap(0), Some(1));
    assert_eq!(items.remove_shift(0), Some(3));
    assert_eq!(items.pop(), Some(2));
    assert_eq!(items.remove_swap(0), None);
}

#[cfg(test)]
#[test]
fn dropping_a_partial_drain_releases_only_unread_elements() {
    use core::cell::Cell;

    struct Item<'a>(usize, &'a Cell<usize>);
    impl Drop for Item<'_> {
        fn drop(&mut self) {
            self.1.set(self.1.get() + 1);
        }
    }

    let drops = Cell::new(0);
    let mut items = GuardedVec::new();
    items.extend((0..4).map(|i| Item(i, &drops)));
    let first = crate::test_support::must_some(items.drain(..).next(), "first item");
    assert_eq!(first.0, 0);
    assert_eq!(drops.get(), 3);
    assert!(items.is_empty());
    drop(first);
    assert_eq!(drops.get(), 4);
}
