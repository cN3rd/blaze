use super::{ Bodies, Edition, Extensions, HeaderError, ItemIdx, ItemKind, ItemMetadata, NONE,
    OutlineScratch, ParseError, RangeU32, RenderedItems, ReprMetadata,
    VerificationEnabled, ZirFile, ZirFlatView, ZirInst, ZirRecord, ZirRecordError, ZirSlab,
    ZirTag, ZirView, blaze_flags, body, body_paths, detect_verification_enabled, file_items,
    fingerprint, impl_header, inst_flags, item_flags, lower, lower_file, nested, outline, record,
    repr_flags,
};

fn check_replayed_signature(
    src: &str,
    check: impl Fn(body::ZirBodyView<'_>) -> Result<(), alloc::string::String>,
) -> Result<(), alloc::string::String> {
    let ext = Extensions::BLAZE_2027;
    let direct = body::lower_signature_with_extensions(
        src, body::Edition::E2024, ext, &mut TestCfg,
    ).map_err(test_error)?;
    let file = {
        lower_file(src.as_bytes(), Edition::CURRENT, ext)
    }.map_err(test_error)?;
    assert_eq!(file.view().outline().errors().count(), 0, "{src}");
    let replay = file.lower_item_signature(0, &mut TestCfg).map_err(test_error)?;
    for view in [direct.view(), replay.view()] {
        assert!(view.diags.is_empty(), "{src}: {:?}", view.diags);
        check(view)?;
    }
    Ok(())
}

#[test]
fn typed_receiver_survives_skipped_body_parameter_type() -> Result<(), alloc::string::String> {
    let lowered = body::lower_body(
        "fn f(self: &Self) {}", body::Edition::E2024, &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    let view = lowered.view();
    assert!(view.diags.is_empty());
    let params = view.fn_param_rows().ok_or("missing body parameter rows")?;
    let &[row] = view.rows(params).map_err(test_error)? else { return Err("expected one receiver".into()) };
    let receiver = body::Param::decode(row).map_err(test_error)?;
    assert!(receiver.ty.is_none());
    assert_eq!(receiver.self_kind, body::SelfKind::Typed);
    Ok(())
}







#[test]
fn generic_modifiers_preserve_names_and_defaults_on_replay() -> Result<(), alloc::string::String> {
    use body::{GenericParam, TypeParamVariance};

    for keyword in ["const"] {
        let src = std::format!("struct Buf<#[attr] {keyword} A: Align, {keyword} N: usize = 8>;");
        check_replayed_signature(&src, |view| {
            let list = view.list(body::head::GENERICS);
            let params = view.rows(list).map_err(test_error)?;
            assert_eq!(params.len(), 2);
            assert_eq!(view.generic_param_variance(body::RowIdx(list.start)), None);
            for (&row, (expected, ty_name, value)) in params.iter().zip([
                ("A", "Align", None), ("N", "usize", Some("8")),
            ]) {
                let GenericParam::Const { name, ty, default } = GenericParam::decode(row).map_err(test_error)?
                    else { return Err("expected a const parameter".into()) };
                assert_eq!(view.name_text(name).map_err(test_error)?, expected);
                let range = view.type_range(ty).map_err(test_error)?;
                assert_eq!(view.text_at(range).map_err(test_error)?, ty_name);
                let range = default.map(|id| view.const_range(id)).transpose().map_err(test_error)?;
                assert_eq!(range.map(|r| view.text_at(r)).transpose().map_err(test_error)?, value);
            }
            Ok(())
        })?;
    }
    for (param, expected, variance) in [
        ("comptime: Eq", "comptime", TypeParamVariance::Inferred),
    ] {
        let src = std::format!("struct Holder<{param}>;");
        check_replayed_signature(&src, |view| {
            let list = view.list(body::head::GENERICS);
            let &[row] = view.rows(list).map_err(test_error)?
                else { return Err("expected one generic parameter".into()) };
            let GenericParam::Type { name, bounds, default, .. } = GenericParam::decode(row).map_err(test_error)?
                else { return Err("expected a type parameter".into()) };
            assert_eq!(view.name_text(name).map_err(test_error)?, expected);
            assert_eq!(bounds.len, u32::from(param.contains(':')));
            assert_eq!(default.is_some(), param.contains('='));
            assert_eq!(view.generic_param_variance(body::RowIdx(list.start)), Some(variance));
            Ok(())
        })?;
    }
    let src = "unsafe impl<const N: usize, #[may_dangle] T, U, V> Drop for S<N, T, U, V>";
    let header = { impl_header(src, body::Edition::E2024) }.map_err(test_error)?;
    assert_eq!(header.params.as_slice(), &["N", "T", "U", "V"]);
    assert_eq!(crate::impl_may_dangle_params(src, body::Edition::E2024), Ok(0b10));
    for modifier in ["foo", "r#inv", "r#out"] {
        let src = std::format!("struct Holder<{modifier} T>;");
        let invalid = body::lower_signature_with_extensions(
            &src, body::Edition::E2024, Extensions::BLAZE_2027, &mut TestCfg,
        ).map_err(test_error)?;
        let diag = invalid.view().diags().next().ok_or("missing variance diagnostic")?.map_err(test_error)?;
        assert_eq!(diag.kind, body::DiagKind::Syntax, "{src}");
        let header = std::format!("impl<{modifier} T> Holder<T>");
        let parsed = { impl_header(&header, body::Edition::E2024) };
        assert!(parsed.is_err(), "{header}");
    }
    Ok(())
}

#[test]
fn package_visibility_replays_on_items_and_fields() -> Result<(), alloc::string::String> {
    for (scope, pkg) in [
        ("pub(pkg)", true), ("pub(crate)", false), ("pub(in pkg)", false), ("pub(r#pkg)", false), ("pub", false),
    ] {
        let src = std::format!("{scope} struct S({scope} u32);");
        let file = {
            lower_file(src.as_bytes(), Edition::CURRENT, Extensions::BLAZE_2027)
        }.map_err(test_error)?;
        let item = file.view().outline().item(ItemIdx(0)).ok_or("missing struct")?;
        assert_eq!(item.vis_is_pkg(), pkg, "{src}");
        check_replayed_signature(&src, |view| {
            assert_eq!(view.vis_is_pkg(), Some(pkg), "{src}");
            let &[row] = view.rows(view.list(body::head::FIELDS)).map_err(test_error)?
                else { return Err("expected one tuple field".into()) };
            assert_eq!(view.field_vis_is_pkg(row), Some(pkg), "{src}");
            let field = body::Field::decode(row).map_err(test_error)?;
            for vis in [view.vis(), field.vis] {
                if matches!(scope, "pub(in pkg)" | "pub(r#pkg)") {
                    assert!(matches!(vis, body::Vis::In(_)));
                } else {
                    assert_eq!(vis, if scope == "pub" { body::Vis::Pub } else { body::Vis::Crate });
                }
            }
            Ok(())
        })?;
    }
    Ok(())
}









struct TestCfg;
impl body::Cfg for TestCfg {
    fn atom(&mut self, _: &str, _: Option<&str>) -> body::CfgAnswer {
        body::CfgAnswer::Yes
    }
}

#[test]
fn verification_gate_reads_tokens_in_leading_attributes() {
    for src in [
        "# ! [ feature(/* opt-in */ blaze_verify, other) ]",
        "#![doc = \"[\"] #![feature(blaze_verify)]",
        "#!/usr/bin/env blaze\n#![feature(blaze_verify)]",
    ] {
        assert_eq!(detect_verification_enabled(src), VerificationEnabled::Enabled, "{src}");
    }
    for src in [
        "#![feature(other /* , blaze_verify, */)]",
        "#![doc = \"#![feature(blaze_verify)]\"]",
        "#![feature(blaze_verify)",
    ] {
        assert_eq!(detect_verification_enabled(src), VerificationEnabled::Disabled, "{src}");
    }
}

fn item_hashes_include_inherited_verification_with_identical_item_bytes() -> Result<(), alloc::string::String> {
    let text = "fn f() { 42; }";
    let parse = |gate: VerificationEnabled| {
        let outline = file_items::outline_with_syntax(
            text, body::Edition::E2024, Bodies::Skipped, Extensions::NONE, gate,
        );
        let item = &outline.items()[0];
        let file = {
            lower::parse(text, Edition::Edition2024, Extensions::NONE, gate, true)
                .map_err(test_error)?
        };
        let fingerprint = file.view().item_fingerprint(0);
        Ok::<_, alloc::string::String>((
            outline.surface(), item.hash, item.signature_hash, fingerprint.sig_hash, fingerprint.body_hash,
        ))
    };
    let a = parse(VerificationEnabled::Disabled)?;
    let b = parse(VerificationEnabled::Enabled)?;
    assert_ne!(a.0, b.0);
    assert_ne!(a.1, b.1);
    assert_ne!(a.2, b.2);
    assert_ne!(a.3, b.3);
    assert_ne!(a.4, b.4);
    Ok(())
}

#[test]
fn expanding_begins_once_for_lexed_and_folded_paths() -> Result<(), alloc::string::String> {
    struct Begins(u32);
    impl body::Expand for Begins {
        fn begin_body(&mut self) {
            self.0 += 1;
        }

        fn expand_body(
            &mut self, _: body::BodyCall<'_>, _: &mut dyn body::Cfg, _: &mut body::BodyOut,
        ) -> body::Expansion {
            panic!("a path is not a macro call")
        }
    }

    for text in ["fn f() { crate::value }", "fn f() { $crate::value }"] {
        let mut begins = Begins(0);
        let plain = body::lower_body(text, body::Edition::E2024, &mut TestCfg, &mut body::NoModule).map_err(test_error)?;
        let expanded = body::lower_body_expanding_with_extensions(
            text, body::Edition::E2024, Extensions::RECORDS, &mut TestCfg, &mut body::NoModule, &mut begins,
        ).map_err(test_error)?;
        assert_eq!(begins.0, 1);
        let (a, b) = (plain.view(), expanded.view());
        assert!(a.diags.is_empty());
        assert!(!a.paths.is_empty());
        assert_eq!(a.head, b.head);
        assert_eq!(a.diags, b.diags);
        assert_eq!(a.exprs, b.exprs);
        assert_eq!(a.paths, b.paths);
        assert_eq!(a.names, b.names);
        assert_eq!(a.ids, b.ids);
        assert_eq!(a.rows, b.rows);
        for i in 0..u32::try_from(a.rows.len()).map_err(test_error)? {
            assert_eq!(a.row_range(i), b.row_range(i));
        }
    }
    Ok(())
}

#[test]
fn associated_items_keep_source_ranges_out_of_rows() -> Result<(), alloc::string::String> {
    let signature = body::lower_signature(
        "trait T { type X; const K: u8; fn f(); }",
        body::Edition::E2024, &mut TestCfg,
    ).map_err(test_error)?;
    let view = signature.view();
    let items = view.list(body::head::ITEMS);
    assert_eq!(items.len, 3);
    let expected = ["type X;", "const K: u8;", "fn f();"];
    for (i, &row) in view.rows(items).map_err(test_error)?.iter().enumerate() {
        let item = view.local_item(row).map_err(test_error)?;
        assert_eq!(view.text_at(item.range).map_err(test_error)?, "");
        let range = view.row_range(items.start + u32::try_from(i).map_err(test_error)?).map_err(test_error)?;
        assert_eq!(view.text_at(range).map_err(test_error)?, expected[i]);
    }
    Ok(())
}

#[test]
fn pattern_reads_distinguish_module_and_block_constants() -> Result<(), alloc::string::String> {
    use body::{Pat, PatId, ValueName, ValueNames, block_uses};

    struct Answers(usize);
    impl ValueNames for Answers {
        fn value_name(&mut self, name: &str) -> ValueName {
            assert_eq!(name, ["K", "other"][self.0]);
            self.0 += 1;
            if name == "K" { ValueName::Const } else { ValueName::Nothing }
        }

        fn value_name_by_uses(
            &mut self, _: &body::ZirBodyView<'_>, name: &str,
            uses: &[block_uses::BlockUse<'_>], _: &[&str],
        ) -> Option<ValueName> {
            assert_eq!(uses.len(), 1);
            assert_eq!(uses[0].text, "use m::K;");
            (name == "K").then_some(ValueName::Const)
        }
    }

    for (text, start, imported) in [
        ("fn f() { match 1 { K => 0, other => other } }", 0, false),
        ("fn f() { const K: u8 = 1; match 1 { K => 0, other => other } }", 1, false),
        ("fn f() { use m::K; match 1 { K => 0, other => other } }", 1, true),
    ] {
        let mut answers = Answers(start);
        let lowered = body::lower_body(text, body::Edition::E2024, &mut TestCfg, &mut answers)
            .map_err(test_error)?;
        let view = lowered.view();
        assert_eq!(answers.0, 2);
        if imported {
            assert_eq!(view.value_reads.len(), 3);
            assert_eq!(view.value_reads[0].flags, block_uses::BY_USES);
            assert_eq!(view.value_reads[1].flags, block_uses::BY_USES | block_uses::UNBOUND);
            assert_eq!(view.value_reads[2].flags, 0);
        } else {
            assert_eq!(view.value_reads.len(), 2 - start);
        }
        assert!({ block_uses::reads_hold(&view, &mut Answers(start)) }.map_err(test_error)?);
        let mut reads = view.value_reads().map(|read| {
            let (name, answer) = read.map_err(test_error)?;
            view.name_text(name).map(|text| (text, answer)).map_err(test_error)
        });
        if start == 0 {
            assert_eq!(reads.next().transpose()?, Some(("K", ValueName::Const)));
        }
        assert_eq!(reads.next().transpose()?, Some(("other", ValueName::Nothing)));
        assert_eq!(reads.next().transpose()?, None);
        assert!(matches!(view.pat(PatId(0)).map_err(test_error)?, Pat::Path(_)));
    }
    Ok(())
}

#[test]
fn or_pattern_activates_first_binding_over_outer_local() -> Result<(), alloc::string::String> {
    use body::{Expr, Pat, PatId};

    let lowered = body::lower_body(
        "fn f(x: u8) { match 0 { A(x) | B(x) => x } }",
        body::Edition::E2024, &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    let view = lowered.view();
    let mut bindings = (0..u32::try_from(view.pats.len()).map_err(test_error)?).filter_map(|i| {
        let id = PatId(i);
        match view.pat(id) {
            Ok(Pat::Bind { shadows, .. }) => Some(Ok((id, shadows))),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        }
    });
    let (outer, _) = bindings.next().transpose().map_err(test_error)?.ok_or("outer binding")?;
    let (first, shadow) = bindings.next().transpose().map_err(test_error)?.ok_or("first binding")?;
    assert_eq!(shadow, Some(outer));
    assert_eq!(bindings.next().transpose().map_err(test_error)?.ok_or("second binding")?.1, None);
    let resolved = view.exprs.iter().find_map(|&row| match Expr::decode(row) {
        Ok(Expr::Local { pat, .. }) => Some(Ok(pat)),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    }).transpose().map_err(test_error)?;
    assert_eq!(resolved, Some(first));
    Ok(())
}

#[test]
fn qualified_path_keeps_absolute_prefix_arguments_and_ranges() -> Result<(), alloc::string::String> {
    use body::{Expr, Segment};

    let lowered = body::lower_body(
        "fn f() { ::a::b::c::d::e::f::g::<u8>::h::i::j::k::l::m::n::o::p }",
        body::Edition::E2024, &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    let view = lowered.view();
    let path = view.exprs.iter().find_map(|&row| match Expr::decode(row) {
        Ok(Expr::Path(p)) => Some(view.path(p)),
        Ok(_) => None,
        Err(error) => Some(Err(error)),
    }).transpose().map_err(test_error)?.ok_or("qualified path")?;
    assert!(path.absolute);
    let segments = view.segments(path).map_err(test_error)?;
    assert_eq!(segments.len(), 16);
    for (i, row) in segments.iter().enumerate() {
        let segment = Segment::decode(*row).map_err(test_error)?;
        let name = view.name_text(segment.name.ok_or("segment name")?).map_err(test_error)?;
        assert_eq!(name, &"abcdefghijklmnop"[i..i + 1]);
        assert_eq!(segment.has_args, i == 6);
        assert_eq!(segment.args.len, if i == 6 { 1 } else { 0 });
        let range = view.row_range(path.segments.start + u32::try_from(i).map_err(test_error)?).map_err(test_error)?;
        let expected = match i {
            0 => "::a",
            6 => "g::<u8>",
            _ => name,
        };
        assert_eq!(view.text_at(range).map_err(test_error)?, expected);
    }
    Ok(())
}

#[test]
fn item_body_feed_matches_eager_outlined_and_text_inputs() -> Result<(), alloc::string::String> {
    #[derive(Default)]
    struct Calls(u32);
    impl body::Expand for Calls {
        fn expand_body(
            &mut self, call: body::BodyCall<'_>, _: &mut dyn body::Cfg, _: &mut body::BodyOut,
        ) -> body::Expansion {
            assert_eq!(call.path, "add::one");
            assert!(matches!(call.input, body::CallInput::Text("({a [b]})")));
            self.0 += 1;
            body::Expansion::Unsupported
        }
    }

    let source = "fn prefix() {}\n    #[foreign::attr(key)] fn target(x: ((i32,),)) -> i32 { add::one!({a [b]}); x.0.0 + x.0. 0 + (1.0 as i32) }\n";
    let item = source.lines().nth(1).ok_or("missing target item")?.trim_start();
    let eager = { ZirFile::parse(source) }.map_err(test_error)?;
    let outlined = {
        lower_file(source.as_bytes(), Edition::CURRENT, Extensions::NONE)
    }.map_err(test_error)?;
    assert_eq!(eager.item_flags[1] & item_flags::LAZY_BODY, 0);
    assert_ne!(outlined.item_flags[1] & item_flags::LAZY_BODY, 0);

    let mut calls = Calls::default();
    let expected_body = body::lower_body_expanding(
        item, body::Edition::E2024, &mut TestCfg, &mut body::NoModule, &mut calls,
    ).map_err(test_error)?;
    assert_eq!(calls.0, 1);
    let expected_body = expected_body.view();
    let expected_signature = body::lower_signature(item, body::Edition::E2024, &mut TestCfg)
        .map_err(test_error)?;
    let expected_signature = expected_signature.view();
    for file in [&eager, &outlined] {
        let bytes = blaze_format::to_bytes(file, blaze_format::Own);
        let zir = ZirView::read(&bytes).map_err(test_error)?;
        let range = zir.item_source_range(1).ok_or("item range")?;
        assert_eq!(&source[range.as_range()], item);
        assert_eq!(zir.item_source_text(1), Some(item));
        let sig = zir.lower_item_signature(1, &mut TestCfg).map_err(test_error)?;
        let sig = sig.view();
        assert_eq!(sig.head, expected_signature.head);
        assert_eq!(sig.rows, expected_signature.rows);

        calls.0 = 0;
        let lowered = zir.lower_item_body_expanding(1, &mut TestCfg, &mut body::NoModule, &mut calls)
            .map_err(test_error)?;
        let lowered = lowered.view();
        assert_eq!(calls.0, 1);
        assert_eq!(lowered.head, expected_body.head);
        assert_eq!(lowered.exprs, expected_body.exprs);
        assert_eq!(lowered.paths, expected_body.paths);
        let count = u32::try_from(lowered.exprs.len()).map_err(test_error)?;
        for expr in (0..count).map(body::ExprId) {
            assert_eq!(lowered.expr_range(expr), expected_body.expr_range(expr));
        }
    }
    Ok(())
}

#[test]
fn deferred_trait_item_replays_using_generics_closures_and_nested_items() -> Result<(), alloc::string::String> {
    let item = "fn f<T>(x: T) -> T { fn local() {} let pass = |v| v; local(); pass(x) }";
    let source = std::format!("fn before() {{}}\ntrait Tr {{\n    {item}\n}}\n");
    let eager = { ZirFile::parse(&source) }.map_err(test_error)?;
    let lazy = { lower_file(source.as_bytes(), Edition::CURRENT, Extensions::NONE) }
        .map_err(test_error)?;
    let index = 2;
    assert_eq!(eager.item_name_text(index), "f");
    let method = u32::try_from(index).map_err(test_error)?;
    assert_eq!(eager.item_parent(method), Some(1));
    assert_eq!(eager.item_parent(method + 1), Some(method));
    for file in [&eager, &lazy] {
        let bytes = blaze_format::to_bytes(file, blaze_format::Own);
        let zir = ZirView::read(&bytes).map_err(test_error)?;
        assert_eq!(zir.item_source_text(index), Some(item));
        let sig = zir.lower_item_signature(index, &mut TestCfg).map_err(test_error)?;
        let text_sig = body::lower_signature_in_context(
            item, body::Edition::E2024, body::ItemContext::Trait, &mut TestCfg,
        ).map_err(test_error)?;
        assert_eq!(sig.view().head, text_sig.view().head);
        assert_eq!(sig.view().rows, text_sig.view().rows);
        let lowered = zir.lower_item_body(index, &mut TestCfg, &mut body::NoModule).map_err(test_error)?;
        let text_body = body::lower_body(item, body::Edition::E2024, &mut TestCfg, &mut body::NoModule)
            .map_err(test_error)?;
        assert_eq!(lowered.view().head, text_body.view().head);
        assert_eq!(lowered.view().exprs, text_body.view().exprs);
        assert_eq!(lowered.view().rows, text_body.view().rows);
    }
    Ok(())
}

#[test]
fn records_refuse_invalid_item_replay_roots() -> Result<(), alloc::string::String> {
    {
        let mut file = lower_file(b"fn valid() {}", Edition::CURRENT, Extensions::NONE).map_err(test_error)?;
        let root = file.item_sig_range[0];
        file.item_sig_range[0].start = root.end;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("item instruction ranges"))));
        file.item_sig_range[0] = root;
        let lazy = usize::try_from(file.item_body_range[0].start).map_err(test_error)?;
        let first = file.inst_tokens[lazy + 1];
        file.inst_tokens[lazy + 1] = file.inst_tokens[lazy + 2];
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("deferred token row"))));
        file.inst_tokens[lazy + 1] = first;
        file.data[lazy] = (file.data[lazy] & !0xffff) | u64::from(u16::from(parser::SyntaxKind::IF_EXPR));
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("deferred function body"))));
    }
    Ok(())
}

