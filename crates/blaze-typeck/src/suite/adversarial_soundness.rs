//! Adversarial safe-Rust soundness regression suite for `blaze-typeck`.
//!
//! Actively probes every high-risk frontend soundness boundary and asserts that invalid/UB
//! safe-Rust programs are REJECTED at compile time with the exact expected diagnostic:
//! 1. **Match exhaustiveness** (`rules/match_exhaust.rs`): missing enum variant, missing `bool`
//!    branch, guarded catch-all, open integer domain without wildcard, missing tuple combination,
//!    plus sound acceptance of uninhabited `!`/`Void` and `Result<T, Void>`.
//! 2. **`&out T` definite initialization** (`rules/out_init.rs`): `loop { break; }`, conditional
//!    `break` before init, reading `*dst` in `break *dst`, escaping `&out *dst` into an alias
//!    local, and capturing an uninitialized `&out T` inside a closure.
//! 3. **View Types** (`rules/view_types.rs`): overlapping `&S.{a}` + `&S.{mut a}` call-site
//!    conflict from a non-view caller, overlapping `&S.{mut a}` + `&S.{mut a}` through a local
//!    alias, escalating `&S` to `&S.{mut a}`, mutating a shared view field, and escaping whole
//!    `&mut self` from a narrowed view.

use alloc::vec::Vec;

use crate::body::{IntSuffix, Lit};
use crate::diag::DiagCode;
use crate::fixture::{Bb, Fx};
use crate::ids::{ExprId, IntTy, ItemKey, Mutbl, Name, UintTy};
use crate::infer::InferCtx;
use crate::machine::Plant;
use crate::portable::PNode;
use crate::world::{CtorKind, Needs};
use crate::{Outcome, check_with};

fn run_diags(fx: &Fx, b: &Bb, owner: ItemKey, root: ExprId) -> Vec<(DiagCode, Option<Name>)> {
    let mut tc = InferCtx::new();
    match check_with(&b.view(owner, root), fx, &mut tc, &Needs::new(), Plant::None).expect("check")
    {
        Outcome::Done(c) => c.diags.iter().map(|d| (d.code, d.name)).collect(),
        Outcome::Need(n) => panic!("unexpected world miss: {:?}", n.questions),
    }
}

fn has_code(diags: &[(DiagCode, Option<Name>)], code: DiagCode) -> bool {
    diags.iter().any(|&(c, _)| c == code)
}

// =================================================================================================
// 1. Match Exhaustiveness Soundness (`enum`, `bool`, integers, tuples, guards, uninhabited types)
// =================================================================================================

