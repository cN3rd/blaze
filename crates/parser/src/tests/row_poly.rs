//! Open row-polymorphic structural records (`{ pos: Pos, vel: Vel, ..R }`) and `Lacks`
//! disjointness bounds (`where R: Lacks<"hp">`, `where R: Lacks<hp>`, `fn f<R: Lacks<"hp">>`).

use crate::{Edition, Extensions, LexedStr, StrStep, SyntaxKind, Tokens, TopEntryPoint};

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepExpect<'a> {
    Enter(SyntaxKind),
    Token(SyntaxKind, &'a str),
}

fn check_records_parse(text: &str, expected_run: &[StepExpect<'_>]) {
    check_parse(text, Extensions::RECORDS, expected_run);
}

fn check_parse(text: &str, extensions: Extensions, expected_run: &[StepExpect<'_>]) {
    let edition = Edition::CURRENT;
    let lexed = LexedStr::new(edition, text);
    let input = lexed.to_input(edition);
    let tokens = Tokens::from(&input).with_extensions(extensions);
    let output = TopEntryPoint::SourceFile.parse(tokens);

    let mut matched = 0usize;
    let mut found = expected_run.is_empty();
    lexed.intersperse_trivia(&output, &mut |step| {
        let cur = match step {
            StrStep::Token { kind, text } => StepExpect::Token(kind, text),
            StrStep::Enter { kind } => StepExpect::Enter(kind),
            StrStep::Exit => return,
            StrStep::Error { msg, pos } => {
                panic!("{text}: parse error {pos}: {msg}");
            }
        };
        if !found {
            if expected_run.get(matched) == Some(&cur) {
                matched += 1;
                if matched == expected_run.len() {
                    found = true;
                }
            } else if expected_run.first() == Some(&cur) {
                matched = 1;
            } else {
                matched = 0;
            }
        }
    });
    for (token, msg) in lexed.errors() {
        let pos = lexed.text_start(token);
        panic!("{text}: lex error {pos}: {msg}");
    }
    assert!(found, "{text}: expected syntax run was not produced");
}

fn check_parse_subseq(text: &str, extensions: Extensions, expected: &[StepExpect<'_>]) {
    let edition = Edition::CURRENT;
    let lexed = LexedStr::new(edition, text);
    let input = lexed.to_input(edition);
    let tokens = Tokens::from(&input).with_extensions(extensions);
    let output = TopEntryPoint::SourceFile.parse(tokens);

    let mut matched = 0usize;
    lexed.intersperse_trivia(&output, &mut |step| {
        let cur = match step {
            StrStep::Token { kind, text } => StepExpect::Token(kind, text),
            StrStep::Enter { kind } => StepExpect::Enter(kind),
            StrStep::Exit => return,
            StrStep::Error { msg, pos } => {
                panic!("{text}: parse error {pos}: {msg}");
            }
        };
        if expected.get(matched) == Some(&cur) {
            matched += 1;
        }
    });
    for (token, msg) in lexed.errors() {
        let pos = lexed.text_start(token);
        panic!("{text}: lex error {pos}: {msg}");
    }
    assert_eq!(matched, expected.len(), "{text}: expected syntax subsequence was not produced");
}

#[test]
fn explicit_record_literals_are_enabled_by_blaze_2026_11() {
    let extensions = Extensions::ALL_BLAZE;
    for text in [
        r#"fn f() { .{ a: 1, b: "hi" } }"#,
        "fn f() { .{ a, b } }",
        "fn f() { .{ a: 1, ..base } }",
        "fn f() { .{ .. } }",
        "fn f() { .{} }",
    ] {
        check_parse(text, extensions, &[
            StepExpect::Enter(SyntaxKind::RECORD_EXPR),
            StepExpect::Token(SyntaxKind::DOT, "."),
            StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD_LIST),
        ]);
    }

    check_parse("fn f() { { a: 1 } }", extensions, &[
        StepExpect::Enter(SyntaxKind::RECORD_EXPR),
        StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD_LIST),
    ]);

    let text = "fn f() { .{ a: 1 } }";
    for edition in Edition::iter() {
        let lexed = LexedStr::new(edition, text);
        let input = lexed.to_input(edition);
        let tokens = Tokens::from(&input).with_extensions(Extensions::NONE);
        let output = TopEntryPoint::SourceFile.parse(tokens);
        let mut error = false;
        lexed.intersperse_trivia(&output, &mut |step| match step {
            StrStep::Enter { kind: SyntaxKind::RECORD_EXPR } => panic!("record parsed in {edition:?}"),
            StrStep::Error { .. } => error = true,
            StrStep::Enter { .. } | StrStep::Exit | StrStep::Token { .. } => {}
        });
        assert!(error, "{edition:?} must reject the dot-brace opener");
    }
}

#[test]
fn comptime_functions_parse_typed_string_parameters() {
    let extensions = Extensions::ALL_BLAZE;
    check_parse("comptime fn route_id(s: &str) -> u32 { 1 }", extensions, &[
        StepExpect::Enter(SyntaxKind::FN),
        StepExpect::Token(SyntaxKind::COMPTIME_KW, "comptime"),
    ]);
    check_parse("comptime fn parse_tag(comptime tag: &str) -> usize { 0 }", extensions, &[
        StepExpect::Enter(SyntaxKind::PARAM),
        StepExpect::Token(SyntaxKind::COMPTIME_KW, "comptime"),
    ]);
}

#[test]
fn leading_dot_variants_are_rejected_in_expressions_and_patterns() {
    let blaze = Extensions::ALL_BLAZE;
    for text in [
        "fn f() { let _ = .Precompiled; }",
        "fn f() { let _ = .Some(1); }",
        "fn f() { let _ = .Standalone { link: 1 }; }",
        "fn f() { let _ = .{ emit: .Precompiled }; }",
        "fn f(mode: Mode) { if mode == .Jit {} }",
        "fn f(m: Mode) { match m { .Jit => {} } }",
        "fn f(m: Mode) { match m { .Some(x) => x } }",
        "fn f(m: Mode) { match m { .Standalone { link } => link } }",
    ] {
        for edition in Edition::iter() {
            let lexed = LexedStr::new(edition, text);
            let input = lexed.to_input(edition);
            for extensions in [blaze, Extensions::NONE] {
                let output = TopEntryPoint::SourceFile.parse(input.tokens().with_extensions(extensions));
                let mut error = false;
                lexed.intersperse_trivia(&output, &mut |step| {
                    if let StrStep::Error { .. } = step {
                        error = true;
                    }
                });
                assert!(error, "{edition:?} must reject inferred enum syntax: {text}");
            }
        }
    }

    for text in [
        "fn f(m: Mode) { match m { Mode::Jit => Mode::Some(1) } }",
        "fn f(xs: &[u8]) { let _ = (1..10, ..10, ..=10, &xs[..]); }",
        "fn f(foo: Foo) { let _ = (foo.bar, foo.0, .{ a: 1 }); }",
        "fn f(s: S) { let _ = (..).method(); let _ = s.method(); }",
    ] {
        check_parse(text, blaze, &[]);
    }
}

#[test]
fn callable_capture_and_reference_syntax_are_distinct() {
    let blaze = Extensions::ALL_BLAZE;
    for (ty, kind, spelling) in [
        ("move fn(A) -> B", SyntaxKind::MOVE_KW, "move"),
        ("fn[move](A) -> B", SyntaxKind::MOVE_KW, "move"),
        ("fn[&](A) -> B", SyntaxKind::AMP, "&"),
        ("fn[&mut](A) -> B", SyntaxKind::MUT_KW, "mut"),
    ] {
        check_parse_subseq(&format!("type F = Box<{ty}>;"), blaze, &[
            StepExpect::Enter(SyntaxKind::FN_PTR_TYPE),
            StepExpect::Token(kind, spelling),
            StepExpect::Enter(SyntaxKind::PARAM_LIST),
        ]);
    }
    for ty in ["&fn(A) -> B", "&mut fn(A) -> B", "&unsafe extern \"C\" fn(A) -> B"] {
        check_parse_subseq(&format!("type F = {ty};"), blaze, &[
            StepExpect::Enter(SyntaxKind::REF_TYPE),
            StepExpect::Enter(SyntaxKind::FN_PTR_TYPE),
        ]);
    }
    for (ty, extensions) in [
        ("fn[]()", blaze),
        ("fn[mut]()", blaze),
        ("move fn[&]()", blaze),
        ("fn[&mut()", blaze),
        ("move fn()", Extensions::NONE),
        ("fn[&]()", Extensions::NONE),
        ("fn() -> 1 | 2", Extensions::NONE),
    ] {
        let text = format!("type F = {ty};");
        let input = LexedStr::new(Edition::CURRENT, &text).to_input(Edition::CURRENT);
        let output = TopEntryPoint::SourceFile.parse(input.tokens().with_extensions(extensions));
        assert!(output.iter().any(|step| matches!(step, crate::Step::Error { .. })), "{ty}");
    }
}

#[test]
fn unions_in_records_and_callable_signatures() {
    use crate::SyntaxKind::{
        BIN_EXPR, CAST_EXPR, COMMA, FN_PTR_TYPE, IDENT, PARENTHESIZED_ARG_LIST,
        PATTERN_TYPE, PIPE, RECORD_FIELD, RET_TYPE, TYPE_ARG, UNION_TYPE,
    };
    use StepExpect::{Enter, Token};

    let blaze = Extensions::ALL_BLAZE;
    for text in ["type Record = { value: A | B };", "type Spread = { ..A | B };"] {
        check_parse_subseq(text, blaze, &[Enter(RECORD_FIELD), Enter(UNION_TYPE)]);
    }
    for (text, callable) in [
        ("type F = fn[&]() -> A | B;", FN_PTR_TYPE),
        ("type G = fn() -> A | B;", FN_PTR_TYPE),
        ("type I = Fn() -> A | B;", PARENTHESIZED_ARG_LIST),
    ] {
        check_parse_subseq(text, blaze, &[
            Enter(callable), Enter(RET_TYPE), Enter(UNION_TYPE),
        ]);
    }
    for text in ["type H = fn() -> 1 | 2;", "type C = fn() -> 'x' | b'y';"] {
        check_parse_subseq(text, blaze, &[
            Enter(RET_TYPE), Enter(UNION_TYPE), Enter(PATTERN_TYPE), Enter(PATTERN_TYPE),
        ]);
    }
    check_parse_subseq("type Args = Fn(1 | 2, B);", blaze, &[
        Enter(TYPE_ARG), Enter(UNION_TYPE), Token(COMMA, ","), Enter(TYPE_ARG), Token(IDENT, "B"),
    ]);
    check_parse("fn f() { |x: fn() -> A| -> T { x() } }", blaze, &[]);
    check_parse_subseq("fn f() { x as fn() -> A | y }", blaze, &[
        Enter(BIN_EXPR), Enter(CAST_EXPR), Enter(RET_TYPE), Token(PIPE, "|"), Token(IDENT, "y"),
    ]);
}

#[test]
fn open_row_record_types_and_lacks_predicates_parse_cleanly() {
    for text in [
        "fn move_sys<R>(e: &mut { pos: Pos, vel: Vel, ..R }) {}",
        "fn id_open<R>(e: { pos: f32, vel: f32, ..R }) -> { pos: f32, vel: f32, ..R } { e }",
        "fn add_hp<R>(e: { pos: f32, ..R }) -> { hp: i32, pos: f32, ..R } where R: Lacks<\"hp\"> { { hp: 100, ..e } }",
        "fn add_hp_ident<R: Lacks<hp>>(e: { pos: f32, ..R }) -> { hp: i32, pos: f32, ..R } { { hp: 100, ..e } }",
        "fn multi_lacks<R>(e: { pos: f32, ..R }) where R: Lacks<\"hp\"> + Lacks<\"mp\"> {}",
        "fn view_on_open<R>(e: &{ pos: Pos, vel: Vel, ..R }.{pos, mut vel}) {}",
        "fn where_open_record<R>(e: { pos: f32, ..R }) where { pos: f32, ..R }: Copy {}",
        "fn out_open_record<R>(e: &out { pos: f32, ..R }) {}",
        "fn tail_only<R>(e: { ..R }) -> { ..R } { e }",
        "fn closed_with_defaults(p: { a: u32, b: bool = false }) { let { a, .. } = p; }",
    ] {
        check_records_parse(text, &[]);
    }

    check_records_parse(
        "fn move_sys<R>(e: &mut { pos: Pos, vel: Vel, ..R }) {}",
        &[
            StepExpect::Enter(SyntaxKind::RECORD_FIELD),
            StepExpect::Token(SyntaxKind::DOT2, ".."),
            StepExpect::Enter(SyntaxKind::PATH_TYPE),
        ],
    );

    // Ensure `where T: Copy, { ... }` still treats `{` as the function body, NOT a where-predicate.
    check_records_parse(
        "fn body_after_where<T>() where T: Copy, { let x = 1; }",
        &[StepExpect::Enter(SyntaxKind::BLOCK_EXPR), StepExpect::Enter(SyntaxKind::STMT_LIST)],
    );
}

#[test]
fn record_type_omission_and_value_multi_spread_parse_cleanly() {
    let extensions = Extensions::ALL_BLAZE;

    for text in [
        "type Narrow = { ..A, -b };",
        "type Composed = { ..A, ..B, -b, -c, d: i32 };",
        "type GenericArg = Vec<{ ..A, -b }>;",
        "type UnionComposed = { ..A, -b } | { ..C, d: i32 };",
        "fn merge(a: A, b: B) { let _r1 = .{ ..a, ..b }; let _r2 = .{ ..a, ..b, c: 3 }; let _r3 = .{ c: 3, ..a, ..b, }; }",
        "fn single_fru(base: Foo) -> Foo { Foo { x: 1, ..base } }",
    ] {
        check_parse(text, extensions, &[]);
    }

    // Verify `-b` inside a record type produces a `RECORD_FIELD` carrying `MINUS` + `NAME`.
    check_parse(
        "type Narrow = { ..A, -b };",
        extensions,
        &[
            StepExpect::Enter(SyntaxKind::RECORD_FIELD),
            StepExpect::Token(SyntaxKind::MINUS, "-"),
            StepExpect::Enter(SyntaxKind::NAME),
            StepExpect::Token(SyntaxKind::IDENT, "b"),
        ],
    );

    // Verify `{ ..A, -b } | { ..C, d: i32 }` builds a `UNION_TYPE` of two `RECORD_TYPE`s.
    check_parse_subseq(
        "type U = { ..A, -b } | { ..C, d: i32 };",
        extensions,
        &[
            StepExpect::Enter(SyntaxKind::UNION_TYPE),
            StepExpect::Enter(SyntaxKind::RECORD_TYPE),
            StepExpect::Token(SyntaxKind::MINUS, "-"),
            StepExpect::Token(SyntaxKind::PIPE, "|"),
            StepExpect::Enter(SyntaxKind::RECORD_TYPE),
        ],
    );

    // Verify `.{ ..a, ..b, c: 3 }` emits two `DOT2` tokens and a `RECORD_EXPR_FIELD` inside
    // one `RECORD_EXPR_FIELD_LIST`.
    check_parse_subseq(
        "fn merge(a: A, b: B) { let _r = .{ ..a, ..b, c: 3 }; }",
        extensions,
        &[
            StepExpect::Enter(SyntaxKind::RECORD_EXPR),
            StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD_LIST),
            StepExpect::Token(SyntaxKind::DOT2, ".."),
            StepExpect::Token(SyntaxKind::DOT2, ".."),
            StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD),
        ],
    );
}