#[test]
fn item_body_feed_preserves_recovered_parser_errors() -> Result<(), alloc::string::String> {
    let source = b"fn before() {}\nfn broken(x: ) { let value = ; }";
    let file = { lower_file(source, Edition::CURRENT, Extensions::NONE) }
        .map_err(test_error)?;
    assert!(file.data.iter().any(|&data| data & record::opaque::PARSE_ERROR != 0));
    let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
    let view = ZirView::read(&bytes).map_err(test_error)?;
    let lowered = view.lower_item_body(1, &mut TestCfg, &mut body::NoModule).map_err(test_error)?;
    let text_lowered = body::lower_body(view.item_source_text(1).ok_or("item text")?, body::Edition::E2024,
        &mut TestCfg, &mut body::NoModule).map_err(test_error)?;
    assert!(!lowered.view().diags.is_empty());
    assert_eq!(lowered.view().diags, text_lowered.view().diags);
    Ok(())
}

#[test]
fn item_topology_round_trips_as_a_preorder_forest() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse("mod nest { fn left() {} mod inner { fn leaf() {} } } fn right() {}")
            .map_err(test_error)?;
        assert_eq!(file.item_parent.as_slice(), &[NONE, 0, 0, 2, NONE]);
        let tree = file.item_bp_tree();
        assert_eq!(tree.len(), 5);
        assert_eq!(file.item_first_child(0), Some(1));
        assert_eq!(file.item_next_sibling(1), Some(2));
        assert_eq!(file.item_next_sibling(0), Some(4));
        assert_eq!(file.item_parent(0), None);
        assert_eq!(file.item_subtree_size(0), 4);
        assert_eq!(file.item_depth(3), 2);
        assert_eq!(file.item_lca(1, 3), Some(0));
        assert_eq!(file.item_lca(3, 4), None);
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert!(view == file.view());
        let reopened = view.item_bp_tree();
        assert_eq!(view.item_parent(u32::MAX), None);
        assert_eq!(view.item_first_child(u32::MAX), None);
        for (i, &parent) in view.item_parent.iter().enumerate() {
            let i = u32::try_from(i).map_err(test_error)?;
            assert_eq!(reopened.parent(i).unwrap_or(NONE), parent);
            assert_eq!(view.item_parent(i), reopened.parent(i));
            assert_eq!(view.item_first_child(i), reopened.first_child(i));
            assert_eq!(reopened.first_child(i), tree.first_child(i));
            assert_eq!(reopened.next_sibling(i), tree.next_sibling(i));
            assert_eq!(reopened.subtree_size(i), tree.subtree_size(i));
            assert_eq!(reopened.depth(i), tree.depth(i));
            for j in 0..tree.len() {
                assert_eq!(reopened.lca(i, j), tree.lca(i, j));
            }
        }
    }
    Ok(())
}

