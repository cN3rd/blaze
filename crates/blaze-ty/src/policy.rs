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
//! - **Tail-resumptive specialization**: [`LoweringMode`] elides coroutine state-machine overhead
//!   (`PlainFn`) whenever an instantiated effect set omits `SUSPEND`, lowering to
//!   `MachineCoroutine` only when `SUSPEND` is present.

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

/// Number of intrinsic effects in a Blaze 2026.11 row.
pub const INTRINSIC_EFFECT_BITS: usize = 7;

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
    /// Number of entries in [`Self::INTRINSIC_WORDS`].
    pub const INTRINSIC_EFFECT_BITS: usize = INTRINSIC_EFFECT_BITS;
    /// Host effects expressible in an intrinsic row.
    pub const INTRINSIC_HOST_ALL: EffectSet = EffectSet(
        Self::PANIC.0 | Self::BLOCK.0 | Self::DIVERGE.0 | Self::STATE.0 | Self::SUSPEND.0,
    );
    /// All intrinsic host and GPU effects.
    pub const INTRINSIC_MASK: EffectSet =
        EffectSet(Self::INTRINSIC_HOST_ALL.0 | Self::DEVICE.0 | Self::CONVERGENT.0);
    /// CTFE forbids every intrinsic effect. Capabilities are checked separately.
    pub const CTFE_FORBIDDEN: EffectSet = Self::INTRINSIC_MASK;
    /// All capability bits in the legacy packed representation.
    pub const CAPABILITY_MASK: EffectSet = EffectSet(Self::ALLOC.0 | Self::FS.0 | Self::NET.0);
    /// Implicit row for an unmarked Blaze 2026.11 function.
    pub const EDITION_2026_11_DEFAULT: EffectSet = Self::PURE;
    /// Unmarked host Rust `fn()` default: every host effect (`panic | alloc | block | diverge |
    /// state | suspend | fs | net`), excluding `device` and `convergent` so unmarked host code
    /// cannot accidentally claim GPU device execution or require convergent call sites.
    pub const HOST_ALL: EffectSet = EffectSet(0b11_0011_1111);
    /// Host-only effects forbidden inside `device` execution (`alloc | block | suspend | fs | net`).
    pub const DEVICE_FORBIDDEN: EffectSet =
        EffectSet(Self::ALLOC.0 | Self::BLOCK.0 | Self::SUSPEND.0 | Self::FS.0 | Self::NET.0);
    /// Host-domain effects permitted on a GPU/compute device in strict no-panic mode (`/ {}`).
    pub const DEVICE_STRICT: EffectSet = EffectSet::PURE;
    /// Host-domain effects permitted on a GPU/compute device in trap-on-panic mode
    /// (`/ {panic}`).
    pub const DEVICE_TRAPPING: EffectSet = EffectSet::PANIC;
    /// All 10 effect bits (`0x03ff`), spanning both host effects ([`Self::HOST_ALL`]) and GPU
    /// device effects (`DEVICE | CONVERGENT`).
    ///
    /// Strictly for bitmask-domain invariants and property tests covering every bit of the packed
    /// 10-bit set. Host semantics must always use [`Self::HOST_ALL`] so `DEVICE | CONVERGENT` is
    /// never silently injected into host code.
    pub const ALL_HOST_AND_DEVICE: EffectSet = EffectSet(0x03ff);
    /// What legacy `#[blaze::pure]` allows (on a fn item, in a `Fn*` bound, a fn pointer or a
    /// `dyn Fn` type): `panic`, `alloc` and `diverge`, never `state`, `block`, `suspend`, `fs`,
    /// or `net` (D227). Strict `pure fn` (`sig::PURE` / `/ {}`) requires [`EffectSet::PURE`] (`∅`).
    pub const PURE_BOUND: EffectSet = EffectSet(0b00_0000_1011);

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

    /// Intrinsic words in canonical bit order, skipping legacy capabilities.
    pub const INTRINSIC_WORDS: [(&'static str, EffectSet); INTRINSIC_EFFECT_BITS] = [
        Self::WORDS[0],
        Self::WORDS[2],
        Self::WORDS[3],
        Self::WORDS[4],
        Self::WORDS[5],
        Self::WORDS[6],
        Self::WORDS[7],
    ];

    /// Project a packed row onto the intrinsic effect domain.
    pub const fn intrinsic_only(self) -> EffectSet {
        self.intersection(Self::INTRINSIC_MASK)
    }

    /// Exact intrinsic effects to report in a CTFE refusal.
    #[inline]
    pub const fn ctfe_blocking_effects(self) -> EffectSet {
        self.intersection(Self::CTFE_FORBIDDEN)
    }

    /// Whether the intrinsic row permits CTFE, independent of capabilities.
    #[inline]
    pub const fn is_ctfe_eligible(self) -> bool {
        self.ctfe_blocking_effects().is_pure()
    }

    /// Extract the legacy capability obligations from a packed row.
    pub const fn capability_bits(self) -> EffectSet {
        self.intersection(Self::CAPABILITY_MASK)
    }

    /// Whether the intrinsic row is empty, independent of capabilities.
    pub const fn is_pure_intrinsic(self) -> bool {
        self.intrinsic_only().is_pure()
    }

    /// Whether a packed row includes any legacy capability obligations.
    pub const fn has_legacy_capability_bits(self) -> bool {
        !self.capability_bits().is_pure()
    }

    /// Parse only intrinsic names, in lowercase or PascalCase.
    pub fn from_intrinsic_word(word: &str) -> Option<EffectSet> {
        Self::from_row_word(word).filter(|bit| !bit.has_legacy_capability_bits())
    }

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

    /// Parses one legacy row entry in either PascalCase (`Alloc`, `Fs`, `Net`, `Panic`) or
    /// lowercase (`alloc`, `fs`, `net`, `panic`) spelling.
    pub fn from_row_word(word: &str) -> Option<EffectSet> {
        match word {
            "panic" | "Panic" => Some(Self::PANIC),
            "alloc" | "Alloc" => Some(Self::ALLOC),
            "block" | "Block" => Some(Self::BLOCK),
            "diverge" | "Diverge" => Some(Self::DIVERGE),
            "state" | "State" => Some(Self::STATE),
            "suspend" | "Suspend" => Some(Self::SUSPEND),
            "device" | "Device" => Some(Self::DEVICE),
            "convergent" | "Convergent" => Some(Self::CONVERGENT),
            "fs" | "Fs" => Some(Self::FS),
            "net" | "Net" => Some(Self::NET),
            _ => None,
        }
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

    /// Returns the host-only effects (`alloc | block | suspend`) forbidden when `DEVICE` is set,
    /// or [`EffectSet::PURE`] when `DEVICE` is not set or no forbidden bits are present.
    #[inline]
    pub const fn device_violations(self) -> EffectSet {
        if self.contains(Self::DEVICE) {
            self.intersection(Self::DEVICE_FORBIDDEN)
        } else {
            Self::PURE
        }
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

/// Monomorphization lowering strategy chosen from an instantiated effect set.
///
/// Higher-order functions whose instantiated effect set omits [`EffectSet::SUSPEND`] compile to a
/// plain direct function (`PlainFn`) with zero coroutine state-enum overhead; only instantiations
/// carrying `SUSPEND` lower to a resumable `blaze-machine` coroutine.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum LoweringMode {
    /// Direct non-suspending function: zero coroutine state-machine overhead.
    PlainFn,
    /// Resumable coroutine lowered through `blaze-machine` because execution may `suspend`.
    MachineCoroutine,
}

impl LoweringMode {
    /// Selects [`LoweringMode::PlainFn`] when `!set.contains(EffectSet::SUSPEND)` and
    /// [`LoweringMode::MachineCoroutine`] when `set.contains(EffectSet::SUSPEND)`.
    #[inline]
    pub const fn for_effects(set: EffectSet) -> Self {
        if set.contains(EffectSet::SUSPEND) { Self::MachineCoroutine } else { Self::PlainFn }
    }
}

/// Errors produced by effect-polymorphic call specialization, multi-variable row unions, and
/// `dyn Fn` object-safety checking.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EffectPolyError {
    /// Instantiated call or callback requires effects outside the caller's allowed `/` set.
    EffectExceedsAllowed { required: EffectSet, allowed: EffectSet },
    /// Suspending callbacks (`/ {suspend}`) cannot be erased behind unboxed `dyn Fn`; they
    /// must be statically monomorphized so `blaze-machine` can build their state machine.
    SuspendBehindDyn { callback_effects: EffectSet },
}

impl fmt::Display for EffectPolyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            EffectPolyError::EffectExceedsAllowed { required, allowed } => {
                write!(f, "effect row {required} exceeds caller allowance {allowed}")
            }
            EffectPolyError::SuspendBehindDyn { callback_effects } => {
                write!(
                    f,
                    "cannot coerce suspending callback '{callback_effects}' to `dyn Fn`: `suspend` requires static monomorphization"
                )
            }
        }
    }
}