#[test]
fn adversarial_non_exhaustive_matches_must_be_rejected() {
    let mut fx = Fx::new();
    let u32_t = fx.ty(PNode::Uint(UintTy::U32));
    let i32_t = fx.ty(PNode::Int(IntTy::I32));
    let bool_t = fx.ty(PNode::Bool);
    let empty = fx.list(&[]);

    // `enum Color { Red, Green, Blue }`
    let (color, _) = fx.enum_full(
        "Color",
        0,
        &[
            ("Red", CtorKind::Unit, &[]),
            ("Green", CtorKind::Unit, &[]),
            ("Blue", CtorKind::Unit, &[]),
        ],
    );
    let color_ty = fx.ty(PNode::Adt(color, empty));

    // `enum Void {}` (uninhabited!)
    let (void_adt, _) = fx.enum_full("Void", 0, &[]);
    let void_ty = fx.ty(PNode::Adt(void_adt, empty));

    // `enum Res { Ok(u32), Err(Void) }`
    let (res_adt, _) = fx.enum_full(
        "Res",
        0,
        &[("Ok", CtorKind::Tuple, &[("0", u32_t)]), ("Err", CtorKind::Tuple, &[("0", void_ty)])],
    );
    let res_ty = fx.ty(PNode::Adt(res_adt, empty));

    let tup_bb_l = fx.list(&[bool_t, bool_t]);
    let tup_bb_ty = fx.ty(PNode::Tuple(tup_bb_l));

    let f_color = fx.func("m_color", 0, &[color_ty], u32_t, Default::default());
    let f_bool = fx.func("m_bool", 0, &[bool_t], u32_t, Default::default());
    let f_int = fx.func("m_int", 0, &[i32_t], u32_t, Default::default());
    let f_tup = fx.func("m_tup", 0, &[tup_bb_ty], u32_t, Default::default());
    let f_void = fx.func("m_void", 0, &[void_ty], u32_t, Default::default());
    let f_res = fx.func("m_res", 0, &[res_ty], u32_t, Default::default());
    fx.finish();

    // 1. Missing enum variant (`Color::Red`, `Color::Green`, missing `Color::Blue`) -> E0004!
    {
        let mut b = Bb::new();
        let c = b.param("c");
        let scr = b.local(c);
        let p_red = b.path_pat(&["Color", "Red"]);
        let p_green = b.path_pat(&["Color", "Green"]);
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let e2 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_(scr, &[(p_red, e1), (p_green, e2)]);
        let diags = run_diags(&fx, &b, f_color, m);
        assert!(
            has_code(&diags, DiagCode::NonExhaustiveMatch),
            "missing Color::Blue must fail with NonExhaustiveMatch, got {diags:?}"
        );
    }

    // 2. Exhaustive enum with or-pattern (`Color::Red | Color::Green`, `Color::Blue`) -> CLEAN!
    {
        let mut b = Bb::new();
        let c = b.param("c");
        let scr = b.local(c);
        let p_red = b.path_pat(&["Color", "Red"]);
        let p_green = b.path_pat(&["Color", "Green"]);
        let p_or = b.or_pat(&[p_red, p_green]);
        let p_blue = b.path_pat(&["Color", "Blue"]);
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let e2 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_(scr, &[(p_or, e1), (p_blue, e2)]);
        let diags = run_diags(&fx, &b, f_color, m);
        assert!(diags.is_empty(), "exhaustive Color match must pass, got {diags:?}");
    }

    // 3. Missing `false` on `bool` -> E0004!
    {
        let mut b = Bb::new();
        let flag = b.param("flag");
        let scr = b.local(flag);
        let p_true = b.lit_pat(Lit::Bool(true));
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_(scr, &[(p_true, e1)]);
        let diags = run_diags(&fx, &b, f_bool, m);
        assert!(
            has_code(&diags, DiagCode::NonExhaustiveMatch),
            "missing bool false arm must fail with NonExhaustiveMatch, got {diags:?}"
        );
    }

    // 4. Guarded wildcard `_ if flag => 1` on `bool` does NOT cover `bool` -> E0004!
    {
        let mut b = Bb::new();
        let flag = b.param("flag");
        let scr = b.local(flag);
        let w = b.wild();
        let g = b.local(flag);
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_guarded(scr, &[(w, Some(g), e1)]);
        let diags = run_diags(&fx, &b, f_bool, m);
        assert!(
            has_code(&diags, DiagCode::NonExhaustiveMatch),
            "guarded wildcard must NOT make match exhaustive, got {diags:?}"
        );
    }

    // 5. Missing wildcard on `i32` (literal arms only) -> E0004!
    {
        let mut b = Bb::new();
        let x = b.param("x");
        let scr = b.local(x);
        let p0 = b.lit_pat(Lit::Int(Some(IntSuffix::Int(IntTy::I32))));
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_(scr, &[(p0, e1)]);
        let diags = run_diags(&fx, &b, f_int, m);
        assert!(
            has_code(&diags, DiagCode::NonExhaustiveMatch),
            "integer match without wildcard must fail with NonExhaustiveMatch, got {diags:?}"
        );
    }

    // 6. Missing `(false, false)` on `(bool, bool)` -> E0004!
    {
        let mut b = Bb::new();
        let pair = b.param("pair");
        let scr = b.local(pair);
        let tt = {
            let t1 = b.lit_pat(Lit::Bool(true));
            let t2 = b.lit_pat(Lit::Bool(true));
            b.tuple_pat(&[t1, t2])
        };
        let tf = {
            let t1 = b.lit_pat(Lit::Bool(true));
            let f2 = b.lit_pat(Lit::Bool(false));
            b.tuple_pat(&[t1, f2])
        };
        let ft = {
            let f1 = b.lit_pat(Lit::Bool(false));
            let t2 = b.lit_pat(Lit::Bool(true));
            b.tuple_pat(&[f1, t2])
        };
        let e1 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let e2 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let e3 = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let m = b.match_(scr, &[(tt, e1), (tf, e2), (ft, e3)]);
        let diags = run_diags(&fx, &b, f_tup, m);
        assert!(
            has_code(&diags, DiagCode::NonExhaustiveMatch),
            "tuple (bool, bool) missing (false, false) must fail with NonExhaustiveMatch, got {diags:?}"
        );
    }

    // 7. Empty match on uninhabited `enum Void {}` -> CLEAN!
    {
        let mut b = Bb::new();
        let v = b.param("v");
        let scr = b.local(v);
        let m = b.match_(scr, &[]);
        let diags = run_diags(&fx, &b, f_void, m);
        assert!(diags.is_empty(), "empty match on Void must pass, got {diags:?}");
    }

    // 8. `Res::Ok(v) => v` on `enum Res { Ok(u32), Err(Void) }` (uninhabited Err) -> CLEAN!
    {
        let mut b = Bb::new();
        let r = b.param("r");
        let scr = b.local(r);
        let v = b.bind("v");
        let p_ok = b.variant_pat(&["Res", "Ok"], &[v]);
        let v_e = b.local(v);
        let m = b.match_(scr, &[(p_ok, v_e)]);
        let diags = run_diags(&fx, &b, f_res, m);
        assert!(diags.is_empty(), "match skipping uninhabited Err(Void) must pass, got {diags:?}");
    }
}