#[test]
fn empty_files_and_deferred_bodies_have_independent_forests() -> Result<(), alloc::string::String> {
    {
        let empty = ZirFile::parse("").map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&empty, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert!(view == empty.view());
        assert!(view.item_bp_tree().is_empty());
        assert!(empty.item_bp_tree().is_empty());

        let outlined = lower_file(b"fn outer() { fn local() {} local(); } fn next() {} const VALUE: i64 = 3;",
            Edition::CURRENT, Extensions::NONE).map_err(test_error)?;
        assert_eq!(outlined.item_parent.as_slice(), &[NONE, NONE, NONE]);
        assert_eq!(outlined.item_next_sibling(0), Some(1));
        assert_eq!(outlined.item_subtree_size(0), 1);
        let body = outlined.lower_body(ItemIdx(0)).map_err(test_error)?;
        assert_eq!(body.file.item_name_text(0), "local");
        assert_eq!(body.file.item_bp_tree().len(), 1);
        assert_eq!(body.file.item_parent(0), None);
        let bytes = blaze_format::to_bytes(&body.file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert!(view == body.file.view());
        assert_eq!(view.item_subtree_size(0), 1);
        let result = outlined.lower_body(ItemIdx(2));
        assert!(matches!(&result, Err(ParseError::NotBody(ItemIdx(2)))));
    }
    Ok(())
}

#[test]
fn lazy_flags_are_local_to_each_deferred_body() -> Result<(), alloc::string::String> {
    {
        let file = lower_file(
            b"fn outer() { fn nested() {} call!(); } fn next() { 1; }",
            Edition::CURRENT, Extensions::NONE,
        ).map_err(test_error)?;
        let mask = item_flags::LAZY_BODY | item_flags::HAS_INNER_ITEMS | item_flags::HAS_MACRO_CALL;
        assert_eq!(file.item_flags[0] & mask, mask);
        assert_eq!(file.item_flags[1] & mask, item_flags::LAZY_BODY);
        file.view().validate().map_err(test_error)?;
    }
    Ok(())
}

#[test]
fn topology_validation_checks_parents_between_metadata_and_ranges() -> Result<(), alloc::string::String> {
    {
        let mut file = ZirFile::parse("mod a { mod b { fn c() {} } fn d() {} } fn e() {}")
            .map_err(test_error)?;
        assert_eq!(file.item_parent.as_slice(), &[NONE, 0, 1, 0, NONE]);
        file.item_parent[3] = 1;
        file.item_metadata[3].repr.align = 3;
        file.item_sig_range[3] = RangeU32::default();
        assert!(matches!(file.view().validate(), Err(ZirRecordError::Invalid("item repr alignment"))));
        file.item_metadata[3].repr.align = 0;
        assert!(matches!(file.view().validate(),
            Err(ZirRecordError::Invalid("BPT1 parent disagrees with item directory"))));
        file.item_parent[3] = 0;
        file.item_parent[4] = 0;
        assert!(matches!(file.view().validate(), Err(ZirRecordError::Invalid("item instruction ranges"))));
    }
    Ok(())
}

#[test]
fn record_rejects_bad_bpt1_encoding_and_parent_disagreement() -> Result<(), alloc::string::String> {
    {
        let mut file = ZirFile::parse("mod outer { fn nested() {} }").map_err(test_error)?;
        file.item_parent[1] = NONE;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes),
            Err(ZirRecordError::Invalid("BPT1 parent disagrees with item directory"))));
        file.item_parent[1] = 0;
        file.item_bp_bytes[0] = 0;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("BPT1 encoding"))));
    }
    Ok(())
}

#[test]
fn dispatch_syntax_survives_the_record() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse("
            trait Measure {
                fn required(&self) -> i64;
                fn defaulted(&self) -> i64 { self.required() }
            }
            struct Value(i64);
            impl Measure for Value {
                fn required(&self) -> i64 { self.0 }
            }
            fn fixture(x: i64) -> i64 {
                let borrow = |y| x + y;
                let own = move |y| x - y;
                borrow(own(1))
            }
        ").map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert!(view == file.view());
        let mut closures = view.tags.iter().zip(view.flags).filter_map(|(&tag, &flags)| {
            (tag == ZirTag::Closure.byte()).then_some(flags & inst_flags::MOVE)
        });
        assert_eq!(closures.next(), Some(0));
        assert_eq!(closures.next(), Some(inst_flags::MOVE));
        assert_eq!(closures.next(), None);
        for tag in [ZirTag::TraitSig, ZirTag::ImplHead, ZirTag::Receiver, ZirTag::MethodCall] {
            assert!(view.tags.contains(&tag.byte()), "{tag:?}");
        }
    }
    Ok(())
}

#[test]
fn record_view_borrows_the_encoded_columns() -> Result<(), alloc::string::String> {
    use blaze_format::{FormatError, Verified};
    use core::ptr::addr_of;

    #[repr(align(16))]
    struct Page([u8; 16384]);

    {
        let file = ZirFile::parse("const fn increment(n: i64) -> i64 {\n n + 1\n }")
            .map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let mut page = Page([0; 16384]);
        let n = bytes.len();
        for shift in [1, 2, 3, 7, 8] {
            let shifted = &mut page.0[shift..shift + n];
            shifted.copy_from_slice(&bytes);
            assert!(matches!(ZirFlatView::from_bytes(shifted),
                Err(ZirRecordError::Format(FormatError::Header(_)))));
        }
        let mapped = &mut page.0[..n];
        mapped.copy_from_slice(&bytes);
        let root = blaze_format::open::<ZirRecord>(mapped).map_err(test_error)?;
        let root_at = Verified::at(root);
        let record = Verified::get(root);
        let base = mapped.as_ptr().addr();
        let data = addr_of!(record.data).addr() - base;
        let column_fields = [addr_of!(record.flags).addr() - base, addr_of!(record.holes).addr() - base];
        let header = blaze_format::header(mapped).map_err(test_error)?;
        let header_base = addr_of!(header).addr();
        let view = ZirFlatView::open_verified(root).map_err(test_error)?;
        assert!(view == file.view());
        assert!(ZirFlatView::from_bytes(mapped).map_err(test_error)? == view);
        assert_eq!(view.item_name_text(0), "increment");
        assert_eq!(view.item_sig_hash, &*file.item_sig_hash);
        for column in [view.tags.as_ptr(), view.strings.as_ptr(), view.data.as_ptr().cast(),
            view.item_sig_hash.as_ptr().cast(), view.token_ranges.as_ptr().cast()]
        {
            assert!(mapped.as_ptr_range().contains(&column));
            assert_eq!(column.addr() & 7, 0);
        }
        let lines = view.line_starts.as_ptr().addr() - base;
        let source = view.strings.as_ptr().addr() - base;
        let kind = view.item_kind.as_ptr().addr() - base;
        let flags = view.flags.as_ptr().addr() - base;
        let token = view.tags.iter().position(|&tag| tag == ZirTag::Token.byte()).ok_or("token instruction")?;
        let item_flags_at = view.item_flags.as_ptr().addr() - base;
        for end in [0, blaze_format::HEADER_LEN - 1, n - 1] {
            assert!(matches!(ZirFlatView::from_bytes(&mapped[..end]),
                Err(ZirRecordError::Format(FormatError::Header(_)))));
        }
        mapped[root_at] ^= 1;
        assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("BZZIR01 magic"))));
        mapped.copy_from_slice(&bytes);
        mapped[addr_of!(header.schema).addr() - header_base] ^= 1;
        assert!(matches!(ZirFlatView::from_bytes(mapped),
            Err(ZirRecordError::Format(FormatError::Schema { .. }))));
        mapped.copy_from_slice(&bytes);
        // The envelope fixes byte order. A big-endian length must fail before the root walk.
        let len = addr_of!(header.len).addr() - header_base;
        mapped[len..len + 8].reverse();
        assert!(matches!(ZirFlatView::from_bytes(mapped),
            Err(ZirRecordError::Format(FormatError::Header(_)))));
        mapped.copy_from_slice(&bytes);
        let root_field = addr_of!(header.root).addr() - header_base;
        mapped[root_field..root_field + 8].fill(0xff);
        assert!(matches!(ZirFlatView::from_bytes(mapped),
            Err(ZirRecordError::Format(FormatError::OutOfBounds { .. }))));
        mapped.copy_from_slice(&bytes);
        mapped[source] ^= 1;
        assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("surface source digest"))));
        for (at, bad) in [(data, i32::MIN.to_le_bytes()), (data + 4, u32::MAX.to_le_bytes())] {
            mapped.copy_from_slice(&bytes);
            mapped[at..at + 4].copy_from_slice(&bad);
            assert!(matches!(ZirFlatView::from_bytes(mapped),
                Err(ZirRecordError::Format(FormatError::OutOfBounds { .. }))));
        }
        for start in [0u32, 1] {
            mapped.copy_from_slice(&bytes);
            mapped[lines + 4..lines + 8].copy_from_slice(&start.to_le_bytes());
            assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("line table"))));
        }
        // These offsets are individually in bounds but overlap, or refer to an empty column.
        for field in column_fields {
            mapped.copy_from_slice(&bytes);
            let relative = i32::try_from(blaze_format::HEADER_LEN).map_err(test_error)?
                - i32::try_from(field).map_err(test_error)?;
            mapped[field..field + 4].copy_from_slice(&relative.to_le_bytes());
            assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("ZIR column offset"))));
        }
        mapped.copy_from_slice(&bytes);
        mapped[kind + 1] = 1; // one item, then seven padding bytes
        assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("ZIR padding"))));
        mapped.copy_from_slice(&bytes);
        mapped[item_flags_at + 1] |= 0x80;
        assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("unknown item flags"))));
        mapped.copy_from_slice(&bytes);
        mapped[flags + token] |= inst_flags::MOVE;
        assert!(matches!(ZirFlatView::from_bytes(mapped), Err(ZirRecordError::Invalid("token instruction"))));
    }
    Ok(())
}

