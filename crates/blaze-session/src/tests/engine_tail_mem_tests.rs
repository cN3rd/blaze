//! Diagnostic output across many files and grouping of failed tasks by cause.

use super::engine_check_tests::{TestWorld, write};
use super::{MANIFEST, View, print, work};
use crate::{engine_lines, not_checked};

/// Files, and findings a file: 4,000 findings, each at its own function.
const FILES: usize = 40;
const FINDINGS: usize = 100;

/// File `f`'s path.
fn path_of(f: usize) -> String {
    format!("src/f{f:02}.rs")
}

/// One line of a file: a function, 15 bytes.
fn function(k: usize) -> String {
    format!("fn g{k:03}() {{}}\n")
}

/// The [`FILES`] files of [`FINDINGS`] functions each, written in a fresh world.
fn files() -> TestWorld {
    let io = TestWorld::new();
    write(&io, "Cargo.toml", MANIFEST);
    for f in 0..FILES {
        let mut text = String::new();
        for k in 0..FINDINGS {
            text.push_str(&function(k));
        }
        write(&io, &path_of(f), &text);
    }
    io
}

#[test]
fn every_finding_is_printed_once() {
    let io = files();
    let out = std::sync::Mutex::new(std::vec::Vec::new());
    let mut lines = engine_lines::Lines::builder_in();
    for f in 0..FILES {
        let path = path_of(f);
        let name = blaze_drive::Name::file(path.as_bytes());
        let mut at = 0u32;
        for k in 0..FINDINGS {
            let len = u32::try_from(function(k).len()).expect("a short line");
            lines.finding(
                name,
                work::SYNTAX,
                at,
                at + 2,
                Some(path.as_bytes()),
                b"expected an expression",
            );
            at += len;
        }
    }
    let render_storage = crate::print::RenderStorage::default();
    let mut shown =
        print::Shown::new(blaze_report::frame::Caps::LINES, View::Person, "/ws", &render_storage);
    let Ok(lines) = lines.validated() else { panic!("invalid diagnostic fixture") };
    let tally =
        engine_lines::print_all(io.root(), lines.blocks(), &mut shown, &out).expect("printed");
    let streamed =
        String::from_utf8(out.into_inner().expect("output lock")).expect("printed UTF-8");
    assert_eq!(
        usize::try_from(tally.listed).expect("fixture count fits usize"),
        FILES * FINDINGS,
        "every finding listed once"
    );
    assert_eq!(
        streamed.matches("error[").count(),
        FILES * FINDINGS,
        "every finding drawn:\n{}",
        &streamed[..streamed.len().min(600)]
    );
}

/// THE WAITERS, under their cause (not_checked/waited.rs `groups`): a script fails; two crate
/// scopes wait on it and a body waits on the first scope (a chain); a fourth task waits on a
/// script whose failure is in no block. Printed: the failure's own note, then one line for the
/// three under it, naming its reason once and the crates, and one line naming the cause no
/// block holds. CONTROL: the four waiters count as failures, and no one line counts them all
/// (the old "4 task(s) not run: each waits on a task that failed").
#[test]
fn waiters_are_grouped_under_their_cause() -> Result<(), crate::CliError> {
    let io = TestWorld::new();
    write(&io, "Cargo.toml", MANIFEST);
    let out = std::sync::Mutex::new(std::vec::Vec::new());
    let mut lines = engine_lines::Lines::builder_in();
    let id = |n: u8| blaze_ids::ContentId([n; 32]);
    let script = blaze_drive::Name::new(blaze_drive::Kind::Script, id(7));
    let lost = blaze_drive::Name::new(blaze_drive::Kind::Script, id(8));
    let scope = |n: u8| blaze_drive::Name::new(blaze_drive::Kind::CrateScope, id(n));
    let body = blaze_drive::Name::new(blaze_drive::Kind::BodyCheck, id(3));
    lines.note(script, engine_lines::Class::Failure, b"the build script of a failed: no module");
    lines.note(
        scope(1),
        engine_lines::Class::Waited,
        not_checked::waited::words(script, Some(("a", false))).as_bytes(),
    );
    lines.note(
        scope(2),
        engine_lines::Class::Waited,
        not_checked::waited::words(script, Some(("b", false))).as_bytes(),
    );
    lines.note(
        body,
        engine_lines::Class::Waited,
        not_checked::waited::words(scope(1), None).as_bytes(),
    );
    lines.note(
        scope(4),
        engine_lines::Class::Waited,
        not_checked::waited::words(lost, Some(("c", false))).as_bytes(),
    );
    let render_storage = crate::print::RenderStorage::default();
    let mut shown =
        print::Shown::new(blaze_report::frame::Caps::LINES, View::Person, "/ws", &render_storage);
    let lines = lines.validated()?;
    let tally =
        engine_lines::print_all(io.root(), lines.blocks(), &mut shown, &out).expect("printed");
    let said = std::string::String::from_utf8(out.into_inner().expect("output lock"))
        .expect("printed UTF-8");
    let grouped = "3 task(s) not run: each waits on a task that failed: the build script of a failed: no module; 2 crates not checked because of it (3 tasks in all): `a`, `b`";
    let unfiled = "which failed (its failure is not among these lines); 1 crate not checked because of it (1 task in all): `c`";
    assert!(
        said.contains(grouped),
        "the three under the script's failure, its reason once:\n{said}"
    );
    assert!(
        said.lines()
            .any(|line| line.contains("1 task(s) not run: each waits on `")
                && line.contains(unfiled)),
        "the cause no block holds, named:\n{said}"
    );
    assert_eq!((tally.waited, tally.failures), (4, 5), "CONTROL: the waiters count as failures");
    assert!(
        !said.contains("4 task(s) not run"),
        "CONTROL: no one line for all the waiters:\n{said}"
    );
    for line in said.lines().filter(|line| line.contains("task(s) not run")) {
        println!("waiters: {line}");
    }
    Ok(())
}
