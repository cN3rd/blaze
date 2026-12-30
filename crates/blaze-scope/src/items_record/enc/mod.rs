//! Lightweight column encodings read in place (docs/plan/design/columns.md): a column of
//! integers or of strings is encoded once into bytes a record holds as a `Slice<u8>`, and is
//! then read where it lies, one value at a time or a block at a time, with no copy of the
//! column out first. That is what rule 51 (a record is written once and read in place) asks
//! of compression; block compressors (zstd, DEFLATE) decompress-and-copy and stay off this path.
//!
//! | module | what |
//! |---|---|
//! | [`bits`] | bit-packing: `n` values of `w` bits end to end, least significant bit first; `get(i)` is one unaligned load, a shift and a mask; eight values unpack by one 16-byte load and a byte shuffle (`swizzle_dyn`) a part |
//! | [`block`] | the schemes of one block of 1,024 integers: frame of reference, frame against a line, run-length, delta, delta of delta; each block's scheme and parameters in a fixed 24-byte directory entry, its body only packed values |
//! | [`ints`] | an integer column: blocks behind a directory, or a dictionary (distinct values in first-use order) over a column of codes; the chooser |
//! | [`ef`] | a sorted list of distinct `u64` ids below a bound, in Elias-Fano form, read by value: `next_geq`, `contains`, a leapfrog intersection, about `2 + log2(u / n)` bits an id |
//! | [`elias_fano`] | nondecreasing offsets including duplicates and `u64::MAX`, with adjacent reads and predecessor |
//! | [`ids`] | a column of fixed-width ids (32-byte `ContentId`s): each distinct id once in a table, rows as bit-packed codes |
//! | [`fsst`] | FSST's symbol table: up to 255 symbols of 1 to 8 bytes, an escape for any other byte |
//! | [`strs`] | a string column: offsets and bytes, FSST codes, or a dictionary of whole strings; the chooser |
//! | [`front`] | a sorted set of distinct strings, front-coded in buckets of 16: `get` reads one bucket, `find` searches the buckets' first strings in place, a string's index is its rank |
//!
//! Every column's bytes are little-endian, unaligned (a `Slice<u8>` has no alignment), and a
//! pure function of the values and the policy (rule 25): the chooser breaks every tie by a
//! fixed order and reads nothing else. A column is read through a view made once by `open`,
//! which checks every header and bound a read indexes by (rule 74): a read through the view
//! checks nothing again and cannot leave the column's bytes. Values inside packed data that
//! index something (an offset, a dictionary code) are clamped where they index; their meaning
//! is held by the record's digest, checked once at fetch, not by `open`.

pub(super) mod bits;
pub(super) mod block;
pub(super) mod ef;
pub(super) mod front;
pub(super) mod fsst;
pub(super) mod ids;
pub(super) mod ints;
pub(super) mod strs;

use core::fmt;
use core::hash::Hash;

use alloc::vec::Vec;
use foldhash::fast::FixedState;
use indexmap::IndexMap;

#[cfg(test)]
pub(super) use block::GetCost;
pub(super) use super::elias_fano::encode_to as encode_elias_fano;
#[cfg(test)]
pub(super) use super::elias_fano::EliasFanoView;
pub(super) use ids::{IdView, encode_ids};
pub(super) use ints::{IntPolicy, IntView, encode_ints};
pub(super) use strs::StrPolicy;
#[cfg(test)]
use strs::{encode_strs, StrView};

/// First-use order is part of the column's byte format; hash-table iteration order is not.
fn dictionary<K: Copy + Eq + Hash>(rows: &[K]) -> Result<(Vec<K>, Vec<u64>), EncError> {
    let _ = len32(rows.len(), "a dictionary's row count")?;
    let mut positions = IndexMap::<K, u32, FixedState>::with_hasher(FixedState::default());
    let mut values = Vec::new();
    values.reserve(rows.len());
    let mut codes = scratch(rows.len());
    for &row in rows {
        let code = match positions.entry(row) {
            indexmap::map::Entry::Occupied(entry) => *entry.get(),
            indexmap::map::Entry::Vacant(entry) => {
                let code = len32(values.len(), "a dictionary's distinct values")?;
                values.push(row);
                entry.insert(code);
                code
            }
        };
        codes.push(u64::from(code));
    }
    Ok((values, codes))
}

/// Why a column was not written or not opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncError {
    /// The column format or layout cannot represent `what` at length `len`.
    TooLong { what: &'static str, len: usize },
    /// A computed size exceeds the host's address space.
    AddressSpace { what: &'static str, size: u64 },
    /// The bytes are not a column: `what` is wrong at byte `at` of the column.
    Corrupt { what: &'static str, at: usize },
    /// A caller's buffer of `have` bytes is too short for the string `index`, which may need
    /// `need`.
    Buffer { index: usize, need: usize, have: usize },
}

impl fmt::Display for EncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncError::TooLong { what, len } => {
                write!(f, "blaze_columns::enc: {what} exceeds the column limit at {len}")
            }
            EncError::AddressSpace { what, size } => {
                write!(f, "blaze_columns::enc: {what} has size {size}, past usize")
            }
            EncError::Corrupt { what, at } => {
                write!(f, "blaze_columns::enc: not a column: {what} at byte {at}")
            }
            EncError::Buffer { index, need, have } => write!(
                f,
                "blaze_columns::enc: string {index} may need {need} bytes of buffer, the caller gave {have}"
            ),
        }
    }
}

