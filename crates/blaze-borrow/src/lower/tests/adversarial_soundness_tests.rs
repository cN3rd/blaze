//! Adversarial safe-Rust soundness regression suite for `blaze-borrow's lowering` + `blaze-flow`:
//!
//! 1. **Variance & Interior Mutability:**
//!    - Covariant `&mut T` misuse (`&mut &'b T` -> `&mut &'a T` with `'b: 'a` rejected!).
//!    - Covariant `UnsafeCell<T>` / `Cell<T>` misuse (`&Cell<&'b T>` -> `&Cell<&'a T>` rejected!).
//!    - Contravariant `fn(&'a T)` misuse (`fn(&'b T)` -> `fn(&'a T)` rejected; `fn(&'a T)` -> `fn(&'b T)` accepted!).
//!    - `&out &'a T` variance & slot count (`PNode::OutRef` counts both outer & inner slots, rejects covariant inner lifetime!).
//! 2. **Borrowck / Polonius corner cases & uninitialized local across branch merge:**
//!    - Two-phase borrow aliasing conflict (mutating receiver while two-phase borrow is reserved).
//!    - Reborrow outliving parent borrow (`&'a mut &'b mut S` reborrowed as `&'a mut S`).
//!    - Partial move + use-after-move of whole struct.
//!    - Mutable borrow through `DerefMut` while shared ref active.
//!    - Closure capturing `&mut` while outer uses field.
//!    - Reading uninitialized local across branch merge (`let x: S; if cond { x = make(); } use(x)`).
//! 3. **`` soundness:**
//!    - Dropping `` on early `break` -> `LinearKind::Dropped`.
//!    - Overwriting live `` local without `DropWith` -> `LinearKind::Overwritten`.
//!    - Passing `` to unmarked generic sink `fn sink<T>(x: T)` -> `LinearKind::GenericSink`.
//!    - Passing `` to `mem::forget` -> `LinearKind::Forgotten`.
//!    - Capturing `` by value in an `Fn` / `FnMut` closure -> `LinearKind::HeldByFnClosure`.

use std::string::String;
use std::vec;

use blaze_typeck::fixture::{Bb, Fx};
use blaze_typeck::{
    ExprId, FnPtrHeader, IntSuffix, ItemKey, LangItem, List, Mutbl, Name, PNode, PTy, UintTy,
};

use super::region_fixture::{Decls, FnHead, P0, P1, checked, findings};
use crate::lower::{AdtFacts, CalleeFacts, Facts, Plant, Region, Variance};

#[derive(Default)]
pub(super) struct AdvFacts {
    copy_adts: vec::Vec<ItemKey>,
    drop_adts: [Option<ItemKey>; 2],
    cell_adt: Option<ItemKey>,
    covariant_adt: Option<ItemKey>,
    pub(super) s_adt: Option<ItemKey>,
    pub(super) pair_adt: Option<ItemKey>,
    solve_result: Option<ItemKey>,
    error_slot: Option<ItemKey>,
    deref_mut_adt: Option<ItemKey>,
}

impl crate::lower::LowerFacts for AdvFacts {}

