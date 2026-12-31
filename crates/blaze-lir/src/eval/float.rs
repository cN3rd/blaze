//! Rust's IEEE 754 arithmetic, shared by folding, execution and constant evaluation.

use crate::arith::{FloatBinary, FloatOp, FloatUnary, float_op, mask as low, sext};
use crate::{FloatCond, Op, Ty};
use core::cmp::Ordering;
use rustc_apfloat::{
    Float, FloatConvert, Round, Status,
    ieee::{Double, Half, Quad, Single},
};

/// An IEEE binary interchange format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    exp: u32,
    frac: u32,
}

macro_rules! formats {
    ($f:expr, $x:ident, $e:expr) => {
        match $f.width() {
            16 => {
                type $x = Half;
                $e
            }
            32 => {
                type $x = Single;
                $e
            }
            64 => {
                type $x = Double;
                $e
            }
            128 => {
                type $x = Quad;
                $e
            }
            _ => unreachable!(),
        }
    };
}

impl Format {
    /// The scalar float type's format.
    pub const fn of(ty: Ty) -> Option<Format> {
        if !ty.is_scalar() {
            return None;
        }
        match ty.elem().float_format() {
            Some(f) => Some(Self { exp: f.exp_bits, frac: f.frac_bits }),
            None => None,
        }
    }
    /// The format for an IEEE width (16, 32, 64 or 128).
    pub const fn from_width(width: u32) -> Option<Self> {
        match width {
            16 => Self::of(Ty::F16),
            32 => Self::of(Ty::F32),
            64 => Self::of(Ty::F64),
            128 => Self::of(Ty::F128),
            _ => None,
        }
    }
    /// The interchange width.
    pub const fn width(self) -> u32 {
        1 + self.exp + self.frac
    }
    const fn bias(self) -> i32 {
        (1 << (self.exp - 1)) - 1
    }
    /// The sign bit.
    pub const fn sign(self) -> u128 {
        1 << (self.width() - 1)
    }
    #[cfg(test)]
    const fn inf(self, negative: bool) -> u128 {
        (if negative { self.sign() } else { 0 }) | (low(self.exp) << self.frac)
    }
    /// The preferred NaN: quiet bit set, zero payload and positive sign.
    pub const fn nan(self) -> u128 {
        (low(self.exp) << self.frac) | (1 << (self.frac - 1))
    }
    /// Whether a bit pattern is NaN.
    pub fn is_nan(self, bits: u128) -> bool {
        formats!(self, F, F::from_bits(bits).is_nan())
    }
    fn out<T: Float>(self, x: T) -> u128 {
        if x.is_nan() { self.nan() } else { x.to_bits() & low(self.width()) }
    }
    fn binary(self, op: FloatBinary, a: u128, b: u128) -> u128 {
        formats!(self, F, {
            let (a, b) = (F::from_bits(a), F::from_bits(b));
            let (na, nb) = (a.is_nan(), b.is_nan());
            let x = match op {
                FloatBinary::Fadd => a.add_r(b, Round::NearestTiesToEven).value,
                FloatBinary::Fsub => a.sub_r(b, Round::NearestTiesToEven).value,
                FloatBinary::Fmul => a.mul_r(b, Round::NearestTiesToEven).value,
                FloatBinary::Fdiv => a.div_r(b, Round::NearestTiesToEven).value,
                FloatBinary::Frem => a.c_fmod(b).value,
                FloatBinary::FminNum | FloatBinary::FmaxNum => {
                    if na && nb {
                        return self.nan();
                    }
                    if na {
                        return b.to_bits();
                    }
                    if nb {
                        return a.to_bits();
                    }
                    if a.is_zero() && b.is_zero() {
                        let negative = matches!(op, FloatBinary::FminNum);
                        return if a.is_negative() == negative { a.to_bits() } else { b.to_bits() };
                    }
                    if op == FloatBinary::FminNum { a.min(b) } else { a.max(b) }
                }
                FloatBinary::Fminimum | FloatBinary::Fmaximum => {
                    if na || nb {
                        return self.nan();
                    }
                    if op == FloatBinary::Fminimum { a.minimum(b) } else { a.maximum(b) }
                }
                FloatBinary::Fcopysign => {
                    return (a.to_bits() & !self.sign()) | (b.to_bits() & self.sign());
                }
            };
            self.out(x)
        })
    }
    /// The order of two values; NaN is unordered and signed zeros compare equal.
    pub fn compare(self, a: u128, b: u128) -> Option<Ordering> {
        formats!(self, F, F::from_bits(a).partial_cmp(&F::from_bits(b)))
    }
    /// Convert between scalar float formats, rounding once.
    pub fn convert(self, to: Self, a: u128) -> u128 {
        formats!(self, F, {
            let x = F::from_bits(a);
            if x.is_nan() {
                return to.nan();
            }
            formats!(to, T, to.out(FloatConvert::<T>::convert(x, &mut false).value))
        })
    }
    /// Convert an integer's magnitude and sign to this float format.
    pub fn from_int(self, negative: bool, magnitude: u128) -> u128 {
        formats!(self, F, {
            let x = F::from_u128(magnitude).value;
            self.out(if negative { -x } else { x })
        })
    }
    /// Convert a float to an integer, saturating in Rust's `as` semantics.
    pub fn to_int(self, a: u128, bits: u32, signed: bool) -> u128 {
        if bits == 0 {
            return 0;
        }
        formats!(self, F, {
            let x = F::from_bits(a);
            if x.is_nan() {
                return 0;
            }
            if signed {
                let max = low(bits - 1);
                let min = 1u128 << (bits - 1);
                if x.is_infinite() {
                    return if x.is_negative() { min } else { max };
                }
                let n = x.abs().to_u128(bits as usize).value;
                if x.is_negative() { n.min(min).wrapping_neg() & low(bits) } else { n.min(max) }
            } else if x.is_negative() {
                0
            } else {
                x.to_u128(bits as usize).value
            }
        })
    }
    /// Add two values.
    pub fn add(self, a: u128, b: u128) -> u128 {
        self.binary(FloatBinary::Fadd, a, b)
    }
    /// Subtract two values.
    pub fn sub(self, a: u128, b: u128) -> u128 {
        self.binary(FloatBinary::Fsub, a, b)
    }
    /// Multiply two values.
    pub fn mul(self, a: u128, b: u128) -> u128 {
        self.binary(FloatBinary::Fmul, a, b)
    }
    /// Divide two values.
    pub fn div(self, a: u128, b: u128) -> u128 {
        self.binary(FloatBinary::Fdiv, a, b)
    }
    /// C remainder (`fmod`), with the dividend's sign.
    pub fn rem(self, a: u128, b: u128) -> u128 {
        self.binary(FloatBinary::Frem, a, b)
    }
    /// Parse a Rust decimal literal, stripping its optional float suffix and underscores.
    pub fn parse(self, text: &str) -> Result<u128, ()> {
        let text = text.trim();
        let text = ["f128", "f16", "f32", "f64"]
            .iter()
            .find_map(|s| text.strip_suffix(*s))
            .unwrap_or(text);
        if !text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            return Err(());
        }
        let mut point = false;
        let mut exponent = false;
        let mut exponent_digit = false;
        let mut exponent_sign = false;
        let mut digits = false;
        for &b in text.as_bytes() {
            match b {
                b'0'..=b'9' => {
                    digits = true;
                    if exponent {
                        exponent_digit = true;
                    }
                }
                b'_' => {}
                b'.' if !point && !exponent => point = true,
                b'e' | b'E' if !exponent => {
                    exponent = true;
                }
                b'+' | b'-' if exponent && !exponent_digit && !exponent_sign => {
                    exponent_sign = true
                }
                _ => return Err(()),
            }
        }
        if !digits || exponent && !exponent_digit {
            return Err(());
        }
        let text = text.replace('_', "");
        formats!(
            self,
            F,
            F::from_str_r(&text, Round::NearestTiesToEven)
                .map(|r| self.out(r.value))
                .map_err(|_| ())
        )
    }
}