#[test]
fn parse_errors_own_their_messages() {
    let error = { ZirFile::parse("fn broken(") };
    assert!(matches!(&error, Err(ParseError::Syntax { .. })));
    let error = { ZirFile::parse("fn broken() { \"unterminated }") };
    assert!(matches!(&error, Err(ParseError::Syntax { .. })));
}

#[test]
fn native_entry_headers_preserve_bindings_and_outer_test_markers() -> Result<(), alloc::string::String> {
    let text = concat!(
        "fn main() {}",
        "#[blaze::test] fn foo() {}",
        "#[cfg_attr(a, blaze::test)] fn other() {}",
        "fn ordinary(#[blaze::test] arg: u32) {}",
        "struct S;",
    );
    {
        let eager = ZirFile::parse(text).map_err(test_error)?;
        let lazy = lower_file(text.as_bytes(), Edition::CURRENT, Extensions::NONE)
            .map_err(test_error)?;
        for file in [&eager, &lazy] {
            assert_eq!(file.view().outline().errors().count(), 0);
            assert_eq!(file.view().outline().source(), text);
            assert!(file.using_capabilities(ItemIdx(3)).is_some_and(|mut caps| caps.next().is_none()));
            assert!(file.using_capabilities(ItemIdx(4)).is_none());
            assert!(file.is_blaze_test(ItemIdx(1)));
            for idx in [0, 2, 3, 4, 5] {
                assert!(!file.is_blaze_test(ItemIdx(idx)));
            }
        }
        let malformed = ZirFile::parse("fn bad(alloc:, clock) {}");
        assert!(matches!(&malformed, Err(ParseError::Syntax { .. })));
    }
    Ok(())
}

#[test]
fn absolute_native_tests_are_inert_in_eager_and_lazy_lowering() -> Result<(), alloc::string::String> {
    let text = concat!(
        "#[::blaze::test] fn rooted() {}",
        "#[ /* a */ :: /* b */ blaze /* c */ :: // d\n test ] fn spaced() {}",
        "#[::blaze::test::other] fn longer() {}",
        "#[::other::test] fn foreign() {}",
        "#[::blaze::r#test] fn raw_member() {}",
        "#[::r#blaze::r#test] fn raw_path() {}",
        "#[blaze::r#test] fn relative() {}",
        "#[::blaze::r#test::other] fn raw_longer() {}",
    );
    {
        let eager = ZirFile::parse(text).map_err(test_error)?;
        let lazy = lower_file(text.as_bytes(), Edition::CURRENT, Extensions::NONE)
            .map_err(test_error)?;
        for file in [&eager, &lazy] {
            let outline = file.view().outline();
            assert_eq!(outline.errors().count(), 0);
            for idx in [ItemIdx(0), ItemIdx(1), ItemIdx(4), ItemIdx(5), ItemIdx(6)] {
                assert!(file.is_blaze_test(idx));
                let item = outline.item(idx).ok_or("missing native test")?;
                assert_eq!(item.metadata().blaze, blaze_flags::OTHER);
                assert_eq!(item.flags() & (item_flags::HAS_NON_INERT_ATTR | item_flags::HAS_MACRO_CALL), 0);
            }
            assert!(!file.is_blaze_test(ItemIdx(2)));
            assert!(!file.is_blaze_test(ItemIdx(3)));
            assert!(!file.is_blaze_test(ItemIdx(7)));
            assert_ne!(outline.item(ItemIdx(3)).ok_or("missing foreign test")?.flags()
                & item_flags::HAS_NON_INERT_ATTR, 0);
        }
    }
    Ok(())
}

#[test]
fn native_main_shorthand_exposes_canonical_type_spellings() -> Result<(), alloc::string::String> {
    check_native_signature(
        "fn main(alloc: Alloc, out: Out, cx: Cx, fs: Fs, net: Net, clock: Clock) {}",
        &[
            ("alloc", "Alloc"), ("out", "Out"), ("cx", "Cx"),
            ("fs", "Fs"), ("net", "Net"), ("clock", "Clock"),
        ],
    )
}




fn check_native_signature(text: &str, bindings: &[(&str, &str)]) -> Result<(), alloc::string::String> {
    let file = {
        lower_file(text.as_bytes(), Edition::CURRENT, Extensions::NONE)
    }.map_err(test_error)?;
    let sig = body::lower_signature(text, body::Edition::E2024, &mut TestCfg).map_err(test_error)?;
    let replay = file.lower_item_signature(0, &mut TestCfg).map_err(test_error)?;
    for view in [sig.view(), replay.view()] {
        assert!(view.diags.is_empty());
        let params = view.rows(view.list(body::head::PARAMS)).map_err(test_error)?;
        assert_eq!(params.len(), bindings.len());
        for (&row, &(expected, ty)) in params.iter().zip(bindings) {
            let param = body::Param::decode(row).map_err(test_error)?;
            let name = param.pat.ok_or("missing parameter binding")?;
            let body::Pat::Bind { name, .. } = view.pat(name).map_err(test_error)?
                else { return Err("expected a parameter binding".into()) };
            assert_eq!(view.name_text(name).map_err(test_error)?, expected);
            let body::TypeRef::Path(path) = view.ty(param.ty.ok_or("missing capability type")?).map_err(test_error)?
                else { return Err("expected a capability path".into()) };
            let path = view.path(path).map_err(test_error)?;
            let &[segment] = view.segments(path).map_err(test_error)?
                else { return Err("expected an unqualified path".into()) };
            let name = body::Segment::decode(segment).map_err(test_error)?.name.ok_or("missing type name")?;
            assert_eq!(view.name(name).map_err(test_error)?, body::Name::of(ty).0);
            assert_eq!(view.name_text(name).map_err(test_error)?, ty);
            assert_eq!(view.name_text_of(body::Name::of(ty)).map_err(test_error)?, Some(ty));
        }
    }
    let direct = body::lower_body(text, body::Edition::E2024, &mut TestCfg, &mut body::NoModule)
        .map_err(test_error)?;
    let loaded = file.lower_item_body(0, &mut TestCfg, &mut body::NoModule).map_err(test_error)?;
    for view in [direct.view(), loaded.view()] {
        assert!(view.diags.is_empty());
        assert_eq!(usize::try_from(view.list(body::head::PARAMS).len).map_err(test_error)?, bindings.len());
    }
    assert_eq!(direct.view().exprs, loaded.view().exprs);
    Ok(())
}

#[test]
fn mapped_outline_keeps_exact_rows_and_deferred_diagnostics() -> Result<(), alloc::string::String> {
    let text = "fn first() {} fn deferred() { let x = ; } fn last() {}";
    {
        let file = lower_file(text.as_bytes(), Edition::CURRENT, Extensions::NONE).map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        let outline = view.outline();
        assert!(outline.errors_exact().is_none());
        let diagnostics = outline.errors_with_bodies_exact().ok_or("deferred syntax error")?;
        let let_start = u32::try_from(text.find("let").ok_or("let statement")?).map_err(test_error)?;
        assert!(diagnostics.errors().iter().all(|error| {
            error.range.start >= let_start && !diagnostics.message(error).is_empty()
        }));
        assert!(outline.surface_items().any(|entry| entry.name == "last"));
        assert_eq!(outline.surface(), file.view().outline().surface());
        let exact_record = outline.to_file_items().ok_or("FileItems record bytes")?;
        assert!(bytes.as_ptr_range().contains(&exact_record.as_ptr()));
    }
    Ok(())
}

#[test]
fn outlines_lower_bodies_without_changing_parent_columns() -> Result<(), alloc::string::String> {
    {
        let file = lower_file(b"fn value(x: i64) -> i64 { x + 1 }", Edition::CURRENT, Extensions::NONE)
            .map_err(test_error)?;
        assert_eq!(file.item_count(), 1);
        assert_eq!(file.item_name_text(0), "value");
        assert_ne!(file.item_flags[0] & item_flags::LAZY_BODY, 0);
        let tags = file.tags.as_ptr();
        let hash = file.item_body_hash[0];
        let body = file.lower_body(ItemIdx(0)).map_err(test_error)?;
        assert!(body.file.tags.contains(&ZirTag::Binary.byte()));
        assert_eq!(file.tags.as_ptr(), tags);
        assert_eq!(file.item_body_hash[0], hash);
    }
    Ok(())
}

#[test]
fn deferred_expansion_body_preserves_token_provenance_and_holes() -> Result<(), alloc::string::String> {
    use blaze_expand::{HoleOf, TokenOrigin};
    use crate::Hole;

    {
        let text = "fn f() -> u32 { 0u32 }";
        let places = [
            (0, 2, 0), (3, 4, 1), (4, 5, 2), (5, 6, 3), (7, 8, 4),
            (8, 9, 5), (10, 13, 6), (14, 15, 7), (16, 20, 8), (21, 22, 9),
        ];
        let tokens = blaze_expand::lex(text, blaze_expand::Edition::E2021).map_err(test_error)?;
        assert_eq!(tokens.len(), places.len());
        let origins = places.iter().map(|&(_, _, index)| TokenOrigin::Def(index));
        let expansion = crate::expand::test_expansion(tokens, origins, Some(8));
        let mut scratch = OutlineScratch::new();
        let slab = ZirSlab::from_expansion(
            &expansion, Edition::Edition2021, Extensions::NONE, VerificationEnabled::Enabled,
            RenderedItems { text, columns: None, places: &places, scratch: &mut scratch },
        ).map_err(test_error)?;
        let replay = slab.view().lower_item_body(0, &mut TestCfg, &mut body::NoModule)
            .map_err(test_error)?;
        assert_eq!(replay.view().verification(), VerificationEnabled::Enabled);
        let body = slab.file.lower_body(ItemIdx(0)).map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&body.file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert_eq!(view.verification, VerificationEnabled::Enabled);
        assert_eq!(view.raw_token_text(1), "0u32");
        assert_eq!(view.holes, &[Hole::new(1, HoleOf::Line)]);
        assert_eq!(view.token_input(1), Some(RangeU32 { start: 8, end: 9 }));
        assert_eq!(view.token_context(1), slab.view().input_token_context(8));
        assert_eq!(view.origin_map[8].token_origin(), Some(TokenOrigin::Def(8)));
    }
    Ok(())
}

#[test]
fn records_refuse_empty_lazy_body_token_ranges() -> Result<(), alloc::string::String> {
    {
        let mut file = lower_file(b"fn f() {}", Edition::CURRENT, Extensions::NONE).map_err(test_error)?;
        let lazy = usize::try_from(file.item_body_range[0].start).map_err(test_error)?;
        file.inst_tokens[lazy + 1].end = file.inst_tokens[lazy + 1].start;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("deferred token row"))));
    }
    Ok(())
}

