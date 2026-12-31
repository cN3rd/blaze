//! Target layout facts shared by type-system clients.

use crate::{IntTy, UintTy};

/// Width of a thin pointer on the compilation target.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PtrBytes {
    B4 = 4,
    B8 = 8,
}

impl PtrBytes {
    pub const fn from_bytes(bytes: u8) -> Option<Self> {
        Self::from_u64(bytes as u64)
    }

    /// Decode the full width before any narrowing of layout metadata.
    pub const fn from_u64(bytes: u64) -> Option<Self> {
        match bytes {
            4 => Some(Self::B4),
            8 => Some(Self::B8),
            _ => None,
        }
    }

    pub const fn bytes(self) -> u32 {
        match self {
            Self::B4 => 4,
            Self::B8 => 8,
        }
    }

    pub const fn bytes_u64(self) -> u64 {
        self.bytes() as u64
    }

    pub const fn bits(self) -> u32 {
        match self {
            Self::B4 => u32::BITS,
            Self::B8 => u64::BITS,
        }
    }

    /// Supported targets align thin pointers to their width in bytes.
    pub const fn align(self) -> u32 {
        self.bytes()
    }
}

/// Layout inputs selected explicitly by the caller for the compilation target.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct TargetLayout {
    pub ptr_bytes: PtrBytes,
}

impl TargetLayout {
    pub const fn new(ptr_bytes: PtrBytes) -> Self {
        Self { ptr_bytes }
    }

    pub const fn ptr_bits(self) -> u32 {
        self.ptr_bytes.bits()
    }

    pub const fn uint_ty_bits(self, ty: UintTy) -> u32 {
        match ty {
            UintTy::Usize => self.ptr_bits(),
            UintTy::U8 => u8::BITS,
            UintTy::U16 => u16::BITS,
            UintTy::U32 => u32::BITS,
            UintTy::U64 => u64::BITS,
            UintTy::U128 => u128::BITS,
        }
    }

    pub const fn uint_ty_max(self, ty: UintTy) -> u128 {
        unsigned_max(self.uint_ty_bits(ty))
    }

    pub const fn domain_fits_uint(self, min: i128, max: i128, ty: UintTy) -> bool {
        self.can_losslessly_widen_int(min, max, false, self.uint_ty_bits(ty))
    }

    /// Test an inclusive source domain against a resolved destination width.
    /// Inverted domains and widths outside 1..=128 are invalid.
    pub const fn can_losslessly_widen_int(
        self,
        from_min: i128,
        from_max: i128,
        to_signed: bool,
        to_bits: u32,
    ) -> bool {
        if from_min > from_max || to_bits == 0 || to_bits > u128::BITS {
            return false;
        }
        if to_signed {
            let (lo, hi) = signed_bounds(to_bits);
            lo <= from_min && from_max <= hi
        } else {
            from_min >= 0 && from_max.unsigned_abs() <= unsigned_max(to_bits)
        }
    }
}

// Callers supply 1..=128. Shifting the extrema right also covers 128 bits
// without constructing 2^128 or negating i128::MIN.
const fn signed_bounds(bits: u32) -> (i128, i128) {
    let shift = i128::BITS - bits;
    (i128::MIN >> shift, i128::MAX >> shift)
}

const fn unsigned_max(bits: u32) -> u128 {
    u128::MAX >> (u128::BITS - bits)
}

#[cfg(test)]
mod tests {
    use super::{PtrBytes, TargetLayout};
    use crate::{IntTy, UintTy};

    #[test]
    fn target_pointer_width_is_explicit() {
        assert_eq!(core::mem::size_of::<TargetLayout>(), 1);
        for (width, bytes, bits) in [(PtrBytes::B4, 4, 32), (PtrBytes::B8, 8, 64)] {
            let target = TargetLayout::new(width);
            assert_eq!(PtrBytes::from_bytes(bytes), Some(target.ptr_bytes));
            assert_eq!(PtrBytes::from_u64(u64::from(bytes)), Some(width));
            assert_eq!(width.bytes_u64(), u64::from(bytes));
            assert_eq!(target.ptr_bits(), bits);
            assert_eq!(target.ptr_bytes.bytes(), u32::from(bytes));
            assert_eq!(target.ptr_bytes.align(), u32::from(bytes));
            assert_eq!(target.ptr_bytes.bits(), bits);
        }
        for bytes in [0, 1, 2, 3, 5, 16, 32, 64, u8::MAX] {
            assert_eq!(PtrBytes::from_bytes(bytes), None);
        }
        for bytes in [260, 264, u64::MAX] {
            assert_eq!(PtrBytes::from_u64(bytes), None);
        }
    }

    #[test]
    fn refined_domains_widen_using_target_pointer_width() {
        let u32_max = i128::from(u32::MAX);
        let u64_max = i128::from(u64::MAX);
        for width in [PtrBytes::B4, PtrBytes::B8] {
            let target = TargetLayout::new(width);
            let wide = width == PtrBytes::B8;
            assert_eq!(target.uint_ty_bits(UintTy::Usize), width.bits());
            assert!(target.domain_fits_uint(0, u32_max, UintTy::U32));
            assert!(target.domain_fits_uint(0, u32_max, UintTy::Usize));
            assert_eq!(target.domain_fits_uint(0, u64_max, UintTy::Usize), wide);
            assert!(!target.domain_fits_uint(-1, u32_max, UintTy::U32));
        }
    }

    #[test]
    fn integer_bounds_include_both_endpoints() {
        let target = TargetLayout::new(PtrBytes::B4);
        for (ty, hi) in [
            (UintTy::U8, u128::from(u8::MAX)),
            (UintTy::U16, u128::from(u16::MAX)),
            (UintTy::U32, u128::from(u32::MAX)),
            (UintTy::U64, u128::from(u64::MAX)),
        ] {
            assert_eq!(target.uint_ty_max(ty), hi);
            assert!(target.domain_fits_uint(0, hi as i128, ty));
            assert!(!target.domain_fits_uint(0, (hi + 1) as i128, ty));
        }
        assert!(target.domain_fits_uint(0, i128::MAX, UintTy::U128));
    }

    #[test]
    fn widening_validates_width_and_domain_before_shifting() {
        let target = TargetLayout::new(PtrBytes::B8);
        for signed in [false, true] {
            for bits in [0, 129, u32::MAX] {
                assert!(!target.can_losslessly_widen_int(0, 0, signed, bits));
            }
            assert!(!target.can_losslessly_widen_int(1, 0, signed, 128));
        }
        assert!(target.can_losslessly_widen_int(-1, 0, true, 1));
        assert!(!target.can_losslessly_widen_int(0, 1, true, 1));
        assert!(target.can_losslessly_widen_int(0, 1, false, 1));
        assert!(!target.can_losslessly_widen_int(0, 2, false, 1));
    }
}
