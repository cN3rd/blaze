//! The home's bases end to end (engine_answer.rs `BASES_ROOT`, thoughts2 1.5): one home, three
//! checkouts, two repositories. A1 checks, then B (another repository) checks, then A2, a new
//! worktree of A1's repository with no answer of its own: it starts from A1's answer, its
//! workspace's base, and enters no body task. A child of main.rs's tests: its helpers are theirs.
//!
//! The two repositories hold nothing outside them, so their layouts read no lock: the save
//! learns each workspace from the members' own lock (units.rs `lay`, sweep.rs `members_read`),
//! and A2's start reads its checkout's `Cargo.lock` (engine_answer.rs `load_base`), written
//! here as cargo writes one for these members.

use super::engine_check_tests::TestWorld;
use super::{Checked, View, engine_check_tests, lang_shelf};

#[derive(Clone, Copy)]
struct Checkout {
    dir: &'static str,
}

fn write_in(io: &TestWorld, at: Checkout, path: &str, content: &str) {
    let file = io.dir().join(at.dir).join(path);
    std::fs::create_dir_all(file.parent().expect("fixture parent")).expect("fixture directory");
    std::fs::write(file, content).expect("fixture file");
}

const A1: Checkout = Checkout { dir: "a1" };
const B: Checkout = Checkout { dir: "b" };
const A2: Checkout = Checkout { dir: "a2" };

