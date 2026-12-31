use crate::error::{StreamError, Table};
use alloc::vec::Vec;

/// A bounded column used by expansion records and token streams.
pub struct GuardedVec<T>(Vec<T>);

impl<T> GuardedVec<T> {
    /// Start an empty column.
    pub fn empty() -> Self {
        Self::new(Vec::new())
    }

    pub fn as_slice(&self) -> &[T] {
        self.0.as_slice()
    }

    pub fn push(&mut self, value: T) {
        self.0.push(value);
    }

    pub fn truncate(&mut self, len: usize) {
        self.0.truncate(len);
    }

    pub(crate) fn try_reserve(
        &mut self,
        additional: usize,
        table: Table,
    ) -> Result<(), StreamError> {
        crate::limit::reserve_table(&mut self.0, additional, table)
    }

    pub(crate) fn new(inner: Vec<T>) -> Self {
        Self(inner)
    }
}

impl<T> core::ops::Deref for GuardedVec<T> {
    type Target = [T];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> core::ops::DerefMut for GuardedVec<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl GuardedVec<u8> {
    pub fn extend_from_slice(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }
}

impl<T: Clone> Clone for GuardedVec<T> {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl<T> AsRef<[T]> for GuardedVec<T> {
    fn as_ref(&self) -> &[T] {
        self
    }
}

impl<T: core::fmt::Debug> core::fmt::Debug for GuardedVec<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_slice(), f)
    }
}

impl<T: PartialEq> PartialEq for GuardedVec<T> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Eq> Eq for GuardedVec<T> {}
