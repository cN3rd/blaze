//! What only `unsafe` code may do (E0133): one pass over the body after the end sequence, when
//! every type, callee and path is settled, in the same check and so in the same record and
//! read list as the types it reads (rules work-once and keys-cover-every-input).
//!
//! The rule is the Reference's, "Unsafety": "the following language level features cannot be
//! used in the safe subset of Rust: dereferencing a raw pointer; reading or writing a mutable or
//! unsafe external static variable; accessing a field of a union, other than to assign to it;
//! calling an unsafe function (including an intrinsic or foreign function); calling a safe
//! function marked with a `target_feature` from a function that does not have a `target_feature`
//! attribute enabling the same features; ... inline assembly". Each is legal only inside an
//! `unsafe` block or the body of an `unsafe fn` ("Unsafe functions", "Unsafe blocks").
//!
//! The context is lexical: a closure, an `async` block and an inline `const` take the context
//! they are written in, so an operation in a closure written inside `unsafe { .. }` is inside
//! it, and an `unsafe` block a macro's expansion writes covers what is written inside that
//! block, whoever wrote it, and nothing outside it.
//!
//! The exceptions the Reference states, each by its words:
//! - "Raw borrow operators": `&raw const *p` "is safe ... the dereference itself is not
//!   performed", and `&raw const STATIC_MUT` (`&raw const` of a `static mut` or an extern
//!   static) is safe ("Mutable statics": "taking a raw pointer to one is safe"); a chain of
//!   union fields under `&raw` (`&raw const u.f`, `&raw const (*p).f` for a union `*p`) is a
//!   place, never a read, so it is safe too. The operand of the dereference is still checked.
//! - "Unions", "Writing to unions": a write of a union field is safe. The place is the left
//!   side of `=` through fields and parentheses (`u.f = x`, `u.s.g = x`); `u.f += 1` reads the
//!   field, and a pattern that binds or tests a union field (`let U { f } = u`) reads it, where
//!   `U { f: _ }` does not.
//!
//! A scoped block or function grants only its listed hazards. An inner unsafe scope replaces
//! the outer grant. In an `unsafe fn`'s body outside any `unsafe` block, an authorized operation
//! is allowed. From edition
//! 2024 it is the `unsafe-op-in-unsafe-fn` lint's finding (rustc's `unsafe_op_in_unsafe_fn`,
//! warn by default there), a [`TypedFinding`] with no level (rule 81); before 2024 that lint is
//! allowed by default, so nothing is filed.
//!
//! A safe `#[target_feature]` fn called from a body with its own `#[target_feature]` is legal
//! when the body enables every feature of the callee; the world does not answer feature SETS
//! yet (rules/target_feature.rs), so that call is [`Undecided`], said by name in the record and
//! never taken as an error or a pass (stdarch calls such fns so throughout:
//! `vmovl_high_s8` calls `vget_high_s8`, core_arch aarch64/neon/generated.rs).
//!
//! Like rustc, the pass does not run over a body with type errors: what an expression is (a
//! raw pointer, a union) is unknown at an error type, and the errors are the program's to fix
//! first.

use alloc::vec::Vec;
use blaze_zir::UnsafeHazards;
use edition::{UnsafeHazard, UnsafeHazardSet};

use crate::body::{Expr, Pat, Stmt, UnOp};
use crate::diag::{About, At, DiagCode, UnsafeOp};
use crate::error::{CheckError, Limit, Malformed, Stop, table_alloc};
use crate::ids::{Abi, Edition, ExprId, ItemKey, Mutbl, Name, PatId, Range, Safety};
use crate::machine::Machine;
use crate::rules::args_inline::TypedFinding;
use crate::rules::target_feature::Gate;
use crate::ty::{Ty, TyView, TypeCtx};
use crate::world::{AdtKind, Def, World};

/// What the unsafety pass could not decide in a body: no error and no pass, filed as "not
/// checked" by the command that prints the body's verdict (rule 3: never quietly a pass).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Undecided {
    /// A call of the safe `#[target_feature]` fn `callee` from a body with a
    /// `#[target_feature]` of its own: legal when the body enables every feature of `callee`,
    /// which the world does not answer yet (the module doc).
    TargetFeatureCall { callee: ItemKey, at: Range },
}

impl Undecided {
    /// Its item-relative range (rule 71).
    pub const fn at(&self) -> Range {
        match *self {
            Undecided::TargetFeatureCall { at, .. } => at,
        }
    }

