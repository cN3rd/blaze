//! Unit tests, `blaze-sim` soundness & completeness oracle tests (256+ randomized formulas),
//! and planted-bug controls for `blaze-verify`.
//!
//! Tests using [`run_leak_checked`] run under [`BrandedAlloc::scope`] with a [`Counting`]
//! allocator and check for leaks when the scope ends.

#![blaze::sans_io]

use blaze_own::planted::NoPlant;
use blaze_own::testing::{Counting, TestHeap};
use blaze_own::cap::CompactVec;
use blaze_own::{Alloc, BrandedAlloc, Erased, LinearGuard, String as OwnString};
use blaze_sim::{Broke, Config, Tape, broke, check};

use crate::{ProofHint, ProveBudget, prove_pred_with_budget, verify_contract_with_budget};
use crate::{
    FnMode, SpecEnv, SpecInstantiation, SpecVerdict, StepBudget, UnfoldFuel, VerifyError,
    instantiate_spec_definitions, prove_pred_with_specs, verify_contract_with_specs,
    verify_spec_def_termination,
};
use crate::ir::{
    CmpOp, ExprId, FuncArity, IntSort, Model, ModelBinding, ModelKey, PredId, VarId, VcId,
    VerifyIr, VerifyLimits,
};
use crate::plant::VerifyPlant;
use crate::smtlib2::{SmtEmitError, SmtLogic, emit_smtlib2, emit_smtlib2_isolated};
use crate::solver::{
    UnknownReason, Verdict, prove_pred, prove_pred_planted, prove_pred_with_stats, verify_contract,
    verify_contract_planted,
};
use crate::vc::{
    TheorySlice, VcKind, VcObligation, bind_mut_borrow_prophecy, generate_vcs_with_prophecies,
    lower_mut_borrow_call, lower_mut_borrow_scope, partition_obligations_by_theory,
};

#[track_caller]
pub(super) fn success<T, E: core::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("test operation failed: {error:?}"),
    }
}

#[track_caller]
pub(super) fn some<T>(option: Option<T>) -> T {
    let Some(value) = option else { panic!("missing test value") };
    value
}

/// Runs `f` with a leak-checked [`Counting`] allocator wrapped in [`Erased`] + [`BrandedAlloc`],
/// asserting zero leaked blocks on exit.
fn run_leak_checked<R>(f: impl for<'id, 'a> FnOnce(&BrandedAlloc<'id, Alloc<'a>>) -> R) -> R {
    let erased = Erased::new(Counting::new(TestHeap));
    let out = BrandedAlloc::scope(Alloc::of(&erased), |alloc| f(alloc));
    erased.inner().assert_empty();
    out
}

fn check_specs(
    check: impl for<'id, 'a> FnOnce(
        &mut VerifyIr<'id>,
        &mut SpecEnv<'id>,
        &BrandedAlloc<'id, Alloc<'a>>,
    ) -> Result<(), VerifyError>,
) {
    let result = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let mut env = LinearGuard::new(SpecEnv::new(), |e: SpecEnv<'_>| e.free(alloc));
        check(&mut ir, &mut env, alloc)
    });
    assert_eq!(result, Ok(()));
}

#[test]
fn double_unfolds_once_and_refutes_a_false_identity() {
    for sort in [IntSort::Int, IntSort::Nat] {
        check_specs(|ir, env, alloc| {
            let double = ir.add_func("double", FuncArity::UNARY)?;
            let param = ir.add_var("p", sort)?;
            let p = ir.var(param)?;
            let body = ir.add(p, p)?;
            let def = env.add_spec_def(ir, double, &[param], sort, body, None)?;
            let input = ir.add_var("x", sort)?;
            let x = ir.var(input)?;
            let call = ir.app(double, x)?;
            let zero = ir.const_int(0)?;
            let one = ir.const_int(1)?;
            let twice = ir.add(x, x)?;
            let identity = ir.eq(call, twice)?;
            let nonnegative = ir.ge(x, zero)?;
            let grows = ir.ge(call, x)?;
            let lower_bound = ir.implies(nonnegative, grows)?;
            for goal in [identity, lower_bound] {
                let proof = LinearGuard::new(
                    prove_pred_with_specs(ir, goal, env, ProveBudget::DEFAULT, alloc)?,
                    |v: SpecVerdict<'_>| v.free(alloc),
                );
                assert!(proof.verdict.is_proved(), "{:?}", proof.verdict);
                assert_eq!(proof.fuel, UnfoldFuel::One);
                assert_eq!(proof.unfolded_spec_digests.as_slice(), &[def.definition_digest]);
            }
            let plus_one = ir.add(x, one)?;
            let false_goal = ir.eq(call, plus_one)?;
            let witness = LinearGuard::new(
                prove_pred_with_specs(ir, false_goal, env, ProveBudget::DEFAULT, alloc)?,
                |v: SpecVerdict<'_>| v.free(alloc),
            );
            assert!(matches!(&witness.verdict, Verdict::Counterexample { model, .. }
                if model.var_value(input).is_some_and(|value| value != 1)
            ), "{:?}", witness.verdict);
            Ok(())
        });
    }
}

#[test]
fn nullary_unfolding_deduplicates_tuples_and_respects_zero_fuel() {
    check_specs(|ir, env, alloc| {
        let f = ir.add_func("answer", FuncArity::ZERO)?;
        let answer = ir.const_int(42)?;
        env.add_spec_def(ir, f, &[], IntSort::Int, answer, None)?;
        let first = ir.app_n(f, &[])?;
        let second = ir.app_n(f, &[])?;
        let total = ir.add(first, second)?;
        let expected = ir.const_int(84)?;
        let goal = ir.eq(total, expected)?;
        for fuel in [UnfoldFuel::Zero, UnfoldFuel::One] {
            let mut steps = StepBudget::new(ir.limits().max_steps);
            let inst = LinearGuard::new(
                instantiate_spec_definitions(ir, goal, env, fuel, &mut steps, alloc)?,
                |i: SpecInstantiation<'_>| i.free(alloc),
            );
            let opaque = fuel == UnfoldFuel::Zero;
            assert_eq!(inst.residual_spec_sym, opaque.then_some(f));
            assert_eq!(inst.unfold_count, u32::from(!opaque));
            let result = LinearGuard::new(prove_pred(ir, inst.pred, alloc), |v: Verdict<'_>| {
                v.free(alloc);
            });
            if opaque {
                assert!(matches!(&*result, Verdict::Counterexample { model, .. }
                    if model.app_n_value(f, &[]).is_some_and(|v| v != 42)));
            } else {
                assert!(result.is_proved());
            }
        }
        assert!(matches!(
            instantiate_spec_definitions(ir, goal, env, UnfoldFuel::Two, &mut StepBudget::new(0), alloc)
                .map(|inst| inst.free(alloc)),
            Err(VerifyError::StepBudgetExhausted { limit: 0, .. })
        ));
        Ok(())
    });
}

