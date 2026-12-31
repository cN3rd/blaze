//! The front end (front2, through [`crate::run::build_new`]) on small programs: what it does
//! not take is a typed refusal naming the construct and its place, and a body that breaks a
//! bound is refused. The rungs themselves run in tests/ladder_front2.rs.

use std::vec::Vec;

use crate::refusal::{Refusal, RefusalRule, SourceFile, syntax_name};
use crate::run::{NewFront, OverflowChecks, build_new};

/// A package with no toolchain crate, its edition 2024, overflow checks on.
const NEW: NewFront<'static> =
    NewFront { package: "ladder", edition: "2024", shelf: None, overflow: OverflowChecks::On };

/// The refusals of the program of `files` (crate root `src/main.rs`): none when it builds, else
/// its build's error as findings ([`crate::run::RunError::refusals`]).
fn refusals(files: &[SourceFile<'_>]) -> Vec<Refusal> {
    match build_new(files, "src/main.rs", NEW) {
        Ok(_) => Vec::new(),
        Err(error) => error.refusals(),
    }
}

/// A call whose bound no impl meets and a method no trait in scope has are refused, while the
/// same file with the impl builds (the control).
#[test]
#[cfg(target_arch = "aarch64")]
fn an_unmet_bound_is_refused() {
    let head = "#![feature(no_core, lang_items)]\n#![no_core]\n#[lang = \"sized\"] trait Sized {}\n\
                trait Size { fn size(&self) -> usize; }\nstruct A { n: usize }\nstruct B { n: usize }\n\
                impl Size for A { fn size(&self) -> usize { self.n } }\n\
                fn of<T: Size>(t: &T) -> usize { t.size() }\n";
    let found = |main: &str| {
        let text = std::format!("{head}{main}");
        refusals(&[SourceFile { path: "src/main.rs", text: &text }])
    };
    let met = found("fn main() { let a = A { n: 1 }; let _x = of(&a); let _y = a.size(); }");
    assert!(met.is_empty(), "`A: Size` holds: {met:?}");
    assert!(
        !found("fn main() { let b = B { n: 1 }; let _x = of(&b); }").is_empty(),
        "`B: Size` has no impl"
    );
    assert!(
        !found("fn main() { let b = B { n: 1 }; let _x = b.size(); }").is_empty(),
        "`B` has no method `size`"
    );
}

/// A `mod` with no file is one refusal of the program naming the module.
#[test]
fn a_missing_module_file_is_named() {
    let files = [SourceFile { path: "src/main.rs", text: "mod gone;\nfn main() {}" }];
    let all = refusals(&files);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].rule, RefusalRule::Program, "{all:?}");
    assert!(all[0].message.contains("gone"), "{}", all[0].message);
}

/// Every node kind the parser makes has the words a Rust programmer uses for it, so no
/// refusal shows a parser's kind name.
#[test]
fn every_node_kind_has_a_plain_name() {
    use parser::SyntaxKind;
    let late = [
        SyntaxKind::UNSAFE_BINDER_CAST_EXPR,
        SyntaxKind::UNSAFE_BINDER_TYPE,
        SyntaxKind::SPEC_CLAUSE,
        SyntaxKind::UNION_TYPE,
        SyntaxKind::RECORD_TYPE,
        SyntaxKind::DO_EXPR,
        SyntaxKind::DEFER_EXPR,
        SyntaxKind::ERRDEFER_EXPR,
        SyntaxKind::IMPL_DELEGATE,
        SyntaxKind::USING_CLAUSE,
        SyntaxKind::USING_PARAM,
        SyntaxKind::WITH_EXPR,
        SyntaxKind::WITH_BINDING,
        SyntaxKind::REGION_STMT,
        SyntaxKind::IN_REGION_TYPE,
        SyntaxKind::EFFECT_ROW,
        SyntaxKind::REFINED_TYPE,
        SyntaxKind::MACHINE_DEF,
        SyntaxKind::MACHINE_STATE,
        SyntaxKind::MACHINE_TRANSITION,
    ];
    let nodes = (u16::from(SyntaxKind::ABI)..=u16::from(SyntaxKind::YIELD_EXPR))
        .map(SyntaxKind::from)
        .chain(late);
    let missing: Vec<SyntaxKind> = nodes.filter(|&k| syntax_name(k).is_none()).collect();
    assert!(missing.is_empty(), "node kinds with no plain name: {missing:?}");
    for k in [
        SyntaxKind::TRY_EXPR,
        SyntaxKind::CLOSURE_EXPR,
        SyntaxKind::FOR_EXPR,
        SyntaxKind::MACRO_CALL,
        SyntaxKind::ENUM,
    ] {
        let words = crate::must_some(syntax_name(k), "named");
        assert!(!words.contains('_') || words.contains('`'), "{k:?}: {words}");
    }
    assert_eq!(syntax_name(SyntaxKind::TRY_EXPR), Some("the `?` operator"));
}
