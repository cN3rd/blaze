//! Deterministic CBOR for format-neutral values, encoded with minicbor.
//!
//! A read is accepted only if re-encoding the decoded value reproduces every input byte.
//! This also rejects duplicate or out-of-order map keys, non-shortest heads and floats,
//! indefinite containers, and trailing bytes before any value reaches a cache or hash.

use core::{alloc::Allocator, convert::Infallible, fmt};

use blaze_own::cap::VecCompat;
use blaze_own::{AllocFailure, String, Vec};
use minicbor::{Decoder, Encoder, data::Type, encode::Write};

use crate::{Int, Map, Order, Value, Visit, Walk};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub most_bytes: usize,
    pub most_depth: usize,
}

impl Limits {
    pub const MOST_VALUES: usize = 1 << 20;
    pub const SHIPPED: Self = Self { most_bytes: 256 << 20, most_depth: 128 };
}

#[derive(Debug)]
pub enum Error {
    Decode(minicbor::decode::Error),
    Refused { at: usize, why: &'static str },
    Verify(minicbor::encode::Error<Infallible>),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => write!(f, "CBOR: {error}"),
            Self::Refused { at, why } => write!(f, "CBOR at byte {at}: {why}"),
            Self::Verify(error) => write!(f, "CBOR canonical check: {error}"),
        }
    }
}

impl core::error::Error for Error {}

struct VecSink<'a, A: Allocator>(&'a mut Vec<u8, A>);

impl<A: Allocator> Write for VecSink<'_, A> {
    type Error = AllocFailure;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.try_extend_from_slice(bytes)
    }
}

struct CompareSink<'a> {
    input: &'a [u8],
    offset: usize,
    first_difference: Option<usize>,
}

impl Write for CompareSink<'_> {
    type Error = Infallible;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        if self.first_difference.is_none() {
            self.first_difference = bytes.iter().enumerate().find_map(|(index, byte)| {
                (self.input.get(self.offset + index) != Some(byte)).then_some(self.offset + index)
            });
        }
        self.offset = self.offset.saturating_add(bytes.len());
        Ok(())
    }
}

fn encode<A: Allocator, S: Allocator + Clone, W: Write>(
    value: &Value<A>,
    scratch: S,
    encoder: &mut Encoder<W>,
) -> Result<(), minicbor::encode::Error<W::Error>> {
    for visit in Walk::new_in(value, Order::LengthFirst, scratch) {
        match visit {
            Visit::Leaf(Value::Null) => { encoder.null()?; }
            Visit::Leaf(Value::Bool(boolean)) => { encoder.bool(*boolean)?; }
            Visit::Leaf(Value::Int(number)) => {
                if let Some(signed) = number.as_i64() {
                    encoder.i64(signed)?;
                } else if let Some(unsigned) = number.as_u64() {
                    encoder.u64(unsigned)?;
                }
            }
            Visit::Leaf(Value::Float(float)) => {
                let half = half::f16::from_f64(*float);
                let single = *float as f32;
                if float.is_nan() {
                    encoder.f16(f32::NAN)?;
                } else if half.to_f64().to_bits() == float.to_bits() {
                    encoder.f16(single)?;
                } else if f64::from(single).to_bits() == float.to_bits() {
                    encoder.f32(single)?;
                } else {
                    encoder.f64(*float)?;
                }
            }
            Visit::Leaf(Value::Text(text)) => { encoder.str(text.as_str())?; }
            Visit::Leaf(Value::Bytes(bytes)) => { encoder.bytes(bytes.as_slice())?; }
            Visit::StartList(list) => {
                encoder.array(u64::try_from(list.len()).unwrap_or(u64::MAX))?;
            }
            Visit::Leaf(Value::List(list)) => {
                encoder.array(u64::try_from(list.len()).unwrap_or(u64::MAX))?;
            }
            Visit::StartMap(map) | Visit::Leaf(Value::Map(map)) => {
                encoder.map(u64::try_from(map.len()).unwrap_or(u64::MAX))?;
            }
            Visit::Key(_, key) => { encoder.str(key)?; }
            Visit::Item(_) | Visit::EndList(_) | Visit::EndMap(_) => {}
        }
    }
    Ok(())
}

/// Append canonical CBOR to an existing output buffer.
pub fn write_into<A: Allocator, B: Allocator, S: Allocator + Clone>(
    value: &Value<A>,
    out: &mut Vec<u8, B>,
    scratch: S,
) -> Result<(), minicbor::encode::Error<AllocFailure>> {
    encode(value, scratch, &mut Encoder::new(VecSink(out)))
}

/// Encode a value with canonical map ordering, shortest integers and shortest exact floats.
pub fn to_vec_in<A: Allocator, B: Allocator + Copy>(
    value: &Value<A>,
    alloc: B,
) -> Result<Vec<u8, B>, minicbor::encode::Error<AllocFailure>> {
    let mut out = Vec::new_in(alloc);
    write_into(value, &mut out, alloc)?;
    Ok(out)
}

