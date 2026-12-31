//! Rebuild sparse rows from their runtime owners. A placeholder has a type, but none
//! of the operations, adjustments or place information of the erased block.

use alloc::vec::Vec;
use hashbrown::HashMap;

use super::Remap;
use crate::body::{BodyView, Expr};
use crate::columns::{Checked, SigFrom, SupertraitOrigin, UsingPassMode};
use crate::coroutine_id::CLOSURE_BASE;
use crate::diag::{Because, Node, UnmetGoal};
use crate::error::table_alloc;
use crate::error::{CheckError, Limit, Malformed};
use crate::ids::{ExprId, ItemKey, List, PatId};
use crate::portable::{PNode, PTy, PTys, PortableTys};
use crate::selected::Selected;
use crate::world::{Needs, ReadList};
use alloc::vec::Vec as Column;

fn signature(map: &Remap, mut from: SigFrom) -> Result<SigFrom, CheckError> {
    match &mut from {
        SigFrom::Clause { expr, .. }
        | SigFrom::Supertrait { origin: SupertraitOrigin::Clause { expr, .. }, .. }
        | SigFrom::Supertrait { origin: SupertraitOrigin::Object { expr }, .. } => {
            *expr = map.operation(*expr)?.ok_or(CheckError::Malformed(Malformed::Expr(*expr)))?;
        }
        SigFrom::Supertrait { origin: SupertraitOrigin::Other, .. }
        | SigFrom::Written
        | SigFrom::Inferred
        | SigFrom::Object
        | SigFrom::FnPtr => {}
    }
    Ok(from)
}

/// A body's portable types are a DAG. Import only nodes reached from surviving rows,
/// memoizing across all roots. Local closure and coroutine identities also live inside
/// types (including nested generic arguments and hidden return types).
struct Types<'a, 's> {
    owner: ItemKey,
    exprs: &'s [Option<ExprId>],
    closures: &'s mut Column<Option<u32>>,
    blocks: &'s mut Column<Option<u32>>,
    src: PTys<'s>,
    dst: PortableTys<'a>,
    // An overlay can share a very large base. Cache only the reachable rows.
    mapped: HashMap<PTy, PTy, foldhash::fast::FixedState>,
    stack: &'s mut Column<(PTy, bool)>,
    children: &'s mut Column<PTy>,
    args: &'s mut Column<PTy>,
}

impl Types<'_, '_> {
    fn ty(&mut self, root: PTy) -> Result<PTy, CheckError> {
        self.stack.push((root, false));
        while let Some((at, expanded)) = self.stack.pop() {
            let mut node = self.src.node(at)?;
            if !self.mapped.contains_key(&at) {
                self.children.clear();
                self.src.collect_children(node, self.children)?;
                if !expanded && !self.children.is_empty() {
                    self.stack.push((at, true));
                    for &child in self.children.iter().rev() {
                        if child.0 >= at.0 {
                            return Err(CheckError::Malformed(Malformed::TypeOrder {
                                node: at.0,
                                child: child.0,
                            }));
                        }
                        self.stack.push((child, false));
                    }
                } else {
                    for child in self.children.iter_mut() {
                        *child = self.mapped.get(child).copied().ok_or(CheckError::Malformed(
                            Malformed::TypeOrder { node: at.0, child: child.0 },
                        ))?;
                    }
                    if let PNode::Record(schema, _) = node {
                        if let Some(names) = self.src.record_names(schema) {
                            self.dst.register_record_schema(schema, names)?;
                        }
                    }
                    if let PNode::Future(ref mut block, ..) = node {
                        *block = self
                            .exprs
                            .get(block.ix())
                            .copied()
                            .flatten()
                            .ok_or(CheckError::Malformed(Malformed::Expr(*block)))?;
                    }
                    if let PNode::Closure { owner, ref mut ordinal, .. } = node {
                        if owner == self.owner {
                            *ordinal =
                                self.closures.get((*ordinal) as usize).copied().flatten().ok_or(
                                    CheckError::Malformed(Malformed::UnseenBodyType { node: at.0 }),
                                )?;
                        }
                    }
                    if let PNode::Coroutine { owner, ref mut ordinal, .. } = node {
                        if owner == self.owner {
                            let new = if *ordinal >= CLOSURE_BASE {
                                self.closures
                                    .get((*ordinal - CLOSURE_BASE) as usize)
                                    .copied()
                                    .flatten()
                                    .and_then(|n: u32| CLOSURE_BASE.checked_add(n))
                            } else {
                                self.blocks.get((*ordinal) as usize).copied().flatten()
                            };
                            *ordinal =
                                new.ok_or(CheckError::Malformed(Malformed::UnseenBodyType {
                                    node: at.0,
                                }))?;
                        }
                    }
                    let tag = self.src.record_defaults_tag(at);
                    let ty = self.dst.rebuild(node, self.children, tag)?;
                    if !self.mapped.contains_key(&at) {
                        self.mapped.try_reserve(1).map_err(table_alloc)?;
                        self.mapped.insert(at, ty);
                    }
                }
            }
        }
        self.mapped
            .get(&root)
            .copied()
            .ok_or(CheckError::Malformed(Malformed::UnseenBodyType { node: root.0 }))
    }