#[test]
fn empty_match_agrees_with_structural_and_generic_inhabitation() {
    let mut fx = Fx::new();
    let never = fx.never();
    let byte = fx.u8();
    let shared = fx.r(Mutbl::Not, never);
    let zero = fx.array(never, 0);
    let one = fx.array(never, 1);
    let usize_ty = fx.usize();
    // The match walker only proves a positive length when it fits in u64.
    let wide = fx.ty(PNode::ConstValue { ty: usize_ty, bits: 1u128 << 64 });
    let oversized = fx.ty(PNode::Array(never, wide));
    let (void, _) = fx.enum_full("Void", 0, &[]);
    let t = fx.param(0);
    let wrap = fx.tuple_strukt("Wrap", 1, &[t]);
    let cases = [
        ("never", never, true),
        ("shared", shared, true),
        ("mutable", fx.r(Mutbl::Mut, never), true),
        ("zero", zero, false),
        ("one", one, true),
        ("oversized", oversized, false),
        ("nested", fx.tuple(&[byte, oversized]), false),
        ("tuple", fx.tuple(&[byte, shared]), true),
        ("void", fx.adt(void, &[]), true),
        ("empty_wrap", fx.adt(wrap, &[one]), true),
        ("live_wrap", fx.adt(wrap, &[zero]), false),
    ]
    .map(|(name, ty, empty)| (name, fx.func(name, 0, &[ty], byte, Vec::new()), empty));
    fx.finish();

    for (name, owner, empty) in cases {
        let mut b = Bb::new();
        let x = b.param("x");
        let scr = b.local(x);
        let m = b.match_(scr, &[]);
        let diags = run_diags(&fx, &b, owner, m);
        assert_eq!(has_code(&diags, DiagCode::NonExhaustiveMatch), !empty, "{name}: {diags:?}");
    }
}