/// Repository A: one crate `alpha`, two modules, a body each.
fn repository_a(io: &TestWorld, at: Checkout) {
    write_in(
        io,
        at,
        "Cargo.toml",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_in(
        io,
        at,
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"alpha\"\nversion = \"0.1.0\"\n",
    );
    write_in(io, at, "src/lib.rs", "mod a;\nmod b;\npub fn f() -> u8 {\n    a::g() + b::h()\n}\n");
    write_in(io, at, "src/a.rs", "pub fn g() -> u8 {\n    1\n}\n");
    write_in(io, at, "src/b.rs", "pub fn h() -> u8 {\n    2\n}\n");
}

/// Repository B: one crate `beta`, other bodies.
fn repository_b(io: &TestWorld, at: Checkout) {
    write_in(
        io,
        at,
        "Cargo.toml",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write_in(
        io,
        at,
        "Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"beta\"\nversion = \"0.1.0\"\n",
    );
    write_in(
        io,
        at,
        "src/lib.rs",
        "pub fn x() -> u32 {\n    let y = 3;\n    y * 7\n}\n\npub fn z() -> u32 {\n    x() + 1\n}\n",
    );
}

fn at(io: &TestWorld, checkout: Checkout) -> Checked {
    let root = io.dir().join(checkout.dir);
    engine_check_tests::with_opts_at(&root, 1, false, |opts| {
        super::check_with_opts(&root, opts, View::Person)
    })
}

/// A1, then B, then A2 in one home: (A1's check, A2's check).
fn a_b_then_a_new_worktree() -> (Checked, Checked) {
    let io = TestWorld::new();
    repository_a(&io, A1);
    repository_b(&io, B);
    repository_a(&io, A2);
    let a1 = at(&io, A1);
    let b = at(&io, B);
    assert!(b.engine().entered > 0, "B's cold check enters its own tasks:\n{}", b.profile);
    let a2 = at(&io, A2);
    (a1, a2)
}

#[test]
fn a_new_worktree_starts_from_its_own_workspaces_base() {
    let (a1, a2) = a_b_then_a_new_worktree();
    assert!(
        a1.entered(blaze_engine::Stage::Bodies) > 0,
        "A1's cold check enters its bodies, or the comparison proves nothing:\n{}",
        a1.profile
    );
    assert_eq!(
        a2.entered(blaze_engine::Stage::Bodies),
        0,
        "A2 entered body tasks A1's answer holds: it did not start from its workspace's base:\n{}",
        a2.profile
    );
    assert!(a2.engine().from_last, "A2 starts from a stored answer (A1's):\n{}", a2.profile);
    assert_eq!(
        (a2.errors, a2.status, &a2.ids),
        (a1.errors, a1.status, &a1.ids),
        "A2's answer is A1's"
    );
}

/// The control: with one pointer for the home, B's save is A2's base, so A2 enters A's bodies.
#[test]
fn unrelated_fresh_repo_reuses_toolchain_base_automatically() {
    let io = TestWorld::new();
    let shelf = lang_shelf(io.home());
    repository_a(&io, A1);
    repository_b(&io, B);
    let check_with_shelf = |checkout: Checkout| {
        let root = io.dir().join(checkout.dir);
        engine_check_tests::with_opts_at(&root, 2, false, |mut opts| {
            opts.toolchain = shelf;
            super::check_with_opts(&root, opts, View::Person)
        })
    };
    let a1 = check_with_shelf(A1);
    assert!(
        a1.entered(blaze_engine::Stage::Names) >= 5,
        "A1 cold check resolves 3 toolchain crates + alpha's units:\n{}",
        a1.profile
    );
    let b = check_with_shelf(B);
    assert!(
        b.engine().from_last,
        "unrelated repo B starts from `tool-base` fallback:\n{}",
        b.profile
    );
    // B has lib + test units (2 crates); core/alloc/std all stand from `tool-base`!
    assert_eq!(
        b.entered(blaze_engine::Stage::Names),
        2,
        "B enters only its own 2 units (all 3 toolchain crates stand from `tool-base`):\n{}",
        b.profile
    );
    assert!(
        b.entered(blaze_engine::Stage::Heads) < a1.entered(blaze_engine::Stage::Heads),
        "B reuses toolchain `ImplBucket`s from `tool-base`:\n{}",
        b.profile
    );
    assert_eq!(b.errors, 0, "B checks cleanly:\n{}", b.profile);
}

#[test]
fn toolchain_base_populates_cells_and_merges_from_work_rows() {
    let io = TestWorld::new();
    let shelf = lang_shelf(io.home());
    // A1 is a plain Rust crate (populates `tool-base` from `kept.answer.rows` on cold check).
    repository_a(&io, A1);
    // B is a different unrelated repo with a second edition / fresh build on top of `tool-base`
    // (`from_last == true`, so newly computed rows live in `kept.answer.work().rows`).
    repository_b(&io, B);
    let check_with_shelf = |checkout: Checkout| {
        let root = io.dir().join(checkout.dir);
        engine_check_tests::with_opts_at(&root, 2, false, |mut opts| {
            opts.toolchain = shelf;
            super::check_with_opts(&root, opts, View::Person)
        })
    };
    let a1 = check_with_shelf(A1);
    assert_eq!(a1.errors, 0, "A1 checks cleanly:\n{}", a1.profile);
    // Verify `tool-base` actually stored `cells` for every toolchain row's `defines`.
    use crate::store::Store as _;
    let opts = engine_check_tests::opts(&io, 2, false);
    let mut err = std::vec::Vec::new();
    let opened = crate::store::open_for_command(
        Some(crate::store::HomeRoot::UserHome(io.home().to_str().expect("UTF-8 home"))),
        None,
        &io.dir().join(A1.dir),
        A1.dir,
        &mut err,
    )
    .expect("open store");
    let mut store =
        crate::store::CommandStore::new(&opened.lent, false, opened.open_ns).expect("store");
    let ptr = crate::engine_answer::load_toolchain_base(
        &mut store,
        shelf,
        opts.place.target,
        &opts.tools,
    )
    .expect("load tool-base")
    .expect("tool-base exists")
    .expect("tool-base readable");
    let directory = crate::engine_answer::open_root(&mut store, ptr.root)
        .expect("open root")
        .expect("valid root");
    assert!(!directory.files.is_empty(), "tool-base root.files must contain its non-inline rows");
    let decoded = blaze_engine::pages::decode(ptr.root, |k| match store.get(k) {
        Ok(Some(held)) => Some(blaze_engine::pages::Sealed::hashed(k, held.bytes)),
        Ok(None) => None,
        Err(why) => panic!("the store refused a tool-base page: {why}"),
    })
    .expect("decode tool-base");
    assert!(!decoded.answer.rows.is_empty(), "tool-base holds toolchain rows");
    let mut expected_cells = 0usize;
    for (&name, row) in decoded.answer.rows.iter() {
        if !row.inline {
            assert!(
                decoded
                    .answer
                    .by_file
                    .get(&row.file)
                    .is_some_and(|members| members.binary_search(&name).is_ok()),
                "tool-base row {name:?} must be listed under its file {:?}",
                row.file
            );
            assert!(
                directory.files.contains_key(&row.file),
                "tool-base root.files must contain {:?} for row {name:?}",
                row.file
            );
        }
        for &(cell, digest) in row.defines.iter() {
            expected_cells += 1;
            let got = decoded.answer.cells.get(&blaze_engine::CellId { of: name, cell });
            assert_eq!(
                got.map(|&(d, _)| d),
                Some(digest),
                "tool-base must store cell digest for {name:?}/{cell:?}"
            );
        }
    }
    assert!(expected_cells > 0, "toolchain rows define cells that must be stored in tool-base");
    drop(store);
    drop(opened);
    let b = check_with_shelf(B);
    assert!(b.engine().from_last, "B starts from tool-base:\n{}", b.profile);
    assert_eq!(
        b.entered(blaze_engine::Stage::Names),
        2,
        "B reuses all toolchain Names from tool-base:\n{}",
        b.profile
    );
    assert_eq!(b.errors, 0, "B checks cleanly:\n{}", b.profile);
}

#[test]
fn incremental_edit_and_second_cold_repo_do_not_rewrite_toolchain_base() {
    let io = TestWorld::new();
    let shelf = lang_shelf(io.home());
    repository_a(&io, A1);
    repository_b(&io, B);
    let check_with_shelf = |checkout: Checkout| {
        let root = io.dir().join(checkout.dir);
        engine_check_tests::with_opts_at(&root, 2, false, |mut opts| {
            opts.toolchain = shelf;
            opts.driver = None;
            super::check_with_opts(&root, opts, View::Person)
        })
    };
    let read_tc_ptr = || {
        let opts = engine_check_tests::opts(&io, 2, false);
        let mut err = std::vec::Vec::new();
        let opened = crate::store::open_for_command(
            Some(crate::store::HomeRoot::UserHome(io.home().to_str().expect("UTF-8 home"))),
            None,
            &io.dir().join(A1.dir),
            A1.dir,
            &mut err,
        )
        .expect("open store");
        let mut store =
            crate::store::CommandStore::new(&opened.lent, false, opened.open_ns).expect("store");
        let ptr = crate::engine_answer::load_toolchain_base(
            &mut store,
            shelf,
            opts.place.target,
            &opts.tools,
        )
        .expect("load tool-base")
        .expect("tool-base exists")
        .expect("tool-base readable");
        ptr.key
    };
    let a1 = check_with_shelf(A1);
    assert_eq!(a1.errors, 0, "A1 cold check clean:\n{}", a1.profile);
    let key_after_cold = read_tc_ptr();
    // 1-line body edit in A1 with no --driver (the ready path is chosen, 0 toolchain rows touched).
    write_in(&io, A1, "src/a.rs", "pub fn g() -> u8 {\n    42\n}\n");
    let a1_edit = check_with_shelf(A1);
    assert_eq!(a1_edit.errors, 0, "A1 body edit clean:\n{}", a1_edit.profile);
    assert_eq!(read_tc_ptr(), key_after_cold, "body edit did not rewrite tool-base");
    // Unrelated repo B on the same toolchain also leaves tool-base untouched.
    let b = check_with_shelf(B);
    assert_eq!(b.errors, 0, "B cold check clean:\n{}", b.profile);
    assert_eq!(
        read_tc_ptr(),
        key_after_cold,
        "second cold repo on same toolchain did not rewrite tool-base"
    );
}

#[test]
fn stale_older_format_answer_in_worktree_falls_back_to_current_base() {
    use blaze_cas::Key as CasKey;
    use blaze_keyed::kind::{Namespace, Tag};

    let run_case = || -> Checked {
        let io = TestWorld::new();
        repository_a(&io, A1);
        repository_a(&io, A2);
        let a1 = at(&io, A1);
        assert!(a1.entered(blaze_engine::Stage::Bodies) > 0, "A1 cold check enters bodies");
        let a2_cold = at(&io, A2);
        assert_eq!(a2_cold.errors, 0);

        // Change only the pointer magic. A BELA answer can have live roots and a
        // valid certificate even after GC has collected its typed body records.
        let home = crate::store::Home::of(Some(crate::store::HomeRoot::UserHome(
            io.home().to_str().expect("UTF-8 home"),
        )))
        .expect("home");
        let lent = home
            .open_store(
                &blaze_cas::plain::Settings::default(),
                crate::store::Facts { boot: Some(1), nonce: 31 },
                std::alloc::Global,
            )
            .expect("open store");
        let answer_root_name = crate::engine_answer::root_name(A2.dir);
        let current_key =
            crate::engine_answer::load_pointer_from_lent(&lent, answer_root_name.as_str())
                .expect("store")
                .expect("A2 pointer")
                .expect("current answer")
                .key;
        let held = lent.get(&CasKey(current_key.0)).expect("store").expect("sealed pointer");
        let (pointer, leaves) =
            crate::seal::open(held.bytes, crate::seal::Plant::None).expect("valid seal");
        let mut stale_ptr = blaze_run::guarded::GuardedVec::from_slice(pointer);
        stale_ptr[..4].copy_from_slice(b"BELA");
        let sealed = crate::seal::seal(&stale_ptr, leaves).expect("seal stale ptr");
        drop(stale_ptr);
        let stale_key = CasKey(blaze_ids::ContentId::of("blaze-cli engine-check pointer", &sealed));
        lent.put(&stale_key, Namespace::LOCAL, Tag(1), &sealed).expect("put stale ptr");
        lent.root_for(answer_root_name.as_str(), &[stale_key], blaze_cas::plain::ROOT_LIFE_NS)
            .expect("root stale ptr");
        lent.commit().expect("commit stale ptr");
        assert!(matches!(
            crate::engine_answer::load_pointer_from_lent(&lent, answer_root_name.as_str())
                .expect("store"),
            Some(Err(crate::engine_answer::Unreadable::Older))
        ));
        drop(lent);
        drop(sealed);
        drop(answer_root_name);

        let a2_after = at(&io, A2);
        a2_after
    };

    let fixed = run_case();
    assert!(
        fixed.engine().from_last,
        "stale BELA own answer must fall back to A1's current base:\n{}",
        fixed.profile
    );
    assert_eq!(
        fixed.entered(blaze_engine::Stage::Bodies),
        0,
        "stale BELA fallback enters 0 bodies:\n{}",
        fixed.profile
    );
    assert_eq!(
        fixed.entered(blaze_engine::Stage::Names),
        0,
        "stale BELA fallback enters 0 names:\n{}",
        fixed.profile
    );
    assert_eq!(fixed.errors, 0);
    // The adopted base is said, with why A2's own answer was not read: never a silent swap.
    assert!(
        fixed.profile.contains("base         another worktree's workspace base; this checkout's own answer not used: unreadable ("),
        "the profile names the base and why A2's own answer was not used:\n{}",
        fixed.profile
    );
}
#[test]
fn stale_older_tools_answer_in_worktree_falls_back_to_current_binary_base() {
    let check_with = |io: &TestWorld, checkout: Checkout, older_tools: bool| {
        let root = io.dir().join(checkout.dir);
        engine_check_tests::with_opts_at(&root, 1, false, |mut opts| {
            if older_tools {
                opts.producers = opts.producers.planted_for_tests(
                    blaze_ids::producer::Row::BodyChecker,
                    b"an older body checker",
                );
                opts.tools = crate::engine_store::tools(&crate::home::tools(
                    &opts.producers,
                    crate::lints::Lints::NONE.rules,
                ));
            }
            super::check_with_opts(&root, opts, View::Person)
        })
    };

    let run_case = || -> Checked {
        let io = TestWorld::new();
        repository_a(&io, A1);
        repository_a(&io, A2);
        // A2 checked earlier with an older binary (older BodyChecker producer hash).
        let a2_old = check_with(&io, A2, true);
        assert!(a2_old.entered(blaze_engine::Stage::Bodies) > 0);
        // User upgrades binary and checks A1 first, publishing a current-binary workspace base.
        let a1_new = check_with(&io, A1, false);
        assert!(a1_new.entered(blaze_engine::Stage::Bodies) > 0);
        // Now user checks A2 with the current binary: A2's own answer is older-tools,
        // so it should automatically adopt A1's current-binary workspace base!
        let a2_new = check_with(&io, A2, false);
        a2_new
    };

    let fixed = run_case();
    assert!(fixed.engine().from_last, "A2 must reuse A1's current-binary base:\n{}", fixed.profile);
    assert_eq!(
        fixed.entered(blaze_engine::Stage::Bodies),
        0,
        "A2 must enter 0 bodies by adopting A1's current-binary base:\n{}",
        fixed.profile
    );
    assert_eq!(fixed.errors, 0);
    assert!(
        fixed.profile.contains("base         another worktree's workspace base; this checkout's own answer not used: written by other tools"),
        "the profile names the adopted base and why A2's own answer was not used:\n{}",
        fixed.profile
    );
}