#[test]
fn ternary_model_distinguishes_calls_that_differ_only_in_the_last_argument() {
    check_specs(|ir, _env, alloc| {
        let f = ir.add_func("f", FuncArity::new(3))?;
        let zero = ir.const_int(0)?;
        let one = ir.const_int(1)?;
        let a = ir.app_n(f, &[zero, one, zero])?;
        let b = ir.app_n(f, &[zero, one, one])?;
        let goal = ir.eq(a, b)?;
        let result = LinearGuard::new(prove_pred(ir, goal, alloc), |v: Verdict<'_>| v.free(alloc));
        assert!(matches!(&*result, Verdict::Counterexample { model, .. }
            if ir.eval_pred(goal, model) == Some(false)
                && model.app_n_value(f, &[0, 1, 0]) != model.app_n_value(f, &[0, 1, 1])
        ), "{:?}", &*result);
        Ok(())
    });
}

#[test]
fn ternary_boolean_spec_substitutes_ordered_arguments_and_preserves_opaque_hints() {
    check_specs(|ir, env, alloc| {
        let between = ir.add_func("between", FuncArity::new(3))?;
        let lo = ir.add_var("lo", IntSort::Int)?;
        let x = ir.add_var("x", IntSort::Int)?;
        let hi = ir.add_var("hi", IntSort::Int)?;
        let a = ir.var(lo)?;
        let b = ir.var(x)?;
        let c = ir.var(hi)?;
        let left = ir.lt(a, b)?;
        let right = ir.lt(b, c)?;
        let inside = ir.and(left, right)?;
        let body = ir.bool_expr(inside)?;
        env.add_spec_def(ir, between, &[lo, x, hi], IntSort::Bool, body, None)?;
        let zero = ir.const_int(0)?;
        let one = ir.const_int(1)?;
        let two = ir.const_int(2)?;
        for (args, expected) in [([zero, one, two], one), ([zero, two, one], zero)] {
            let call = ir.app_n(between, &args)?;
            let goal = ir.eq(call, expected)?;
            let result = LinearGuard::new(
                prove_pred_with_specs(ir, goal, env, ProveBudget::DEFAULT, alloc)?,
                |v: SpecVerdict<'_>| v.free(alloc),
            );
            assert!(result.verdict.is_proved(), "{:?}", result.verdict);
        }
        let opaque = ir.add_func("opaque", FuncArity::UNARY)?;
        let call = ir.app(opaque, b)?;
        let goal = ir.eq(call, b)?;
        let result = LinearGuard::new(
            prove_pred_with_specs(ir, goal, env, ProveBudget::DEFAULT, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(matches!(result.verdict.proof_hint(),
            Some(ProofHint::MissingCalleeContract { callee, .. }) if callee.kept() == "opaque"
        ));
        Ok(())
    });
}

#[test]
fn sum_to_terminates_unfolds_with_bounded_fuel_and_supports_induction() {
    check_specs(|ir, env, alloc| {
        let budget = ProveBudget::DEFAULT;
        let sum = ir.add_func("sum_to", FuncArity::UNARY)?;
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        let zero = ir.const_int(0)?;
        let one = ir.const_int(1)?;
        let base = ir.le(n, zero)?;
        let prev = ir.sub(n, one)?;
        let tail = ir.app(sum, prev)?;
        let step = ir.add(n, tail)?;
        let body = ir.ite(base, zero, step)?;
        let def = env.add_spec_def(ir, sum, &[param], IntSort::Int, body, Some(n))?;
        let vcs = LinearGuard::new(
            crate::generate_spec_termination_vcs(ir, def, env, alloc)?,
            |v: crate::VcSet<'_>| v.free(alloc),
        );
        assert!(vcs.obligations().iter().any(|vc| matches!(
            vc.kind, VcKind::MeasureDomain { label: 0 }
        )));
        assert!(vcs.obligations().iter().any(|vc| matches!(
            vc.kind, VcKind::MeasureDomain { label } if label != 0
        )));
        assert!(vcs.obligations().iter().any(|vc| matches!(
            vc.kind, VcKind::RecursiveDecrease { callee, .. } if callee == sum
        )));
        let termination = LinearGuard::new(
            verify_spec_def_termination(ir, def, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(termination.verdict.is_proved(), "{:?}", termination.verdict);

        let sum_one = ir.app(sum, one)?;
        let goal = ir.eq(sum_one, one)?;
        let mut steps = StepBudget::new(ir.limits().max_steps);
        let first = LinearGuard::new(
            instantiate_spec_definitions(ir, goal, env, UnfoldFuel::One, &mut steps, alloc)?,
            |i: SpecInstantiation<'_>| i.free(alloc),
        );
        assert_eq!(first.residual_spec_sym, Some(sum));
        let solved = LinearGuard::new(
            prove_pred_with_specs(ir, goal, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert_eq!(solved.fuel, UnfoldFuel::Two);
        assert!(solved.verdict.is_proved(), "{:?}", solved.verdict);

        let four = ir.const_int(4)?;
        let ten = ir.const_int(10)?;
        let sum_four = ir.app(sum, four)?;
        let deeper = ir.eq(sum_four, ten)?;
        let exhausted = LinearGuard::new(
            prove_pred_with_specs(ir, deeper, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert_eq!(exhausted.fuel, UnfoldFuel::Two);
        assert!(matches!(&exhausted.verdict, Verdict::Unknown {
            reason: UnknownReason::SpecFuelExhausted { fuel_tried: 2, residual_spec },
            hint: ProofHint::FuelExhausted { hotspot_var, suggestion, .. }, ..
        } if *residual_spec == sum && hotspot_var.kept() == "sum_to"
            && suggestion.kept().contains("lemma")
        ), "{:?}", exhausted.verdict);

        let lemma = ir.add_func("lemma_sum_nonneg", FuncArity::UNARY)?;
        let sum_n = ir.app(sum, n)?;
        let req = ir.ge(n, zero)?;
        let post = ir.ge(sum_n, zero)?;
        let prev_req = ir.ge(prev, zero)?;
        let hypothesis = ir.ge(tail, zero)?;
        let recurse = ir.recursive_call(lemma, &[prev], prev_req, hypothesis, None, 11)?;
        let nop = ir.nop()?;
        let guarded = ir.if_stmt(base, nop, recurse)?;
        let without_induction = LinearGuard::new(
            prove_pred_with_specs(ir, post, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(without_induction.verdict.is_unknown(), "{:?}", without_induction.verdict);
        let proof = ir.make_contract_full(
            "lemma_sum_nonneg", FnMode::Proof, &[param], req, post, guarded, Some(n), Some(lemma),
        )?;
        let vcs = LinearGuard::new(
            crate::vc::generate_vcs_with_specs(ir, &proof, env, alloc)?,
            |v: crate::VcSet<'_>| v.free(alloc),
        );
        for expected in [
            VcKind::CallRequires { callee: lemma, label: 11 },
            VcKind::MeasureDomain { label: 11 },
            VcKind::RecursiveDecrease { callee: lemma, label: 11 },
        ] {
            assert!(vcs.obligations().iter().any(|vc| vc.kind == expected), "{expected:?}");
        }
        let induction = LinearGuard::new(
            verify_contract_with_specs(ir, &proof, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(induction.verdict.is_proved(), "{:?}", induction.verdict);
        assert_eq!(induction.fuel, UnfoldFuel::One);
        env.add_lemma_contract(ir, lemma, &[param], req, post, Some(n))?;

        let truth = ir.pred_true()?;
        let call = ir.proof_call(lemma, &[n], req, post, 12)?;
        let caller = ir.make_contract("exec_sum", truth, post, call)?;
        let result = LinearGuard::new(
            verify_contract_with_specs(ir, &caller, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(result.verdict.is_proved(), "{:?}", result.verdict);

        // At n = 0, n - 1 violates the lemma's precondition. The postcondition
        // cannot discharge its own call-site obligation.
        // Even a forged pair of call-site predicates must use the registered contract.
        for (pre, assumed) in [(prev_req, hypothesis), (truth, truth)] {
            let invalid = ir.proof_call(lemma, &[prev], pre, assumed, 13)?;
            let caller = ir.make_contract("bad_call", truth, hypothesis, invalid)?;
            let result = LinearGuard::new(
                verify_contract_with_specs(ir, &caller, env, budget, alloc)?,
                |v: SpecVerdict<'_>| v.free(alloc),
            );
            assert!(matches!(&result.verdict, Verdict::Counterexample {
                failing_vc: Some(vc), model, ..
            } if vc.kind == (VcKind::CallRequires { callee: lemma, label: 13 })
                && model.var_value(param) == Some(0)
            ), "{:?}", result.verdict);
        }
        Ok(())
    });
}

#[test]
fn proof_call_cannot_assume_a_forged_postcondition() {
    check_specs(|ir, env, alloc| {
        let lemma = ir.add_func("trivial", FuncArity::ZERO)?;
        let truth = ir.pred_true()?;
        let lie = ir.pred_false()?;
        env.add_lemma_contract(ir, lemma, &[], truth, truth, None)?;
        let call = ir.proof_call(lemma, &[], truth, lie, 1)?;
        let caller = ir.make_contract("caller", truth, lie, call)?;
        assert_eq!(
            verify_contract(ir, &caller, alloc).map(|v| v.free(alloc)),
            Err(VerifyError::InvalidSpecDef { func: lemma }),
        );
        let result = LinearGuard::new(
            verify_contract_with_specs(ir, &caller, env, ProveBudget::DEFAULT, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(matches!(&result.verdict, Verdict::Counterexample {
            failing_vc: Some(VcObligation { kind: VcKind::Postcondition, .. }), ..
        }), "{:?}", result.verdict);
        Ok(())
    });
}

#[test]
fn proof_bodies_cannot_change_the_hypotheses_or_diverge() {
    check_specs(|ir, env, alloc| {
        let symbol = ir.add_func("invalid_proof", FuncArity::UNARY)?;
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        let zero = ir.const_int(0)?;
        let truth = ir.pred_true()?;
        let lie = ir.pred_false()?;
        let assume = ir.assume_stmt(lie)?;
        let proof = ir.make_contract_full(
            "invalid_proof", FnMode::Proof, &[param], truth, lie, assume, None, Some(symbol),
        )?;
        let budget = ProveBudget::DEFAULT;
        let result = LinearGuard::new(
            verify_contract_with_specs(ir, &proof, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(result.verdict.is_counterexample());

        let body = ir.assign(param, zero)?;
        let ensures = ir.eq(n, zero)?;
        let changed = crate::FnContract { body, ensures, ..proof };
        assert!(matches!(
            verify_contract_with_specs(ir, &changed, env, budget, alloc).map(|v| v.free(alloc)),
            Err(VerifyError::InvalidVar { var, .. }) if var == param
        ));

        let nop = ir.nop()?;
        let binding = bind_mut_borrow_prophecy(ir, param)?.with_invariant(lie);
        let borrowed = crate::FnContract { body: nop, ..proof };
        assert!(matches!(
            generate_vcs_with_prophecies(ir, &borrowed, &[binding], alloc).map(|v| v.free(alloc)),
            Err(VerifyError::InvalidVar { var, .. }) if var == param
        ));

        let body = ir.while_loop(truth, truth, nop)?;
        let looping = crate::FnContract { body, ..proof };
        assert_eq!(
            verify_contract_with_specs(ir, &looping, env, budget, alloc).map(|v| v.free(alloc)),
            Err(VerifyError::MissingDecreases { func: symbol }),
        );
        Ok(())
    });
}

#[test]
fn recursive_specs_and_proofs_require_a_strictly_decreasing_measure() {
    check_specs(|ir, env, alloc| {
        let budget = ProveBudget::DEFAULT;
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        let spec = ir.add_func("stuck", FuncArity::UNARY)?;
        let body = ir.app(spec, n)?;
        let def = env.add_spec_def(ir, spec, &[param], IntSort::Int, body, Some(n))?;
        let result = LinearGuard::new(
            verify_spec_def_termination(ir, def, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(matches!(&result.verdict, Verdict::Counterexample {
            failing_vc: Some(VcObligation { kind: VcKind::RecursiveDecrease { callee, .. }, .. }), ..
        } if *callee == spec), "{:?}", result.verdict);

        let lemma = ir.add_func("circular", FuncArity::UNARY)?;
        let truth = ir.pred_true()?;
        let recurse = ir.recursive_call(lemma, &[n], truth, truth, None, 21)?;
        let proof = ir.make_contract_full(
            "circular", FnMode::Proof, &[param], truth, truth, recurse, Some(n), Some(lemma),
        )?;
        let result = LinearGuard::new(
            verify_contract_with_specs(ir, &proof, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(matches!(&result.verdict, Verdict::Counterexample {
            failing_vc: Some(vc), ..
        } if vc.kind == (VcKind::RecursiveDecrease { callee: lemma, label: 21 })
        ), "{:?}", result.verdict);

        let missing = crate::FnContract { decreases: None, ..proof };
        assert!(matches!(
            verify_contract_with_specs(ir, &missing, env, budget, alloc).map(|v| v.free(alloc)),
            Err(VerifyError::MissingDecreases { func }) if func == lemma
        ));
        // A fabricated zero measure would decrease for every positive n despite
        // the unchanged argument. Only the substituted entry measure is valid.
        let zero = ir.const_int(0)?;
        let positive = ir.lt(zero, n)?;
        let forged = ir.recursive_call(lemma, &[n], positive, truth, Some(zero), 22)?;
        let circular = ir.make_contract_full(
            "circular", FnMode::Proof, &[param], positive, truth, forged, Some(n), Some(lemma),
        )?;
        let result = LinearGuard::new(
            verify_contract_with_specs(ir, &circular, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(matches!(&result.verdict, Verdict::Counterexample {
            failing_vc: Some(vc), ..
        } if vc.kind == (VcKind::RecursiveDecrease { callee: lemma, label: 22 })
        ), "{:?}", result.verdict);
        let no_measure = ir.add_func("no_measure", FuncArity::UNARY)?;
        let body = ir.app(no_measure, n)?;
        let def = env.add_spec_def(ir, no_measure, &[param], IntSort::Int, body, None)?;
        assert!(matches!(
            verify_spec_def_termination(ir, def, env, budget, alloc).map(|v| v.free(alloc)),
            Err(VerifyError::MissingDecreases { func }) if func == no_measure
        ));
        Ok(())
    });
}

#[test]
fn out_of_domain_identity_cannot_supply_a_counterexample() {
    check_specs(|ir, env, alloc| {
        let identity = ir.add_func("identity", FuncArity::UNARY)?;
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        env.add_spec_def(ir, identity, &[param], IntSort::Nat, n, None)?;
        let minus_one = ir.const_int(-1)?;
        let call = ir.app(identity, minus_one)?;
        let goal = ir.eq(call, minus_one)?;
        let result = LinearGuard::new(
            prove_pred_with_specs(ir, goal, env, ProveBudget::DEFAULT, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(result.verdict.is_unknown(), "{:?}", result.verdict);
        Ok(())
    });
}

#[test]
fn nat_spec_equations_cannot_be_instantiated_outside_their_domain() {
    check_specs(|ir, env, alloc| {
        let budget = ProveBudget::DEFAULT;
        let bad = ir.add_func("bad", FuncArity::UNARY)?;
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        let zero = ir.const_int(0)?;
        let one = ir.const_int(1)?;
        let negative = ir.lt(n, zero)?;
        let same = ir.app(bad, n)?;
        let impossible = ir.add(one, same)?;
        let body = ir.ite(negative, impossible, zero)?;
        let def = env.add_spec_def(ir, bad, &[param], IntSort::Int, body, Some(n))?;
        let termination = LinearGuard::new(
            verify_spec_def_termination(ir, def, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(termination.verdict.is_proved(), "{:?}", termination.verdict);
        // The negative branch is unreachable over Nat. Assuming the equation
        // at -1 would introduce bad(-1) = 1 + bad(-1) and prove anything.
        let minus_one = ir.const_int(-1)?;
        let call = ir.app(bad, minus_one)?;
        let arbitrary = ir.const_int(57)?;
        let goal = ir.eq(call, arbitrary)?;
        let result = LinearGuard::new(
            prove_pred_with_specs(ir, goal, env, budget, alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(!result.verdict.is_proved(), "{:?}", result.verdict);
        Ok(())
    });
}

#[test]
fn spec_termination_charges_the_walk_even_without_obligations() {
    check_specs(|ir, env, alloc| {
        let f = ir.add_func("constant", FuncArity::ZERO)?;
        let zero = ir.const_int(0)?;
        let def = env.add_spec_def(ir, f, &[], IntSort::Int, zero, None)?;
        // The cycle walk visits the constant and the exit marker. The body
        // walk still needs a step even though it produces no obligations.
        for fuel in [0u32, 2] {
            let budget = ProveBudget::from_fuel(u64::from(fuel), 0);
            assert_eq!(
                verify_spec_def_termination(ir, def, env, budget, alloc).map(|v| v.free(alloc)),
                Err(VerifyError::StepBudgetExhausted { used: fuel, limit: fuel }),
            );
        }
        let result = LinearGuard::new(
            verify_spec_def_termination(ir, def, env, ProveBudget::from_fuel(3, 0), alloc)?,
            |v: SpecVerdict<'_>| v.free(alloc),
        );
        assert!(result.verdict.is_proved());
        Ok(())
    });
}

#[test]
fn mutually_recursive_specs_are_rejected_before_unfolding() {
    check_specs(|ir, env, alloc| {
        let param = ir.add_var("n", IntSort::Nat)?;
        let n = ir.var(param)?;
        let f = ir.add_func("f", FuncArity::UNARY)?;
        let g = ir.add_func("g", FuncArity::UNARY)?;
        let f_n = ir.app(f, n)?;
        let g_n = ir.app(g, n)?;
        let def = env.add_spec_def(ir, f, &[param], IntSort::Int, g_n, Some(n))?;
        env.add_spec_def(ir, g, &[param], IntSort::Int, f_n, Some(n))?;
        assert!(matches!(
            verify_spec_def_termination(ir, def, env, ProveBudget::DEFAULT, alloc)
                .map(|v| v.free(alloc)),
            Err(VerifyError::MutualRecursionUnsupported { func_a, func_b })
                if (func_a, func_b) == (f, g) || (func_a, func_b) == (g, f)
        ));
        Ok(())
    });
}

/// Checks that an SMT-LIB2 string has strictly balanced parentheses and non-empty body.
fn assert_balanced_sexpr(text: &str) {
    let mut depth: i32 = 0;
    let mut in_comment = false;
    let mut saw_paren = false;
    for b in text.bytes() {
        if in_comment {
            if b == b'\n' {
                in_comment = false;
            }
            continue;
        }
        match b {
            b';' => in_comment = true,
            b'(' => {
                depth += 1;
                saw_paren = true;
            }
            b')' => {
                depth -= 1;
                assert!(depth >= 0, "unmatched ')' in SMT-LIB2:\n{text}");
            }
            _ => {}
        }
    }
    assert!(saw_paren, "SMT-LIB2 output contained no s-expressions:\n{text}");
    assert_eq!(depth, 0, "unclosed '(' in SMT-LIB2 (depth={depth}):\n{text}");
}

#[test]
fn bounds_check_proved_for_all_lengths() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let xs = success(ir.add_var("xs", IntSort::Int));
        let i = success(ir.add_var("i", IntSort::Nat));

        let i_e = success(ir.var(i));
        let len_xs = success(ir.len(xs));
        let req = success(ir.lt(i_e, len_xs));
        let ens = success(ir.pred_true());
        let chk = success(ir.index_check(i_e, len_xs, 1));
        let contract = success(ir.make_contract("get_unchecked", req, ens, chk));

        let verdict = success(verify_contract(&mut ir, &contract, alloc));
        let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
        let Some(proof) = v_guard.proof() else {
            panic!("requires(i < xs.len()) must prove bounds safety");
        };
        assert!(proof.vc_count() >= 2);
        assert!(proof.steps_used() > 0);
        let witness = proof.assume_witness();
        assert_eq!(witness.digest(), proof.digest());
    });
}

#[test]
fn unbounded_inductive_while_loop_proved() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let xs = success(ir.add_var("xs", IntSort::Int));
        let n = success(ir.add_var("n", IntSort::Nat));
        let i = success(ir.add_var("i", IntSort::I64));

        let zero = success(ir.const_int(0));
        let one = success(ir.const_int(1));
        let i_e = success(ir.var(i));
        let n_e = success(ir.var(n));
        let len_xs = success(ir.len(xs));

        // requires: n == len(xs)
        let req = success(ir.eq(n_e, len_xs));
        // ensures: i == n
        let ens = success(ir.eq(i_e, n_e));

        // invariant: 0 <= i && i <= n
        let inv_lo = success(ir.le(zero, i_e));
        let inv_hi = success(ir.le(i_e, n_e));
        let inv = success(ir.and(inv_lo, inv_hi));

        // cond: i < n
        let cond = success(ir.lt(i_e, n_e));

        // body: { index_check(i, len(xs)); i = i + 1; }
        let idx_chk = success(ir.index_check(i_e, len_xs, 10));
        let i_plus_1 = success(ir.add(i_e, one));
        let inc_i = success(ir.assign(i, i_plus_1));
        let loop_body = success(ir.seq(&[idx_chk, inc_i]));

        let init_i = success(ir.assign(i, zero));
        let while_s = success(ir.while_loop(inv, cond, loop_body));
        let body = success(ir.seq(&[init_i, while_s]));

        let contract = success(ir.make_contract("sum_loop", req, ens, body));
        let verdict = success(verify_contract(&mut ir, &contract, alloc));
        let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));

        let Some(proof) = v_guard.proof() else {
            panic!("inductive loop must be proved for ALL unbounded n");
        };
        // Base case + inductive step + index check + postcondition = 4 VCs.
        assert_eq!(proof.vc_count(), 4);
    });
}

#[test]
fn loop_havoc_keeps_values_outside_the_entry_domain() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let i = ir.add_var("i", IntSort::Nat)?;
        let index = ir.var(i)?;
        let zero = ir.const_int(0)?;
        let minus_one = ir.const_int(-1)?;
        let pre = ir.eq(index, zero)?;
        let invariant = ir.ge(index, minus_one)?;
        let nonnegative = ir.ge(index, zero)?;
        let step = ir.assign(i, minus_one)?;

        // The first iteration sets i = -1. Check both the exit state and
        // the next iteration when the loop continues.
        let exit = ir.while_loop(invariant, nonnegative, step)?;
        let check = ir.assert_stmt(nonnegative, 123)?;
        let body = ir.seq(&[check, step])?;
        let truth = ir.pred_true()?;
        let repeat = ir.while_loop(invariant, truth, body)?;
        for (stmt, post, kind) in [
            (exit, nonnegative, VcKind::Postcondition),
            (repeat, truth, VcKind::Assertion { label: 123 }),
        ] {
            let contract = ir.make_contract("loop_domain", pre, post, stmt)?;
            let verdict = LinearGuard::new(
                verify_contract(&mut ir, &contract, alloc)?,
                |v: Verdict<'_>| v.free(alloc),
            );
            assert!(matches!(&*verdict,
                Verdict::Counterexample { failing_vc: Some(vc), model, .. }
                    if vc.kind == kind && ir.eval_pred(vc.pred, model) == Some(false)
            ), "{:?}", &*verdict);
        }
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn countdown_and_two_pointer_inductive_loops_proved() {
    run_leak_checked(|alloc| {
        // Countdown loop: `i = n; while i > 0 inv(0 <= i <= n) { i = i - 1; check(i, n); } ensures(i == 0)`
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let i = success(ir.add_var("i", IntSort::I64));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let i_e = success(ir.var(i));

            let req = success(ir.pred_true());
            let ens = success(ir.eq(i_e, zero));
            let inv_lo = success(ir.le(zero, i_e));
            let inv_hi = success(ir.le(i_e, n_e));
            let inv = success(ir.and(inv_lo, inv_hi));
            let cond = success(ir.gt(i_e, zero));

            let i_minus_1 = success(ir.sub(i_e, one));
            let dec = success(ir.assign(i, i_minus_1));
            let chk = success(ir.index_check(i_e, n_e, 1));
            let lbody = success(ir.seq(&[dec, chk]));

            let init = success(ir.assign(i, n_e));
            let wh = success(ir.while_loop(inv, cond, lbody));
            let body = success(ir.seq(&[init, wh]));

            let contract = success(ir.make_contract("countdown", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
            assert!(v_guard.is_proved(), "countdown loop must verify: {:?}", &*v_guard);
        }

        // Two-pointer reverse loop proving both bounds AND disjointness `lo != hi - 1`!
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let lo = success(ir.add_var("lo", IntSort::I64));
            let hi = success(ir.add_var("hi", IntSort::I64));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let lo_e = success(ir.var(lo));
            let hi_e = success(ir.var(hi));

            let req = success(ir.pred_true());
            let ens = success(ir.pred_true());

            // inv: 0 <= lo && lo <= hi && hi <= n
            let p1 = success(ir.le(zero, lo_e));
            let p2 = success(ir.le(lo_e, hi_e));
            let p3 = success(ir.le(hi_e, n_e));
            let p12 = success(ir.and(p1, p2));
            let inv = success(ir.and(p12, p3));

            // cond: lo + 1 < hi  (strictly guarantees lo < hi - 1, so disjoint!)
            let lo_plus_1 = success(ir.add(lo_e, one));
            let cond = success(ir.lt(lo_plus_1, hi_e));

            let hi_minus_1 = success(ir.sub(hi_e, one));
            let chk_lo = success(ir.index_check(lo_e, n_e, 1));
            let chk_hi = success(ir.index_check(hi_minus_1, n_e, 2));
            let chk_disj = success(ir.disjoint_check(lo_e, hi_minus_1, 3));
            let step_lo = success(ir.assign(lo, lo_plus_1));
            let step_hi = success(ir.assign(hi, hi_minus_1));
            let lbody = success(ir.seq(&[chk_lo, chk_hi, chk_disj, step_lo, step_hi]));

            let init_lo = success(ir.assign(lo, zero));
            let init_hi = success(ir.assign(hi, n_e));
            let wh = success(ir.while_loop(inv, cond, lbody));
            let body = success(ir.seq(&[init_lo, init_hi, wh]));

            let contract = success(ir.make_contract("reverse_in_place", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
            assert!(v_guard.is_proved(), "two-pointer reverse loop must verify: {:?}", &*v_guard);
        }
    });
}

#[test]
fn buggy_loop_off_by_one_and_missing_invariant_produce_counterexamples() {
    run_leak_checked(|alloc| {
        // Bug 1: off-by-one `while i <= n` -> `index_check(i, n)` fails with concrete `i == n`.
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let i = success(ir.add_var("i", IntSort::I64));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let i_e = success(ir.var(i));

            let req = success(ir.pred_true());
            let ens = success(ir.pred_true());
            let inv_lo = success(ir.le(zero, i_e));
            let inv_hi = success(ir.le(i_e, n_e));
            let inv = success(ir.and(inv_lo, inv_hi));
            let buggy_cond = success(ir.le(i_e, n_e));

            let chk = success(ir.index_check(i_e, n_e, 42));
            let i_plus_1 = success(ir.add(i_e, one));
            let inc = success(ir.assign(i, i_plus_1));
            let lbody = success(ir.seq(&[chk, inc]));
            let init = success(ir.assign(i, zero));
            let wh = success(ir.while_loop(inv, buggy_cond, lbody));
            let body = success(ir.seq(&[init, wh]));

            let contract = success(ir.make_contract("buggy_off_by_one", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));

            assert!(matches!(&*v_guard,
                Verdict::Counterexample { failing_vc: Some(vc), model, .. }
                if matches!(vc.kind, VcKind::IndexBounds { label: 42 } | VcKind::LoopInductiveStep { .. })
                    && ir.eval_pred(vc.pred, model) == Some(false)
            ), "off-by-one loop: {:?}", &*v_guard);
        }

        // Bug 2: missing `0 <= i` in invariant -> fails with concrete negative `i_iter < 0`.
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let i = success(ir.add_var("i", IntSort::I64));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let i_e = success(ir.var(i));

            let req = success(ir.pred_true());
            let ens = success(ir.eq(i_e, n_e));
            // Missing `0 <= i`!
            let weak_inv = success(ir.le(i_e, n_e));
            let cond = success(ir.lt(i_e, n_e));

            let chk = success(ir.index_check(i_e, n_e, 77));
            let i_plus_1 = success(ir.add(i_e, one));
            let inc = success(ir.assign(i, i_plus_1));
            let lbody = success(ir.seq(&[chk, inc]));
            let init = success(ir.assign(i, zero));
            let wh = success(ir.while_loop(weak_inv, cond, lbody));
            let body = success(ir.seq(&[init, wh]));

            let contract = success(ir.make_contract("missing_lower_inv", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));

            assert!(matches!(&*v_guard,
                Verdict::Counterexample { failing_vc: Some(vc), model, .. }
                if vc.kind == (VcKind::IndexBounds { label: 77 })
                    && ir.eval_pred(vc.pred, model) == Some(false)
            ), "missing 0 <= i: {:?}", &*v_guard);
        }

        // Bug 3: broken base case `i = -1` -> fails on `LoopBaseCase`.
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let i = success(ir.add_var("i", IntSort::I64));
            let neg_one = success(ir.const_int(-1));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let i_e = success(ir.var(i));

            let req = success(ir.pred_true());
            let ens = success(ir.pred_true());
            let inv_lo = success(ir.le(zero, i_e));
            let inv_hi = success(ir.le(i_e, n_e));
            let inv = success(ir.and(inv_lo, inv_hi));
            let cond = success(ir.lt(i_e, n_e));
            let i_plus_1 = success(ir.add(i_e, one));
            let inc = success(ir.assign(i, i_plus_1));
            let init = success(ir.assign(i, neg_one));
            let wh = success(ir.while_loop(inv, cond, inc));
            let body = success(ir.seq(&[init, wh]));

            let contract = success(ir.make_contract("broken_base_case", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));

            assert!(matches!(&*v_guard, Verdict::Counterexample {
                failing_vc: Some(VcObligation { kind: VcKind::LoopBaseCase { .. }, .. }), ..
            }), "loop base case: {:?}", &*v_guard);
        }
    });
}

#[test]
fn disjoint_swap_proved_and_overlapping_swap_refuted() {
    run_leak_checked(|alloc| {
        // Sound swap: `requires(0 <= i && i < j && j < len(xs))` -> disjoint + both in bounds.
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let xs = success(ir.add_var("xs", IntSort::Int));
            let i = success(ir.add_var("i", IntSort::I64));
            let j = success(ir.add_var("j", IntSort::I64));
            let zero = success(ir.const_int(0));
            let i_e = success(ir.var(i));
            let j_e = success(ir.var(j));
            let len_xs = success(ir.len(xs));

            let p1 = success(ir.le(zero, i_e));
            let p2 = success(ir.lt(i_e, j_e));
            let p3 = success(ir.lt(j_e, len_xs));
            let p12 = success(ir.and(p1, p2));
            let req = success(ir.and(p12, p3));
            let ens = success(ir.pred_true());

            let c1 = success(ir.index_check(i_e, len_xs, 1));
            let c2 = success(ir.index_check(j_e, len_xs, 2));
            let c3 = success(ir.disjoint_check(i_e, j_e, 3));
            let body = success(ir.seq(&[c1, c2, c3]));

            let contract = success(ir.make_contract("disjoint_swap", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
            assert!(v_guard.is_proved(), "disjoint swap must verify: {:?}", &*v_guard);
        }

        // Buggy swap: `requires(0 <= i && i <= j && j < len(xs))` -> `disjoint_check(i, j)` fails with `i == j`!
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let xs = success(ir.add_var("xs", IntSort::Int));
            let i = success(ir.add_var("i", IntSort::I64));
            let j = success(ir.add_var("j", IntSort::I64));
            let zero = success(ir.const_int(0));
            let i_e = success(ir.var(i));
            let j_e = success(ir.var(j));
            let len_xs = success(ir.len(xs));

            let p1 = success(ir.le(zero, i_e));
            let p2 = success(ir.le(i_e, j_e));
            let p3 = success(ir.lt(j_e, len_xs));
            let p12 = success(ir.and(p1, p2));
            let req = success(ir.and(p12, p3));
            let ens = success(ir.pred_true());

            let c3 = success(ir.disjoint_check(i_e, j_e, 99));
            let contract = success(ir.make_contract("overlapping_swap", req, ens, c3));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));

            assert!(matches!(&*v_guard,
                Verdict::Counterexample { failing_vc: Some(vc), model, .. }
                if vc.kind == (VcKind::DisjointIndex { label: 99 })
                    && model.var_value(i) == model.var_value(j)
            ), "overlapping swap: {:?}", &*v_guard);
        }
    });
}

#[test]
fn overflow_freedom_interval_proved_and_tight_bound_refuted() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let a = success(ir.add_var("a", IntSort::I64));
        let b = success(ir.add_var("b", IntSort::I64));
        let zero = success(ir.const_int(0));
        let k1000 = success(ir.const_int(1000));
        let k2000 = success(ir.const_int(2000));
        let k1999 = success(ir.const_int(1999));
        let a_e = success(ir.var(a));
        let b_e = success(ir.var(b));
        let sum = success(ir.add(a_e, b_e));

        let a_lo = success(ir.le(zero, a_e));
        let a_hi = success(ir.le(a_e, k1000));
        let b_lo = success(ir.le(zero, b_e));
        let b_hi = success(ir.le(b_e, k1000));
        let ab1 = success(ir.and(a_lo, a_hi));
        let ab2 = success(ir.and(b_lo, b_hi));
        let req = success(ir.and(ab1, ab2));

        // Proved: `0 <= a <= 1000 && 0 <= b <= 1000 ==> a + b <= 2000`.
        let ens_ok = success(ir.le(sum, k2000));
        let ovf_chk = success(ir.non_overflow_check(sum, 0, 2000, 1));
        let c_ok = success(ir.make_contract("add_bounded", req, ens_ok, ovf_chk));
        let v_ok = success(verify_contract(&mut ir, &c_ok, alloc));
        let v_ok_g = LinearGuard::new(v_ok, |v: Verdict<'_>| v.free(alloc));
        assert!(v_ok_g.is_proved(), "bounded sum must verify: {:?}", &*v_ok_g);

        // Counterexample: `0 <= a <= 1000 && 0 <= b <= 1000 ==> a + b <= 1999` fails at `a = 1000, b = 1000`.
        let ens_tight = success(ir.le(sum, k1999));
        let nop = success(ir.nop());
        let c_bad = success(ir.make_contract("add_too_tight", req, ens_tight, nop));
        let v_bad = success(verify_contract(&mut ir, &c_bad, alloc));
        let v_bad_g = LinearGuard::new(v_bad, |v: Verdict<'_>| v.free(alloc));
        assert!(matches!(&*v_bad_g, Verdict::Counterexample { model, .. }
            if model.var_value(a).zip(model.var_value(b)).is_some_and(|(va, vb)|
                (0..=1000).contains(&va) && (0..=1000).contains(&vb) && va + vb > 1999)
        ), "a + b <= 1999: {:?}", &*v_bad_g);
    });
}

#[test]
fn congruence_closure_and_disequality_rules() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let a = ir.add_var("a", IntSort::Int)?;
        let b = ir.add_var("b", IntSort::Int)?;
        let c = ir.add_var("c", IntSort::Int)?;
        let d = ir.add_var("d", IntSort::Int)?;
        let f = ir.add_func("f", FuncArity::UNARY)?;
        let g = ir.add_func("g", FuncArity::BINARY)?;

        let a_e = ir.var(a)?;
        let b_e = ir.var(b)?;
        let c_e = ir.var(c)?;
        let d_e = ir.var(d)?;
        let one = ir.const_int(1)?;
        let zero = ir.const_int(0)?;

        // 1. `a == b ==> f(a) == f(b)`
        let fa = ir.app(f, a_e)?;
        let fb = ir.app(f, b_e)?;
        let ab = ir.eq(a_e, b_e)?;
        let fafb = ir.eq(fa, fb)?;
        let p1 = ir.implies(ab, fafb)?;
        let verdict = prove_pred(&ir, p1, alloc);
        let proved = verdict.is_proved();
        verdict.free(alloc);
        assert!(proved, "a == b ==> f(a) == f(b) must be proved");

        // 2. Compound shifted argument: `b == a + 1 ==> f(b) == f(a + 1)`
        let a_plus_1 = ir.add(a_e, one)?;
        let f_ap1 = ir.app(f, a_plus_1)?;
        let b_eq_ap1 = ir.eq(b_e, a_plus_1)?;
        let fb_eq_fap1 = ir.eq(fb, f_ap1)?;
        let p2 = ir.implies(b_eq_ap1, fb_eq_fap1)?;
        let verdict = prove_pred(&ir, p2, alloc);
        let proved = verdict.is_proved();
        verdict.free(alloc);
        assert!(proved, "b == a + 1 ==> f(b) == f(a + 1) must be proved");

        // 3. Transitive `len` congruence: `a == b && b == c && len(a) > 0 ==> len(c) > 0`
        let bc = ir.eq(b_e, c_e)?;
        let len_a = ir.len(a)?;
        let len_c = ir.len(c)?;
        let la_pos = ir.gt(len_a, zero)?;
        let lc_pos = ir.gt(len_c, zero)?;
        let prem1 = ir.and(ab, bc)?;
        let prem = ir.and(prem1, la_pos)?;
        let p3 = ir.implies(prem, lc_pos)?;
        let verdict = prove_pred(&ir, p3, alloc);
        let proved = verdict.is_proved();
        verdict.free(alloc);
        assert!(proved, "transitive len congruence must be proved");

        // 4. Binary congruence: `a == b && c == d ==> g(a, c) == g(b, d)`
        let cd = ir.eq(c_e, d_e)?;
        let gac = ir.app2(g, a_e, c_e)?;
        let gbd = ir.app2(g, b_e, d_e)?;
        let ab_cd = ir.and(ab, cd)?;
        let g_eq = ir.eq(gac, gbd)?;
        let p4 = ir.implies(ab_cd, g_eq)?;
        let verdict = prove_pred(&ir, p4, alloc);
        let proved = verdict.is_proved();
        verdict.free(alloc);
        assert!(proved, "binary congruence must be proved");

        // 5. Disequality + inequality: `a != b && a <= b ==> a < b`
        let a_ne_b = ir.ne(a_e, b_e)?;
        let a_le_b = ir.le(a_e, b_e)?;
        let a_lt_b = ir.lt(a_e, b_e)?;
        let diseq_prem = ir.and(a_ne_b, a_le_b)?;
        let p5 = ir.implies(diseq_prem, a_lt_b)?;
        let verdict = prove_pred(&ir, p5, alloc);
        let proved = verdict.is_proved();
        verdict.free(alloc);
        assert!(proved, "a != b && a <= b ==> a < b must be proved");

        // 6. Negative congruence test: `a != b ==> f(a) == f(b)` MUST give counterexample!
        let p6 = ir.implies(a_ne_b, fafb)?;
        let v6 = LinearGuard::new(prove_pred(&ir, p6, alloc), |v: Verdict<'_>| v.free(alloc));
        assert!(v6.is_counterexample(), "a != b ==> f(a) == f(b) must be refuted: {:?}", &*v6);
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn pruning_keeps_original_conjunct_depth() {
    let result = run_leak_checked(|alloc| {
        let limits = VerifyLimits { max_depth: 2, ..VerifyLimits::SHIPPED };
        let mut ir = LinearGuard::new(VerifyIr::new(limits), |v: VerifyIr<'_>| v.free(alloc));
        let f = ir.pred_false()?;
        let p = ir.not(f)?;
        let within = ir.implies(p, p)?;
        crate::vc::prune_and_isolate_context(&ir, within, alloc)?.free(alloc);

        // Each negation fits on its own. The conjunction puts its child
        // one level beyond the budget under the outer implication.
        let both = ir.and(p, p)?;
        let nested = ir.implies(both, p)?;
        let err = VerifyError::DepthExceeded { depth: 3, limit: 2 };
        assert_eq!(
            crate::vc::prune_and_isolate_context(&ir, nested, alloc).map(|v| v.free(alloc)),
            Err(err),
        );
        let verdict = LinearGuard::new(prove_pred(&ir, nested, alloc), |v: Verdict<'_>| v.free(alloc));
        assert!(matches!(&*verdict, Verdict::Unknown {
            reason: UnknownReason::IrError(e), ..
        } if *e == err));
        Ok::<(), VerifyError>(())
    });
    assert_eq!(result, Ok(()));
}

#[test]
fn nonlinear_and_budget_exhaustion_return_unknown_never_proved() {
    run_leak_checked(|alloc| {
        // Non-linear: `x >= 0 ==> x * x >= x` (unbounded `x`, non-linear) -> `Unknown(NonLinear)`.
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let x = success(ir.add_var("x", IntSort::Nat));
            let x_e = success(ir.var(x));
            let xx = success(ir.mul(x_e, x_e));
            let goal = success(ir.ge(xx, x_e));

            let verdict = LinearGuard::new(prove_pred(&ir, goal, alloc), |v: Verdict<'_>| {
                v.free(alloc);
            });
            assert!(matches!(&*verdict, Verdict::Unknown { reason: UnknownReason::NonLinear, .. }));
        }

        // The negated goal has a finite upper endpoint outside i128.
        {
            let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
                v.free(alloc);
            });
            let x = success(ir.add_var("x", IntSort::U64));
            let y = success(ir.add_var("y", IntSort::U64));
            let x = success(ir.var(x));
            let y = success(ir.var(y));
            let max = success(ir.const_int(i128::MAX));
            let zero = success(ir.const_int(0));
            let product = success(ir.mul(max, y));
            let sum = success(ir.add(x, product));
            let goal = success(ir.ge(sum, zero));
            let verdict = LinearGuard::new(prove_pred(&ir, goal, alloc), |v: Verdict<'_>| v.free(alloc));
            assert!(matches!(&*verdict, Verdict::Unknown { reason: UnknownReason::WeightOverflow, .. }));
        }

        // Tight step budget -> `Unknown(StepBudgetExhausted)`.
        {
            let mut tight = VerifyLimits::SHIPPED;
            tight.max_steps = 4;
            let mut ir = LinearGuard::new(VerifyIr::new(tight), |x: VerifyIr<'_>| x.free(alloc));
            let a = success(ir.add_var("a", IntSort::Int));
            let b = success(ir.add_var("b", IntSort::Int));
            let c = success(ir.add_var("c", IntSort::Int));
            let a_e = success(ir.var(a));
            let b_e = success(ir.var(b));
            let c_e = success(ir.var(c));
            let ab = success(ir.lt(a_e, b_e));
            let bc = success(ir.lt(b_e, c_e));
            let ac = success(ir.lt(a_e, c_e));
            let prem = success(ir.and(ab, bc));
            let goal = success(ir.implies(prem, ac));

            let verdict = LinearGuard::new(prove_pred(&ir, goal, alloc), |v: Verdict<'_>| {
                v.free(alloc);
            });
            assert!(matches!(&*verdict, Verdict::Unknown {
                reason: UnknownReason::StepBudgetExhausted { .. }, ..
            }));
        }
    });
}

#[test]
fn smtlib2_emitter_valid_deterministic_and_bounded() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let xs = ir.add_var("xs", IntSort::Int)?;
        let i = ir.add_var("i", IntSort::Nat)?;
        let f = ir.add_func("hash", FuncArity::UNARY)?;

        let i_e = ir.var(i)?;
        let len_xs = ir.len(xs)?;
        let fi = ir.app(f, i_e)?;
        let zero = ir.const_int(0)?;
        let p1 = ir.lt(i_e, len_xs)?;
        let p2 = ir.ge(fi, zero)?;
        let pred = ir.implies(p1, p2)?;

        // 1. QF_LIA / QF_UFLIA emission + byte-for-byte determinism check.
        let mut buf1 = OwnString::new_in(*alloc.alloc());
        let mut buf2 = OwnString::new_in(*alloc.alloc());
        let n1 = success(emit_smtlib2(
            &ir,
            pred,
            "bounds_hash",
            Some(VcKind::IndexBounds { label: 1 }),
            SmtLogic::QfLia,
            &mut buf1,
            *alloc.alloc(),
        ));
        let n2 = success(emit_smtlib2(
            &ir,
            pred,
            "bounds_hash",
            Some(VcKind::IndexBounds { label: 1 }),
            SmtLogic::QfLia,
            &mut buf2,
            *alloc.alloc(),
        ));
        assert_eq!(n1, n2);
        assert_eq!(buf1.as_str(), buf2.as_str());
        assert_balanced_sexpr(buf1.as_str());
        assert!(buf1.as_str().contains("(set-logic QF_UFLIA)"));
        assert!(buf1.as_str().contains("(declare-const i_v1 Int)"));
        assert!(buf1.as_str().contains("(declare-const len_xs_v0 Int)"));
        assert!(buf1.as_str().contains("(declare-fun hash_f0 (Int) Int)"));
        assert!(buf1.as_str().contains("(assert (>= len_xs_v0 0))"));
        assert!(buf1.as_str().contains("(assert (not "));
        assert!(buf1.as_str().contains("(check-sat)"));

        // 2. Pure QF_LIA (no UFs) + QF_BV emission.
        let mut buf_lia = OwnString::new_in(*alloc.alloc());
        success(emit_smtlib2(&ir, p1, "pure_lia", None, SmtLogic::QfLia, &mut buf_lia, *alloc.alloc()));
        assert_balanced_sexpr(buf_lia.as_str());
        assert!(buf_lia.as_str().contains("(set-logic QF_LIA)"));

        let mut buf_bv = OwnString::new_in(*alloc.alloc());
        success(emit_smtlib2(&ir, p1, "pure_bv", None, SmtLogic::QfBv64, &mut buf_bv, *alloc.alloc()));
        assert_balanced_sexpr(buf_bv.as_str());
        assert!(buf_bv.as_str().contains("(set-logic QF_BV)"));
        assert!(buf_bv.as_str().contains("(_ BitVec 64)"));
        assert!(buf_bv.as_str().contains("bvslt"));

        // 3. Buffer cap enforcement (`bounded-progress`).
        let mut small_limits = VerifyLimits::SHIPPED;
        small_limits.max_smtlib_bytes = 32;
        let result = (|| {
            let mut ir_small =
                LinearGuard::new(VerifyIr::new(small_limits), |x: VerifyIr<'_>| x.free(alloc));
            let x = ir_small.add_var("x", IntSort::Int)?;
            let xe = ir_small.var(x)?;
            let eq = ir_small.eq(xe, xe)?;
            let mut tiny = OwnString::new_in(*alloc.alloc());
            Ok::<_, VerifyError>(emit_smtlib2(
                &ir_small, eq, "cap_test", None, SmtLogic::QfLia, &mut tiny, *alloc.alloc(),
            ))
        })()?;
        assert_eq!(result, Err(SmtEmitError::BufferLimitExceeded { limit: 32 }));
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

// ============================================================================
// `blaze-sim` Soundness & Completeness Oracle + Planted-Bug Controls
// ============================================================================

fn draw_diff_atom<'id>(
    tape: &Tape,
    ir: &mut VerifyIr<'id>,
    vars: &[VarId]
) -> PredId {
    let ops = [CmpOp::Lt, CmpOp::Le, CmpOp::Eq, CmpOp::Ne, CmpOp::Gt, CmpOp::Ge];
    let op = *some(tape.pick(&ops, "cmp op"));
    let kind = tape.below(3, "atom kind");
    let v0 = vars[tape.index(vars.len(), "lhs var")];
    let e0 = success(ir.var(v0));
    let rhs: ExprId = match kind {
        0 => {
            // `v0 op c`
            let c = i128::from(tape.int_in(-3..=3i32, "const"));
            success(ir.const_int(c))
        }
        1 => {
            // `v0 op v1`
            let v1 = vars[tape.index(vars.len(), "rhs var")];
            success(ir.var(v1))
        }
        _ => {
            // `v0 op (v1 + c)`
            let v1 = vars[tape.index(vars.len(), "rhs var")];
            let e1 = success(ir.var(v1));
            let c = i128::from(tape.int_in(-2..=2i32, "offset"));
            let ce = success(ir.const_int(c));
            success(ir.add(e1, ce))
        }
    };
    success(ir.cmp(op, e0, rhs))
}

fn draw_diff_formula<'id>(
    tape: &Tape,
    ir: &mut VerifyIr<'id>,
    vars: &[VarId]
) -> PredId {
    // Draw a premise conjunction of 1..=4 difference atoms implying a 1..=2 atom conclusion,
    // or a disjunction/implication tree so both valid and invalid formulas occur frequently!
    let Ok(prem_count) = usize::try_from(tape.int_in(1..=4i32, "premise count")) else {
        panic!("premise count is in 1..=4");
    };
    let mut prem = draw_diff_atom(tape, ir, vars);
    let mut i = 1;
    while i < prem_count {
        let next = draw_diff_atom(tape, ir, vars);
        if tape.coin("prem or") {
            prem = success(ir.or(prem, next));
        } else {
            prem = success(ir.and(prem, next));
        }
        i += 1;
    }

    let Ok(concl_count) = usize::try_from(tape.int_in(1..=2i32, "concl count")) else {
        panic!("conclusion count is in 1..=2");
    };
    let mut concl = draw_diff_atom(tape, ir, vars);
    if concl_count == 2 {
        let next = draw_diff_atom(tape, ir, vars);
        if tape.coin("concl and") {
            concl = success(ir.and(concl, next));
        } else {
            concl = success(ir.or(concl, next));
        }
    }
    if tape.coin("negate concl") {
        concl = success(ir.not(concl));
    }
    success(ir.implies(prem, concl))
}

/// Evaluates `formula` exhaustively over `[-3, 3]^3` (`343` points) to obtain an exact finite-box
/// validity oracle.
fn brute_force_all_valid_box3<'id>(
    ir: &VerifyIr<'id>,
    vars: [VarId; 3],
    formula: PredId,
    alloc: &BrandedAlloc<'id, Alloc<'_>>,
) -> bool {
    let mut x = -3i128;
    while x <= 3 {
        let mut y = -3i128;
        while y <= 3 {
            let mut z = -3i128;
            while z <= 3 {
                let b = { 
                    <[_]>::to_vec(&[
                        ModelBinding { key: ModelKey::Var(vars[0]), value: x },
                        ModelBinding { key: ModelKey::Var(vars[1]), value: y },
                        ModelBinding { key: ModelKey::Var(vars[2]), value: z },
                    ])
                };
                let m = Model::from_bindings(b, CompactVec::new());
                let ok = ir.eval_pred(formula, &m) == Some(true);
                m.free(alloc);
                if !ok {
                    return false;
                }
                z += 1;
            }
            y += 1;
        }
        x += 1;
    }
    true
}

/// The invariant: for EVERY 3-variable difference-logic + disequality formula over boxed integer
/// sorts `[-3, 3]`, `prove_pred` is BOTH sound (never proves a falsifiable formula) AND complete
/// (proves every valid formula), and every counterexample genuinely falsifies the formula.
fn check_boxed_soundness_and_completeness_oracle(
    tape: &Tape,
    plant: VerifyPlant,
) -> Result<(), Broke> {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let box_sort = IntSort::Range { min: -3, max: 3 };
        let v0 = success(ir.add_var("x", box_sort));
        let v1 = success(ir.add_var("y", box_sort));
        let v2 = success(ir.add_var("z", box_sort));
        let vars = [v0, v1, v2];

        let formula = draw_diff_formula(tape, &mut ir, &vars);
        let oracle_valid = brute_force_all_valid_box3(&ir, vars, formula, alloc);

        let verdict = LinearGuard::new(
            prove_pred_planted(&ir, formula, alloc, plant),
            |v: Verdict<'_>| v.free(alloc),
        );

        match &*verdict {
            Verdict::Proved(_) => {
                if !oracle_valid {
                    return Err(broke!(oracle: "SOUNDNESS VIOLATION: solver proved a falsifiable formula"));
                }
            }
            Verdict::Counterexample { model, .. } => {
                if oracle_valid {
                    return Err(broke!(oracle: "COMPLETENESS VIOLATION: counterexample returned for valid formula"));
                }
                if ir.eval_pred(formula, model) != Some(false) {
                    return Err(broke!(oracle: "INVALID COUNTEREXAMPLE: model did not falsify formula"));
                }
                for v in vars {
                    let val = model.var_value(v);
                    if let Some(val) = val {
                        if !box_sort.contains(val) {
                            return Err(broke!(oracle: "COUNTEREXAMPLE OUT OF SORT BOUNDS: ", val));
                        }
                    }
                }
            }
            Verdict::Unknown { reason, .. } => {
                return Err(broke!(oracle: "UNEXPECTED UNKNOWN on pure QF_IDL+diseq: ", reason.tag()));
            }
        }
        Ok(())
    })
}

#[test]
fn sim_soundness_and_completeness_oracle_256_cases() {
    check(Config::cases(256), |tape| {
        check_boxed_soundness_and_completeness_oracle(tape, VerifyPlant::None)
    });
}

/// The invariant: for 256 randomized UNBOUNDED (`IntSort::Int`) difference-logic + disequality
/// formulas, whenever `prove_pred` returns `Verdict::Proved`, NO random assignment in `[-100, 100]`
/// ever falsifies the formula.
#[test]
fn sim_unbounded_soundness_oracle_256_cases() {
    check(Config::cases(256), |tape| {
        run_leak_checked(|alloc| {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let v0 = success(ir.add_var("a", IntSort::Int));
            let v1 = success(ir.add_var("b", IntSort::Int));
            let v2 = success(ir.add_var("c", IntSort::Int));
            let v3 = success(ir.add_var("d", IntSort::Int));
            let vars = [v0, v1, v2, v3];

            let formula = draw_diff_formula(tape, &mut ir, &vars);
            let verdict = LinearGuard::new(
                prove_pred_planted(&ir, formula, alloc, NoPlant),
                |v: Verdict<'_>| v.free(alloc),
            );

            match &*verdict {
                Verdict::Proved(_) => {
                    // Sample 32 concrete assignments from the tape and verify NONE falsify `formula`.
                    let mut sample = 0;
                    while sample < 32 {
                        let values = vars.map(|var| ModelBinding {
                            key: ModelKey::Var(var),
                            value: i128::from(tape.int_in(-100..=100i32, "sample val")),
                        });
                        let b = {  <[_]>::to_vec(&values) };
                        let m = Model::from_bindings(b, CompactVec::new());
                        let eval = ir.eval_pred(formula, &m);
                        m.free(alloc);
                        if eval != Some(true) {
                            return Err(broke!(oracle: "UNBOUNDED SOUNDNESS VIOLATION on sample ", sample));
                        }
                        sample += 1;
                    }
                }
                Verdict::Counterexample { model, .. } => {
                    if ir.eval_pred(formula, model) != Some(false) {
                        return Err(broke!(oracle: "INVALID UNBOUNDED COUNTEREXAMPLE"));
                    }
                }
                Verdict::Unknown { reason, .. } => {
                    return Err(broke!(oracle: "UNEXPECTED UNKNOWN on unbounded QF_IDL: ", reason.tag()));
                }
            }
            Ok(())
        })
    });
}

#[test]
fn the_oracle_catches_planted_skip_negative_cycle_check() {
    let outcome = blaze_sim::search(Config::cases(128), |tape| {
        check_boxed_soundness_and_completeness_oracle(tape, VerifyPlant::SkipNegativeCycleCheck)
    });
    assert!(
        matches!(outcome, blaze_sim::Verdict::Failed(_)),
        "oracle MUST catch VerifyPlant::SkipNegativeCycleCheck"
    );
}

#[test]
fn the_oracle_catches_planted_ignore_disequality() {
    let outcome = blaze_sim::search(Config::cases(128), |tape| {
        check_boxed_soundness_and_completeness_oracle(tape, VerifyPlant::IgnoreDisequality)
    });
    assert!(
        matches!(outcome, blaze_sim::Verdict::Failed(_)),
        "oracle MUST catch VerifyPlant::IgnoreDisequality"
    );
}

#[test]
fn the_oracle_catches_planted_drop_loop_inductive_step_and_skip_congruence() {
    let checked = run_leak_checked(|alloc| {
        // 1. Buggy non-inductive loop MUST fail under normal mode, but passes when
        //    `DropLoopInductiveStep` is planted -> proves the control detects the planted bug!
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let n = ir.add_var("n", IntSort::Nat)?;
        let i = ir.add_var("i", IntSort::I64)?;
        let zero = ir.const_int(0)?;
        let one = ir.const_int(1)?;
        let n_e = ir.var(n)?;
        let i_e = ir.var(i)?;

        let req = ir.pred_true()?;
        let ens = ir.pred_true()?;
        // Base case `i = 0` satisfies `i == 0`, but `i = i + 1` breaks `i == 0`!
        let bad_inv = ir.eq(i_e, zero)?;
        let cond = ir.lt(i_e, n_e)?;
        let inc = ir.add(i_e, one)?;
        let step = ir.assign(i, inc)?;
        let init = ir.assign(i, zero)?;
        let wh = ir.while_loop(bad_inv, cond, step)?;
        let body = ir.seq(&[init, wh])?;
        let contract = ir.make_contract("non_inductive", req, ens, body)?;

        let real_v = verify_contract_planted(&mut ir, &contract, alloc, VerifyPlant::None)?;
        let refuted = real_v.is_counterexample();
        real_v.free(alloc);
        assert!(refuted, "real verifier must catch non-inductive invariant");

        let planted_v = verify_contract_planted(&mut ir, &contract, alloc, VerifyPlant::DropLoopInductiveStep)?;
        let proved = planted_v.is_proved();
        planted_v.free(alloc);
        assert!(
            proved,
            "planted DropLoopInductiveStep escapes detection, confirming the test catches it"
        );

        // 2. Congruence control: `a == b ==> f(a) == f(b)` is Proved normally, NOT Proved under
        //    `VerifyPlant::SkipCongruencePropagation`.
        let a = ir.add_var("a", IntSort::Int)?;
        let b = ir.add_var("b", IntSort::Int)?;
        let f = ir.add_func("f", FuncArity::UNARY)?;
        let ae = ir.var(a)?;
        let be = ir.var(b)?;
        let fa = ir.app(f, ae)?;
        let fb = ir.app(f, be)?;
        let ab = ir.eq(ae, be)?;
        let fafb = ir.eq(fa, fb)?;
        let cong = ir.implies(ab, fafb)?;

        let c_real = prove_pred_planted(&ir, cong, alloc, VerifyPlant::None);
        let proved = c_real.is_proved();
        c_real.free(alloc);
        assert!(proved);

        let c_planted = prove_pred_planted(&ir, cong, alloc, VerifyPlant::SkipCongruencePropagation);
        let proved = c_planted.is_proved();
        c_planted.free(alloc);
        assert!(!proved, "planted SkipCongruencePropagation must fail congruence");
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn if_branch_assume_and_nested_loops_proved() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });
        let rows = success(ir.add_var("rows", IntSort::Nat));
        let cols = success(ir.add_var("cols", IntSort::Nat));
        let r = success(ir.add_var("r", IntSort::I64));
        let c = success(ir.add_var("c", IntSort::I64));

        let zero = success(ir.const_int(0));
        let one = success(ir.const_int(1));
        let rows_e = success(ir.var(rows));
        let cols_e = success(ir.var(cols));
        let r_e = success(ir.var(r));
        let c_e = success(ir.var(c));

        // Inner loop: `c = 0; while c < cols inv(0 <= c <= cols) { index_check(c, cols); index_check(r, rows); c = c + 1; }`
        let c_inv_lo = success(ir.le(zero, c_e));
        let c_inv_hi = success(ir.le(c_e, cols_e));
        let c_inv = success(ir.and(c_inv_lo, c_inv_hi));
        let c_cond = success(ir.lt(c_e, cols_e));
        let chk_c = success(ir.index_check(c_e, cols_e, 1));
        let chk_r = success(ir.index_check(r_e, rows_e, 2));
        let c_plus_1 = success(ir.add(c_e, one));
        let inc_c = success(ir.assign(c, c_plus_1));
        let inner_body = success(ir.seq(&[chk_c, chk_r, inc_c]));
        let init_c = success(ir.assign(c, zero));
        let inner_while = success(ir.while_loop(c_inv, c_cond, inner_body));

        // Outer loop: `r = 0; while r < rows inv(0 <= r <= rows) { if cols > 0 { inner } else { nop }; r = r + 1; }`
        let cols_pos = success(ir.gt(cols_e, zero));
        let nop = success(ir.nop());
        let inner_seq = success(ir.seq(&[init_c, inner_while]));
        let guard_if = success(ir.if_stmt(cols_pos, inner_seq, nop));
        let r_plus_1 = success(ir.add(r_e, one));
        let inc_r = success(ir.assign(r, r_plus_1));
        let outer_body = success(ir.seq(&[guard_if, inc_r]));

        let r_inv_lo = success(ir.le(zero, r_e));
        let r_inv_hi = success(ir.le(r_e, rows_e));
        let r_inv = success(ir.and(r_inv_lo, r_inv_hi));
        let r_cond = success(ir.lt(r_e, rows_e));
        let init_r = success(ir.assign(r, zero));
        let outer_while = success(ir.while_loop(r_inv, r_cond, outer_body));

        let rows_ge_zero = success(ir.le(zero, rows_e));
        let assume_ok = success(ir.assume_stmt(rows_ge_zero));
        let r_eq_rows = success(ir.eq(r_e, rows_e));
        let final_assert = success(ir.assert_stmt(r_eq_rows, 3));
        let body = success(ir.seq(&[assume_ok, init_r, outer_while, final_assert]));

        let req = success(ir.pred_true());
        let ens = success(ir.eq(r_e, rows_e));
        let contract = success(ir.make_contract("nested_matrix_walk", req, ens, body));

        let verdict = success(verify_contract(&mut ir, &contract, alloc));
        let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
        assert!(v_guard.is_proved(), "nested 2D loop must verify: {:?}", &*v_guard);
    });
}

// ============================================================================
// Verus SOSP '24 Unreachable-Context Pruning & Sound Theory Isolation +
// Thrust PLDI '25 Prophecy Variable Propagation Tests
// ============================================================================

#[test]
fn verus_unreachable_context_pruning_preserves_verdicts_and_isolates_nonlinear() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });

        let i = ir.add_var("i", IntSort::Nat)?;
        let n = ir.add_var("n", IntSort::Nat)?;
        let u = ir.add_var("u", IntSort::Int)?;
        let v = ir.add_var("v", IntSort::Int)?;
        let a = ir.add_var("a", IntSort::Int)?;
        let b = ir.add_var("b", IntSort::Int)?;
        let c = ir.add_var("c", IntSort::Int)?;
        let noise_fn = ir.add_func("noise", FuncArity::UNARY)?;

        let i_e = ir.var(i)?;
        let n_e = ir.var(n)?;
        let u_e = ir.var(u)?;
        let v_e = ir.var(v)?;
        let a_e = ir.var(a)?;
        let b_e = ir.var(b)?;
        let c_e = ir.var(c)?;
        let zero = ir.const_int(0)?;
        let k10 = ir.const_int(10)?;
        let k20 = ir.const_int(20)?;

        // Unrelated linear, UF, and nonlinear hypotheses (including `i * i >= 0` sharing `i`!).
        let h_u = ir.eq(u_e, k10)?;
        let h_v = ir.eq(v_e, k20)?;
        let nu = ir.app(noise_fn, u_e)?;
        let h_uf = ir.gt(nu, zero)?;
        let ab = ir.mul(a_e, b_e)?;
        let h_nl_unrelated = ir.eq(ab, c_e)?;
        let ii = ir.mul(i_e, i_e)?;
        let h_nl_shared = ir.ge(ii, zero)?;
        let h_rel = ir.lt(i_e, n_e)?;

        let p1 = ir.and(h_u, h_v)?;
        let p2 = ir.and(p1, h_uf)?;
        let p3 = ir.and(p2, h_nl_unrelated)?;
        let p4 = ir.and(p3, h_nl_shared)?;
        let all_hyps = ir.and(p4, h_rel)?;

        // 1. Valid linear goal: all 5 unrelated/nonlinear assumptions are pruned (`pruned == 5`),
        //    leaving only `i < n`, proved in pure `TheorySlice::LinearInt`!
        let valid_formula = ir.implies(all_hyps, h_rel)?;
        let (verdict, stats, slice) = prove_pred_with_stats(&ir, valid_formula, alloc);
        let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
        let Some(proof) = v_guard.proof() else {
            panic!("isolated linear goal must be proved without nonlinear pollution");
        };
        assert_eq!(slice, TheorySlice::LinearInt);
        assert_eq!(stats.kept_assumptions, 1);
        assert_eq!(stats.pruned_assumptions, 5);
        assert_eq!(proof.prune_stats(), stats);

        // 2. Transitive reachability chain: `x == y && y == z && z == 7 && u < v ==> x == 7`.
        let x = ir.add_var("x", IntSort::Int)?;
        let y = ir.add_var("y", IntSort::Int)?;
        let z = ir.add_var("z", IntSort::Int)?;
        let x_e = ir.var(x)?;
        let y_e = ir.var(y)?;
        let z_e = ir.var(z)?;
        let k7 = ir.const_int(7)?;
        let h_xy = ir.eq(x_e, y_e)?;
        let h_yz = ir.eq(y_e, z_e)?;
        let h_z7 = ir.eq(z_e, k7)?;
        let h_uv = ir.lt(u_e, v_e)?;
        let chain1 = ir.and(h_xy, h_yz)?;
        let chain2 = ir.and(chain1, h_z7)?;
        let chain_with_noise = ir.and(chain2, h_uv)?;
        let goal_x7 = ir.eq(x_e, k7)?;
        let trans_formula = ir.implies(chain_with_noise, goal_x7)?;

        let (tv, t_stats, t_slice) = prove_pred_with_stats(&ir, trans_formula, alloc);
        let proved = tv.is_proved();
        tv.free(alloc);
        assert!(proved, "transitive chain must verify");
        assert_eq!(t_slice, TheorySlice::LinearInt);
        assert_eq!(t_stats.kept_assumptions, 3);
        assert_eq!(t_stats.pruned_assumptions, 1);

        // 3. Falsifiable formula with unrelated assumptions: pruning occurs (`pruned == 2`),
        //    verdict stays Counterexample, and counterexample self-verifies on full formula!
        let weak_rel = ir.le(i_e, n_e)?;
        let noise_hyps = ir.and(h_u, h_v)?;
        let bad_prem = ir.and(noise_hyps, weak_rel)?;
        let bad_formula = ir.implies(bad_prem, h_rel)?;
        let (bv, b_stats, _) = prove_pred_with_stats(&ir, bad_formula, alloc);
        let bv_guard = LinearGuard::new(bv, |v: Verdict<'_>| v.free(alloc));
        assert_eq!(b_stats.kept_assumptions, 1);
        assert_eq!(b_stats.pruned_assumptions, 2);
        assert!(matches!(&*bv_guard, Verdict::Counterexample { model, .. }
            if ir.eval_pred(bad_formula, model) == Some(false)
        ), "bad formula: {:?}", &*bv_guard);

        // 4. Contradictory unrelated assumption (`u < 0 && u > 0`): Pass 2 preserves exact
        //    completeness so verdicts remain identical to unpruned solving!
        let u_lt0 = ir.lt(u_e, zero)?;
        let u_gt0 = ir.gt(u_e, zero)?;
        let contra = ir.and(u_lt0, u_gt0)?;
        let contra_prem = ir.and(contra, weak_rel)?;
        let contra_formula = ir.implies(contra_prem, h_rel)?;
        let (cv, c_stats, _) = prove_pred_with_stats(&ir, contra_formula, alloc);
        let proved = cv.is_proved();
        cv.free(alloc);
        assert_eq!(c_stats.pruned_assumptions, 2);
        assert!(proved, "contradictory unrelated premise must still prove valid");
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn theory_isolation_partitions_obligations_and_emits_minimal_smtlib2_headers() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
            x.free(alloc);
        });

        let i = ir.add_var("i", IntSort::Nat)?;
        let n = ir.add_var("n", IntSort::Nat)?;
        let m = ir.add_var("mask_in", IntSort::U64)?;
        let p = ir.add_var("p", IntSort::Nat)?;
        let q = ir.add_var("q", IntSort::Nat)?;
        let bvand = ir.add_func("bvand", FuncArity::BINARY)?;

        let i_e = ir.var(i)?;
        let n_e = ir.var(n)?;
        let m_e = ir.var(m)?;
        let p_e = ir.var(p)?;
        let q_e = ir.var(q)?;
        let zero = ir.const_int(0)?;
        let k255 = ir.const_int(255)?;

        // Shared mixed precondition containing LinearInt + BitVector + NonlinearArith facts.
        let h_lin = ir.lt(i_e, n_e)?;
        let masked = ir.app2(bvand, m_e, k255)?;
        let h_bv = ir.le(masked, k255)?;
        let pq = ir.mul(p_e, q_e)?;
        let h_nl = ir.ge(pq, zero)?;
        let h_p_pos = ir.ge(p_e, zero)?;
        let mix1 = ir.and(h_lin, h_bv)?;
        let mix2 = ir.and(mix1, h_nl)?;
        let shared_pre = ir.and(mix2, h_p_pos)?;

        // Obligation 1: pure LinearInt goal (`0 <= i && i < n`).
        let ge0 = ir.le(zero, i_e)?;
        let goal_lin = ir.and(ge0, h_lin)?;
        let pred_lin = ir.implies(shared_pre, goal_lin)?;

        // Obligation 2: pure BitVector goal (`bvand(mask_in, 255) <= 255`).
        let pred_bv = ir.implies(shared_pre, h_bv)?;

        // Obligation 3: NonlinearArith goal (`p * p >= p`).
        let pp = ir.mul(p_e, p_e)?;
        let goal_nl = ir.ge(pp, p_e)?;
        let pred_nl = ir.implies(shared_pre, goal_nl)?;

        let obs = [
            VcObligation { id: VcId(0), kind: VcKind::IndexBounds { label: 1 }, pred: pred_lin },
            VcObligation { id: VcId(1), kind: VcKind::Assertion { label: 2 }, pred: pred_bv },
            VcObligation { id: VcId(2), kind: VcKind::Postcondition, pred: pred_nl },
        ];

        // Partition obligations into isolated theory slices.
        let part = partition_obligations_by_theory(&ir, &obs, &alloc)?;
        assert_eq!(part.total_len(), 3);
        assert_eq!(part.linear_int.len(), 1);
        assert_eq!(part.linear_int.as_slice()[0].id, VcId(0));
        assert_eq!(part.bit_vector.len(), 1);
        assert_eq!(part.bit_vector.as_slice()[0].id, VcId(1));
        assert_eq!(part.nonlinear_arith.len(), 1);
        assert_eq!(part.nonlinear_arith.as_slice()[0].id, VcId(2));
        part.free(&alloc);

        // 1. Isolated LinearInt SMT-LIB2 emission: pure `QF_LIA`, no `bvand`, no `p`/`q`!
        let mut buf_lia = OwnString::new_in(*alloc.alloc());
        let rep_lia = success(emit_smtlib2_isolated(
            &ir,
            pred_lin,
            "isolated_lin",
            Some(VcKind::IndexBounds { label: 1 }),
            &mut buf_lia,
            *alloc.alloc(),
        ));
        assert_balanced_sexpr(buf_lia.as_str());
        assert_eq!(rep_lia.slice, TheorySlice::LinearInt);
        assert_eq!(rep_lia.prune_stats.kept_assumptions, 1);
        assert_eq!(rep_lia.prune_stats.pruned_assumptions, 3);
        assert!(buf_lia.as_str().contains("(set-logic QF_LIA)"));
        assert!(!buf_lia.as_str().contains("QF_NIA"));
        assert!(!buf_lia.as_str().contains("QF_BV"));
        assert!(!buf_lia.as_str().contains("bvand"));
        assert!(!buf_lia.as_str().contains("mask_in"));
        assert!(!buf_lia.as_str().contains("p_v"));

        // 2. Isolated BitVector SMT-LIB2 emission: pure `QF_BV` with native `(bvand ...)`, no `i`/`n`/`p`!
        let mut buf_bv = OwnString::new_in(*alloc.alloc());
        let rep_bv = success(emit_smtlib2_isolated(
            &ir,
            pred_bv,
            "isolated_bv",
            Some(VcKind::Assertion { label: 2 }),
            &mut buf_bv,
            *alloc.alloc(),
        ));
        assert_balanced_sexpr(buf_bv.as_str());
        assert_eq!(rep_bv.slice, TheorySlice::BitVector);
        assert_eq!(rep_bv.prune_stats.kept_assumptions, 1);
        assert_eq!(rep_bv.prune_stats.pruned_assumptions, 3);
        assert!(buf_bv.as_str().contains("(set-logic QF_BV)"));
        assert!(buf_bv.as_str().contains("(_ BitVec 64)"));
        assert!(buf_bv.as_str().contains("(bvand "));
        assert!(!buf_bv.as_str().contains("QF_UFBV"));
        assert!(!buf_bv.as_str().contains("QF_LIA"));
        assert!(!buf_bv.as_str().contains("QF_NIA"));
        assert!(!buf_bv.as_str().contains("i_v"));

        // 3. Isolated NonlinearArith SMT-LIB2 emission: pure `QF_NIA`, no `bvand`, no `i`/`n`!
        let mut buf_nia = OwnString::new_in(*alloc.alloc());
        let rep_nia = success(emit_smtlib2_isolated(
            &ir,
            pred_nl,
            "isolated_nia",
            Some(VcKind::Postcondition),
            &mut buf_nia,
            *alloc.alloc(),
        ));
        assert_balanced_sexpr(buf_nia.as_str());
        assert_eq!(rep_nia.slice, TheorySlice::NonlinearArith);
        assert_eq!(rep_nia.prune_stats.kept_assumptions, 2);
        assert_eq!(rep_nia.prune_stats.pruned_assumptions, 2);
        assert!(buf_nia.as_str().contains("(set-logic QF_NIA)"));
        assert!(buf_nia.as_str().contains("(* "));
        assert!(!buf_nia.as_str().contains("QF_LIA"));
        assert!(!buf_nia.as_str().contains("QF_BV"));
        assert!(!buf_nia.as_str().contains("bvand"));
        assert!(!buf_nia.as_str().contains("i_v"));
        Ok::<_, VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn thrust_prophecy_variable_mut_borrow_proves_post_mutation_bounds_and_rejects_oob() {
    run_leak_checked(|alloc| {
        // 1. Callee `&mut` borrow contract: `advance(&mut idx)` ensures `^r == *r + 1`.
        //    Under `requires(idx + 1 < len(xs))`, post-mutation `index_check(idx, len(xs))` proves!
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let xs = success(ir.add_var("xs", IntSort::Int));
            let idx = success(ir.add_var("idx", IntSort::Nat));
            let one = success(ir.const_int(1));
            let idx_e = success(ir.var(idx));
            let len_xs = success(ir.len(xs));

            let h = success(bind_mut_borrow_prophecy(&mut ir, idx));
            let cur_e = success(ir.var(h.current));
            let proph_e = success(ir.var(h.prophecy));
            let cur_plus_1 = success(ir.add(cur_e, one));
            let post_inv = success(ir.eq(proph_e, cur_plus_1));
            let binding = h.with_invariant(post_inv);

            let borrow_call = success(lower_mut_borrow_call(&mut ir, binding));
            let chk = success(ir.index_check(idx_e, len_xs, 1));
            let body = success(ir.seq(&[borrow_call, chk]));

            let idx_plus_1 = success(ir.add(idx_e, one));
            let req = success(ir.lt(idx_plus_1, len_xs));
            let ens = success(ir.lt(idx_e, len_xs));
            let contract = success(ir.make_contract("advance_and_index", req, ens, body));

            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
            assert!(
                v_guard.is_proved(),
                "prophecy propagation of &mut advance must prove post-mutation bounds: {:?}",
                &*v_guard
            );

            // Negative control: weak precondition `idx < len(xs)` allows `^r == len(xs)` (OOB)!
            let weak_req = success(ir.lt(idx_e, len_xs));
            let chk_bad = success(ir.index_check(idx_e, len_xs, 2));
            let bad_body = success(ir.seq(&[borrow_call, chk_bad]));
            let bad_contract =
                success(ir.make_contract("advance_oob", weak_req, ens, bad_body));
            let bad_v = success(verify_contract(&mut ir, &bad_contract, alloc));
            let bad_g = LinearGuard::new(bad_v, |v: Verdict<'_>| v.free(alloc));
            assert!(matches!(&*bad_g,
                Verdict::Counterexample { failing_vc: Some(vc), model, .. }
                if vc.kind == (VcKind::IndexBounds { label: 2 })
                    && ir.eval_pred(vc.pred, model) == Some(false)
            ), "after &mut advance: {:?}", &*bad_g);
        }

        // 2. Inline `&mut` borrow scope with wrapping conditional mutation:
        //    `let r = &mut idx; if *r + 1 < n { *r = *r + 1; } else { *r = 0; }`
        //    Proves prophecy invariant `0 <= ^r && ^r < n` AND propagates it to post-borrow bounds!
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let n = success(ir.add_var("n", IntSort::Nat));
            let idx = success(ir.add_var("idx", IntSort::I64));
            let zero = success(ir.const_int(0));
            let one = success(ir.const_int(1));
            let n_e = success(ir.var(n));
            let idx_e = success(ir.var(idx));

            let h = success(bind_mut_borrow_prophecy(&mut ir, idx));
            let cur_e = success(ir.var(h.current));
            let proph_e = success(ir.var(h.prophecy));

            let cur_plus_1 = success(ir.add(cur_e, one));
            let cond = success(ir.lt(cur_plus_1, n_e));
            let then_s = success(ir.assign(h.current, cur_plus_1));
            let else_s = success(ir.assign(h.current, zero));
            let borrow_body = success(ir.if_stmt(cond, then_s, else_s));

            let proph_ge0 = success(ir.le(zero, proph_e));
            let proph_lt_n = success(ir.lt(proph_e, n_e));
            let post_inv = success(ir.and(proph_ge0, proph_lt_n));

            let scoped =
                success(lower_mut_borrow_scope(&mut ir, h.with_invariant(post_inv), borrow_body, 10, alloc));
            let post_chk = success(ir.index_check(idx_e, n_e, 11));
            let body = success(ir.seq(&[scoped, post_chk]));

            // `requires(0 < n && 0 <= idx)` ensures `*r + 1 >= 1 > 0` on the then-branch and `0 < n` on else.
            let n_pos = success(ir.gt(n_e, zero));
            let idx_ge0 = success(ir.le(zero, idx_e));
            let req = success(ir.and(n_pos, idx_ge0));
            let ens_lo = success(ir.le(zero, idx_e));
            let ens_hi = success(ir.lt(idx_e, n_e));
            let ens = success(ir.and(ens_lo, ens_hi));

            let contract = success(ir.make_contract("wrap_increment_mut", req, ens, body));
            let verdict = success(verify_contract(&mut ir, &contract, alloc));
            let v_guard = LinearGuard::new(verdict, |v: Verdict<'_>| v.free(alloc));
            assert!(
                v_guard.is_proved(),
                "inline &mut borrow scope must verify prophecy invariant + post-borrow bounds: {:?}",
                &*v_guard
            );
        }

        // 3. Chained `&mut` prophecy bindings via `generate_vcs_with_prophecies`:
        //    Two sequential `&mut idx` increments (+1 each) prove `idx < len(xs)` under `idx + 2 < len(xs)`,
        //    and fail under `idx + 1 < len(xs)`!
        {
            let mut ir =
                LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |x: VerifyIr<'_>| {
                    x.free(alloc);
                });
            let xs = success(ir.add_var("xs", IntSort::Int));
            let idx = success(ir.add_var("idx", IntSort::Nat));
            let one = success(ir.const_int(1));
            let two = success(ir.const_int(2));
            let idx_e = success(ir.var(idx));
            let len_xs = success(ir.len(xs));

            let h1 = success(bind_mut_borrow_prophecy(&mut ir, idx));
            let h1_cur = success(ir.var(h1.current));
            let h1_proph = success(ir.var(h1.prophecy));
            let h1_inc = success(ir.add(h1_cur, one));
            let b1 = h1.with_invariant(success(ir.eq(h1_proph, h1_inc)));

            let h2 = success(bind_mut_borrow_prophecy(&mut ir, idx));
            let h2_cur = success(ir.var(h2.current));
            let h2_proph = success(ir.var(h2.prophecy));
            let h2_inc = success(ir.add(h2_cur, one));
            let b2 = h2.with_invariant(success(ir.eq(h2_proph, h2_inc)));

            let nop = success(ir.nop());
            let ens = success(ir.lt(idx_e, len_xs));

            // Sound precondition: `idx + 2 < len(xs)`.
            let idx_plus_2 = success(ir.add(idx_e, two));
            let req_ok = success(ir.lt(idx_plus_2, len_xs));
            let c_ok = success(ir.make_contract("double_advance_ok", req_ok, ens, nop));
            let vcs_ok =
                success(generate_vcs_with_prophecies(&mut ir, &c_ok, &[b1, b2], alloc));
            let [only] = vcs_ok.obligations() else {
                vcs_ok.free(alloc);
                panic!("double_advance_ok must generate exactly one obligation");
            };
            let pred = only.pred;
            vcs_ok.free(alloc);
            let v_ok = prove_pred(&ir, pred, alloc);
            let proved = v_ok.is_proved();
            v_ok.free(alloc);
            assert!(proved, "chained +1/+1 prophecy must prove idx < len(xs)");

            // Negative control: `idx + 1 < len(xs)` is insufficient after two +1 mutations!
            let idx_plus_1 = success(ir.add(idx_e, one));
            let req_bad = success(ir.lt(idx_plus_1, len_xs));
            let c_bad = success(ir.make_contract("double_advance_bad", req_bad, ens, nop));
            let vcs_bad =
                success(generate_vcs_with_prophecies(&mut ir, &c_bad, &[b1, b2], alloc));
            let [only] = vcs_bad.obligations() else {
                vcs_bad.free(alloc);
                panic!("double_advance_bad must generate exactly one obligation");
            };
            let pred = only.pred;
            vcs_bad.free(alloc);
            let v_bad = prove_pred(&ir, pred, alloc);
            let refuted = v_bad.is_counterexample();
            v_bad.free(alloc);
            assert!(refuted, "chained +1/+1 prophecy must catch OOB");
        }
    });
}

#[test]
fn prove_budget_preserves_stricter_limits_and_clamps_oversized_fuel() {
    assert_eq!(ProveBudget::DEFAULT, ProveBudget::new(50_000, 20_000, 0));
    let oversized = ProveBudget::from_fuel(u64::MAX, 9);
    assert_eq!(VerifyLimits::SMALLEST.with_budget(oversized), VerifyLimits::SMALLEST);
    let unlimited = VerifyLimits {
        max_steps: u32::MAX,
        max_branches: u32::MAX,
        ..VerifyLimits::SHIPPED
    };
    assert_eq!(oversized.apply_to_limits(unlimited), unlimited);
    let tight = VerifyLimits::SHIPPED.with_budget(ProveBudget::new(7, 2, 19));
    assert_eq!((tight.max_steps, tight.max_branches), (7, 2));
}

#[test]
fn deterministic_budget_produces_identical_verdict_and_proof_hint_across_runs() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let x = success(ir.add_var("x", IntSort::Nat));
        let x = success(ir.var(x));
        let zero = success(ir.const_int(0));
        let square = success(ir.mul(x, x));
        let valid = success(ir.ge(x, zero));
        let invalid = success(ir.gt(x, zero));
        let undecided = success(ir.ge(square, x));
        let budget = ProveBudget::new(50_000, 100, 37);
        let solve = |pred| {
            LinearGuard::new(prove_pred_with_budget(&ir, pred, budget, alloc), |v: Verdict<'_>| {
                v.free(alloc);
            })
        };
        let proved = solve(valid);
        let Some(proof) = proved.proof() else {
            panic!("natural numbers are nonnegative");
        };
        assert!(proved.proof_hint().is_none());
        let refuted = solve(invalid);
        let Verdict::Counterexample { failing_vc, model, steps_used } = &*refuted else {
            panic!("zero must refute strict positivity");
        };
        assert_eq!(ir.eval_pred(invalid, model), Some(false));
        assert!(refuted.proof_hint().is_none());
        let unknown = solve(undecided);
        let Verdict::Unknown { failing_vc: vc, reason, hint, steps_used: steps } = &*unknown else {
            panic!("unbounded square must remain open");
        };
        assert_eq!(unknown.proof_hint(), Some(hint));
        for _ in 0..3 {
            let repeated = solve(valid);
            assert_eq!(repeated.proof(), Some(proof));
            assert_eq!(some(repeated.proof()).digest().as_bytes(), proof.digest().as_bytes());

            let repeated = solve(invalid);
            let Verdict::Counterexample { failing_vc: f, model: m, steps_used: s } = &*repeated else {
                panic!("counterexample changed across runs");
            };
            assert_eq!((f, m.bindings(), s), (failing_vc, model.bindings(), steps_used));

            let repeated = solve(undecided);
            let Verdict::Unknown { failing_vc: f, reason: r, hint: h, steps_used: s } = &*repeated else {
                panic!("unknown verdict changed across runs");
            };
            assert_eq!((f, r, h, s), (vc, reason, hint, steps));
        }
    });
}

#[test]
fn proof_hint_human_box_preserves_decimal_limits_and_line_breaks() {
    let hint = ProofHint::fuel_exhausted(0, u64::MAX, 12, 100, "acc");
    let mut text = blaze_own::FixedString::<512>::new();
    hint.write_human_to(|chunk| assert!(text.try_push_str(chunk).is_ok()));
    assert_eq!(
        text.as_str(),
        "  ╭─ proof hint [fuel_exhausted]\n  │ steps: 0/18446744073709551615  conflicts: 12/100  hotspot: acc\n  │ fix: Split the proof with an intermediate assert(...) or a helper lemma about acc. Increase --fuel only if needed.\n  ╰─"
    );
}

#[test]
fn proof_hint_fuel_exhausted_is_actionable_and_deterministic() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let a = success(ir.add_var("a", IntSort::Int));
        let b = success(ir.add_var("b", IntSort::Int));
        let a = success(ir.var(a));
        let b = success(ir.var(b));
        let zero = success(ir.const_int(0));
        let ab = success(ir.lt(a, b));
        let positive = success(ir.gt(b, zero));
        let goal = success(ir.and(ab, positive));
        let tie = success(ir.lt(b, a));
        let budget = ProveBudget::from_fuel(4, 0);
        let solve = || {
            LinearGuard::new(prove_pred_with_budget(&ir, goal, budget, alloc), |v: Verdict<'_>| {
                v.free(alloc);
            })
        };
        let first = solve();
        let Some(ProofHint::FuelExhausted {
            used_steps, limit_steps, used_conflicts, limit_conflicts, hotspot_var, suggestion,
        }) = first.proof_hint() else {
            panic!("expected fuel exhaustion, got {:?}", &*first);
        };
        assert_eq!((*used_steps, *limit_steps, *used_conflicts, *limit_conflicts), (4, 4, 0, 4));
        assert_eq!(hotspot_var.kept(), "b");
        assert!(suggestion.kept().contains("assert("));
        assert_eq!(first.proof_hint(), solve().proof_hint());

        // The first variable in the expression has the higher VarId.
        let tied = LinearGuard::new(
            prove_pred_with_budget(&ir, tie, ProveBudget::from_fuel(1, 0), alloc),
            |v: Verdict<'_>| v.free(alloc),
        );
        assert!(matches!(tied.proof_hint(), Some(ProofHint::FuelExhausted { hotspot_var, .. })
            if hotspot_var.kept() == "a"));

        // A negated conjunction needs a split. A zero conflict budget forbids that split.
        let branch = LinearGuard::new(
            prove_pred_with_budget(&ir, goal, ProveBudget::new(1000, 0, 0), alloc),
            |v: Verdict<'_>| v.free(alloc),
        );
        assert!(matches!(&*branch, Verdict::Unknown {
            reason: UnknownReason::BranchBudgetExhausted { limit: 0, .. },
            hint: ProofHint::FuelExhausted { used_conflicts: 0, limit_conflicts: 0, .. },
            ..
        }));
    });
}

