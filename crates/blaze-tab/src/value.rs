//! TAB's lossless extension of JSON: byte strings, non-finite floats and insertion-ordered keys.

use core::{alloc::Allocator, fmt};

use blaze_hash::{FixedState, OrderMap, OrderMapOpts};
use blaze_own::{String, Vec};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};

/// A TAB map retains the input's column order and indexes its sorted wire order once.
pub struct Map<A: Allocator + Clone> {
    entries: OrderMap<String<A>, Value<A>, FixedState, A>,
    sorted: Vec<usize, A>,
}

impl<A: Allocator + Clone> Map<A> {
    pub fn new_in(alloc: A) -> Self {
        Self {
            entries: OrderMap::new(OrderMapOpts {
                hasher: FixedState, alloc: alloc.clone(), capacity: None,
            }),
            sorted: Vec::new_in(alloc),
        }
    }
    pub fn with_capacity_in(capacity: usize, alloc: A) -> Self {
        Self {
            entries: OrderMap::new(OrderMapOpts {
                hasher: FixedState, alloc: alloc.clone(), capacity: Some(capacity),
            }),
            sorted: Vec::with_capacity_in(capacity, alloc),
        }
    }

    pub fn len(&self) -> usize { self.entries.len() }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }
    pub fn get(&self, name: &str) -> Option<&Value<A>> { self.entries.get(name) }
    pub fn contains_key(&self, name: &str) -> bool { self.entries.contains_key(name) }
    pub fn entry_at(&self, index: usize) -> Option<(&str, &Value<A>)> {
        self.entries.get_index(index).map(|(name, value)| (name.as_str(), value))
    }
    pub fn sorted_at(&self, index: usize) -> Option<(&str, &Value<A>)> {
        self.sorted.get(index).and_then(|index| self.entry_at(*index))
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &Value<A>)> {
        self.entries.iter().map(|(name, value)| (name.as_str(), value))
    }
    pub fn insert(&mut self, name: String<A>, value: Value<A>) -> Option<Value<A>> {
        let previous = self.entries.insert(name, value);
        if previous.is_none() {
            let new_index = self.entries.len() - 1;
            if let Some((key, _)) = self.entry_at(new_index) {
                let slot = self.sorted.binary_search_by(|index|
                    self.entry_at(*index).map_or(core::cmp::Ordering::Less, |(old, _)| old.cmp(key)))
                    .unwrap_or_else(core::convert::identity);
                self.sorted.insert(slot, new_index);
            }
        }
        previous
    }
}

/// A TAB value. JSON projects directly into it; only bytes and non-finite floats are TAB-only.
pub enum Value<A: Allocator + Clone> {
    Null,
    Bool(bool),
    Int(serde_json::Number),
    Float(f64),
    Text(String<A>),
    Bytes(Vec<u8, A>),
    List(Vec<Value<A>, A>),
    Map(Map<A>),
}

impl<A: Allocator + Clone> Value<A> {
    pub fn as_bool(&self) -> Option<bool> {
        match self { Self::Bool(value) => Some(*value), _ => None }
    }
    pub fn as_u64(&self) -> Option<u64> {
        match self { Self::Int(number) => number.as_u64(), _ => None }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self { Self::Int(number) => number.as_i64(), _ => None }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self { Self::Float(number) => Some(*number), _ => None }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self { Self::Text(text) => Some(text.as_str()), _ => None }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self { Self::Bytes(bytes) => Some(bytes), _ => None }
    }
    pub fn as_list(&self) -> Option<&[Value<A>]> {
        match self { Self::List(values) => Some(values), _ => None }
    }
    pub fn as_list_mut(&mut self) -> Option<&mut Vec<Value<A>, A>> {
        match self { Self::List(values) => Some(values), _ => None }
    }
    pub fn as_map(&self) -> Option<&Map<A>> {
        match self { Self::Map(map) => Some(map), _ => None }
    }
    pub fn get(&self, name: &str) -> Option<&Value<A>> {
        self.as_map().and_then(|map| map.get(name))
    }
    pub fn bytes_from(bytes: impl IntoIterator<Item = u8>, alloc: A) -> Self {
        let mut values = Vec::new_in(alloc);
        for byte in bytes { values.push(byte); }
        Self::Bytes(values)
    }
}

impl<A: Allocator + Clone, B: Allocator + Clone> PartialEq<Value<B>> for Value<A> {
    fn eq(&self, rhs: &Value<B>) -> bool {
        match (self, rhs) {
            (Self::Null, Value::Null) => true,
            (Self::Bool(a), Value::Bool(b)) => a == b,
            (Self::Int(a), Value::Int(b)) => a == b,
            (Self::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Self::Text(a), Value::Text(b)) => a.as_str() == b.as_str(),
            (Self::Bytes(a), Value::Bytes(b)) => a.as_slice() == b.as_slice(),
            (Self::List(a), Value::List(b)) => a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(left, right)| left == right),
            (Self::Map(a), Value::Map(b)) => a.len() == b.len()
                && (0..a.len()).all(|at| match (a.sorted_at(at), b.sorted_at(at)) {
                    (Some((key_a, value_a)), Some((key_b, value_b))) =>
                        key_a == key_b && value_a == value_b,
                    _ => false,
                }),
            _ => false,
        }
    }
}
impl<A: Allocator + Clone> Eq for Value<A> {}

impl<A: Allocator + Clone> fmt::Debug for Value<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("Null"),
            Self::Bool(v) => f.debug_tuple("Bool").field(v).finish(),
            Self::Int(v) => f.debug_tuple("Int").field(v).finish(),
            Self::Float(v) => f.debug_tuple("Float").field(v).finish(),
            Self::Text(v) => f.debug_tuple("Text").field(&v.as_str()).finish(),
            Self::Bytes(v) => f.debug_tuple("Bytes").field(&v.as_slice()).finish(),
            Self::List(v) => f.debug_list().entries(v.iter()).finish(),
            Self::Map(v) => f.debug_map().entries(v.iter()).finish(),
        }
    }
}

impl<A: Allocator + Clone> Serialize for Value<A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Int(value) => value.serialize(serializer),
            Self::Float(value) if value.is_finite() => serializer.serialize_f64(*value),
            Self::Float(_) => Err(serde::ser::Error::custom("non-finite TAB float is not JSON")),
            Self::Text(value) => serializer.serialize_str(value.as_str()),
            Self::Bytes(_) => Err(serde::ser::Error::custom("TAB bytes are not JSON")),
            Self::List(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values.iter() { seq.serialize_element(value)?; }
                seq.end()
            }
            Self::Map(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (key, value) in values.iter() {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}