#[test]
fn callable_coercion_keeps_capture_loans_and_exclusive_ownership()
-> Result<(), crate::lower::Refusal> {
    let mut fx = Fx::new();
    let key = fx.strukt("Token", 0, &[]);
    let token = fx.adt(key, &[]);
    let unit = fx.unit();
    let owner = fx.func("owner", 0, &[token, token], unit, Default::default());
    fx.finish();
    let mut decls = Decls::new();
    decls.func(
        owner,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[token, token],
            output: unit,
            slots: &[],
        },
    );

    // let c = || { &mut x; }; x = y; c; c;
    // The signature has no regions. Only the environment can keep x borrowed.
    for (mode, owned) in [
        (None, false),
        (Some(Mutbl::Not), false),
        (Some(Mutbl::Mut), false),
        (Some(Mutbl::Not), true),
    ] {
        let mut b = Bb::new();
        let x = b.param_mut("x");
        let y = b.param("y");
        let body = if let Some(m) = mode {
            let place = b.local(x);
            let borrow = b.borrow(m, place);
            let stmt = b.semi(borrow);
            b.block(&[stmt], None)
        } else {
            b.tuple(&[])
        };
        let closure = if owned { b.move_closure(&[], body) } else { b.closure(&[], body) };
        let c = b.bind("c");
        let init = b.let_(c, None, closure);
        let lhs = b.local(x);
        let rhs = b.local(y);
        let write = b.assign_expr(lhs, rhs);
        let set = b.semi(write);
        let first = b.local(c);
        let read = b.semi(first);
        let second = b.local(c);
        let reuse = b.semi(second);
        let root = b.block(&[init, set, read, reuse], None);
        let view = b.view(owner, root);
        let mut ck = checked(&fx, &view);
        // Fx's callable contracts are typeck-private. Supply the committed
        // adjustment and its result types, retaining typeck's real captures.
        let ptr = crate::must_some(ck.closures.column::<2>().first().copied(), "closure signature");
        assert!(ck.adjusts.is_empty());
        ck.adjusts.push((closure, blaze_typeck::AdjustKind::ClosureFnPointer, ptr));
        *crate::must_some(ck.pat_ty.get_mut(c.ix()), "pattern") = ptr;
        *crate::must_some(ck.local_ty.get_mut(c.ix()), "binding") = ptr;
        for expr in [first, second] {
            *crate::must_some(ck.expr_ty.get_mut(expr.ix()), "read") = ptr;
        }
        let run = super::region_fixture::lower(
            &fx,
            &view,
            &mut ck,
            &AdvFacts::default(),
            &decls,
            Plant::None,
        )?;
        assert_eq!(
            run.lines.iter().any(|s| s.starts_with("borrow Invalidated")),
            mode.is_some() && !owned,
            "{:?}",
            run.lines
        );
        assert_eq!(
            run.lines.iter().any(|s| s.contains("UseOfMoved")),
            owned || mode == Some(Mutbl::Mut),
            "{:?}",
            run.lines
        );
        assert!(mode.is_some() || run.lines.is_empty(), "{:?}", run.lines);
    }
    Ok(())
}