#[test]
fn proof_hint_missing_loop_invariant_names_modified_vars() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let i = success(ir.add_var("i", IntSort::Nat));
        let acc = success(ir.add_var("acc", IntSort::Nat));
        let index = success(ir.var(i));
        let sum = success(ir.var(acc));
        let one = success(ir.const_int(1));
        let truth = success(ir.pred_true());
        let cond = success(ir.lt(index, one));
        let next_sum = success(ir.add(sum, index));
        let next_index = success(ir.add(index, one));
        let update = success(ir.assign(acc, next_sum));
        let increment = success(ir.assign(i, next_index));
        // Assignment order deliberately reverses VarId order.
        let body = success(ir.seq(&[update, increment]));
        let wh = success(ir.while_loop(truth, cond, body));
        let square = success(ir.mul(sum, sum));
        let post = success(ir.ge(square, sum));
        let contract = success(ir.make_contract("sum_loop", truth, post, wh));
        // Exhausting fuel during VC generation takes precedence over the trivial invariant.
        let limits = ir.limits();
        let exhausted = LinearGuard::new(
            success(verify_contract_with_budget(&mut ir, &contract, ProveBudget::from_fuel(0, 0), alloc)),
            |v: Verdict<'_>| v.free(alloc),
        );
        let Verdict::Unknown {
            failing_vc: None,
            reason: UnknownReason::IrError(crate::ir::VerifyError::StepBudgetExhausted {
                used: 0, limit: 0,
            }),
            hint: ProofHint::FuelExhausted {
                used_steps: 0, limit_steps: 0, used_conflicts: 0, limit_conflicts: 0,
                hotspot_var, ..
            },
            steps_used: 0,
        } = &*exhausted else {
            panic!("expected VC generation fuel hint, got {:?}", &*exhausted);
        };
        assert_eq!(hotspot_var.kept(), "acc");
        assert_eq!(ir.limits(), limits);

        let verdict = LinearGuard::new(
            success(verify_contract_with_budget(&mut ir, &contract, ProveBudget::DEFAULT, alloc)),
            |v: Verdict<'_>| v.free(alloc),
        );
        let Verdict::Unknown {
            failing_vc: Some(VcObligation { kind: VcKind::Postcondition, .. }),
            hint: ProofHint::MissingLoopInvariant { modified_vars, suggested_clause },
            ..
        } = &*verdict else {
            panic!("expected loop hint on exit, got {:?}", &*verdict);
        };
        assert_eq!(modified_vars.kept(), "i, acc");
        assert!(suggested_clause.kept().contains("invariant("));
        assert!(suggested_clause.kept().contains("acc"));
    });
}