#[test]
fn macro_doc_comments_affect_bodies_and_exported_signatures() -> Result<(), alloc::string::String> {
    {
        for (old, new, exported) in [
            ("d!(/**old*/);", "d!(/**new*/);", true),
            ("d!(/// old\n);", "d!(/// new\n);", true),
            ("fn f() { d!(/**old*/); }", "fn f() { d!(/**new*/); }", false),
            ("#[inline] fn f() { d!(/**old*/); }", "#[inline] fn f() { d!(/**new*/); }", true),
            ("fn f<T>() { d![{()} /*!old*/]; }", "fn f<T>() { d![{()} /*!new*/]; }", true),
            ("fn f() { macro_rules! d { () => { /**old*/ }; } }", "fn f() { macro_rules! d { () => { /**new*/ }; } }", false),
        ] {
            let a = ZirFile::parse(old).map_err(test_error)?;
            let b = ZirFile::parse(new).map_err(test_error)?;
            assert_ne!(a.item_body_hash[0], b.item_body_hash[0], "{old}");
            assert_eq!(a.item_sig_hash[0] != b.item_sig_hash[0], exported, "{old}");
        }
        let a = ZirFile::parse("#[d(/**old*/)] fn f() {}").map_err(test_error)?;
        let b = ZirFile::parse("#[d(/**new*/)] fn f() {}").map_err(test_error)?;
        assert_ne!(a.item_sig_hash[0], b.item_sig_hash[0]);
        let a = ZirFile::parse("d!(/* old */);").map_err(test_error)?;
        let b = ZirFile::parse("d!(/* new */);").map_err(test_error)?;
        assert_eq!(a.item_sig_hash[0], b.item_sig_hash[0]);
        assert_eq!(a.item_body_hash[0], b.item_body_hash[0]);
    }
    Ok(())
}

#[test]
fn fragment_hash_tracks_doc_comments_only_inside_macro_delimiters() {
    let hash = |text: &str| fingerprint::normalized_token_hash(text, Edition::CURRENT, "test");
    assert_ne!(hash("d!(/**old*/)"), hash("d!(/**new*/)"));
    assert_ne!(hash("macro_rules! d { () => { /**old*/ }; }"), hash("macro_rules! d { () => { /**new*/ }; }"));
    assert_ne!(hash("#[d(/**old*/)]"), hash("#[d(/**new*/)]"));
    assert_ne!(hash("d!{[()] //! old\n}"), hash("d!{[()] //! new\n}"));
    assert_eq!(hash("d!{[()]} /**old*/"), hash("d!{[()]} /**new*/"));
    assert_eq!(hash("!(/**old*/)"), hash("!(/**new*/)"));
    assert_eq!(hash("d!(/* old */)"), hash("d!(/* new */)"));
}

#[test]
fn sibling_hashes_ignore_trivia_and_unrelated_items() -> Result<(), alloc::string::String> {
    {
        let a = ZirFile::parse("fn value(x: i64) -> i64 { x + 1 }").map_err(test_error)?;
        let b = ZirFile::parse("fn other() {}\nfn value ( x : i64 ) -> i64 { /* comment */ x + 1 }")
            .map_err(test_error)?;
        assert_eq!(a.item_sig_hash[0], b.item_sig_hash[1]);
        assert_eq!(a.item_body_hash[0], b.item_body_hash[1]);
        assert_eq!(a.item_disambig[0], b.item_disambig[1]);
    }
    Ok(())
}

#[test]
fn item_attributes_are_structured_and_borrowed_after_round_trip() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse(r#"
            #[repr(C, align(0x20), packed(2))]
            struct Packet { #[blaze::capability] value: u64 }
            #[repr(transparent)] struct Handle(u64);
            #[repr(u16)] enum Tag { First, Last }
            #[repr(soa, wire)] struct Columns { value: u32 }
            #[blaze::pure] #[blaze::noalloc] fn value() -> i64 { 7 }
        "#).map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        assert!(bytes.as_ptr_range().contains(&view.item_metadata.as_ptr().cast::<u8>()));
        assert!(view == file.view());
        for item in 0..file.item_count() {
            assert_eq!(view.item_metadata(item), file.item_metadata(item));
            let metadata = view.item_metadata(item);
            match view.item_name_text(item) {
                "Packet" => {
                    assert_eq!(metadata.repr, ReprMetadata { flags: repr_flags::C, align: 32, packed: 2 });
                }
                "Handle" => assert_eq!(metadata.repr.flags, repr_flags::TRANSPARENT),
                "Tag" => assert_eq!(metadata.repr.flags, repr_flags::U16),
                "Columns" => assert_eq!(metadata.repr.flags, repr_flags::SOA | repr_flags::WIRE),
                "value" if file.item_kind[item] == ItemKind::Fn.byte() => {
                    assert_eq!(metadata.blaze, blaze_flags::PURE | blaze_flags::NOALLOC);
                    let inst = usize::try_from(file.item_sig_range[item].start).map_err(test_error)?;
                    assert_ne!(file.flags[inst] & inst_flags::PURE, 0);
                }
                "value" if file.item_parent[item] == 0 => {
                    assert_eq!(metadata.blaze, blaze_flags::CAPABILITY);
                    assert_eq!(metadata.repr, ReprMetadata::default());
                }
                _ => assert_eq!(metadata, ItemMetadata::default()),
            }
            assert_eq!(file.item_flags[item] & item_flags::HAS_NON_INERT_ATTR, 0);
        }
    }
    Ok(())
}

#[test]
fn inner_attributes_belong_to_the_list_owner() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse(r#"
            #[blaze::reflect] trait T { #![blaze::linear] fn f(); }
            impl T for S { #![blaze::sans_io] #[blaze::pure] fn f() {} }
            unsafe extern "C" { #![blaze::noalloc] fn g(); }
        "#).map_err(test_error)?;
        let expected = [
            blaze_flags::REFLECT | blaze_flags::LINEAR, 0,
            blaze_flags::SANS_IO, blaze_flags::PURE,
            blaze_flags::NOALLOC, 0,
        ];
        assert_eq!(file.item_count(), expected.len());
        for (item, flags) in expected.into_iter().enumerate() {
            assert_eq!(file.item_metadata(item).blaze, flags, "item {item}");
        }
    }
    Ok(())
}

#[test]
fn metadata_does_not_read_nested_or_conditional_attributes() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse(r#"
            #[cfg_attr(any(), repr(C), blaze::pure)]
            #[doc = "repr(transparent) blaze::linear"]
            struct Outer { #[repr(align(8))] value: u32 }
            fn outer() { #[blaze::pure] fn inner() {} }
            #[foreign::pure] fn foreign() {}
            #[repr::custom] struct Foreign;
            #[blaze::future(payload = "exact spelling")]
            struct Future;
        "#).map_err(test_error)?;
        for item in 0..file.item_count() {
            let metadata = file.item_metadata(item);
            match file.item_name_text(item) {
                "value" => assert_eq!(metadata.repr.align, 8),
                "inner" => assert_eq!(metadata.blaze, blaze_flags::PURE),
                "Future" => assert_eq!(metadata.blaze, blaze_flags::OTHER),
                _ => assert_eq!(metadata, ItemMetadata::default()),
            }
        }
        assert!(file.tags.contains(&ZirTag::CfgGate.byte()));
        assert_eq!(file.tags.iter().filter(|&&t| t == ZirTag::MacroCall.byte()).count(), 2);
        let view = file.view();
        let future = file.tags.iter().enumerate().find(|&(i, &t)|
            t == ZirTag::Attr.byte() && file.inst_tokens[i].as_range().any(|token|
                view.raw_token_text(token) == "future")).ok_or("future attribute row")?.0;
        let span = view.file_span(ZirInst(u32::try_from(future).map_err(test_error)?));
        let lo = usize::try_from(span.lo).map_err(test_error)?;
        let hi = usize::try_from(span.hi).map_err(test_error)?;
        assert_eq!(&file.strings[lo..hi],
            b"#[blaze::future(payload = \"exact spelling\")]");
    }
    Ok(())
}

#[test]
fn repr_hints_retain_unknown_and_conflicting_syntax() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse(r#"
            #[repr(Rust, simd, i8, i16, i32, i64, i128, isize,
                   u8, u16, u32, u64, u128, usize)] struct Hints;
            #[repr(packed)] struct Packed;
            #[repr(align(0b1_000), align(0o20))] struct Conflict;
            #[repr(custom(C, align(64)), packed(3), align(4294967296))] struct Unknown;
        "#).map_err(test_error)?;
        assert_eq!(file.item_metadata(0).repr.flags,
            repr_flags::RUST | repr_flags::SIMD | repr_flags::I8 | repr_flags::I16 |
            repr_flags::I32 | repr_flags::I64 | repr_flags::I128 | repr_flags::ISIZE |
            repr_flags::U8 | repr_flags::U16 | repr_flags::U32 | repr_flags::U64 |
            repr_flags::U128 | repr_flags::USIZE);
        assert_eq!(file.item_metadata(1).repr.packed, 1);
        assert_eq!(file.item_metadata(2).repr,
            ReprMetadata { flags: repr_flags::OTHER, align: 16, packed: 0 });
        assert_eq!(file.item_metadata(3).repr,
            ReprMetadata { flags: repr_flags::OTHER, align: 0, packed: 0 });
        file.view().validate().map_err(test_error)?;
    }
    Ok(())
}

#[test]
fn repr_syntax_hints_round_trip_before_layout_validation() -> Result<(), alloc::string::String> {
    {
        let file = ZirFile::parse(r#"
            #[repr(wire)] struct Bare;
            #[repr(wire(v1))] struct Versioned;
            #[repr(align(1073741824))] struct Aligned;
            #[repr(packed(1073741824))] struct Packed;
            #[repr(wire)] #[repr(wire(v1))] struct Mixed;
            #[repr(packed(4))] #[repr(packed(2))] struct Repeated;
        "#).map_err(test_error)?;
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        let view = ZirView::read(&bytes).map_err(test_error)?;
        use repr_flags::{OTHER, WIRE};
        let expected = [
            (WIRE, 0, 0), (OTHER, 0, 0), (0, 1 << 30, 0), (0, 0, 1 << 30),
            (WIRE | OTHER, 0, 0), (OTHER, 0, 4),
        ];
        assert_eq!(file.item_count(), expected.len());
        for (i, (flags, align, packed)) in expected.into_iter().enumerate() {
            let hint = ReprMetadata { flags, align, packed };
            assert_eq!(file.item_metadata(i).repr, hint, "{}", file.item_name_text(i));
            assert_eq!(view.item_metadata(i).repr, hint, "{}", view.item_name_text(i));
        }
    }
    Ok(())
}

#[test]
fn metadata_and_digests_are_invariant_under_trivia_siblings_and_outlining() -> Result<(), alloc::string::String> {
    {
        let source = "#[repr(C, align(16))] struct S(u64); #[blaze::pure] fn value() -> i64 { 7 }";
        let eager = ZirFile::parse(source).map_err(test_error)?;
        let outline = lower_file(source.as_bytes(), Edition::CURRENT, Extensions::NONE).map_err(test_error)?;
        assert_eq!(&*eager.item_metadata, &*outline.item_metadata);
        assert_eq!(&*eager.item_sig_hash, &*outline.item_sig_hash);
        assert_eq!(&*eager.item_body_hash, &*outline.item_body_hash);
        let shifted = ZirFile::parse("fn unrelated() {}\n#[repr ( C , align (16) )] /* comment */ struct S (u64); #[blaze :: pure] fn value () -> i64 { /* comment */ 7 }")
            .map_err(test_error)?;
        for item in 0..eager.item_count() {
            assert_eq!(eager.item_metadata(item), shifted.item_metadata(item + 1));
            assert_eq!(eager.item_sig_hash[item], shifted.item_sig_hash[item + 1]);
            assert_eq!(eager.item_body_hash[item], shifted.item_body_hash[item + 1]);
        }
        let changed = ZirFile::parse("struct S(u64); #[blaze::noalloc] fn value() -> i64 { 7 }")
            .map_err(test_error)?;
        let function = eager.item_count() - 1;
        assert_ne!(eager.item_sig_hash[function], changed.item_sig_hash[function]);
        assert_eq!(eager.item_body_hash[function], changed.item_body_hash[function]);
    }
    Ok(())
}

#[test]
fn records_refuse_invalid_metadata_columns_and_values() -> Result<(), alloc::string::String> {
    {
        let mut file = ZirFile::parse("struct S;").map_err(test_error)?;
        let invalid = [
            ItemMetadata { repr: ReprMetadata { flags: !repr_flags::ALL, align: 0, packed: 0 }, blaze: 0 },
            ItemMetadata { repr: ReprMetadata::default(), blaze: !blaze_flags::ALL },
            ItemMetadata { repr: ReprMetadata { flags: 0, align: 3, packed: 0 }, blaze: 0 },
            ItemMetadata { repr: ReprMetadata { flags: 0, align: 0, packed: 3 }, blaze: 0 },
        ];
        for metadata in invalid {
            file.item_metadata[0] = metadata;
            let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
            assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid(_))));
        }
        file.item_metadata.clear();
        let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
        assert!(matches!(ZirView::read(&bytes), Err(ZirRecordError::Invalid("unequal item columns"))));
    }
    Ok(())
}

