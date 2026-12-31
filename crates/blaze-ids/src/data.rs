//! Serde forms of fixed-width IDs: CBOR byte strings and JSON integer lists.

use core::fmt;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{ContentId, Fingerprint};

struct FixedBytes<const N: usize>([u8; N]);

impl<'de, const N: usize> Deserialize<'de> for FixedBytes<N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BytesVisitor<const N: usize>;

        impl<'de, const N: usize> Visitor<'de> for BytesVisitor<N> {
            type Value = FixedBytes<N>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "exactly {N} bytes")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<Self::Value, E> {
                let fixed = bytes.try_into().map_err(|_| E::invalid_length(bytes.len(), &self))?;
                Ok(FixedBytes(fixed))
            }

            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut fixed = [0; N];
                for (index, byte) in fixed.iter_mut().enumerate() {
                    *byte = seq
                        .next_element()?
                        .ok_or_else(|| serde::de::Error::invalid_length(index, &self))?;
                }
                if seq.next_element::<u8>()?.is_some() {
                    return Err(serde::de::Error::invalid_length(N + 1, &self));
                }
                Ok(FixedBytes(fixed))
            }
        }

        deserializer.deserialize_bytes(BytesVisitor::<N>)
    }
}

impl Serialize for ContentId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for ContentId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        FixedBytes::<32>::deserialize(deserializer).map(|bytes| Self(bytes.0))
    }
}

impl Serialize for Fingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(&self.0.to_le_bytes())
    }
}

impl<'de> Deserialize<'de> for Fingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        FixedBytes::<16>::deserialize(deserializer).map(|bytes| Self(u128::from_le_bytes(bytes.0)))
    }
}

#[cfg(test)]
mod tests {
    use crate::{ContentId, Fingerprint};

    #[test]
    fn ids_round_trip_and_refuse_wrong_width_or_byte() {
        let id = ContentId::of("blaze-ids data test 1", b"x");
        let json = serde_json::to_string(&id).expect("serialize content id");
        assert_eq!(serde_json::from_str::<ContentId>(&json).expect("content id"), id);
        for json in ["[]", "[256]", "null", "\"abc\""] {
            assert!(serde_json::from_str::<ContentId>(json).is_err(), "{json}");
        }

        let fingerprint = Fingerprint(0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10);
        let json = serde_json::to_string(&fingerprint).expect("serialize fingerprint");
        assert_eq!(serde_json::from_str::<Fingerprint>(&json).expect("fingerprint"), fingerprint);
        assert!(json.starts_with("[16,15,14,13,"));
        assert!(serde_json::from_str::<Fingerprint>("[]").is_err());
    }
}
