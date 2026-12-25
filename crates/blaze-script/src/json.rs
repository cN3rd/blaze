//! Strict JSON for repository scripts, read and written with serde_json.
//!
//! - [`parse`] / [`parse_bytes`]: text to a [`Value`], strict as RFC 8259 is: duplicate keys
//!   and integers outside `i64` and `u64` are refused; a map keeps the
//!   text's key order. A refusal names its line and column ([`ParseError`]).
//! - [`to_string`] / [`to_string_pretty`]: serde_json's compact and two-space pretty forms,
//!   keeping each object's key insertion order.
//! - [`text`], [`of`], [`list`], [`object`], [`Put::put`]: a value built from std's types.
//!
//! Python's `json.dumps` form is [`crate::pyjson`]'s, over the same [`Value`].

use serde_json::{Map, Value};

pub const MAX_BYTES: usize = 256 << 20;

/// Why a text is no JSON: what, at its 1-based line and column (in characters).
#[derive(Debug)]
pub struct ParseError {
    pub what: serde_json::Error,
    pub line: usize,
    pub column: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.what)
    }
}

impl std::error::Error for ParseError {}

/// `text` as one JSON value: duplicate keys refused, at most 128 lists and maps open, 256 MiB.
pub fn parse(text: &str) -> Result<Value, ParseError> {
    parse_bytes(text.as_bytes())
}

/// `bytes` as one JSON value; bytes that are no UTF-8 are refused at the first bad one.
pub fn parse_bytes(bytes: &[u8]) -> Result<Value, ParseError> {
    let refused = |what: serde_json::Error| ParseError { line: what.line(), column: what.column(), what };
    if bytes.len() > MAX_BYTES {
        return Err(refused(<serde_json::Error as serde::de::Error>::custom("JSON input exceeds 256 MiB")));
    }
    serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(bytes).map_err(refused)?;
    let value: Value = serde_json::from_slice(bytes).map_err(refused)?;
    fn numbers_fit(value: &Value) -> bool {
        match value {
            Value::Number(number) => number.as_u64().is_some()
                || number.as_i64().is_some() || (number.is_f64() && number.as_f64().is_some_and(f64::is_finite)),
            Value::Array(items) => items.iter().all(numbers_fit),
            Value::Object(fields) => fields.values().all(numbers_fit),
            Value::Null | Value::Bool(_) | Value::String(_) => true,
        }
    }
    if numbers_fit(&value) {
        Ok(value)
    } else {
        Err(refused(<serde_json::Error as serde::de::Error>::custom("integer outside i64/u64")))
    }
}

/// `serde_json::to_string(value)`: no blanks, keys in insertion order. A NaN or infinite float
/// ends the script naming its path.
pub fn to_string(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| crate::fail("json", &e.to_string()))
}

/// `serde_json::to_string_pretty(value)`: two spaces a level, `": "` after a key, no trailing
/// newline. A NaN or infinite float ends the script naming its path.
pub fn to_string_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|e| crate::fail("json", &e.to_string()))
}

/// A string value.
pub fn text(s: &str) -> Value {
    Value::String(key(s))
}

/// A map key, or a string as a value holds it.
pub fn key(s: &str) -> String {
    s.to_owned()
}

/// `x` as a value: a number, a `bool`, a `&str` or `String`, an `Option` (`None` is null), a
/// slice or `Vec` of those, a [`Value`] or [`Map`] (copied).
fn finite_json_value(value: &serde_value::Value) -> bool {
    use serde_value::Value as Checked;
    match value {
        Checked::F32(number) => number.is_finite(),
        Checked::F64(number) => number.is_finite(),
        Checked::Seq(items) => items.iter().all(finite_json_value),
        Checked::Map(entries) => entries.iter().all(|(key, value)| finite_json_value(key) && finite_json_value(value)),
        Checked::Option(Some(inner)) | Checked::Newtype(inner) => finite_json_value(inner),
        Checked::Bool(_) | Checked::U8(_) | Checked::U16(_) | Checked::U32(_) | Checked::U64(_)
        | Checked::I8(_) | Checked::I16(_) | Checked::I32(_) | Checked::I64(_)
        | Checked::Char(_) | Checked::String(_) | Checked::Unit | Checked::Option(None)
        | Checked::Bytes(_) => true,
    }
}