/// Keep the ZIR corpus gate independent of AIR admission and its dependencies.
/// Every real source must retain its metadata and normalized hashes after both
/// publication and an unrelated source edit.
fn corpus_records_and_digests(name: &str, min_files: usize) -> Result<(), alloc::string::String> {
    {
        let cwd = std::env::current_dir().map_err(test_error)?;
        let root = cwd.ancestors()
            .find(|path| path.join("crates/blaze-zir/Cargo.toml").is_file())
            .ok_or("locate corpus workspace")?;
        let mut pending = alloc::vec::Vec::new();
        pending.push(root.join("crates").join(name));
        let mut paths = alloc::vec::Vec::new();
        while let Some(directory) = pending.pop() {
            let entries = std::fs::read_dir(&directory)
                .map_err(|why| std::format!("{}: {why}", directory.display()))?;
            for entry in entries {
                let entry = entry.map_err(test_error)?;
                let kind = entry.file_type().map_err(test_error)?;
                if kind.is_dir() {
                    pending.push(entry.path());
                } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "rs") {
                    paths.push(entry.path());
                }
            }
        }
        paths.as_mut_slice().sort_unstable();
        assert!(paths.len() >= min_files, "{name}: expected at least {min_files} sources, got {}", paths.len());
        for path in paths.as_slice() {
            let source = std::fs::read_to_string(path)
                .map_err(|why| std::format!("{}: {why}", path.display()))?;
            let file = ZirFile::parse(&source).map_err(|why| std::format!("{}: {why:?}", path.display()))?;
            let bytes = blaze_format::to_bytes(&file, blaze_format::Own);
            let view = ZirView::read(&bytes).map_err(|why| std::format!("{}: {why:?}", path.display()))?;
            assert!(view == file.view(), "{}: record drift", path.display());
            let edited = std::format!("// shifted source\n{source}\nconst __ZIR_METADATA_PROBE: () = ();\n");
            let shifted = ZirFile::parse(&edited).map_err(|why| std::format!("edited {}: {why:?}", path.display()))?;
            let count = file.item_count();
            assert_eq!(shifted.item_count(), count + 1, "{}", path.display());
            assert_eq!(&shifted.item_sig_hash[..count], view.item_sig_hash, "{}", path.display());
            assert_eq!(&shifted.item_body_hash[..count], view.item_body_hash, "{}", path.display());
            assert_eq!(&shifted.item_metadata[..count], view.item_metadata, "{}", path.display());
        }
        std::println!("{name}: {} sources passed ZIR metadata, record and digest checks", paths.len());
    }
    Ok(())
}

#[test]
fn cas_corpus_records_and_digests() -> Result<(), alloc::string::String> {
    corpus_records_and_digests("blaze-cas", 47)?;
    Ok(())
}

#[test]
fn std_corpus_records_and_digests() -> Result<(), alloc::string::String> {
    corpus_records_and_digests("blaze-std", 426)?;
    Ok(())
}

#[test]
fn core_corpus_records_and_digests() -> Result<(), alloc::string::String> {
    corpus_records_and_digests("blaze-core", 150)?;
    Ok(())
}

#[test]
fn lir_corpus_records_and_digests() -> Result<(), alloc::string::String> {
    corpus_records_and_digests("blaze-lir", 1)?;
    Ok(())
}

mod effects {
    use super::{Extensions, TestCfg, test_error};
    use crate::body::{Edition, head, lower_signature_with_extensions};
    use alloc::string::String;

    #[test]
    fn result_error_requires_a_function_signature() -> Result<(), String> {
        use crate::{FnResultError, body::lower_type_text};

        let ty = lower_type_text("Result<Config, _>", Edition::E2024, &mut TestCfg)
            .map_err(test_error)?;
        let alias = lower_signature_with_extensions(
            "type Out = Result<Config, _>;", Edition::E2024, Extensions::BLAZE_2027, &mut TestCfg,
        ).map_err(test_error)?;
        for view in [ty.view(), alias.view()] {
            assert!(view.diags.is_empty(), "{:?}", view.diags);
            assert!(view.head_opt(head::TY).is_some());
            assert_eq!(view.fn_result_error().map_err(test_error)?, FnResultError::NotResult);
        }
        Ok(())
    }

    #[test]
    fn result_error_and_effects_survive_signature_replay() -> Result<(), String> {
        use crate::{FnResultError, lower_file};

        let ext = Extensions::BLAZE_2027;
        let inferred = Some(("Config", "_"));
        for (ret, expected) in [
            ("-> Result<Config, _>", inferred),
            ("-> core::result::Result<Config, _>", inferred),
            ("-> std::result::Result<Config, _>", inferred),
            ("-> std::Result<Config, _>", None),
            ("-> std /* . */ :: /* . */ Result<Config, _>", None),
            ("-> core::other::Result<Config, _>", None),
            ("-> core::result::Other<Config, _>", None),
            ("-> core::result::Result<Config, _>", inferred),
            ("-> ::std::Result<Config, _>", None),
            ("-> ::std::result::Result<Config, _>", inferred),
            ("-> ::r#core::r#result::r#Result<Config, _>", inferred),
            ("-> Result<Config, IoErr>", Some(("Config", "IoErr"))),
            ("-> Result<Config, Vec<_>>", Some(("Config", "Vec<_>"))),
            ("-> Result<_, IoErr>", Some(("_", "IoErr"))),
            ("-> Config", None),
            ("-> Option<_>", None),
            ("-> Other<Config, _>", None),
            ("-> Vec<Result<Config, _>>", None),
            ("-> Result<Config>", None),
            ("-> Result<Config, _, IoErr>", None),
            ("-> Result<'static, _>", None),
            ("-> Result<Config, 3>", None),
            ("-> ::Result<Config, _>", None),
            ("-> core::Result<Config, _>", None),
            ("-> std::other::Result<Config, _>", None),
            ("-> crate::std::Result<Config, _>", None),
            ("-> other::core::result::Result<Config, _>", None),
            ("-> other<T>::Result<Config, _>", None),
            ("-> (Config, _)", None),
            ("-> ()", None),
            ("", None),
        ] {
            let src = std::format!("fn f() {ret} {{ todo!() }}");
            let direct = lower_signature_with_extensions(
                &src, Edition::E2024, ext, &mut TestCfg,
            ).map_err(test_error)?;
            let file = {
                lower_file(src.as_bytes(), crate::Edition::CURRENT, ext)
            }.map_err(test_error)?;
            assert_eq!(file.view().outline().errors().count(), 0, "{src}");
            let replay = file.lower_item_signature(0, &mut TestCfg).map_err(test_error)?;
            for view in [direct.view(), replay.view()] {
                assert!(view.diags.is_empty(), "{src}: {:?}", view.diags);
                assert!(view.fn_effect_row().map_err(test_error)?.is_none(), "{src}");
                let result = view.fn_result_error().map_err(test_error)?;
                assert_eq!(result.is_inferred(), expected == inferred, "{src}");
                assert!(!result.is_explicit_union(), "{src}");
                let written = |id| {
                    let range = view.type_range(id).map_err(test_error)?;
                    view.text_at(range).map_err(test_error)
                };
                let args = match result {
                    FnResultError::NotResult => None,
                    FnResultError::Inferred { ok, err }
                    | FnResultError::ExplicitUnion { ok, err }
                    | FnResultError::Explicit { ok, err } => Some((written(ok)?, written(err)?)),
                };
                assert_eq!(args, expected, "{src}");
            }
        }
        Ok(())
    }

}

#[test]
fn errdefer_and_delegation_lower_cleanly_in_zir() -> Result<(), alloc::string::String> {
    // `errdefer` emits `Stmt::Let` + `Stmt::Expr(Expr::Defer(..))` directly inside the block's
    //    statement list, plus `Try::branch` disarming on `Ok`/`Some` returns and root tail.
    let errdefer_src = "fn load() -> Result<i32, ()> { errdefer { cleanup(); } if fail() { return Err(()); } Ok(1) }";
    let errdefer_body = body::lower_body(errdefer_src, body::Edition::E2024, &mut TestCfg, &mut body::NoModule)
        .map_err(test_error)?;
    let dv = errdefer_body.view();
    assert!(dv.diags.is_empty(), "errdefer diags: {:?}", dv.diags);
    assert!(dv.unhandled.is_empty(), "errdefer unhandled: {:?}", dv.unhandled);
    let root = body::ExprId(dv.head_opt(body::head::ROOT).ok_or("missing root expr")?);
    let body::Expr::Block { stmts: root_stmts, .. } = dv.expr(root).map_err(test_error)? else {
        return Err("expected root block".into());
    };
    let root_stmt_ids = dv.ids(root_stmts).map_err(test_error)?;
    let mut saw_let = false;
    let mut saw_defer_stmt = false;
    for &sid in root_stmt_ids {
        match dv.stmt(body::StmtId(sid)).map_err(test_error)? {
            body::Stmt::Let { .. } => saw_let = true,
            body::Stmt::Expr { expr, .. } => {
                saw_defer_stmt |= matches!(dv.expr(expr).map_err(test_error)?, body::Expr::Defer(_));
            }
            body::Stmt::Item { .. } => {}
        }
    }
    assert!(saw_let && saw_defer_stmt, "errdefer must place both armed-flag let and Expr::Defer in root block stmts");
    assert!(dv.langs & body::LangItem::TryTraitBranch.bit() != 0, "errdefer return/tail must check Try::branch");
    assert!(dv.langs & body::LangItem::TryTraitFromOutput.bit() != 0, "errdefer ok path must use Try::from_output");
    assert!(dv.langs & body::LangItem::TryTraitFromResidual.bit() != 0, "errdefer err path must use FromResidual");

    // Trait delegation signature stores `delegate_expr` in `head::DELEGATE`.
    let del_src = "impl Greeter for Wrapper by self.inner;";
    let del_sig = body::lower_signature(del_src, body::Edition::E2024, &mut TestCfg)
        .map_err(test_error)?;
    let sv = del_sig.view();
    assert!(sv.diags.is_empty(), "delegated impl diags: {:?}", sv.diags);
    assert_eq!(sv.delegate_expr(), Some("self.inner"));
    Ok(())
}

#[test]
fn impl_header_stops_at_the_outer_angle_only() -> Result<(), alloc::string::String> {
    let edition = blaze_surface::Edition::E2024;
    let text = "impl<'a, #[attr(x => y)] F: Fn(&'a T) -> A<B<T>>, T, const N: usize = { 4 >> 1 },> const Trait<F> for S<T, N> where T: Copy";
    let header = { impl_header(text, edition) }.map_err(test_error)?;
    assert_eq!(header.params.as_slice(), &["F", "T", "N"]);
    assert_eq!(header.flags, blaze_surface::ImplFlags::CONST);
    assert_eq!(header.trait_, Some("Trait<F>"));
    assert_eq!(header.self_ty, "S<T, N>");
    for (bad, expected) in [
        ("impl<T: Fn() -> A<T>", HeaderError::Unclosed),
        ("impl<T)> S", HeaderError::Lex),
        ("impl<#[a(>] T> S", HeaderError::Unclosed),
    ] {
        let result = { impl_header(bad, edition) };
        assert_eq!(result.err(), Some(expected), "{bad}");
    }
    Ok(())
}