/// A scalar float binary operation.
pub(crate) fn float_bin(op: Op, ty: Ty, a: u128, b: u128) -> Result<u128, &'static str> {
    let f = Format::of(ty)
        .ok_or("a two-operand float operation on a type that is not a scalar float")?;
    let Some(FloatOp::Binary(binary)) = float_op(op) else {
        return Err("this operation as a two-operand float operation");
    };
    Ok(f.binary(binary, a & low(f.width()), b & low(f.width())))
}

/// Float comparison; unordered conditions are true for NaNs.
pub(crate) fn float_cmp(cond: FloatCond, ty: Ty, a: u128, b: u128) -> Result<bool, &'static str> {
    let f = Format::of(ty).ok_or("an `fcmp` of a type that is not a scalar float")?;
    let ord = f.compare(a & low(f.width()), b & low(f.width()));
    Ok(match cond {
        FloatCond::False => false,
        FloatCond::True => true,
        FloatCond::Ord => ord.is_some(),
        FloatCond::Uno => ord.is_none(),
        FloatCond::Oeq => ord == Some(Ordering::Equal),
        FloatCond::Ueq => ord.is_none_or(|x| x == Ordering::Equal),
        FloatCond::Ogt => ord == Some(Ordering::Greater),
        FloatCond::Ugt => ord.is_none_or(|x| x == Ordering::Greater),
        FloatCond::Oge => ord.is_some_and(|x| x != Ordering::Less),
        FloatCond::Uge => ord.is_none_or(|x| x != Ordering::Less),
        FloatCond::Olt => ord == Some(Ordering::Less),
        FloatCond::Ult => ord.is_none_or(|x| x == Ordering::Less),
        FloatCond::Ole => ord.is_some_and(|x| x != Ordering::Greater),
        FloatCond::Ule => ord.is_none_or(|x| x != Ordering::Greater),
        FloatCond::One => ord.is_some_and(|x| x != Ordering::Equal),
        FloatCond::Une => ord.is_none_or(|x| x != Ordering::Equal),
    })
}

