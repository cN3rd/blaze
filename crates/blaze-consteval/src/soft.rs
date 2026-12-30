//! Constant evaluation's float type adapter; arithmetic lives in `blaze_lir::soft_float`.

use core::cmp::Ordering;
use blaze_typeck::FloatTy;
use blaze_lir::soft_float;
use crate::{error::Refusal, lit::LitError};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Format(soft_float::Format);

impl Format {
    pub(crate) const fn of(f: FloatTy) -> Self {
        let ty = match f {
            FloatTy::F16 => blaze_lir::Ty::F16, FloatTy::F32 => blaze_lir::Ty::F32,
            FloatTy::F64 => blaze_lir::Ty::F64, FloatTy::F128 => blaze_lir::Ty::F128,
        };
        match soft_float::Format::of(ty) { Some(f) => Self(f), None => panic!("float type"), }
    }
    pub(crate) const fn width(self) -> u32 { self.0.width() }
    pub(crate) const fn sign(self) -> u128 { self.0.sign() }
    pub(crate) const fn nan(self) -> u128 { self.0.nan() }
    pub(crate) fn add(self, a: u128, b: u128) -> u128 { self.0.add(a, b) }
    pub(crate) fn sub(self, a: u128, b: u128) -> u128 { self.0.sub(a, b) }
    pub(crate) fn mul(self, a: u128, b: u128) -> u128 { self.0.mul(a, b) }
    pub(crate) fn div(self, a: u128, b: u128) -> u128 { self.0.div(a, b) }
    pub(crate) fn rem(self, a: u128, b: u128) -> u128 { self.0.rem(a, b) }
    pub(crate) fn compare(self, a: u128, b: u128) -> Option<Ordering> { self.0.compare(a, b) }
    pub(crate) fn convert(self, to: Self, a: u128) -> u128 { self.0.convert(to.0, a) }
    pub(crate) fn from_int(self, negative: bool, magnitude: u128) -> u128 { self.0.from_int(negative, magnitude) }
    pub(crate) fn to_int(self, a: u128, bits: u32, signed: bool) -> u128 { self.0.to_int(a, bits, signed) }
    pub(crate) fn parse(self, text: &str) -> Result<u128, Refusal> {
        self.0.parse(text).map_err(|_| Refusal::Literal(LitError::NotThatKind))
    }
}

#[cfg(test)]
mod tests {
    use core::cmp::Ordering;
    use blaze_typeck::FloatTy;
    use super::Format;
    const H: Format = Format::of(FloatTy::F16);
    const Q: Format = Format::of(FloatTy::F128);
    const D: Format = Format::of(FloatTy::F64);

    fn parse(f: Format, text: &str) -> u128 {
        f.parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
    }

    #[test]
    fn core_literals_are_their_bit_patterns() {
        assert_eq!(parse(Q, "1.18973149535723176508575932662800702e+4932_f128"), 0x7ffe_ffff_ffff_ffff_ffff_ffff_ffff_ffff);
        assert_eq!(parse(Q, "3.36210314311209350626267781732175260e-4932_f128"), 1 << 112);
        assert_eq!(parse(Q, "1.92592994438723585305597794258492732e-34_f128"), 0x3f8f << 112);
        assert_eq!(parse(Q, "0.1f128"), 0x3ffb_9999_9999_9999_9999_9999_9999_999a);
        assert_eq!(parse(Q, "1.0_f128"), 0x3fff << 112);
        assert_eq!(parse(Q, "0.0_f128"), 0);
        assert_eq!(parse(H, "6.5504e+4_f16"), 0x7bff);
        assert_eq!(parse(H, "9.7656e-4_f16"), 0x1400);
        assert_eq!(parse(H, "6.1035e-5_f16"), 0x0400);
        assert_eq!(parse(H, "65520"), 0x7c00, "a tie with an odd significand rounds up, past MAX: infinity");
        assert_eq!(parse(H, "3.14159265358979323846264338327950288_f16"), 0x4248);
        assert_eq!(parse(D, "0.1"), u128::from(0.1f64.to_bits()));
        assert!(Q.parse(".5").is_err());
        assert!(Q.parse("1e").is_err());
    }

