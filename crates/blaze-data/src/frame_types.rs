//! [`ToValue`] borrows capability containers and copies their contents into the
//! destination allocator. Vectors and strings encode independently of index width.
//! Boxes encode their contents. Flat sets and maps preserve key order in the
//! resulting list or [`Map`], so hash iteration order never reaches the output.

#![blaze::sans_io]

use core::alloc::Allocator;

use blaze_own::{LenIdx, String, cap};

use crate::{Cursor, FromValue, Map, ShapeError, ToValue, Value};

impl<A: core::alloc::AllocatorClone, T: ToValue<A>, I: LenIdx> ToValue<A> for cap::VecIdx<T, I> {
    fn to_value(&self, alloc: A) -> Value<A> {
        self.as_slice().to_value(alloc)
    }
}

impl<A: core::alloc::AllocatorClone, I: LenIdx> ToValue<A> for cap::StringIdx<I> {
    fn to_value(&self, alloc: A) -> Value<A> {
        self.as_str().to_value(alloc)
    }
}

impl<A: core::alloc::AllocatorClone, T: ToValue<A>> ToValue<A> for cap::Box<T> {
    fn to_value(&self, alloc: A) -> Value<A> {
        (**self).to_value(alloc)
    }
}

impl<A: core::alloc::AllocatorClone, T: ToValue<A>> ToValue<A> for cap::FlatSet<T> {
    fn to_value(&self, alloc: A) -> Value<A> {
        self.as_slice().to_value(alloc)
    }
}

impl<A: core::alloc::AllocatorClone, K: AsRef<str>, V: ToValue<A>> ToValue<A> for cap::FlatMap<K, V> {
    fn to_value(&self, alloc: A) -> Value<A> {
        let entries = self.as_slice();
        let mut map = Map::with_capacity_in(entries.len(), alloc.clone());
        for (key, value) in entries {
            // Distinct keys can spell the same text. The last value wins.
            let key = String::from_str_in(key.as_ref(), alloc.clone());
            drop(map.insert(key, value.to_value(alloc.clone())));
        }
        Value::Map(map)
    }
}

impl<A: core::alloc::AllocatorClone> ToValue<A> for cap::String {
    fn to_value(&self, alloc: A) -> Value<A> {
        self.as_str().to_value(alloc)
    }
}

impl<A: core::alloc::AllocatorClone> FromValue<A> for cap::String {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<cap::String, ShapeError<A>> {
        c.text().map(cap::String::from)
    }
}