#[test]
fn proof_hint_postcondition_skips_unrelated_loops_and_preserves_callees() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let other = ir.add_var("other", IntSort::Nat)?;
        let acc = ir.add_var("acc", IntSort::Nat)?;
        let x = ir.var(acc)?;
        let one = ir.const_int(1)?;
        let truth = ir.pred_true()?;
        // Keep both guards free of variables so only the postcondition can link a loop.
        let never = ir.pred_false()?;
        let set_other = ir.assign(other, one)?;
        let set_acc = ir.assign(acc, one)?;
        let unrelated = ir.while_loop(truth, never, set_other)?;
        let relevant = ir.while_loop(truth, never, set_acc)?;
        let both = ir.seq(&[unrelated, relevant])?;
        let square = ir.mul(x, x)?;
        let post = ir.ge(square, x)?;
        let helper = ir.add_func("helper", FuncArity::UNARY)?;
        let call = ir.app(helper, x)?;
        let product = ir.mul(call, call)?;
        let callee_post = ir.ge(product, call)?;

        let mut solve = |body, goal| {
            let contract = ir.make_contract("loops", truth, goal, body)?;
            let verdict = LinearGuard::new(
                verify_contract(&mut ir, &contract, alloc)?,
                |v: Verdict<'_>| v.free(alloc),
            );
            let Verdict::Unknown {
                failing_vc: Some(VcObligation { kind: VcKind::Postcondition, .. }), hint, ..
            } = &*verdict else {
                panic!("expected undecided postcondition, got {:?}", &*verdict);
            };
            Ok::<_, crate::ir::VerifyError>(*hint)
        };
        assert!(matches!(solve(unrelated, post)?, ProofHint::OpaqueOperation { .. }));
        assert!(matches!(solve(both, post)?, ProofHint::MissingLoopInvariant { modified_vars, .. }
            if modified_vars.kept() == "acc"));
        assert!(matches!(solve(relevant, callee_post)?, ProofHint::MissingCalleeContract { callee, .. }
            if callee.kept() == "helper"));
        Ok::<_, crate::ir::VerifyError>(())
    });
    assert_eq!(checked, Ok(()));
}