impl Facts for AdvFacts {
    fn regions(&self) -> &dyn crate::lower::RegionFacts {
        &crate::lower::NoRegions
    }
    fn region_tys(&self) -> Option<blaze_typeck::PTys<'_>> {
        None
    }
    fn implied_bounds(&self) -> Option<(&[(u32, Region)], &[(Region, Region)])> {
        None
    }
    fn constant_initializer(&self) -> bool {
        false
    }
    fn fn_binders(&self) -> bool {
        true
    }
    fn closure_bodies_checked(&self) -> bool {
        true
    }
    fn closure_requirements(&self, _: ExprId) -> &[crate::lower::Requirement] {
        &[]
    }
    fn async_bodies_checked(&self) -> bool {
        false
    }
    fn is_future(&self, _: PTy) -> Option<bool> {
        None
    }
    fn shape(&self, _: ItemKey) -> Option<crate::lower::Shape<'_>> {
        None
    }
    fn object_trait_lifetimes(&self, _: ItemKey) -> Option<bool> {
        Some(false)
    }
    fn call_bounds(&self, _: ItemKey) -> Option<crate::lower::CallBounds<'_>> {
        None
    }
    fn trait_lifetimes(&self, _: ItemKey) -> Option<u32> {
        Some(0)
    }
    fn alias_lifetimes(&self, _: ItemKey, _: Name) -> Option<u32> {
        Some(0)
    }
    fn ties(&self, _: ItemKey) -> Option<crate::lower::Ties<'_>> {
        None
    }
    fn field_param(&self, _: ItemKey, _: u32, _: u32) -> Option<u32> {
        None
    }
    fn field_lead(&self, _: ItemKey, _: u32, _: u32) -> Option<crate::lower::FieldLead> {
        None
    }
    fn field_regions(&self, _: ItemKey, _: u32, _: u32) -> Option<&[crate::lower::FieldRegion]> {
        None
    }
    fn copy_args(&self, _: ItemKey) -> Option<&[bool]> {
        None
    }
    fn adt(&self, k: ItemKey) -> Option<AdtFacts> {
        let is_copy = self.copy_adts.contains(&k);
        Some(AdtFacts {
            copy: is_copy,
            drop_impl: self.drop_adts.contains(&Some(k)),
            needs_drop: self.drop_adts.contains(&Some(k)),
            lifetimes: 0,
            union: false,
            is_enum: self.solve_result == Some(k) || self.error_slot == Some(k),
            is_box: false,
        })
    }
    fn drop_args(&self, k: ItemKey) -> Option<&[bool]> {
        if self.cell_adt == Some(k) { Some(&[false]) } else { Some(&[]) }
    }
    fn inst_needs_drop(&self, _: PTy) -> Option<bool> {
        Some(false)
    }
    fn drop_strict(&self, k: ItemKey) -> Option<&[bool]> {
        if self.cell_adt == Some(k) && self.drop_adts.contains(&Some(k)) {
            Some(&[true])
        } else if self.cell_adt == Some(k) {
            Some(&[false])
        } else {
            Some(&[])
        }
    }
    fn drop_lifetimes(&self, _: ItemKey) -> Option<&[bool]> {
        Some(&[])
    }
    fn callee(&self, _: ItemKey) -> Option<CalleeFacts> {
        Some(CalleeFacts { writes_lifetimes: false, self_ref: false, c_variadic: false })
    }
    fn adt_variances(&self, k: ItemKey) -> Option<&[Variance]> {
        if self.cell_adt == Some(k) {
            Some(&[Variance::In])
        } else if self.covariant_adt == Some(k) {
            Some(&[Variance::Co])
        } else {
            Some(&[])
        }
    }
    fn field(&self, k: ItemKey, v: u32, name: Name) -> Option<u32> {
        if self.error_slot == Some(k) {
            return (v == 1 && name == Name::of_index(0)).then_some(0);
        }
        if self.cell_adt == Some(k)
            && self.drop_adts.contains(&Some(k))
            && name == Name::of_index(0)
        {
            return Some(0);
        }
        if self.solve_result == Some(k) {
            if v == 0 && name == Name::of("order") {
                return Some(0);
            }
            return (v < 2 && name == Name::of("steps")).then_some(u32::from(v == 0));
        }
        if self.pair_adt == Some(k) || self.s_adt == Some(k) {
            if name == Name::of("a") {
                return Some(0);
            }
            if name == Name::of("b") {
                return Some(1);
            }
        }
        let _ = self.deref_mut_adt;
        None
    }
    fn field_count(&self, k: ItemKey, v: u32) -> Option<u32> {
        if self.error_slot == Some(k) {
            return (v < 2).then_some(v);
        }
        if self.cell_adt == Some(k) && self.drop_adts.contains(&Some(k)) {
            return Some(1);
        }
        if self.solve_result == Some(k) {
            return [2, 1].get(crate::index32(v)).copied();
        }
        if self.pair_adt == Some(k) || self.s_adt == Some(k) { Some(2) } else { Some(0) }
    }
    fn param_copy(&self, _: u32) -> bool {
        false
    }
}

fn has_unproven_outlives(lines: &[String]) -> bool {
    lines.iter().any(|l| l.contains("UnprovenOutlives"))
}

// =================================================================================================
// 1. Variance & Interior Mutability (`&mut T`, `UnsafeCell`/`Cell`, `fn(&'a T)`, `&out &'a T`)
// =================================================================================================

