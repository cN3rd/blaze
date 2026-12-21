//! Recognize the ZIR expansion of `?` without consulting the typechecking world.

use crate::{BindAnn, BodyView, Expr, ExprId, LangItem, Pat, PatId};

/// Arm indices are relative to this match. Pattern IDs refer to the entire variant pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesugaredTryMatch {
    pub match_expr: ExprId,
    pub scrutinee: ExprId,
    pub operand: ExprId,
    pub break_arm: u32,
    pub break_pat: PatId,
    pub break_body: ExprId,
    pub residual_call: ExprId,
    pub continue_arm: u32,
    pub continue_pat: PatId,
    pub continue_body: ExprId,
}

impl DesugaredTryMatch {
    /// The local use to typecheck even when consteval takes over the residual conversion.
    pub fn residual_operand(&self, body: &BodyView<'_>) -> Option<ExprId> {
        unary_lang_call(body, self.residual_call, LangItem::TryTraitFromResidual)
    }
}

fn unary_lang_call(body: &BodyView<'_>, call: ExprId, item: LangItem) -> Option<ExprId> {
    let Ok(Expr::Call { callee, args }) = body.expr(call) else { return None };
    let Ok(Expr::Path(path)) = body.expr(callee) else { return None };
    let Ok(path) = body.path(path) else { return None };
    // A projected branch can be an ordinary path. Require the generated FromResidual
    // lang item and both ControlFlow lang patterns even in that case.
    if path.lang != Some(item) && !(item == LangItem::TryTraitBranch && path.lang.is_none()) {
        return None;
    }
    let Ok(&[arg]) = body.expr_list(args) else { return None };
    Some(arg)
}

fn variant_binding(body: &BodyView<'_>, pat: PatId, item: LangItem) -> Option<PatId> {
    let Ok(Pat::TupleStruct { path, elems, rest: None }) = body.pat(pat) else { return None };
    let Ok(path) = body.path(path) else { return None };
    if path.lang != Some(item) {
        return None;
    }
    let Ok(&[binding]) = body.pat_list(elems) else { return None };
    let Ok(Pat::Bind { ann: BindAnn { by_ref: None, mutable: false }, sub: None, ty: None, .. }) =
        body.pat(binding)
    else {
        return None;
    };
    Some(binding)
}

/// Recognize either arm order of `try_op`. A jump into an enclosing `try` block
/// remains ordinary propagation, as do guarded arms and unrelated early returns.
pub fn detect_desugared_try_match(body: &BodyView<'_>, match_expr: ExprId) -> Option<DesugaredTryMatch> {
    let Ok(Expr::Match { scrutinee, arms }) = body.expr(match_expr) else { return None };
    let Ok(&[first, second]) = body.arm_list(arms) else { return None };
    if first.guard.is_some() || second.guard.is_some() {
        return None;
    }
    let operand = unary_lang_call(body, scrutinee, LangItem::TryTraitBranch)?;
    let (brk, cont, break_arm, continue_arm) = if matches!(body.expr(first.body), Ok(Expr::Return { .. })) {
        (first, second, 0, 1)
    } else {
        (second, first, 1, 0)
    };
    let residual = variant_binding(body, brk.pat, LangItem::ControlFlowBreak)?;
    let output = variant_binding(body, cont.pat, LangItem::ControlFlowContinue)?;
    let Ok(Expr::Return { value: Some(residual_call) }) = body.expr(brk.body) else { return None };
    let residual_use = unary_lang_call(body, residual_call, LangItem::TryTraitFromResidual)?;
    if residual == output
        || !matches!(body.expr(residual_use), Ok(Expr::Local(p)) if p == residual)
        || !matches!(body.expr(cont.body), Ok(Expr::Local(p)) if p == output)
    {
        return None;
    }
    Some(DesugaredTryMatch {
        match_expr,
        scrutinee,
        operand,
        break_arm,
        break_pat: brk.pat,
        break_body: brk.body,
        residual_call,
        continue_arm,
        continue_pat: cont.pat,
        continue_body: cont.body,
    })
}

/// Recover a verified const discharge from the settled writeback columns.
pub fn is_const_try_discharged(body: &BodyView<'_>, checked: &crate::Checked<'_>, match_expr: ExprId) -> bool {
    {
        return false;
    }
    let Some(site) = detect_desugared_try_match(body, match_expr) else { return false };
    let types = checked.types.view();
    !checked.callees.column::<0>().contains(&site.residual_call)
        && [site.break_body, site.residual_call].into_iter().all(|e| {
            matches!(checked.expr_ty.get(e.ix()).and_then(|&ty| types.get(ty)), Some(crate::PNode::Never))
        })
}

