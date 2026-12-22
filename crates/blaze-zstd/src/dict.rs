//! Pre-hashed RFC 8878 §5 raw-content dictionary for compressing many small related records
//! (such as Rust source files or columnar records) without re-hashing the dictionary per frame.

use alloc::vec::Vec;

use blaze_own::{
    LZ77_DEF_BUCKETS, LZ77_FAST_HASH_SIZE, lz77_preload_default, lz77_preload_fast,
};

use crate::ZstdError;

/// Maximum raw-content dictionary size (128 KiB, well within both fast 512 KiB and default 2 MiB
/// LZ77 windows).
pub const MAX_DICT_BYTES: usize = 128 * 1024;

/// A pre-hashed RFC 8878 raw-content dictionary.
///
/// Built once from representative bytes (e.g. concatenated Rust source idioms or a pack's
/// embedded dictionary) and reused across arbitrarily many [`crate::ZstdEncoder::compress_with_dict_into`]
/// calls: each frame copies the pre-hashed LZ77 table in one `memcpy` and matches directly into
/// the dictionary prefix.
pub struct ZstdDict {
    bytes: Vec<u8>,
    fast_table: Vec<u32>,
    default_table: Vec<u64>,
}

impl ZstdDict {
    /// Build a pre-hashed raw-content dictionary from `dict_bytes`.
    ///
    /// If `dict_bytes` exceeds [`MAX_DICT_BYTES`], only its trailing [`MAX_DICT_BYTES`] are kept
    /// (the closest prefix to the start of compressed frames).
    pub fn new(dict_bytes: &[u8]) -> Result<Self, ZstdError> {
        let slice = dict_bytes
            .get(dict_bytes.len().saturating_sub(MAX_DICT_BYTES)..)
            .ok_or(ZstdError::CorruptSequences)?;
        let mut dict = Self {
            bytes: Vec::new(),
            fast_table: Vec::new(),
            default_table: Vec::new(),
        };
        dict.bytes.extend_from_slice(slice);
        dict.fast_table.resize(LZ77_FAST_HASH_SIZE, 0);
        dict.default_table.resize(LZ77_DEF_BUCKETS, 0);
        let Ok(fast) = dict.fast_table.as_mut_slice().try_into() else {
            return Err(ZstdError::CorruptSequences);
        };
        lz77_preload_fast(slice, fast);
        let Ok(default) = dict.default_table.as_mut_slice().try_into() else {
            return Err(ZstdError::CorruptSequences);
        };
        lz77_preload_default(slice, default);

        Ok(dict)
    }

    /// Raw dictionary bytes (at most [`MAX_DICT_BYTES`]).
    #[inline]
    pub fn bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    #[inline]
    pub(crate) fn history(&self) -> Option<(&[u8], &[u32], &[u64])> {
        if self.bytes.is_empty() {
            return None;
        }
        Some((self.bytes(), self.fast_table.as_slice(), self.default_table.as_slice()))
    }
}