/// A float extension or truncation.
pub(crate) fn float_convert(op: Op, from: Ty, to: Ty, a: u128) -> Result<u128, &'static str> {
    if !matches!(op, Op::Fpext | Op::Fptrunc) {
        return Err("expected a float extension or truncation");
    }
    let (Some(source), Some(target)) = (Format::of(from), Format::of(to)) else {
        return Err("a float conversion from or to a type that is not a scalar float");
    };
    if (op == Op::Fpext && source.width() >= target.width())
        || (op == Op::Fptrunc && source.width() <= target.width())
    {
        return Err("a float conversion whose width change disagrees with its operation");
    }
    Ok(source.convert(target, a & low(source.width())))
}

/// FMA, with an optional fused operation only when both answers agree.
pub(crate) fn float_ternary(
    op: Op,
    ty: Ty,
    a: u128,
    b: u128,
    c: u128,
) -> Result<u128, &'static str> {
    if !matches!(op, Op::Fma | Op::Fmuladd) {
        return Err("expected a fused or optionally fused multiply-add");
    }
    let f = Format::of(ty).ok_or("a multiply-add on a type that is not a scalar float")?;
    let result = formats!(f, F, {
        let (a, b, c) = (F::from_bits(a), F::from_bits(b), F::from_bits(c));
        let result = a.mul_add(b, c).value;
        f.out(result)
    });
    if op == Op::Fmuladd && result != f.add(f.mul(a, b), c) {
        return Err("an `fmuladd` whose fused and unfused results differ: LIR leaves which open");
    }
    Ok(result)
}

