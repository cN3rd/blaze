//! A catch-all hides newly added enum variants, even when the arm has a guard.
//! Inspect only the discriminant pattern. Payloads such as `Some(_)` are fine.

use alloc::vec::Vec;
use foldhash::fast::FixedState;
use hashbrown::HashSet as Set;

use super::args_inline::TypedFinding;
use crate::body::{Expr, Pat};
use crate::columns::UnionPat;
use crate::diag::At;
use crate::error::{CheckError, Stop, table_alloc};
use crate::ids::{ExprId, PatId};
use crate::machine::Machine;
use crate::ty::{TyView, TypeCtx};
use crate::world::{AdtKind, Def, World};

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, W, C> {
    pub(crate) fn check_wildcard_enum_match(&mut self) -> Result<(), Stop> {
        let body = self.body;
        let mut errors = Set::with_hasher(FixedState::default());
        for diag in self.diags.iter() {
            {
                let table = &mut errors;
                let key = diag.at;
                let reserved = if table.contains(&key) { Ok(()) } else { table.try_reserve(1) };
                reserved.map(|()| table.replace(key))
            }
            .map_err(table_alloc)?;
        }
        let mut variants = None;
        let mut pending = Vec::new();
        'matches: for (ix, &expr) in body.exprs.iter().enumerate() {
            let Expr::Match { scrutinee, arms } = expr else { continue };
            let match_expr = ExprId(crate::table_index(ix)?);
            if body.synthetic_matches.binary_search(&match_expr).is_ok()
                || errors.contains(&At::Expr(match_expr))
                || errors.contains(&At::Expr(scrutinee))
            {
                continue;
            }
            let &raw = self
                .expr_ty
                .get(scrutinee.ix())
                .ok_or(CheckError::Malformed(crate::Malformed::Expr(scrutinee)))?;
            let peeled = self.peel_refs_resolved(raw)?;
            let TyView::Adt(key, _) = self.view(peeled) else { continue };
            let arms = body.arm_list(arms)?;
            let mut remaining = super::match_exhaust::MAX_CELLS;
            for arm in arms {
                if errors.contains(&At::Expr(arm.body))
                    || arm.guard.is_some_and(|g| errors.contains(&At::Expr(g)))
                    || self.pat_contains_missing(arm.pat, &mut pending, &mut remaining, |p| {
                        errors.contains(&At::Pat(p))
                    })?
                {
                    continue 'matches;
                }
            }
            if !self.reads.adt(key)?.is_some_and(|adt| adt.kind == AdtKind::Enum) {
                continue;
            }
            if self.open_enum(key)? {
                continue;
            }

            for arm in arms {
                // The whole tree has already been validated. Visit only top-level alternatives in source order.
                pending.clear();
                pending.push(arm.pat);
                while let Some(p) = pending.pop() {
                    match body.pat(p)? {
                        Pat::Wild => {}
                        Pat::Bind { sub: None, .. } => {
                            let resolved = match &mut variants {
                                Some(ids) => ids,
                                slot @ None => slot.insert(self.resolved_variant_pats()?),
                            };
                            if resolved.contains(&p) {
                                continue;
                            }
                        }
                        Pat::Ref { inner, .. } | Pat::Bind { sub: Some(inner), .. } => {
                            pending.push(inner);
                            continue;
                        }
                        Pat::Or { alts } => {
                            for &alt in body.pat_list(alts)?.iter().rev() {
                                pending.push(alt);
                            }
                            continue;
                        }
                        Pat::Missing
                        | Pat::Tuple { .. }
                        | Pat::Lit(_)
                        | Pat::NegLit(_)
                        | Pat::Path(_)
                        | Pat::TupleStruct { .. }
                        | Pat::Struct { .. }
                        | Pat::Record { .. }
                        | Pat::Slice { .. }
                        | Pat::Range { .. }
                        | Pat::Regex { .. } => continue,
                    }
                    let at = self.range_of(At::Pat(p));
                    self.typed_findings.push(TypedFinding::WildcardEnumMatch { enum_adt: key, at });
                    break;
                }
            }
        }
        Ok(())
    }

    /// Index constructor and union variant resolutions once per body,
    /// only when a bare identifier actually needs disambiguation.
    fn resolved_variant_pats(&self) -> Result<Set<PatId, FixedState>, CheckError> {
        let mut ids = Set::with_hasher(FixedState::default());
        for &(at, def) in self.defs.iter() {
            if let (At::Pat(id), Def::Ctor { .. } | Def::Const(_)) = (at, def) {
                {
                    let table = &mut ids;
                    let key = id;
                    let reserved = if table.contains(&key) { Ok(()) } else { table.try_reserve(1) };
                    reserved.map(|()| table.replace(key))
                }
                .map_err(table_alloc)?;
            }
        }
        for &(id, kind) in self.union_pats.iter() {
            if matches!(kind, UnionPat::Variant(_)) {
                {
                    let table = &mut ids;
                    let key = id;
                    let reserved = if table.contains(&key) { Ok(()) } else { table.try_reserve(1) };
                    reserved.map(|()| table.replace(key))
                }
                .map_err(table_alloc)?;
            }
        }
        Ok(ids)
    }
}
