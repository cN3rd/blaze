//! Regression tests through type checking, region lowering and linear flow.

mod await_cases {
    use blaze_typeck::fixture::{Bb, Fx};
    use blaze_typeck::{List, Mutbl, Name, PNode};

    use super::super::coroutine_tests::{await_value::ValueFacts, declare};
    use super::super::region_fixture::{Decls, P0, WithRegions, checked};
    use crate::lower::{AwaitUnrelated, Facts, Lower, Region, one_call::Production};

    #[derive(Clone, Copy)]
    enum Head {
        OpaqueOtherOutput,
        OtherProjection,
        Job,
        GenericJob,
        OrdinaryWrapper,
        PinnedBox,
        NestedBox,
    }

    // Keep the erased output type identical in all cases. The object's own lifetime
    // differs from the term's, so accepting the whole object column also fails the test.
    fn output(head: Head) -> Result<std::vec::Vec<Region>, AwaitUnrelated> {
        let mut fx = Fx::new();
        let future = fx.tr("Future", 1, Default::default(), &["Output"]);
        let self_ty = fx.param(0);
        let bound = fx.bound(future, &[self_ty]);
        let job = fx.tr(
            "Job",
            if matches!(head, Head::GenericJob) { 2 } else { 1 },
            std::vec![bound],
            &[],
        );
        let other = fx.tr("Other", 1, Default::default(), &["Output"]);
        let pin = fx.strukt("Pin", 1, &[]);
        let owned_box = fx.strukt("Box", 1, &[]);
        let wrapper = fx.strukt("MyWrap", 1, &[]);
        let byte = fx.u8();
        let term = fx.r(Mutbl::Not, byte);
        let name = Name::of("Output");
        let mut decls = Decls::new();
        decls.trait_(job, 0);
        for trait_ in [future, other] {
            decls.trait_(trait_, 0);
            decls.alias(trait_, "Output", 0);
        }
        let (ty, slots): (_, &[Region]) = match head {
            Head::OpaqueOtherOutput => {
                let key = fx.opaque_key("open::opaque");
                let opaque = fx.ty(PNode::Opaque(key, List::EMPTY));
                let args = fx.list(&[opaque]);
                let clause = fx.ty(PNode::ExProj { trait_: other, name, args, term });
                decls.opaque(key, 1);
                decls.opaque_clause(key, 1, 0, 0, clause, &[P0, Region::Static]);
                (opaque, &[P0])
            }
            Head::OtherProjection
            | Head::Job
            | Head::GenericJob
            | Head::OrdinaryWrapper
            | Head::PinnedBox
            | Head::NestedBox => {
                let principal =
                    if matches!(head, Head::Job | Head::GenericJob) { job } else { future };
                let trait_ = if matches!(head, Head::OtherProjection) { other } else { future };
                // dyn Job<&'0 u8, Output = &'static u8> + '0
                let args =
                    if matches!(head, Head::GenericJob) { fx.list(&[term]) } else { List::EMPTY };
                let tr = fx.ty(PNode::ExTrait(principal, args));
                let proj = fx.ty(PNode::ExProj { trait_, name, args: List::EMPTY, term });
                let preds = fx.list(&[tr, proj]);
                let object = fx.ty(PNode::Dynamic(preds));
                let ty = if matches!(head, Head::OrdinaryWrapper) {
                    fx.adt(wrapper, &[object])
                } else {
                    let boxed = fx.adt(owned_box, &[object]);
                    let pinned = fx.adt(pin, &[boxed]);
                    if matches!(head, Head::NestedBox) {
                        let outer = fx.adt(owned_box, &[pinned]);
                        fx.adt(pin, &[outer])
                    } else {
                        pinned
                    }
                };
                let slots: &[Region] = if matches!(head, Head::GenericJob) {
                    &[P0, P0, Region::Static]
                } else {
                    &[P0, Region::Static]
                };
                (ty, slots)
            }
        };
        let open = fx.func("open", 0, &[], ty, Default::default());
        declare(&mut decls, open, &[], ty, slots);
        let unit = fx.unit();
        let owner = fx.func("owner", 0, &[], unit, Default::default());
        fx.finish();
        let mut b = Bb::new();
        let root = b.block(&[], None);
        let view = b.view(owner, root);
        let mut ck = checked(&fx, &view);
        let regions = decls.lay(fx.t.view(), &mut ck.types);
        let base = ValueFacts { future, pin: Some(pin), owned_box: Some(owned_box) };
        let facts = WithRegions { base: &base, regions: &regions };
        let lower = Lower::<_, Production>::new(&view, &ck, &facts);
        let sig = crate::must_ok(facts.sig(open), "declared return type");
        crate::must_ok(lower.opaque_output(sig, root), "readable head")
            .map(|(_, slots)| slots.to_vec())
    }

    #[test]
    fn opaque_output_requires_the_future_trait() {
        assert!(matches!(
            output(Head::OpaqueOtherOutput),
            Err(AwaitUnrelated::OpaqueOutputUnread { .. })
        ));
    }

