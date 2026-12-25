//! Conversion between the format-neutral value and serde_json's parsed value.
//! Parsing, duplicate-key refusal, and byte limits remain at each caller's boundary.

extern crate alloc;

use alloc::{collections::BTreeSet, string::String as StdString};
use core::alloc::Allocator;
use core::fmt;

use blaze_own::{String, Vec};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};

use crate::{Int, Map, Value};

/// Serialize a format-neutral value with each object's keys in insertion order.
/// The value's own `Serialize` implementation uses sorted keys for canonical output.
pub struct Insertion<'a, A: Allocator>(pub &'a Value<A>);

impl<A: Allocator> Serialize for Insertion<'_, A> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => match value.as_u64() {
                Some(number) => serializer.serialize_u64(number),
                None => match value.as_i64() {
                    Some(number) => serializer.serialize_i64(number),
                    None => Err(serde::ser::Error::custom("integer outside i64/u64")),
                },
            },
            Value::Float(value) if value.is_finite() => serializer.serialize_f64(*value),
            Value::Float(_) => Err(serde::ser::Error::custom("non-finite number has no JSON representation")),
            Value::Text(value) => serializer.serialize_str(value.as_str()),
            Value::Bytes(_) => Err(serde::ser::Error::custom("bytes have no JSON representation")),
            Value::List(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values.iter() {
                    seq.serialize_element(&Insertion(value))?;
                }
                seq.end()
            }
            Value::Map(values) => {
                let mut map = serializer.serialize_map(Some(values.len()))?;
                for (key, value) in values.iter() {
                    map.serialize_entry(key, &Insertion(value))?;
                }
                map.end()
            }
        }
    }
}

/// A serde_json parse target that refuses duplicate keys at every object depth.
///
/// Parse it before decoding a value when the boundary forbids ambiguous JSON.
pub struct UniqueObjectKeys;

impl<'de> Deserialize<'de> for UniqueObjectKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Probe;

        impl<'de> Visitor<'de> for Probe {
            type Value = UniqueObjectKeys;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value without duplicate object keys")
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_string<E: serde::de::Error>(self, _: StdString) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> { Ok(UniqueObjectKeys) }

            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                while seq.next_element::<UniqueObjectKeys>()?.is_some() {}
                Ok(UniqueObjectKeys)
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut seen = BTreeSet::new();
                while let Some(key) = map.next_key::<StdString>()? {
                    if seen.contains(&key) {
                        let quoted = serde_json::to_string(&key).map_err(serde::de::Error::custom)?;
                        return Err(serde::de::Error::custom(alloc::format!("a key the object already has: {quoted}")));
                    }
                    seen.insert(key);
                    map.next_value::<UniqueObjectKeys>()?;
                }
                Ok(UniqueObjectKeys)
            }
        }

        deserializer.deserialize_any(Probe)
    }
}

/// Copy a parsed JSON value into the caller's allocator without rounding integers.
pub fn from_json_in<A: Allocator + Clone>(
    value: &serde_json::Value,
    alloc: A,
) -> Result<Value<A>, &'static str> {
    fn convert<A: Allocator + Clone>(
        value: &serde_json::Value,
        depth: u8,
        alloc: A,
    ) -> Result<Value<A>, &'static str> {
        if depth >= 128 && matches!(value, serde_json::Value::Array(_) | serde_json::Value::Object(_)) {
            return Err("JSON value exceeds 128 container levels");
        }
        Ok(match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(value) => Value::Bool(*value),
            serde_json::Value::Number(value) => {
                if let Some(number) = value.as_u64() {
                    Value::Int(Int::from_u64(number))
                } else if let Some(number) = value.as_i64() {
                    Value::Int(Int::from_i64(number))
                } else if value.is_f64() {
                    Value::Float(value.as_f64().ok_or("non-finite JSON number")?)
                } else {
                    return Err("JSON integer outside i64/u64");
                }
            }
            serde_json::Value::String(value) => Value::Text(String::from_str_in(value, alloc)),
            serde_json::Value::Array(values) => {
                let mut result = Vec::new_in(alloc.clone());
                for value in values {
                    result.push(convert(value, depth + 1, alloc.clone())?);
                }
                Value::List(result)
            }
            serde_json::Value::Object(fields) => {
                let mut result = Map::new_in(alloc.clone());
                for (key, value) in fields {
                    result.insert(String::from_str_in(key, alloc.clone()), convert(value, depth + 1, alloc.clone())?);
                }
                Value::Map(result)
            }
        })
    }

    convert(value, 0, alloc)
}
