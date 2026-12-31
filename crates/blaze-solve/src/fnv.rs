//! Stable FNV-1a fingerprints used by persisted solver keys.

use core::hash::Hasher;

pub(crate) const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const PRIME: u64 = 0x0000_0100_0000_01b3;

pub(crate) const fn bytes(bytes: &[u8]) -> u64 {
    let mut state = OFFSET;
    let mut i = 0;
    while i < bytes.len() {
        state = (state ^ bytes[i] as u64).wrapping_mul(PRIME);
        i += 1;
    }
    state
}

#[derive(Clone, Copy)]
pub(crate) struct Fnv1a64(u64);

impl Fnv1a64 {
    pub(crate) const fn new() -> Self {
        Self(OFFSET)
    }

    pub(crate) const fn from_state(state: u64) -> Self {
        Self(state)
    }

    pub(crate) const fn str(self, value: &str) -> Self {
        self.bytes(value.as_bytes())
    }

    pub(crate) const fn word(self, word: u64) -> Self {
        Self((self.0 ^ word).wrapping_mul(PRIME))
    }

    pub(crate) const fn get(self) -> u64 {
        self.0
    }

    pub(crate) const fn u128_le(self, value: u128) -> Self {
        let bytes = value.to_le_bytes();
        let mut state = self.0;
        let mut i = 0;
        while i < bytes.len() {
            state = (state ^ bytes[i] as u64).wrapping_mul(PRIME);
            i += 1;
        }
        Self(state)
    }

    pub(crate) const fn u64_le(self, value: u64) -> Self {
        let bytes = value.to_le_bytes();
        let mut state = self.0;
        let mut i = 0;
        while i < bytes.len() {
            state = (state ^ bytes[i] as u64).wrapping_mul(PRIME);
            i += 1;
        }
        Self(state)
    }

    pub(crate) const fn bytes(self, bytes: &[u8]) -> Self {
        let mut state = self.0;
        let mut i = 0;
        while i < bytes.len() {
            state = (state ^ bytes[i] as u64).wrapping_mul(PRIME);
            i += 1;
        }
        Self(state)
    }
}

impl Hasher for Fnv1a64 {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ byte as u64).wrapping_mul(PRIME);
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.write(&value.to_le_bytes());
    }
    fn write_u16(&mut self, value: u16) {
        self.write(&value.to_le_bytes());
    }
    fn write_u32(&mut self, value: u32) {
        self.write(&value.to_le_bytes());
    }
    fn write_u64(&mut self, value: u64) {
        self.write(&value.to_le_bytes());
    }
    fn write_u128(&mut self, value: u128) {
        self.write(&value.to_le_bytes());
    }
    fn write_usize(&mut self, value: usize) {
        self.write(&(value as u64).to_le_bytes());
    }
    fn write_i8(&mut self, value: i8) {
        self.write(&value.to_le_bytes());
    }
    fn write_i16(&mut self, value: i16) {
        self.write(&value.to_le_bytes());
    }
    fn write_i32(&mut self, value: i32) {
        self.write(&value.to_le_bytes());
    }
    fn write_i64(&mut self, value: i64) {
        self.write(&value.to_le_bytes());
    }
    fn write_i128(&mut self, value: i128) {
        self.write(&value.to_le_bytes());
    }
    fn write_isize(&mut self, value: isize) {
        self.write(&(value as i64).to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_bytes_and_words() {
        assert_eq!(bytes(b"hello"), 0xa430_d846_80aa_bd0b);
        assert_eq!(Fnv1a64::new().word(256).word(3).get(), 0x04cc_8507_b208_41d4);
        let mut h = Fnv1a64::new();
        h.write_usize(1);
        assert_eq!(h.finish(), bytes(&1u64.to_le_bytes()));
    }
}