pub fn of<T: serde::Serialize + ?Sized>(x: &T) -> Value {
    let checked = serde_value::to_value(x).unwrap_or_else(|e| crate::fail("json", &e.to_string()));
    if !finite_json_value(&checked) {
        crate::fail("json", "non-finite number has no JSON representation");
    }
    serde_json::to_value(x).unwrap_or_else(|e| crate::fail("json", &e.to_string()))
}

/// An empty object.
pub fn map() -> Map<String, Value> {
    Map::new()
}

/// An array of `items`, in their order.
pub fn list<I: IntoIterator<Item = Value>>(items: I) -> Value {
    Value::Array(items.into_iter().collect())
}

/// An object of `entries` in their order; a later key replaces an earlier one in its place.
pub fn object<K: AsRef<str>, I: IntoIterator<Item = (K, Value)>>(entries: I) -> Value {
    let mut out = map();
    for (k, v) in entries {
        out.put(k.as_ref(), v);
    }
    Value::Object(out)
}

/// A key set by `&str`.
pub trait Put {
    /// `key` set to `value`: a new key goes last, a present one keeps its place; the old value
    /// is handed back.
    fn put(&mut self, key: &str, value: Value) -> Option<Value>;
}

impl Put for Map<String, Value> {
    fn put(&mut self, k: &str, value: Value) -> Option<Value> {
        self.insert(key(k), value)
    }
}

/// An integer that fits `i64` or `u64` (serde_json's `is_i64() || is_u64()`); a float is none.
pub fn is_int(value: &Value) -> bool {
    value.as_number().is_some_and(|number| number.is_i64() || number.is_u64())
}

#[cfg(test)]
mod tests {
use super::*;

    #[test]
    fn the_writers_are_serde_jsons_bytes() {
        let value = serde_json::json!({"b": [1, 2.5, "x\ty\u{1}é", null, true], "a": {}, "c": [], "n": -3});
        // serde_json 1.0.154 (preserve_order) of the same value.
        assert_eq!(to_string(&value), "{\"b\":[1,2.5,\"x\\ty\\u0001é\",null,true],\"a\":{},\"c\":[],\"n\":-3}");
        assert_eq!(
            to_string_pretty(&value),
            "{\n  \"b\": [\n    1,\n    2.5,\n    \"x\\ty\\u0001é\",\n    null,\n    true\n  ],\n  \"a\": {},\n  \"c\": [],\n  \"n\": -3\n}"
        );
    }

    #[test]
    fn a_text_is_read_strictly() {
        let value = parse("{\"z\": 1, \"a\": [true, 1.5]}").unwrap();
        assert_eq!(to_string(&value), "{\"z\":1,\"a\":[true,1.5]}");
        let refused = parse("{\"a\": 1,\n \"a\": 2}").unwrap_err();
        assert!(refused.what.to_string().contains("a key the object already has"));
        assert_eq!(refused.line, 2);
        assert!(parse("[1,]").is_err());
        assert!(parse("18446744073709551616").is_err());
        assert!(parse(r#"{"outer":{"key":0,"key":1}}"#).is_err());
        assert_eq!(to_string(&parse("18446744073709551615").unwrap()), "18446744073709551615");
    }

    #[test]
    fn nested_nonfinite_numbers_cannot_be_silently_turned_into_null() {
        let nan = serde_value::to_value(vec![f64::NAN]).expect("serde value");
        assert!(!finite_json_value(&nan));
        let infinity = serde_value::to_value(vec![Some(f64::INFINITY)]).expect("serde value");
        assert!(!finite_json_value(&infinity));
        let finite = serde_value::to_value(vec![Some(1.5f64)]).expect("serde value");
        assert!(finite_json_value(&finite));
    }
}
