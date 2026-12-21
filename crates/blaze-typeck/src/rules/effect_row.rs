//! Effect rows on intrinsic operations and settled calls. Each formal tail joins
//! the rows of callbacks that bind it, including any variables they forward.

use blaze_air::const_eval_seam::ConstUsingCaps;
use blaze_own::{Alloc, blaze_int::idx, cap::Vec};
use blaze_ty::CallableCapture;
use blaze_ty::effect_ty::{EffectPolyError, EffectRow, EffectRowSet, EffectSet, EffectVar};
use blaze_zir::body::{BadRow, EffectEntryKind, EffectRowRef, NameIdx, TextAt};

use crate::diag::{About, At, DiagCode};
use crate::error::{CheckError, Limit, Stop, table_alloc};
use crate::machine::Machine;
use crate::ty::{TyView, TypeCtx};
use crate::world::World;

/// Preserve legacy packed authority alongside explicit `using` inputs when
/// CTFE projects the effect row onto its intrinsic bits.
pub fn const_using_caps(row: EffectSet, mut caps: ConstUsingCaps) -> ConstUsingCaps {
    for (bit, cap) in [
        (EffectSet::ALLOC, ConstUsingCaps::ALLOC),
        (EffectSet::FS, ConstUsingCaps::FS),
        (EffectSet::NET, ConstUsingCaps::NET),
    ] {
        if row.contains(bit) {
            caps = caps.union(cap);
        }
    }
    caps
}

