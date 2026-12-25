//! Bounded integer reads and writes backed by the shared LEB128 codec.
#![forbid(unsafe_code)]

/// Each operation uses at most ten bytes. Reads return `None` on truncation
/// or overflow. Use the `_shortest` readers for canonical keys and records.
/// Ordinary reads allow padded relocations. Short outputs remain untouched.
#[derive(Debug, Clone, Copy)]
pub struct CheckedLeb128;

impl CheckedLeb128 {
    /// Read one unsigned value and its byte count. Only 0 and 1 fit in byte ten.
    // #[blaze::pure]
    pub fn decode_uleb128(bytes: &[u8]) -> Option<(u64, usize)> {
        decode(bytes, |input| leb128::read::unsigned(input))
    }

    /// Read one signed value and its byte count. Byte ten must be 0 or 0x7f.
    // #[blaze::pure]
    pub fn decode_sleb128(bytes: &[u8]) -> Option<(i64, usize)> {
        decode(bytes, |input| leb128::read::signed(input))
    }

    /// Reject redundant high zero groups.
    // #[blaze::pure]
    pub fn decode_uleb128_shortest(bytes: &[u8]) -> Option<(u64, usize)> {
        let (value, len) = Self::decode_uleb128(bytes)?;
        (len == leb128::write::unsigned_len(value)).then_some((value, len))
    }

    /// Reject redundant sign extension, retaining a required sign group.
    // #[blaze::pure]
    pub fn decode_sleb128_shortest(bytes: &[u8]) -> Option<(i64, usize)> {
        let (value, len) = Self::decode_sleb128(bytes)?;
        (len == leb128::write::signed_len(value)).then_some((value, len))
    }

    /// Write the shortest unsigned encoding and return its byte count.
    pub fn encode_uleb128(val: u64, out: &mut [u8]) -> Option<usize> {
        if leb128::write::unsigned_len(val) > out.len() {
            return None;
        }
        leb128::write::unsigned(&mut &mut out[..], val).ok()
    }

    /// Write the shortest signed encoding and return its byte count.
    pub fn encode_sleb128(val: i64, out: &mut [u8]) -> Option<usize> {
        if leb128::write::signed_len(val) > out.len() {
            return None;
        }
        leb128::write::signed(&mut &mut out[..], val).ok()
    }
}

// #[blaze::pure]
fn decode<T>(bytes: &[u8], read: impl FnOnce(&mut &[u8]) -> Result<T, leb128::read::Error>) -> Option<(T, usize)> {
    let mut input = &bytes[..bytes.len().min(10)];
    let value = read(&mut input).ok()?;
    Some((value, bytes.len().min(10) - input.len()))
}

/// See [`CheckedLeb128::decode_uleb128`].
// #[blaze::pure]
pub fn decode_uleb128(bytes: &[u8]) -> Option<(u64, usize)> {
    CheckedLeb128::decode_uleb128(bytes)
}

/// See [`CheckedLeb128::decode_sleb128`].
// #[blaze::pure]
pub fn decode_sleb128(bytes: &[u8]) -> Option<(i64, usize)> {
    CheckedLeb128::decode_sleb128(bytes)
}

/// See [`CheckedLeb128::encode_uleb128`].
pub fn encode_uleb128(val: u64, out: &mut [u8]) -> Option<usize> {
    CheckedLeb128::encode_uleb128(val, out)
}

/// See [`CheckedLeb128::encode_sleb128`].
pub fn encode_sleb128(val: i64, out: &mut [u8]) -> Option<usize> {
    CheckedLeb128::encode_sleb128(val, out)
}

#[cfg(test)]
mod tests {
    use super::CheckedLeb128 as Leb;

    #[test]
    fn shortest_reads_distinguish_padding_from_required_sign_bits() {
        assert_eq!(Leb::decode_uleb128_shortest(&[0x81, 0]), None);
        assert_eq!(Leb::decode_sleb128_shortest(&[0x80, 0]), None);
        assert_eq!(Leb::decode_sleb128_shortest(&[0xff, 0x7f]), None);
        assert_eq!(Leb::decode_sleb128_shortest(&[0xc0, 0, 42]), Some((64, 2)));
        assert_eq!(Leb::decode_sleb128_shortest(&[0xbf, 0x7f, 42]), Some((-65, 2)));
        assert_eq!(Leb::decode_uleb128_shortest(&[0xff, 0xff, 0xff, 0xff, 15]), Some((u64::from(u32::MAX), 5)));
        assert_eq!(Leb::decode_sleb128_shortest(&[0x80, 0x80, 0x80, 0x80, 0x78]), Some((i64::from(i32::MIN), 5)));
    }

    #[test]
    fn shortest_reads_stop_at_the_64_bit_boundary() {
        let mut input = [0x80; 19];
        *input.last_mut().expect("nineteen bytes") = 1;
        for len in 0..=input.len() {
            let prefix = input.get(..len).expect("bounded prefix");
            assert_eq!(Leb::decode_uleb128_shortest(prefix), None);
            assert_eq!(Leb::decode_sleb128_shortest(prefix), None);
        }
        let mut ten = [0xff; 10];
        *ten.last_mut().expect("ten bytes") = 1;
        assert_eq!(Leb::decode_uleb128_shortest(&ten), Some((u64::MAX, 10)));
        assert_eq!(Leb::decode_sleb128_shortest(&ten), None);
        *ten.last_mut().expect("ten bytes") = 0;
        assert_eq!(Leb::decode_uleb128_shortest(&ten), None);
        assert_eq!(Leb::decode_sleb128_shortest(&ten), Some((i64::MAX, 10)));
    }
}