    /// Why it is not checked, in words a person reads.
    pub const fn says(&self) -> &'static str {
        match self {
            Undecided::TargetFeatureCall { .. } => {
                "a call of a safe `#[target_feature]` fn from a body with its own `#[target_feature]`: whether the body enables every feature of the callee is not read (the world gives no feature sets)"
            }
        }
    }

    /// The order the record keeps them in: by place (rule 25).
    pub const fn order(&self) -> (u32, u32) {
        let at = self.at();
        (at.start, at.end)
    }
}

impl UnsafeOp {
    /// The source language distinguishes union reads from transmutes. The legacy capability
    /// table below deliberately groups them together, so its bits cannot represent this check.
    fn required_hazards(self) -> UnsafeHazardSet {
        UnsafeHazardSet::singleton(match self {
            Self::RawDeref => UnsafeHazard::Ptr,
            // Reifying an item into an unsafe fn pointer erases its hazard contract.
            Self::Call(None) => return UnsafeHazardSet::ALL,
            Self::Call(Some(_)) | Self::ExternStatic(_) => UnsafeHazard::Ffi,
            Self::MutStatic(_) => UnsafeHazard::Sync,
            Self::UnionField => UnsafeHazard::UnionField,
            Self::InlineAsm | Self::TargetFeatureCall(_) => UnsafeHazard::InlineAsm,
        })
    }
}

/// The most parentheses looked through under one `&raw` (rule 18).
const MOST_PEELS: u32 = 256;

/// What covers an expression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctx {
    /// Nothing: an operation here is E0133.
    Safe,
    /// The body of an `unsafe fn`, and no `unsafe` block. From edition 2024 an authorized
    /// operation here is the `unsafe_op_in_unsafe_fn` lint's finding (the Edition Guide,
    /// "unsafe_op_in_unsafe_fn warning": "the body of an unsafe function is no longer treated
    /// as an unsafe block"); before 2024 that lint is allowed by default and nothing is filed.
    UnsafeFn(UnsafeHazardSet),
    Block(UnsafeHazardSet),
}

impl Ctx {
    /// A grant can be skipped only when there is no 2024 lint to record either.
    fn skips(self, edition: Edition, required: UnsafeHazardSet) -> bool {
        match self {
            Self::Safe => false,
            Self::UnsafeFn(set) => edition < Edition::E2024 && required.is_subset_of(set),
            Self::Block(set) => required.is_subset_of(set),
        }
    }
}