#[test]
fn input_mark_preserves_nested_call_order_and_ends() -> Result<(), alloc::string::String> {
    use blaze_surface::{PathKind, Range};
    use body_paths::{InputMark, input_mark};

    let call = |end: u32| nested::NestedCall {
        block: 0,
        path: Range::new(0, 1),
        range: Range::new(0, end),
        expr: false,
        attrs: Range::new(0, 0),
        elem_attrs: Range::new(0, 0),
    };
    let depth = 128u32;
    let repeats = usize::try_from(depth).map_err(test_error)?;
    let text = std::format!("m!({}::a::b![fn f()]{} )", "n!(".repeat(repeats), ")".repeat(repeats));
    let len = u32::try_from(text.len()).map_err(test_error)?;
    let mut seen = 0u32;
    let mark = input_mark(&text, &call(len), &mut |path, range| {
        let start = 3 + 3 * seen;
        let end = len - 2 - seen;
        assert_eq!(range, Range::new(start, end));
        if seen == depth {
            assert_eq!(path.kind, PathKind::Abs);
            assert_eq!(path.segments(), &["a", "b"]);
        } else {
            assert_eq!(path.segments(), &["n"]);
        }
        seen += 1;
        true
    });
    assert_eq!(seen, depth + 1);
    assert_eq!(mark, Some(InputMark::ItemWord("fn")));

    let broken = "m!(a![b!{x]  ";
    let broken_len = u32::try_from(broken.len()).map_err(test_error)?;
    let mark = input_mark(broken, &call(broken_len), &mut |path, range| {
        if path.segments() == &["a"] {
            assert_eq!(range, Range::new(3, broken_len));
            true
        } else {
            false
        }
    });
    assert_eq!(mark, Some(InputMark::Call(Range::new(6, 11))));
    Ok(())
}

#[test]
fn cfg_unescapes_string_values_and_refuses_malformed_raw_literals_without_panicking() -> Result<(), alloc::string::String> {
    struct MatchMacos {
        saw_macos: bool,
        calls: u32,
    }
    impl body::Cfg for MatchMacos {
        fn atom(&mut self, name: &str, value: Option<&str>) -> body::CfgAnswer {
            self.calls += 1;
            if name == "target_os" && value == Some("macos") {
                self.saw_macos = true;
                body::CfgAnswer::Yes
            } else {
                body::CfgAnswer::No
            }
        }
    }


    // 1. Escaped string literal in #[cfg(target_os = "\x6dacos")] must decode to "macos"
    //    and keep the guarded `return 1;` statement.
    let mut cfg = MatchMacos { saw_macos: false, calls: 0 };
    let escaped_src = "fn f() -> u8 { #[cfg(target_os = \"\\x6dacos\")] return 1; 2 }";
    let escaped_body = body::lower_body(escaped_src, body::Edition::E2024, &mut cfg, &mut body::NoModule)
        .map_err(test_error)?;
    assert!(cfg.saw_macos, "cfg predicate must receive unescaped value \"macos\"");
    let ev = escaped_body.view();
    assert!(ev.diags.is_empty(), "escaped cfg diags: {:?}", ev.diags);
    let has_return = ev.exprs.iter().any(|&node| {
        matches!(body::Expr::decode(node), Ok(body::Expr::Return { .. }))
    });
    assert!(has_return, "guarded return statement must survive escaped cfg predicate");

    // 2. Malformed raw string with non-ASCII suffix (`r""é`) must neither panic on UTF-8
    //    boundary slicing nor query `cfg.atom` with bogus raw bytes.
    let mut bad_cfg = MatchMacos { saw_macos: false, calls: 0 };
    let bad_cfg_src = "fn f() { #[cfg(feature = r\"\"é)] let _ = 1; }";
    let bad_cfg_body = body::lower_body(bad_cfg_src, body::Edition::E2024, &mut bad_cfg, &mut body::NoModule)
        .map_err(test_error)?;
    assert_eq!(bad_cfg.calls, 0, "malformed raw cfg string must not invoke cfg.atom");
    assert!(!bad_cfg_body.view().diags.is_empty(), "malformed raw cfg string must emit a syntax diagnostic");

    // 3. Malformed raw string in `format_args!(r""é)` must also refuse without UTF-8 panic.
    let bad_fmt_src = "fn f() { let _ = format_args!(r\"\"é); }";
    let _bad_fmt_body = body::lower_body(bad_fmt_src, body::Edition::E2024, &mut TestCfg, &mut body::NoModule)
        .map_err(test_error)?;

    // 4. Raw byte string length must reject suffixed raw literals instead of slicing unchecked.
    assert_eq!(body::lit::lit_of(parser::SyntaxKind::BYTE_STRING, "br#\"ab\"#"), Some(body::Lit::ByteStr(2)));
    assert_eq!(body::lit::lit_of(parser::SyntaxKind::BYTE_STRING, "br\"\"foo"), None);
    assert_eq!(body::lit::lit_of(parser::SyntaxKind::BYTE_STRING, "br\"\"é"), None);
    Ok(())
}

fn test_error(e: impl core::fmt::Debug) -> alloc::string::String {
    std::format!("{e:?}")
}

