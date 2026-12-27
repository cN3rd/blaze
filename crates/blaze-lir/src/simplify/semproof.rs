//! Rust-Semantic Type Proofs & Pure-Call Optimization (`blaze_lir::semproof`).
//!
//! Exploits high-level Rust semantic invariants that the front end knows statically and lowers
//! into explicit [`ParamProof`] metadata:
//!
//! 1. **Range & `NonZero` Folding**:
//!    - Propagates `NonZero` and unsigned inclusive `[lo, hi]` value ranges from entry block
//!      parameters through value-preserving operations (`Op::Zext`, `Op::Freeze`).
//!    - Folds `Op::Icmp` comparisons implied or refuted by `NonZero` (including pointer `null`
//!      checks) or by `[lo, hi]` range bounds directly to `Op::Iconst(I1, 0/1)`.
//! 2. **Enum-Range Switch Default Elision**:
//!    - When an `Op::Switch` scrutinizes a value (or `Zext` of one) with proven range `[lo, hi]`
//!      and every integer in `lo..=hi` is explicitly handled by a case, redirects the switch's
//!      default edge to a `BlockKind::Cold` block containing only `Op::Unreachable` so backends
//!      drop the out-of-range check and jump-table guard completely.
//! 3. **Pure / `#![blaze::sans_io]` Call GVN + Loop-Invariant Call Hoisting (LICM)**:
//!    - Deduplicates identical pure `Op::Call`s (`(ref_id, sig_id, args...)`) dominated by an
//!      earlier identical call (same block, entry block `0`, or any dominating block along the
//!      dominator tree).
//!    - Detects simple natural loops (header `h` with a single outside preheader `pre` and at
//!      least one back-edge from a block dominated by `h`) and hoists invariant header calls
//!      directly before the jump in `pre`. Only verified total value calls can move from a
//!      conditional body. GVN sees the resulting order, including all preheader insertions.
//!
//! Pure sans-IO, `#![forbid(unsafe_code)]`, deterministic (Rule 25), explicit allocator only.

use super::{
    SimplifyError, at_u16, at_u32,
    dce::{EdgeEdit, EmitVal, NONE, ValFixup, apply_fixups_with, copy_recording_fixups, dead},
    set_at, to_idx, to_u32, trunc_u32,
};
use crate::{
    Block, BlockKind, Func, IntCond, Op, Ty, View,
    arith::{iconst_value, mask, wide_value},
    cfg::CfgAnalysis,
    func::{ParamKind, SigId},
    op::{ConstKind, MemoryRole},
};
use core::alloc::Allocator;

/// Body equivalence alone cannot establish that callers see the same ABI and
/// contracts. Resolve fact and range indices in their own function's tables.
#[cfg(any(test, feature = "eval"))]
pub(super) fn compatible_signatures(before: View<'_>, after: View<'_>) -> bool {
    use crate::func::FnAttrs;
    let Some(b) = before.try_sig(SigId(before.head.sig)) else { return false };
    let Some(a) = after.try_sig(SigId(after.head.sig)) else { return false };
    let semantic = FnAttrs::NORETURN
        | FnAttrs::NOUNWIND
        | FnAttrs::NAKED
        | FnAttrs::GPU_CONVERGENT
        | FnAttrs::PURE;
    if before.head.ptr_bits != after.head.ptr_bits
        || (before.head.attrs ^ after.head.attrs) & semantic != 0
        || crate::interp::same_sig(b, a) != Ok(true)
    {
        return false;
    }
    for (src, dst) in b.params.iter().chain(b.rets).zip(a.params.iter().chain(a.rets)) {
        if src.facts == 0 && dst.facts == 0 {
            continue;
        }
        let (Some(x), Some(y)) = (before.facts(src), after.facts(dst)) else { return false };
        if x.range != 0 || y.range != 0 {
            let Some(range) = before.range(x.range) else { return false };
            if after.range(y.range) != Some(range) {
                return false;
            }
        }
        let mut resolved = *y;
        resolved.range = x.range;
        if *x != resolved {
            return false;
        }
    }
    true
}

/// Semantic proof attached to an entry parameter of a function.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct ParamProof {
    /// Zero-based index into entry block `0`'s `Op::Param`s.
    pub param_idx: usize,
    /// Proven non-zero (e.g. `NonZero<T>`, `NonNull<T>`, `&T`, `&mut T`).
    pub non_zero: bool,
    /// Proven inclusive unsigned value range `[lo, hi]` (e.g. enum discriminant niche).
    pub range: Option<(u64, u64)>,
    /// Proven unaliased pointer (`&mut T`, `Box<T>`).
    pub no_alias: bool,
}

/// Telemetry from [`apply_semantic_proofs`].
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct SemProofStats {
    pub nonzero_guards_elided: u32,
    pub range_checks_elided: u32,
    pub switch_defaults_elided: u32,
    pub pure_calls_deduped: u32,
    pub pure_calls_hoisted: u32,
}

/// Output of [`apply_semantic_proofs`].
#[derive(Debug)]
pub struct SemProofOutput<A: Allocator> {
    pub func: Func<A>,
    pub stats: SemProofStats,
}

/// Kernel-minted parameter proof (Rule 74: `verify-once`).
///
/// The inner [`ParamProof`] is private and can **only** be minted when either:
#[derive(Clone, Copy, PartialEq, Eq)]
enum FoldKind {
    NonZero,
    Range,
}

#[inline]
fn at_u8(s: &[u8], i: usize) -> u8 {
    s.get(i).copied().unwrap_or(0)
}

#[inline]
fn at_bool(s: &[bool], i: usize) -> bool {
    s.get(i).copied().unwrap_or(false)
}

/// If `inst` is a scalar integer constant (or `Op::Null` for pointer equality checks), returns its
/// unsigned value.
#[inline]
fn const_zero_or_int(view: &View<'_>, inst: usize) -> Option<(u128, bool)> {
    let op = view.op(inst);
    if op == Op::Null {
        return Some((0, true));
    }
    let ty = Ty(view.tys.get(inst).copied()?);
    if !ty.is_scalar() || !ty.is_int() {
        return None;
    }
    let width = ty.bits(view.head.ptr_bits);
    let v = match op.constant_kind() {
        ConstKind::Int => iconst_value(view.data.get(inst).copied()?, width),
        ConstKind::WideInt => {
            let at = to_idx(view.data.get(inst).copied()?);
            let end = at.checked_add(to_idx(ty.const_words()))?;
            wide_value(view.extra.get(at..end)?, width)
        }
        ConstKind::None
        | ConstKind::Float
        | ConstKind::WideFloat
        | ConstKind::Vector
        | ConstKind::Null
        | ConstKind::Uninit
        | ConstKind::FuncAddr
        | ConstKind::DataAddr
        | ConstKind::SlotAddr
        | ConstKind::TlsAddr => return None,
    };
    Some((v, false))
}