/// One expression to visit: what covers it, and whether it is the place the left side of `=`
/// writes (a union field there is written, not read).
#[derive(Clone, Copy)]
struct Visit {
    e: ExprId,
    ctx: Ctx,
    assigned: bool,
}

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, W, C> {
    fn unsafe_grant(&mut self, hazards: UnsafeHazards, at: At) -> UnsafeHazardSet {
        let about = match hazards {
            UnsafeHazards::Unscoped => return UnsafeHazardSet::ALL,
            UnsafeHazards::Scoped(_) => About::Rule {
                rule: "unsafe.hazards",
                says: "this edition does not permit scoped unsafe hazards",
            },
            UnsafeHazards::Invalid => {
                About::Rule { rule: "unsafe.hazards", says: "invalid unsafe hazard declaration" }
            }
        };
        self.diag(DiagCode::RequiresUnsafe, at, about);
        UnsafeHazardSet::EMPTY
    }

    /// The unsafety pass (the module doc), after the end sequence.
    pub(crate) fn unsafety(&mut self) -> Result<(), Stop> {
        if self.errors > 0 {
            return Ok(());
        }
        let body = self.body;
        // The owner's context: an `unsafe fn`'s body ("Unsafe functions"). A const, a static,
        // or a fn with no signature in the world is a safe context.
        let owner = match self.reads.fn_sig(body.owner)? {
            Some(sig) if sig.header.safety == Safety::Unsafe => {
                // A copied body can omit signature syntax. Neither source may widen
                // the other's grant, including when one declaration is invalid.
                let hazards = match (body.fn_hazards(), self.reads.fn_unsafe_hazards(body.owner)?) {
                    (Some(UnsafeHazards::Invalid), _) | (_, Some(UnsafeHazards::Invalid)) => {
                        UnsafeHazards::Invalid
                    }
                    (Some(UnsafeHazards::Scoped(a)), Some(UnsafeHazards::Scoped(b))) => {
                        UnsafeHazards::Scoped(a.intersection(b))
                    }
                    (Some(UnsafeHazards::Scoped(set)), _)
                    | (_, Some(UnsafeHazards::Scoped(set))) => UnsafeHazards::Scoped(set),
                    (
                        None | Some(UnsafeHazards::Unscoped),
                        None | Some(UnsafeHazards::Unscoped),
                    ) => UnsafeHazards::Unscoped,
                };
                Ctx::UnsafeFn(self.unsafe_grant(hazards, At::Body))
            }
            Some(_) | None => {
                if body.fn_hazards().is_some() {
                    self.diag(
                        DiagCode::RequiresUnsafe,
                        At::Body,
                        About::Rule {
                            rule: "unsafe.hazards",
                            says: "unsafe hazards require an unsafe function signature",
                        },
                    );
                }
                Ctx::Safe
            }
        };
        // The settled facts, each sorted by expression for a binary search.
        let mut union_fields = alloc::vec::Vec::<ExprId>::new();
        ({ crate::error::extend(&mut union_fields, &self.union_fields) }).map_err(table_alloc)?;
        union_fields.sort_unstable();
        union_fields.dedup();
        let mut statics = alloc::vec::Vec::<(ExprId, ItemKey, Mutbl)>::new();
        for &(at, def) in self.defs.iter() {
            if let (At::Expr(e), Def::Static(k, m)) = (at, def) {
                statics.push((e, k, m));
            }
        }
        statics.sort_unstable_by_key(|s| s.0);
        // The places under `&raw` whose operation is no read (the module doc): a deref of a
        // raw pointer, a static, a union field of the chain.
        let mut raw_places = alloc::vec::Vec::<ExprId>::new();
        for &x in body.exprs {
            if let Expr::RawRef { operand, .. } = x {
                self.raw_place(operand, &union_fields, &mut raw_places)?;
            }
        }
        raw_places.sort_unstable();
        // The walk, from the root and the fn's parameters, each node once.
        let mut stack = alloc::vec::Vec::<Visit>::new();
        let mut pats = alloc::vec::Vec::<PatId>::new();
        let mut kids = alloc::vec::Vec::<ExprId>::new();
        for &p in body.params {
            self.union_pats(p, owner, &mut pats)?;
        }
        stack.push(Visit { e: body.root, ctx: owner, assigned: false });
        let mut remaining = body.exprs.len().saturating_mul(4).saturating_add(64);
        while let Some(Visit { e, ctx, assigned }) = stack.pop() {
            // Each node is under one parent, so the walk meets it once; the bound is the
            // frame column's (rule 18), past which the body is malformed.
            remaining = remaining.checked_sub(1).ok_or(CheckError::Limit(Limit::Steps))?;
            let x = body.expr(e)?;
            let ctx = if let Some(hazards) = body.block_hazards(e) {
                Ctx::Block(self.unsafe_grant(hazards, At::Expr(e)))
            } else {
                ctx
            };
            let open = !ctx.skips(body.edition, UnsafeHazardSet::ALL);
            let raw = raw_places.binary_search(&e).is_ok();
            match x {
                Expr::Call { callee, .. } => match self.last_callee(e) {
                    Some((k, _)) => self.unsafe_call(e, k, ctx)?,
                    None if open => {
                        // expr_call commits the selected autoderef step on the callee.
                        // Its source can be an arbitrary Deref<Target = unsafe fn()>.
                        let mut ty = self
                            .adjust
                            .last_ty(callee)
                            .or_else(|| self.expr_ty.get(callee.ix()).copied())
                            .ok_or(CheckError::Malformed(Malformed::Expr(callee)))?;
                        if matches!(self.view(ty), TyView::Alias { .. }) {
                            ty = self.try_structurally_resolve(ty)?;
                        }
                        if matches!(self.view(ty), TyView::FnPtr(_, h) if h.safety == Safety::Unsafe)
                        {
                            self.refuse(ctx, At::Expr(e), UnsafeOp::Call(None))?;
                        }
                    }
                    None => {}
                },
                Expr::MethodCall { .. } => {
                    if let Some((k, _)) = self.last_callee(e) {
                        self.unsafe_call(e, k, ctx)?;
                    }
                }
                Expr::Unary { op: UnOp::Deref, operand } if open && !raw => {
                    let mut ty = *self
                        .expr_ty
                        .get(operand.ix())
                        .ok_or(CheckError::Malformed(Malformed::Expr(operand)))?;
                    if matches!(self.view(ty), TyView::Alias { .. }) {
                        ty = self.try_structurally_resolve(ty)?;
                    }
                    if matches!(self.view(ty), TyView::Ptr(..)) {
                        self.refuse(ctx, At::Expr(e), UnsafeOp::RawDeref)?;
                    }
                }
                Expr::Path(_) if open && !raw => {
                    if let Ok(i) = statics.binary_search_by_key(&e, |s| s.0) {
                        let &(_, k, m) =
                            statics.get(i).ok_or(CheckError::Malformed(Malformed::Expr(e)))?;
                        // A foreign header and mutable storage impose independent obligations.
                        let mut required = UnsafeHazardSet::EMPTY;
                        if m == Mutbl::Mut {
                            required = required.insert(UnsafeHazard::Sync);
                        }
                        if self.reads.fn_sig(k)?.is_some_and(|s| {
                            s.header.safety == Safety::Unsafe
                                || (m == Mutbl::Mut && s.header.abi != Abi::Rust)
                        }) {
                            required = required.insert(UnsafeHazard::Ffi);
                        }
                        if !required.is_empty() {
                            let op = if required.contains(UnsafeHazard::Ffi) {
                                UnsafeOp::ExternStatic(k)
                            } else {
                                UnsafeOp::MutStatic(k)
                            };
                            self.check_hazards(ctx, At::Expr(e), op, required)?;
                        }
                    }
                }
                Expr::Field { .. } | Expr::TupleField { .. }
                    if open && !raw && !assigned && union_fields.binary_search(&e).is_ok() =>
                {
                    self.refuse(ctx, At::Expr(e), UnsafeOp::UnionField)?;
                }
                // `naked_asm!` inside a `#[unsafe(naked)]` fn is safe to write without an
                // enclosing `unsafe` block (RFC 2972: `#[unsafe(naked)]` is the unsafe boundary).
                Expr::Asm { options, .. } if open && (options & crate::asm::ASM_NAKED) == 0 => {
                    self.refuse(ctx, At::Expr(e), UnsafeOp::InlineAsm)?;
                }
                Expr::Missing
                | Expr::Lit(..)
                | Expr::Local(..)
                | Expr::Path(..)
                | Expr::Paren(..)
                | Expr::Block { .. }
                | Expr::If { .. }
                | Expr::Let { .. }
                | Expr::Match { .. }
                | Expr::Loop { .. }
                | Expr::Break { .. }
                | Expr::Continue { .. }
                | Expr::Return { .. }
                | Expr::Become { .. }
                | Expr::Field { .. }
                | Expr::TupleField { .. }
                | Expr::Unary { .. }
                | Expr::Binary { .. }
                | Expr::Assign { .. }
                | Expr::AssignOp { .. }
                | Expr::Ref { .. }
                | Expr::Cast { .. }
                | Expr::Tuple { .. }
                | Expr::Array { .. }
                | Expr::Repeat { .. }
                | Expr::Struct { .. }
                | Expr::Record { .. }
                | Expr::Index { .. }
                | Expr::Closure { .. }
                | Expr::FormatArgs { .. }
                | Expr::Await(..)
                | Expr::Do(..)
                | Expr::Defer(..)
                | Expr::AsyncBlock { .. }
                | Expr::Underscore
                | Expr::OffsetOf { .. }
                | Expr::RawRef { .. }
                | Expr::OutRef { .. }
                | Expr::ConstBlock { .. }
                | Expr::Asm { .. } => {}
            }
            // The patterns this node binds, in its context.
            match x {
                Expr::Block { stmts, .. } | Expr::ConstBlock { stmts, .. } => {
                    for &s in body.stmt_list(stmts)? {
                        if let Stmt::Let { pat, .. } = body.stmt(s)? {
                            self.union_pats(pat, ctx, &mut pats)?;
                        }
                    }
                }
                Expr::Let { pat, .. } => self.union_pats(pat, ctx, &mut pats)?,
                Expr::Match { arms, .. } => {
                    for arm in body.arm_list(arms)? {
                        self.union_pats(arm.pat, ctx, &mut pats)?;
                    }
                }
                Expr::Closure { params, .. } => {
                    for &p in body.pat_list(params)? {
                        self.union_pats(p, ctx, &mut pats)?;
                    }
                }
                Expr::Missing
                | Expr::Lit(..)
                | Expr::Local(..)
                | Expr::Path(..)
                | Expr::Paren(..)
                | Expr::If { .. }
                | Expr::Loop { .. }
                | Expr::Break { .. }
                | Expr::Continue { .. }
                | Expr::Return { .. }
                | Expr::Become { .. }
                | Expr::Call { .. }
                | Expr::MethodCall { .. }
                | Expr::Field { .. }
                | Expr::TupleField { .. }
                | Expr::Unary { .. }
                | Expr::Binary { .. }
                | Expr::Assign { .. }
                | Expr::AssignOp { .. }
                | Expr::Ref { .. }
                | Expr::Cast { .. }
                | Expr::Tuple { .. }
                | Expr::Array { .. }
                | Expr::Repeat { .. }
                | Expr::Struct { .. }
                | Expr::Record { .. }
                | Expr::Index { .. }
                | Expr::FormatArgs { .. }
                | Expr::Await(..)
                | Expr::Do(..)
                | Expr::Defer(..)
                | Expr::AsyncBlock { .. }
                | Expr::Underscore
                | Expr::OffsetOf { .. }
                | Expr::RawRef { .. }
                | Expr::OutRef { .. }
                | Expr::Asm { .. } => {}
            }
            kids.clear();
            body.children(x, &mut kids)?;
            if kids.len() > remaining.saturating_sub(stack.len()) {
                return Err(CheckError::Limit(Limit::Steps).into());
            }
            // Pushed in reverse, so the walk meets them in source order.
            for &k in kids.iter().rev() {
                let assigned = match x {
                    // The written place: its first node, and on down through fields and
                    // parentheses (the module doc).
                    Expr::Assign { lhs, .. } => k == lhs,
                    Expr::Field { .. } | Expr::TupleField { .. } | Expr::Paren(_) => assigned,
                    Expr::Missing
                    | Expr::Lit(..)
                    | Expr::Local(..)
                    | Expr::Path(..)
                    | Expr::Block { .. }
                    | Expr::If { .. }
                    | Expr::Let { .. }
                    | Expr::Match { .. }
                    | Expr::Loop { .. }
                    | Expr::Break { .. }
                    | Expr::Continue { .. }
                    | Expr::Return { .. }
                    | Expr::Become { .. }
                    | Expr::Call { .. }
                    | Expr::MethodCall { .. }
                    | Expr::Unary { .. }
                    | Expr::Binary { .. }
                    | Expr::AssignOp { .. }
                    | Expr::Ref { .. }
                    | Expr::Cast { .. }
                    | Expr::Tuple { .. }
                    | Expr::Array { .. }
                    | Expr::Repeat { .. }
                    | Expr::Struct { .. }
                    | Expr::Record { .. }
                    | Expr::Index { .. }
                    | Expr::Closure { .. }
                    | Expr::FormatArgs { .. }
                    | Expr::Await(..)
                    | Expr::Do(..)
                    | Expr::Defer(..)
                    | Expr::AsyncBlock { .. }
                    | Expr::Underscore
                    | Expr::OffsetOf { .. }
                    | Expr::RawRef { .. }
                    | Expr::OutRef { .. }
                    | Expr::ConstBlock { .. }
                    | Expr::Asm { .. } => false,
                };
                stack.push(Visit { e: k, ctx, assigned });
            }
        }
        Ok(())
    }

    /// The operation `op` at `at`, met in `ctx`: E0133 in a safe context or in an unsafe
    /// scope that lacks the required hazard. In an `unsafe fn`'s body from edition
    /// 2024 the `unsafe-op-in-unsafe-fn` lint's finding (no level: rule 81), before 2024 nothing
    /// ([`Ctx::UnsafeFn`]).
    fn refuse(&mut self, ctx: Ctx, at: At, op: UnsafeOp) -> Result<(), Stop> {
        self.check_hazards(ctx, at, op, op.required_hazards())
    }

    fn check_hazards(
        &mut self,
        ctx: Ctx,
        at: At,
        op: UnsafeOp,
        required: UnsafeHazardSet,
    ) -> Result<(), Stop> {
        if ctx.skips(self.body.edition, required) {
            return Ok(());
        }
        match ctx {
            Ctx::UnsafeFn(set) if required.is_subset_of(set) => {
                let at = self.range_of(at);
                self.typed_findings.push(TypedFinding::UnsafeOpInUnsafeFn { op, at });
            }
            Ctx::Safe | Ctx::Block(_) | Ctx::UnsafeFn(_) => {
                self.diag(DiagCode::RequiresUnsafe, at, About::Unsafe(op))
            }
        }
        Ok(())
    }

    /// A call `e` of the fn item `k`: E0133 when `k` is `unsafe` or a safe `#[target_feature]`
    /// fn in a body that enables none of its features, outside `unsafe`; [`Undecided`] when the
    /// body has features of its own and the outcome would be a finding.
    fn unsafe_call(&mut self, e: ExprId, k: ItemKey, ctx: Ctx) -> Result<(), Stop> {
        if ctx.skips(self.body.edition, UnsafeHazardSet::ALL) {
            return Ok(());
        }
        let (sig, intrinsic) = self.reads.fn_sig_and_intrinsic(k)?;
        let Some(sig) = sig else { return Ok(()) };
        let attrs = self.reads.attrs(k)?;
        if sig.header.safety == Safety::Unsafe {
            if attrs.0 & crate::world::TypeAttrs::DEPRECATED_SAFE_2024 != 0
                && self.body.edition < Edition::E2024
            {
                return Ok(());
            }
            let op = UnsafeOp::Call(Some(k));
            let is_intrinsic = attrs.0 & crate::world::TypeAttrs::INTRINSIC != 0;
            let declared = match self.reads.fn_unsafe_hazards(k)? {
                Some(UnsafeHazards::Scoped(set)) if sig.header.abi != Abi::Rust => {
                    set.insert(UnsafeHazard::Ffi)
                }
                Some(UnsafeHazards::Scoped(set)) => set,
                Some(UnsafeHazards::Invalid) => UnsafeHazardSet::ALL,
                Some(UnsafeHazards::Unscoped) | None if is_intrinsic => UnsafeHazardSet::EMPTY,
                Some(UnsafeHazards::Unscoped) | None => op.required_hazards(),
            };
            if !is_intrinsic {
                return self.check_hazards(ctx, At::Expr(e), op, declared);
            }
            // Missing or unclassified intrinsics remain available under plain unsafe.
            // Never let an alias (e.g. transmute renamed slice_get_unchecked) select a grant.
            let required = match intrinsic {
                Some(name)
                    if name == Name::of("transmute") || name == Name::of("transmute_unchecked") =>
                {
                    UnsafeHazardSet::singleton(UnsafeHazard::Transmute)
                }
                Some(name) if name == Name::of("slice_get_unchecked") => {
                    UnsafeHazardSet::singleton(UnsafeHazard::Bounds)
                }
                Some(_) | None => UnsafeHazardSet::ALL,
            };
            return self.check_hazards(ctx, At::Expr(e), op, declared.union(required));
        }
        match self.feature_gate(attrs, sig.header.safety)? {
            Gate::Open => {}
            Gate::Unsafe => self.refuse(ctx, At::Expr(e), UnsafeOp::TargetFeatureCall(k))?,
            Gate::FeatureBody => {
                let at = self.range_of(At::Expr(e));
                self.undecided.push(Undecided::TargetFeatureCall { callee: k, at });
            }
        }
        Ok(())
    }

    /// The nodes of the place under `&raw` whose operation is no read, pushed onto `out`:
    /// through parentheses and the union fields of the chain, the dereference of a raw pointer
    /// or the static at its base (the module doc).
    fn raw_place(
        &self,
        mut e: ExprId,
        union_fields: &[ExprId],
        out: &mut Vec<ExprId>,
    ) -> Result<(), Stop> {
        for _ in 0..MOST_PEELS {
            match self.body.expr(e)? {
                Expr::Paren(inner) => e = inner,
                Expr::Field { base, .. } | Expr::TupleField { base, .. }
                    if union_fields.binary_search(&e).is_ok() =>
                {
                    out.push(e);
                    e = base;
                }
                Expr::Unary { op: UnOp::Deref, .. } | Expr::Path(_) => {
                    out.push(e);
                    return Ok(());
                }
                Expr::Missing
                | Expr::Lit(..)
                | Expr::Local(..)
                | Expr::Block { .. }
                | Expr::If { .. }
                | Expr::Let { .. }
                | Expr::Match { .. }
                | Expr::Loop { .. }
                | Expr::Break { .. }
                | Expr::Continue { .. }
                | Expr::Return { .. }
                | Expr::Become { .. }
                | Expr::Call { .. }
                | Expr::MethodCall { .. }
                | Expr::Field { .. }
                | Expr::TupleField { .. }
                | Expr::Unary { .. }
                | Expr::Binary { .. }
                | Expr::Assign { .. }
                | Expr::AssignOp { .. }
                | Expr::Ref { .. }
                | Expr::Cast { .. }
                | Expr::Tuple { .. }
                | Expr::Array { .. }
                | Expr::Repeat { .. }
                | Expr::Struct { .. }
                | Expr::Record { .. }
                | Expr::Index { .. }
                | Expr::Closure { .. }
                | Expr::FormatArgs { .. }
                | Expr::Await(..)
                | Expr::Do(..)
                | Expr::Defer(..)
                | Expr::AsyncBlock { .. }
                | Expr::Underscore
                | Expr::OffsetOf { .. }
                | Expr::RawRef { .. }
                | Expr::OutRef { .. }
                | Expr::ConstBlock { .. }
                | Expr::Asm { .. } => return Ok(()),
            }
        }
        Err(CheckError::Limit(Limit::Table).into())
    }

    /// E0133 for each pattern under `p` that reads a union's field outside `unsafe`: a field
    /// pattern of a union struct pattern that is not `_` ("Unions", "Pattern matching on
    /// unions").
    fn union_pats(&mut self, p: PatId, ctx: Ctx, stack: &mut Vec<PatId>) -> Result<(), Stop> {
        if ctx.skips(self.body.edition, UnsafeHazardSet::singleton(UnsafeHazard::UnionField)) {
            return Ok(());
        }
        let body = self.body;
        stack.clear();
        stack.push(p);
        let mut remaining = body.pats.len().saturating_mul(4).saturating_add(64);
        while let Some(p) = stack.pop() {
            remaining = remaining.checked_sub(1).ok_or(CheckError::Limit(Limit::Steps))?;
            let available = remaining.saturating_sub(stack.len());
            match body.pat(p)? {
                Pat::Missing
                | Pat::Wild
                | Pat::Lit(_)
                | Pat::NegLit(_)
                | Pat::Path(_)
                | Pat::Range { .. }
                | Pat::Regex { .. } => {}
                Pat::Bind { sub, .. } => stack.extend(sub),
                Pat::Ref { inner, .. } => stack.push(inner),
                Pat::Tuple { elems, .. }
                | Pat::TupleStruct { elems, .. }
                | Pat::Slice { elems, .. }
                | Pat::Or { alts: elems } => {
                    let children = body.pat_list(elems)?;
                    if children.len() > available {
                        return Err(CheckError::Limit(Limit::Steps).into());
                    }
                    ({ crate::error::extend(&mut *stack, children) }).map_err(table_alloc)?;
                }
                Pat::Struct { fields, .. } => {
                    let fields = body.field_pat_list(fields)?;
                    let union = match self.pat_ty.get(p.ix()).copied() {
                        Some(ty) => self.is_union(ty)?,
                        None => return Err(CheckError::Malformed(Malformed::Pat(p)).into()),
                    };
                    if union {
                        if fields.iter().any(|f| !matches!(body.pat(f.pat), Ok(Pat::Wild))) {
                            self.refuse(ctx, At::Pat(p), UnsafeOp::UnionField)?;
                        }
                    } else {
                        if fields.len() > available {
                            return Err(CheckError::Limit(Limit::Steps).into());
                        }
                        stack.extend(fields.iter().map(|f| f.pat));
                    }
                }
                Pat::Record { fields, .. } => {
                    let fields = body.field_pat_list(fields)?;
                    if fields.len() > available {
                        return Err(CheckError::Limit(Limit::Steps).into());
                    }
                    stack.extend(fields.iter().map(|f| f.pat));
                }
            }
        }
        Ok(())
    }

    /// Whether `t` is a union, through references (a pattern's default binding mode matches
    /// through them).
    fn is_union(&mut self, mut t: Ty) -> Result<bool, Stop> {
        for _ in 0..MOST_PEELS {
            let view = self.view(t);
            if let TyView::Ref(_, inner) | TyView::OutRef(inner) = view {
                t = inner;
            } else if let TyView::Adt(k, _) = view {
                return Ok(self.reads.adt(k)?.is_some_and(|a| a.kind == AdtKind::Union));
            } else {
                return Ok(false);
            }
        }
        Err(CheckError::Limit(Limit::Table).into())
    }
}