/// Float-to-integer saturation and whether the original value was in range.
pub(crate) fn float_to_int(
    op: Op,
    from: Ty,
    bits: u128,
    width: u32,
) -> Result<(u128, bool), &'static str> {
    if !matches!(op, Op::FptoUi | Op::FptoSi) || !(1..=128).contains(&width) {
        return Err("invalid float-to-integer conversion");
    }
    let f = Format::of(from).ok_or("expected scalar float")?;
    let signed = op == Op::FptoSi;
    let value = f.to_int(bits, width, signed);
    // The `in_range` promise is about the truncated integer, not the fractional value.
    let valid = formats!(f, F, {
        let x = F::from_bits(bits);
        if x.is_nan() || x.is_infinite() {
            false
        } else if x.is_zero() {
            true
        } else {
            let x = x.round_to_integral(Round::TowardZero).value;
            if signed {
                let bound = if x.is_negative() { 1u128 << (width - 1) } else { low(width - 1) };
                let result = x.abs().to_u128(128);
                !result.status.contains(Status::INVALID_OP) && result.value <= bound
            } else if x.is_negative() {
                x.is_zero()
            } else {
                let result = x.to_u128(128);
                !result.status.contains(Status::INVALID_OP) && result.value <= low(width)
            }
        }
    });
    Ok((value, valid))
}

/// Integer-to-float conversion.
pub(crate) fn int_to_float(op: Op, bits: u128, width: u32, to: Ty) -> Result<u128, &'static str> {
    if !matches!(op, Op::UitoFp | Op::SitoFp) || !(1..=128).contains(&width) {
        return Err("invalid integer-to-float conversion");
    }
    let f = Format::of(to).ok_or("expected scalar float")?;
    let (negative, magnitude) = if op == Op::SitoFp {
        let value = sext(bits, width);
        (value < 0, value.unsigned_abs())
    } else {
        (false, bits & low(width))
    };
    Ok(f.from_int(negative, magnitude))
}

/// APFloat has no square-root operation; this digit-by-digit implementation keeps the
/// remainder exact and delegates the single rounding to APFloat.
fn sqrt(f: Format, bits: u128) -> u128 {
    let (invalid, special) = formats!(f, F, {
        let x = F::from_bits(bits);
        (x.is_nan() || x.is_negative() && !x.is_zero(), x.is_zero() || x.is_infinite())
    });
    if invalid {
        return f.nan();
    }
    if special {
        return bits;
    }
    let frac = f.frac;
    let biased = ((bits >> frac) & low(f.exp)) as i32;
    let (mut m, mut e) = if biased == 0 {
        (bits & low(frac), 1 - f.bias() - frac as i32)
    } else {
        ((bits & low(frac)) | (1 << frac), biased - f.bias() - frac as i32)
    };
    m <<= e & 1;
    e >>= 1;
    let pairs = (128 - m.leading_zeros()).div_ceil(2);
    let digits = frac + 3;
    let (mut root, mut rem) = (0u128, 0u128);
    for i in 0..digits {
        rem <<= 2;
        if i < pairs {
            rem |= (m >> (2 * (pairs - 1 - i))) & 3;
        }
        let trial = (root << 2) | 1;
        root <<= 1;
        if rem >= trial {
            rem -= trial;
            root |= 1;
        }
    }
    let n = 128 - root.leading_zeros();
    let discard = n.saturating_sub(frac + 1);
    let sticky = rem != 0 || (discard != 0 && root & low(discard - 1) != 0);
    let round = discard != 0 && root & (1 << (discard - 1)) != 0;
    root >>= discard;
    if round && (sticky || root & 1 != 0) {
        root += 1;
    }
    if root >> (frac + 1) != 0 {
        root >>= 1;
        e += 1;
    }
    let exponent = e - (digits as i32 - pairs as i32) + discard as i32;
    // The root is at most precision bits; scaling by a power of two is exact.
    formats!(f, F, {
        let power = if exponent < 1 - f.bias() {
            1u128 << (exponent - (1 - f.bias() - frac as i32))
        } else {
            ((f.bias() + exponent) as u128) << frac
        };
        let x = F::from_u128(root).value.mul_r(F::from_bits(power), Round::NearestTiesToEven).value;
        f.out(x)
    })
}

