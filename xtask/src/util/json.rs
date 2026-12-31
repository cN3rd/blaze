//! Strict serde_json at maintenance-command boundaries.

use serde::Serialize;
use serde_json::{Map, Value};

use super::fail;

pub(crate) const MAX_BYTES: usize = 256 << 20;

pub(crate) fn parse(text: &str) -> Result<Value, serde_json::Error> {
    parse_bytes(text.as_bytes())
}

pub(crate) fn parse_bytes(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    if bytes.len() > MAX_BYTES {
        return Err(<serde_json::Error as serde::de::Error>::custom("JSON input exceeds 256 MiB"));
    }
    serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(bytes)?;
    let value: Value = serde_json::from_slice(bytes)?;
    if !blaze_json_check::representable(&value, 128) {
        return Err(<serde_json::Error as serde::de::Error>::custom(
            "integer outside i64/u64 or JSON nesting limit",
        ));
    }
    Ok(value)
}

pub(crate) fn of<T: Serialize + ?Sized>(value: &T) -> Value {
    blaze_json_check::finite_serializable(value)
        .unwrap_or_else(|error| fail("json", &error.to_string()));
    serde_json::to_value(value).unwrap_or_else(|error| fail("json", &error.to_string()))
}

pub(crate) fn text(value: &str) -> Value {
    Value::String(value.to_owned())
}
pub(crate) fn map() -> Map<String, Value> {
    Map::new()
}
pub(crate) fn list(items: impl IntoIterator<Item = Value>) -> Value {
    Value::Array(items.into_iter().collect())
}
pub(crate) fn object<K: AsRef<str>>(items: impl IntoIterator<Item = (K, Value)>) -> Value {
    let mut fields = map();
    for (key, value) in items {
        fields.insert(key.as_ref().to_owned(), value);
    }
    Value::Object(fields)
}
pub(crate) fn to_string(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|error| fail("json", &error.to_string()))
}
pub(crate) fn to_string_pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|error| fail("json", &error.to_string()))
}

pub(crate) trait Put {
    fn put(&mut self, key: &str, value: Value) -> Option<Value>;
}

impl Put for Map<String, Value> {
    fn put(&mut self, key: &str, value: Value) -> Option<Value> {
        self.insert(key.to_owned(), value)
    }
}

/// Python-compatible indented JSON for legacy route artifacts.
pub(crate) fn dumps_indent(value: &Value, width: usize) -> String {
    let indent = vec![b' '; width];
    let mut bytes = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(&indent);
    let mut serializer = serde_json::Serializer::with_formatter(&mut bytes, formatter);
    value.serialize(&mut serializer).unwrap_or_else(|error| fail("json", &error.to_string()));
    let utf8 = String::from_utf8(bytes).unwrap_or_else(|error| fail("json", &error.to_string()));
    let mut ascii = String::with_capacity(utf8.len());
    for ch in utf8.chars() {
        if ch.is_ascii() {
            ascii.push(ch);
        } else {
            for code in ch.encode_utf16(&mut [0; 2]).iter() {
                ascii.push_str(&format!("\\u{code:04x}"));
            }
        }
    }
    ascii
}

#[cfg(test)]
mod tests {
    use super::{object, parse, text, to_string};

    #[test]
    fn indented_json_escapes_non_ascii_without_changing_field_order() {
        let value = super::object([("name", super::text("é")), ("count", super::of(&2))]);
        assert_eq!(super::dumps_indent(&value, 1), "{\n \"name\": \"\\u00e9\",\n \"count\": 2\n}");
    }

    #[test]
    fn strict_json_preserves_field_order_and_rejects_duplicate_keys() {
        let value = object([("b", text("later")), ("a", text("earlier"))]);
        assert_eq!(to_string(&value), r#"{"b":"later","a":"earlier"}"#);
        assert!(parse(r#"{"outer":{"x":1,"x":2}}"#).is_err());
    }
}
