//! The source-snippet contract, independent of the terminal renderer's glyph choices.

use super::{Caps, Edit, Finding, Fixes, Input, LINK_FILE, Mark, Source, render};
use crate::Severity;

#[test]
fn source_spans_and_fixes_survive_snippet_rendering() {
    let text = "fn f() {\n    let answer = missing;\n}\n";
    let start = u32::try_from(text.find("missing").unwrap()).unwrap();
    let edits = [Edit { start, end: start + 7, insert: "answer" }];
    let finding = Finding {
        severity: Severity::Error,
        rule: "not-found",
        message: "unknown name",
        file: 0,
        item: Some(0),
        primary: Mark { start, end: start + 7, label: "not in scope" },
        secondary: &[Mark { start: 13, end: 19, label: "declared here" }],
        fix: &edits,
    };
    let input = Input {
        findings: &[finding],
        sources: &[Source {
            shown: "src/main.rs",
            absolute: "",
            text: text.as_bytes(),
            first_line: 0,
        }],
        link: LINK_FILE,
        fixes: Fixes::Command,
        ids: &["fix-id"],
    };
    let mut out = String::new();
    render(&mut out, &input, Caps::FRAMES).unwrap();
    for expected in [
        "error[not-found]",
        "src/main.rs:2:",
        "not in scope",
        "declared here",
        "blaze check --fix fix-id",
        "2 -",
        "2 +",
        "answer",
    ] {
        assert!(out.contains(expected), "{expected}: {out}");
    }
    assert_eq!(out, {
        let mut again = String::new();
        render(&mut again, &input, Caps::FRAMES).unwrap();
        again
    });
}

#[test]
fn hostile_fields_are_escaped_before_the_upstream_renderer_sees_them() {
    let input = Input {
        findings: &[Finding {
            severity: Severity::Warning,
            rule: "a\x1b[2J",
            message: "bad\x1b[31m message",
            file: 0,
            item: None,
            primary: Mark { start: 0, end: 1, label: "label\x1b[0m" },
            secondary: &[],
            fix: &[],
        }],
        sources: &[Source { shown: "a\x1b[2J.rs", absolute: "", text: b"\xff\n", first_line: 0 }],
        link: LINK_FILE,
        fixes: Fixes::ByHand,
        ids: &[],
    };
    let mut out = String::new();
    render(&mut out, &input, Caps::FRAMES).unwrap();
    assert!(!out.contains('\x1b') && out.contains("␛"), "{out}");
    assert!(out.contains('�') && out.contains("label"), "{out}");
}

#[test]
fn clickable_source_location_uses_the_supplied_editor_template() {
    let input = Input {
        findings: &[Finding {
            severity: Severity::Error,
            rule: "",
            message: "broken",
            file: 0,
            item: None,
            primary: Mark { start: 0, end: 1, label: "" },
            secondary: &[],
            fix: &[],
        }],
        sources: &[Source {
            shown: "src/a.rs",
            absolute: "/w/space name/é.rs",
            text: b"a",
            first_line: 6,
        }],
        link: "vscode://file/{path}:{line}:{col}",
        fixes: Fixes::ByHand,
        ids: &[],
    };
    let mut rich = String::new();
    render(&mut rich, &input, Caps::RICH).unwrap();
    assert!(rich.contains("\x1b]8;;vscode://file//w/space%20name/%C3%A9.rs:7:1\x1b\\"), "{rich}");
    let mut plain = String::new();
    render(&mut plain, &input, Caps::FRAMES).unwrap();
    assert!(!plain.contains('\x1b'));
}