#[test]
fn shared_container_view_shortens_elements_only_in_covariant_storage() {
    let mut fx = Fx::new();
    let t = fx.param(0);
    let storage = fx.strukt("Storage", 1, &[("element", t)]);
    let u = fx.u32();
    let element = fx.r(Mutbl::Not, u);
    let container = fx.adt(storage, &[element]);
    let view = fx.r(Mutbl::Not, container);
    let shorten = fx.func("shorten", 0, &[view], view, vec::Vec::new());
    let extend = fx.func("extend", 0, &[view], view, vec::Vec::new());
    fx.finish();

    let mut decls = Decls::new();
    decls.adt(storage, 0);
    for (owner, slots) in [(shorten, [P0, P1, P0, P0]), (extend, [P0, P0, P0, P1])] {
        decls.func(
            owner,
            FnHead {
                lifetimes: 2,
                late: &[],
                outlives: &[(P1, P0)],
                inputs: &[view],
                output: view,
                slots: &slots,
            },
        );
    }
    let mut b = Bb::new();
    let x = b.param("x");
    let value = b.local(x);
    let root = b.block(&[], Some(value));
    let check = |owner, facts: &AdvFacts| {
        crate::must_ok(
            findings(&fx, &b, owner, root, facts, &decls, Plant::None),
            "storage view lowered",
        )
    };
    let owned = AdvFacts { covariant_adt: Some(storage), ..Default::default() };
    let cell = AdvFacts { cell_adt: Some(storage), ..Default::default() };
    assert!(check(shorten, &owned).is_empty());
    assert!(has_unproven_outlives(&check(extend, &owned)));
    assert!(has_unproven_outlives(&check(shorten, &cell)));
    // An unknown variance makes the relation coarse. A finding then refuses
    // the body instead of reporting a definitive lifetime error.
    let refusal = crate::must_err(
        findings(&fx, &b, shorten, root, &AdvFacts::default(), &decls, Plant::None),
        "missing storage variance cannot prove shortening",
    );
    assert!(matches!(refusal.form, crate::lower::Form::Unified {
        why: crate::lower::Unified::VarianceUnknown { adt }
    } if adt == storage));
}

