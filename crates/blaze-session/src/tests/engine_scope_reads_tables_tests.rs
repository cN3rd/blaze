//! THE `ImplBucket` TASK'S READS AT CELL GRAIN (lane BH2, lane BH1's NOT DONE 1): a crate's impl
//! tables task (engine_heads.rs `tables_of`) read, under `Whole`, each impl header's head as
//! EVERY scope crate's names record whole, so an item added to any member crate entered the
//! tables of every crate whose scope holds it. Under `Cells` (engine_scope_reads.rs
//! `ScopeReads::TABLES_AT_CELLS`) a header's head read is the cell of the head task that covers
//! that head (`Owners::place`, as a body's), and a names read its cell. The task's own crate's
//! record stays whole under both (its impl rows have no cell).
//!
//! The fixture: two members, `b` depending on `a`; `b`'s one impl names `a`'s trait in its header
//! (`impl a::Measure for Meter {}`), so `b`'s tables read `a::Measure`'s head, and no fn body of
//! one member reads a head of the other. The edit: a private fn added to `a`, which moves `a`'s
//! names record and neither `a::Measure`'s head nor anything of `b`.

use super::engine_check_tests::{TestWorld, engine_opts, entries, opts, placed_ids, profile};
use super::{engine_check, write};
use crate::engine_scope_reads::ScopeReadsAs;

const A_LIB: &str = "pub trait Measure {}\n\npub fn one() -> u8 {\n    1\n}\n";

const B_LIB: &str = "pub struct Meter {\n    pub n: u8,\n}\n\nimpl a::Measure for Meter {}\n";