#[derive(Clone, Copy)]
pub(crate) struct IndirectCall {
    pub call: crate::ExprId,
    pub enclosing_closure: Option<crate::ExprId>,
    /// Callable expression and selected autoderef step. Operators use only their method.
    pub receiver: Option<(crate::ExprId, crate::Ty)>,
    pub method: Option<crate::ItemKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectRowViolation {
    pub required: EffectRowSet,
    pub allowed: EffectRowSet,
}

fn subset(required: EffectRowSet, allowed: EffectRowSet) -> Result<(), EffectRowViolation> {
    if required.base().is_subset_of(allowed.base())
        && (allowed.base() == EffectSet::ALL_HOST_AND_DEVICE
            || required.vars().iter().all(|v| allowed.vars().contains(v)))
    {
        Ok(())
    } else {
        Err(EffectRowViolation { required, allowed })
    }
}

/// An unbound variable requires the same variable or a base covering every effect.
pub fn check_effect_subset(required: EffectRow, allowed: EffectRow) -> Result<(), EffectRowViolation> {
    subset(required.into(), allowed.into())
}

/// The least binding for callbacks sharing the given tail. No callback leaves the tail free,
/// whereas a known pure callback binds it to the empty set.
pub fn unify_callback_row_vars(
    callee_row: EffectRow,
    callback_arg_rows: &[EffectRow],
) -> Result<Option<(EffectVar, EffectRowSet)>, EffectPolyError> {
    let EffectRow::Poly { var, .. } = callee_row else { return Ok(None) };
    if callback_arg_rows.is_empty() {
        return Ok(None);
    }
    let mut binding = EffectRowSet::PURE;
    for &row in callback_arg_rows {
        binding = binding.union(row.into())?;
    }
    Ok(Some((var, binding)))
}

/// Substitute only the bound variable. The callee's fixed effects are unconditional.
pub fn instantiate_effect_row(
    callee_row: EffectRow,
    subst: Option<(EffectVar, EffectRowSet)>,
) -> Result<EffectRowSet, EffectPolyError> {
    if let (EffectRow::Poly { base, var }, Some((key, binding))) = (callee_row, subst)
        && var == key
    {
        return binding.union(base.into());
    }
    Ok(callee_row.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectRowDecodeError {
    InvalidZir(TextAt),
    UnknownEffect(NameIdx),
    RepeatedEffect(NameIdx),
    InvalidVariable(NameIdx),
    VariableIndex { name: NameIdx, cause: blaze_own::blaze_int::Narrowed },
    MissingVariable,
    Row(EffectPolyError),
}

impl From<BadRow> for EffectRowDecodeError {
    fn from(row: BadRow) -> Self {
        Self::InvalidZir(TextAt::Row(row))
    }
}

// The function's declared tail owns slot zero, as in the driver's FnHeader.
// Number other tails by first use among row variables only. Repeated references
// to a name can have different NameIdx values in the same signature.
fn binder_var(
    view: &blaze_zir::ZirBodyView<'_>, name: NameIdx,
) -> Result<EffectVar, EffectRowDecodeError> {
    let wanted = view.name(name)?;
    let mut owner = None;
    if let Some(row) = view.fn_effect_row()?
        && let Some(&last) = view.rows(row.entries)?.last()
    {
        let entry = view.effect_entry(last)?;
        if entry.kind == EffectEntryKind::RowVar {
            owner = Some(view.name(entry.name)?);
        }
    }
    if owner == Some(wanted) {
        return Ok(EffectVar(0));
    }
    let tails = view.rows.iter().filter_map(|&node| {
        let Ok(entry) = view.effect_entry(node) else { return None };
        (entry.kind == EffectEntryKind::RowVar).then_some(entry.name)
    });
    // Four inline slots cover a typical signature without an allocator.
    // Unlike a single union, the signature can have arbitrarily many tails.
    let mut seen = [None; 4];
    let mut distinct = 0usize;
    for (index, var) in tails.clone().enumerate() {
        let key = view.name(var)?;
        if key == wanted {
            let slot = distinct + usize::from(owner.is_some());
            return blaze_own::blaze_int::len32(slot).map(EffectVar)
                .map_err(|cause| EffectRowDecodeError::VariableIndex { name, cause });
        }
        let [a, b, c, d] = seen;
        let candidate = Some(key);
        if candidate == owner || candidate == a || candidate == b || candidate == c || candidate == d {
            continue;
        }
        if let Some(next) = seen.get_mut(distinct) {
            *next = Some(key);
        } else if tails.clone().take(index).any(|prev| view.name(prev) == Ok(key)) {
            continue;
        }
        distinct += 1;
    }
    Err(EffectRowDecodeError::InvalidVariable(name))
}

/// Decode each row in the enclosing signature's binder.
pub fn decode_zir_effect_row(
    view: &blaze_zir::ZirBodyView<'_>,
    row: EffectRowRef,
) -> Result<EffectRowSet, EffectRowDecodeError> {
    use EffectRowDecodeError as Error;
    let mut result = EffectRowSet::PURE;
    for &node in view.rows(row.entries)? {
        let entry = view.effect_entry(node)?;
        let part = match entry.kind {
            EffectEntryKind::Concrete => {
                let word = view.name_text(entry.name).map_err(Error::InvalidZir)?.trim();
                let bit = EffectSet::from_intrinsic_word(word).ok_or(Error::UnknownEffect(entry.name))?;
                if result.base().contains(bit) {
                    return Err(Error::RepeatedEffect(entry.name));
                }
                EffectRowSet::concrete(bit)
            }
            EffectEntryKind::RowVar => {
                EffectRowSet::poly(EffectSet::PURE, binder_var(view, entry.name)?)
            }
        };
        result = result.union(part).map_err(Error::Row)?;
    }
    if row.is_var && result.vars().is_empty() {
        return Err(Error::MissingVariable);
    }
    Ok(result)
}

/// A written callable may have several free effect variables. Keep those
/// variables until invocation instead of projecting onto a packed FnHeader.
pub type Callable = (CallableCapture, EffectRowSet);

fn capture_from_zir(capture: blaze_zir::CallableCapture) -> CallableCapture {
    match capture {
        blaze_zir::CallableCapture::None => CallableCapture::None,
        blaze_zir::CallableCapture::Ref => CallableCapture::Ref,
        blaze_zir::CallableCapture::RefMut => CallableCapture::RefMut,
        blaze_zir::CallableCapture::Move => CallableCapture::Move,
    }
}

/// Decode one written signature slot or local annotation before type interning.
/// An omitted row on a Blaze function pointer is pure. A path without a
/// callable row retains the existing trait-bound semantics.
pub fn decode_zir_callable(
    view: &blaze_zir::ZirBodyView<'_>, ty: blaze_zir::body::TypeId,
) -> Result<Option<Callable>, EffectRowDecodeError> {
    use blaze_zir::body::{Segment, TypeRef};
    // References preserve the pointee's contract. A valid chain visits each
    // type at most once, even when decoding untrusted ZIR.
    let mut ty = ty;
    let mut node = view.ty(ty)?;
    let mut remaining = view.types.iter();
    while let TypeRef::Ref { inner, .. } = node {
        remaining.next().ok_or(BadRow { column: "cyclic callable reference", tag: 0 })?;
        ty = inner;
        node = view.ty(ty)?;
    }
    if let TypeRef::FnPtr { effects, .. } = node {
        let capture = view.fn_ptr_capture(ty)
            .ok_or(BadRow { column: "fn pointer capture", tag: 0 })?;
        let effects = match effects {
            Some(index) => decode_zir_effect_row(view, view.effect_row(index)?)?,
            None => EffectRowSet::PURE,
        };
        return Ok(Some((capture_from_zir(capture), effects)));
    }
    let TypeRef::Path(path) = node else { return Ok(None) };
    let Some(&last) = view.segments(view.path(path)?)?.last() else { return Ok(None) };
    let Some(row) = view.callable_path_effect_row(last)? else { return Ok(None) };
    let name = Segment::decode(last)?.name.ok_or(BadRow { column: "callable path name", tag: last.tag })?;
    let word = view.name_text(name).map_err(EffectRowDecodeError::InvalidZir)?;
    let capture = if word == "Fn" {
        CallableCapture::Ref
    } else if word == "FnMut" {
        CallableCapture::RefMut
    } else if word == "FnOnce" {
        CallableCapture::Move
    } else {
        return Err(BadRow { column: "callable path", tag: last.tag }.into());
    };
    Ok(Some((capture, decode_zir_effect_row(view, row)?)))
}

pub(crate) fn contract<K: Copy + Ord>(slots: &[(K, Callable)], key: K) -> Option<Callable> {
    let Ok(index) = slots.binary_search_by_key(&key, |slot| slot.0) else { return None };
    slots.get(index).map(|slot| slot.1)
}

// Each call contributes to the closure containing it. A closure contributes to
// each polymorphic call receiving it, even through a local binding. The two
// edges avoid assuming that expression IDs or walk order reflect nesting.
#[derive(Clone, Copy)]
struct Node {
    row: EffectRowSet,
    first: Option<usize>,
    charge_at: Option<(crate::ExprId, bool)>,
}

const TABLE_LIMIT: CheckError = CheckError::Limit(Limit::Table);

fn row_limit(error: EffectPolyError) -> CheckError {
    CheckError::Limit(Limit::EffectRow(error))
}

fn connect(
    nodes: &mut [Node],
    edges: &mut Vec<(usize, Option<usize>)>,
    source: usize,
    target: usize,
    alloc: Alloc<'_>,
) -> Result<(), CheckError> {
    let node = nodes.get_mut(source).ok_or(TABLE_LIMIT)?;
    let index = edges.len();
    edges.try_push((target, node.first), alloc).map_err(|e| table_alloc(e.why))?;
    node.first = Some(index);
    Ok(())
}

// Every successful update adds at least one new bit or variable. Thus each
// outgoing edge is visited at most 1 + EFFECT_BITS + MAX_ROW_VARS times.
fn propagate(
    nodes: &mut [Node],
    edges: &[(usize, Option<usize>)],
    alloc: Alloc<'_>,
) -> Result<(), CheckError> {
    let mut pending = crate::scratch_vec(alloc);
    for (i, node) in nodes.iter().enumerate() {
        if node.first.is_some() && node.row != EffectRowSet::PURE {
            pending.try_push(i, alloc).map_err(|e| table_alloc(e.why))?;
        }
    }
    while let Some(index) = pending.pop() {
        let &Node { row, mut first, charge_at: _ } = nodes.get(index).ok_or(TABLE_LIMIT)?;
        while let Some(edge) = first {
            let &(target, next) = edges.get(edge).ok_or(TABLE_LIMIT)?;
            first = next;
            let dst = nodes.get_mut(target).ok_or(TABLE_LIMIT)?;
            let combined = dst.row.union(row).map_err(row_limit)?;
            if combined != dst.row {
                dst.row = combined;
                pending.try_push(target, alloc).map_err(|e| table_alloc(e.why))?;
            }
        }
    }
    Ok(())
}

// Every foreign invocation introduces a new binder, even if two signatures
// both number their first tail zero. Keep recursive uses of our own binder.
#[derive(Default)]
struct FreshVars {
    next: u32,
}

impl FreshVars {
    fn freshen_callee_row(
        &mut self, row: EffectRow, caller: EffectRowSet,
    ) -> Result<EffectRow, CheckError> {
        let EffectRow::Poly { base, .. } = row else { return Ok(row) };
        loop {
            let var = EffectVar(self.next);
            self.next = self.next.checked_add(1).ok_or(TABLE_LIMIT)?;
            if !caller.vars().contains(&var) {
                return Ok(EffectRow::poly(base, var));
            }
        }
    }
}

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, '_, W, C> {
    pub(super) fn captures_fit(&self, closure: crate::ExprId, allowed: CallableCapture) -> bool {
        use crate::columns::CaptureKind;
        let first = self.captures.partition_point(|row| row.0 < closure);
        self.captures.iter().skip(first).take_while(|row| row.0 == closure).all(|row| {
            let actual = match row.2 {
                CaptureKind::ByRef => CallableCapture::Ref,
                CaptureKind::ByMutRef => CallableCapture::RefMut,
                CaptureKind::ByValue => CallableCapture::Move,
            };
            actual.compatible_with(allowed)
        })
    }

    // Resolve by syntax slot before inference erases the environment or row
    // tail. Named arguments are indexed in source order, signatures in ABI order.
    fn callable_slots(
        &mut self, targets: &mut Vec<(crate::ExprId, Callable)>, locals: &mut Vec<(crate::PatId, Callable)>,
    ) -> Result<(), Stop> {
        let alloc = self.alloc;
        for &entry in self.body.types.callables {
            ({ targets.try_push(entry, alloc) }).map_err(|e| table_alloc(e.why))?;
        }
        if !self.body.params.is_empty() {
            let own = self.reads.fn_param_callables(self.body.owner)?;
            for (index, &pat) in self.body.params.iter().enumerate() {
                let written = contract(self.body.types.param_callables, index);
                if let Some(slot) = written.or_else(|| own.get(index).copied().flatten()) {
                    ({ locals.try_push((pat, slot), alloc) }).map_err(|e| table_alloc(e.why))?;
                }
            }
        }
        if !locals.is_empty() || !self.body.types.callables.is_empty() {
            let mut aliases = crate::scratch_vec(alloc);
            for &stmt in self.body.stmts {
                let crate::body::Stmt::Let { pat, init: Some(init), .. } = stmt else { continue };
                if let Some(slot) = self.body.types.callable(init) {
                    ({ locals.try_push((pat, slot), alloc) }).map_err(|e| table_alloc(e.why))?;
                } else if let Some(source) = self.callable_binding(init)? {
                    ({ aliases.try_push((source, pat), alloc) }).map_err(|e| table_alloc(e.why))?;
                }
            }
            // Each unannotated binding has one initializer. Use the growing
            // local table as a queue so nested blocks need no ordering rule.
            aliases.sort_unstable_by_key(|edge| edge.0);
            let limit = locals.len().checked_add(aliases.len()).ok_or(TABLE_LIMIT)?;
            let mut next = 0;
            while let Some(&(source, slot)) = locals.get(next) {
                next += 1;
                let first = aliases.partition_point(|edge| edge.0 < source);
                for &(_, pat) in aliases.iter().skip(first).take_while(|edge| edge.0 == source) {
                    if locals.len() == limit {
                        return Err(CheckError::Malformed(crate::Malformed::Pat(pat)).into());
                    }
                    ({ locals.try_push((pat, slot), alloc) }).map_err(|e| table_alloc(e.why))?;
                }
            }
        }
        for site in self.call_sites.iter() {
            let slots = self.reads.fn_param_callables(site.callee)?;
            if slots.is_empty() {
                continue;
            }
            for (source, &expr) in self.body.expr_list(site.args)?.iter().enumerate() {
                let index = self.source_to_param(site.call, source).checked_add(usize::from(site.has_self))
                    .ok_or(TABLE_LIMIT)?;
                if let Some(&Some(slot)) = slots.get(index) {
                    ({ targets.try_push((expr, slot), alloc) }).map_err(|e| table_alloc(e.why))?;
                }
            }
        }
        locals.sort_unstable_by_key(|slot| slot.0);
        Ok(())
    }

    fn local_callable(
        &self, expr: crate::ExprId, locals: &[(crate::PatId, Callable)],
    ) -> Result<Option<Callable>, Stop> {
        if locals.is_empty() {
            return Ok(None);
        }
        Ok(self.callable_binding(expr)?.and_then(|pat| contract(locals, pat)))
    }

    fn callable_binding(&self, mut expr: crate::ExprId) -> Result<Option<crate::PatId>, Stop> {
        use crate::body::Expr;
        for _ in 0..=crate::machine::RECURSION_LIMIT {
            let node = self.body.expr(expr)?;
            if let Expr::Local(pat) = node {
                return Ok(Some(pat));
            }
            let (Expr::Paren(inner) | Expr::Ref { operand: inner, .. }) = node else { return Ok(None) };
            expr = inner;
        }
        Err(CheckError::Limit(Limit::Steps).into())
    }

    fn invocation_row(
        &mut self, item: crate::ItemKey, fresh: &mut FreshVars, allowed: EffectRowSet,
        default: EffectRow,
    ) -> Result<EffectRow, Stop> {
        let row = self.declared_invocation_row(item, false, default)?;
        if item != self.body.owner {
            return Ok(fresh.freshen_callee_row(row, allowed)?);
        }
        Ok(row)
    }

    fn declared_invocation_row(
        &mut self, item: crate::ItemKey, ranked: bool, default: EffectRow,
    ) -> Result<EffectRow, Stop> {
        let row = self.reads.fn_effect_row(item)?.unwrap_or(default);
        // Only direct calls outside closures participate in the descent proof.
        // Keep the owner's tail when charging an unranked recursive invocation.
        if ranked || item != self.body.owner {
            return Ok(row);
        }
        let base = row.base().union(EffectSet::DIVERGE);
        Ok(match row {
            EffectRow::Concrete(_) => EffectRow::concrete(base),
            EffectRow::Poly { var, .. } => EffectRow::poly(base, var),
        })
    }

    fn callable_bounds(&mut self, owner: crate::ItemKey, param: u32) -> Result<bool, Stop> {
        let mut traits = crate::scratch_vec(self.alloc);
        self.item_param_bound_traits(owner, param, &mut traits)?;
        self.callable_traits(&traits)
    }

    fn callable_traits(&mut self, traits: &[crate::ItemKey]) -> Result<bool, Stop> {
        if traits.is_empty() {
            return Ok(false);
        }
        // CALL_METHODS is fixed, so scanning the bounds stays linear.
        for method in &super::closure::CALL_METHODS {
            if self.lang(method.trait_)?.is_some_and(|key| traits.contains(&key)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Instantiation can hide a declared Fn bound behind an opaque receiver.
    fn declared_callback(&mut self, item: crate::ItemKey, index: usize) -> Result<bool, Stop> {
        use crate::portable::PNode;
        let Some(sig) = self.reads.fn_sig(item)? else { return Ok(false) };
        let Some(&input) = sig.inputs.get(index) else { return Ok(false) };
        let mut ty = input;
        for _ in 0..=crate::machine::RECURSION_LIMIT {
            let node = sig.types.node(ty)?;
            if let PNode::Ref(_, inner) = node {
                ty = inner;
            } else if let PNode::Param(i) = node {
                return self.callable_bounds(item, i);
            } else {
                return Ok(false);
            }
        }
        Err(CheckError::Limit(Limit::Steps).into())
    }

    fn callback_input(&mut self, ty: crate::Ty) -> Result<bool, Stop> {
        let view = self.view(ty);
        if let TyView::Param(i) = view {
            return self.callable_bounds(self.body.owner, i);
        }
        if let TyView::Dynamic(bounds) = view {
            let Some((principal, _)) = self.principal_args(bounds) else { return Ok(false) };
            let mut traits = crate::scratch_vec(self.alloc);
            ({ let alloc = self.alloc; traits.try_push(principal, alloc) }).map_err(|e| table_alloc(e.why))?;
            self.elaborate_bound_traits(&mut traits, 0)?;
            return self.callable_traits(&traits);
        }
        Ok(matches!(view, TyView::FnPtr(..) | TyView::FnDef(..) | TyView::Closure(..)
            | TyView::ClosureOf { .. }))
    }

    fn closure_effect_node(&self, expr: crate::ExprId, count: usize) -> Result<usize, CheckError> {
        let ret = self.pending_closure(expr).and_then(|c| c.return_site)
            .ok_or(CheckError::Malformed(crate::Malformed::Expr(expr)))?;
        count.checked_add(idx(ret)).ok_or(TABLE_LIMIT)
    }

    // An indirect call and a higher-order argument have the same effect source.
    // Local closures bind a tail immediately, then supply their row via the graph.
    fn indirect_row(
        &mut self, ty: crate::Ty, count: usize, target: usize,
        nodes: &mut [Node], edges: &mut Vec<(usize, Option<usize>)>,
    ) -> Result<Option<EffectRow>, Stop> {
        let view = self.view(ty);
        if let TyView::Closure(expr, _) = view {
            let source = self.closure_effect_node(expr, count)?;
            ({ let alloc = self.alloc; connect(nodes, edges, source, target, alloc) })?;
            return Ok(Some(EffectRow::PURE));
        }
        let ptr = if let TyView::ClosureOf { sig, .. } = view {
            sig
        } else if let TyView::FnPtr(..) = view {
            ty
        } else {
            return Ok(None);
        };
        let ptr = self.ty.shallow_resolve(ptr);
        // Unmarked pointers use FnHeader::effective_effects, unlike fn items.
        let effects = self.ty.declared_fn_effects(ptr).unwrap_or(EffectSet::HOST_ALL);
        Ok(Some(EffectRow::concrete(effects)))
    }

    fn require_effects(
        &mut self, call: crate::ExprId, required: EffectRowSet, allowed: EffectRowSet, arithmetic: bool,
    ) {
        if let Err(violation) = subset(required, allowed) {
            let missing = violation.required.base().difference(violation.allowed.base());
            let about = if arithmetic && missing.contains(EffectSet::PANIC) {
                About::Rule {
                    rule: "checked-arith-panic",
                    says: blaze_air::checked_arith::UNPROVED_ARITH_PANIC_WITNESS,
                }
            } else if let Some(&(word, _bit)) = missing.first().and_then(|i| EffectSet::WORDS.get(i)) {
                About::name(crate::Name::of(word))
            } else {
                About::Rule {
                    rule: "effect-row",
                    says: "the caller must allow the required effect variable",
                }
            };
            self.diag(DiagCode::EffectRowViolation, At::Expr(call), about);
        }
    }

    // Seed latent effects before propagating calls and checking pointer coercions.
    fn intrinsic_effect(
        &mut self, expr: crate::ExprId, effect: EffectSet, allowed: EffectRowSet,
        count: usize, nodes: &mut [Node],
    ) -> Result<(), Stop> {
        let required = EffectRowSet::concrete(effect);
        if let Some(closure) = *self.expr_closures.get(expr.ix()).ok_or(TABLE_LIMIT)? {
            let index = self.closure_effect_node(closure, count)?;
            let node = nodes.get_mut(index).ok_or(TABLE_LIMIT)?;
            node.row = node.row.union(required).map_err(row_limit)?;
        } else {
            self.require_effects(expr, required, allowed, effect == EffectSet::PANIC);
        }
        Ok(())
    }

    pub(super) fn check_effect_rows(&mut self, descent: &[super::checked_arith::StrictDecrease]) -> Result<(), Stop> {
        use crate::columns::AdjustKind;
        use crate::expr_buckets::ExprArchetype;
        let direct = self.call_sites.len();
        let count = direct.checked_add(self.indirect_calls.len()).ok_or(TABLE_LIMIT)?;
        // Only implicit operators have witnesses before the direct-call pass.
        let trapping = self.arith_policy != crate::CheckedArithPolicy::DenyUnproved
            && !self.arith_report.witnesses.is_empty();
        let loops = self.expr_buckets.has(ExprArchetype::Loop);
        let alloc = self.alloc;
        let mut targets = crate::scratch_vec(alloc);
        let mut locals = crate::scratch_vec(alloc);
        let mut assignments = crate::scratch_vec(alloc);
        if self.body.package_edition().unifies_callable_effects() {
            self.callable_slots(&mut targets, &mut locals)?;
            // The initializer fixes a local's contract. Check every write
            // against it, including writes on branches and loop backedges.
            if !locals.is_empty() {
                for &expr in self.expr_buckets.of(ExprArchetype::Assign) {
                    let crate::body::Expr::Assign { lhs, rhs } = self.body.expr(expr)? else {
                        return Err(CheckError::Malformed(crate::Malformed::Expr(expr)).into());
                    };
                    if let Some(slot) = self.local_callable(lhs, &locals)? {
                        ({ targets.try_push((rhs, slot), alloc) }).map_err(|e| table_alloc(e.why))?;
                        ({ assignments.try_push(rhs, alloc) }).map_err(|e| table_alloc(e.why))?;
                    }
                }
                assignments.sort_unstable();
            }
            targets.sort_unstable_by_key(|slot| slot.0);
            self.check_committed_captures(&targets)?;
        }
        if count == 0 && targets.is_empty() && !trapping && !loops && !self.suspends
            && !self.adjust.column::<1>().contains(&AdjustKind::ReifyFnPointer)
        {
            return Ok(());
        }
        let owner_row = self.reads.fn_effect_row(self.body.owner)?;
        let allowed = match owner_row {
            Some(row) => EffectRowSet::from_row(row),
            None if self.reads.tracks_effect_rows() => EffectRowSet::PURE,
            None if !targets.is_empty() => EffectRowSet::concrete(EffectSet::ALL_HOST_AND_DEVICE),
            None => {
                // Arithmetic reports still include explicit traps without effect tracking.
                for i in 0..direct {
                    let site = *self.call_sites.get(i).ok_or(TABLE_LIMIT)?;
                    self.is_trapping_integer_call(site)?;
                }
                return Ok(());
            }
        };
        let mut fresh = FreshVars::default();
        let mut nodes = crate::scratch_vec(alloc);
        let mut edges = crate::scratch_vec(alloc);
        // Plain calls need no graph allocation. Return-site IDs address the
        // coerce_many column. Calls occupy the prefix of the same scratch array.
        if !self.closures.is_empty() {
            let len = count.checked_add(self.coerce_many.len()).ok_or(TABLE_LIMIT)?;
            ({ nodes.try_resize(len, Node { row: EffectRowSet::PURE, first: None, charge_at: None }, alloc) })
                .map_err(table_alloc)?;
        }
        if self.suspends {
            for i in 0..self.expr_buckets.of(ExprArchetype::Do).len() {
                let expr = *self.expr_buckets.of(ExprArchetype::Do).get(i).ok_or(TABLE_LIMIT)?;
                if *self.reached.get(expr.ix()).ok_or(TABLE_LIMIT)? {
                    self.intrinsic_effect(expr, EffectSet::SUSPEND, allowed, count, &mut nodes)?;
                }
            }
        }
        if trapping {
            for i in 0..self.arith_report.witnesses.len() {
                let expr = self.arith_report.witnesses.get(i).ok_or(TABLE_LIMIT)?.0;
                self.intrinsic_effect(expr, EffectSet::PANIC, allowed, count, &mut nodes)?;
            }
        }
        if loops {
            let mut unbounded = crate::scratch_vec(alloc);
            self.collect_unbounded_loops(&mut unbounded)?;
            for &expr in unbounded.iter() {
                self.intrinsic_effect(expr, EffectSet::DIVERGE, allowed, count, &mut nodes)?;
            }
        }
        let ranked = self.recursion_decreases(descent)?;
        for i in 0..count {
            let (call, enclosing, row, arithmetic) = if let Some(&site) = self.call_sites.get(i) {
                let callee = self.declared_invocation_row(
                    site.callee, ranked && site.enclosing_closure.is_none(), EffectRow::PURE,
                )?;
                let mut subst = None;
                if let EffectRow::Poly { var, .. } = callee {
                    // EffectRow exposes one result tail. Compute only its binding
                    // in the formal binder, before freshening any unbound tail.
                    let slots = self.reads.fn_param_callables(site.callee)?;
                    let mut bind = |row: EffectRowSet| -> Result<(), CheckError> {
                        let (_, binding) = subst.get_or_insert((var, EffectRowSet::PURE));
                        *binding = binding.union(row).map_err(row_limit)?;
                        Ok(())
                    };
                    // The receiver occupies signature slot zero but has no
                    // entry in the explicit input list or named-argument plan.
                    let receiver = if site.has_self {
                        let crate::body::Expr::MethodCall { receiver, .. } = self.body.expr(site.call)? else {
                            return Err(CheckError::Malformed(crate::Malformed::Expr(site.call)).into());
                        };
                        Some((None, receiver))
                    } else {
                        None
                    };
                    let args = self.body.expr_list(site.args)?.iter().enumerate().map(|(i, &arg)| (Some(i), arg));
                    for (source, arg) in receiver.into_iter().chain(args) {
                        let (param, callable_formal) = if let Some(source) = source {
                            let param = self.source_to_param(site.call, source);
                            let index = crate::table_index(param)?;
                            // An arity error may have left extra actual arguments.
                            if index >= self.ty.list_len(site.inputs) {
                                continue;
                            }
                            let input = self.ty.list_get(site.inputs, index);
                            let formal = self.peel_refs_resolved(input)?;
                            (param + usize::from(site.has_self), self.callback_input(formal)?)
                        } else {
                            (0, false)
                        };
                        // Only legacy signatures without a slot table infer a
                        // shared tail. Filter before adding deferred closure edges.
                        if !slots.is_empty()
                            && !matches!(slots.get(param), Some(Some((_, formal))) if formal.vars().contains(&var))
                        {
                            continue;
                        }
                        if let Some((_, row)) = self.local_callable(arg, &locals)? {
                            bind(row)?;
                            continue;
                        }
                        let actual = self.checked_expr_ty(arg)?;
                        let raw = self.peel_refs_resolved(actual)?;
                        let mut raw_callback = callable_formal || self.callback_input(raw)?;
                        // check_logical_operations records each overloaded Deref
                        // as its own indirect call. Only its final target can
                        // add a receiver callback here, even after autoref.
                        let mut adjusted = None;
                        if source.is_none() && let Some(target) = self.adjust.last_ty(arg) {
                            let target = self.peel_refs_resolved(target)?;
                            if target != raw && self.callback_input(target)? {
                                adjusted = Some(target);
                            }
                        }
                        if !raw_callback && adjusted.is_none() {
                            raw_callback = self.declared_callback(site.callee, param)?;
                        }
                        for ty in raw_callback.then_some(raw).into_iter().chain(adjusted) {
                            let row = if let TyView::FnDef(item, _) = self.view(ty) {
                                self.invocation_row(item, &mut fresh, allowed, EffectRow::PURE)?
                            } else if let Some(row) = self.indirect_row(ty, count, i, &mut nodes, &mut edges)? {
                                row
                            } else {
                                EffectRow::concrete(EffectSet::HOST_ALL)
                            };
                            bind(row.into())?;
                        }
                    }
                }
                let mut row = if subst.is_none() && site.callee != self.body.owner {
                    fresh.freshen_callee_row(callee, allowed)?.into()
                } else {
                    instantiate_effect_row(callee, subst).map_err(row_limit)?
                };
                let arithmetic = self.is_trapping_integer_call(site)?;
                if arithmetic {
                    row = row.union(EffectSet::PANIC.into()).map_err(row_limit)?;
                }
                (site.call, site.enclosing_closure, row, arithmetic)
            } else {
                let &IndirectCall { call, enclosing_closure, receiver, method } =
                    self.indirect_calls.get(i - direct).ok_or(TABLE_LIMIT)?;
                let inferred = if let Some((expr, ty)) = receiver {
                    let ty = if self.is_err(ty) { self.checked_expr_ty(expr)? } else { ty };
                    let ty = self.peel_refs_resolved(ty)?;
                    if let Some((_, row)) = self.local_callable(expr, &locals)? {
                        Some(row)
                    } else if let TyView::FnDef(item, _) = self.view(ty) {
                        Some(self.invocation_row(item, &mut fresh, allowed, EffectRow::PURE)?.into())
                    } else {
                        self.indirect_row(ty, count, i, &mut nodes, &mut edges)?.map(EffectRowSet::from_row)
                    }
                } else {
                    None
                };
                let row = if let Some(row) = inferred {
                    row
                } else if let Some(item) = method {
                    self.invocation_row(item, &mut fresh, allowed, EffectRow::concrete(EffectSet::HOST_ALL))?.into()
                } else {
                    EffectRowSet::concrete(EffectSet::HOST_ALL)
                };
                (call, enclosing_closure, row, false)
            };
            if nodes.is_empty() {
                self.require_effects(call, row, allowed, arithmetic);
            } else {
                nodes.get_mut(i).ok_or(TABLE_LIMIT)?.row = row;
                if let Some(closure) = enclosing {
                    let target = self.closure_effect_node(closure, count)?;
                    ({ connect(&mut nodes, &mut edges, i, target, alloc) })?;
                } else {
                    nodes.get_mut(i).ok_or(TABLE_LIMIT)?.charge_at = Some((call, arithmetic));
                }
            }
        }
        if !edges.is_empty() {
            ({ propagate(&mut nodes, &edges, alloc) })?;
        }
        // Function items and already-erased parameters need not have a closure
        // adjustment. Check their original contract, before erasing the source.
        for &(expr, (capture, budget)) in targets.iter() {
            let source = self.checked_expr_ty(expr)?;
            let raw = self.peel_refs_resolved(source)?;
            let actual = if let Some(slot) = self.local_callable(expr, &locals)? {
                slot
            } else if let TyView::Closure(id, _) = self.view(raw) {
                if !self.adjust.rows_rev(expr).any(|i| self.adjust.column::<1>().get(i) == Some(&AdjustKind::ClosureFnPointer))
                    && !self.captures_fit(id, capture)
                {
                    self.diag(DiagCode::Mismatch, At::Expr(expr), About::found(source));
                }
                let index = self.closure_effect_node(id, count)?;
                (CallableCapture::None, nodes.get(index).ok_or(TABLE_LIMIT)?.row)
            } else if let TyView::FnDef(item, _) = self.view(raw) {
                let row = self.invocation_row(item, &mut fresh, allowed, EffectRow::PURE)?;
                (CallableCapture::None, row.into())
            } else if let TyView::FnPtr(..) = self.view(raw) {
                let ptr = self.ty.shallow_resolve(raw);
                let row = self.ty.declared_fn_effects(ptr).unwrap_or(EffectSet::HOST_ALL);
                (CallableCapture::None, row.into())
            } else {
                continue;
            };
            let fits = if let (Some(required), Some(allowed)) = (actual.1.as_concrete(), budget.as_concrete()) {
                let src = blaze_ty::CallableSpec { capture: actual.0, effects: EffectRow::concrete(required) };
                let dst = blaze_ty::CallableSpec { capture, effects: EffectRow::concrete(allowed) };
                src.compatible_with(dst)
            } else {
                actual.0.compatible_with(capture) && subset(actual.1, budget).is_ok()
            };
            if fits {
                continue;
            }
            if !actual.0.compatible_with(capture) {
                self.diag(DiagCode::Mismatch, At::Expr(expr), About::found(source));
            }
            // A formal tail binds the supplied row at this call. A local
            // annotation has the caller's own binders, so requires inclusion.
            if budget.vars().is_empty() || self.body.types.callable(expr).is_some()
                || assignments.binary_search(&expr).is_ok()
            {
                self.require_effects(expr, actual.1, budget, false);
            }
        }
        // A pointer contract applies even when the pointer is never called.
        // Only committed adjustments survive inference and branch joins.
        for i in 0..self.adjust.len() {
            let (&expr, &kind, &target) = self.adjust.get(i).ok_or(TABLE_LIMIT)?;
            if contract(&targets, expr).is_some() {
                continue;
            }
            if kind == AdjustKind::ReifyFnPointer {
                // Reification erases the identity needed to prove recursive descent.
                let source = self.checked_expr_ty(expr)?;
                if let TyView::FnDef(item, _) = self.view(source)
                    && item == self.body.owner
                {
                    let ptr = self.ty.shallow_resolve(target);
                    let allowed = self.ty.declared_fn_effects(ptr).unwrap_or(EffectSet::HOST_ALL);
                    self.require_effects(expr, EffectSet::DIVERGE.into(), allowed.into(), false);
                }
            } else if kind == AdjustKind::ClosureFnPointer {
                let (source, owner) = self.closure_pointer_source(i, expr)?;
                if self.is_err(source) {
                    continue;
                }
                let Some(owner) = owner else {
                    self.diag(DiagCode::Mismatch, At::Expr(expr), About::types(target, source));
                    continue;
                };
                let index = self.closure_effect_node(owner, count)?;
                let row = nodes.get(index).ok_or(TABLE_LIMIT)?.row;
                let ptr = self.ty.shallow_resolve(target);
                let dst = self.ty.fn_ptr_header(ptr).ok_or(TABLE_LIMIT)?;
                let effects = row.as_concrete().unwrap_or(EffectSet::ALL_HOST_AND_DEVICE);
                // The committed coercion already checked the signature and binder.
                // Only the closure's inferred effects have changed since then.
                let src = dst.with_effects(effects);
                if blaze_ty::effect_ty::fn_ptr_coerces(src, dst).is_err() {
                    self.diag(DiagCode::Mismatch, At::Expr(expr), About::types(target, source));
                }
            }
        }
        // A closure body is latent. Only an invocation or a propagating
        // higher-order call transfers its effects into the enclosing function.
        for node in nodes.iter().take(count) {
            if let Some((call, arithmetic)) = node.charge_at {
                self.require_effects(call, node.row, allowed, arithmetic);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CheckError, DiagCode, EffectPolyError, EffectRow, EffectRowDecodeError, EffectRowSet,
        EffectSet, EffectVar, Machine, Stop, TyView, TypeCtx, World, check_effect_subset,
        decode_zir_effect_row, instantiate_effect_row, subset, unify_callback_row_vars,
    };
    use crate::fixture::{Bb, Fx};
    use crate::ids::{ItemKey, LangItem, Name, PathIdx, ScopeId};
    use crate::portable::{PTy, PTys};
    use crate::world::{
        Adt, AssocItem, AssocParent, ClosureFacts, ConstHolds, ConstParams, Def, Fetch, FnSig,
        Hidden, ImplHeader, Predicates, Seal, Shape, TraitDef, TypeAttrs,
    };
    use crate::{Edition, InferCtx, Malformed, Needs, Outcome, check};

    /// Forward only required queries so both effect queries retain their production defaults.
    struct Legacy<'a>(&'a Fx);

    impl World for Legacy<'_> {
        fn fn_sig(&self, seal: Seal, item: ItemKey) -> Fetch<Option<FnSig<'_>>> {
            self.0.fn_sig(seal, item)
        }
        fn predicates(&self, seal: Seal, item: ItemKey) -> Fetch<Predicates<'_>> {
            self.0.predicates(seal, item)
        }
        fn adt(&self, seal: Seal, item: ItemKey) -> Fetch<Option<Adt<'_>>> {
            self.0.adt(seal, item)
        }
        fn impls_of(&self, seal: Seal, trait_: ItemKey, shape: Shape) -> Fetch<&[ItemKey]> {
            self.0.impls_of(seal, trait_, shape)
        }
        fn impl_header(&self, seal: Seal, item: ItemKey) -> Fetch<Option<ImplHeader<'_>>> {
            self.0.impl_header(seal, item)
        }
        fn inherent(&self, seal: Seal, shape: Shape, name: Name) -> Fetch<&[AssocItem]> {
            self.0.inherent(seal, shape, name)
        }
        fn assoc_item(&self, seal: Seal, container: ItemKey, name: Name) -> Fetch<Option<AssocItem>> {
            self.0.assoc_item(seal, container, name)
        }
        fn traits_in_scope(&self, seal: Seal, scope: ScopeId) -> Fetch<&[ItemKey]> {
            self.0.traits_in_scope(seal, scope)
        }
        fn resolve_path(&self, seal: Seal, scope: ScopeId, path: PathIdx, segments: &[Name]) -> Fetch<crate::path_miss::PathAnswer> {
            self.0.resolve_path(seal, scope, path, segments)
        }
        fn lang_item(&self, seal: Seal, item: LangItem) -> Fetch<Option<ItemKey>> {
            self.0.lang_item(seal, item)
        }
        fn lang_path(&self, seal: Seal, item: LangItem) -> Fetch<Option<Def>> {
            self.0.lang_path(seal, item)
        }
        fn const_value(&self, seal: Seal, item: ItemKey) -> Fetch<Option<u64>> {
            self.0.const_value(seal, item)
        }
        fn opaque_hidden(&self, seal: Seal, item: ItemKey) -> Fetch<Option<Hidden<'_>>> {
            self.0.opaque_hidden(seal, item)
        }
        fn closure(&self, seal: Seal, owner: ItemKey, ordinal: u32) -> Fetch<Option<ClosureFacts<'_>>> {
            self.0.closure(seal, owner, ordinal)
        }
        fn attrs(&self, seal: Seal, item: ItemKey) -> Fetch<TypeAttrs> {
            self.0.attrs(seal, item)
        }
        fn trait_def(&self, seal: Seal, trait_: ItemKey) -> Fetch<Option<TraitDef<'_>>> {
            self.0.trait_def(seal, trait_)
        }
        fn assoc_parent(&self, seal: Seal, item: ItemKey) -> Fetch<Option<AssocParent>> {
            self.0.assoc_parent(seal, item)
        }
        fn const_holds(&self, seal: Seal, cond: ItemKey, args: &[PTy], types: PTys<'_>) -> Fetch<ConstHolds> {
            self.0.const_holds(seal, cond, args, types)
        }
        fn const_params(&self, seal: Seal, item: ItemKey) -> Fetch<ConstParams<'_>> {
            self.0.const_params(seal, item)
        }
    }

    #[test]
    fn subset_preserves_fixed_effects_and_free_variables() -> Result<(), EffectPolyError> {
        let state = EffectSet::STATE;
        let block = EffectSet::BLOCK;
        let both = EffectRow::concrete(state.union(block));
        assert_eq!(check_effect_subset(EffectRow::concrete(state), both), Ok(()));
        assert!(check_effect_subset(EffectRow::concrete(state.union(EffectSet::SUSPEND)), both).is_err());
        let e = EffectVar(1);
        let other = EffectVar(2);
        let open = EffectRow::poly(state, e);
        for base in [EffectSet::HOST_ALL, EffectSet::ALL_HOST_AND_DEVICE] {
            for allowed in [EffectRow::concrete(base), EffectRow::poly(base, other)] {
                assert_eq!(check_effect_subset(open, allowed).is_ok(), open.is_subrow_of(allowed));
            }
        }
        assert!(check_effect_subset(EffectRow::poly(state, other), open).is_err());
        assert!(check_effect_subset(open, both).is_err());
        assert!(check_effect_subset(EffectRow::poly(EffectSet::SUSPEND, e), open).is_err());
        assert_eq!(check_effect_subset(EffectRow::poly(EffectSet::PURE, e), open), Ok(()));
        for base in [EffectSet::PURE, state] {
            let row = EffectRow::poly(base, e);
            assert_eq!(unify_callback_row_vars(row, &[])?, None);
            let subst = unify_callback_row_vars(row, &[EffectRow::concrete(block)])?;
            let required = instantiate_effect_row(row, subst)?;
            assert_eq!(required.as_concrete(), Some(base.union(block)));
            assert_eq!(subset(required, both.into()), Ok(()));
            assert!(subset(required, state.into()).is_err());
            let subst = unify_callback_row_vars(row, &[EffectRow::poly(block, other), EffectRow::PURE])?;
            assert_eq!(instantiate_effect_row(row, subst)?, EffectRowSet::poly(base.union(block), other));
            let callbacks = [EffectRow::poly(block, other), EffectRow::poly(state, EffectVar(3))];
            let subst = unify_callback_row_vars(row, &callbacks)?;
            let combined = instantiate_effect_row(row, subst)?;
            assert_eq!(combined.base(), state.union(block));
            assert_eq!(combined.vars(), &[other, EffectVar(3)]);
        }
        Ok(())
    }

    struct Cfg;
    impl blaze_zir::body::Cfg for Cfg {
        fn atom(&mut self, _: &str, _: Option<&str>) -> blaze_zir::body::CfgAnswer {
            blaze_zir::body::CfgAnswer::Yes
        }
    }

    #[test]
    fn written_callable_rows_preserve_capture_and_tail() -> Result<(), &'static str> {
        use blaze_ty::CallableCapture::{Move, None, Ref, RefMut};
        use blaze_zir::body::{TypeId, head};
        for (src, capture) in [
            ("type F = fn() -> B / e;", None),
            ("type F = &mut &fn() -> B / e;", None),
            ("type F = fn[&]() -> B / e;", Ref),
            ("type F = fn[&mut]() -> B / e;", RefMut),
            ("type F = fn[move]() -> B / e;", Move),
            ("type F = Fn() -> B / e;", Ref),
            ("type F = FnMut() -> B / e;", RefMut),
            ("type F = FnOnce() -> B / e;", Move),
        ] {
            let lowered = blaze_zir::body::lower_signature_with_extensions(
                src, blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
                &mut Cfg, blaze_own::testing::heap().alloc(),
            ).map_err(|_| "signature lowering")?;
            let view = lowered.view();
            let id = TypeId(view.head_opt(head::TY).ok_or("missing alias")?);
            let (mode, row) = super::decode_zir_callable(&view, id)
                .map_err(|_| "bad callable")?.ok_or("missing callable")?;
            assert_eq!(mode, capture, "{src}");
            assert_eq!(row.var_count(), 1);
            assert!(subset(row, row).is_ok());
            assert!(subset(row, EffectRowSet::PURE).is_err());
            assert!(subset(EffectSet::BLOCK.into(), row).is_err());
        }
        Ok(())
    }

    #[test]
    fn repeated_tail_names_share_slots_and_distinct_tails_stay_separate() -> Result<(), &'static str> {
        let lowered = blaze_zir::body::lower_signature_with_extensions(
            "fn run(a: fn() / x, b: fn() / x, c: fn() / y, d: fn() / e) / e {}",
            blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
            &mut Cfg, blaze_own::testing::heap().alloc(),
        ).map_err(|_| "signature lowering")?;
        let view = lowered.view();
        let params = view.rows(view.fn_param_rows().ok_or("parameters")?).map_err(|_| "parameter rows")?;
        assert_eq!(params.len(), 4);
        for (&param, slot) in params.iter().zip([1, 1, 2, 0]) {
            let ty = blaze_zir::body::Param::decode(param).map_err(|_| "parameter")?.ty.ok_or("type")?;
            let cb = super::decode_zir_callable(&view, ty).map_err(|_| "callable")?.ok_or("callback")?;
            assert_eq!(cb.1.vars(), &[EffectVar(slot)]);
        }
        Ok(())
    }

    #[test]
    fn borrowed_pointer_preserves_omitted_pure_row() -> Result<(), &'static str> {
        use blaze_zir::body::{TypeId, head};
        let lowered = blaze_zir::body::lower_signature_with_extensions(
            "type F = &fn();", blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
            &mut Cfg, blaze_own::testing::heap().alloc(),
        ).map_err(|_| "signature lowering")?;
        let view = lowered.view();
        let id = TypeId(view.head_opt(head::TY).ok_or("missing alias")?);
        let contract = super::decode_zir_callable(&view, id).map_err(|_| "bad callable")?;
        assert_eq!(contract, Some((blaze_ty::CallableCapture::None, EffectRowSet::PURE)));
        Ok(())
    }

    #[test]
    fn decode_retains_intrinsics_and_tail_and_rejects_capabilities() -> Result<(), EffectRowDecodeError> {
        let decode = |source: &str| {
            let lowered = match blaze_zir::body::lower_signature_with_extensions(
                source,
                blaze_surface::Edition::E2024,
                blaze_zir::Extensions::ALL_BLAZE,
                &mut Cfg,
                blaze_own::testing::heap().alloc(),
            ) {
                Ok(lowered) => lowered,
                Err(need) => panic!("cannot lower fixture {source}: {need:?}"),
            };
            let view = lowered.view();
            let row = view.fn_effect_row()?.ok_or(EffectRowDecodeError::MissingVariable)?;
            decode_zir_effect_row(&view, row)
        };
        let decoded = decode("fn open<E>() / {state, block | E} {}")?;
        assert_eq!(decoded.base(), EffectSet::STATE.union(EffectSet::BLOCK));
        assert_eq!(decoded.var_count(), 1);
        for source in ["fn f() / {alloc} {}", "fn f() / {fs} {}", "fn f() / {net} {}"] {
            assert!(matches!(decode(source), Err(EffectRowDecodeError::UnknownEffect(_))));
        }
        Ok(())
    }

    #[test]
    fn generic_data_does_not_supply_a_callback_row() -> Result<(), Stop> {
        use crate::machine::Plant;
        use crate::world::Reads;

        let alloc = blaze_own::testing::heap().alloc();
        let mut fx = Fx::new();
        let unit = fx.unit();
        let once = fx.tr("FnOnce", 2, Default::default(), &["Output"]);
        fx.lang(crate::LangItem::FnOnce, once);
        let data = fx.param(0);
        let callback = fx.param(1);
        let borrowed = fx.r(crate::Mutbl::Mut, callback);
        let self_bound = fx.bound(once, &[data, unit]);
        let task = fx.tr("Task", 1, [self_bound].into(), &[]);
        let bound = fx.bound(once, &[callback, unit]);
        let owner = fx.func("invoke", 2, &[data, borrowed], unit, [bound].into());
        fx.finish();
        let mut body = Bb::new();
        let root = body.bool();
        let mut types = InferCtx::analysis_in(alloc);
        let reads = Reads::new_in(&fx, alloc);
        let mut m = Machine::new_in(body.view(owner, root), reads, &mut types, Plant::None, alloc)?;
        let data = m.mk(TyView::Param(0))?;
        let callback = m.mk(TyView::Param(1))?;
        assert!(!m.callback_input(data)?);
        assert!(m.callback_input(callback)?);
        assert!(!m.declared_callback(owner, 0)?);
        assert!(m.declared_callback(owner, 1)?);
        let args = m.mk_list(&[])?;
        let principal = m.mk(TyView::ExTrait(task, args))?;
        let bounds = m.mk_list(&[principal])?;
        let object = m.mk(TyView::Dynamic(bounds))?;
        assert!(m.callback_input(object)?);
        Ok(())
    }

}