/// Evaluates `var <cond> k` using `non_zero` and inclusive unsigned `range`.
#[inline]
fn eval_semantic_icmp(
    non_zero: bool,
    range: Option<(u64, u64)>,
    cond: IntCond,
    k: u128,
    is_ptr: bool,
) -> Option<(bool, FoldKind)> {
    if non_zero && k == 0 {
        let folded = match cond {
            IntCond::Eq => Some(false),
            IntCond::Ne => Some(true),
            IntCond::Ugt if !is_ptr => Some(true),
            IntCond::Ule if !is_ptr => Some(false),
            IntCond::Ult
            | IntCond::Ule
            | IntCond::Ugt
            | IntCond::Uge
            | IntCond::Slt
            | IntCond::Sle
            | IntCond::Sgt
            | IntCond::Sge => None,
        };
        if let Some(res) = folded {
            return Some((res, FoldKind::NonZero));
        }
    }
    if is_ptr {
        return None;
    }
    if let Some((lo, hi)) = range {
        let lo = u128::from(lo);
        let hi = u128::from(hi);
        let folded = match cond {
            IntCond::Ult if hi < k => Some(true),
            IntCond::Ult if lo >= k => Some(false),
            IntCond::Ule if hi <= k => Some(true),
            IntCond::Ule if lo > k => Some(false),
            IntCond::Uge if lo >= k => Some(true),
            IntCond::Uge if hi < k => Some(false),
            IntCond::Ugt if lo > k => Some(true),
            IntCond::Ugt if hi <= k => Some(false),
            IntCond::Eq if k < lo || k > hi => Some(false),
            IntCond::Eq if lo == hi && lo == k => Some(true),
            IntCond::Ne if k < lo || k > hi => Some(true),
            IntCond::Ne if lo == hi && lo == k => Some(false),
            IntCond::Eq
            | IntCond::Ne
            | IntCond::Ult
            | IntCond::Ule
            | IntCond::Ugt
            | IntCond::Uge
            | IntCond::Slt
            | IntCond::Sle
            | IntCond::Sgt
            | IntCond::Sge => None,
        };
        if let Some(res) = folded {
            return Some((res, FoldKind::Range));
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Other,
    Write,
    ValueCall,
    TotalValueCall,
    MemoryCall,
}

/// Checks whether instruction `inst` is a pure, non-void, non-sret direct `Op::Call` (either
/// carrying `Flags::PURE` minted from `PureProof`/`FnAttrs::PURE` or approved by `is_pure_callee`).
#[inline]
fn eligible_pure_signature<'a>(
    view: &View<'a>,
    inst: usize,
    is_pure_callee: &impl Fn(u32) -> bool,
) -> Option<crate::func::Sig<'a>> {
    if view.op(inst) != Op::Call {
        return None;
    }
    if Ty(at_u16(view.tys, inst)).is_none() {
        return None;
    }
    let at = to_idx(at_u32(view.data, inst));
    let ref_id = at_u32(view.extra, at);
    let sig_id = at_u32(view.extra, at + 1);
    let has_pure_flag = crate::Flags(at_u8(view.flags, inst)).contains(crate::Flags::PURE);
    if !has_pure_flag && !is_pure_callee(ref_id) {
        return None;
    }
    let sig = view.sig(SigId(sig_id));
    // An unfrozen argument may choose different bits on every call.
    let argc = to_idx(at_u32(view.extra, at + 2));
    if (0..argc).any(|k| view.op(to_idx(at_u32(view.extra, at + 3 + k))) == Op::Uninit) {
        return None;
    }
    sig.params.iter().all(|p| ParamKind::from_byte(p.kind) != Some(ParamKind::Sret)).then_some(sig)
}

/// Returns `true` if `Op::Call` at `inst` passes any pointer or compound argument (so the pure
/// callee may read memory through that pointer/compound and depends on memory state).
#[inline]
fn call_takes_ptr(view: &View<'_>, inst: usize) -> bool {
    let at = to_idx(at_u32(view.data, inst));
    let argc = to_idx(at_u32(view.extra, at + 2));
    for k in 0..argc {
        let arg = to_idx(at_u32(view.extra, at + 3 + k));
        let ty = Ty(at_u16(view.tys, arg));
        if ty.is_ptr() || (!ty.is_scalar() && !ty.is_vector()) {
            return true;
        }
    }
    false
}

/// Classify once for both LICM and GVN. A callback cannot erase an Sret
/// write: only non-Sret calls are eligible, and all other calls are barriers.
fn effect(view: &View<'_>, inst: usize, is_pure_callee: &impl Fn(u32) -> bool) -> Effect {
    let op = view.op(inst);
    let flags = crate::Flags(at_u8(view.flags, inst));
    if let Some(sig) = eligible_pure_signature(view, inst, is_pure_callee) {
        // Purity only covers valid inputs. A branch guarding the call may
        // establish a parameter promise (e.g. a nonzero divisor range).
        return if call_takes_ptr(view, inst) {
            Effect::MemoryCall
        } else if flags.contains(crate::Flags::PURE)
            && sig.params.iter().all(|param| param.facts == 0)
        {
            Effect::TotalValueCall
        } else {
            Effect::ValueCall
        };
    }
    let writes = match op.memory_role() {
        MemoryRole::None => op == Op::StackSave,
        MemoryRole::Load | MemoryRole::MaskedLoad | MemoryRole::Gather | MemoryRole::Memcmp => {
            flags.contains(crate::Flags::VOLATILE)
        }
        MemoryRole::Store
        | MemoryRole::MaskedStore
        | MemoryRole::Scatter
        | MemoryRole::Memcpy
        | MemoryRole::Memmove
        | MemoryRole::Memset
        | MemoryRole::AtomicLoad
        | MemoryRole::AtomicStore
        | MemoryRole::AtomicRmw
        | MemoryRole::Cmpxchg
        | MemoryRole::Fence
        | MemoryRole::GpuBarrier
        | MemoryRole::SlotLifetime
        | MemoryRole::FrameAlloc
        | MemoryRole::CallOrOpaque => true,
    };
    if writes { Effect::Write } else { Effect::Other }
}

/// Returns `true` if `op` may trap, panic, diverge, or perform UB before a later instruction in
/// the same block (preventing non-speculative hoisting of calls past it).
#[inline]
fn op_may_trap_or_diverge(op: Op) -> bool {
    matches!(
        op,
        Op::Udiv
            | Op::Sdiv
            | Op::Urem
            | Op::Srem
            | Op::Call
            | Op::CallIndirect
            | Op::Invoke
            | Op::InvokeIndirect
            | Op::TailCall
            | Op::TailCallIndirect
            | Op::Load
            | Op::Store
            | Op::Memcpy
            | Op::Memmove
            | Op::Memset
            | Op::Memcmp
            | Op::MaskedLoad
            | Op::MaskedStore
            | Op::Gather
            | Op::Scatter
            | Op::AtomicLoad
            | Op::AtomicStore
            | Op::AtomicRmw
            | Op::Cmpxchg
            | Op::Asm
            | Op::AsmBr
            | Op::TargetIntrinsic
            | Op::Suspend
            | Op::DynAlloca
            | Op::StackSave
            | Op::StackRestore
            | Op::Assume
            | Op::Trap
            | Op::Unreachable
            | Op::Resume
            | Op::Cancelled
    )
}

