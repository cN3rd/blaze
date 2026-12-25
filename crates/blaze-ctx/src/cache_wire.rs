//! Bounded CBOR-only tree for the evolving context cache schema.

use alloc::{borrow::ToOwned, collections::BTreeMap, string::String, vec::Vec};
use core::{convert::Infallible, fmt};
use minicbor::{Decoder, Encoder, data::Type};

pub(crate) enum CacheValue {
    Bool(bool),
    UInt(u64),
    Text(String),
    Bytes(Vec<u8>),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

pub(crate) fn object<const N: usize>(fields: [(&str, CacheValue); N]) -> CacheValue {
    CacheValue::Map(fields.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
}

impl CacheValue {
    #[cfg(test)]
    pub fn get_mut(&mut self, key: &str) -> Option<&mut Self> {
        match self {
            Self::Map(fields) => fields.get_mut(key),
            Self::Bool(_) | Self::UInt(_) | Self::Text(_) | Self::Bytes(_) | Self::List(_) => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            Self::UInt(_) | Self::Text(_) | Self::Bytes(_) | Self::List(_) | Self::Map(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value),
            Self::Bool(_) | Self::UInt(_) | Self::Bytes(_) | Self::List(_) | Self::Map(_) => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt(value) => Some(*value),
            Self::Bool(_) | Self::Text(_) | Self::Bytes(_) | Self::List(_) | Self::Map(_) => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Self]> {
        match self {
            Self::List(value) => Some(value),
            Self::Bool(_) | Self::UInt(_) | Self::Text(_) | Self::Bytes(_) | Self::Map(_) => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(value) => Some(value),
            Self::Bool(_) | Self::UInt(_) | Self::Text(_) | Self::List(_) | Self::Map(_) => None,
        }
    }
}

#[derive(Debug)]
pub enum Error {
    Decode(minicbor::decode::Error),
    Encode(minicbor::encode::Error<Infallible>),
    Refused { at: usize, why: &'static str },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "CBOR: {error}"),
            Self::Encode(error) => write!(f, "canonical CBOR encoding: {error}"),
            Self::Refused { at, why } => write!(f, "CBOR at byte {at}: {why}"),
        }
    }
}

impl core::error::Error for Error {}

pub(crate) fn encode(value: &CacheValue) -> Result<Vec<u8>, minicbor::encode::Error<Infallible>> {
    fn item(
        value: &CacheValue,
        encoder: &mut Encoder<&mut Vec<u8>>,
    ) -> Result<(), minicbor::encode::Error<Infallible>> {
        match value {
            CacheValue::Bool(boolean) => {
                encoder.bool(*boolean)?;
            }
            CacheValue::UInt(number) => {
                encoder.u64(*number)?;
            }
            CacheValue::Text(text) => {
                encoder.str(text)?;
            }
            CacheValue::Bytes(bytes) => {
                encoder.bytes(bytes)?;
            }
            CacheValue::List(items) => {
                let count = u64::try_from(items.len())
                    .map_err(|_| minicbor::encode::Error::message("array too large"))?;
                encoder.array(count)?;
                for value in items {
                    item(value, encoder)?;
                }
            }
            CacheValue::Map(fields) => {
                let count = u64::try_from(fields.len())
                    .map_err(|_| minicbor::encode::Error::message("map too large"))?;
                encoder.map(count)?;
                let mut ordered: Vec<_> = fields.iter().collect();
                ordered.sort_unstable_by(|(left, _), (right, _)| {
                    left.len().cmp(&right.len()).then_with(|| left.as_bytes().cmp(right.as_bytes()))
                });
                for (key, value) in ordered {
                    encoder.str(key)?;
                    item(value, encoder)?;
                }
            }
        }
        Ok(())
    }

    let mut output = Vec::new();
    item(value, &mut Encoder::new(&mut output))?;
    Ok(output)
}

pub(crate) fn decode(
    bytes: &[u8],
    max_depth: usize,
    max_values: usize,
) -> Result<CacheValue, Error> {
    fn item(
        decoder: &mut Decoder<'_>,
        depth: usize,
        max_depth: usize,
        values_left: &mut usize,
    ) -> Result<CacheValue, Error> {
        let at = decoder.position();
        *values_left =
            values_left.checked_sub(1).ok_or(Error::Refused { at, why: "too many CBOR values" })?;
        let kind = decoder.datatype().map_err(Error::Decode)?;
        let value = match kind {
            Type::Bool => CacheValue::Bool(decoder.bool().map_err(Error::Decode)?),
            Type::U8 | Type::U16 | Type::U32 | Type::U64 => {
                CacheValue::UInt(decoder.u64().map_err(Error::Decode)?)
            }
            Type::String => CacheValue::Text(decoder.str().map_err(Error::Decode)?.to_owned()),
            Type::Bytes => CacheValue::Bytes(decoder.bytes().map_err(Error::Decode)?.to_vec()),
            Type::Array => {
                if depth >= max_depth {
                    return Err(Error::Refused { at, why: "CBOR nesting exceeds depth limit" });
                }
                let count = decoder
                    .array()
                    .map_err(Error::Decode)?
                    .ok_or(Error::Refused { at, why: "indefinite CBOR array" })?;
                let remaining = decoder.input().len().saturating_sub(decoder.position());
                let count = usize::try_from(count)
                    .map_err(|_| Error::Refused { at, why: "array too large" })?;
                if count > remaining || count > *values_left {
                    return Err(Error::Refused { at, why: "array exceeds CBOR value budget" });
                }
                let mut items = Vec::with_capacity(count.min(4096));
                for _ in 0..count {
                    items.push(item(decoder, depth + 1, max_depth, values_left)?);
                }
                CacheValue::List(items)
            }
            Type::Map => {
                if depth >= max_depth {
                    return Err(Error::Refused { at, why: "CBOR nesting exceeds depth limit" });
                }
                let count = decoder
                    .map()
                    .map_err(Error::Decode)?
                    .ok_or(Error::Refused { at, why: "indefinite CBOR map" })?;
                let remaining = decoder.input().len().saturating_sub(decoder.position());
                let count = usize::try_from(count)
                    .map_err(|_| Error::Refused { at, why: "map too large" })?;
                if count > remaining / 2 || count > *values_left / 2 {
                    return Err(Error::Refused { at, why: "map exceeds CBOR value budget" });
                }
                let mut fields = BTreeMap::new();
                for _ in 0..count {
                    *values_left = values_left
                        .checked_sub(1)
                        .ok_or(Error::Refused { at, why: "too many CBOR map keys" })?;
                    let key = decoder.str().map_err(Error::Decode)?.to_owned();
                    if key.is_empty() || fields.contains_key(&key) {
                        return Err(Error::Refused {
                            at: decoder.position(),
                            why: "empty or duplicate CBOR key",
                        });
                    }
                    fields.insert(key, item(decoder, depth + 1, max_depth, values_left)?);
                }
                CacheValue::Map(fields)
            }
            Type::Null
            | Type::Undefined
            | Type::I8
            | Type::I16
            | Type::I32
            | Type::I64
            | Type::Int
            | Type::F16
            | Type::F32
            | Type::F64
            | Type::Simple
            | Type::BytesIndef
            | Type::StringIndef
            | Type::ArrayIndef
            | Type::MapIndef
            | Type::Tag
            | Type::Break
            | Type::Unknown(_) => {
                return Err(Error::Refused { at, why: "item outside context cache CBOR schema" });
            }
        };
        Ok(value)
    }

    let mut decoder = Decoder::new(bytes);
    let mut values_left = max_values;
    let value = item(&mut decoder, 0, max_depth, &mut values_left)?;
    if decoder.position() != bytes.len() {
        return Err(Error::Refused { at: decoder.position(), why: "trailing CBOR bytes" });
    }
    let canonical = encode(&value).map_err(Error::Encode)?;
    if canonical != bytes {
        return Err(Error::Refused { at: 0, why: "noncanonical CBOR encoding" });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use alloc::{boxed::Box, vec};
    use super::{CacheValue, decode, encode, object};

    #[test]
    fn cache_maps_use_canonical_cbor_key_order_and_shortest_heads()
    -> Result<(), Box<dyn core::error::Error>> {
        let root =
            object([("schema_version", CacheValue::UInt(4)), ("docs", CacheValue::List(vec![]))]);
        let bytes = encode(&root)?;
        assert_eq!(bytes, b"\xa2\x64docs\x80\x6eschema_version\x04");
        assert!(decode(&bytes, 5, 128).is_ok());
        let out_of_order = b"\xa2\x6eschema_version\x04\x64docs\x80";
        assert!(decode(out_of_order, 5, 128).is_err());
        assert!(decode(b"\x18\x04", 5, 128).is_err());
        Ok(())
    }

    #[test]
    fn embedding_float_bits_stay_a_cbor_byte_string() -> Result<(), Box<dyn core::error::Error>> {
        let cache = object([
            ("schema_version", CacheValue::UInt(4)),
            (
                "embeddings",
                object([
                    ("dim", CacheValue::UInt(1)),
                    (
                        "vectors",
                        object([("doc:a", CacheValue::Bytes(1.0f32.to_le_bytes().to_vec()))]),
                    ),
                ]),
            ),
        ]);
        let bytes = encode(&cache)?;
        assert_eq!(bytes, b"\xa2\x6aembeddings\xa2\x63dim\x01\x67vectors\xa1\x65doc:a\x44\x00\x00\x80\x3f\x6eschema_version\x04");
        assert!(decode(&bytes, 5, 128).is_ok());
        Ok(())
    }
}