#[test]
fn proof_hint_missing_callee_contract_names_callee() {
    let checked = run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let x = ir.add_var("x", IntSort::Int)?;
        let x = ir.var(x)?;
        let helper = ir.add_func("helper", FuncArity::UNARY)?;
        let result = ir.app(helper, x)?;
        // True for every integer result, but outside the difference-logic fragment.
        let square = ir.mul(result, result)?;
        let goal = ir.ge(square, result)?;
        let verdict = prove_pred(&ir, goal, alloc);
        let hint = verdict.proof_hint().copied();
        verdict.free(alloc);
        Ok::<_, VerifyError>(hint)
    });
    let Some(ProofHint::MissingCalleeContract { callee, suggested_ensures }) = success(checked)
    else {
        panic!("expected callee hint, got {checked:?}");
    };
    assert_eq!(callee.kept(), "helper");
    assert!(suggested_ensures.kept().contains("ensures("));
}

#[test]
fn proof_hint_opaque_operation_for_nonlinear_math() {
    run_leak_checked(|alloc| {
        let mut ir = LinearGuard::new(VerifyIr::new(VerifyLimits::SHIPPED), |v: VerifyIr<'_>| {
            v.free(alloc);
        });
        let x = success(ir.add_var("x", IntSort::Nat));
        let x = success(ir.var(x));
        let square = success(ir.mul(x, x));
        let goal = success(ir.ge(square, x));
        let verdict = LinearGuard::new(prove_pred(&ir, goal, alloc), |v: Verdict<'_>| v.free(alloc));
        let Some(ProofHint::OpaqueOperation { op_desc, suggested_assert }) = verdict.proof_hint()
        else {
            panic!("expected nonlinear operation hint, got {:?}", &*verdict);
        };
        assert!(op_desc.kept().contains("multiplication"));
        assert!(op_desc.kept().contains("x * x"));
        assert!(suggested_assert.kept().contains("assert("));
    });
}
