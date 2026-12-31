//! The index of interned lists: a list's content cannot be a map key without a second copy of
//! it, so the map is from the content's hash to the newest list with it, and each list links to
//! the previous one with the same hash. One `hashbrown` table; a lookup compares
//! content only among lists of equal hash.

use alloc::vec::Vec;
use hashbrown::HashMap as ByHash;

use crate::error::{CheckError, Limit, table_alloc};

const NONE: u32 = u32::MAX;

/// Lists by content hash. Lists are numbered densely in the order inserted.
pub(crate) struct ListIndex {
    newest: ByHash<u64, u32, foldhash::fast::FixedState>,
    /// Per list: the previous list with the same hash, or `NONE`.
    prev: Vec<u32>,
}

impl ListIndex {
    pub(crate) fn new() -> ListIndex {
        ListIndex {
            newest: ByHash::with_hasher(foldhash::fast::FixedState::default()),
            prev: Vec::new(),
        }
    }

    /// The list of `hash` for which `eq` holds. The chain is at most every list.
    pub(crate) fn find(&self, hash: u64, mut eq: impl FnMut(u32) -> bool) -> Option<u32> {
        let mut at = *self.newest.get(&hash)?;
        for _ in 0..=self.prev.len() {
            if at == NONE {
                return None;
            }
            let &previous = self.prev.get(at as usize)?;
            if eq(at) {
                return Some(at);
            }
            at = previous;
        }
        None
    }

    /// Finish all growth before the caller commits a stable list column.
    pub(crate) fn reserve_one(&mut self) -> Result<(), CheckError> {
        if crate::table_index(self.prev.len())? == NONE {
            return Err(CheckError::Limit(Limit::Table));
        }
        self.newest.try_reserve(1).map_err(crate::AllocationCause::from).map_err(table_alloc)?;
        self.prev.try_reserve(1).map_err(table_alloc)
    }

    /// Adds the next list, numbered in insertion order, under `hash`.
    pub(crate) fn push(&mut self, hash: u64) -> Result<u32, CheckError> {
        self.reserve_one()?;
        let id = crate::table_index(self.prev.len())?;
        let head = self.newest.entry(hash).or_insert(NONE);
        self.prev.push(*head);
        *head = id;
        Ok(id)
    }

    /// Clears all indexed lists while retaining bounded backing capacity for reuse.
    pub(crate) fn clear(&mut self) {
        self.newest.clear();
        if self.newest.capacity() > 2048 {
            self.newest = ByHash::with_hasher(foldhash::fast::FixedState::default());
        }
        self.prev.clear();
        if self.prev.capacity() > 2048 {
            self.prev.shrink_to_fit();
        }
    }
}
