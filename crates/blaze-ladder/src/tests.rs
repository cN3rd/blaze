//! The front end (front2, through [`crate::run::build_new`]) on small programs: what it does
//! not take is a typed refusal naming the construct and its place, and a body that breaks a
//! bound is refused. The rungs themselves run in tests/ladder_front2.rs.

use std::alloc::Global;
use std::vec::Vec;

use crate::refusal::{Refusal, RefusalRule, SourceFile, syntax_name};
use crate::run::{NewFront, OverflowChecks, build_new};

/// A package with no toolchain crate, its edition 2024, overflow checks on.
const NEW: NewFront<'static> = NewFront { package: "ladder", edition: "2024", shelf: None, overflow: OverflowChecks::On };

/// The refusals of the program of `files` (crate root `src/main.rs`): none when it builds, else
/// its build's error as findings ([`crate::run::RunError::refusals`]).
fn refusals(files: &[SourceFile<'_>]) -> Vec<Refusal, Global> {
    match build_new(files, "src/main.rs", NEW, blaze_own::testing::heap().shared().local()) {
        Ok(_) => Vec::new_in(Global),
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
    assert!(!found("fn main() { let b = B { n: 1 }; let _x = of(&b); }").is_empty(), "`B: Size` has no impl");
    assert!(!found("fn main() { let b = B { n: 1 }; let _x = b.size(); }").is_empty(), "`B` has no method `size`");
}

/// `where const { COND }` is evaluated at the impl's arguments, through a `const fn` over the
/// type: `true` lets `0u8.flat()` check; `false`, and a condition that calls a fn that is not
/// `const` (an evaluation error), leave the impl's method unfound: the probe drops the impl,
/// so the finding is `NoMethod` (it does not carry the condition's reason yet). Never true.
#[test]
fn a_where_const_condition_is_evaluated_at_the_impl_arguments() {
    use crate::crates::{Inputs, Toolchain, UserCrate};
    use crate::front2::project::{BodyRef, ProjectWorld};

    for (value, body, holds) in [("true", "const fn", true), ("false", "const fn", false), ("true", "fn", false)] {
        let text = std::format!(
            "#![feature(no_core, lang_items, blaze_comptime)]\n#![no_core]\n#[lang = \"sized\"] trait Sized {{}}\n\
             {body} small<T>() -> bool {{ {value} }}\n\
             trait Flat {{ fn flat(&self) -> i32 {{ 42 }} }}\nimpl<T> Flat for T where const {{ small::<T>() }} {{}}\n\
             fn main() {{ let x = 0u8; let _ = x.flat(); }}"
        );
        let alloc = blaze_own::testing::heap().alloc();
        let tc = Toolchain::none(alloc);
        let root = "/where-const/src/main.rs";
        let app_files = [(root.to_owned(), text.clone())];
        let user = UserCrate {
            name: "where_const",
            dir: "/where-const/",
            root,
            files: &app_files,
            edition: crate::must_ok(edition::PackageEdition::of_manifest("2024"), "Rust 2024"),
            panic: blaze_build::Panic::Unwind,
        };
        let frame = crate::must_ok(blaze_mem::Frame::new(blaze_mem::tag::Tag::Infer), "checker frame");
        let erased = blaze_own::Erased::new(&frame);
        let inputs = crate::must_ok(Inputs::new(&user, &tc), "fixture inputs");
        let names = crate::must_ok(inputs.resolve(&inputs.crates(), erased.bump()), "fixture names");
        let files = [SourceFile { path: "src/main.rs", text: &text }];
        let mut world = crate::must_ok(ProjectWorld::new(&names, &frame, &files, alloc), "project world");
        let main = names.items(0).find_map(|(key, _, _)| {
            (names.item_text(key).and_then(|item| item.name) == Some("main")).then_some(key)
        }).unwrap_or_else(|| panic!("missing fixture main"));
        let verdict = world.check(BodyRef::Free(main), alloc);
        if holds {
            assert!(verdict.is_clean(), "{value} {body}: {verdict:?}");
        } else {
            assert!(verdict.diagnostics.iter().any(|d| d.code == "E0599"), "{value} {body}: {verdict:?}");
        }
        #[cfg(target_arch = "aarch64")]
        {
            let all = refusals(&files);
            if holds {
                assert!(all.is_empty(), "{value} {body}: {all:?}");
            } else {
                assert_eq!(all.len(), 1, "{value} {body}: {all:?}");
                assert!(all[0].message.contains("NoMethod"), "{value} {body}: {all:?}");
            }
        }
    }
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
    let nodes = (u16::from(SyntaxKind::ABI)..=u16::from(SyntaxKind::YIELD_EXPR)).map(SyntaxKind::from).chain(late);
    let missing: Vec<SyntaxKind> = nodes.filter(|&k| syntax_name(k).is_none()).collect();
    assert!(missing.is_empty(), "node kinds with no plain name: {missing:?}");
    for k in [SyntaxKind::TRY_EXPR, SyntaxKind::CLOSURE_EXPR, SyntaxKind::FOR_EXPR, SyntaxKind::MACRO_CALL, SyntaxKind::ENUM] {
        let words = crate::must_some(syntax_name(k), "named");
        assert!(!words.contains('_') || words.contains('`'), "{k:?}: {words}");
    }
    assert_eq!(syntax_name(SyntaxKind::TRY_EXPR), Some("the `?` operator"));
}