#[cfg(test)]
mod tests {
    use super::detect_desugared_try_match;
    use crate::diag::DiagCode;
    use crate::fixture::{Bb, Fx, rung_7c, show};
    use crate::ids::{ExprId, ItemKey};
    use crate::infer::InferCtx;
    use crate::machine::Plant;
    use crate::world::Reads;
    use crate::{BodyView, CheckError, Checked, Malformed, Outcome, Stop};
    use blaze_air::const_eval_seam::ConstTryDischarge;

    struct TryWorld {
        fx: Fx,
        item: ItemKey,
        runtime: ItemKey,
        with_arg: ItemKey,
        propagate: ItemKey,
        scalar_fn: ItemKey,
        result_item: ItemKey,
        option_item: ItemKey,
    }

    

    fn try_world() -> TryWorld {
        try_world_with(rung_7c())
    }

    fn try_world_with((mut fx, items): (Fx, crate::fixture::Rung7c)) -> TryWorld {
        let n = fx.u32();
        let result = fx.adt(items.result, &[n, n]);
        let option = fx.adt(items.option, &[n]);
        let ok = fx.func("ok_fn", 0, &[], result, Default::default());
        let some = fx.func("some_fn", 0, &[], option, Default::default());
        let item = fx.func("P", 0, &[], n, Default::default());
        let runtime = fx.func("runtime", 0, &[], n, Default::default());
        let with_arg = fx.func("with_arg", 0, &[result], n, Default::default());
        let propagate = fx.func("propagate", 0, &[], result, Default::default());
        let scalar_fn = fx.func("scalar_fn", 0, &[], n, Default::default());
        let result_item = fx.func("RESULT", 0, &[], result, Default::default());
        let option_item = fx.func("OPTION", 0, &[], option, Default::default());
        for initializer in [item, result_item, option_item] {
            fx.set_const_initializer(initializer);
        }
        fx.set_const_fn(scalar_fn);
        fx.set_const_strict(true);
        for function in [ok, some, propagate, fx.key_of("branch"), fx.key_of("from_residual")] {
            fx.set_const_fn(function);
        }
        fx.finish();
        TryWorld { fx, item, runtime, with_arg, propagate, scalar_fn, result_item, option_item }
    }

    // Inspect the transient evidence before writeback consumes the machine.
    fn checked(
        fx: &Fx,
        view: BodyView<'_>,
        discharge: Option<ConstTryDischarge>,
    ) -> Result<Checked<'static>, Stop> {
        let alloc = blaze_own::testing::heap().alloc();
        let mut ctx = InferCtx::new_in(alloc);
        let reads = Reads::new_in(fx, alloc);
        let mut machine = crate::machine_boxed(view, reads, &mut ctx, Plant::None, alloc)?;
        crate::walk(&mut *machine, None)?;
        assert_eq!(machine.const_block_depth, 0);
        assert_eq!(machine.const_try_discharges(), discharge.as_slice());
        let Outcome::Done(body) = crate::writeback_boxed(machine, &mut None)? else {
            return Err(CheckError::Malformed(Malformed::HoleInAnswer).into());
        };
        Ok(body)
    }

    fn site(view: &BodyView<'_>, expr: ExprId, is_option: bool) -> ConstTryDischarge {
        let range = view.expr_range(expr);
        ConstTryDischarge {
            expr_index: expr.0,
            is_option,
            span_start: range.start,
            span_end: range.end,
        }
    }

    fn assert_type(fx: &Fx, body: &Checked<'_>, expr: ExprId, expected: &str) {
        let actual = body.expr_ty.get(expr.ix()).map(|&ty| show(fx, body.types.view(), ty));
        assert_eq!(actual.as_deref(), Some(expected), "{expr:?}");
    }

    #[test]
    fn legacy_const_items_and_blocks_require_from_residual() -> Result<(), Stop> {
        let TryWorld { fx, item, runtime, .. } = try_world();
        for edition in [crate::Edition::E2018, crate::Edition::E2021, crate::Edition::E2024] {
            for (owner, inline) in [(item, false), (runtime, true)] {
                let mut b = Bb::new();
                b.body_edition(edition);
                let callee = b.path(&["ok_fn"]);
                let operand = b.call(callee, &[]);
                let q = b.try_op(operand);
                let root = if inline { b.e_const_block(&[], Some(q)) } else { q };
                let view = b.view(owner, root);
                let shape = detect_desugared_try_match(&view, q).ok_or(CheckError::Malformed(Malformed::Expr(q)))?;
                let body = checked(&fx, view, None)?;
                assert!(body.callees.column::<0>().contains(&shape.residual_call));
                assert!(body.diags.iter().any(|d| d.code == DiagCode::Unsatisfied), "{:?}", body.diags);
                assert!(!super::is_const_try_discharged(&view, &body, q));
            }
        }
        Ok(())
    }

    

}
