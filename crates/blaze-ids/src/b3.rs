//! BLAKE3 domain keys and parallel subtree hashing for content IDs.

use blake3::Hasher;
use blake3::hazmat::{self, HasherExt, Mode};

pub use blake3::{BLOCK_LEN, CHUNK_LEN, OUT_LEN};

pub type ContextKey = [u8; 32];
pub const BACKEND: &str = "blake3";

pub fn hash(bytes: &[u8]) -> [u8; 32] {
    *blake3::hash(bytes).as_bytes()
}

pub fn context_key(context: &str) -> ContextKey {
    hazmat::hash_derive_key_context(context)
}

pub fn derive_key_with(key: &ContextKey, material: &[u8]) -> [u8; 32] {
    let mut hasher = Hasher::new_from_context_key(key);
    hasher.update(material);
    *hasher.finalize().as_bytes()
}

/// A stripe whose offset is measured in BLAKE3 chunks.
pub struct SubtreeHasher(Hasher);

impl SubtreeHasher {
    pub fn new_from_context_key(key: &ContextKey, start_chunk: u64) -> Self {
        let offset = start_chunk.checked_mul(CHUNK_LEN as u64).expect("subtree byte offset fits");
        let mut hasher = Hasher::new_from_context_key(key);
        hasher.set_input_offset(offset);
        Self(hasher)
    }

    pub fn update(&mut self, input: &[u8]) -> &mut Self {
        self.0.update(input);
        self
    }

    pub fn finalize_non_root(&self) -> hazmat::ChainingValue {
        self.0.finalize_non_root()
    }

    pub fn finalize_root(&self) -> [u8; 32] {
        *self.0.finalize().as_bytes()
    }
}

/// Fold aligned equal-size stripes, with an optional shorter rightmost stripe.
pub fn finalize_subtrees_from_context_key(
    key: &ContextKey,
    stripe_chunks: u64,
    full: &[hazmat::ChainingValue],
    tail: Option<hazmat::ChainingValue>,
) -> [u8; 32] {
    assert!(stripe_chunks.is_power_of_two(), "subtree stripe width");
    let count = full.len() + usize::from(tail.is_some());
    if count == 0 {
        return derive_key_with(key, b"");
    }
    assert!(count >= 2, "a lone subtree needs its root block");
    let mode = Mode::DeriveKeyMaterial(key);
    fn fold(
        full: &[hazmat::ChainingValue],
        tail: Option<hazmat::ChainingValue>,
        from: usize,
        to: usize,
        mode: Mode<'_>,
        root: bool,
    ) -> hazmat::ChainingValue {
        if to - from == 1 {
            return full.get(from).copied().or(tail).expect("subtree count checked");
        }
        let left_len = 1usize << (to - from - 1).ilog2();
        let mid = from + left_len;
        let left = fold(full, tail, from, mid, mode, false);
        let right = fold(full, tail, mid, to, mode, false);
        if root {
            *hazmat::merge_subtrees_root(&left, &right, mode).as_bytes()
        } else {
            hazmat::merge_subtrees_non_root(&left, &right, mode)
        }
    }
    fold(full, tail, 0, count, mode, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_answers() {
        assert_eq!(
            const_hex::encode(hash(b"")),
            "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"
        );
        assert_eq!(
            const_hex::encode(hash(b"abc")),
            "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85"
        );
    }

    #[test]
    fn subtrees_preserve_derive_key_across_stripe_boundaries() {
        let context = "blaze ids subtree regression 1";
        let key = context_key(context);
        let bytes: Vec<_> = (0..21 * CHUNK_LEN).map(|n| n as u8).collect();
        for stripe_chunks in [1, 2, 4] {
            let stripe_len = stripe_chunks * CHUNK_LEN;
            for len in [
                0,
                1,
                stripe_len,
                stripe_len + 1,
                2 * stripe_len,
                3 * stripe_len,
                5 * stripe_len - 1,
            ] {
                let data = &bytes[..len];
                let cvs: Vec<_> = data
                    .chunks(stripe_len)
                    .enumerate()
                    .map(|(index, chunk)| {
                        let mut hasher = SubtreeHasher::new_from_context_key(
                            &key,
                            (index * stripe_chunks) as u64,
                        );
                        hasher.update(chunk);
                        hasher.finalize_non_root()
                    })
                    .collect();
                let (full, tail) = if len % stripe_len == 0 {
                    (cvs.as_slice(), None)
                } else {
                    let (&last, rest) = cvs.split_last().expect("nonempty partial stripe");
                    (rest, Some(last))
                };
                let actual = if cvs.len() == 1 {
                    let mut hasher = Hasher::new_from_context_key(&key);
                    *hasher.update(data).finalize().as_bytes()
                } else {
                    finalize_subtrees_from_context_key(&key, stripe_chunks as u64, full, tail)
                };
                assert_eq!(
                    actual,
                    blake3::derive_key(context, data),
                    "{stripe_chunks} chunks, {len} bytes"
                );
            }
        }
    }
}