/// Each entry shadows a bucket head until its defining block leaves the active
/// dominator path. Memory readers additionally require the same write-free span.
struct AvailableCall {
    inst: u32,
    block: u32,
    span: u32,
    bucket: usize,
    previous: u32,
}

fn call_bucket(view: &View<'_>, inst: usize, alias: &[u32], span: u32, buckets: usize) -> usize {
    let at = to_idx(at_u32(view.data, inst));
    let argc = to_idx(at_u32(view.extra, at + 2));
    let mut hash = super::fnv64_bytes(super::FNV64_OFFSET, &span.to_le_bytes());
    hash = super::fnv64_bytes(hash, &at_u32(view.extra, at).to_le_bytes());
    hash = super::fnv64_bytes(hash, &at_u32(view.extra, at + 1).to_le_bytes());
    for k in 0..argc {
        hash = super::fnv64_bytes(
            hash,
            &resolve_alias(alias, at_u32(view.extra, at + 3 + k)).to_le_bytes(),
        );
    }
    let bits = hash;
    to_idx(trunc_u32(bits ^ (bits >> 32))) % buckets
}

/// Collapse inner natural loops to their headers. A collapsed loop has a single
/// external predecessor, so an enclosing backward walk only needs the header's
/// incoming edges. Path halving keeps deeply nested latch lookups cheap.
fn loop_representative(parent: &mut [u32], mut b: u32) -> u32 {
    loop {
        let p = at_u32(parent, to_idx(b));
        if p == NONE {
            return b;
        }
        let grand = at_u32(parent, to_idx(p));
        if grand == NONE {
            return p;
        }
        set_at(parent, to_idx(b), grand);
        b = grand;
    }
}

/// Returns whether two `Op::Call` instructions have identical `(ref_id, sig_id, resolved args...)`.
fn same_call_signature_and_args(view: &View<'_>, a: usize, b: usize, alias: &[u32]) -> bool {
    let at_a = to_idx(at_u32(view.data, a));
    let at_b = to_idx(at_u32(view.data, b));
    if at_u32(view.extra, at_a) != at_u32(view.extra, at_b)
        || at_u32(view.extra, at_a + 1) != at_u32(view.extra, at_b + 1)
    {
        return false;
    }
    let argc_a = to_idx(at_u32(view.extra, at_a + 2));
    let argc_b = to_idx(at_u32(view.extra, at_b + 2));
    if argc_a != argc_b {
        return false;
    }
    for k in 0..argc_a {
        let va = resolve_alias(alias, at_u32(view.extra, at_a + 3 + k));
        let vb = resolve_alias(alias, at_u32(view.extra, at_b + 3 + k));
        if va != vb {
            return false;
        }
    }
    true
}

#[inline]
fn resolve_alias(alias: &[u32], v: u32) -> u32 {
    // Only surviving definitions enter the index, so aliases always point
    // directly to their representative.
    let target = at_u32(alias, to_idx(v));
    if target == NONE { v } else { target }
}

/// Returns whether a block contains only a single `Op::Unreachable` instruction (and 0 params).
#[inline]
fn is_unreachable_only_block(view: &View<'_>, blk: u32) -> bool {
    let range = view.block(Block(blk));
    range.len() == 1 && view.op(range.start) == Op::Unreachable
}

/// Checks if `Op::Switch` at `inst` covers every integer in `lo..=hi` with explicit cases.
fn switch_covers_range(
    view: &View<'_>,
    inst: usize,
    lo: u64,
    hi: u64,
    alloc: alloc::alloc::Global,
) -> bool {
    if lo > hi {
        return false;
    }
    let span = u128::from(hi) - u128::from(lo) + 1;
    let at = to_idx(at_u32(view.data, inst));
    let scrutinee = to_idx(at_u32(view.extra, at));
    let def_argc = to_idx(at_u32(view.extra, at + 2));
    let cases_at = at + 3 + def_argc;
    let n_cases = to_idx(at_u32(view.extra, cases_at));
    let Ok(n_cases_u128) = u128::try_from(n_cases) else {
        return false;
    };
    if n_cases_u128 < span {
        return false;
    }
    // Since `span <= n_cases`, `span` fits cleanly in a `usize`.
    let Ok(span_usize) = usize::try_from(span) else {
        return false;
    };
    let mut covered = super::scratch_filled(span_usize, false, alloc);
    let width = to_idx(Ty(at_u16(view.tys, scrutinee)).const_words());
    let mut p = cases_at + 1;
    let lo128 = u128::from(lo);
    let hi128 = u128::from(hi);
    for _ in 0..n_cases {
        let mut case_val = 0u128;
        for k in (0..width).rev() {
            case_val = (case_val << 32) | u128::from(at_u32(view.extra, p + k));
        }
        p += width;
        let tgt_argc = to_idx(at_u32(view.extra, p + 1));
        p += 2 + tgt_argc;
        if case_val >= lo128 && case_val <= hi128 {
            if let Ok(off) = usize::try_from(case_val - lo128) {
                set_at(&mut covered, off, true);
            }
        }
    }
    covered.iter().all(|&c| c)
}

/// Returns the block where value `v` is defined (handling `Invoke`/`InvokeIndirect`/`AsmBr`
/// whose result is defined at the head of their normal target block).
#[inline]
fn def_block_of(view: &View<'_>, block_of: &[u32], v: usize) -> u32 {
    let op = view.op(v);
    if matches!(op, Op::Invoke | Op::InvokeIndirect | Op::AsmBr) {
        let at = to_idx(at_u32(view.data, v));
        // Invoke/InvokeIndirect: [Ref/Value, Sig, NormalBlock, UnwindBlock, Values]
        // AsmBr: [Asm, FallthroughBlock, Blocks, Values]
        if op == Op::AsmBr { at_u32(view.extra, at + 1) } else { at_u32(view.extra, at + 2) }
    } else {
        at_u32(block_of, v)
    }
}

/// Extracts entry [`ParamProof`]s directly from LIR's verified signature `param_facts` and
/// `ranges` tables (`ParamFactsRec::NONNULL`, `ParamFactsRec::NOALIAS`, non-wrapping `RangeRec`).
pub fn extract_param_proofs_from_view<'a>(
    view: View<'a>,
) -> Result<impl Iterator<Item = ParamProof> + 'a, SimplifyError> {
    let params: &'a [crate::func::ParamRec] = if view.blocks() == 0 {
        &[]
    } else {
        view.try_sig(SigId(view.head.sig))
            .ok_or(SimplifyError::Refused { inst: 0, what: "invalid entry signature" })?
            .params
    };
    let entry_params = if params.is_empty() { 0 } else { view.params(Block(0)).len() };
    Ok(params.iter().take(entry_params).enumerate().filter_map(move |(param_idx, prec)| {
        let facts = view.facts(prec)?;
        let mut non_zero = (facts.bits & crate::func::ParamFactsRec::NONNULL) != 0;
        let no_alias = (facts.bits & crate::func::ParamFactsRec::NOALIAS) != 0;
        let range =
            facts.range.checked_sub(1).and_then(|ri| view.ranges.get(to_idx(ri))).and_then(|r| {
                let ty = Ty(prec.ty);
                if ty.is_scalar()
                    && ty.is_int()
                    && r.start <= r.end
                    && r.end <= mask(ty.bits(view.head.ptr_bits))
                {
                    let (Ok(lo), Ok(hi)) = (u64::try_from(r.start), u64::try_from(r.end)) else {
                        return None;
                    };
                    if lo >= 1 {
                        non_zero = true;
                    }
                    Some((lo, hi))
                } else {
                    None
                }
            });
        (non_zero || no_alias || range.is_some()).then_some(ParamProof {
            param_idx,
            non_zero,
            range,
            no_alias,
        })
    }))
}

