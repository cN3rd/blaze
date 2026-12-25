//! Git's object id: the SHA-1 of an object's kind, length and bytes. A name, never a proof
//! (computed with the `sha1` crate).

use core::fmt;

/// An object id.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Oid(pub [u8; 20]);

impl Oid {
    /// Forty lower- or upper-case hex digits.
    pub fn parse_hex(hex: &[u8]) -> Option<Oid> {
        (hex.len() == 40).then(|| const_hex::decode_to_array(hex).ok()).flatten().map(Oid)
    }

    /// Its forty lower-case hex digits.
    pub fn hex(&self) -> [u8; 40] {
        let mut digits = [0u8; 40];
        const_hex::encode_to_slice(self.0, &mut digits).expect("20 bytes take 40 hex digits");
        digits
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&const_hex::display(&self.0), f)
    }
}

#[cfg(test)]
#[test]
fn git_oid_hex_requires_exact_digits_without_a_prefix() {
    let mut digits = [b'a'; 40];
    digits[0] = b'A';
    assert_eq!(Oid::parse_hex(&digits), Some(Oid([0xaa; 20])));
    let mut prefixed = [b'a'; 42];
    prefixed[..2].copy_from_slice(b"0x");
    assert_eq!(Oid::parse_hex(&prefixed), None);
    assert_eq!(Oid::parse_hex(&digits[..39]), None);
}

impl fmt::Debug for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Oid({self})")
    }
}
