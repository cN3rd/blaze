//! Function-type policy and capability classes (`blaze-ty::policy`).
//!
//! Promotes Blaze's positive effect lists (`/ {panic, block, diverge}`,
//! `docs/plan/design/effects.md`) from item-only attributes into the function type system so
//! `fn()` pointers, closures, and `dyn Fn` trait objects carry exact effect sets and support
//! higher-order effect polymorphism without degrading to "may do anything".
//!
//! - [`EffectSet`]: seven intrinsic effects and three legacy capability bits
//!   packed into bits `11..21` of [`crate::FnHeader`] with zero size or ABI overhead
//!   (`FnHeader::RUST` stays `0`). `state` is the fifth word (docs/plan/design/effect-check.md):
//!   the function reads or writes mutable state it was not handed exclusively, decided on the body
//!   by one primitive (a shared pointer made mutable: what `UnsafeCell::get` is), a mutable or
//!   interior-mutable `static`, a thread-local, or a pointer made from an integer. A memo's
//!   compute must not have it. `suspend` is the sixth (D234): the function may suspend to a
//!   lexical effect handler / sans-IO driver. `device` (bit 6) marks GPU device execution, which
//!   forbids host `alloc`/`block`/`suspend`. `convergent` (bit 7) marks operations requiring
//!   uniform control flow at call sites (barriers, subgroup ops, fragment derivatives, implicit-LOD
//!   texture sampling) and propagates up the call graph.
//! - **Effect subtyping**: `e1 ⊆ e2` lets a pure `fn() / {}` coerce to `fn() / {suspend}`
//!   and rejects a suspending callback where `/ {}` is required.

use core::fmt;

use crate::tys::FnHeader;

/// 10-bit exact effect set for Blaze functions, fn pointers, and `dyn Fn` trait objects.
///
/// The packed representation retains legacy capability bits 1, 8 and 9. New signatures
/// declare capabilities via `using` and only carry intrinsic effects in the `/` row.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct EffectSet(u16);

const _: () = assert!(core::mem::size_of::<EffectSet>() <= 2);

/// How many effect words there are: the bits of an [`EffectSet`], in [`EffectSet::WORDS`] order.
pub const EFFECT_BITS: usize = 10;