/// Applies Rust-semantic parameter proofs automatically extracted from LIR's `param_facts` table
/// together with verified `Flags::PURE` (`#[blaze::pure]` `PureProof`) call GVN + LICM.
pub fn apply_semantic_proofs_auto<A: Allocator + Copy>(
    view: View<'_>,
    alloc: A,
) -> Result<SemProofOutput<A>, SimplifyError> {
    let verified = crate::verify::verify_in(view, alloc).map_err(SimplifyError::Verify)?;
    let proofs = extract_param_proofs_from_view(verified.view())?;
    apply_proofs(verified, proofs, |_| false, alloc)
}

/// Applies Rust-semantic parameter proofs (`NonZero`, enum niche `[lo, hi]` ranges, `NoAlias`)
/// and pure / `#![blaze::sans_io]` call GVN + LICM, then runs `dead` and `verify`.
pub fn apply_semantic_proofs<A: Allocator + Copy>(
    view: View<'_>,
    proofs: &[ParamProof],
    is_pure_callee: impl Fn(u32) -> bool,
    alloc: A,
) -> Result<SemProofOutput<A>, SimplifyError> {
    let verified = crate::verify::verify_in(view, alloc).map_err(SimplifyError::Verify)?;
    apply_proofs(verified, proofs.iter().copied(), is_pure_callee, alloc)
}