#[test]
fn regex_pattern_literals_require_extensions_and_leave_plain_rust_untouched() {
    let extensions = Extensions::ALL_BLAZE;
    let src = r##"fn content_type(name: &str) -> &str {
        match name {
            re".*\.tar\.gz" => "application/gzip",
            re"/v(?<ver>[0-9]+)" => "api",
            re#".*\.bzex01"# => "application/x-blaze-bundle",
            _ => "application/octet-stream",
        }
    }"##;

    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::REGEX_PAT),
        StepExpect::Token(SyntaxKind::REGEX_STRING, r#"re".*\.tar\.gz""#),
    ]);
    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::REGEX_PAT),
        StepExpect::Token(SyntaxKind::REGEX_STRING, r#"re"/v(?<ver>[0-9]+)""#),
    ]);
    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::REGEX_PAT),
        StepExpect::Token(SyntaxKind::REGEX_STRING, r##"re#".*\.bzex01"#"##),
    ]);

    // Plain Rust 2024 (`Extensions::NONE`) must reject `re"..."` patterns.
    {
        let lexed = LexedStr::new(Edition::Edition2024, src);
        let input = lexed.to_input(Edition::Edition2024);
        let tokens = Tokens::from(&input).with_extensions(Extensions::NONE);
        let output = TopEntryPoint::SourceFile.parse(tokens);
        let mut saw_error = false;
        lexed.intersperse_trivia(&output, &mut |step| {
            if let StrStep::Error { .. } = step {
                saw_error = true;
            }
        });
        assert!(saw_error, "plain Rust 2024 must reject `re\"...\"` pattern literals");
    }

    // Plain Rust 2024 raw strings `r"..."` and `re` identifiers stay 100% untouched.
    let plain = r#"fn f(s: &str) -> usize {
        let re = r".*\.tar\.gz";
        match s {
            r".*\.tar\.gz" => re.len(),
            re => re.len(),
        }
    }"#;
    check_parse(plain, Extensions::NONE, &[
        StepExpect::Enter(SyntaxKind::LITERAL_PAT),
        StepExpect::Enter(SyntaxKind::LITERAL),
        StepExpect::Token(SyntaxKind::STRING, r#"r".*\.tar\.gz""#),
    ]);
}