/// Object-safety and effect-subtyping check for coercing a closure or function with `callback`
/// effects into a `dyn Fn(...) / {allowed}` trait object.
///
/// Suspending callbacks (`EffectSet::SUSPEND`) cannot be erased behind unboxed `dyn Fn` because
/// coroutine lowering requires static monomorphization; they are refused with
/// [`EffectPolyError::SuspendBehindDyn`]. Non-suspending callbacks must satisfy
/// `callback ⊆ allowed`.
pub const fn check_dyn_fn_effects(
    callback: EffectSet,
    allowed: EffectSet,
) -> Result<(), EffectPolyError> {
    if callback.contains(EffectSet::SUSPEND) {
        return Err(EffectPolyError::SuspendBehindDyn { callback_effects: callback });
    }
    if !callback.is_subset_of(allowed) {
        return Err(EffectPolyError::EffectExceedsAllowed { required: callback, allowed });
    }
    Ok(())
}

/// Errors produced by exact effect checking and function-pointer / `dyn Fn` effect subtyping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EffectError {
    /// Body or callee performs effects missing from the declared `/` list.
    UndeclaredEffects { missing: EffectSet },
    /// Declared `/` list names effects the body is proved not to perform (stale mark).
    UnfulfilledEffects { extra: EffectSet },
    /// Coercing a `fn(...)` pointer or `dyn Fn` would drop required effect guarantees.
    FnPtrEffectMismatch { expected: EffectSet, found: EffectSet },
    /// Function pointer ABI, safety, or C-variadic flag disagrees.
    FnHeaderIncompatible,
}

