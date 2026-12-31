//! Reject ambiguous JSON object keys before decoding a value into a map.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod finite;
pub use finite::{FiniteError, finite_serializable};

use alloc::{collections::BTreeSet, string::String};
use core::fmt;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};

/// A serde parse target that refuses repeated object keys at every depth.
///
/// Parse into this type before `serde_json::Value` when unknown object fields are allowed.
/// For fixed schemas, `#[serde(deny_unknown_fields)]` on typed structs is preferable.
pub struct UniqueObjectKeys;

impl<'de> Deserialize<'de> for UniqueObjectKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Probe;

        impl<'de> Visitor<'de> for Probe {
            type Value = UniqueObjectKeys;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value without duplicate object keys")
            }

            fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_string<E: serde::de::Error>(self, _: String) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
                Ok(UniqueObjectKeys)
            }

            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                while seq.next_element::<UniqueObjectKeys>()?.is_some() {}
                Ok(UniqueObjectKeys)
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut seen = BTreeSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if seen.contains(&key) {
                        let quoted =
                            serde_json::to_string(&key).map_err(serde::de::Error::custom)?;
                        return Err(serde::de::Error::custom(alloc::format!(
                            "a key the object already has: {quoted}"
                        )));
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

/// Whether serde_json can represent every number exactly as an `i64`, `u64`, or finite `f64`.
/// Refuse containers at or past `most_depth`, before copying them into a persisted schema.
pub fn representable(value: &serde_json::Value, most_depth: usize) -> bool {
    fn check(value: &serde_json::Value, depth: usize, most_depth: usize) -> bool {
        match value {
            serde_json::Value::Number(number) => {
                number.as_u64().is_some()
                    || number.as_i64().is_some()
                    || (number.is_f64() && number.as_f64().is_some_and(f64::is_finite))
            }
            serde_json::Value::Array(items) => {
                depth < most_depth && items.iter().all(|item| check(item, depth + 1, most_depth))
            }
            serde_json::Value::Object(fields) => {
                depth < most_depth && fields.values().all(|item| check(item, depth + 1, most_depth))
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
                true
            }
        }
    }
    check(value, 0, most_depth)
}

#[cfg(test)]
mod tests {
    use super::UniqueObjectKeys;
    use alloc::string::ToString;

    #[test]
    fn nested_keys_and_escaped_keys_are_checked() {
        for json in [r#"{"x":1,"x":2}"#, r#"{"outer":[{"x":1,"x":2}]}"#, r#"{"x":1,"\u0078":2}"#] {
            let error = serde_json::from_str::<UniqueObjectKeys>(json).err().expect("repeated key");
            assert!(error.to_string().contains("a key the object already has: \"x\""));
        }
        assert!(serde_json::from_str::<UniqueObjectKeys>(r#"{"outer":[{"x":1},{"x":2}]}"#).is_ok());
    }

    #[test]
    fn integers_outside_i64_u64_and_excess_depth_are_refused() {
        assert!(super::representable(&serde_json::json!(18446744073709551615u64), 2));
        let large: serde_json::Value =
            serde_json::from_str("18446744073709551616").expect("arbitrary precision JSON");
        assert!(!super::representable(&large, 2));
        assert!(!super::representable(&serde_json::json!([[1]]), 1));
    }
}
