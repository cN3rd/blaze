//! Integer arithmetic in safe Blaze bodies. ZIR expression ids are postorder, so a
//! successful proof can feed later operations without a second expression walk.
//! Only immutable by-value bindings inherit initializer facts. A mutable binding
//! may have changed through an alias, loop or branch before its next use.

use blaze_air::checked_arith::{
    CheckedArithEntry, CheckedArithInsertError, CheckedArithOp, CheckedArithTable, IntInterval,
    IntKind, IntVal, OverflowWitness, ProvenNoOverflowToken, TargetPtrBits, prove_no_overflow_for_expr,
};
use blaze_own::{Alloc, DropWith, cap::Vec};

use crate::body::{BinOp, Expr, Lit, Pat, Stmt, UnOp};
use crate::diag::{About, At, DiagCode};
use crate::error::{CheckError, Malformed, Stop, table_alloc};
use crate::expr_buckets::ExprArchetype;
use crate::ids::{ExprId, IntTy, Name, UintTy};
use crate::machine::Machine;
use crate::ty::{Ty, TyList, TyView, TypeCtx};
use crate::world::World;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckedArithPolicy {
    /// Retain a runtime check whenever the interval proof fails.
    #[default]
    RecordAndWitness,
    /// Also require a static proof at every implicit arithmetic site.
    DenyUnproved,
}

/// Explicit traps have no failed interval proof (for example, strict_pow).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithmeticWitness {
    Overflow(OverflowWitness),
    Explicit { name: Name, kind: IntKind },
}

#[blaze::linear]
pub struct CheckedArithReport {
    pub table: CheckedArithTable,
    pub witnesses: Vec<(ExprId, ArithmeticWitness)>,
}

impl CheckedArithReport {
    pub const fn new() -> Self {
        Self { table: CheckedArithTable::new(), witnesses: Vec::new() }
    }
}

impl DropWith<Alloc<'_>> for CheckedArithReport {
    #[blaze::consumes]
    fn drop_with(self, alloc: Alloc<'_>) {
        self.table.drop_with(alloc);
        self.witnesses.drop_with(alloc);
    }
}

fn is_trapping_explicit_method_name(name: Name) -> bool {
    use blaze_air::checked_arith::TRAPPING_EXPLICIT_METHODS;

    // Method calls already carry interned names. Hash AIR's spellings once at compile time.
    const NAMES: [Name; TRAPPING_EXPLICIT_METHODS.len()] = {
        let mut names = [Name(0); TRAPPING_EXPLICIT_METHODS.len()];
        let mut slots: &mut [Name] = &mut names;
        let mut methods = TRAPPING_EXPLICIT_METHODS;
        while let (Some((slot, tail)), Some((&spelling, rest))) =
            (slots.split_first_mut(), methods.split_first())
        {
            *slot = Name::of(spelling);
            slots = tail;
            methods = rest;
        }
        names
    };
    NAMES.contains(&name)
}

fn operation(op: BinOp) -> Option<CheckedArithOp> {
    use CheckedArithOp::{Add, Div, Mul, Rem, Shl, Shr, Sub};
    Some(match op {
        BinOp::Add => Add,
        BinOp::Sub => Sub,
        BinOp::Mul => Mul,
        BinOp::Div => Div,
        BinOp::Rem => Rem,
        BinOp::Shl => Shl,
        BinOp::Shr => Shr,
        BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::And | BinOp::Or
        | BinOp::Eq | BinOp::Ne | BinOp::Le | BinOp::Lt | BinOp::Ge | BinOp::Gt => return None,
    })
}

// A canonical range can straddle the numeric boundary (zero for unsigned
// integers, the sign bit for signed integers). At most one pair splits there.
const MAX_INTERVALS: usize = crate::portable::MAX_PATTERN_RANGES + 1;

/// Recorded in expression order, only for builtin unsigned operations.
#[derive(Clone, Copy)]
pub(super) struct StrictDecrease {
    expr: ExprId,
    local: crate::ids::PatId,
}