    fn list(&mut self, old: List) -> Result<List, CheckError> {
        self.args.clear();
        let src = self.src;
        for &ty in src.list(old)? {
            let new = self.ty(ty)?;
            self.args.push(new);
        }
        self.dst.intern_list(self.args)
    }

    fn goal(&mut self, goal: &mut UnmetGoal) -> Result<(), CheckError> {
        match goal {
            UnmetGoal::Trait { args, .. } => *args = self.list(*args)?,
            UnmetGoal::Projection { args, term, .. } => {
                *args = self.list(*args)?;
                *term = self.ty(*term)?;
            }
        }
        Ok(())
    }
}

pub(super) fn compact<'a>(
    body: &BodyView<'_>,
    checked: &Checked<'_>,
    map: &Remap,
) -> Result<Checked<'a>, CheckError> {
    let mut closure_map = alloc::vec::Vec::new();
    let mut block_map = alloc::vec::Vec::new();
    let mut stack = alloc::vec::Vec::new();
    let mut children = alloc::vec::Vec::new();
    let mut args = alloc::vec::Vec::new();
    let mut types: Types<'a, '_> = Types {
        owner: body.owner,
        exprs: &map.exprs,
        closures: &mut closure_map,
        blocks: &mut block_map,
        src: checked.types.view(),
        dst: PortableTys::new(),
        mapped: HashMap::with_hasher(foldhash::fast::FixedState::default()),
        stack: &mut stack,
        children: &mut children,
        args: &mut args,
    };
    let mut closures = 0u32;
    let mut blocks = 0u32;
    let mut suspends = false;
    for (expr, mapped) in body.exprs.iter().zip(map.exprs.iter()) {
        let kept = mapped.is_some();
        if matches!(expr, Expr::Closure { .. }) {
            types.closures.push(kept.then_some(closures));
            closures += u32::from(kept);
        }
        if matches!(expr, Expr::AsyncBlock { .. }) {
            types.blocks.push(kept.then_some(blocks));
            blocks += u32::from(kept);
        }
        suspends |= kept && matches!(expr, Expr::Do(_));
    }
    // Diagnostics and check dependency records stay on VerificationBody. In particular,
    // no read of a verification-only callee becomes a runtime dependency.
    let mut out: Checked<'a> = Checked {
        types: PortableTys::new(),
        expr_ty: Vec::new(),
        pat_ty: Vec::new(),
        local_ty: Vec::new(),
        adjusts: crate::columns::Adjusts::new(),
        callees: crate::columns::Callees::new(),
        expr_defs: crate::columns::ExprDefs::new(),
        const_args: crate::columns::ConstArgs::new(),
        pat_const_args: crate::columns::PatConstArgs::new(),
        pat_defs: crate::columns::PatDefs::new(),
        union_pats: crate::columns::UnionPats::new(),
        fields: crate::columns::Fields::new(),
        captures: crate::columns::Captures::new(),
        capture_places: crate::columns::CapturePlaceRows::new(),
        capture_projs: crate::columns::CaptureProjs::new(),
        closures: crate::columns::Closures::new(),
        diags: Vec::new(),
        why: Vec::new(),
        reads: ReadList { rows: crate::columns::ReadRows::new() },
        needs: Needs::new(),
        suggests: crate::rules::suggest::Suggests::new(),
        hidden: Vec::new(),
        promoted: Vec::new(),
        stalled: Vec::new(),
        coroutine_witnesses: Vec::new(),
        awaited: Vec::new(),
        selected: Vec::new(),
        fru_fields: crate::columns::FruFields::new(),
        default_fields: crate::columns::DefaultFields::new(),
        index_mut: Vec::new(),
        bounds_elided: Vec::new(),
        call_using_args: Vec::new(),
        local_region_owners: Vec::new(),
        // These are source-range diagnostics, independent of runtime numbering.
        // Owned publication must not silence lints or unresolved safety checks.
        findings: crate::error::copy_vec(&checked.findings).map_err(table_alloc)?,
        undecided: crate::error::copy_vec(&checked.undecided).map_err(table_alloc)?,
        inferred_output: checked.inferred_output.map(|t: PTy| types.ty(t)).transpose()?,
        suspends,
    };
    for (i, &expr) in map.exprs.iter().enumerate() {
        if let Some(e) = expr {
            let old = ExprId(crate::table_index(i)?);
            let ty = if map.units.binary_search(&old).is_ok() {
                types.dst.intern(PNode::Tuple(List::EMPTY))?
            } else {
                // A desugared `?` owns a conversion on its break arm. Keep it
                // with the surviving match, separate from the success value.
                if matches!(body.expr(old)?, Expr::Match { .. })
                    && let Some((kind, target)) = checked.try_adjustment_of(old)
                {
                    let target = types.ty(target)?;
                    types.dst.try_adjusts.try_push((e, kind, target)).map_err(table_alloc)?;
                }
                types.ty(*checked
                    .expr_ty
                    .get(i)
                    .ok_or(CheckError::Malformed(Malformed::Expr(old)))?)?
            };
            out.expr_ty.push(ty);
        }
    }
    for (i, pat) in map.pats.iter().enumerate() {
        if pat.is_some() {
            let old = PatId(crate::table_index(i)?);
            out.pat_ty.push(
                types.ty(*checked
                    .pat_ty
                    .get(i)
                    .ok_or(CheckError::Malformed(Malformed::Pat(old)))?)?,
            );
            out.local_ty.push(
                types.ty(*checked
                    .local_ty
                    .get(i)
                    .ok_or(CheckError::Malformed(Malformed::Pat(old)))?)?,
            );
        }
    }
    for (&old, &kind, &ty) in checked.adjusts.iter() {
        if let Some(e) = map.operation(old)? {
            out.adjusts.try_push((e, kind, types.ty(ty)?)).map_err(table_alloc)?;
        }
    }
    for (&old, &key, &args) in checked.callees.iter() {
        if let Some(e) = map.operation(old)? {
            out.callees.try_push((e, key, types.list(args)?)).map_err(table_alloc)?;
        }
    }
    for (&old, &def) in checked.expr_defs.iter() {
        if let Some(e) = map.operation(old)? {
            out.expr_defs.try_push((e, def)).map_err(table_alloc)?;
        }
    }
    for (&old, &args) in checked.const_args.iter() {
        if let Some(e) = map.operation(old)? {
            out.const_args.try_push((e, types.list(args)?)).map_err(table_alloc)?;
        }
    }
    for (&old, &args) in checked.pat_const_args.iter() {
        if let Some(p) = map.pat(old)? {
            out.pat_const_args.try_push((p, types.list(args)?)).map_err(table_alloc)?;
        }
    }
    for (&old, &def) in checked.pat_defs.iter() {
        if let Some(p) = map.pat(old)? {
            out.pat_defs.try_push((p, def)).map_err(table_alloc)?;
        }
    }
    for (&old, &kind) in checked.union_pats.iter() {
        if let Some(p) = map.pat(old)? {
            out.union_pats.try_push((p, kind)).map_err(table_alloc)?;
        }
    }
    for (&old, &variant, &index) in checked.fields.iter() {
        if let Some(e) = map.operation(old)? {
            out.fields.try_push((e, variant, index)).map_err(table_alloc)?;
        }
    }
    for (&old, &binding, &kind) in checked.captures.iter() {
        if let (Some(e), Some(p)) = (map.operation(old)?, map.pat(binding)?) {
            out.captures.try_push((e, p, kind)).map_err(table_alloc)?;
        }
    }
    for (&old, &binding, &start, &len, &kind, &ty) in checked.capture_places.iter() {
        if let (Some(e), Some(p)) = (map.operation(old)?, map.pat(binding)?) {
            let new_start = crate::table_index(out.capture_projs.len())?;
            new_start.checked_add(len).ok_or(CheckError::Limit(Limit::Table))?;
            let bad =
                CheckError::Malformed(Malformed::List { column: "capture_projs", start, len });
            let end = start.checked_add(len).ok_or(bad)?;
            for i in start..end {
                let (&proj, &variant, &field, &after) =
                    checked.capture_projs.get(i as usize).ok_or(bad)?;
                out.capture_projs
                    .try_push((proj, variant, field, types.ty(after)?))
                    .map_err(table_alloc)?;
            }
            out.capture_places
                .try_push((e, p, new_start, len, kind, types.ty(ty)?))
                .map_err(table_alloc)?;
        }
    }
    for (&old, &kind, &sig, &env, &from) in checked.closures.iter() {
        if let Some(e) = map.operation(old)? {
            let env = env.map(|t: PTy| types.ty(t)).transpose()?;
            out.closures
                .try_push((e, kind, types.ty(sig)?, env, signature(map, from)?))
                .map_err(table_alloc)?;
        }
    }
    for &(key, ty) in checked.hidden.iter() {
        out.hidden.push((key, types.ty(ty)?));
    }
    for &old in checked.promoted.iter() {
        if let Some(e) = map.operation(old)? {
            out.promoted.push(e);
        }
    }
    for mut row in checked.stalled.iter().copied() {
        let keep = match row.diag.node {
            Some(Node::Expr(old)) => {
                row.diag.node = map.operation(old)?.map(Node::Expr);
                row.diag.node.is_some()
            }
            Some(Node::Pat(old)) => {
                row.diag.node = map.pat(old)?.map(Node::Pat);
                row.diag.node.is_some()
            }
            None => true,
        };
        if keep {
            row.ty = types.ty(row.ty)?;
            row.diag.expected = row.diag.expected.map(|t: PTy| types.ty(t)).transpose()?;
            row.diag.found = row.diag.found.map(|t: PTy| types.ty(t)).transpose()?;
            if let Some(Because::Unmet { goal, leaf }) = &mut row.diag.because {
                types.goal(goal)?;
                if let Some(term) = leaf {
                    types.goal(term)?;
                }
            }
            out.stalled.push(row);
        }
    }
    for &(old, witness) in checked.coroutine_witnesses.iter() {
        if let Some(e) = map.operation(old)? {
            out.coroutine_witnesses.push((e, witness));
        }
    }
    for &(old, ty) in checked.awaited.iter() {
        if let Some(e) = map.operation(old)? {
            out.awaited.push((e, types.ty(ty)?));
        }
    }
    for mut row in checked.selected.iter().copied() {
        if let Some(e) = map.operation(row.expr)? {
            row.expr = e;
            row.args = types.list(row.args)?;
            if let Selected::Impl { args, .. } = &mut row.selected {
                *args = types.list(*args)?;
            }
            out.selected.push(row);
        }
    }
    for (&old, &field, &ty) in checked.fru_fields.iter() {
        if let Some(e) = map.operation(old)? {
            out.fru_fields.try_push((e, field, types.ty(ty)?)).map_err(table_alloc)?;
        }
    }
    for (&old, &field, &key) in checked.default_fields.iter() {
        if let Some(e) = map.operation(old)? {
            out.default_fields.try_push((e, field, key)).map_err(table_alloc)?;
        }
    }
    for &old in checked.index_mut.iter() {
        if let Some(e) = map.operation(old)? {
            out.index_mut.push(e);
        }
    }
    for &old in checked.bounds_elided.iter() {
        if let Some(e) = map.operation(old)? {
            out.bounds_elided.push(e);
        }
    }
    for mut arg in checked.call_using_args.iter().copied() {
        if let Some(e) = map.operation(arg.call)? {
            arg.call = e;
            if !matches!(arg.pass, UsingPassMode::CanonicalDefault { .. }) {
                arg.binding = map
                    .pat(arg.binding)?
                    .ok_or(CheckError::Malformed(Malformed::Pat(arg.binding)))?;
            }
            arg.target_ty = types.ty(arg.target_ty)?;
            out.call_using_args.push(arg);
        }
    }
    for &(value, region) in checked.local_region_owners.iter() {
        if let (Some(v), Some(r)) = (map.pat(value)?, map.pat(region)?) {
            out.local_region_owners.push((v, r));
        }
    }
    out.types = types.dst;
    Ok(out)
}