    #[test]
    fn arithmetic_of_the_core_constants() {
        let (zero, one, half) = (0u128, 0x3fff << 112, 0x3ffe << 112);
        let max = 0x7ffe_ffff_ffff_ffff_ffff_ffff_ffff_ffffu128;
        assert_eq!(Q.div(zero, zero), 0x7fff_8 << 108);
        assert_eq!(Q.div(one, zero), 0x7fff << 112);
        assert_eq!(Q.div(one ^ Q.sign(), zero), 0xffff << 112);
        assert_eq!(H.div(0, 0), 0x7e00);
        assert_eq!(H.div(0x3c00, 0), 0x7c00);
        assert_eq!(Q.mul(max, half), 0x7ffd_ffff_ffff_ffff_ffff_ffff_ffff_ffff);
        assert_eq!(Q.add(max, max), 0x7fff << 112, "MAX + MAX overflows to infinity");
        let (x15, x025) = (parse(Q, "1.5"), parse(Q, "0.25"));
        assert_eq!(Q.add(x15, x025), 0x3fffc << 108);
        assert_eq!(Q.sub(parse(Q, "1.75"), x15), 0x3ffd << 112);
        assert_eq!(Q.div(parse(Q, "3"), parse(Q, "4")), 0x3ffe8 << 108);
        assert_eq!(Q.sub(one, one), 0, "an exact zero of opposite signs is +0");
        assert_eq!(Q.compare(max, max ^ Q.sign()), Some(Ordering::Greater));
        assert_eq!(Q.compare(0, Q.sign()), Some(Ordering::Equal), "-0 == +0");
        assert_eq!(Q.compare(Q.nan(), one), None);
    }

    #[test]
    fn casts_of_f16_and_f128() {
        assert_eq!(Q.to_int(parse(Q, "3.9"), 8, false), 3);
        assert_eq!(Q.to_int(parse(Q, "1.0") ^ Q.sign(), 8, false), 0);
        assert_eq!(Q.to_int(0x7ffe_ffff_ffff_ffff_ffff_ffff_ffff_ffff, 32, true), 0x7fff_ffff);
        assert_eq!(Q.to_int(0xffff << 112, 8, true), 0x80);
        assert_eq!(Q.to_int(Q.nan(), 32, true), 0);
        assert_eq!(H.from_int(false, 65504), 0x7bff);
        assert_eq!(H.from_int(false, 65535), 0x7c00);
        assert_eq!(Q.from_int(true, 1), (0x3fff << 112) | Q.sign());
        assert_eq!(Q.convert(D, parse(Q, "0.1")), u128::from(0.1f64.to_bits()));
        assert_eq!(H.convert(Q, 0x3c00), 0x3fff << 112);
    }

    #[test]
    fn binary64_agrees_with_the_host() {
        let xs = [0.0f64, -0.0, 0.1, 0.2, 0.3, 1.0, -1.5, 3.0, 1e300, -1e300, 2.2250738585072014e-308, 5e-324, 1.0000000000000002, f64::MAX, f64::INFINITY, 7.0 / 3.0];
        for &x in &xs {
            for &y in &xs {
                let (a, b) = (u128::from(x.to_bits()), u128::from(y.to_bits()));
                let same = |got: u128, want: f64, op: &str| {
                    if want.is_nan() {
                        assert!(u64::try_from(got).is_ok_and(|bits| f64::from_bits(bits).is_nan()), "{x:e} {op} {y:e}: NaN wanted");
                    } else {
                        assert_eq!(got, u128::from(want.to_bits()), "{x:e} {op} {y:e}");
                    }
                };
                same(D.add(a, b), x + y, "+");
                same(D.sub(a, b), x - y, "-");
                same(D.mul(a, b), x * y, "*");
                same(D.div(a, b), x / y, "/");
                same(D.rem(a, b), x % y, "%");
                assert_eq!(D.compare(a, b), x.partial_cmp(&y), "{x:e} cmp {y:e}");
            }
        }
    }
}