    #[test]
    fn dynamic_output_checks_the_projection_even_for_a_future_subtrait() {
        assert_eq!(output(Head::OtherProjection), Err(AwaitUnrelated::NoWrittenReturn));
        assert_eq!(output(Head::Job), Ok(std::vec![Region::Static]));
        assert_eq!(output(Head::GenericJob), Ok(std::vec![Region::Static]));
    }

    #[test]
    fn dynamic_output_peels_only_known_pointer_wrappers() {
        assert_eq!(output(Head::OrdinaryWrapper), Err(AwaitUnrelated::NoWrittenReturn));
        assert_eq!(output(Head::PinnedBox), Ok(std::vec![Region::Static]));
        assert_eq!(output(Head::NestedBox), Ok(std::vec![Region::Static]));
    }
}

mod closure_cases {
    use super::super::adversarial_soundness_tests::AdvFacts;
    use super::super::region_fixture::{Decls, FnHead, P0, WithRegions, checked};
    use crate::lower::{External, lower_closure_with_kind};
    use blaze_typeck::fixture::{Bb, Fx};
    use blaze_typeck::{CaptureKind, ClosureKind, Mutbl};

    // fn f<'a>(p: (&'a u8,)) { [move] || { &p; }; }
    // Compare the actual checked tuple with several possible input columns. An associated
    // type can normalize to &u8 without promising that its argument lifetime is the result's.
    fn capture_ties(by_move: bool, kind: ClosureKind) {
        let mut fx = Fx::new();
        let unit = fx.unit();
        let byte = fx.u8();
        let r = fx.r(Mutbl::Not, byte);
        let input = fx.tuple(&[r]);
        let tr = fx.tr("Project", 1, std::vec![], &["Item"]);
        let alias = fx.alias(tr, "Item", &[byte]);
        let projected = fx.tuple(&[alias]);
        let other = fx.u16();
        let different_ref = fx.r(Mutbl::Not, other);
        let mismatch = fx.tuple(&[different_ref]);
        let owner = fx.func("f", 0, &[input], unit, std::vec![]);
        fx.finish();

        let mut b = Bb::new();
        let p = b.param("p");
        let x = b.local(p);
        let borrowed = b.borrow(Mutbl::Not, x);
        let read = b.semi(borrowed);
        let inner = b.block(&[read], None);
        let closure = if by_move { b.move_closure(&[], inner) } else { b.closure(&[], inner) };
        let stmt = b.semi(closure);
        let root = b.block(&[stmt], None);
        let view = b.view(owner, root);
        let mut ck = checked(&fx, &view);
        let field = crate::must_some(
            ck.env_fields_by::<blaze_typeck::Places>(closure).next(),
            "p is captured",
        );
        assert!(field.is_whole());
        assert_eq!(field.how, if by_move { CaptureKind::ByValue } else { CaptureKind::ByRef });

        for (declared, matches) in [(input, true), (projected, false), (mismatch, false)] {
            let mut heads = Decls::new();
            heads.trait_(tr, 0);
            heads.alias(tr, "Item", 1);
            heads.func(
                owner,
                FnHead {
                    lifetimes: 1,
                    late: &[],
                    outlives: &[],
                    inputs: &[declared],
                    output: unit,
                    slots: &[P0],
                },
            );
            let regions = heads.lay(fx.t.view(), &mut ck.types);
            let facts = WithRegions { base: &AdvFacts::default(), regions: &regions };
            let flow = crate::must_ok(
                lower_closure_with_kind(&view, &ck, closure, kind, &facts),
                "lower closure",
            );
            let origin = |what| flow.externals.iter().find_map(|&(o, w)| (w == what).then_some(o));
            let known = flow.lowered.flow.known.as_slice();
            let tied = |o| {
                origin(External::OwnerParam(0))
                    .is_some_and(|u| known.contains(&(o, u)) && known.contains(&(u, o)))
            };
            let value = crate::must_some(
                origin(External::Capture(u32::from(!by_move))),
                "captured tuple lifetime",
            );
            assert_eq!(tied(value), matches, "declared {declared:?}, kind {kind:?}");
            if !by_move {
                assert!(!tied(crate::must_some(origin(External::Capture(0)), "capture reference")));
                assert_eq!(origin(External::Env), None);
            } else if kind == ClosureKind::FnOnce {
                assert_eq!(origin(External::Env), None);
            } else {
                assert!(!tied(crate::must_some(origin(External::Env), "environment reference")));
            }
        }
    }

    #[test]
    fn shared_capture_skips_the_wrapper_when_tying_owner_regions() {
        capture_ties(false, ClosureKind::Fn);
        capture_ties(false, ClosureKind::FnOnce);
    }

    #[test]
    fn equal_slot_counts_do_not_tie_an_unnormalized_alias_to_a_capture() {
        capture_ties(true, ClosureKind::Fn);
        capture_ties(true, ClosureKind::FnMut);
        capture_ties(true, ClosureKind::FnOnce);
    }
}