impl core::error::Error for EncError {}

fn scratch<T>(capacity: usize) -> Vec<T> {
    Vec::with_capacity(capacity)
}

/// Writes shared by the column encoders.
pub(crate) trait Output {
    fn put(&mut self, bytes: &[u8]) -> Result<(), EncError>;
    fn zeros(&mut self, n: usize) -> Result<&mut [u8], EncError>;
}

impl Output for Vec<u8> {
    fn put(&mut self, bytes: &[u8]) -> Result<(), EncError> {
        self.extend_from_slice(bytes);
        Ok(())
    }

    fn zeros(&mut self, n: usize) -> Result<&mut [u8], EncError> {
        self.reserve(n);
        let start = self.len();
        self.resize(start + n, 0);
        self.get_mut(start..).ok_or(EncError::Corrupt { what: "a missing output reservation", at: start })
    }
}

/// `len` as the `u32` a header holds.
pub(crate) fn len32(len: usize, what: &'static str) -> Result<u32, EncError> {
    let Ok(count) = u32::try_from(len) else { return Err(EncError::TooLong { what, len }) };
    Ok(count)
}

/// Writes `value` over the four bytes at `at`, which a header reserved.
pub(crate) fn patch32(out: &mut [u8], at: usize, value: u32) -> Result<(), EncError> {
    let slot = out.get_mut(at..).and_then(|rest| rest.get_mut(..4))
        .ok_or(EncError::Corrupt { what: "a missing four-byte output field", at })?;
    slot.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

/// Count complete groups and a possible tail without rounding the input past usize::MAX.
#[inline]
pub(crate) fn groups(n: usize, width: usize) -> usize {
    n / width + usize::from(n % width != 0)
}

/// Borrow one complete field without adding its width to an unchecked offset.
#[inline]
fn array_at<const N: usize>(bytes: &[u8], at: usize) -> Option<&[u8; N]> {
    match <&[u8; N]>::try_from(bytes.get(at..)?.get(..N)?) {
        Ok(field) => Some(field),
        Err(_) => None,
    }
}

/// The `u32` at `at`, or why not.
pub(crate) fn read32(bytes: &[u8], at: usize, what: &'static str) -> Result<u32, EncError> {
    match array_at::<4>(bytes, at) {
        Some(b) => Ok(u32::from_le_bytes(*b)),
        None => Err(EncError::Corrupt { what, at }),
    }
}

/// The `u64` at `at`, or why not.
pub(crate) fn read64(bytes: &[u8], at: usize, what: &'static str) -> Result<u64, EncError> {
    match array_at::<8>(bytes, at) {
        Some(b) => Ok(u64::from_le_bytes(*b)),
        None => Err(EncError::Corrupt { what, at }),
    }
}

/// The byte at `at`, or why not.
pub(crate) fn read8(bytes: &[u8], at: usize, what: &'static str) -> Result<u8, EncError> {
    bytes.get(at).copied().ok_or(EncError::Corrupt { what, at })
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use super::*;
    use super::ef::{SortedIds, encode_sorted_ids};

    #[test]
    fn encoding_round_trips_without_allocator_handles() {
        let numbers = [0, 7, 7, u64::MAX, 0, 7];
        let mut bytes = Vec::new();
        encode_ints(&numbers, IntPolicy::RECORD, &mut bytes).unwrap();
        let view = IntView::open(&bytes).unwrap();
        assert_eq!(view.len(), numbers.len());
        for (i, value) in numbers.iter().enumerate() {
            assert_eq!(view.get(i), *value);
        }

        bytes.clear();
        let strings: [&[u8]; 4] = [b"alpha", b"", b"alpha", b"beta"];
        encode_strs(&strings, StrPolicy::RECORD, &mut bytes).unwrap();
        let view = StrView::open(&bytes).unwrap();
        let mut buf = [0; 32];
        for (i, string) in strings.iter().enumerate() {
            assert_eq!(view.get(i, &mut buf).unwrap(), *string);
        }

        bytes.clear();
        let ids = [[3u8; 32], [9u8; 32], [3u8; 32]];
        encode_ids(&ids, &mut bytes).unwrap();
        let view = IdView::<32>::open(&bytes).unwrap();
        assert_eq!(view.table().copied().collect::<Vec<_>>(), ids[..2]);
        for (i, id) in ids.iter().enumerate() {
            assert_eq!(view.get(i), id);
        }

        bytes.clear();
        encode_ids(&[[]; 3], &mut bytes).unwrap();
        let view = IdView::<0>::open(&bytes).unwrap();
        assert_eq!(view.table().len(), 1);
        assert_eq!(view.get(2), &[] as &[u8; 0]);
    }

    #[test]
    fn sorted_ids_reject_invalid_inputs_without_writing() {
        let mut bytes = Vec::new();
        assert!(encode_sorted_ids(&[1, 1], 3, &mut bytes).is_err());
        assert!(bytes.is_empty());
        encode_sorted_ids(&[0, 2, 8], 9, &mut bytes).unwrap();
        let view = SortedIds::open(&bytes).unwrap();
        assert_eq!(view.iter().collect::<Vec<_>>(), [0, 2, 8]);
        assert_eq!(view.get(1), Some(2));
        assert_eq!(view.get(3), None);
    }
}