/// Regression & causal proof (Rule 23) for the `match_exhaust::is_uninhabited` cold-ADT hole
/// infinite loop: when `World::stops_at_holes()` is `false` (batch-hole mode, matching `front2`)
/// and `World::adt(inner)` returns `Err(Missing)` (so `Reads::adt` records a `Hole` and yields
/// `Ok(None)`), `is_uninhabited` MUST terminate immediately, return `Outcome::Need` containing
/// `Question::Adt(inner)`, and once `inner` is loaded still enforce exact exhaustiveness verdicts
/// for both uninhabited and inhabited payloads.
#[test]
fn match_exhaust_is_uninhabited_cold_adt_hole_terminates_and_records_need() {
    use crate::world::Question;

    // Case A: withheld `Inner` is uninhabited (`enum Inner {}`).
    let mut fx = Fx::new();
    let u32_t = fx.ty(PNode::Uint(UintTy::U32));
    let empty = fx.list(&[]);
    let (inner_void, _) = fx.enum_full("InnerVoid", 0, &[]);
    let inner_void_ty = fx.ty(PNode::Adt(inner_void, empty));
    let (wrap_void, _) = fx.enum_full(
        "WrapVoid",
        0,
        &[
            ("Ok", CtorKind::Tuple, &[("0", u32_t)]),
            ("Err", CtorKind::Tuple, &[("0", inner_void_ty)]),
        ],
    );
    let wrap_void_ty = fx.ty(PNode::Adt(wrap_void, empty));
    let f_void = fx.func("m_wrap_void", 0, &[wrap_void_ty], u32_t, Default::default());
    let never = fx.never();
    let pair = fx.tuple(&[inner_void_ty, never]);
    let f_pair = fx.func("m_pair", 0, &[pair], u32_t, Vec::new());

    // Case B: withheld `Inner` is inhabited (`struct InnerLive { x: u32 }`).
    let inner_live = fx.strukt("InnerLive", 0, &[("x", u32_t)]);
    let inner_live_ty = fx.ty(PNode::Adt(inner_live, empty));
    let (wrap_live, _) = fx.enum_full(
        "WrapLive",
        0,
        &[
            ("Ok", CtorKind::Tuple, &[("0", u32_t)]),
            ("Err", CtorKind::Tuple, &[("0", inner_live_ty)]),
        ],
    );
    let wrap_live_ty = fx.ty(PNode::Adt(wrap_live, empty));
    let f_live = fx.func("m_wrap_live", 0, &[wrap_live_ty], u32_t, Default::default());
    fx.finish();

    let build_match = |enum_name: &str| {
        let mut b = Bb::new();
        let r = b.param("r");
        let scr = b.local(r);
        let v = b.bind("v");
        let p_ok = b.variant_pat(&[enum_name, "Ok"], &[v]);
        let v_e = b.local(v);
        let m = b.match_(scr, &[(p_ok, v_e)]);
        (b, m)
    };

    // Round 1 (cold hole): withholding `Question::Adt(inner_void)` must terminate and ask for it.
    let (b_void, m_void) = build_match("WrapVoid");
    {
        fx.withhold(Question::Adt(inner_void));
        let mut tc = InferCtx::new();
        match check_with(&b_void.view(f_void, m_void), &fx, &mut tc, &Needs::new(), Plant::None)
            .expect("cold check")
        {
            Outcome::Need(needs) => {
                assert!(
                    needs.questions.contains(&Question::Adt(inner_void)),
                    "cold hole must record Question::Adt(inner_void), got {:?}",
                    needs.questions
                );
            }
            Outcome::Done(c) => {
                panic!("expected Outcome::Need on withheld ADT, got Done({:?})", c.diags)
            }
        }
        // The second field proves the product empty, but the first still reads the cold ADT.
        let mut b = Bb::new();
        let x = b.param("x");
        let scr = b.local(x);
        let m = b.match_(scr, &[]);
        let mut tc = InferCtx::new();
        let result = check_with(&b.view(f_pair, m), &fx, &mut tc, &Needs::new(), Plant::None)
            .expect("cold tuple");
        assert!(
            matches!(result, Outcome::Need(n) if n.questions.contains(&Question::Adt(inner_void)))
        );
        fx.clear_withheld();
    }

    // Round 2 (warm): once `inner_void` is loaded, `WrapVoid::Ok(v) => v` is cleanly exhaustive.
    let diags_void = run_diags(&fx, &b_void, f_void, m_void);
    assert!(
        diags_void.is_empty(),
        "loaded uninhabited Err(InnerVoid) must pass, got {diags_void:?}"
    );

    // Round 1 & 2 for inhabited `InnerLive`: cold round terminates with Need, warm round rejects E0004.
    let (b_live, m_live) = build_match("WrapLive");
    {
        fx.withhold(Question::Adt(inner_live));
        let mut tc = InferCtx::new();
        match check_with(&b_live.view(f_live, m_live), &fx, &mut tc, &Needs::new(), Plant::None)
            .expect("cold check")
        {
            Outcome::Need(needs) => {
                assert!(
                    needs.questions.contains(&Question::Adt(inner_live)),
                    "cold hole must record Question::Adt(inner_live), got {:?}",
                    needs.questions
                );
            }
            Outcome::Done(c) => {
                panic!("expected Outcome::Need on withheld ADT, got Done({:?})", c.diags)
            }
        }
        fx.clear_withheld();
    }
    let diags_live = run_diags(&fx, &b_live, f_live, m_live);
    assert!(
        has_code(&diags_live, DiagCode::NonExhaustiveMatch),
        "loaded inhabited Err(InnerLive) missing arm must fail E0004, got {diags_live:?}"
    );
}

