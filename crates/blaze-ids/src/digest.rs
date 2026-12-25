/// Select the portable first word of a content digest.
pub const fn digest_word<const N: usize>(digest: &[u8; N]) -> u64 {
    struct Width<const M: usize>;
    impl<const M: usize> Width<M> {
        const CHECK: () = assert!(M >= 8, "a digest's word needs eight bytes");
    }
    let () = Width::<N>::CHECK;
    let mut word = 0u64;
    let mut at = 0;
    while at < 8 {
        word |= (digest[at] as u64) << (at * 8);
        at += 1;
    }
    word
}

/// Stable, ordered combination of a digest word with another key field.
pub const fn fold_part(word: u64, part: u64) -> u64 {
    let product =
        ((word ^ part ^ 0x9216_d5d9_8979_fb1b) as u128).wrapping_mul(0x243f_6a88_85a3_08d3u128);
    (product as u64) ^ ((product >> 64) as u64)
}

#[cfg(test)]
mod tests {
    use super::{digest_word, fold_part};

    #[test]
    fn digest_word_and_fold_match_pinned_bytes() {
        assert_eq!(digest_word(&[0, 1, 2, 3, 4, 5, 6, 7]), 0x0706_0504_0302_0100);
        assert_eq!(fold_part(0x0706_0504_0302_0100, 42), 0xc3f3_966b_c50a_5e76);
    }
}