impl fmt::Display for EffectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            EffectError::UndeclaredEffects { missing } => {
                write!(f, "add {missing} or handle the undeclared effects")
            }
            EffectError::UnfulfilledEffects { extra } => {
                write!(f, "remove {extra} from the declared effects")
            }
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

/// Enforces Blaze's exact positive-list rule on a function's own `/` declaration:
/// every actual effect must be declared, and every declared effect must actually occur.
pub const fn check_exact_effects(
    declared: EffectSet,
    actual: EffectSet,
) -> Result<(), EffectError> {
    let missing = actual.difference(declared);
    if !missing.is_pure() {
        return Err(EffectError::UndeclaredEffects { missing });
    }
    let extra = declared.difference(actual);
    if !extra.is_pure() {
        return Err(EffectError::UnfulfilledEffects { extra });
    }
    Ok(())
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

    use super::{EffectError, EffectSet, FnHeader, check_exact_effects, fn_ptr_coerces};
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

        // Exact positive-list checking: under-declaring and stale over-declaring both fail.
        assert!(check_exact_effects(EffectSet::ALLOC, EffectSet::ALLOC).is_ok());
        assert_eq!(
            check_exact_effects(EffectSet::PURE, EffectSet::PANIC),
            Err(EffectError::UndeclaredEffects { missing: EffectSet::PANIC })
        );
        assert_eq!(
            check_exact_effects(EffectSet::PANIC.union(EffectSet::ALLOC), EffectSet::ALLOC),
            Err(EffectError::UnfulfilledEffects { extra: EffectSet::PANIC })
        );
    }

    #[test]
    fn intrinsic_and_legacy_bits_partition_every_packed_row() {
        assert_eq!(EffectSet::EDITION_2026_11_DEFAULT, EffectSet::PURE);
        assert_eq!(EffectSet::INTRINSIC_HOST_ALL, EffectSet::HOST_ALL.intrinsic_only());
        assert_eq!(
            EffectSet::CAPABILITY_MASK,
            EffectSet::ALLOC.union(EffectSet::FS).union(EffectSet::NET)
        );
        assert_eq!(EffectSet::INTRINSIC_EFFECT_BITS, 7);
        let mut mask = EffectSet::PURE;
        for ((name, bit), pascal) in EffectSet::INTRINSIC_WORDS.into_iter().zip([
            "Panic",
            "Block",
            "Diverge",
            "State",
            "Suspend",
            "Device",
            "Convergent",
        ]) {
            assert_eq!(EffectSet::from_intrinsic_word(name), Some(bit));
            assert_eq!(EffectSet::from_intrinsic_word(pascal), Some(bit));
            mask = mask.union(bit);
        }
        assert_eq!(mask, EffectSet::INTRINSIC_MASK);
        for name in ["alloc", "Alloc", "fs", "Fs", "net", "Net", "STATE", "pure", ""] {
            assert_eq!(EffectSet::from_intrinsic_word(name), None);
        }
        for bits in 0..=EffectSet::ALL_HOST_AND_DEVICE.bits() {
            let row = EffectSet::from_bits(bits);
            let intrinsic = row.intrinsic_only();
            let caps = row.capability_bits();
            assert_eq!(intrinsic.union(caps), row);
            assert!(intrinsic.intersection(caps).is_pure());
            assert_eq!(row.is_pure_intrinsic(), row == caps);
            assert_eq!(row.has_legacy_capability_bits(), row != intrinsic);
            let blocking = row.ctfe_blocking_effects();
            assert_eq!(blocking, intrinsic);
            assert_eq!(row.is_ctfe_eligible(), row == caps);
        }
    }

    #[test]
    fn ctfe_blocks_only_intrinsic_effects() {
        for set in [
            EffectSet::PURE,
            EffectSet::ALLOC,
            EffectSet::FS,
            EffectSet::NET,
            EffectSet::CAPABILITY_MASK,
        ] {
            assert!(set.intrinsic_only().is_pure());
            assert!(set.is_ctfe_eligible());
            assert_eq!(set.ctfe_blocking_effects(), EffectSet::PURE);
        }
        for (_, bit) in EffectSet::INTRINSIC_WORDS {
            assert!(!bit.is_ctfe_eligible());
            assert_eq!(bit.ctfe_blocking_effects(), bit);
        }
        let pair = EffectSet::STATE.union(EffectSet::PANIC);
        for (set, blocking) in [
            (pair.union(EffectSet::ALLOC), pair),
            (EffectSet::HOST_ALL, EffectSet::INTRINSIC_HOST_ALL),
            (EffectSet::ALL_HOST_AND_DEVICE, EffectSet::INTRINSIC_MASK),
        ] {
            assert!(!set.is_ctfe_eligible());
            assert_eq!(set.ctfe_blocking_effects(), blocking);
        }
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
            assert_eq!(EffectSet::from_row_word(word), Some(one));
        }
        for (pascal, one) in [
            ("Panic", EffectSet::PANIC),
            ("Alloc", EffectSet::ALLOC),
            ("Block", EffectSet::BLOCK),
            ("Diverge", EffectSet::DIVERGE),
            ("State", EffectSet::STATE),
            ("Suspend", EffectSet::SUSPEND),
            ("Device", EffectSet::DEVICE),
            ("Convergent", EffectSet::CONVERGENT),
            ("Fs", EffectSet::FS),
            ("Net", EffectSet::NET),
        ] {
            assert_eq!(EffectSet::from_row_word(pascal), Some(one));
        }
        assert_eq!(EffectSet::from_word("mutate"), None);
        assert_eq!(EffectSet::from_row_word("Mutate"), None);
        // `pure` is every host word but `state`, `block` (D227), `suspend` (D234), `fs`, and `net`.
        assert_eq!(
            EffectSet::PURE_BOUND
                .union(EffectSet::STATE)
                .union(EffectSet::BLOCK)
                .union(EffectSet::SUSPEND)
                .union(EffectSet::FS)
                .union(EffectSet::NET),
            EffectSet::HOST_ALL
        );
        assert_eq!(
            EffectSet::HOST_ALL.union(EffectSet::DEVICE).union(EffectSet::CONVERGENT),
            EffectSet::ALL_HOST_AND_DEVICE
        );
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::SUSPEND));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::DEVICE));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::CONVERGENT));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::FS));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::NET));
        assert_eq!(EffectSet::SUSPEND.first(), Some(5));
        assert_eq!(EffectSet::DEVICE.first(), Some(6));
        assert_eq!(EffectSet::CONVERGENT.first(), Some(7));
        assert_eq!(EffectSet::FS.first(), Some(8));
        assert_eq!(EffectSet::NET.first(), Some(9));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::STATE));
        assert!(!EffectSet::PURE_BOUND.contains(EffectSet::BLOCK));
        assert_eq!(EffectSet::STATE.first(), Some(4));
        assert_eq!(EffectSet::PURE.first(), None);
        // Device violations helper catches host-only bits including `fs` and `net`.
        assert_eq!(EffectSet::DEVICE.device_violations(), EffectSet::PURE);
        assert_eq!(
            EffectSet::DEVICE
                .union(EffectSet::ALLOC)
                .union(EffectSet::SUSPEND)
                .union(EffectSet::FS)
                .union(EffectSet::NET)
                .device_violations(),
            EffectSet::ALLOC.union(EffectSet::SUSPEND).union(EffectSet::FS).union(EffectSet::NET)
        );
        assert_eq!(EffectSet::ALLOC.device_violations(), EffectSet::PURE);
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