/// The two members, `a`'s lib as given.
fn two_members(root: &std::path::Path, a_lib: &str) {
    write(root, "Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n");
    write(
        root,
        "a/Cargo.toml",
        "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(root, "a/src/lib.rs", a_lib);
    write(
        root,
        "b/Cargo.toml",
        "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\na = { path = \"../a\" }\n",
    );
    write(root, "b/src/lib.rs", B_LIB);
}

/// Heads-stage tasks entered for a names record read whole that moved (`Because` groups).
fn heads_for_whole_records(checked: &engine_check::Checked) -> u32 {
    checked
        .because
        .iter()
        .filter(|(group, _)| {
            group.stage == blaze_engine::Stage::Heads
                && group.cause == "read moved"
                && group.cell == Some(crate::engine_scope_reads::CellKind::WholeRecord)
        })
        .map(|(_, count)| *count)
        .sum()
}

/// The profile's "entered because" section, with the tasks each group entered.
fn because_lines(profile: &str) -> std::string::String {
    profile
        .lines()
        .skip_while(|line| !line.starts_with("entered because"))
        .take_while(|line| line.starts_with("entered because") || line.starts_with("  "))
        .collect::<std::vec::Vec<_>>()
        .join("\n")
}

/// A PRIVATE FN ADDED TO `a` enters `b`'s impl tables task under `Whole` (its header's head read
/// as `a`'s record whole) and not under `Cells` (that read is `a::Measure`'s head cell, which the
/// edit leaves equal): fewer Heads tasks entered for a record read whole under `Cells`. Both
/// sides answer as a fresh run (the oracle), and the cold run checks clean.
#[test]
fn a_private_fn_added_to_a_dependency_member_enters_no_other_crates_impl_tables() {
    let sides = [
        (ScopeReadsAs::Cells, false, "cells"),
        (ScopeReadsAs::Whole, false, "whole"),
        (ScopeReadsAs::Cells, true, "fresh"),
    ];
    let worlds: std::vec::Vec<_> = sides.iter().map(|_| TestWorld::new()).collect();
    for world in &worlds {
        two_members(world.root(), A_LIB);
    }
    let run = |world: &TestWorld, reads: ScopeReadsAs, fresh: bool| {
        let mut o = opts(world, 2, fresh);
        o.scope_reads = reads;
        let (ids, checked) = engine_opts(world, o);
        (placed_ids(&ids), checked, profile(world))
    };
    for ((reads, fresh, label), world) in sides.iter().zip(worlds.iter()) {
        let (ids, checked, _) = run(world, *reads, *fresh);
        assert!(
            ids.is_empty() && checked.status != 1,
            "the first request ({label}) checks clean: {ids:?}: {}",
            entries(&checked)
        );
    }
    let added = format!("{A_LIB}\nfn two() -> u8 {{\n    2\n}}\n");
    let mut answers = std::vec::Vec::new();
    for ((reads, fresh, label), world) in sides.iter().zip(worlds.iter()) {
        write(world.root(), "a/src/lib.rs", &added);
        let (ids, checked, profile) = run(world, *reads, *fresh);
        println!(
            "a private fn added to `a` ({label}): {}\n{}",
            entries(&checked),
            because_lines(&profile)
        );
        answers.push((ids, checked));
    }
    for ((_, _, label), (ids, checked)) in sides.iter().zip(answers.iter()) {
        assert_eq!(
            (ids, checked.status),
            (&answers[2].0, answers[2].1.status),
            "the {label} side answers as a fresh run"
        );
    }
    let (cells, whole) =
        (heads_for_whole_records(&answers[0].1), heads_for_whole_records(&answers[1].1));
    assert!(
        cells < whole,
        "Heads tasks entered for a record read whole: Cells {cells}, Whole {whole}: under Whole `b`'s impl tables read `a`'s record whole, under Cells `a::Measure`'s head cell"
    );
    // Adding a private fn leaves `a`'s EXPORTS cell unchanged, so no downstream `b` Names task
    // enters (only `a`'s own lib + test units enter on `a/src/lib.rs`'s surface).
    let downstream_names: u32 = answers[0]
        .1
        .because
        .iter()
        .filter(|(group, _)| {
            group.stage == blaze_engine::Stage::Names
                && group.cause == "read moved"
                && group.cell == Some(crate::engine_scope_reads::CellKind::Exports)
        })
        .map(|(_, count)| *count)
        .sum();
    assert_eq!(downstream_names, 0, "private fn must not wake downstream Names via EXPORTS");
    assert_eq!(
        answers[0].1.stages[blaze_engine::Stage::Names.index()].entered,
        2,
        "only `a`'s lib and test Names tasks enter on a private fn edit"
    );
}

/// Adding a `pub` item or `#[macro_export]` macro moves `a`'s `EXPORTS` cell and wakes `b`'s
/// `Names` tasks, producing the exact same answer as a fresh run.
#[test]
fn a_pub_item_or_macro_export_added_to_a_dependency_wakes_downstream_names() {
    let inc = TestWorld::new();
    let fresh = TestWorld::new();
    two_members(inc.root(), A_LIB);
    two_members(fresh.root(), A_LIB);
    let run = |world: &TestWorld, fresh: bool| {
        let (ids, checked) = engine_opts(world, opts(world, 2, fresh));
        (placed_ids(&ids), checked)
    };
    let (ids0, c0) = run(&inc, false);
    assert!(ids0.is_empty() && c0.status != 1);
    // 1. Add a private fn -> only `a`'s lib + test Names enter (2), `b` stands.
    let with_priv = format!("{A_LIB}\nfn hidden() -> u8 {{ 2 }}\n");
    write(inc.root(), "a/src/lib.rs", &with_priv);
    write(fresh.root(), "a/src/lib.rs", &with_priv);
    let (ids1, c1) = run(&inc, false);
    let (f1, cf1) = run(&fresh, true);
    assert_eq!((ids1, c1.status), (f1, cf1.status));
    assert_eq!(
        c1.stages[blaze_engine::Stage::Names.index()].entered,
        2,
        "private fn must not wake `b`'s Names"
    );
    // 2. Add a `pub fn` -> `EXPORTS` moves -> `a` (2) and `b` (2) enter Names (4).
    let with_pub = format!("{with_priv}\npub fn exposed() -> u8 {{ 3 }}\n");
    write(inc.root(), "a/src/lib.rs", &with_pub);
    write(fresh.root(), "a/src/lib.rs", &with_pub);
    let (ids2, c2) = run(&inc, false);
    let (f2, cf2) = run(&fresh, true);
    assert_eq!((ids2, c2.status), (f2, cf2.status));
    assert_eq!(
        c2.stages[blaze_engine::Stage::Names.index()].entered,
        4,
        "pub fn must wake `b`'s Names"
    );
    // 3. Add a `#[macro_export]` macro -> `EXPORTS` moves -> `a` (2) and `b` (2) enter Names (4).
    let with_macro =
        format!("{with_pub}\n#[macro_export]\nmacro_rules! exported_mac {{ () => {{ 4u8 }}; }}\n");
    write(inc.root(), "a/src/lib.rs", &with_macro);
    write(fresh.root(), "a/src/lib.rs", &with_macro);
    let (ids3, c3) = run(&inc, false);
    let (f3, cf3) = run(&fresh, true);
    assert_eq!((ids3, c3.status), (f3, cf3.status));
    assert_eq!(
        c3.stages[blaze_engine::Stage::Names.index()].entered,
        4,
        "#[macro_export] macro must wake `b`'s Names"
    );
}