struct Budget {
    remaining: usize,
    most_depth: usize,
}

fn value_in<A: Allocator + Copy>(
    decoder: &mut Decoder<'_>,
    alloc: A,
    budget: &mut Budget,
    depth: usize,
) -> Result<Value<A>, Error> {
    let at = decoder.position();
    if budget.remaining == 0 {
        return Err(Error::Refused { at, why: "too many CBOR values" });
    }
    budget.remaining -= 1;
    let kind = decoder.datatype().map_err(Error::Decode)?;
    Ok(match kind {
        Type::Null => { decoder.null().map_err(Error::Decode)?; Value::Null }
        Type::Bool => Value::Bool(decoder.bool().map_err(Error::Decode)?),
        Type::U8 | Type::U16 | Type::U32 | Type::U64 | Type::I8 | Type::I16 | Type::I32 | Type::I64 | Type::Int => {
            let number = i128::from(decoder.int().map_err(Error::Decode)?);
            if number < 0 {
                let signed = i64::try_from(number).map_err(|_| Error::Refused { at, why: "negative CBOR integer below i64::MIN" })?;
                Value::Int(Int::from_i64(signed))
            } else {
                let unsigned = u64::try_from(number).map_err(|_| Error::Refused { at, why: "CBOR integer exceeds u64::MAX" })?;
                Value::Int(Int::from_u64(unsigned))
            }
        }
        Type::F16 | Type::F32 | Type::F64 => Value::Float(decoder.f64().map_err(Error::Decode)?),
        Type::String => {
            let text = decoder.str().map_err(Error::Decode)?;
            let text = String::try_from_str_in(text, alloc)
                .map_err(|_| Error::Refused { at, why: "allocating CBOR text failed" })?;
            Value::Text(text)
        }
        Type::Bytes => {
            let bytes = decoder.bytes().map_err(Error::Decode)?;
            let mut out = Vec::new_in(alloc);
            out.try_extend_from_slice(bytes).map_err(|_| Error::Refused { at, why: "allocating CBOR bytes failed" })?;
            Value::Bytes(out)
        }
        Type::Array => {
            if depth >= budget.most_depth {
                return Err(Error::Refused { at, why: "CBOR nesting exceeds depth limit" });
            }
            let count = decoder.array().map_err(Error::Decode)?
                .ok_or(Error::Refused { at, why: "indefinite CBOR array" })?;
            let count = usize::try_from(count).map_err(|_| Error::Refused { at, why: "CBOR array length exceeds usize" })?;
            if count > budget.remaining || count > decoder.input().len().saturating_sub(decoder.position()) {
                return Err(Error::Refused { at, why: "CBOR array exceeds available input or value limit" });
            }
            let mut out = Vec::new_in(alloc);
            for _ in 0..count {
                let item = value_in(decoder, alloc, budget, depth + 1)?;
                out.try_grow(1)
                    .map_err(|_| Error::Refused { at, why: "allocating CBOR array failed" })?;
                out.push(item);
            }
            Value::List(out)
        }
        Type::Map => {
            if depth >= budget.most_depth {
                return Err(Error::Refused { at, why: "CBOR nesting exceeds depth limit" });
            }
            let count = decoder.map().map_err(Error::Decode)?
                .ok_or(Error::Refused { at, why: "indefinite CBOR map" })?;
            let count = usize::try_from(count).map_err(|_| Error::Refused { at, why: "CBOR map length exceeds usize" })?;
            if count > budget.remaining || count > decoder.input().len().saturating_sub(decoder.position()) / 2 {
                return Err(Error::Refused { at, why: "CBOR map exceeds available input or value limit" });
            }
            let mut out = Map::new_in(alloc);
            for _ in 0..count {
                let key_at = decoder.position();
                let key = decoder.str().map_err(Error::Decode)?;
                let key = String::try_from_str_in(key, alloc)
                    .map_err(|_| Error::Refused { at: key_at, why: "allocating CBOR map key failed" })?;
                let value = value_in(decoder, alloc, budget, depth + 1)?;
                out.insert_new(key, value).map_err(|_| Error::Refused { at: key_at, why: "duplicate CBOR map key" })?;
            }
            Value::Map(out)
        }
        Type::Undefined | Type::Simple | Type::BytesIndef | Type::StringIndef
        | Type::ArrayIndef | Type::MapIndef | Type::Tag | Type::Break | Type::Unknown(_) => {
            return Err(Error::Refused { at, why: "unsupported or indefinite CBOR value" });
        }
    })
}

