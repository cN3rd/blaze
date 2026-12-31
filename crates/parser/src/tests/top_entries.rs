use crate::TopEntryPoint;

#[test]
fn source_file() {
    expect_test::expect![
        r#"
    SOURCE_FILE
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::SourceFile, ""));

    expect_test::expect![
        r#"
    SOURCE_FILE
      STRUCT
        STRUCT_KW "struct"
        WHITESPACE " "
        NAME
          IDENT "S"
        SEMICOLON ";"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::SourceFile, "struct S;"));

    expect_test::expect![
        r#"
        SOURCE_FILE
          ERROR
            AT "@"
          ERROR
            PATH
              PATH_SEGMENT
                NAME_REF
                  IDENT "error"
          ERROR
            AT "@"
        error 0: expected an item
        error 6: expected an item
        error 6: expected an item
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::SourceFile, "@error@"));
}

#[test]
fn macro_stmt() {
    expect_test::expect![
        r#"
        MACRO_STMTS
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroStmts, ""));
    expect_test::expect![
        r##"
        MACRO_STMTS
          ERROR
            SHEBANG "#!/usr/bin/rust"
        error 0: expected expression, item or let statement
    "##
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroStmts, "#!/usr/bin/rust"));
    expect_test::expect![
        r#"
        MACRO_STMTS
          LET_STMT
            LET_KW "let"
            WHITESPACE " "
            IDENT_PAT
              NAME
                IDENT "x"
            WHITESPACE " "
            EQ "="
            WHITESPACE " "
            LITERAL
              INT_NUMBER "1"
          WHITESPACE " "
          EXPR_STMT
            LITERAL
              INT_NUMBER "2"
          WHITESPACE " "
          STRUCT
            STRUCT_KW "struct"
            WHITESPACE " "
            NAME
              IDENT "S"
            SEMICOLON ";"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroStmts, "let x = 1 2 struct S;"));
}

#[test]
fn macro_items() {
    expect_test::expect![
        r#"
        MACRO_ITEMS
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroItems, ""));
    expect_test::expect![
        r##"
        MACRO_ITEMS
          ERROR
            SHEBANG "#!/usr/bin/rust"
        error 0: expected an item
    "##
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroItems, "#!/usr/bin/rust"));
    expect_test::expect![
        r#"
        MACRO_ITEMS
          STRUCT
            STRUCT_KW "struct"
            WHITESPACE " "
            NAME
              IDENT "S"
            SEMICOLON ";"
          WHITESPACE " "
          MACRO_CALL
            PATH
              PATH_SEGMENT
                NAME_REF
                  IDENT "foo"
            BANG "!"
            TOKEN_TREE
              L_CURLY "{"
              R_CURLY "}"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::MacroItems, "struct S; foo!{}"));
}

#[test]
fn macro_pattern() {
    expect_test::expect![
        r#"
        ERROR
        error 0: expected pattern
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, ""));
    expect_test::expect![
        r#"
        TUPLE_STRUCT_PAT
          PATH
            PATH_SEGMENT
              NAME_REF
                IDENT "Some"
          L_PAREN "("
          WILDCARD_PAT
            UNDERSCORE "_"
          R_PAREN ")"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, "Some(_)"));

    expect_test::expect![
        r#"
        ERROR
          IDENT_PAT
            NAME
              IDENT "None"
          WHITESPACE " "
          IDENT "leftover"
          WHITESPACE " "
          IDENT "tokens"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, "None leftover tokens"));

    expect_test::expect![
        r#"
        ERROR
          ERROR
            AT "@"
          IDENT "err"
        error 0: expected pattern
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, "@err"));

    expect_test::expect![
        r#"
        OR_PAT
          PIPE "|"
          WHITESPACE " "
          LITERAL_PAT
            LITERAL
              INT_NUMBER "42"
          WHITESPACE " "
          PIPE "|"
          WHITESPACE " "
          LITERAL_PAT
            LITERAL
              INT_NUMBER "43"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, "| 42 | 43"));

    expect_test::expect![
        r#"
        OR_PAT
          PIPE "|"
          WHITESPACE " "
          LITERAL_PAT
            LITERAL
              INT_NUMBER "42"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Pattern, "| 42"));
}

