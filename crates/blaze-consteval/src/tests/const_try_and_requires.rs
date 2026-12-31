//! Check const-evaluation residuals and requires predicates.

use alloc::string::String;

use blaze_air::const_eval_seam::{
    RequiresArgBinding, RequiresConstEvaluator, RequiresConstVal, RequiresEvalOutcome,
    compute_requires_proof_digest,
};
use blaze_typeck::{Def, LangItem};

use super::eval_int;
use crate::const_requires::{BuiltinPredicate, ConstevalRequiresEvaluator};
use crate::fixture::World;

/// Concrete instantiations of Result<u32, E> and Result<Infallible, E>.
fn result_branch(w: &mut World, error: &str) {
    w.enum_("Infallible", None, &[]);
    w.enum_("Result", None, &[("Ok", &["u32"], None), ("Err", &[error], None)]);
    // This fixture models Result<Infallible, E> with its own key.
    let residual =
        w.enum_("Residual", None, &[("Ok", &["Infallible"], None), ("Err", &[error], None)]);
    w.result_adt = Some(residual);
    let flow = w.enum_(
        "ControlFlow",
        None,
        &[("Continue", &["u32"], None), ("Break", &["Residual"], None)],
    );
    let branch = w.const_fn(
        "branch",
        &[("r", "Result")],
        "ControlFlow",
        "{ match r {
            Result::Ok(v) => ControlFlow::Continue(v),
            Result::Err(e) => ControlFlow::Break(Residual::Err(e)),
        } }",
    );
    w.try_branch(branch, flow);
}

#[test]
fn ordinary_const_fn_still_calls_from_residual() {
    let mut w = World::new();
    result_branch(&mut w, "u32");
    let conversion = w.const_fn(
        "from_residual",
        &[("r", "Residual")],
        "Result",
        "{ match r { Residual::Err(e) => Result::Err(e + 1), Residual::Ok(v) => Result::Ok(0) } }",
    );
    w.fx.lang_def(LangItem::TryTraitFromResidual, Def::Fn(conversion));
    let propagate = w.const_fn("propagate", &[], "Result", "{ Result::Ok(Result::Err(41)?) }");
    w.fx.set_const_fn(propagate);
    w.konst("P", "u32", "match propagate() { Result::Ok(v) => 0, Result::Err(e) => e }");
    w.assert_build();
    assert_eq!(eval_int(&mut w, "P"), Ok(42));
}

#[test]
fn relpath_requires_proof_and_failure_witness() -> Result<(), String> {
    let w = World::new();
    let mut evaluator = ConstevalRequiresEvaluator::new(&w);
    assert_eq!(evaluator.register_builtin(17, 5, BuiltinPredicate::RelPathValid), Ok(()));
    let predicate = "RelPath::is_valid(raw)";
    let valid = [RequiresArgBinding { param_name: "raw", value: RequiresConstVal::Str("a/b") }];
    let proof_digest = compute_requires_proof_digest(17, 5, &valid);
    for call in [8, 9] {
        assert_eq!(
            evaluator.eval_requires_predicate(17, 5, predicate, call, &valid),
            RequiresEvalOutcome::DischargedTrue { proof_digest },
        );
    }
    for raw in ["../bad", "", "/root", "a/../b", "a\0b", "a\\b"] {
        let args = [RequiresArgBinding { param_name: "raw", value: RequiresConstVal::Str(raw) }];
        let outcome = evaluator.eval_requires_predicate(17, 5, predicate, 8, &args);
        let RequiresEvalOutcome::FailedFalse(witness) = outcome else {
            return Err(alloc::format!("expected a false predicate for {raw:?}, got {outcome:?}"));
        };
        assert_eq!((witness.call_expr, witness.pred_expr), (8, 5));
        assert_eq!(witness.predicate_str(), predicate);
        assert_eq!(witness.args_str(), alloc::format!("raw = {raw:?}"));
    }
    assert_eq!(
        evaluator.eval_requires_predicate(17, 5, predicate, 8, &[]),
        RequiresEvalOutcome::RuntimeFallback
    );
    assert_eq!(
        evaluator.eval_requires_predicate(17, 9, "unknown", 8, &valid),
        RequiresEvalOutcome::RuntimeFallback
    );
    Ok(())
}

#[test]
fn integer_requires_comparison_needs_both_operands() {
    let w = World::new();
    let mut evaluator = ConstevalRequiresEvaluator::new(&w);
    assert_eq!(evaluator.register_builtin(17, 6, BuiltinPredicate::Lt), Ok(()));
    let lo = RequiresArgBinding { param_name: "lo", value: RequiresConstVal::Int(-1) };
    let hi = RequiresArgBinding { param_name: "hi", value: RequiresConstVal::Int(0) };
    assert_eq!(
        evaluator.eval_requires_predicate(17, 6, "<", 8, &[lo, hi]),
        RequiresEvalOutcome::DischargedTrue {
            proof_digest: compute_requires_proof_digest(17, 6, &[lo, hi])
        },
    );
    assert_eq!(
        evaluator.eval_requires_predicate(17, 6, "<", 8, &[lo]),
        RequiresEvalOutcome::RuntimeFallback
    );
}

#[test]
fn unregistered_user_predicate_cannot_borrow_a_builtin_spelling() {
    let mut w = World::new();
    let user = w.plain_fn("is_valid", &[("raw", "&str")], "bool", "{ false }");
    w.assert_build();
    let mut evaluator = ConstevalRequiresEvaluator::new(&w);
    let args = [RequiresArgBinding { param_name: "raw", value: RequiresConstVal::Str("a/b") }];
    assert_eq!(evaluator.register_builtin(17, 5, BuiltinPredicate::RelPathValid), Ok(()));
    for (callee, pred) in [(user.0, 5), (17, 6)] {
        for spelling in ["RelPath::is_valid", "RelPath::is_valid(raw)"] {
            assert_eq!(
                evaluator.eval_requires_predicate(callee, pred, spelling, 8, &args),
                RequiresEvalOutcome::RuntimeFallback,
            );
        }
    }
}