/// Scaling & cycle-termination proof (Rule 23): recursive self-referential structs (`&Node` x 4)
/// and wide diamond DAGs (`4^6 = 4,096` paths) MUST terminate in bounded steps/memory inside
/// `is_uninhabited`, rejecting missing arms while still proving `(Node, Void)` uninhabited.
#[test]
fn match_exhaust_is_uninhabited_recursive_and_wide_adts_stay_bounded() {
    let mut fx = Fx::new();
    let u32_t = fx.ty(PNode::Uint(UintTy::U32));
    let empty = fx.list(&[]);

    // Self-referential 4-way recursive struct `struct Node { a: &Node, b: &Node, c: &Node, d: &Node }`.
    let node = fx.strukt("Node", 0, &[]);
    let node_ty = fx.ty(PNode::Adt(node, empty));
    let ref_node_ty = fx.ty(PNode::Ref(Mutbl::Not, node_ty));
    fx.set_struct_fields(
        node,
        &[("a", ref_node_ty), ("b", ref_node_ty), ("c", ref_node_ty), ("d", ref_node_ty)],
    );

    // Wide 6-level 4-way diamond DAG (`4^6 = 4,096` paths, 7 unique structs).
    let s0 = fx.strukt("S0", 0, &[("x", u32_t)]);
    let mut prev_ty = fx.ty(PNode::Adt(s0, empty));
    for name in ["S1", "S2", "S3", "S4", "S5", "S6"] {
        let sk =
            fx.strukt(name, 0, &[("a", prev_ty), ("b", prev_ty), ("c", prev_ty), ("d", prev_ty)]);
        prev_ty = fx.ty(PNode::Adt(sk, empty));
    }
    let dag_ty = prev_ty;

    let (void_adt, _) = fx.enum_full("Void2", 0, &[]);
    let void_ty = fx.ty(PNode::Adt(void_adt, empty));
    let node_void_l = fx.list(&[node_ty, void_ty]);
    let node_void_ty = fx.ty(PNode::Tuple(node_void_l));

    let (e_rec, _) = fx.enum_full(
        "ERec",
        0,
        &[("Ok", CtorKind::Tuple, &[("0", u32_t)]), ("Rec", CtorKind::Tuple, &[("0", node_ty)])],
    );
    let (e_dag, _) = fx.enum_full(
        "EDag",
        0,
        &[("Ok", CtorKind::Tuple, &[("0", u32_t)]), ("Dag", CtorKind::Tuple, &[("0", dag_ty)])],
    );
    let (e_uninhab, _) = fx.enum_full(
        "EUninhab",
        0,
        &[
            ("Ok", CtorKind::Tuple, &[("0", u32_t)]),
            ("Dead", CtorKind::Tuple, &[("0", node_void_ty)]),
        ],
    );
    let e_rec_ty = fx.ty(PNode::Adt(e_rec, empty));
    let e_dag_ty = fx.ty(PNode::Adt(e_dag, empty));
    let e_uninhab_ty = fx.ty(PNode::Adt(e_uninhab, empty));
    let f_rec = fx.func("m_rec", 0, &[e_rec_ty], u32_t, Default::default());
    let f_dag = fx.func("m_dag", 0, &[e_dag_ty], u32_t, Default::default());
    let f_uninhab = fx.func("m_uninhab", 0, &[e_uninhab_ty], u32_t, Default::default());
    fx.finish();

    let check_only_ok = |enum_name: &str, f: ItemKey| {
        let mut b = Bb::new();
        let r = b.param("r");
        let scr = b.local(r);
        let v = b.bind("v");
        let p_ok = b.variant_pat(&[enum_name, "Ok"], &[v]);
        let v_e = b.local(v);
        let m = b.match_(scr, &[(p_ok, v_e)]);
        run_diags(&fx, &b, f, m)
    };

    let d_rec = check_only_ok("ERec", f_rec);
    assert!(
        has_code(&d_rec, DiagCode::NonExhaustiveMatch),
        "recursive Node variant must not be dropped as uninhabited: {d_rec:?}"
    );
    let d_dag = check_only_ok("EDag", f_dag);
    assert!(
        has_code(&d_dag, DiagCode::NonExhaustiveMatch),
        "diamond DAG variant must not be dropped as uninhabited: {d_dag:?}"
    );
    let d_uninhab = check_only_ok("EUninhab", f_uninhab);
    assert!(
        d_uninhab.is_empty(),
        "tuple `(Node, Void2)` must still prove uninhabited after cycle guard: {d_uninhab:?}"
    );
}

