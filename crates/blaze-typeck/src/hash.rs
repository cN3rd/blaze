//! The content hash of a world's answer, which a read list keeps (typeck.md, "`World`").
//!
//! 64-bit FNV-1a behind a named domain. It becomes
//! blaze-ids' `ContentId` (BLAKE3, 256 bits) once that crate is at zero third-party crates; until
//! then a collision makes a stale read look fresh with probability about `2^-64` per read.

/// A stable, seedless hasher: equal inputs give equal hashes on every machine and in every
/// process (rule 25). No state of the machine reaches it.
#[derive(Clone, Copy, Debug)]
pub struct StableHasher {
    state: u64,
}

impl StableHasher {
    /// A hasher in a named domain, so two kinds of value never hash alike by construction.
    pub const fn new(domain: &str) -> StableHasher {
        StableHasher { state: 0xcbf2_9ce4_8422_2325 }.bytes(domain.as_bytes()).byte(0xff)
    }

    /// The hash of the bytes so far, after `bytes`.
    pub const fn bytes(mut self, mut bytes: &[u8]) -> StableHasher {
        while let Some((&byte, rest)) = bytes.split_first() {
            self = self.byte(byte);
            bytes = rest;
        }
        self
    }

    /// One byte.
    pub const fn byte(self, b: u8) -> StableHasher {
        StableHasher { state: (self.state ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3) }
    }

    /// A `u32`, little-endian.
    pub fn u32(&mut self, v: u32) {
        *self = self.bytes(&v.to_le_bytes());
    }

    /// A `u64`, little-endian.
    pub fn u64(&mut self, v: u64) {
        *self = self.bytes(&v.to_le_bytes());
    }

    /// A `u128`, little-endian.
    pub fn u128(&mut self, v: u128) {
        *self = self.bytes(&v.to_le_bytes());
    }

    /// A tag byte, separating variants of an enum.
    pub fn tag(&mut self, v: u8) {
        *self = self.byte(v);
    }

    /// The hash.
    pub const fn finish(self) -> u64 {
        self.state
    }
}

/// A value whose content a read list may hash. Implemented by every answer of `World`, so the
/// recorder hashes what the driver was told, negative answers included.
pub trait ContentHash {
    /// Feeds this value's content, and nothing of where it lives, to `h`.
    fn hash_into(&self, h: &mut StableHasher);
}

impl<T: ContentHash> ContentHash for Option<T> {
    fn hash_into(&self, h: &mut StableHasher) {
        match self {
            None => h.tag(0),
            Some(v) => {
                h.tag(1);
                v.hash_into(h);
            }
        }
    }
}

impl<T: ContentHash> ContentHash for [T] {
    fn hash_into(&self, h: &mut StableHasher) {
        h.u64(self.len() as u64);
        for v in self {
            v.hash_into(h);
        }
    }
}

impl ContentHash for u32 {
    fn hash_into(&self, h: &mut StableHasher) {
        h.u32(*self);
    }
}

impl ContentHash for u64 {
    fn hash_into(&self, h: &mut StableHasher) {
        h.u64(*self);
    }
}

impl ContentHash for bool {
    fn hash_into(&self, h: &mut StableHasher) {
        h.tag(u8::from(*self));
    }
}

#[test]
fn keeps_historical_schema_and_answer_hashes() {
    const RECORD: u64 = StableHasher::new("record-schema").bytes(&0u64.to_le_bytes()).finish();
    const OPEN: u64 = StableHasher::new("open-record-schema").bytes(&0u64.to_le_bytes()).finish();
    assert_eq!(RECORD, 0x3515_ec02_c1fe_9b81);
    assert_eq!(OPEN, 0x7a6a_c51e_0461_90c8);

    let mut h = StableHasher::new("typeck-compat").bytes(&[0x80, 0]);
    h.u32(0x0123_4567);
    h.u64(0xdead_beef_1020_3456);
    h.u128(0x8877_6655_4433_2211_00ff_eedd_ccbb_aa99);
    h.tag(0xa5);
    assert_eq!(h.finish(), 0x52b8_04fd_6b5b_c2c8);
}