/// Decode a complete value only when its bytes are the canonical RFC 8949 representation.
pub fn read_in<A: Allocator + Copy>(
    bytes: &[u8],
    limits: Limits,
    alloc: A,
) -> Result<Value<A>, Error> {
    if bytes.len() > limits.most_bytes {
        return Err(Error::Refused { at: 0, why: "CBOR input exceeds byte limit" });
    }
    let mut decoder = Decoder::new(bytes);
    let mut budget = Budget { remaining: Limits::MOST_VALUES, most_depth: limits.most_depth };
    let value = value_in(&mut decoder, alloc, &mut budget, 0)?;
    if decoder.position() != bytes.len() {
        return Err(Error::Refused { at: decoder.position(), why: "bytes after the CBOR value" });
    }
    let mut comparison = CompareSink { input: bytes, offset: 0, first_difference: None };
    encode(&value, alloc, &mut Encoder::new(&mut comparison)).map_err(Error::Verify)?;
    if let Some(at) = comparison.first_difference.or_else(|| (comparison.offset != bytes.len()).then_some(comparison.offset)) {
        return Err(Error::Refused { at, why: "non-canonical CBOR encoding" });
    }
    Ok(value)
}

/// Check a canonical CBOR value without exposing an unchecked parsed result.
pub fn check<A: Allocator + Copy>(bytes: &[u8], limits: Limits, alloc: A) -> Result<(), Error> {
    let _ = read_in(bytes, limits, alloc)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_vectors_round_trip_without_changing_bytes() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        for bytes in [
            &b"\x00"[..], &b"\x18\x18"[..], &b"\x20"[..],
            &b"\x1b\xff\xff\xff\xff\xff\xff\xff\xff"[..],
            &b"\x3b\x7f\xff\xff\xff\xff\xff\xff\xff"[..],
            &b"\xf9\x00\x00"[..], &b"\xf9\x80\x00"[..],
            &b"\xf9\x3c\x00"[..], &b"\xfa\x47\xc3\x50\x00"[..],
            &b"\xfb\x3f\xf1\x99\x99\x99\x99\x99\x9a"[..],
            &b"\xf9\x7e\x00"[..], &b"\x43\x00\xff\x01"[..],
            &b"\xa2\x61a\x01\x61b\x02"[..],
        ] {
            let value = read_in(bytes, Limits::SHIPPED, alloc).expect("canonical CBOR input");
            let encoded = to_vec_in(&value, alloc).expect("canonical CBOR output");
            assert_eq!(encoded.as_slice(), bytes);
        }
    }

    #[test]
    fn noncanonical_or_unbounded_wire_values_are_refused() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        for bytes in [
            &b"\x18\x17"[..], &b"\x9f\x01\xff"[..],
            &b"\x19\x00\x17"[..], &b"\x1a\x00\x00\xff\xff"[..],
            &b"\x1b\x00\x00\x00\x00\xff\xff\xff\xff"[..],
            &b"\x38\x17"[..], &b"\x58\x00"[..],
            &b"\x78\x01a"[..], &b"\x98\x00"[..], &b"\xb8\x00"[..],
            &b"\xfb\x3f\xf0\x00\x00\x00\x00\x00\x00"[..],
            &b"\xfa\x3f\x80\x00\x00"[..],
            &b"\xf9\x7e\x01"[..], &b"\xf9\xfe\x00"[..],
            &b"\xa2\x61b\x01\x61a\x02"[..],
            &b"\xa2\x61a\x01\x61a\x02"[..], &b"\x00\x00"[..],
            &b"\x3b\xff\xff\xff\xff\xff\xff\xff\xff"[..],
            &b"\xc0\x00"[..], &b"\xf7"[..], &b"\xa1\x01\x02"[..],
        ] {
            assert!(read_in(bytes, Limits::SHIPPED, alloc).is_err(), "{bytes:02x?}");
        }
        assert!(read_in(b"\x81\x00", Limits { most_bytes: 1, most_depth: 1 }, alloc).is_err());
        assert!(read_in(b"\x81\x00", Limits { most_bytes: 2, most_depth: 0 }, alloc).is_err());
    }

    #[test]
    fn canonical_writer_sorts_keys_and_normalizes_floats() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        let mut map = Map::new_in(alloc);
        map.insert(String::from_str_in("aa", alloc), Value::Int(Int::from_u64(2)));
        map.insert(String::from_str_in("b", alloc), Value::Int(Int::from_u64(1)));
        let bytes = to_vec_in(&Value::Map(map), alloc).expect("map encoding");
        assert_eq!(bytes.as_slice(), b"\xa2\x61b\x01\x62aa\x02");
        for (value, expected) in [
            (f64::from_bits(0x7ff8_0000_0000_0001), &b"\xf9\x7e\x00"[..]),
            (0.5, &b"\xf9\x38\x00"[..]),
            (f64::from(f32::MIN_POSITIVE), &b"\xfa\x00\x80\x00\x00"[..]),
            (1.0e-7, &b"\xfb\x3e\x7a\xd7\xf2\x9a\xbc\xaf\x48"[..]),
        ] {
            let bytes = to_vec_in(&Value::<blaze_own::Alloc<'_>>::Float(value), alloc).expect("float encoding");
            assert_eq!(bytes.as_slice(), expected);
        }
    }
}