fn check_replayed_body(
    src: &str,
    check: impl Fn(body::ZirBodyView<'_>) -> Result<(), alloc::string::String>,
) -> Result<(), alloc::string::String> {
    let ext = Extensions::BLAZE_2027;
    let direct = body::lower_body_with_extensions(
        src, body::Edition::E2024, ext, &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    let file = {
        lower_file(src.as_bytes(), Edition::CURRENT, ext)
    }.map_err(test_error)?;
    assert_eq!(file.view().outline().errors().count(), 0, "{src}");
    let replay = file.lower_item_body(0, &mut TestCfg, &mut body::NoModule)
        .map_err(test_error)?;
    for view in [direct.view(), replay.view()] {
        assert!(view.diags.is_empty(), "{src}: {:?}", view.diags);
        assert!(view.body().is_some(), "{src}");
        check(view)?;
    }
    Ok(())
}

#[test]
fn bare_pattern_paths_decode_every_segment() -> Result<(), alloc::string::String> {
    use body::{Pat, Segment, ValueName, ValueNames};

    struct Answer(ValueName);
    impl ValueNames for Answer {
        fn value_name(&mut self, name: &str) -> ValueName {
            assert_eq!(name, "K");
            self.0
        }
    }

    for kind in [ValueName::Const, ValueName::UnitStruct, ValueName::UnitVariant] {
        let lowered = body::lower_body(
            "fn f() { match x { K => 1 } }", body::Edition::E2024, &mut TestCfg, &mut Answer(kind),
        ).map_err(test_error)?;
        let view = lowered.view();
        assert!(view.diags.is_empty(), "{:?}", view.diags);
        let &[pat] = view.pats else { return Err("expected one bare pattern".into()) };
        let Pat::Path(id) = Pat::decode(pat).map_err(test_error)? else { return Err("expected path".into()) };
        let path = view.path(id).map_err(test_error)?;
        let &[row] = view.segments(path).map_err(test_error)? else { return Err("expected one segment".into()) };
        let name = Segment::decode(row).map_err(test_error)?.name.ok_or("missing segment name")?;
        assert_eq!(view.name_text(name).map_err(test_error)?, "K");
        assert_eq!(view.callable_path_effect_row(row).map_err(test_error)?, None);
    }
    Ok(())
}




#[test]
fn boolean_is_matches_are_reachable_and_postordered() -> Result<(), alloc::string::String> {
    use body::{Arm, BinOp, Expr, Stmt, StmtId, UnOp};

    for src in [
        "fn f() { if x is Some(v) || ready {} }",
        "fn f() { if !(x is Some(v)) {} }",
        "fn f() { let ok = x is Some(v); }",
        "fn f() { let ok = x is E::A != flag; }",
        "fn f() { let ok = x is Foo != bar; }",
    ] {
        check_replayed_body(src, |view| {
            let (root, _) = view.body().ok_or("missing body")?;
            let Expr::Block { stmts, tail, .. } = view.expr(root).map_err(test_error)? else { return Err(src.into()) };
            let mut seen = alloc::vec::Vec::new();
            seen.push(root);
            let operand = if let Some(id) = tail {
                let Expr::If { cond, then, else_: None } = view.expr(id).map_err(test_error)? else { return Err(src.into()) };
                seen.extend([id, then]);
                cond
            } else {
                let &[stmt] = view.ids(stmts).map_err(test_error)? else { return Err(src.into()) };
                let Stmt::Let { init: Some(init), .. } = view.stmt(StmtId(stmt)).map_err(test_error)?
                    else { return Err(src.into()) };
                init
            };
            let id = if src.contains("!=") || src.contains("||") {
                let Expr::Binary { op, lhs, rhs } = view.expr(operand).map_err(test_error)? else { return Err(src.into()) };
                assert_eq!(op, if src.contains("!=") { BinOp::Ne } else { BinOp::Or });
                seen.extend([operand, rhs]);
                lhs
            } else if src.contains("!(") {
                let Expr::Unary { op: UnOp::Not, operand: paren } = view.expr(operand).map_err(test_error)?
                    else { return Err(src.into()) };
                let Expr::Paren(inner) = view.expr(paren).map_err(test_error)? else { return Err(src.into()) };
                seen.extend([operand, paren]);
                inner
            } else {
                operand
            };
            let Expr::Match { scrutinee, arms, .. } = view.expr(id).map_err(test_error)? else { return Err(src.into()) };
            assert!(view.is_pattern_expr(id).is_some(), "{src}");
            assert!(scrutinee.0 < id.0);
            seen.extend([id, scrutinee]);
            let &[yes, no] = view.rows(arms).map_err(test_error)? else { return Err(src.into()) };
            for row in [yes, no] {
                let arm = Arm::decode(row).map_err(test_error)?;
                assert!(arm.body.0 < id.0);
                seen.push(arm.body);
            }
            seen.sort_unstable_by_key(|id| id.0);
            assert_eq!(seen.len(), view.exprs.len(), "{src}");
            for (index, id) in seen.into_iter().enumerate() {
                assert_eq!(id.ix(), index, "{src}");
            }
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn nested_pattern_guards_emit_no_expressions_or_bindings() -> Result<(), alloc::string::String> {
    use body::{DiagKind, Expr, ExprId, Lit, Stmt, StmtId};

    let src = "fn f() { let (a if x is Some(v), b) = (v, 2); }";
    check_replayed_body(src, |view| {
        let (root, _) = view.body().ok_or("missing body")?;
        let Expr::Block { stmts, .. } = view.expr(root).map_err(test_error)? else { return Err(src.into()) };
        let &[stmt] = view.ids(stmts).map_err(test_error)? else { return Err(src.into()) };
        let Stmt::Let { init: Some(init), .. } = view.stmt(StmtId(stmt)).map_err(test_error)?
            else { return Err(src.into()) };
        let Expr::Tuple { elems } = view.expr(init).map_err(test_error)? else { return Err(src.into()) };
        let &[read, two] = view.ids(elems).map_err(test_error)? else { return Err(src.into()) };
        assert!(matches!(view.expr(ExprId(read)).map_err(test_error)?, Expr::Path(_)));
        assert_eq!(view.expr(ExprId(two)).map_err(test_error)?, Expr::Lit(Lit::Int(None)));
        assert_eq!(view.exprs.len(), 4, "only the block, tuple and its two elements");
        Ok(())
    })?;

    let malformed = body::lower_body_with_extensions(
        "fn f() { let (a if x + , b) = (v, 2); }",
        body::Edition::E2024, Extensions::BLAZE_2027,
        &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    assert!(malformed.view().diags().any(|d| matches!(d, Ok(d) if d.kind == DiagKind::Syntax)));
    Ok(())
}

#[test]
fn guard_is_binds_only_through_its_own_arm() -> Result<(), alloc::string::String> {
    use body::{Arm, BinOp, Expr, Pat, PatId};

    let src = "fn f() { match t { _ if x is Some(v) && v > 0 => v, _other => v } }";
    check_replayed_body(src, |view| {
        let (root, _) = view.body().ok_or("missing body")?;
        let Expr::Block { tail: Some(tail), .. } = view.expr(root).map_err(test_error)? else { return Err(src.into()) };
        let Expr::Match { arms, .. } = view.expr(tail).map_err(test_error)? else { return Err(src.into()) };
        let &[first, next] = view.rows(arms).map_err(test_error)? else { return Err(src.into()) };
        let first = Arm::decode(first).map_err(test_error)?;
        let next = Arm::decode(next).map_err(test_error)?;
        let guard = first.guard.ok_or("missing guard")?;
        let Expr::Binary { op: BinOp::And, lhs, rhs } = view.expr(guard).map_err(test_error)? else { return Err(src.into()) };
        let test = view.is_pattern_expr(lhs).ok_or("missing is")?;
        assert!(test.in_condition_chain);
        let Pat::TupleStruct { elems, .. } = view.pat(test.pat).map_err(test_error)? else { return Err(src.into()) };
        let &[binding] = view.ids(elems).map_err(test_error)? else { return Err(src.into()) };
        let Expr::Binary { op: BinOp::Gt, lhs: read, .. } = view.expr(rhs).map_err(test_error)? else { return Err(src.into()) };
        for id in [read, first.body] {
            let Expr::Local { pat, .. } = view.expr(id).map_err(test_error)? else { return Err(src.into()) };
            assert_eq!(pat, PatId(binding));
        }
        assert!(matches!(view.expr(next.body).map_err(test_error)?, Expr::Path(_)));
        Ok(())
    })
}

#[test]
fn is_pattern_bindings_follow_positive_condition_chains() -> Result<(), alloc::string::String> {
    use body::{Arm, Expr, ExprId, Lit, Pat};

    for (src, lets, matches, local_reads) in [
        ("fn f() { if x is Some(v) && v > 0 { v } else { v }; v }", 1, 0, 2),
        ("fn f() { while iter.next() is Some(v) && !v.done() { v; } v }", 1, 0, 2),
        ("fn f() { let ok = tok is (A | B); ok }", 0, 1, 0),
        ("fn f() { let ok = tok is A | B; ok }", 0, 1, 0),
        ("fn f() { if !(x is Some(v)) { v } else { v } }", 0, 1, 0),
        ("fn f() { if a is Some(v) || b is Some(y) { v } }", 0, 2, 0),
        ("fn f() { if a is Some(v) && check(v) || fallback { v } }", 0, 1, 0),
        ("fn f() { if (a is Some(v) && b is Some(y)) || fallback { v } }", 0, 2, 0),
        ("fn f() { match t { _ if x is Some(v) && v > 0 => v, _other => 0 } }", 1, 0, 2),
        ("fn f() { if (a is Some(v)) && check(v) { v } else { v } }", 1, 0, 2),
        ("fn f() { if let Some(v) = x { v }; match y { None => false } }", 0, 0, 1),
    ] {
        check_replayed_body(src, |view| {
            let mut observed = (0, 0, 0);
            let count = u32::try_from(view.exprs.len()).map_err(test_error)?;
            for id in (0..count).map(ExprId) {
                let expr = view.expr(id).map_err(test_error)?;
                if let Expr::Local { .. } = expr {
                    let range = view.expr_range(id).map_err(test_error)?;
                    if view.text_at(range).map_err(test_error)? == "v" {
                        let after_then = src.find("else").or_else(|| src.rfind("} v"));
                        if let Some(limit) = after_then {
                            assert!(crate::wide(range.raw().start) < limit, "binding escaped in {src}");
                        }
                        observed.2 += 1;
                    }
                }
                let Some(info) = view.is_pattern_expr(id) else {
                    assert!(!matches!(expr, Expr::Let { .. }) || src.contains("if let"), "{src}");
                    continue;
                };
                if info.in_condition_chain {
                    assert_eq!(expr, Expr::Let { pat: info.pat, init: info.scrutinee });
                    observed.0 += 1;
                } else {
                    let Expr::Match { scrutinee, arms, source: body::MatchSource::Elvis } = expr else { return Err(src.into()) };
                    assert_eq!(scrutinee, info.scrutinee);
                    assert!(scrutinee.0 < id.0);
                    let &[yes, no] = view.rows(arms).map_err(test_error)? else { return Err(src.into()) };
                    let yes = Arm::decode(yes).map_err(test_error)?;
                    let no = Arm::decode(no).map_err(test_error)?;
                    assert_eq!(yes.pat, info.pat);
                    assert_eq!(view.pat(no.pat).map_err(test_error)?, Pat::Wild);
                    for (arm, result) in [(yes, true), (no, false)] {
                        assert!(arm.body.0 < id.0);
                        assert_eq!(arm.guard, None);
                        assert_eq!(view.expr(arm.body).map_err(test_error)?, Expr::Lit(Lit::Bool(result)));
                    }
                    observed.1 += 1;
                }
            }
            assert_eq!(observed, (lets, matches, local_reads), "{src}");
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
fn direct_parameter_defaults_survive_signature_and_body_replay() -> Result<(), alloc::string::String> {
    use body::{Param, ParamFlags, RowIdx};

    let src = "fn connect(host: Url, timeout: u64 = 5000) { timeout }";
    let check = |view: body::ZirBodyView<'_>| -> Result<(), alloc::string::String> {
        let list = view.fn_param_rows().ok_or("missing parameter rows")?;
        let &[host, timeout] = view.rows(list).map_err(test_error)? else { return Err(src.into()) };
        let host = Param::decode(host).map_err(test_error)?;
        let timeout = Param::decode(timeout).map_err(test_error)?;
        assert!(!host.flags.contains(ParamFlags::HAS_DEFAULT));
        assert!(timeout.flags.contains(ParamFlags::HAS_DEFAULT));
        assert_eq!(timeout.lifetime, None);
        assert_eq!(view.param_default(RowIdx(list.start)), None);
        let index = RowIdx(list.start.checked_add(1).ok_or("parameter index")?);
        let value = view.param_default(index).ok_or("missing timeout")?;
        assert_eq!(view.text_at(value).map_err(test_error)?, "5000");
        Ok(())
    };
    check_replayed_signature(src, check)?;
    check_replayed_body(src, check)
}

#[test]
fn malformed_parameter_defaults_report_syntax_without_capturing_a_value() -> Result<(), alloc::string::String> {
    use body::{DiagKind, Expr, ExprId, Param, ParamFlags, RowIdx};

    let src = "fn f(x: u8 = 1 + ) {}";
    let ext = Extensions::BLAZE_2027;
    let signature = body::lower_signature_with_extensions(
        src, body::Edition::E2024, ext, &mut TestCfg,
    ).map_err(test_error)?;
    let lowered = body::lower_body_with_extensions(
        src, body::Edition::E2024, ext, &mut TestCfg, &mut body::NoModule,
    ).map_err(test_error)?;
    for view in [signature.view(), lowered.view()] {
        assert!(view.diags().any(|d| matches!(d, Ok(d) if d.kind == DiagKind::Syntax)));
        let params = view.fn_param_rows().ok_or("missing parameters")?;
        let &[row] = view.rows(params).map_err(test_error)? else { return Err(src.into()) };
        let param = Param::decode(row).map_err(test_error)?;
        assert!(!param.flags.contains(ParamFlags::HAS_DEFAULT));
        assert_eq!(view.param_default(RowIdx(params.start)), None);
    }
    assert!(signature.view().exprs.is_empty());
    let view = lowered.view();
    let (root, _) = view.body().ok_or("missing body")?;
    assert_eq!(view.exprs.len(), 1);
    assert_eq!(root, ExprId(0));
    assert!(matches!(view.expr(root).map_err(test_error)?, Expr::Block { tail: None, .. }));
    Ok(())
}

#[test]
fn parameter_defaults_stay_out_of_the_executable_body() -> Result<(), alloc::string::String> {
    use body::{Expr, ExprId, RowIdx};

    for default in ["5000", "{ let n = 50; n * 100 }"] {
        let src = std::format!("fn f(x: u64 = {default}) {{}}");
        let check = |view: body::ZirBodyView<'_>| -> Result<(), alloc::string::String> {
            let params = view.fn_param_rows().ok_or("missing parameters")?;
            let range = view.param_default(RowIdx(params.start)).ok_or("missing default")?;
            assert_eq!(view.text_at(range).map_err(test_error)?, default);
            Ok(())
        };
        check_replayed_signature(&src, |view| {
            assert!(view.exprs.is_empty());
            check(view)
        })?;
        check_replayed_body(&src, |view| {
            let (root, _) = view.body().ok_or("missing body")?;
            assert_eq!(view.exprs.len(), 1);
            assert_eq!(root, ExprId(0));
            assert!(matches!(view.expr(root), Ok(Expr::Block { tail: None, .. })));
            check(view)
        })?;
    }
    Ok(())
}




#[test]
fn callable_capture_is_distinct_from_a_reference_to_a_pointer() -> Result<(), alloc::string::String> {
    use body::{CallableCapture, Param, TypeRef, head};

    for (prefix, capture, reference) in [
        ("fn", CallableCapture::None, false),
        ("&fn", CallableCapture::None, true),
        ("&mut fn", CallableCapture::None, true),
    ] {
        let src = std::format!("fn f(cb: {prefix}(A) -> B) {{}}");
        check_replayed_signature(&src, |view| {
            let &[param] = view.rows(view.list(head::PARAMS)).map_err(test_error)? else {
                return Err(src.clone());
            };
            let ty = Param::decode(param).map_err(test_error)?.ty.ok_or("missing type")?;
            let pointer = if reference {
                assert_eq!(view.fn_ptr_capture(ty), None);
                let TypeRef::Ref { inner, .. } = view.ty(ty).map_err(test_error)? else {
                    return Err(src.clone());
                };
                inner
            } else {
                ty
            };
            assert_eq!(view.fn_ptr_capture(pointer), Some(capture));
            let TypeRef::FnPtr { effects: None, .. } = view.ty(pointer).map_err(test_error)? else {
                return Err(src.clone());
            };
            Ok(())
        })?;
    }

    for callable in ["Fn(A) -> B", "FnMut(A) -> B", "FnOnce(A) -> B"] {
        let src = std::format!("fn f(cb: {callable}) {{}}");
        check_replayed_signature(&src, |view| {
            let &[param] = view.rows(view.list(head::PARAMS)).map_err(test_error)? else {
                return Err(src.clone());
            };
            let ty = Param::decode(param).map_err(test_error)?.ty.ok_or("missing type")?;
            let TypeRef::Path(id) = view.ty(ty).map_err(test_error)? else { return Err(src.clone()) };
            let path = view.path(id).map_err(test_error)?;
            let &[segment] = view.segments(path).map_err(test_error)? else { return Err(src.clone()) };
            assert!(view.callable_path_effect_row(segment).map_err(test_error)?.is_none());
            Ok(())
        })?;
    }
    Ok(())
}