impl StrictDecrease {
    pub(super) fn proves(facts: &[Self], expr: ExprId, local: crate::ids::PatId) -> bool {
        facts.binary_search_by_key(&expr, |fact| fact.expr)
            .is_ok_and(|i| facts.get(i).is_some_and(|fact| fact.local == local))
    }
}

#[derive(Clone, Copy)]
enum Parent {
    Root,
    Unique(ExprId),
    Shared,
}

fn hull(a: IntInterval, b: IntInterval) -> IntInterval {
    IntInterval { lo: a.lo.min(b.lo), hi: a.hi.max(b.hi) }
}

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, '_, W, C> {
    fn arithmetic_kind(&mut self, ty: Ty) -> Option<IntKind> {
        let view = self.view(ty);
        let base = if let TyView::Pat(t, _) = view { self.view(t) } else { view };
        Self::integer_kind(base)
    }

    fn integer_kind(base: TyView) -> Option<IntKind> {
        if let TyView::Int(i) = base {
            Some(match i {
                IntTy::I8 => IntKind::I8,
                IntTy::I16 => IntKind::I16,
                IntTy::I32 => IntKind::I32,
                IntTy::I64 => IntKind::I64,
                IntTy::I128 => IntKind::I128,
                IntTy::Isize => IntKind::Isize,
                IntTy::Bits(w) => IntKind::SignedBits(u16::from(w.get())),
            })
        } else if let TyView::Uint(u) = base {
            Some(match u {
                UintTy::U8 => IntKind::U8,
                UintTy::U16 => IntKind::U16,
                UintTy::U32 => IntKind::U32,
                UintTy::U64 => IntKind::U64,
                UintTy::U128 => IntKind::U128,
                UintTy::Usize => IntKind::Usize,
                UintTy::Bits(w) => IntKind::UnsignedBits(u16::from(w.get())),
            })
        } else {
            None
        }
    }

    // An odd number of const-set members plus the Never tag also has even length.
    fn range_endpoint_count(&self, list: TyList) -> Option<u32> {
        let n = self.ty.list_len(list);
        (n >= 2 && n % 2 == 0
            && matches!(self.ty.view(self.ty.list_get(list, 0)), TyView::ConstValue { .. }))
            .then_some(n)
    }

    pub(super) fn arithmetic_base(&mut self, op: BinOp, t: Ty) -> Ty {
        if self.body.blaze_edition.is_some_and(edition::BlazeEdition::is_blaze_safe_by_default)
            && operation(op).is_some()
            && let TyView::Pat(base, list) = self.view(t)
            && self.range_endpoint_count(list).is_some()
            && self.arithmetic_kind(t).is_some()
        {
            return base;
        }
        t
    }

    /// Decode canonical endpoint pairs in numeric order, including high u128
    /// values that cannot be represented in the signed index-pattern decoder.
    fn arithmetic_ranges<'s>(
        &mut self, ty: Ty, kind: IntKind, buf: &'s mut [IntInterval],
    ) -> Result<&'s [IntInterval], CheckError> {
        let TyView::Pat(_, list) = self.view(ty) else { return Ok(&[]) };
        let Some(n) = self.range_endpoint_count(list) else { return Ok(&[]) };
        let width = if matches!(kind, IntKind::Isize | IntKind::Usize)
            && self.target_ptr_bits == Some(TargetPtrBits::Bits32) { 32 } else { kind.bit_width() };
        if !(1..=128).contains(&width) {
            return Ok(&[]);
        }
        let shift = 128 - width;
        // Flip the sign bit so unsigned ranks follow numeric order. This lets
        // us test adjacency across zero and up to u128::MAX without overflow.
        let mask = u128::MAX >> shift;
        let sign = if kind.is_signed() { 1_u128 << (width - 1) } else { 0 };
        let rank = |bits: u128| -> Option<u128> {
            if bits > mask {
                let raw = i128::from_ne_bytes(bits.to_ne_bytes());
                if !kind.is_signed() || raw != (raw << shift) >> shift {
                    return None;
                }
            }
            Some((bits & mask) ^ sign)
        };
        let decode = |rank: u128| -> IntVal {
            let bits = rank ^ sign;
            if kind.is_signed() {
                let raw = i128::from_ne_bytes(bits.to_ne_bytes());
                ((raw << shift) >> shift).into()
            } else {
                bits.into()
            }
        };
        let limit = CheckError::Limit(crate::error::Limit::PatternRanges);
        let mut ranks = [(0_u128, 0_u128); crate::portable::MAX_PATTERN_RANGES];
        let pairs = usize::try_from(n / 2).map_err(|_| limit)?;
        let ranks = ranks.get_mut(..pairs).ok_or(limit)?;
        for (slot, i) in ranks.iter_mut().zip((0..n).step_by(2)) {
            let a = self.ty.list_get(list, i);
            let b = self.ty.list_get(list, i + 1);
            let TyView::ConstValue { bits: start, .. } = self.view(a) else { return Ok(&[]) };
            let TyView::ConstValue { bits: end, .. } = self.view(b) else { return Ok(&[]) };
            let Some((lo, hi)) = rank(start).zip(rank(end)) else { return Ok(&[]) };
            *slot = (lo, hi);
        }
        let (runs, count) = crate::portable::canonical_ranges(width, ranks)?;
        let mut used = count;
        for (i, &(lo, hi)) in runs.get(..count).ok_or(limit)?.iter().enumerate() {
            // Canonicalization puts the only wrapping run first. Send its
            // high half to the end to keep the linear intervals sorted.
            let start = if lo > hi {
                *buf.get_mut(count).ok_or(limit)? = IntInterval { lo: decode(lo), hi: decode(mask) };
                used += 1;
                0
            } else { lo };
            *buf.get_mut(i).ok_or(limit)? = IntInterval { lo: decode(start), hi: decode(hi) };
        }
        buf.get(..used).ok_or(limit)
    }

    fn arithmetic_refinement(&mut self, ty: Ty, kind: IntKind) -> Result<Option<IntInterval>, CheckError> {
        if !matches!(self.view(ty), TyView::Pat(..)) { return Ok(None) }
        let mut buf = [IntInterval::unsigned(0, 0); MAX_INTERVALS];
        Ok(self.arithmetic_ranges(ty, kind, &mut buf)?.iter().copied().reduce(hull))
    }

    // Only unique parent edges carry branch facts. A shared expression may
    // also execute outside the guarded arm.
    fn index_guard_parents(&self, parents: &mut Vec<Parent>) -> Result<(), Stop> {
        if !self.expr_buckets.has(ExprArchetype::If) { return Ok(()) }
        let body = self.body;
        let alloc = self.alloc;
        ({ parents.try_resize(body.exprs.len(), Parent::Root, alloc) }).map_err(table_alloc)?;
        let mut children = crate::scratch_vec(alloc);
        for (i, &expr) in body.exprs.iter().enumerate() {
            if !self.reached.get(i).copied().ok_or(CheckError::Limit(crate::error::Limit::Table))? {
                continue;
            }
            let parent = ExprId(crate::table_index(i)?);
            children.clear();
            body.children(expr, &mut children, alloc)?;
            for &child in children.iter() {
                let edge = parents.get_mut(child.ix()).ok_or(CheckError::Malformed(Malformed::Expr(child)))?;
                *edge = match *edge {
                    Parent::Root => Parent::Unique(parent),
                    Parent::Unique(_) | Parent::Shared => Parent::Shared,
                };
            }
        }
        Ok(())
    }

    fn guarded_nonzero(&mut self, mut child: ExprId, p: crate::ids::PatId, parents: &[Parent]) -> Result<bool, Stop> {
        if parents.is_empty() || !self.body.params.contains(&p)
            || !matches!(self.body.pat(p)?, Pat::Bind { ann, sub: None, .. }
                if !ann.mutable && ann.by_ref.is_none())
        {
            return Ok(false);
        }
        for _ in 0..parents.len() {
            let Some(&Parent::Unique(parent)) = parents.get(child.ix()) else { return Ok(false) };
            let node = self.body.expr(parent)?;
            if matches!(node, Expr::Closure { .. } | Expr::AsyncBlock { .. }) { return Ok(false) }
            if let Expr::If { cond, then, else_ } = node
                && (then == child || else_ == Some(child))
            {
                let cond = self.unparen(cond)?;
                if let Expr::Binary { op, lhs, rhs } = self.body.expr(cond)? {
                    let on_left = self.measure_local(lhs)? == Some(p);
                    let on_right = self.measure_local(rhs)? == Some(p);
                    let literal = self.measure_literal(if on_left { rhs } else { lhs })?;
                    let strict = on_left && op == BinOp::Gt || on_right && op == BinOp::Lt;
                    let inclusive = on_left && op == BinOp::Ge || on_right && op == BinOp::Le;
                    let excludes_zero = if then == child {
                        strict && literal.is_some() || inclusive && literal.is_some_and(|k| k >= 1)
                            || op == BinOp::Ne && literal == Some(0)
                    } else {
                        op == BinOp::Eq && literal == Some(0)
                    };
                    if (on_left || on_right) && excludes_zero {
                        if let Some((_, args)) = self.last_callee(cond)
                            && !self.operator_settled_builtin(cond, args)?
                        {
                            return Ok(false);
                        }
                        return Ok(true);
                    }
                }
            }
            child = parent;
        }
        Err(CheckError::Limit(crate::error::Limit::Steps).into())
    }

    fn check_integer_op(
        &mut self, e: ExprId, op: CheckedArithOp, lhs: Option<ExprId>, rhs: ExprId,
        facts: &[Option<IntInterval>], parents: &[Parent], descent: &mut Vec<StrictDecrease>,
    ) -> Result<Option<IntInterval>, Stop> {
        if let Some((_, args)) = self.last_callee(e) {
            if !self.operator_settled_builtin(e, args)? {
                return Ok(None);
            }
        }
        let right = self.checked_expr_ty(rhs)?;
        // Unary negation is subtraction from a zero of the operand's type.
        let left = if let Some(id) = lhs { self.checked_expr_ty(id)? } else { right };
        let Some(kind) = self.arithmetic_kind(left) else { return Ok(None) };
        let Some(right_kind) = self.arithmetic_kind(right) else { return Ok(None) };
        // A shift count can have a different width and signedness from its input.
        let target = self.target_ptr_bits;
        if lhs.is_none() {
            if !kind.is_signed() { return Ok(None) }
            // -128i8 is one literal, not a subtraction with an out-of-range
            // operand. Its value still feeds subsequent arithmetic, e.g. -(-128i8).
            let min = if kind == IntKind::Isize && target != Some(TargetPtrBits::Bits64) {
                IntKind::I32.min_i128()
            } else {
                kind.min_i128()
            };
            let literal = self.unparen(rhs)?;
            if matches!(self.body.expr(literal)?, Expr::Lit(Lit::Int(_)))
                && self.body.call_arg_int(literal) == Some(min.unsigned_abs())
            {
                return Ok(Some(IntInterval::signed(min, min)));
            }
        }
        let interval = |id: ExprId, k: IntKind| facts.get(id.ix()).copied().flatten()
            .unwrap_or_else(|| k.full_interval_for_target(target));
        let right_range = interval(rhs, right_kind);
        let mut buf = [IntInterval::unsigned(0, 0); MAX_INTERVALS];
        let mut place = None;
        let mut ranges: &[IntInterval] = &[];
        if matches!(self.body.expr(e)?, Expr::AssignOp { .. })
            && let TyView::Pat(base, _) = self.view(left)
        {
            place = Some(base);
            ranges = self.arithmetic_ranges(left, kind, &mut buf)?;
        }
        // A hull is sound for reads, but would admit writes into a union's gaps.
        // Keep the proof only if every constituent operation succeeds.
        let prove = |input| prove_no_overflow_for_expr(e.0, op, kind, target, input, right_range);
        let contained = |out: IntInterval| ranges.iter().any(|r| r.contains(out.lo) && r.contains(out.hi));
        let mut input = lhs.map_or(IntInterval::signed(0, 0), |id| interval(id, kind));
        // A successful checked subtraction strictly decreases even when the
        // check may trap. Division and shifts additionally need a positive
        // dividend, since zero is a fixed point of both operations.
        if !kind.is_signed() && matches!(self.body.expr(e)?, Expr::Binary { .. })
            && matches!(op, CheckedArithOp::Sub | CheckedArithOp::Div | CheckedArithOp::Shr)
            && let Some(id) = lhs && let Some(p) = self.measure_local(id)?
            && let Some(k) = self.measure_literal(rhs)?
            && k > 0 && k <= right_kind.max_u128()
        {
            let zero = IntVal::from(0_u128);
            if input.lo == zero && input.hi > zero && self.guarded_nonzero(e, p, parents)? {
                input.lo = IntVal::from(1_u128);
            }
            if op == CheckedArithOp::Sub || input.lo > zero && (
                op == CheckedArithOp::Div && k >= 2
                || op == CheckedArithOp::Shr && k < u128::from(kind.bit_width())
            ) {
                ({ let alloc = self.alloc; descent.try_push(StrictDecrease { expr: e, local: p }, alloc) }).map_err(|r| table_alloc(r.why))?;
            }
        }
        let result = match prove(ranges.first().copied().unwrap_or(input)) {
            Ok((token, out)) if ranges.len() > 1 => {
                let malformed = CheckError::Malformed(Malformed::Expr(e));
                let mut proofs = [token; MAX_INTERVALS];
                let proofs = proofs.get_mut(..ranges.len()).ok_or(malformed)?;
                let mut rest = proofs.iter_mut().zip(ranges).skip(1);
                let outputs = rest.try_fold((out, contained(out)), |(acc, fits), (proof, &arm)| {
                    let (next, value) = prove(arm)?;
                    *proof = next;
                    Ok((hull(acc, value), fits && contained(value)))
                });
                match outputs {
                    Ok((values, fits)) => {
                        let combined = ProvenNoOverflowToken::combine_union(proofs).ok_or(malformed)?;
                        Ok((combined, values, fits))
                    }
                    Err(witness) => Err(witness),
                }
            }
            Ok((token, out)) => Ok((token, out, contained(out))),
            Err(witness) => Err(witness),
        };
        let (entry, out, fits) = match result {
            Ok((token, out, fits)) => (Some(CheckedArithEntry::proven(token)), Some(out), fits),
            Err(witness) => {
                ({ let alloc = self.alloc;
                    self.arith_report.value_mut().witnesses.try_push((e, ArithmeticWitness::Overflow(witness)), alloc)
                }).map_err(|r| table_alloc(r.why))?;
                if self.arith_policy == CheckedArithPolicy::DenyUnproved {
                    self.diag(DiagCode::UnprovedIntArithOverflow, At::Expr(e), About::Types {
                        expected: None, found: left, name: Some(Name::of(op.symbol())),
                    });
                }
                (CheckedArithEntry::checked_by_default(e.0, op, kind), None, false)
            }
        };
        if let Some(entry) = entry {
            ({ let alloc = self.alloc; self.arith_report.value_mut().table.try_push(entry, alloc) })
                .map_err(|error| match error {
                    CheckedArithInsertError::Alloc(cause) => table_alloc(cause),
                    CheckedArithInsertError::TargetMismatch => CheckError::Malformed(Malformed::Expr(e)),
                })?;
        }
        if let Some(base) = place && !fits {
            self.diag(DiagCode::PatternNotBase, At::Expr(e), About::types(left, base));
        }
        Ok(out)
    }

    pub(super) fn check_checked_integer_arithmetic(&mut self, descent: &mut Vec<StrictDecrease>) -> Result<(), Stop> {
        let table = CheckedArithTable::new_for_target(self.target_ptr_bits);
        blaze_own::replace_linear(&mut self.arith_report.value_mut().table, table).drop_with(self.alloc);
        if self.expr_buckets.has(ExprArchetype::Binary) || self.expr_buckets.has(ExprArchetype::AssignOp)
            || self.expr_buckets.has(ExprArchetype::Unary)
        {
            self.check_integer_operators(descent)?;
        }
        Ok(())
    }

    /// The effect pass visits each resolved call once to record explicit witnesses,
    /// including in bodies that do not track effect rows.
    pub(super) fn is_trapping_integer_call(&mut self, site: super::named_args::CallSite) -> Result<bool, Stop> {
        use crate::portable::PNode;
        let e = site.call;
        if !self.reached.get(e.ix()).copied().ok_or(CheckError::Malformed(Malformed::Expr(e)))? {
            return Ok(false);
        }
        let expr = self.body.expr(e)?;
        let spelling = if let Expr::MethodCall { name, .. } = expr {
            if !is_trapping_explicit_method_name(name) { return Ok(false) }
            Some(name)
        } else if let Expr::Call { .. } = expr {
            None
        } else {
            return Ok(false);
        };
        let Some(parent) = self.reads.assoc_parent(site.callee)? else { return Ok(false) };
        let name = parent.name;
        if !matches!(parent.kind, crate::world::AssocKind::Fn { self_param: true })
            || !spelling.map_or_else(|| is_trapping_explicit_method_name(name), |n| n == name)
        {
            return Ok(false);
        }
        let Some(header) = self.reads.impl_header(parent.container)? else { return Ok(false) };
        if header.trait_.is_some() { return Ok(false) }
        // Autoderef can resolve a wrapper's call to an inherent integer method.
        let owner = header.types.node(header.self_ty)?;
        let base = if let PNode::Pat(t, _) = owner { header.types.node(t)? } else { owner };
        let kind = if let PNode::Int(i) = base {
            Self::integer_kind(TyView::Int(i))
        } else if let PNode::Uint(u) = base {
            Self::integer_kind(TyView::Uint(u))
        } else {
            None
        };
        let Some(kind) = kind else { return Ok(false) };
        ({ let alloc = self.alloc;
            self.arith_report.value_mut().witnesses.try_push((e, ArithmeticWitness::Explicit { name, kind }), alloc)
        }).map_err(|r| table_alloc(r.why))?;
        Ok(true)
    }

    fn check_integer_operators(&mut self, descent: &mut Vec<StrictDecrease>) -> Result<(), Stop> {
        let body = self.body;
        let mut parents = crate::scratch_vec(self.alloc);
        self.index_guard_parents(&mut parents)?;
        let mut initializers = crate::scratch_vec::<Option<ExprId>>(self.alloc);
        ({ let alloc = self.alloc; initializers.try_resize(body.pats.len(), None, alloc) }).map_err(table_alloc)?;
        for &stmt in body.stmts {
            if let Stmt::Let { pat, init: Some(init), .. } = stmt
                && let Pat::Bind { ann, sub: None, .. } = body.pat(pat)?
                && !ann.mutable && ann.by_ref.is_none()
            {
                *initializers.get_mut(pat.ix()).ok_or(CheckError::Malformed(Malformed::Pat(pat)))? = Some(init);
            }
        }
        let mut facts = crate::scratch_vec::<Option<IntInterval>>(self.alloc);
        ({ let alloc = self.alloc; facts.try_reserve(body.exprs.len(), alloc) }).map_err(table_alloc)?;
        for (i, &expr) in body.exprs.iter().enumerate() {
            let e = ExprId(crate::table_index(i)?);
            if !self.reached.get(i).copied().ok_or(CheckError::Malformed(Malformed::Expr(e)))? {
                ({ let alloc = self.alloc; facts.try_push(None, alloc) }).map_err(|r| table_alloc(r.why))?;
                continue;
            }
            let known = |id: ExprId| facts.get(id.ix()).copied().flatten();
            // Only operator nodes can require implicit checks. Method calls,
            // including AIR's explicit overflow families, retain their own semantics.
            let mut range = None;
            if let Expr::Binary { op, lhs, rhs } | Expr::AssignOp { op, lhs, rhs } = expr {
                if let Some(op) = operation(op) {
                    range = self.check_integer_op(e, op, Some(lhs), rhs, facts.as_slice(), &parents, descent)?;
                }
            } else if let Expr::Unary { op: UnOp::Neg, operand } = expr {
                range = self.check_integer_op(e, CheckedArithOp::Sub, None, operand, facts.as_slice(), &parents, descent)?;
            } else {
                let ty = self.checked_expr_ty(e)?;
                if let Some(kind) = self.arithmetic_kind(ty) {
                    range = self.arithmetic_refinement(ty, kind)?;
                    if let Expr::Local(pat) = expr {
                        let local = self.checked_local_ty(pat)?;
                        if range.is_none() {
                            range = self.arithmetic_refinement(local, kind)?;
                        }
                        if let Some(&Some(init)) = initializers.get(pat.ix()) {
                            range = known(init).or(range);
                        }
                    } else if let Expr::Paren(inner) = expr {
                        range = known(inner).or(range);
                    } else if let Expr::Lit(Lit::Int(_)) = expr {
                        if let Some(v) = body.call_arg_int(e).filter(|v| *v <= kind.max_u128()) {
                            range = Some(IntInterval::unsigned(v, v));
                        }
                    }
                }
            }
            ({ let alloc = self.alloc; facts.try_push(range, alloc) }).map_err(|r| table_alloc(r.why))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{ArithmeticWitness, CheckedArithPolicy, CheckedArithReport, operation};
    use blaze_air::checked_arith::{
        ArithOverflowMode, CheckedArithOp, IntInterval, IntKind, OverflowReason, TargetPtrBits,
        UNPROVED_ARITH_PANIC_WITNESS, is_explicit_overflow_method,
    };
    use blaze_own::DropWith;
    use blaze_ty::effect_ty::{EffectRow, EffectSet};
    use crate::fixture::{Bb, Fx};
    use crate::portable::PNode;
    use crate::{
        ArithmeticCheckError, Because, BinOp, CheckError, Checked, DiagCode, Expr, ExprId, InferCtx,
        IntTy, ItemKey, Malformed, Node, UintTy, UnOp, world::Needs,
    };

    fn overflows(report: &CheckedArithReport) -> impl Iterator<Item = (ExprId, blaze_air::checked_arith::OverflowWitness)> + '_ {
        report.witnesses.iter().filter_map(|&(id, witness)| match witness {
            ArithmeticWitness::Overflow(w) => Some((id, w)),
            ArithmeticWitness::Explicit { .. } => None,
        })
    }

    fn inspect(
        world: &Fx, b: &Bb, owner: ItemKey, root: ExprId, policy: CheckedArithPolicy,
        verify: impl FnOnce(&Checked<'_>, &CheckedArithReport),
    ) -> Result<(), CheckError> {
        let alloc = blaze_own::testing::heap().alloc();
        let mut cx = InferCtx::analysis_in(alloc);
        let (checked, report) = crate::check_with_checked_arith(
            &b.view(owner, root), world, &mut cx, &Needs::new_in(alloc), policy, alloc,
        ).map_err(|err| match err {
            ArithmeticCheckError::Check(cause) => cause,
            ArithmeticCheckError::Need(_) => CheckError::Malformed(Malformed::HoleInAnswer),
        })?;
        let report = crate::zir::Guarded::new(report, alloc);
        verify(&checked, &report);
        Ok(())
    }

    

}