/// Scalar float unary operation.
pub(crate) fn float_unary(op: Op, ty: Ty, a: u128) -> Result<u128, &'static str> {
    let f = Format::of(ty).ok_or("expected scalar float")?;
    let Some(FloatOp::Unary(kind)) = float_op(op) else {
        return Err("expected a unary float operation");
    };
    let a = a & low(f.width());
    if kind == FloatUnary::Fneg {
        return Ok(a ^ f.sign());
    }
    if kind == FloatUnary::Fabs {
        return Ok(a & !f.sign());
    }
    if kind == FloatUnary::Sqrt {
        return Ok(sqrt(f, a));
    }
    let round = match kind {
        FloatUnary::Floor => Round::TowardNegative,
        FloatUnary::Ceil => Round::TowardPositive,
        FloatUnary::Nearest => Round::NearestTiesToEven,
        FloatUnary::Fround => Round::NearestTiesToAway,
        FloatUnary::Ftrunc => Round::TowardZero,
        _ => unreachable!(),
    };
    Ok(formats!(f, F, f.out(F::from_bits(a).round_to_integral(round).value)))
}

#[test]
fn conversion_requires_a_strict_width_change_in_the_requested_direction() {
    assert!(float_convert(Op::Fpext, Ty::F64, Ty::F32, 0).is_err());
    assert!(float_convert(Op::Fptrunc, Ty::F16, Ty::F128, 0).is_err());
    for op in [Op::Fpext, Op::Fptrunc] {
        assert!(float_convert(op, Ty::F32, Ty::F32, 0).is_err());
    }
}

#[test]
fn fused_rounds_once_in_every_format() {
    for ty in [Ty::F16, Ty::F32, Ty::F64, Ty::F128] {
        let f = Format::of(ty).unwrap();
        let one = u128::from(f.bias().unsigned_abs()) << f.frac;
        let half = one - (1 << f.frac);
        let two = one + (1 << f.frac);
        let sign = f.sign();
        let max = f.inf(false) - 1;
        let fma = |a, b, c| float_ternary(Op::Fma, ty, a, b, c);
        let residual = if ty == Ty::F16 { 16 } else { one - (u128::from(2 * f.frac) << f.frac) };
        assert_eq!(fma(one + 1, one - 2, sign | one), Ok(sign | residual));
        assert!(float_ternary(Op::Fmuladd, ty, one + 1, one - 2, sign | one).is_err());
        assert_eq!(float_ternary(Op::Fmuladd, ty, one, one, one), Ok(two));
        assert_eq!(fma(max, two, sign | max), Ok(max));
        assert_eq!(fma(max, two, f.inf(true)), Ok(f.inf(true)));
        assert_eq!(fma(1, half, 1), Ok(2));
        assert_eq!(fma(1, half - 1, 1), Ok(1));
        let three_halves = one + (1 << (f.frac - 1));
        assert_eq!(fma(three_halves, one + 1, sign | 1), Ok(three_halves + 1));
        assert_eq!(fma(three_halves, one + 3, 1), Ok(three_halves + 5));
        assert_eq!(fma(1, 1, sign | one), Ok(sign | one));
        assert_eq!(fma(one, one, sign | one), Ok(0));
        assert_eq!(fma(sign, one, sign), Ok(sign));
        assert_eq!(fma(f.inf(false), 0, one), Ok(f.nan()));
        assert_eq!(fma(one, one, f.inf(false) | 1), Ok(f.nan()));
    }
}