#[cfg(test)]
#[test]
fn erased_closure_does_not_occupy_a_runtime_ordinal_or_capture_slot() {
    use crate::fixture::{Bb, Fx};
    use crate::{FnMode, InferCtx, LangItem, Outcome, check, project_exec};

    let mut fx = Fx::new();
    let sized = fx.tr("Sized", 1, Default::default(), &[]);
    fx.lang(LangItem::Sized, sized);
    let copy = fx.tr("Copy", 1, Default::default(), &[]);
    fx.lang(LangItem::Copy, copy);
    let boolean = fx.ty(PNode::Bool);
    fx.imp("impl Copy for bool", 0, boolean, Some((copy, &[])), &[], Default::default());
    let unit = fx.unit();
    let pair = fx.tuple(&[boolean, boolean]);
    let owner = fx.func("owner", 0, &[pair], unit, Default::default());
    fx.finish();

    let mut b = Bb::new();
    let x = b.param("x");
    let base = b.local(x);
    let first = b.e(Expr::TupleField { base, index: 0 });
    let erased = b.closure(&[], first);
    let ghost = b.bind("snapshot");
    let ghost_let = b.let_(ghost, None, erased);
    let base = b.local(x);
    let second = b.e(Expr::TupleField { base, index: 1 });
    let live = b.closure(&[], second);
    let keep = b.semi(live);
    let root = b.block(&[ghost_let, keep], None);
    let body = BodyView { ghost_lets: &[ghost_let], ..b.view(owner, root) };
    let mut cx = InferCtx::new();
    let checked = match crate::tests::success(check(&body, &fx, &mut cx, &Needs::new())) {
        Outcome::Done(c) => c,
        Outcome::Need(n) => panic!("unexpected needs {n:?}"),
    };
    assert!(checked.diags.is_empty(), "{:?}", checked.diags);
    assert_eq!(checked.closures.len(), 2);
    let projected = { project_exec(&body, &checked) };
    let exec = crate::tests::present(crate::tests::success(projected));
    assert_eq!(exec.expr(erased), None);
    let runtime = crate::tests::present(exec.expr(live));
    let rows = exec.checked();
    assert_eq!(rows.closures.column::<0>(), &[runtime]);
    assert_eq!(rows.captures.column::<0>(), &[runtime]);
    assert_eq!(rows.captures.column::<1>(), &[PatId(0)]);
    assert_eq!(rows.capture_places.column::<0>(), &[runtime]);
    assert_eq!(rows.capture_places.column::<2>(), &[0]);
    assert_eq!(rows.capture_places.column::<3>(), &[1]);
    assert_eq!(rows.capture_projs.column::<2>(), &[1]);
    assert_eq!(rows.local_ty.len(), 1);
    let types = rows.types.view();
    assert_eq!(
        types.node(rows.expr_ty[runtime.ix()]),
        Ok(PNode::Closure { owner, ordinal: 0, args: List::EMPTY })
    );
    assert!(!types.nodes().any(|n: &PNode| matches!(n, PNode::Closure { ordinal: 1, .. })));
    assert_eq!(exec.verification().checked.closures.column::<0>(), &[erased, live]);
    for fn_mode in [FnMode::Spec, FnMode::Proof] {
        let logical = BodyView { fn_mode, ..body };
        let projected = { project_exec(&logical, &checked) };
        assert!(crate::tests::success(projected).is_none());
    }
}