#[test]
fn type_() {
    expect_test::expect![
        r#"
        ERROR
        error 0: expected type
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, ""));

    expect_test::expect![
        r#"
        PATH_TYPE
          PATH
            PATH_SEGMENT
              NAME_REF
                IDENT "Option"
              GENERIC_ARG_LIST
                L_ANGLE "<"
                TYPE_ARG
                  NEVER_TYPE
                    BANG "!"
                R_ANGLE ">"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "Option<!>"));
    expect_test::expect![
        r#"
        ERROR
          TUPLE_TYPE
            L_PAREN "("
            R_PAREN ")"
          WHITESPACE " "
          L_PAREN "("
          R_PAREN ")"
          WHITESPACE " "
          L_PAREN "("
          R_PAREN ")"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "() () ()"));
    expect_test::expect![
        r#"
        ERROR
          ERROR
            DOLLAR "$"
          DOLLAR "$"
          DOLLAR "$"
        error 0: expected type
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "$$$"));
    expect_test::expect![
        r##"
        ERROR
          BUILTIN_KW "builtin"
          WHITESPACE " "
          POUND "#"
        error 9: expected `pattern_type`
    "##
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "builtin #"));
    expect_test::expect![
        r##"
        ERROR
          ERROR
            BUILTIN_KW "builtin"
            WHITESPACE " "
            POUND "#"
          WHITESPACE " "
          IDENT "foo"
        error 9: expected `pattern_type`
    "##
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "builtin # foo"));
    expect_test::expect![
        r#"
        ERROR
          UNSAFE_KW "unsafe"
        error 6: expected `fn`
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "unsafe"));
    expect_test::expect![
        r#"
        ERROR
          ABI
            EXTERN_KW "extern"
            WHITESPACE " "
            STRING "\"C\""
        error 10: expected `fn`
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Type, "extern \"C\""));
}

#[test]
fn expr() {
    expect_test::expect![
        r#"
        ERROR
        error 0: expected expression
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Expr, ""));
    expect_test::expect![
        r#"
    BIN_EXPR
      BIN_EXPR
        LITERAL
          INT_NUMBER "2"
        WHITESPACE " "
        PLUS "+"
        WHITESPACE " "
        LITERAL
          INT_NUMBER "2"
      WHITESPACE " "
      EQ2 "=="
      WHITESPACE " "
      LITERAL
        INT_NUMBER "5"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Expr, "2 + 2 == 5"));
    expect_test::expect![
        r#"
        ERROR
          LET_EXPR
            LET_KW "let"
            WHITESPACE " "
            WILDCARD_PAT
              UNDERSCORE "_"
            WHITESPACE " "
            EQ "="
            WHITESPACE " "
            LITERAL
              INT_NUMBER "0"
          SEMICOLON ";"
    "#
    ]
    .assert_eq(&parse_text(TopEntryPoint::Expr, "let _ = 0;"));
}

#[test]
fn split_tuple_fields_form_one_deep_postfix_chain() {
    use crate::{Edition, LexedStr, Step, SyntaxKind};

    let splits = 16_384;
    let text = format!("x.{}0", "0. ".repeat(splits));
    let lexed = LexedStr::new(Edition::CURRENT, &text);
    let output = TopEntryPoint::Expr.parse(&lexed.to_input(Edition::CURRENT));
    let mut steps = output.iter();
    for _ in 0..=splits {
        assert_eq!(steps.next(), Some(Step::Enter { kind: SyntaxKind::FIELD_EXPR }));
    }
    assert_eq!(steps.next(), Some(Step::Enter { kind: SyntaxKind::PATH_EXPR }));
    let trailing = steps.filter(|s| matches!(s, Step::FloatSplit { ends_in_dot: true }));
    assert_eq!(trailing.count(), splits);
    assert!(!output.iter().any(|s| matches!(s, Step::Error { .. })));
}

fn parse_text(entry: TopEntryPoint, input: &str) -> String {
    super::parse(entry, input, crate::Edition::CURRENT).0
}