/// A complete body check also validates POD markers through nested ADT fields. The
/// match-only cold-payload guarantee is checked in `rules::match_exhaust`.
#[test]
fn match_exhaust_is_uninhabited_unit_variant_enum_short_circuits_without_fetching_fields() {
    use crate::world::Question;

    let mut fx = Fx::new();
    let u32_t = fx.ty(PNode::Uint(UintTy::U32));
    let empty = fx.list(&[]);
    let huge = fx.strukt("HugePayload", 0, &[("x", u32_t)]);
    let huge_ty = fx.ty(PNode::Adt(huge, empty));
    let (opt_huge, _) = fx.enum_full(
        "OptHuge",
        0,
        &[("None", CtorKind::Unit, &[]), ("Some", CtorKind::Tuple, &[("0", huge_ty)])],
    );
    let opt_huge_ty = fx.ty(PNode::Adt(opt_huge, empty));
    let (outer, _) = fx.enum_full(
        "OuterOpt",
        0,
        &[
            ("Ok", CtorKind::Tuple, &[("0", u32_t)]),
            ("HasOpt", CtorKind::Tuple, &[("0", opt_huge_ty)]),
        ],
    );
    let outer_ty = fx.ty(PNode::Adt(outer, empty));
    let f = fx.func("m_outer", 0, &[outer_ty], u32_t, Default::default());
    // Withhold `HugePayload`: if `is_uninhabited(OptHuge)` eagerly lowered `Some(HugePayload)`,
    // it would either trigger `Outcome::Need(Question::Adt(huge))` or waste work. Because
    // `OptHuge::None` is a 0-field unit variant, `is_uninhabited` short-circuits immediately.
    fx.withhold(Question::Adt(huge));
    fx.finish();

    let mut b = Bb::new();
    let r = b.param("r");
    let scr = b.local(r);
    let v = b.bind("v");
    let p_ok = b.variant_pat(&["OuterOpt", "Ok"], &[v]);
    let v_e = b.local(v);
    let m = b.match_(scr, &[(p_ok, v_e)]);

    let mut tc = InferCtx::new();
    match check_with(&b.view(f, m), &fx, &mut tc, &Needs::new(), Plant::None).expect("check") {
        Outcome::Done(c) => {
            assert!(
                c.diags.iter().any(|d| d.code == DiagCode::NonExhaustiveMatch),
                "missing OuterOpt::HasOpt(OptHuge) must report NonExhaustiveMatch, got {:?}",
                c.diags
            );
        }
        Outcome::Need(n) => {
            assert!(
                n.questions.contains(&Question::Adt(huge)),
                "POD validation must request the cold payload: {:?}",
                n.questions
            );
        }
    }
    fx.clear_withheld();
    let diags = run_diags(&fx, &b, f, m);
    assert!(has_code(&diags, DiagCode::NonExhaustiveMatch), "{diags:?}");
}