fn apply_proofs<A: Allocator + Copy>(
    verified: crate::Verified<'_>,
    proofs: impl Iterator<Item = ParamProof>,
    is_pure_callee: impl Fn(u32) -> bool,
    alloc: A,
) -> Result<SemProofOutput<A>, SimplifyError> {
    let view = verified.view();
    let wave_allocator = alloc;
    let wave_alloc = alloc::alloc::Global;
    let blocks = view.blocks();
    let len = view.len();
    // Dominance across suspension does not preserve entry arguments: a
    // resumed call reads the next poll's arguments, not the saved result.
    if blocks == 0 || len == 0 || view.has_suspend() {
        return Ok(SemProofOutput {
            func: view.to_func_in(alloc),
            stats: SemProofStats::default(),
        });
    }

    if core::alloc::Layout::array::<crate::GuardedVec<u32>>(blocks).is_err()
        || core::alloc::Layout::array::<Option<(u64, u64)>>(len).is_err()
        || core::alloc::Layout::array::<AvailableCall>(len).is_err()
    {
        return Err(SimplifyError::Refused {
            inst: 0,
            what: "semantic proof tables exceed address space",
        });
    }
    let mut stats = SemProofStats::default();

    // Map each instruction to its owning block.
    let mut block_of = super::scratch_filled(len, 0u32, wave_alloc);
    for b in 0..blocks {
        let b32 = to_u32(b);
        for inst in view.block(Block(b32)) {
            set_at(&mut block_of, inst, b32);
        }
    }

    // Build exact dominator tree + predecessor/successor lists.
    let dom = CfgAnalysis::build(&view, alloc);

    // -------------------------------------------------------------------------
    // Phase 1: Seed entry parameter proofs & propagate through `Zext`/`Freeze`.
    // -------------------------------------------------------------------------
    let mut val_non_zero = super::scratch_filled(len, false, wave_alloc);
    let mut val_range = super::scratch_filled(len, None::<(u64, u64)>, wave_alloc);
    let mut val_no_alias = super::scratch_filled(len, false, wave_alloc);

    let entry_params = view.params(Block(0));
    for proof in proofs {
        if proof.param_idx >= entry_params.len() {
            continue;
        }
        let p_inst = entry_params.start + proof.param_idx;
        if proof.non_zero {
            set_at(&mut val_non_zero, p_inst, true);
        }
        let ty = Ty(at_u16(view.tys, p_inst));
        if let Some((lo, hi)) = proof.range.filter(|&(lo, hi)| {
            ty.is_scalar()
                && ty.is_int()
                && lo <= hi
                && u128::from(hi) <= mask(ty.bits(view.head.ptr_bits))
        }) {
            let existing = val_range.get(p_inst).copied().flatten();
            let merged = match existing {
                Some((elo, ehi)) => {
                    let nlo = elo.max(lo);
                    let nhi = ehi.min(hi);
                    if nlo <= nhi { Some((nlo, nhi)) } else { Some((lo, hi)) }
                }
                None => Some((lo, hi)),
            };
            set_at(&mut val_range, p_inst, merged);
        }
        if proof.no_alias {
            set_at(&mut val_no_alias, p_inst, true);
        }
    }

    // Bounded fixed-point propagation through `Op::Zext` and `Op::Freeze`.
    for _ in 0..blocks.max(1) + 2 {
        let mut changed = false;
        for inst in 0..len {
            let op = view.op(inst);
            if !matches!(op, Op::Zext | Op::Freeze) {
                continue;
            }
            let src = to_idx(at_u32(view.data, inst));
            if at_bool(&val_non_zero, src) && !at_bool(&val_non_zero, inst) {
                set_at(&mut val_non_zero, inst, true);
                changed = true;
            }
            if let Some(r) = val_range.get(src).copied().flatten() {
                if val_range.get(inst).copied().flatten() != Some(r) {
                    set_at(&mut val_range, inst, Some(r));
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    // -------------------------------------------------------------------------
    // Phase 2: Fold `Op::Icmp` using `NonZero` and `[lo, hi]` proofs, and mark
    // exhaustive `Op::Switch` defaults for elision.
    // -------------------------------------------------------------------------
    let mut folded_icmp = super::scratch_filled(len, None, wave_alloc);
    let mut elide_switch_default = super::scratch_filled(len, false, wave_alloc);

    for b in 0..blocks {
        let b32 = to_u32(b);
        if !dom.is_reachable(b32) {
            continue;
        }
        for inst in view.block(Block(b32)) {
            let op = view.op(inst);
            if op == Op::Icmp {
                let at = to_idx(at_u32(view.data, inst));
                let Some(cond) = IntCond::from_word(at_u32(view.extra, at)) else {
                    continue;
                };
                let lhs = to_idx(at_u32(view.extra, at + 1));
                let rhs = to_idx(at_u32(view.extra, at + 2));
                let eval_pair = if let Some((k, is_ptr)) = const_zero_or_int(&view, rhs) {
                    eval_semantic_icmp(
                        at_bool(&val_non_zero, lhs),
                        val_range.get(lhs).copied().flatten(),
                        cond,
                        k,
                        is_ptr,
                    )
                } else if let Some((k, is_ptr)) = const_zero_or_int(&view, lhs) {
                    eval_semantic_icmp(
                        at_bool(&val_non_zero, rhs),
                        val_range.get(rhs).copied().flatten(),
                        cond.swap(),
                        k,
                        is_ptr,
                    )
                } else {
                    None
                };
                if let Some((res, kind)) = eval_pair {
                    set_at(&mut folded_icmp, inst, Some(res));
                    match kind {
                        FoldKind::NonZero => stats.nonzero_guards_elided += 1,
                        FoldKind::Range => stats.range_checks_elided += 1,
                    }
                }
            } else if op == Op::Switch {
                let at = to_idx(at_u32(view.data, inst));
                let scrutinee = to_idx(at_u32(view.extra, at));
                let def_blk = at_u32(view.extra, at + 1);
                if is_unreachable_only_block(&view, def_blk) {
                    continue;
                }
                if let Some((lo, hi)) = val_range.get(scrutinee).copied().flatten() {
                    if switch_covers_range(&view, inst, lo, hi, wave_alloc) {
                        set_at(&mut elide_switch_default, inst, true);
                        stats.switch_defaults_elided += 1;
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Phase 3: Summarize memory and call eligibility once, then plan LICM.
    // -------------------------------------------------------------------------
    let mut effects = super::scratch_filled(len, Effect::Other, wave_alloc);
    let mut writes = super::scratch_filled(blocks, false, wave_alloc);
    let mut call_count = 0usize;
    for &b in &dom.rpo {
        for inst in view.block(Block(b)) {
            let kind = effect(&view, inst, &is_pure_callee);
            set_at(&mut effects, inst, kind);
            match kind {
                Effect::Write => set_at(&mut writes, to_idx(b), true),
                Effect::Other => {}
                Effect::MemoryCall | Effect::ValueCall | Effect::TotalValueCall => call_count += 1,
            }
        }
    }

    let mut hoist_into = super::scratch_vec::<crate::GuardedVec<u32>>(blocks, wave_alloc);
    for _ in 0..blocks {
        {
            hoist_into.push(super::scratch_vec(0, wave_alloc))
        };
    }
    let mut effective_block = { alloc::vec::Vec::with_capacity(len) };
    for v in 0..len {
        {
            effective_block.push(def_block_of(&view, &block_of, v))
        };
    }
    let mut hoisted = super::scratch_filled(len, false, wave_alloc);
    let mut parent = super::scratch_filled(blocks, NONE, wave_alloc);
    let mut members = super::scratch_vec::<u32>(0, wave_alloc);
    // Reverse RPO visits inner headers first. A natural loop's reachable
    // predecessors below the header are dominated by the header: any bypass
    // would also reach its latch without going through the header.
    for &header in dom.rpo.iter().rev() {
        if call_count == 0 {
            break;
        }
        let h = to_idx(header);
        let mut outside = NONE;
        let mut has_latch = false;
        for &p in dom.preds(header) {
            if dom.dominates(header, p) {
                has_latch = true;
            } else if outside == NONE {
                outside = p;
            } else {
                outside = NONE;
                break;
            }
        }
        if !has_latch || outside == NONE || !dom.strictly_dominates(outside, header) {
            continue;
        }
        let pre_term = view.terminator(Block(outside));
        if view.op(pre_term) != Op::Jump {
            continue;
        }

        members.clear();
        {
            members.push(header)
        };
        let mut cursor = 0;
        let mut loop_writes = at_bool(&writes, h);
        while cursor < members.len() {
            let b = at_u32(&members, cursor);
            cursor += 1;
            for &p in dom.preds(b) {
                if b == header && p == outside {
                    continue;
                }
                let member = loop_representative(&mut parent, p);
                if member != header {
                    set_at(&mut parent, to_idx(member), header);
                    loop_writes |= at_bool(&writes, to_idx(member));
                    {
                        members.push(member)
                    };
                }
            }
        }
        set_at(&mut writes, h, loop_writes);

        // Before a trap or side effect the header executes unconditionally.
        // Elsewhere only verified total value calls can move. Testing dominance
        // at the destination also excludes every definition still in the loop.
        for &b in members.as_slice() {
            let mut unconditional = b == header;
            for inst in view.block(Block(b)) {
                if at_bool(&hoisted, inst) {
                    continue;
                }
                let &kind = effects
                    .get(inst)
                    .ok_or(SimplifyError::Refused { inst, what: "missing call effect" })?;
                if matches!(kind, Effect::Other | Effect::Write) {
                    if kind == Effect::Write || op_may_trap_or_diverge(view.op(inst)) {
                        unconditional = false;
                    }
                    continue;
                }
                if !unconditional && kind != Effect::TotalValueCall {
                    continue;
                }
                if loop_writes && kind == Effect::MemoryCall {
                    unconditional = false;
                    continue;
                }
                let at = to_idx(at_u32(view.data, inst));
                let argc = to_idx(at_u32(view.extra, at + 2));
                let invariant = (0..argc).all(|k| {
                    let arg = to_idx(at_u32(view.extra, at + 3 + k));
                    let def = at_u32(&effective_block, arg);
                    if def == outside {
                        at_bool(&hoisted, arg) || arg < pre_term
                    } else {
                        dom.dominates(def, outside)
                    }
                });
                if !invariant {
                    unconditional = false;
                    continue;
                }
                set_at(&mut hoisted, inst, true);
                set_at(&mut effective_block, inst, outside);
                let dest = hoist_into
                    .get_mut(to_idx(outside))
                    .ok_or(SimplifyError::Refused { inst, what: "invalid hoist destination" })?;
                {
                    dest.push(to_u32(inst))
                };
            }
        }
    }

    // Phase 4: GVN in final definition order. CfgAnalysis::dominates uses
    // Euler timestamps. Pop sibling scopes once, irrespective of tree depth.
    // Hash collisions always require an exact signature and argument check.
    let mut alias = super::scratch_filled(len, NONE, wave_alloc);
    let mut removed = super::scratch_filled(len, false, wave_alloc);
    let mut heads = super::scratch_filled(call_count.max(1), NONE, wave_alloc);
    let mut active = super::scratch_vec::<AvailableCall>(0, wave_alloc);
    let mut dstack = super::scratch_vec::<u32>(0, wave_alloc);
    if call_count != 0 {
        {
            dstack.push(0)
        };
    }
    while let Some(b) = dstack.pop() {
        for &child in dom.dom_children(b).iter().rev() {
            {
                dstack.push(child)
            };
        }
        while let Some(entry) = active.last() {
            if dom.dominates(entry.block, b) {
                break;
            }
            set_at(&mut heads, entry.bucket, entry.previous);
            let _ = active.pop();
        }

        let range = view.block(Block(b));
        let mut memory_start = to_u32(range.start);
        // Only a Jump can receive hoists. It has no memory effect or result,
        // so processing the insertions after it is equivalent to just before.
        let original = range.filter(|&i| !at_bool(&hoisted, i));
        let inserted = hoist_into
            .get(to_idx(b))
            .ok_or(SimplifyError::Refused {
                inst: to_idx(memory_start),
                what: "invalid dominator block",
            })?
            .iter()
            .copied()
            .map(to_idx);
        for inst in original.chain(inserted) {
            let span = match effects
                .get(inst)
                .copied()
                .ok_or(SimplifyError::Refused { inst, what: "missing call effect" })?
            {
                Effect::Write => {
                    memory_start = to_u32(inst);
                    continue;
                }
                Effect::Other => continue,
                Effect::MemoryCall => memory_start,
                Effect::ValueCall | Effect::TotalValueCall => NONE,
            };
            let bucket = call_bucket(&view, inst, &alias, span, heads.len());
            let head = at_u32(&heads, bucket);
            let mut link = head;
            // Keep the call on probe exhaustion, even for adversarial collisions.
            for _ in 0..16 {
                if link == NONE {
                    break;
                }
                let entry = active
                    .get(to_idx(link))
                    .ok_or(SimplifyError::Refused { inst, what: "invalid available call link" })?;
                if entry.span == span
                    && same_call_signature_and_args(&view, to_idx(entry.inst), inst, &alias)
                {
                    set_at(&mut alias, inst, entry.inst);
                    set_at(&mut removed, inst, true);
                    stats.pure_calls_deduped += 1;
                    break;
                }
                link = entry.previous;
            }
            if !at_bool(&removed, inst) {
                set_at(&mut heads, bucket, to_u32(active.len()));
                let call =
                    AvailableCall { inst: to_u32(inst), block: b, span, bucket, previous: head };
                {
                    active.push(call)
                };
                if at_bool(&hoisted, inst) {
                    stats.pure_calls_hoisted += 1;
                }
            }
        }
    }

    let any_change = stats.nonzero_guards_elided > 0
        || stats.range_checks_elided > 0
        || stats.switch_defaults_elided > 0
        || stats.pure_calls_deduped > 0
        || stats.pure_calls_hoisted > 0;
    if !any_change {
        return Ok(SemProofOutput { func: view.to_func_in(alloc), stats });
    }

    // -------------------------------------------------------------------------
    // Phase 5: Rebuild `Func<A>` with folded `Icmp`s, elided `Switch` defaults,
    // removed duplicate calls, and hoisted loop-invariant pure calls.
    // -------------------------------------------------------------------------
    let mut func = view.to_func_in(alloc);
    func.ops.clear();
    func.flags.clear();
    func.tys.clear();
    func.data.clear();
    func.extra.clear();
    func.attrs.clear();
    func.locs.clear();
    func.block_starts.clear();
    func.block_kinds.clear();

    let need_cold_unreach = stats.switch_defaults_elided > 0;
    let cold_unreach_blk = to_u32(blocks);

    let mut val_map = super::scratch_filled(len, NONE, wave_alloc);
    let mut val_fixups = super::scratch_vec::<ValFixup>(0, wave_alloc);
    // Resolve aliases before deferring a use so the fixup names the surviving definition.
    let mut copy = |inst: usize, val_map: &[u32], func: &mut Func<A>, edges: EdgeEdit<'_>| {
        copy_recording_fixups(
            &view,
            inst,
            |v| EmitVal::resolve(val_map, resolve_alias(&alias, v)),
            None,
            func,
            |fix| val_fixups.push(fix),
            edges,
        )
    };

    for b in 0..blocks {
        let b32 = to_u32(b);
        func.block_starts.push(to_u32(func.ops.len()));
        func.block_kinds.push(at_u8(view.block_kinds, b));
        let range = view.block(Block(b32));
        let term = range.end - 1;

        for inst in range {
            // Emit any calls hoisted into `b` right before `b`'s terminator.
            if inst == term {
                if let Some(hb) = hoist_into.get(b) {
                    for &h_inst in hb.as_slice() {
                        let hi = to_idx(h_inst);
                        if at_bool(&removed, hi) {
                            continue;
                        }
                        let new_idx = copy(hi, &val_map, &mut func, EdgeEdit::Keep);
                        set_at(&mut val_map, hi, new_idx);
                    }
                }
            }

            if at_bool(&removed, inst) || at_bool(&hoisted, inst) {
                continue;
            }

            if let Some(res) = folded_icmp.get(inst).copied().flatten() {
                let idx = to_u32(func.ops.len());
                func.ops.push(Op::Iconst.to_byte());
                func.flags.push(0);
                func.tys.push(Ty::I1.0);
                func.data.push(u32::from(res));
                func.attrs.push(0);
                func.locs.push(at_u32(view.locs, inst));
                set_at(&mut val_map, inst, idx);
                continue;
            }

            let edges = if at_bool(&elide_switch_default, inst) {
                // Only the default edge changes. The cold unreachable block takes no parameters.
                EdgeEdit::Redirect { ordinal: 0, block: cold_unreach_blk, drop_args: true }
            } else {
                EdgeEdit::Keep
            };
            let mapped = copy(inst, &val_map, &mut func, edges);
            set_at(&mut val_map, inst, mapped);
        }
    }

    if need_cold_unreach {
        func.block_starts.push(to_u32(func.ops.len()));
        func.block_kinds.push(BlockKind::Cold.to_byte());
        func.ops.push(Op::Unreachable.to_byte());
        func.flags.push(0);
        func.tys.push(Ty::NONE.0);
        func.data.push(0);
        func.attrs.push(0);
        func.locs.push(0);
    }

    apply_fixups_with(&mut func, &val_map, &val_fixups, |fix| SimplifyError::Refused {
        inst: to_idx(fix.old_val()),
        what: "unresolved value reference after semantic proof rewrite",
    })?;

    crate::verify::verify_in(func.view(), func.allocator()).map_err(SimplifyError::Verify)?;
    let cleaned = dead(func.view(), alloc)?;
    crate::verify::verify_in(cleaned.view(), cleaned.allocator()).map_err(SimplifyError::Verify)?;
    Ok(SemProofOutput { func: cleaned, stats })
}

#[cfg(test)]
mod tests {
    use alloc::alloc::Global;
    use core::cell::Cell;

    use super::{ParamProof, apply_semantic_proofs, to_idx};
    use crate::simplify::sound_tests::{must_ok, must_some_msg};
    use crate::{
        Block, Flags, Func, IntCond, Op, Ty, View,
        builder::{Builder, Full, Param, Variadic},
        eval::{self, Bodies, BodyId, Outcome, Val},
        func::{BlockKind, Conv, ParamKind, RefId, RefKind},
    };

    #[test]
    fn reject_empty_and_malformed_suspending_bodies_before_proof_extraction() {
        let mut b = Builder::<alloc::alloc::Global, Full>::new_in(64, alloc::alloc::Global);
        let sig = b.sig(Conv::C, Variadic::No, &[Param::of(Ty::PTR)], &[]);
        b.set_signature(sig);
        let [entry, resume, cancel] = [(); 3].map(|_| b.create_block(BlockKind::Normal));
        b.begin(entry);
        let _state = b.param(Ty::PTR);
        b.suspend(0, resume, cancel, &[]);
        b.begin(resume);
        b.ret(&[]);
        b.begin(cancel);
        b.cancelled();
        let mut malformed = must_ok(b.finish_checked());
        let empty = Func::new_in(malformed.head, alloc::alloc::Global);
        malformed.head.sig = u32::MAX;
        for view in [empty.view(), malformed.view()] {
            assert!(matches!(
                apply_semantic_proofs(view, &[], |_| false, alloc::alloc::Global),
                Err(super::SimplifyError::Verify(_))
            ));
            assert!(matches!(
                super::apply_semantic_proofs_auto(view, alloc::alloc::Global),
                Err(super::SimplifyError::Verify(_))
            ));
        }
    }

    #[test]
    fn nonzero_and_enum_range_eliminate_guards_and_make_switch_exhaustive() {
        // Function taking `(nz: i64 [NonZero], tag: i8 [0..=3]) -> i64`:
        //   if nz == 0 { trap(1); }
        //   let q = 100 / nz;
        //   let tag64 = zext tag as i64;
        //   if tag64 > 3 { trap(2); }
        //   Cases 0..=3 add 10, 20, 30 or 40 to q. The default traps.
        let mut b = Builder::<alloc::alloc::Global, Full>::new_in(64, alloc::alloc::Global);
        let sig = b.sig(
            Conv::C,
            Variadic::No,
            &[Param::of(Ty::I64), Param::of(Ty::I8)],
            &[Param::of(Ty::I64)],
        );
        b.set_signature(sig);
        let [entry, trap_zero, after_div, trap_range, do_switch, arm0, arm1, arm2, arm3, arm_def] =
            [(); 10].map(|_| b.create_block(BlockKind::Normal));

        b.begin(entry);
        let nz = b.param(Ty::I64);
        let tag = b.param(Ty::I8);
        let z64 = b.iconst(Ty::I64, 0);
        let is_zero = b.icmp(IntCond::Eq, nz, z64);
        b.br(Flags::NONE, is_zero, (trap_zero, &[]), (after_div, &[]));

        b.begin(trap_zero);
        b.trap(1);

        b.begin(after_div);
        let k100 = b.iconst(Ty::I64, 100);
        let q = b.binary(Op::Udiv, Flags::NONE, k100, nz);
        let tag64 = b.convert(Op::Zext, Flags::NONE, Ty::I64, tag);
        let k3 = b.iconst(Ty::I64, 3);
        let oob = b.icmp(IntCond::Ugt, tag64, k3);
        b.br(Flags::NONE, oob, (trap_range, &[]), (do_switch, &[]));

        b.begin(trap_range);
        b.trap(2);

        b.begin(do_switch);
        b.switch(
            tag64,
            (arm_def, &[]),
            &[(0, (arm0, &[])), (1, (arm1, &[])), (2, (arm2, &[])), (3, (arm3, &[]))],
        );

        b.begin(arm0);
        let k10 = b.iconst(Ty::I64, 10);
        let r0 = b.binary(Op::Add, Flags::NONE, q, k10);
        b.ret(&[r0]);

        b.begin(arm1);
        let k20 = b.iconst(Ty::I64, 20);
        let r1 = b.binary(Op::Add, Flags::NONE, q, k20);
        b.ret(&[r1]);

        b.begin(arm2);
        let k30 = b.iconst(Ty::I64, 30);
        let r2 = b.binary(Op::Add, Flags::NONE, q, k30);
        b.ret(&[r2]);

        b.begin(arm3);
        let k40 = b.iconst(Ty::I64, 40);
        let r3 = b.binary(Op::Add, Flags::NONE, q, k40);
        b.ret(&[r3]);

        b.begin(arm_def);
        b.trap(3);

        let func = must_ok(b.finish_checked());

        let proofs = [
            ParamProof { param_idx: 0, non_zero: true, range: None, no_alias: false },
            ParamProof { param_idx: 1, non_zero: false, range: Some((0, 3)), no_alias: false },
        ];
        let out =
            must_ok(apply_semantic_proofs(func.view(), &proofs, |_| false, alloc::alloc::Global));

        assert_eq!(out.stats.nonzero_guards_elided, 1, "NonZero guard must be elided");
        assert_eq!(out.stats.range_checks_elided, 1, "enum range check must be elided");
        assert_eq!(
            out.stats.switch_defaults_elided, 1,
            "4-case enum switch default must become Unreachable"
        );

        let ov = out.func.view();
        assert!(
            !(0..ov.len()).any(|i| ov.op(i) == Op::Trap),
            "all div-by-zero, range, and default traps must be eliminated"
        );

        // Verify the surviving `Op::Switch`'s default points to a `BlockKind::Cold` `Unreachable`-only block.
        let sw_inst =
            must_some_msg((0..ov.len()).find(|&i| ov.op(i) == Op::Switch), "switch remains");
        let def_blk = ov.extra[to_idx(ov.data[sw_inst]) + 1];
        assert_eq!(ov.block_kind(Block(def_blk)), BlockKind::Cold);
        let def_range = ov.block(Block(def_blk));
        assert_eq!(def_range.len(), 1);
        assert_eq!(ov.op(def_range.start), Op::Unreachable);

        // Semantic equivalence verified via `eval::run_in` across valid inputs.
        for &nz_v in &[1u128, 2, 4, 5, 10, 25] {
            for tag_v in 0u128..=3 {
                let Outcome::Returned(orig) = must_ok(eval::run_in(
                    func.view(),
                    &[Val::Int(nz_v), Val::Int(tag_v)],
                    10_000,
                    alloc::alloc::Global,
                )) else {
                    panic!("orig did not return");
                };
                let Outcome::Returned(opt) = must_ok(eval::run_in(
                    ov,
                    &[Val::Int(nz_v), Val::Int(tag_v)],
                    10_000,
                    alloc::alloc::Global,
                )) else {
                    panic!("opt did not return");
                };
                assert_eq!(orig, opt, "mismatch for nz={nz_v}, tag={tag_v}");
            }
        }
    }

    #[test]
    fn callback_approved_sret_invalidates_pointer_reads() {
        let mut b = Builder::<alloc::alloc::Global, Full>::new_in(64, alloc::alloc::Global);
        let ptr = Param::of(Ty::PTR);
        let read_sig = b.sig(Conv::C, Variadic::No, &[ptr], &[Param::of(Ty::I64)]);
        b.set_signature(read_sig);
        let sret = Param { kind: ParamKind::Sret, ..ptr };
        let write_sig = b.sig(Conv::C, Variadic::No, &[sret], &[]);
        let reader = b.reference(RefKind::Func, 0);
        let writer = b.reference(RefKind::Func, 1);
        let entry = b.create_block(BlockKind::Normal);
        b.begin(entry);
        let p = b.param(Ty::PTR);
        let before = b.call(Flags::NONE, reader, read_sig, &[p]);
        b.call(Flags::NONE, writer, write_sig, &[p]);
        let after = b.call(Flags::NONE, reader, read_sig, &[p]);
        let delta = b.binary(Op::Sub, Flags::NONE, after, before);
        b.ret(&[delta]);
        let caller = must_ok(b.finish_checked());
        let out =
            must_ok(apply_semantic_proofs(caller.view(), &[], |_| true, alloc::alloc::Global));
        assert_eq!(out.stats.pure_calls_deduped, 0);
    }

    #[test]
    fn pure_call_gvn_and_licm_hoist_out_of_loop() {
        const ROOT: BodyId = BodyId([1; 32]);
        const PURE_F: BodyId = BodyId([2; 32]);

        // Pure callee `f(x: i64) -> i64 = x * 3 + 7`.
        let mut fb = Builder::<alloc::alloc::Global, Full>::new_in(64, alloc::alloc::Global);
        let f_sig = fb.sig(Conv::C, Variadic::No, &[Param::of(Ty::I64)], &[Param::of(Ty::I64)]);
        fb.set_signature(f_sig);
        let f_entry = fb.create_block(BlockKind::Normal);
        fb.begin(f_entry);
        let fx = fb.param(Ty::I64);
        let k3 = fb.iconst(Ty::I64, 3);
        let k7 = fb.iconst(Ty::I64, 7);
        let mul = fb.binary(Op::Mul, Flags::NONE, fx, k3);
        let res = fb.binary(Op::Add, Flags::NONE, mul, k7);
        fb.ret(&[res]);
        let pure_f = must_ok(fb.finish_checked());

        // Caller `caller(x: i64, n: i64) -> i64` (rotated loop with preheader guard `0 < n`):
        //   let mut acc = 0;
        //   if 0 < n {
        //       // preheader -> do-while header:
        //       do {
        //           let a = f(x);
        //           let b = f(x);
        //           acc += a + b;
        //           i += 1;
        //       } while i < n;
        //   }
        //   acc
        let mut cb = Builder::<alloc::alloc::Global, Full>::new_in(64, alloc::alloc::Global);
        let c_sig = cb.sig(
            Conv::C,
            Variadic::No,
            &[Param::of(Ty::I64), Param::of(Ty::I64)],
            &[Param::of(Ty::I64)],
        );
        cb.set_signature(c_sig);
        let callee_sig =
            cb.sig(Conv::C, Variadic::No, &[Param::of(Ty::I64)], &[Param::of(Ty::I64)]);
        let f_ref = cb.reference(RefKind::Func, 0);
        let [entry, preheader, header, exit] = [(); 4].map(|_| cb.create_block(BlockKind::Normal));

        cb.begin(entry);
        let x = cb.param(Ty::I64);
        let n = cb.param(Ty::I64);
        let zero = cb.iconst(Ty::I64, 0);
        let has_trips = cb.icmp(IntCond::Ult, zero, n);
        cb.br(Flags::NONE, has_trips, (preheader, &[]), (exit, &[zero]));

        cb.begin(preheader);
        cb.jump((header, &[zero, zero]));

        cb.begin(header);
        let i = cb.param(Ty::I64);
        let acc = cb.param(Ty::I64);
        let c1 = cb.call(Flags::NONE, f_ref, callee_sig, &[x]);
        let c2 = cb.call(Flags::NONE, f_ref, callee_sig, &[x]);
        let pair = cb.binary(Op::Add, Flags::NONE, c1, c2);
        let acc2 = cb.binary(Op::Add, Flags::NONE, acc, pair);
        let one = cb.iconst(Ty::I64, 1);
        let i2 = cb.binary(Op::Add, Flags::NONE, i, one);
        let keep = cb.icmp(IntCond::Ult, i2, n);
        cb.br(Flags::NONE, keep, (header, &[i2, acc2]), (exit, &[acc2]));

        cb.begin(exit);
        let out_acc = cb.param(Ty::I64);
        cb.ret(&[out_acc]);

        let caller = must_ok(cb.finish_checked());

        let out = must_ok(apply_semantic_proofs(
            caller.view(),
            &[],
            |r| r == f_ref.0,
            alloc::alloc::Global,
        ));
        assert_eq!(out.stats.pure_calls_deduped, 1, "duplicate pure call must be deduped by GVN");
        assert_eq!(
            out.stats.pure_calls_hoisted, 1,
            "loop-invariant pure call must be hoisted to preheader"
        );

        let ov = out.func.view();
        let mut calls = (0..ov.len()).filter(|&k| ov.op(k) == Op::Call);
        let call = must_some_msg(calls.next(), "one pure call must remain");
        assert_eq!(calls.next(), None, "exactly one pure call must remain");
        assert!(
            ov.block(Block(1)).contains(&call),
            "surviving pure call must be hoisted into preheader"
        );

        // Verify via `eval::run_calls_in` that values match AND `f(x)` runs 0 times for n=0, ONCE for n>0!
        struct CountingBodies<'a> {
            pure_f: &'a Func<alloc::alloc::Global>,
            calls: Cell<u32>,
        }
        impl Bodies for CountingBodies<'_> {
            fn callee(&self, from: BodyId, reference: RefId) -> Option<(BodyId, View<'_>)> {
                if from == ROOT && reference == RefId(0) {
                    self.calls.set(self.calls.get() + 1);
                    Some((PURE_F, self.pure_f.view()))
                } else {
                    None
                }
            }
        }

        for &(xv, nv) in &[(10u128, 0u128), (10, 5), (4, 8), (0, 3), (7, 1)] {
            let orig_bodies = CountingBodies { pure_f: &pure_f, calls: Cell::new(0) };
            let Outcome::Returned(orig_ret) = must_ok(eval::run_calls_in(
                caller.view(),
                ROOT,
                &[Val::Int(xv), Val::Int(nv)],
                100_000,
                &orig_bodies,
                alloc::alloc::Global,
            )) else {
                panic!("orig did not return");
            };
            assert_eq!(
                u128::from(orig_bodies.calls.get()),
                2 * nv,
                "orig must execute f(x) 2*N times"
            );

            let opt_bodies = CountingBodies { pure_f: &pure_f, calls: Cell::new(0) };
            let Outcome::Returned(opt_ret) = must_ok(eval::run_calls_in(
                ov,
                ROOT,
                &[Val::Int(xv), Val::Int(nv)],
                100_000,
                &opt_bodies,
                alloc::alloc::Global,
            )) else {
                panic!("opt did not return");
            };
            assert_eq!(opt_ret, orig_ret, "hoisted result mismatch for x={xv}, n={nv}");
            let want_calls = if nv == 0 { 0 } else { 1 };
            assert_eq!(
                opt_bodies.calls.get(),
                want_calls,
                "hoisted loop must execute f(x) {want_calls} time(s)"
            );
        }
    }
}
