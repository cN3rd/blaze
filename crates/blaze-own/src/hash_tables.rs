use core::{
    alloc::Allocator,
    hash::{BuildHasher, Hash},
};

use hashbrown::Equivalent;

use crate::{AllocFailure, Refused};

/// Reserve before a hashbrown insertion so allocation failure cannot consume the entry.
pub trait ReservedMap<K, V> {
    fn reserve_and_insert(&mut self, key: K, value: V) -> Result<Option<V>, Refused<(K, V)>>;
    fn reserve_or_insert_with<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
        make: impl FnOnce(&Q) -> (K, V),
    ) -> Result<&mut V, AllocFailure>;
}

impl<K: Eq + Hash, V, S: BuildHasher, A: Allocator> ReservedMap<K, V>
    for hashbrown::HashMap<K, V, S, A>
{
    fn reserve_and_insert(&mut self, key: K, value: V) -> Result<Option<V>, Refused<(K, V)>> {
        if self.contains_key(&key) {
            return Ok(self.insert(key, value));
        }
        if let Err(why) = self.try_reserve(1) {
            return Err(Refused { value: (key, value), why: why.into() });
        }
        Ok(self.insert(key, value))
    }

    fn reserve_or_insert_with<Q: Hash + Equivalent<K> + ?Sized>(
        &mut self,
        key: &Q,
        make: impl FnOnce(&Q) -> (K, V),
    ) -> Result<&mut V, AllocFailure> {
        if !self.contains_key(key) {
            self.try_reserve(1)?;
            let (owned, value) = make(key);
            debug_assert!(key.equivalent(&owned), "reserved hash entry must match lookup key");
            return Ok(self.entry(owned).or_insert(value));
        }
        Ok(self.get_mut(key).expect("contains_key guarantees a matching entry"))
    }
}

/// Reserve before set insertion or replacement, retaining refusal ownership.
pub trait ReservedSet<T> {
    fn reserve_and_insert(&mut self, value: T) -> Result<bool, Refused<T>>;
    fn reserve_and_replace(&mut self, value: T) -> Result<Option<T>, Refused<T>>;
    fn reserve_or_insert_with<Q: Hash + Equivalent<T> + ?Sized>(
        &mut self,
        key: &Q,
        make: impl FnOnce(&Q) -> T,
    ) -> Result<&T, AllocFailure>;
}

impl<T: Eq + Hash, S: BuildHasher, A: Allocator> ReservedSet<T> for hashbrown::HashSet<T, S, A> {
    fn reserve_and_insert(&mut self, value: T) -> Result<bool, Refused<T>> {
        if self.contains(&value) {
            return Ok(false);
        }
        if let Err(why) = self.try_reserve(1) {
            return Err(Refused { value, why: why.into() });
        }
        Ok(self.insert(value))
    }

    fn reserve_and_replace(&mut self, value: T) -> Result<Option<T>, Refused<T>> {
        if !self.contains(&value) {
            if let Err(why) = self.try_reserve(1) {
                return Err(Refused { value, why: why.into() });
            }
        }
        Ok(self.replace(value))
    }

    fn reserve_or_insert_with<Q: Hash + Equivalent<T> + ?Sized>(
        &mut self,
        key: &Q,
        make: impl FnOnce(&Q) -> T,
    ) -> Result<&T, AllocFailure> {
        if !self.contains(key) {
            self.try_reserve(1)?;
            return Ok(self.get_or_insert(make(key)));
        }
        Ok(self.get(key).expect("contains guarantees a matching entry"))
    }
}

#[cfg(test)]
mod tests {
    use super::{ReservedMap as _, ReservedSet as _};
    use foldhash::fast::FixedState;
    use hashbrown::{HashMap, HashSet};

    #[test]
    fn existing_keys_do_not_run_factory_or_change_set_cardinality() {
        let mut map = HashMap::with_hasher(FixedState::default());
        assert_eq!(map.reserve_or_insert_with(&7, |&key| (key, 11)), Ok(&mut 11));
        assert_eq!(map.reserve_or_insert_with(&7, |_| panic!("already present")), Ok(&mut 11));
        assert_eq!(map.reserve_and_insert(7, 13).ok(), Some(Some(11)));
        let mut set = HashSet::with_hasher(FixedState::default());
        assert_eq!(set.reserve_and_insert(7).ok(), Some(true));
        assert_eq!(set.reserve_and_insert(7).ok(), Some(false));
        assert_eq!(set.reserve_and_replace(7).ok(), Some(Some(7)));
        assert_eq!(set.len(), 1);
    }
}
