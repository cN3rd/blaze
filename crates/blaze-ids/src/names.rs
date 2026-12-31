//! Stable non-cryptographic hash of lexer names.

/// Stable non-cryptographic hash of lexer names, also used to look up compiled-in symbols.
/// The byte sequence is persisted in token fingerprints; changing it invalidates existing keys.
pub const NAME_K: u64 = 0xf135_7aea_2e62_a9c5;

pub const fn name_hash_start(len: usize) -> u64 {
    (len as u64).wrapping_mul(NAME_K)
}

pub const fn name_hash_word(h: u64, word: u64) -> u64 {
    (h ^ word).wrapping_mul(NAME_K).rotate_left(26)
}

pub const fn name_hash_finish(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

pub const fn name_hash(bytes: &[u8]) -> u64 {
    let mut h = name_hash_start(bytes.len());
    let mut rest = bytes;
    while let &[a, b, c, d, e, f, g, last, ref tail @ ..] = rest {
        h = name_hash_word(h, u64::from_le_bytes([a, b, c, d, e, f, g, last]));
        rest = tail;
    }
    if !rest.is_empty() {
        let mut word = 0u64;
        while let Some((&byte, prefix)) = rest.split_last() {
            word = (word << 8) | u64::from_le_bytes([byte, 0, 0, 0, 0, 0, 0, 0]);
            rest = prefix;
        }
        h = name_hash_word(h, word);
    }
    name_hash_finish(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_symbol_name_hashes() {
        assert_eq!(name_hash(b""), 0);
        assert_eq!(name_hash(b"iter"), 0x69b3_a3c8_153b_f3e1);
        assert_eq!(name_hash(b"self"), 0x8ee2_77cb_dda4_1080);
        assert_eq!(name_hash(b"abcdefgh"), 0x4ff5_ef7d_6d70_2641);
        assert_eq!(name_hash(b"abcdefghi"), 0x06f2_6ec8_5979_7a42);
    }
}