#[test]
fn inline_struct_field_defaults_and_inferred_record_literal_parse_cleanly() {
    let extensions = Extensions::ALL_BLAZE;
    let src = r#"
struct ConnectOpts<'a> {
    host: &'a str,
    port: u16 = 443,
    tls: bool = true,
}

fn demo() {
    connect(.{ host: "ix.dev" });
    connect(ConnectOpts { host: "ix.dev", port: 8443 });
}
"#;

    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::CONST_ARG),
        StepExpect::Enter(SyntaxKind::LITERAL),
        StepExpect::Token(SyntaxKind::INT_NUMBER, "443"),
    ]);
    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::CONST_ARG),
        StepExpect::Enter(SyntaxKind::LITERAL),
        StepExpect::Token(SyntaxKind::TRUE_KW, "true"),
    ]);
    check_parse(src, extensions, &[
        StepExpect::Enter(SyntaxKind::RECORD_EXPR),
        StepExpect::Token(SyntaxKind::DOT, "."),
        StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD_LIST),
        StepExpect::Token(SyntaxKind::L_CURLY, "{"),
    ]);

    // Plain Rust 2024 (`Extensions::NONE`) must reject `.{ host: "ix.dev" }` while keeping
    // standard Rust struct literals completely untouched.
    {
        let lexed = LexedStr::new(Edition::Edition2024, r#"fn demo() { connect(.{ host: "ix.dev" }); }"#);
        let input = lexed.to_input(Edition::Edition2024);
        let tokens = Tokens::from(&input).with_extensions(Extensions::NONE);
        let output = TopEntryPoint::SourceFile.parse(tokens);
        let mut saw_error = false;
        lexed.intersperse_trivia(&output, &mut |step| {
            if let StrStep::Error { .. } = step {
                saw_error = true;
            }
        });
        assert!(saw_error, "plain Rust 2024 must reject `.{{ host: \"ix.dev\" }}`");
    }

    check_parse(
        r#"struct Plain<'a> { host: &'a str, port: u16 } fn f() -> Plain<'static> { Plain { host: "ix.dev", port: 443 } }"#,
        Extensions::NONE,
        &[
            StepExpect::Enter(SyntaxKind::RECORD_EXPR_FIELD),
            StepExpect::Enter(SyntaxKind::NAME_REF),
            StepExpect::Token(SyntaxKind::IDENT, "port"),
        ],
    );
}