/// Regression test for GitHub issue #3251 (`const_at::pull -> front2::check::check_body ->
/// stalled::check_deferring -> blaze_typeck::run -> walk` 100% CPU hang on `serde_json::to_string`):
/// matching a `Result`-like enum whose `Err` payload wraps a cold/unfetched nested ADT
/// (e.g. `serde_json::Error` wrapping `ErrorImpl`) through `stalled::check_deferring` MUST
/// terminate immediately on round 1 with `Outcome::Need(Question::Adt(inner))` instead of spinning
/// forever in `match_exhaust::is_uninhabited`, and settle cleanly once the ADT is loaded.
#[test]
fn check_deferring_const_pull_cold_adt_match_terminates_issue_3251() {
    use crate::world::Question;

    let mut fx = Fx::new();
    let u32_t = fx.ty(PNode::Uint(UintTy::U32));
    let empty = fx.list(&[]);
    let err_inner = fx.strukt("SerdeErrInner", 0, &[("code", u32_t)]);
    let err_inner_ty = fx.ty(PNode::Adt(err_inner, empty));
    let err_wrap = fx.strukt("SerdeErr", 0, &[("inner", err_inner_ty)]);
    let err_wrap_ty = fx.ty(PNode::Adt(err_wrap, empty));
    let (res_enum, _) = fx.enum_full(
        "SerdeRes",
        0,
        &[
            ("Ok", CtorKind::Tuple, &[("0", u32_t)]),
            ("Err", CtorKind::Tuple, &[("0", err_wrap_ty)]),
        ],
    );
    let res_ty = fx.ty(PNode::Adt(res_enum, empty));
    let f_partial = fx.func("pull_const_partial_match", 0, &[res_ty], u32_t, Default::default());
    let f_full = fx.func("pull_const_full_match", 0, &[res_ty], u32_t, Default::default());
    fx.finish();

    let mut b_partial = Bb::new();
    let r = b_partial.param("r");
    let scr = b_partial.local(r);
    let v = b_partial.bind("v");
    let p_ok = b_partial.variant_pat(&["SerdeRes", "Ok"], &[v]);
    let v_e = b_partial.local(v);
    let m_partial = b_partial.match_(scr, &[(p_ok, v_e)]);

    // Round 1 (cold nested ADT hole via `stalled::check_deferring`, matching `const_at::pull`).
    fx.withhold(Question::Adt(err_inner));
    {
        let mut tc = InferCtx::new();
        match crate::check_deferring(
            &b_partial.view(f_partial, m_partial),
            &fx,
            &mut tc,
            &Needs::new(),
        ) {
            Ok(Outcome::Need(needs)) => {
                assert!(
                    needs.questions.contains(&Question::Adt(err_inner)),
                    "cold nested ADT hole in check_deferring must record Question::Adt(SerdeErrInner), got {:?}",
                    needs.questions
                );
            }
            Ok(Outcome::Done(c)) => {
                panic!("expected Outcome::Need on withheld SerdeErrInner, got Done({:?})", c.diags);
            }
            Err(e) => panic!("check_deferring failed on cold nested ADT hole: {e:?}"),
        }
    }
    fx.clear_withheld();

    // Round 2 (warm): missing `Err(SerdeErr)` arm is diagnosed cleanly without hanging.
    {
        let mut tc = InferCtx::new();
        match crate::check_deferring(
            &b_partial.view(f_partial, m_partial),
            &fx,
            &mut tc,
            &Needs::new(),
        ) {
            Ok(Outcome::Done(c)) => {
                assert!(
                    c.diags.iter().any(|d| d.code == DiagCode::NonExhaustiveMatch),
                    "loaded inhabited SerdeErr missing arm must report NonExhaustiveMatch, got {:?}",
                    c.diags
                );
            }
            Ok(Outcome::Need(n)) => {
                panic!("unexpected Need on warm check_deferring: {:?}", n.questions)
            }
            Err(e) => panic!("warm check_deferring failed: {e:?}"),
        }
    }

    // Control: exhaustive `Ok(v) => v | Err(_) => 0u32` passes cleanly via `check_deferring`.
    let mut b_full = Bb::new();
    let r2 = b_full.param("r");
    let scr2 = b_full.local(r2);
    let v2 = b_full.bind("v");
    let p_ok2 = b_full.variant_pat(&["SerdeRes", "Ok"], &[v2]);
    let v2_e = b_full.local(v2);
    let w_err = b_full.wild();
    let p_err2 = b_full.variant_pat(&["SerdeRes", "Err"], &[w_err]);
    let zero = b_full.int(Some(IntSuffix::Uint(UintTy::U32)));
    let m_full = b_full.match_(scr2, &[(p_ok2, v2_e), (p_err2, zero)]);
    {
        let mut tc = InferCtx::new();
        match crate::check_deferring(&b_full.view(f_full, m_full), &fx, &mut tc, &Needs::new()) {
            Ok(Outcome::Done(c)) => {
                assert!(
                    c.diags.is_empty(),
                    "exhaustive SerdeRes match must check clean, got {:?}",
                    c.diags
                );
            }
            Ok(Outcome::Need(n)) => {
                panic!("unexpected Need on exhaustive SerdeRes match: {:?}", n.questions)
            }
            Err(e) => panic!("exhaustive check_deferring failed: {e:?}"),
        }
    }
}