impl EffectSet {
    /// Empty row (`/ {}`). Capability requirements are tracked separately.
    pub const PURE: EffectSet = EffectSet(0);
    /// May panic or abort (`panic`).
    pub const PANIC: EffectSet = EffectSet(1 << 0);
    /// Legacy compatibility bit for allocator access, superseded by `using alloc`.
    pub const ALLOC: EffectSet = EffectSet(1 << 1);
    /// May block the current thread (`block`).
    pub const BLOCK: EffectSet = EffectSet(1 << 2);
    /// May not return: unbounded loop or recursion (`diverge`).
    pub const DIVERGE: EffectSet = EffectSet(1 << 3);
    /// May read or write mutable state it was not handed exclusively (`state`): memory behind a
    /// shared reference made mutable (`Cell`, `RefCell`, atomics, locks: every one is
    /// `UnsafeCell`), a `static mut` or interior-mutable `static`, a thread-local, or memory at
    /// an address made from an integer. Writing through a `&mut` parameter, or through memory
    /// the function owns, is not it: the signature says so.
    pub const STATE: EffectSet = EffectSet(1 << 4);
    /// May suspend to a lexical algebraic effect handler / sans-IO driver (`suspend`).
    pub const SUSPEND: EffectSet = EffectSet(1 << 5);
    /// Executes on a GPU device (`device`): forbids host `alloc`, `block`, `suspend`, `fs`, `net`,
    /// host thread-locals/`static mut`, and unwinding.
    pub const DEVICE: EffectSet = EffectSet(1 << 6);
    /// Requires uniform control flow at every call site (`convergent`): workgroup barriers,
    /// subgroup ops, fragment derivatives, implicit-LOD texture sampling. Propagates up the call
    /// graph (`callee ⊆ caller`).
    pub const CONVERGENT: EffectSet = EffectSet(1 << 7);
    /// Legacy compatibility bit for filesystem access, superseded by `using fs`.
    pub const FS: EffectSet = EffectSet(1 << 8);
    /// Legacy compatibility bit for network access, superseded by `using net`.
    pub const NET: EffectSet = EffectSet(1 << 9);
    /// Unmarked host Rust `fn()` default: every host effect (`panic | alloc | block | diverge |
    /// state | suspend | fs | net`), excluding `device` and `convergent` so unmarked host code
    /// cannot accidentally claim GPU device execution or require convergent call sites.
    pub const HOST_ALL: EffectSet = EffectSet(0b11_0011_1111);
    /// All 10 effect bits (`0x03ff`), spanning both host effects ([`Self::HOST_ALL`]) and GPU
    /// device effects (`DEVICE | CONVERGENT`).
    ///
    /// Strictly for bitmask-domain invariants and property tests covering every bit of the packed
    /// 10-bit set. Host semantics must always use [`Self::HOST_ALL`] so `DEVICE | CONVERGENT` is
    /// never silently injected into host code.
    pub const ALL_HOST_AND_DEVICE: EffectSet = EffectSet(0x03ff);
    /// Each packed word with its bit in legacy bit order.
    pub const WORDS: [(&'static str, EffectSet); EFFECT_BITS] = [
        ("panic", Self::PANIC),
        ("alloc", Self::ALLOC),
        ("block", Self::BLOCK),
        ("diverge", Self::DIVERGE),
        ("state", Self::STATE),
        ("suspend", Self::SUSPEND),
        ("device", Self::DEVICE),
        ("convergent", Self::CONVERGENT),
        ("fs", Self::FS),
        ("net", Self::NET),
    ];

    /// Constructs an [`EffectSet`] from its 10 bits.
    #[inline]
    pub const fn from_bits(bits: u16) -> EffectSet {
        EffectSet(bits & Self::ALL_HOST_AND_DEVICE.0)
    }

    /// Raw 10-bit mask (`0..=1023`).
    #[inline]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// The one-word set of bit `index` (`0..EFFECT_BITS`, [`Self::WORDS`] order); `None` past it.
    #[inline]
    pub const fn bit(index: usize) -> Option<EffectSet> {
        if index < EFFECT_BITS { Some(Self::WORDS[index].1) } else { None }
    }

    /// The lowest word of this set, as its [`Self::WORDS`] index; `None` for the empty set.
    #[inline]
    pub const fn first(self) -> Option<usize> {
        if self.0 == 0 { None } else { Some(self.0.trailing_zeros() as usize) }
    }

    /// Parses one Blaze effect keyword (`"panic"`, `"alloc"`, `"block"`, `"diverge"`, `"state"`,
    /// `"suspend"`, `"device"`, `"convergent"`, `"fs"`, `"net"`).
    pub fn from_word(word: &str) -> Option<EffectSet> {
        Self::WORDS.iter().find(|(w, _)| *w == word).map(|(_, set)| *set)
    }

    /// Returns `true` iff this set has no effects (`/ {}`).
    #[inline]
    pub const fn is_pure(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` iff every bit of `flag` is present in `self`.
    #[inline]
    pub const fn contains(self, flag: EffectSet) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Set union (`self ∪ other`).
    #[inline]
    pub const fn union(self, other: EffectSet) -> EffectSet {
        EffectSet(self.0 | other.0)
    }

    /// Set intersection (`self ∩ other`).
    #[inline]
    pub const fn intersection(self, other: EffectSet) -> EffectSet {
        EffectSet(self.0 & other.0)
    }

    /// Set difference (`self \ other`): bits in `self` not in `other`.
    #[inline]
    pub const fn difference(self, other: EffectSet) -> EffectSet {
        EffectSet(self.0 & !other.0)
    }

    /// Effect subtyping (`self ⊆ allowed`): a function with `self` may be called or coerced where
    /// `allowed` is permitted.
    #[inline]
    pub const fn is_subset_of(self, allowed: EffectSet) -> bool {
        (self.0 & !allowed.0) == 0
    }

    fn emit_words(self, mut emit: impl FnMut(&str)) {
        let mut first = true;
        for (word, one) in Self::WORDS {
            if self.contains(one) {
                if !first {
                    emit(", ");
                }
                emit(word);
                first = false;
            }
        }
    }

    /// Emit a canonical slash row in [`Self::WORDS`] order without allocating.
    pub fn emit_canonical(self, mut emit: impl FnMut(&str)) {
        emit("/ {");
        self.emit_words(&mut emit);
        emit("}");
    }

    /// Write a canonical slash row, including `/ {}` for the empty set.
    pub fn write_canonical(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("/ {")?;
        let mut result = Ok(());
        self.emit_words(|s| result = result.and_then(|()| f.write_str(s)));
        result?;
        f.write_str("}")
    }
}

impl fmt::Display for EffectSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_canonical(f)
    }
}

/// Capture mode on the callable itself, encoded in the same order as ZIR.
/// An outer reference such as `&fn` leaves this mode unchanged.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum CallableCapture {
    None = 0,
    Ref = 1,
    RefMut = 2,
    Move = 3,
}

impl CallableCapture {
    /// A shared borrow can use an exclusive borrow's permission. Ownership
    /// is separate, and a captureless function needs no environment at all.
    pub const fn compatible_with(self, expected: Self) -> bool {
        match self {
            Self::None => true,
            Self::Ref => matches!(expected, Self::Ref | Self::RefMut),
            Self::RefMut => matches!(expected, Self::RefMut),
            Self::Move => matches!(expected, Self::Move),
        }
    }
}

/// Errors produced by exact effect checking and function-pointer / `dyn Fn` effect subtyping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EffectError {
    /// Coercing a `fn(...)` pointer or `dyn Fn` would drop required effect guarantees.
    FnPtrEffectMismatch { expected: EffectSet, found: EffectSet },
    /// Function pointer ABI, safety, or C-variadic flag disagrees.
    FnHeaderIncompatible,
}

impl fmt::Display for EffectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            EffectError::FnPtrEffectMismatch { expected, found } => {
                write!(
                    f,
                    "function type effect mismatch: expected subset of '{expected}', found '{found}'"
                )
            }
            EffectError::FnHeaderIncompatible => {
                write!(f, "incompatible function pointer header (ABI, safety, or variadics)")
            }
        }
    }
}

/// Checks whether a function pointer with header `src` can coerce to a function pointer with header
/// `dst`: ABI/variadics/bound_vars must match, safe may coerce to unsafe, and `src`'s effects must
/// be a subset of `dst`'s allowed effects (`fn() / {} <: fn() / {block}`).
pub const fn fn_ptr_coerces(src: FnHeader, dst: FnHeader) -> Result<(), EffectError> {
    if src.abi() != dst.abi()
        || src.c_variadic() != dst.c_variadic()
        || src.bound_vars() != dst.bound_vars()
        || (src.is_unsafe() && !dst.is_unsafe())
    {
        return Err(EffectError::FnHeaderIncompatible);
    }
    let src_eff = src.effective_effects();
    let dst_eff = dst.effective_effects();
    if !src_eff.is_subset_of(dst_eff) {
        return Err(EffectError::FnPtrEffectMismatch { expected: dst_eff, found: src_eff });
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    use super::{EffectError, EffectSet, FnHeader, fn_ptr_coerces};
    use crate::cx::TyCx;
    use crate::ids::{Ty, UintTy};
    use crate::print::{DefaultNames, Out, print};

    struct StrOut(arrayvec::ArrayString<128>);
    impl Out for StrOut {
        fn str(&mut self, s: &str) {
            assert!(self.0.try_push_str(s).is_ok(), "printed function exceeds buffer");
        }
    }

    #[test]
    fn callable_capture_permissions() {
        use super::CallableCapture::{Move, None, Ref, RefMut};
        for (actual, allowed) in [
            (None, [true, true, true, true]),
            (Ref, [false, true, true, false]),
            (RefMut, [false, false, true, false]),
            (Move, [false, false, false, true]),
        ] {
            assert_eq!(
                [None, Ref, RefMut, Move].map(|expected| actual.compatible_with(expected)),
                allowed
            );
        }
    }

    #[test]
    fn fn_header_packs_effects_without_changing_rust_default() {
        // Ordinary unmarked Rust fn header stays bit-identical (`0`) and defaults to HOST_ALL.
        assert_eq!(FnHeader::RUST.0, 0);
        assert_eq!(FnHeader::RUST.declared_effects(), None);
        assert_eq!(FnHeader::RUST.effective_effects(), EffectSet::HOST_ALL);

        // Explicit pure `/ {}` sets the declaration bit without disturbing ABI/bound_vars.
        let h = FnHeader::new(3, true, false, 2).with_effects(EffectSet::PURE);
        assert_eq!(h.abi(), 3);
        assert!(h.is_unsafe());
        assert!(!h.c_variadic());
        assert_eq!(h.bound_vars(), 2);
        assert_eq!(h.declared_effects(), Some(EffectSet::PURE));
        assert_eq!(h.effective_effects(), EffectSet::PURE);

        let alloc_panic = EffectSet::ALLOC.union(EffectSet::PANIC);
        let h2 = FnHeader::RUST.with_effects(alloc_panic);
        assert_eq!(h2.declared_effects(), Some(alloc_panic));
        assert_eq!(h2.effective_effects(), alloc_panic);
    }

    #[test]
    fn fn_ptr_effect_subtyping_and_exact_check() {
        let pure_fn = FnHeader::RUST.with_effects(EffectSet::PURE);
        let alloc_fn = FnHeader::RUST.with_effects(EffectSet::ALLOC);
        let all_fn = FnHeader::RUST; // unmarked host Rust `fn()`
        let dev_fn = FnHeader::RUST.with_effects(EffectSet::DEVICE);
        let conv_fn = FnHeader::RUST.with_effects(EffectSet::DEVICE.union(EffectSet::CONVERGENT));

        // Pure coerces to alloc and to unmarked host Rust `fn()`.
        assert!(fn_ptr_coerces(pure_fn, alloc_fn).is_ok());
        assert!(fn_ptr_coerces(pure_fn, all_fn).is_ok());
        assert!(fn_ptr_coerces(alloc_fn, all_fn).is_ok());
        // Device coerces to device+convergent, never to unmarked host `fn()`.
        assert!(fn_ptr_coerces(dev_fn, conv_fn).is_ok());
        assert_eq!(
            fn_ptr_coerces(dev_fn, all_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::HOST_ALL,
                found: EffectSet::DEVICE
            })
        );
        assert_eq!(
            fn_ptr_coerces(conv_fn, dev_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::DEVICE,
                found: EffectSet::DEVICE.union(EffectSet::CONVERGENT),
            })
        );

        // Allocating or unmarked `fn()` cannot coerce to pure `fn() / {}`.
        assert_eq!(
            fn_ptr_coerces(alloc_fn, pure_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::PURE,
                found: EffectSet::ALLOC
            })
        );
        assert_eq!(
            fn_ptr_coerces(all_fn, alloc_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::ALLOC,
                found: EffectSet::HOST_ALL
            })
        );
    }

    #[test]
    fn labels_follow_the_word_table() {
        // Every one of the 1024 sets prints its words in `WORDS` order, and each word parses back
        // to its bit: `Display`/`write_canonical`, `emit_canonical`, and `WORDS` cannot drift apart.
        for bits in 0u16..=EffectSet::ALL_HOST_AND_DEVICE.bits() {
            let set = EffectSet::from_bits(bits);
            let mut want: arrayvec::ArrayString<128> = arrayvec::ArrayString::new();
            assert!(want.try_push_str("/ {").is_ok());
            let mut first = true;
            for (word, one) in EffectSet::WORDS {
                if set.contains(one) {
                    if !first {
                        assert!(want.try_push_str(", ").is_ok());
                    }
                    assert!(want.try_push_str(word).is_ok());
                    first = false;
                }
            }
            assert!(want.try_push('}').is_ok());
            let mut via_emit: arrayvec::ArrayString<128> = arrayvec::ArrayString::new();
            set.emit_canonical(|s| assert!(via_emit.try_push_str(s).is_ok()));
            assert_eq!(via_emit.as_str(), want.as_str(), "emit_canonical bits {bits:#012b}");
            let mut via_fmt: arrayvec::ArrayString<128> = arrayvec::ArrayString::new();
            assert!(core::fmt::Write::write_fmt(&mut via_fmt, format_args!("{set}")).is_ok());
            assert_eq!(via_fmt.as_str(), want.as_str(), "Display bits {bits:#012b}");
        }
        for (word, one) in EffectSet::WORDS {
            assert_eq!(EffectSet::from_word(word), Some(one));
        }
        assert_eq!(EffectSet::from_word("mutate"), None);
        assert_eq!(
            EffectSet::HOST_ALL.union(EffectSet::DEVICE).union(EffectSet::CONVERGENT),
            EffectSet::ALL_HOST_AND_DEVICE
        );
        assert_eq!(EffectSet::SUSPEND.first(), Some(5));
        assert_eq!(EffectSet::DEVICE.first(), Some(6));
        assert_eq!(EffectSet::CONVERGENT.first(), Some(7));
        assert_eq!(EffectSet::FS.first(), Some(8));
        assert_eq!(EffectSet::NET.first(), Some(9));
        assert_eq!(EffectSet::STATE.first(), Some(4));
        assert_eq!(EffectSet::PURE.first(), None);
    }

    #[test]
    fn state_survives_the_fn_header() {
        // The fifth bit is packed like the other four: a `fn() / {state}` pointer type keeps
        // it, and a `fn() / {}` pointer does not coerce from one.
        let state_fn = FnHeader::RUST.with_effects(EffectSet::STATE);
        assert_eq!(state_fn.declared_effects(), Some(EffectSet::STATE));
        let pure_fn = FnHeader::RUST.with_effects(EffectSet::PURE);
        assert_eq!(
            fn_ptr_coerces(state_fn, pure_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::PURE,
                found: EffectSet::STATE
            })
        );
        // The bound variables above the effect bits are untouched.
        let h = FnHeader::new(0, false, false, 7).with_effects(EffectSet::ALL_HOST_AND_DEVICE);
        assert_eq!(h.bound_vars(), 7);
        assert_eq!(h.declared_effects(), Some(EffectSet::ALL_HOST_AND_DEVICE));
    }

    #[test]
    fn fn_ptr_prints_declared_effects_and_keeps_rust_unchanged() {
        let mut cx = TyCx::new();
        let u32_ty = Ty::uint(UintTy::U32);
        let sig = cx.tys.mk_list(&[u32_ty.arg(), u32_ty.arg()]);

        let rust_fn = cx.tys.fn_ptr(sig, FnHeader::RUST);
        let pure_fn = cx.tys.fn_ptr(sig, FnHeader::RUST.with_effects(EffectSet::PURE));
        let alloc_fn = cx.tys.fn_ptr(sig, FnHeader::RUST.with_effects(EffectSet::ALLOC));

        let mut out = StrOut(arrayvec::ArrayString::new());
        print(&cx.tys, rust_fn.node(), &mut DefaultNames, &mut out);
        assert_eq!(out.0.as_str(), "fn(u32) -> u32");

        out.0.clear();
        print(&cx.tys, pure_fn.node(), &mut DefaultNames, &mut out);
        assert_eq!(out.0.as_str(), "fn(u32) -> u32 / {}");

        out.0.clear();
        print(&cx.tys, alloc_fn.node(), &mut DefaultNames, &mut out);
        assert_eq!(out.0.as_str(), "fn(u32) -> u32 / {alloc}");

        let suspend_fn = cx.tys.fn_ptr(sig, FnHeader::RUST.with_effects(EffectSet::SUSPEND));
        out.0.clear();
        print(&cx.tys, suspend_fn.node(), &mut DefaultNames, &mut out);
        assert_eq!(out.0.as_str(), "fn(u32) -> u32 / {suspend}");

        let dev_conv_fn = cx.tys.fn_ptr(
            sig,
            FnHeader::RUST.with_effects(EffectSet::DEVICE.union(EffectSet::CONVERGENT)),
        );
        out.0.clear();
        print(&cx.tys, dev_conv_fn.node(), &mut DefaultNames, &mut out);
        assert_eq!(out.0.as_str(), "fn(u32) -> u32 / {device, convergent}");
    }

    #[test]
    fn suspend_effect_packs_into_fn_header_bit_16_and_enforces_subtyping() {
        assert_eq!(EffectSet::from_word("suspend"), Some(EffectSet::SUSPEND));
        assert_eq!(EffectSet::from_word("device"), Some(EffectSet::DEVICE));
        assert_eq!(EffectSet::from_word("convergent"), Some(EffectSet::CONVERGENT));
        assert_eq!(EffectSet::from_word("fs"), Some(EffectSet::FS));
        assert_eq!(EffectSet::from_word("net"), Some(EffectSet::NET));
        let h = FnHeader::new(7, false, true, 0x06EF).with_effects(EffectSet::SUSPEND);
        assert_eq!(h.abi(), 7);
        assert!(!h.is_unsafe());
        assert!(h.c_variadic());
        assert_eq!(
            h.bound_vars(),
            0x06EF,
            "bits 11..21 must not clobber bound_vars in bits 21..32"
        );
        assert_eq!(h.declared_effects(), Some(EffectSet::SUSPEND));

        let fs_net = EffectSet::FS.union(EffectSet::NET);
        let h_cap_base = FnHeader::new(3, false, false, 0x07FF);
        let h_cap = h_cap_base.with_effects(fs_net);
        assert_eq!(h_cap.bound_vars(), 0x07FF);
        assert_eq!(h_cap.declared_effects(), Some(fs_net));
        assert!(fn_ptr_coerces(h_cap_base.with_effects(EffectSet::PURE), h_cap).is_ok());
        assert!(
            fn_ptr_coerces(
                FnHeader::RUST.with_effects(EffectSet::FS),
                FnHeader::RUST.with_effects(fs_net)
            )
            .is_ok()
        );
        assert!(fn_ptr_coerces(FnHeader::RUST.with_effects(fs_net), FnHeader::RUST).is_ok());
        assert_eq!(
            fn_ptr_coerces(
                FnHeader::RUST.with_effects(EffectSet::FS),
                FnHeader::RUST.with_effects(EffectSet::PURE)
            ),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::PURE,
                found: EffectSet::FS
            })
        );
        assert_eq!(
            fn_ptr_coerces(
                FnHeader::RUST.with_effects(EffectSet::NET),
                FnHeader::RUST.with_effects(EffectSet::FS)
            ),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::FS,
                found: EffectSet::NET
            })
        );

        let pure_fn = FnHeader::RUST.with_effects(EffectSet::PURE);
        let suspend_fn = FnHeader::RUST.with_effects(EffectSet::SUSPEND);
        let alloc_suspend = FnHeader::RUST.with_effects(EffectSet::ALLOC.union(EffectSet::SUSPEND));
        assert!(fn_ptr_coerces(pure_fn, suspend_fn).is_ok());
        assert!(fn_ptr_coerces(suspend_fn, alloc_suspend).is_ok());
        assert!(fn_ptr_coerces(suspend_fn, FnHeader::RUST).is_ok());
        assert_eq!(
            fn_ptr_coerces(suspend_fn, pure_fn),
            Err(EffectError::FnPtrEffectMismatch {
                expected: EffectSet::PURE,
                found: EffectSet::SUSPEND
            })
        );
    }
}