#[test]
fn adversarial_variance_mut_ref_cell_fn_ptr_and_out_ref() {
    let mut fx = Fx::new();
    let unit = fx.unit();
    let s_k = fx.strukt("S", 0, &[]);
    let s_ty = fx.adt(s_k, &[]);
    let p0 = fx.param(0);
    // `struct Cell<T> { value: T }` (invariant in T, modeling `UnsafeCell<T>`).
    let cell_k = fx.strukt("Cell", 1, &[("value", p0)]);

    let ref_s = fx.r(Mutbl::Not, s_ty);
    let mut_ref_s = fx.r(Mutbl::Mut, ref_s);
    let cell_ref_s = fx.adt(cell_k, &[ref_s]);
    let ref_cell_ref_s = fx.r(Mutbl::Not, cell_ref_s);
    let fp_list = fx.list(&[ref_s, unit]);
    let fn_ptr_ref_s = fx.ty(PNode::FnPtr(fp_list, FnPtrHeader::RUST));
    let out_ref_s = fx.ty(PNode::OutRef(ref_s));

    let f_mut_cov = fx.func("mut_cov", 0, &[mut_ref_s], mut_ref_s, vec::Vec::new());
    let f_cell_cov = fx.func("cell_cov", 0, &[ref_cell_ref_s], ref_cell_ref_s, vec::Vec::new());
    let f_fn_cov = fx.func("fn_cov", 0, &[fn_ptr_ref_s], fn_ptr_ref_s, vec::Vec::new());
    let f_fn_contra = fx.func("fn_contra", 0, &[fn_ptr_ref_s], fn_ptr_ref_s, vec::Vec::new());
    let f_out_cov = fx.func("out_cov", 0, &[out_ref_s, ref_s], out_ref_s, vec::Vec::new());
    fx.finish();

    let mut decls = Decls::new();
    decls.adt(s_k, 0);
    decls.adt(cell_k, 0);

    // 1. `&'a mut &'b S -> &'a mut &'a S` (with `'b: 'a`): MUST BE REJECTED!
    decls.func(
        f_mut_cov,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[(P1, P0)],
            inputs: &[mut_ref_s],
            output: mut_ref_s,
            slots: &[P0, P1, P0, P0],
        },
    );
    // 2. `&'a Cell<&'b S> -> &'a Cell<&'a S>` (with `'b: 'a`): MUST BE REJECTED!
    decls.func(
        f_cell_cov,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[(P1, P0)],
            inputs: &[ref_cell_ref_s],
            output: ref_cell_ref_s,
            slots: &[P0, P1, P0, P0],
        },
    );
    // 3. `fn(&'b S) -> fn(&'a S)` (with `'b: 'a`): MUST BE REJECTED (contravariance prevents lifetime laundering)!
    decls.func(
        f_fn_cov,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[(P1, P0)],
            inputs: &[fn_ptr_ref_s],
            output: fn_ptr_ref_s,
            slots: &[P1, P0],
        },
    );
    // 4. Control: `fn(&'a S) -> fn(&'b S)` (with `'b: 'a`): ACCEPTED!
    decls.func(
        f_fn_contra,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[(P1, P0)],
            inputs: &[fn_ptr_ref_s],
            output: fn_ptr_ref_s,
            slots: &[P0, P1],
        },
    );
    // 5. `fn out_cov<'a, 'b: 'a>(x: &'a out &'b S, s: &'b S) -> &'a out &'a S { *x = s; x }`:
    //    MUST BE REJECTED (`&out T` is invariant in `T`, without Form::Malformed)!
    decls.func(
        f_out_cov,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[(P1, P0)],
            inputs: &[out_ref_s, ref_s],
            output: out_ref_s,
            slots: &[P0, P1, P1, P0, P0],
        },
    );

    let facts = AdvFacts { cell_adt: Some(cell_k), s_adt: Some(s_k), ..Default::default() };

    let run_id = |f: ItemKey| {
        let mut b = Bb::new();
        let x = b.param("x");
        let xe = b.local(x);
        let root = b.block(&[], Some(xe));
        findings(&fx, &b, f, root, &facts, &decls, Plant::None)
    };

    let mut_res = crate::must_ok(run_id(f_mut_cov), "mut_cov lowered");
    assert!(
        has_unproven_outlives(&mut_res),
        "covariant &mut T misuse MUST be rejected with UnprovenOutlives, got {mut_res:?}"
    );

    let cell_res = crate::must_ok(run_id(f_cell_cov), "cell_cov lowered");
    assert!(
        has_unproven_outlives(&cell_res),
        "covariant Cell<T>/UnsafeCell<T> misuse MUST be rejected with UnprovenOutlives, got {cell_res:?}"
    );

    let fn_bad = crate::must_ok(run_id(f_fn_cov), "fn_cov lowered");
    assert!(
        has_unproven_outlives(&fn_bad),
        "covariant fn(&'b S) -> fn(&'a S) lifetime laundering MUST be rejected, got {fn_bad:?}"
    );

    let fn_ok = crate::must_ok(run_id(f_fn_contra), "fn_contra lowered");
    assert!(
        fn_ok.is_empty(),
        "contravariant fn(&'a S) -> fn(&'b S) must be accepted, got {fn_ok:?}"
    );

    let out_bad = {
        let mut b = Bb::new();
        let x = b.param("x");
        let s = b.param("s");
        let lx1 = b.local(x);
        let dx = b.deref_expr(lx1);
        let ls = b.local(s);
        let asgn = b.assign_expr(dx, ls);
        let st = b.semi(asgn);
        let lx2 = b.local(x);
        let root = b.block(&[st], Some(lx2));
        crate::must_ok(
            findings(&fx, &b, f_out_cov, root, &facts, &decls, Plant::None),
            "out_cov lowered without Form::Malformed",
        )
    };
    assert!(
        has_unproven_outlives(&out_bad),
        "covariant &out &'b S -> &out &'a S MUST be rejected with UnprovenOutlives, got {out_bad:?}"
    );
}

// =================================================================================================
// 2. Borrowck / Polonius Corner Cases & Uninitialized Local Across Branch Merge
// =================================================================================================

#[test]
fn adversarial_borrowck_two_phase_reborrow_partial_move_deref_mut_closure_and_uninit() {
    let mut fx = Fx::new();
    let copy_tr = fx.tr("Copy", 1, vec::Vec::new(), &[]);
    fx.lang(LangItem::Copy, copy_tr);
    let deref_tr = fx.tr("Deref", 1, vec::Vec::new(), &["Target"]);
    fx.lang(LangItem::Deref, deref_tr);
    let deref_mut_tr = fx.tr("DerefMut", 1, vec::Vec::new(), &[]);
    fx.lang(LangItem::DerefMut, deref_mut_tr);

    let u32_t = fx.u32();
    let bool_t = fx.ty(PNode::Bool);
    let unit = fx.unit();
    fx.imp("impl Copy for u32", 0, u32_t, Some((copy_tr, &[])), &[], vec::Vec::new());
    fx.imp("impl Copy for bool", 0, bool_t, Some((copy_tr, &[])), &[], vec::Vec::new());

    let s_k = fx.strukt("S", 0, &[("a", u32_t), ("b", u32_t)]);
    let s_ty = fx.adt(s_k, &[]);
    let ref_s = fx.r(Mutbl::Not, s_ty);
    let mut_s = fx.r(Mutbl::Mut, s_ty);
    let mut_mut_s = fx.r(Mutbl::Mut, mut_s);

    let pair_k = fx.strukt("Pair", 0, &[("a", s_ty), ("b", s_ty)]);
    let pair_ty = fx.adt(pair_k, &[]);

    let box_k = fx.strukt("MyBox", 0, &[]);
    let box_ty = fx.adt(box_k, &[]);
    let ref_box = fx.r(Mutbl::Not, box_ty);
    let mut_box = fx.r(Mutbl::Mut, box_ty);
    let imp_deref = fx.imp(
        "impl Deref for MyBox",
        0,
        box_ty,
        Some((deref_tr, &[])),
        &[("Target", s_ty)],
        vec::Vec::new(),
    );
    let deref_fn = fx.impl_fn(imp_deref, "deref", true, &[ref_box], ref_s);
    let imp_deref_mut = fx.imp(
        "impl DerefMut for MyBox",
        0,
        box_ty,
        Some((deref_mut_tr, &[])),
        &[],
        vec::Vec::new(),
    );
    let deref_mut_fn = fx.impl_fn(imp_deref_mut, "deref_mut", true, &[mut_box], mut_s);

    let imp_s = fx.imp("impl S", 0, s_ty, None, &[], vec::Vec::new());
    let s_push = fx.impl_fn(imp_s, "push", true, &[mut_s, u32_t], unit);

    let take_mut_s = fx.func("take_mut_s", 0, &[mut_s], u32_t, vec::Vec::new());
    let use_ref_s = fx.func("use_ref_s", 0, &[ref_s], unit, vec::Vec::new());
    let use_mut_s = fx.func("use_mut_s", 0, &[mut_s], unit, vec::Vec::new());
    let use_s = fx.func("use_s", 0, &[s_ty], unit, vec::Vec::new());
    let use_pair = fx.func("use_pair", 0, &[pair_ty], unit, vec::Vec::new());
    let ref_u32 = fx.r(Mutbl::Not, u32_t);
    let use_ref_u32 = fx.func("use_ref_u32", 0, &[ref_u32], unit, vec::Vec::new());
    let make_s = fx.func("make_s", 0, &[], s_ty, vec::Vec::new());

    let f_two_phase = fx.func("bad_two_phase", 0, &[s_ty], unit, vec::Vec::new());
    let f_reborrow = fx.func("bad_reborrow", 0, &[mut_mut_s], mut_s, vec::Vec::new());
    let f_partial = fx.func("bad_partial_move", 0, &[pair_ty], unit, vec::Vec::new());
    let f_deref_mut = fx.func("bad_deref_mut", 0, &[box_ty], unit, vec::Vec::new());
    let f_closure = fx.func("bad_closure_mut", 0, &[s_ty], unit, vec::Vec::new());
    let f_uninit = fx.func("bad_uninit_merge", 0, &[bool_t], unit, vec::Vec::new());
    fx.finish();

    let mut decls = Decls::new();
    decls.adt(s_k, 0);
    decls.adt(pair_k, 0);
    decls.adt(box_k, 0);
    decls.func(
        deref_fn,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[ref_box],
            output: ref_s,
            slots: &[P0, P0],
        },
    );
    decls.func(
        deref_mut_fn,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[mut_box],
            output: mut_s,
            slots: &[P0, P0],
        },
    );
    decls.func(
        s_push,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[mut_s, u32_t],
            output: unit,
            slots: &[P0],
        },
    );
    decls.func(
        take_mut_s,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[mut_s],
            output: u32_t,
            slots: &[P0],
        },
    );
    decls.func(
        use_ref_s,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[ref_s],
            output: unit,
            slots: &[P0],
        },
    );
    decls.func(
        use_mut_s,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[mut_s],
            output: unit,
            slots: &[P0],
        },
    );
    decls.func(
        use_s,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[s_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        use_pair,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[pair_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        use_ref_u32,
        FnHead {
            lifetimes: 1,
            late: &[0],
            outlives: &[],
            inputs: &[ref_u32],
            output: unit,
            slots: &[P0],
        },
    );
    decls.func(
        make_s,
        FnHead { lifetimes: 0, late: &[], outlives: &[], inputs: &[], output: s_ty, slots: &[] },
    );

    decls.func(
        f_two_phase,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[s_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        f_reborrow,
        FnHead {
            lifetimes: 2,
            late: &[],
            outlives: &[],
            inputs: &[mut_mut_s],
            output: mut_s,
            slots: &[P0, P1, P1],
        },
    );
    decls.func(
        f_partial,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[pair_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        f_deref_mut,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[box_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        f_closure,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[s_ty],
            output: unit,
            slots: &[],
        },
    );
    decls.func(
        f_uninit,
        FnHead {
            lifetimes: 0,
            late: &[],
            outlives: &[],
            inputs: &[bool_t],
            output: unit,
            slots: &[],
        },
    );

    let facts = AdvFacts {
        s_adt: Some(s_k),
        pair_adt: Some(pair_k),
        deref_mut_adt: Some(box_k),
        ..Default::default()
    };

    // 1. Two-phase borrow aliasing conflict: `v.push(take_mut_s(&mut v))` -> rejected!
    {
        let mut b = Bb::new();
        let v = b.param_mut("v");
        let v1 = b.local(v);
        let v2 = b.local(v);
        let mv2 = b.borrow(Mutbl::Mut, v2);
        let fn_t = b.path(&["take_mut_s"]);
        let arg = b.call(fn_t, &[mv2]);
        let call = b.method(v1, "push", &[arg]);
        let fs = crate::must_ok(
            findings(&fx, &b, f_two_phase, call, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            !fs.is_empty(),
            "two-phase borrow aliasing `v.push(take_mut_s(&mut v))` MUST be rejected, got {fs:?}"
        );
    }

    // 2. Reborrow outliving parent borrow: `fn bad<'a, 'b>(r: &'a mut &'b mut S) -> &'a mut S { &mut **r }` -> UnprovenOutlives!
    {
        let mut b = Bb::new();
        let r = b.param("r");
        let lr = b.local(r);
        let d1 = b.deref_expr(lr);
        let d2 = b.deref_expr(d1);
        let rb = b.borrow(Mutbl::Mut, d2);
        let fs = crate::must_ok(
            findings(&fx, &b, f_reborrow, rb, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            has_unproven_outlives(&fs),
            "reborrow `&mut **r` outliving parent `'b` MUST fail with UnprovenOutlives, got {fs:?}"
        );
    }

    // 3. Partial move + use-after-move of whole struct: `use_s(p.a); use_pair(p);` -> UseOfMoved!
    {
        let mut b = Bb::new();
        let p = b.param("p");
        let p1 = b.local(p);
        let pa = b.field_expr(p1, "a");
        let f1 = b.path(&["use_s"]);
        let c1 = b.call(f1, &[pa]);
        let s1 = b.semi(c1);
        let p2 = b.local(p);
        let f2 = b.path(&["use_pair"]);
        let c2 = b.call(f2, &[p2]);
        let s2 = b.semi(c2);
        let root = b.block(&[s1, s2], None);
        let fs = crate::must_ok(
            findings(&fx, &b, f_partial, root, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            !fs.is_empty(),
            "partial move `use_s(p.a); use_pair(p);` MUST be rejected, got {fs:?}"
        );
    }

    // 4. Mutable borrow through `DerefMut` while shared ref active -> rejected!
    {
        let mut b = Bb::new();
        let bx = b.param_mut("bx");
        let bx1 = b.local(bx);
        let d1 = b.deref_expr(bx1);
        let r_init = b.borrow(Mutbl::Not, d1);
        let r = b.bind("r");
        let s1 = b.let_(r, None, r_init);
        let bx2 = b.local(bx);
        let d2 = b.deref_expr(bx2);
        let m_bx = b.borrow(Mutbl::Mut, d2);
        let f_mut = b.path(&["use_mut_s"]);
        let c_mut = b.call(f_mut, &[m_bx]);
        let s2 = b.semi(c_mut);
        let lr = b.local(r);
        let f_ref = b.path(&["use_ref_s"]);
        let c_ref = b.call(f_ref, &[lr]);
        let s3 = b.semi(c_ref);
        let root = b.block(&[s1, s2, s3], None);
        let fs = crate::must_ok(
            findings(&fx, &b, f_deref_mut, root, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            !fs.is_empty(),
            "DerefMut while shared ref `&*bx` is live MUST be rejected, got {fs:?}"
        );
    }

    // 5. Closure capturing `&mut s.a` while outer reads `&s.a` -> rejected!
    {
        let mut b = Bb::new();
        let s = b.param_mut("s");
        let s_in = b.local(s);
        let sa_in = b.field_expr(s_in, "a");
        let one = b.int(Some(IntSuffix::Uint(UintTy::U32)));
        let asgn = b.assign_expr(sa_in, one);
        let cl = b.closure(&[], asgn);
        let c_pat = b.bind_mut("c");
        let s1 = b.let_(c_pat, None, cl);

        let s_out = b.local(s);
        let sa_out = b.field_expr(s_out, "a");
        let r_sa = b.borrow(Mutbl::Not, sa_out);
        let f_u = b.path(&["use_ref_u32"]);
        let c_u = b.call(f_u, &[r_sa]);
        let s2 = b.semi(c_u);

        let lc = b.local(c_pat);
        let c_call = b.call(lc, &[]);
        let s3 = b.semi(c_call);
        let root = b.block(&[s1, s2, s3], None);
        let fs = crate::must_ok(
            findings(&fx, &b, f_closure, root, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            !fs.is_empty(),
            "closure holding `&mut s.a` while outer uses `&s.a` MUST be rejected, got {fs:?}"
        );
    }

    // 6. Reading uninitialized local across branch merge -> rejected!
    {
        let mut b = Bb::new();
        let cond = b.param("cond");
        let s_ty_b = b.ty(PNode::Adt(s_k, List::EMPTY));
        let x = b.bind_mut("x");
        let s1 = b.let_uninit(x, Some(s_ty_b));
        let ce = b.local(cond);
        let lx1 = b.local(x);
        let ms = b.path(&["make_s"]);
        let call_m = b.call(ms, &[]);
        let asgn = b.assign_expr(lx1, call_m);
        let st_a = b.semi(asgn);
        let then_b = b.block(&[st_a], None);
        let if_e = b.if_(ce, then_b, None);
        let s2 = b.semi(if_e);
        let lx2 = b.local(x);
        let us = b.path(&["use_s"]);
        let call_u = b.call(us, &[lx2]);
        let s3 = b.semi(call_u);
        let root = b.block(&[s1, s2, s3], None);
        let fs = crate::must_ok(
            findings(&fx, &b, f_uninit, root, &facts, &decls, Plant::None),
            "lowered",
        );
        assert!(
            !fs.is_empty(),
            "reading possibly-uninitialized local `x` after branch merge MUST be rejected, got {fs:?}"
        );
    }
}
