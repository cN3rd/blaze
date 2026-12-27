use super::{MANIFEST, View, check, check_with_opts, engine_check_tests, functions, write};
use blaze_engine::Stage;
use std::path::Path;

struct Fixture {
    dir: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl Fixture {
    fn path(&self) -> &Path {
        &self.root
    }

    fn dir(&self) -> &Path {
        self.dir.path()
    }
}

fn fixture() -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix("blaze-port-c-")
        .tempdir_in(std::env::current_dir().expect("working directory"))
        .expect("test directory");
    let root = dir.path().join("ws");
    std::fs::create_dir(&root).expect("checkout");
    Fixture { dir, root }
}

fn project() -> Fixture {
    let dir = fixture();
    write(dir.path(), "Cargo.toml", MANIFEST);
    dir
}

fn workspace() -> Fixture {
    let dir = project();
    write(dir.path(), "src/lib.rs", &(0..10).map(|i| format!("mod m{i};\n")).collect::<String>());
    for i in 0..10 {
        write(dir.path(), &format!("src/m{i}.rs"), &functions(100));
    }
    dir
}

#[test]
fn a_bad_import_is_one_error_at_its_segment() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\nuse crate::nope::Thing;\n");
    let bad = check(root);
    assert_eq!((bad.failures, bad.errors, bad.status), (0, 1, Some(1)), "{}", bad.rendered);
    assert!(
        bad.rendered.contains("lib.rs:2:12: error[unresolved]: no `nope` in `crate`"),
        "{}",
        bad.rendered
    );
    write(root, "src/lib.rs", "pub fn f() -> u8 {\n    1\n}\nuse crate::nope::Thing;\n");
    let moved = check(root);
    assert_eq!((moved.errors, moved.status), (1, Some(1)), "{}", moved.rendered);
    assert!(
        moved.rendered.contains("lib.rs:4:12: error[unresolved]: no `nope` in `crate`"),
        "{}",
        moved.rendered
    );
    write(
        root,
        "src/lib.rs",
        "pub fn f() -> u8 {\n    1\n}\nmod nope { pub struct Thing; }\nuse crate::nope::Thing;\n",
    );
    let fixed = check(root);
    assert_eq!((fixed.errors, fixed.status), (0, Some(0)), "{}", fixed.rendered);
}

#[test]
fn an_edit_of_one_body_reparses_that_body_alone() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\npub fn g() -> u8 { 2 }\n");
    let first = check(root);
    assert!(first.status == Some(0) && first.entered(Stage::Bodies) >= 2, "{}", first.profile);
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\npub fn g() -> u8 { 3 }\n");
    let edited = check(root);
    assert_eq!((edited.status, edited.entered(Stage::Bodies)), (Some(0), 2), "{}", edited.profile);
}

#[test]
fn a_body_type_error_is_found_over_records_and_kept() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() -> u32 { \"x\" }\npub fn g() -> u32 { 1 }\n");
    let cold = check(root);
    assert_eq!((cold.errors, cold.status), (1, Some(1)), "{}", cold.rendered);
    assert!(cold.ids.iter().any(|(code, _)| code == "types"), "{:?}", cold.ids);
    let repeat = check(root);
    assert!(repeat.errors == 1 && repeat.stood(), "{}", repeat.profile);
    write(root, "src/lib.rs", "pub fn f() -> u32 { \"x\" }\npub fn g() -> u64 { 1 }\n");
    let edited = check(root);
    assert_eq!(edited.entered(Stage::Bodies), 2, "{}", edited.profile);
}

#[test]
fn a_body_edit_reruns_no_surface_and_a_signature_edit_one() {
    let dir = workspace();
    let root = dir.path();
    let first = check(root);
    assert_eq!(first.failures, 0, "{}", first.profile);
    write(
        root,
        "src/m3.rs",
        &functions(100).replace("fn f00003() {}", "fn f00003() { let _x = 1; }"),
    );
    let body = check(root);
    assert_eq!(
        (body.entered(Stage::Names), body.entered(Stage::Bodies)),
        (0, 2),
        "{}",
        body.profile
    );
    write(
        root,
        "src/m3.rs",
        &functions(100).replace("fn f00003() {}", "fn f00003(_x: u8) { let _x = 1; }"),
    );
    let signature = check(root);
    assert_eq!(signature.entered(Stage::Names), 0, "{}", signature.profile);
    write(
        root,
        "src/m3.rs",
        &(functions(100).replace("fn f00003() {}", "fn f00003(_x: u8) { let _x = 1; }")
            + "pub fn added() {}\n"),
    );
    let item = check(root);
    assert!(item.entered(Stage::Names) > 0, "{}", item.profile);
}

#[test]
fn a_signature_edit_in_a_binary_reruns_its_names() {
    let dir = fixture();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"hello\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write(root, "src/main.rs", "fn main() {}\n");
    let cold = check(root);
    assert_eq!(cold.failures, 0, "{}", cold.profile);
    let names = cold.entered(Stage::Names);
    assert!(names > 1, "{}", cold.profile);
    write(root, "src/main.rs", "fn main() { let _x = 1; }\n");
    let body = check(root);
    assert_eq!(body.entered(Stage::Names), 0, "{}", body.profile);
    write(root, "src/main.rs", "fn main() { let _x = 1; }\npub fn extra(_x: u8) {}\n");
    let signature = check(root);
    let again = signature.entered(Stage::Names);
    assert!(again > 0 && again <= names, "{again} of {names}\n{}", signature.profile);
}

#[test]
fn a_check_without_names_says_names_were_not_checked() {
    let dir = fixture();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"lockless\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nserde = \"1\"\n",
    );
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\n");
    let hollow = check(root);
    assert_eq!(hollow.failures, 0, "{}", hollow.profile);
    assert!(
        hollow.rendered.contains("NOT checked: names:")
            && hollow.rendered.contains("NOT checked: types:")
            && hollow.rendered.contains("NOT checked: borrows:"),
        "{}",
        hollow.rendered
    );
    assert_eq!(hollow.status, Some(4), "{}", hollow.rendered);
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"lockless\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    let whole = check(root);
    assert_eq!(whole.failures, 0, "{}", whole.profile);
    assert_eq!(whole.status, Some(0), "{}", whole.rendered);
    assert!(!whole.rendered.contains("NOT checked:"), "{}", whole.rendered);
}

#[test]
fn a_clean_check_says_incomplete_and_exits_3() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\n");
    let clean = check(root);
    assert_eq!(clean.status, Some(0), "{}", clean.profile);
    assert!(
        !clean.rendered.contains("NOT checked: borrows") && !clean.rendered.contains("incomplete"),
        "{}",
        clean.rendered
    );
    let broken_dir = project();
    write(broken_dir.path(), "src/lib.rs", "pub fn f() -> u8 { 1 }\nfn fn\n");
    let broken = check(broken_dir.path());
    assert!(broken.status == Some(1) && broken.errors >= 1, "{}", broken.rendered);
}

#[test]
fn an_included_file_is_a_part_of_the_file_that_includes_it() {
    let dir = project();
    let root = dir.path();
    write(
        root,
        "src/lib.rs",
        "mod rules {\n    include!(\"rules.rs\");\n}\npub fn f() -> u8 { 1 }\n",
    );
    write(root, "src/rules.rs", "pub struct A;\npub fn g() -> A { A }\npub fn h() -> A { A }\n");
    let whole = check(root);
    assert_eq!(whole.failures, 0, "{}", whole.rendered);
    assert!(!whole.rendered.contains("which no manifest's targets"), "{}", whole.rendered);
    assert!(whole.entered(Stage::Outlines) >= 2, "{}", whole.profile);
}

#[test]
fn a_crate_root_named_mod_rs_is_read_under_its_own_path() {
    let dir = fixture();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[package]\nname = \"rooted\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[lib]\npath = \"lib/mod.rs\"\n",
    );
    write(root, "lib/mod.rs", "mod inner;\npub use inner::A;\npub fn f() -> u8 { 1 }\n");
    write(root, "lib/inner/mod.rs", "pub struct A;\n");
    let whole = check(root);
    assert_eq!(whole.failures, 0, "{}", whole.profile);
    assert_eq!(
        (whole.errors, whole.entered(Stage::Outlines) >= 2, whole.entered(Stage::Names) > 0),
        (0, true, true),
        "{}",
        whole.rendered
    );
}

#[test]
fn records_outlive_the_packs_merge() {
    let dir = workspace();
    let root = dir.path();
    let cold = check(root);
    assert_eq!(cold.failures, 0, "{}", cold.profile);
    for edit in 0..12 {
        write(root, "src/m3.rs", &format!("{}fn more{edit}() {{}}\n", functions(100)));
        let edited = check(root);
        assert!(
            edited.failures == 0 && edited.engine().entered >= 1,
            "edit {edit}:\n{}",
            edited.profile
        );
    }
    let again = check(root);
    assert!(again.stood(), "{}", again.profile);
    write(root, "src/m3.rs", &functions(100));
    let undone = check(root);
    assert_eq!((undone.status, &undone.words), (cold.status, &cold.words), "{}", undone.profile);
}

#[test]
fn an_undo_keeps_every_file_for_the_next_edit() {
    let dir = workspace();
    let root = dir.path();
    let cold = check(root);
    write(root, "src/m3.rs", &format!("{}fn more() {{}}\n", functions(100)));
    let edited = check(root);
    assert!(edited.engine().entered >= 1, "{}", edited.profile);
    write(root, "src/m3.rs", &functions(100));
    let undone = check(root);
    assert_eq!((undone.status, &undone.words), (cold.status, &cold.words), "{}", undone.profile);
    write(root, "Cargo.toml", &format!("{MANIFEST}\n[dependencies]\nfar = \"1\"\n"));
    let after = check(root);
    assert!(after.failures == 0 && !after.rendered.contains("NoFile"), "{}", after.profile);
}

#[test]
fn a_syntax_error_inside_a_body_is_one_error_at_its_line() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() -> u8 { 1 }\npub fn g() {\n    let x = ;\n}\n");
    let broken = check(root);
    assert_eq!(
        (broken.failures, broken.errors, broken.status),
        (0, 1, Some(1)),
        "{}",
        broken.rendered
    );
    assert!(broken.rendered.contains("lib.rs:3:12"), "{}", broken.rendered);
}

#[test]
fn a_missing_module_file_is_one_finding_at_its_mod_line() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "pub fn f() {}\nmod x;\n");
    let missing = check(root);
    assert_eq!(
        (missing.failures, missing.errors, missing.status),
        (0, 1, Some(1)),
        "{}",
        missing.rendered
    );
    assert!(
        missing.rendered.contains("src/x.rs")
            && missing.rendered.contains("src/x/mod.rs")
            && missing.rendered.contains("lib.rs:2"),
        "{}",
        missing.rendered
    );
}

#[test]
fn creating_a_missing_module_file_clears_its_error() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "mod x;\npub use x::f;\n");
    let missing = check(root);
    assert!(missing.errors > 0, "{}", missing.profile);
    write(root, "src/x.rs", "pub fn f() {}\n");
    let created = check(root);
    assert_eq!(
        (created.failures, created.errors),
        (0, 0),
        "{:?} {:?}\n{}",
        created.ids,
        created.words,
        created.profile
    );
    assert!(created.words.is_empty(), "{:?}\n{}", created.words, created.profile);
}

#[test]
fn the_fresh_home_oracle_sees_a_missing_file() {
    let stale = project();
    write(stale.path(), "src/lib.rs", "mod x;\npub use x::f;\n");
    let missing = check(stale.path());
    let fresh = project();
    write(fresh.path(), "src/lib.rs", "mod x;\npub use x::f;\n");
    write(fresh.path(), "src/x.rs", "pub fn f() {}\n");
    let whole = check(fresh.path());
    assert_ne!((missing.errors, &missing.words), (whole.errors, &whole.words));
}

#[test]
fn clap_suggests_misspelled_options() {
    let error = blaze_cli_spec::clap_app::parse(&["check", "--alow-unsafe"])
        .err()
        .expect("misspelled option must fail");
    assert!(error.to_string().contains("--allow-unsafe"), "{error}");
}

#[test]
fn edits_of_module_files_answer_as_a_fresh_home() {
    let dir = project();
    let root = dir.path();
    write(root, "src/lib.rs", "mod x;\npub use x::f;\n");
    let _ = check(root);
    for (lib, path, text) in [
        ("mod x;\npub use x::f;\n", "src/x.rs", Some("pub fn f() {}\n")),
        ("mod x;\npub use x::g;\n", "src/x.rs", Some("pub fn f() {}\n")),
        ("mod x;\npub use x::g;\n", "src/x/mod.rs", Some("pub fn g() {}\n")),
        ("mod x;\npub use x::g;\n", "src/x/mod.rs", None),
        ("mod x;\npub use x::f;\n", "src/x.rs", Some("pub fn f() {}\n")),
    ] {
        for old in ["src/x.rs", "src/x/mod.rs"] {
            let _ = std::fs::remove_file(root.join(old));
        }

        write(root, "src/lib.rs", lib);
        if let Some(text) = text {
            write(root, path, text);
        }
        let edited = check(root);
        let fresh = project();
        write(fresh.path(), "src/lib.rs", lib);
        if let Some(text) = text {
            write(fresh.path(), path, text);
        }
        let whole = check(fresh.path());
        assert_eq!(
            (edited.errors, edited.status, &edited.ids, &edited.words),
            (whole.errors, whole.status, &whole.ids, &whole.words),
            "edit of {path} differs from a fresh checkout:\nEDITED: {}\nFRESH: {}",
            edited.rendered,
            whole.rendered
        );
        let again = check(root);
        assert!(again.stood(), "unchanged repeat of {path}:\n{}", again.profile);
    }
}

#[test]
fn a_second_worktree_answers_from_the_first_ones_records() {
    let dir = fixture();
    let tree = |root: &Path| {
        write(root, "Cargo.toml", MANIFEST);
        write(
            root,
            "src/lib.rs",
            "mod a;\nmod b;\npub fn f() -> u8 {\n    a::g()\n}\nuse crate::nope::Thing;\n",
        );
        write(root, "src/a.rs", "pub fn g() -> u8 { 1 }\n");
        write(root, "src/b.rs", "pub fn h() -> u8 { 2 }\n");
    };
    let one_root = dir.dir().join("one");
    let two_root = dir.dir().join("two");
    tree(&one_root);
    tree(&two_root);
    let at = |root: &Path| {
        engine_check_tests::with_opts_at(root, 1, false, |opts| {
            check_with_opts(root, opts, View::Person)
        })
    };
    let one = at(&one_root);
    assert!(one.errors > 0 && one.engine().entered > 0, "{}", one.profile);
    let two = at(&two_root);
    assert_eq!(two.engine().entered, 0, "{}\n{}", two.profile, one.profile);
    assert_eq!((two.errors, two.status, &two.ids), (one.errors, one.status, &one.ids));
    let fresh = fixture();
    let fresh_root = fresh.dir().join("two");
    tree(&fresh_root);
    let fresh_result = at(&fresh_root);
    assert_eq!(
        (two.errors, two.status, &two.ids),
        (fresh_result.errors, fresh_result.status, &fresh_result.ids)
    );
    write(&two_root, "src/b.rs", "pub fn h() -> u8 { 3 }\n");
    let edited = at(&two_root);
    assert_eq!(
        (edited.entered(Stage::Bodies), edited.entered(Stage::Names), edited.errors),
        (2, 0, one.errors),
        "{}",
        edited.profile
    );
    assert!(at(&one_root).stood(), "the first checkout's answer must stand");
    assert!(at(&two_root).stood(), "the second checkout's unchanged answer must stand");
}

#[test]
fn an_answer_with_errors_is_certified_and_asked_again_when_its_input_moves() {
    let tree = |root: &Path| {
        write(root, "Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n");
        write(
            root,
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write(
            root,
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\na = { path = \"../a\" }\n",
        );
        write(root, "b/src/lib.rs", "pub fn h() -> u8 {\n    a::f()\n}\n");
    };
    let dir = fixture();
    let root = dir.path();
    tree(root);
    std::fs::create_dir_all(root.join("a/src")).expect("crate source directory");
    std::fs::write(root.join("a/src/lib.rs"), b"pub fn f() -> u8 {\n    1\n}\n// \xff\xfe\n")
        .expect("invalid UTF-8 fixture");
    let first = check(root);
    assert!(first.errors > 0, "{}", first.profile);
    let repeat = check(root);
    assert!(
        repeat.stood() && (repeat.errors, repeat.failures) == (first.errors, first.failures),
        "{}",
        repeat.profile
    );
    write(root, "a/src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n");
    let fixed = check(root);
    assert_eq!((fixed.errors, fixed.failures), (0, 0), "{}", fixed.profile);
    let fresh_dir = fixture();
    tree(fresh_dir.path());
    write(fresh_dir.path(), "a/src/lib.rs", "pub fn f() -> u8 {\n    1\n}\n");
    let whole = check(fresh_dir.path());
    assert_eq!((fixed.status, &fixed.words), (whole.status, &whole.words));
}

#[test]
fn reflect_patch_flag_parses_across_core_commands() {
    use blaze_proc_macro::hook::ComptimePatch;
    for sub in ["check", "build", "run", "test"] {
        for (extra, expected) in [
            (None, ComptimePatch::On),
            (Some("--no-reflect-patches"), ComptimePatch::Off),
            (Some("--no-patches"), ComptimePatch::Off),
        ] {
            let mut words = vec![sub];
            words.extend(extra);
            let parsed = crate::clap_app::parse(&words).expect("parse reflection switch");
            let mut flags = crate::Flags::empty();
            flags.no_reflect_patches =
                parsed.flag("no-reflect-patches") || parsed.flag("no-patches");
            assert_eq!(flags.reflect_patches(), expected, "{sub} {extra:?}");
        }
    }
}

#[test]
fn manifest_path_flag_parses_across_core_commands_and_ignores_passthrough() {
    for sub in ["check", "build", "run", "test"] {
        for words in [
            vec![sub, "--manifest-path", "apps/Cargo.toml"],
            vec![sub, "--manifest-path=apps/Cargo.toml"],
        ] {
            let parsed = crate::clap_app::parse(&words).expect("parse manifest path");
            assert_eq!(parsed.opt("manifest-path"), Some("apps/Cargo.toml"));
            let opts = crate::CheckOpts {
                manifest_path: parsed.opt("manifest-path"),
                ..Default::default()
            };
            assert_eq!(opts.engine_flags().expect("flags").manifest_path, Some("apps/Cargo.toml"));
        }
        assert!(crate::clap_app::parse(&[sub, "--manifest-path"]).is_err(), "{sub} missing path");
        assert!(
            crate::clap_app::parse(&[sub, "--manifest", "apps/Cargo.toml"]).is_err(),
            "{sub} bad alias"
        );
    }
    let parsed = crate::clap_app::parse(&["run", "--", "--manifest-path", "child/Cargo.toml"])
        .expect("passthrough");
    assert_eq!(parsed.opt("manifest-path"), None);
    assert_eq!(parsed.passthrough(), ["--manifest-path", "child/Cargo.toml"]);
}

#[test]
fn open_flag_is_opt_in_for_run_and_refused_on_check() {
    use blaze_run::viewer::OpenExplore;
    let default = crate::clap_app::parse(&["run"]).expect("run");
    assert!(!default.flag("open"));
    assert_eq!(
        crate::RunOpts::default().engine_flags().expect("default run").open,
        OpenExplore::No
    );
    let open = crate::clap_app::parse(&["run", "--open", "--", "--open"]).expect("run --open");
    assert!(open.flag("open"));
    assert_eq!(open.passthrough(), ["--open"]);
    let hot = crate::clap_app::parse(&["run", "--hot", "--", "--hot"]).expect("run --hot");
    assert!(hot.flag("live") || hot.flag("hot"));
    assert_eq!(hot.passthrough(), ["--hot"]);
    for invalid in [["check", "--open"], ["check", "--live"]] {
        assert!(crate::clap_app::parse(&invalid).is_err(), "{invalid:?}");
    }
    let manual = crate::Flags { open: OpenExplore::Open, ..crate::Flags::empty() };
    assert!(crate::check_command::refuse_not_taken(&manual).is_err());
}

#[test]
fn flags_rerun_command_preserves_subcommand_flags_and_passthrough() {
    let frame = blaze_mem::Frame::with_reserve(1 << 16, blaze_mem::Tag::Other).expect("frame");
    for sub in ["check", "build", "run", "test"] {
        let flags = crate::Flags { subcommand: sub, ..crate::Flags::empty() };
        assert_eq!(flags.rerun_command_in(&frame), sub);
    }
    let mut run = crate::RunOpts::default();
    run.check.checkout = Some("app");
    run.check.offline = true;
    run.args = vec!["--offline"];
    let flags = run.engine_flags().expect("run flags");
    assert_eq!(flags.rerun_command_in(&frame), "run app --offline -- --offline");
    let mut test = crate::TestOpts::default();
    test.run.check.packages = vec!["grep", "ignore"];
    test.run.args = vec!["my_test"];
    assert_eq!(
        test.engine_flags().expect("test flags").rerun_command_in(&frame),
        "test -p grep -p ignore -- my_test"
    );
}

fn checked_with_producer(
    root: &Path,
    row: Option<(blaze_ids::producer::Row, &'static str)>,
) -> super::Checked {
    engine_check_tests::with_opts_at(root, 1, false, |mut opts| {
        let producers = match row {
            Some((row, older)) => blaze_ids::producer::Producers::for_tests(b"test")
                .planted_for_tests(row, older.as_bytes()),
            None => blaze_ids::producer::Producers::for_tests(b"test"),
        };
        opts.tools = crate::engine_store::tools(&crate::home::tools(
            &producers,
            crate::lints::Lints::NONE.rules,
        ));
        opts.producers = producers;
        check_with_opts(root, opts, View::Person)
    })
}

#[test]
fn a_body_record_of_an_older_checker_is_made_again() {
    use blaze_ids::producer::Row;
    let dir = project();
    write(dir.path(), "src/lib.rs", "pub fn f() -> u32 { \"x\" }\npub fn g() -> u32 { 1 }\n");
    let older =
        checked_with_producer(dir.path(), Some((Row::BodyChecker, "an older body checker")));
    assert!(older.entered(Stage::Bodies) >= 2, "{}", older.profile);
    let today = checked_with_producer(dir.path(), None);
    assert!(today.entered(Stage::Bodies) >= 2, "{}", today.profile);
    let again = checked_with_producer(dir.path(), None);
    assert_eq!(again.entered(Stage::Bodies), 0, "{}", again.profile);
}

#[test]
fn a_moved_names_producer_leaves_body_records_standing() {
    use blaze_ids::producer::Row;
    let dir = project();
    write(dir.path(), "src/lib.rs", "pub fn f() -> u32 { \"x\" }\npub fn g() -> u32 { 1 }\n");
    let today = checked_with_producer(dir.path(), None);
    assert!(today.entered(Stage::Bodies) >= 2, "{}", today.profile);
    let by_names = checked_with_producer(dir.path(), Some((Row::Names, "an older names solver")));
    assert!(by_names.entered(Stage::Names) > 0, "{}", by_names.profile);
    assert_eq!(by_names.entered(Stage::Bodies), 0, "{}", by_names.profile);
    let by_checker =
        checked_with_producer(dir.path(), Some((Row::BodyChecker, "an older body checker")));
    assert!(by_checker.entered(Stage::Bodies) >= 2, "{}", by_checker.profile);
}

#[test]
fn a_moved_body_checker_enters_its_bodies_alone() {
    use blaze_ids::producer::Row;
    let dir = project();
    write(dir.path(), "src/lib.rs", "pub fn f() -> u32 { \"x\" }\npub fn g() -> u32 { 1 }\n");
    let first = checked_with_producer(dir.path(), None);
    assert!(
        first.entered(Stage::Bodies) >= 2 && first.entered(Stage::Names) > 0,
        "{}",
        first.profile
    );
    let moved =
        checked_with_producer(dir.path(), Some((Row::BodyChecker, "an older body checker")));
    assert!(moved.engine().from_last && !moved.engine().certified, "{}", moved.profile);
    assert!(moved.entered(Stage::Bodies) >= 2, "{}", moved.profile);
    for stage in Stage::ALL.iter().filter(|stage| **stage != Stage::Bodies) {
        assert_eq!(moved.entered(*stage), 0, "{stage:?}\n{}", moved.profile);
    }
    assert_eq!((moved.errors, moved.status), (first.errors, first.status));
}

#[test]
fn windows_banner_suppression_and_user_home_resolution() {
    use crate::env::{WINDOWS_EXPERIMENTAL_BANNER, show_windows_banner};
    assert!(WINDOWS_EXPERIMENTAL_BANNER.contains("Windows support is experimental in v0.2"));
    assert!(WINDOWS_EXPERIMENTAL_BANNER.contains("#1389"));
    for command in ["mcp", "toolchain", "sysroot"] {
        assert!(
            !show_windows_banner(command),
            "{command} must not print to a machine-consumed stream"
        );
    }
    for command in ["check", "build", "run", "test"] {
        assert!(show_windows_banner(command), "{command}");
    }
    let resolved = crate::user_home().expect("read user home");
    if cfg!(unix) {
        assert_eq!(
            resolved,
            std::env::var("HOME").ok(),
            "Unix HOME is taken from the real process environment"
        );
    }
}

#[test]
fn build_and_check_parse_repeated_and_comma_separated_targets() {
    use crate::graph::TargetTriple::{Aarch64UnknownLinuxGnu, X86_64UnknownLinuxGnu};
    let expected = &[X86_64UnknownLinuxGnu, Aarch64UnknownLinuxGnu];
    for targets in [
        vec!["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"],
        vec![" x86_64-unknown-linux-gnu , aarch64-unknown-linux-gnu , x86_64-unknown-linux-gnu "],
    ] {
        let check = crate::CheckOpts { targets, ..Default::default() };
        assert_eq!(check.engine_flags().expect("check targets").targets(), expected);
        let build = crate::BuildOpts {
            run: crate::RunOpts { check, ..Default::default() },
            ..Default::default()
        };
        assert_eq!(build.engine_flags().expect("build targets").targets(), expected);
    }
    for bad in [
        "",
        ",x86_64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu, ,aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu,",
    ] {
        let opts = crate::CheckOpts { targets: vec![bad], ..Default::default() };
        assert!(
            matches!(opts.engine_flags(), Err(crate::CliError::Usage(message)) if message.contains("empty triple")),
            "{bad:?}"
        );
    }
    if let Some(host) = crate::graph::TargetTriple::host() {
        let opts =
            crate::CheckOpts { targets: vec!["native", host.as_str()], ..Default::default() };
        assert_eq!(opts.engine_flags().expect("native alias").targets(), &[host]);
    }
}

#[test]
fn build_routes_binaries_under_their_target_directories() {
    use crate::graph::TargetTriple::{Aarch64UnknownLinuxGnu, X86_64UnknownLinuxGnu};
    let frame =
        blaze_mem::Frame::with_reserve(1 << 16, blaze_mem::Tag::Other).expect("output paths frame");
    let both = || crate::BuildOpts {
        run: crate::RunOpts {
            check: crate::CheckOpts {
                targets: vec!["x86_64-unknown-linux-gnu,aarch64-unknown-linux-gnu"],
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let mut specified = both();
    specified.out_dir = Some("target/release/");
    let flags = specified.engine_flags().expect("multi-target build with directory");
    assert_eq!(flags.targets(), &[X86_64UnknownLinuxGnu, Aarch64UnknownLinuxGnu]);
    assert_eq!(
        crate::build::output_path_in(&flags, X86_64UnknownLinuxGnu, "app", &frame),
        Some("target/release/x86_64-unknown-linux-gnu/app")
    );
    assert_eq!(
        crate::build::output_path_in(&flags, Aarch64UnknownLinuxGnu, "app", &frame),
        Some("target/release/aarch64-unknown-linux-gnu/app")
    );
    let defaults = both().engine_flags().expect("multi-target build without directory");
    assert_eq!(
        crate::build::output_path_in(&defaults, X86_64UnknownLinuxGnu, "app", &frame),
        Some("target/blaze/x86_64-unknown-linux-gnu/app")
    );
    let mut one = crate::BuildOpts::default();
    one.run.check.targets = vec!["x86_64-unknown-linux-gnu,x86_64-unknown-linux-gnu"];
    let flags = one.engine_flags().expect("one distinct target");
    assert_eq!(crate::build::output_path_in(&flags, X86_64UnknownLinuxGnu, "app", &frame), None);
    one.output = Some("./existing");
    let flags = one.engine_flags().expect("single-target explicit output");
    assert_eq!(
        crate::build::output_path_in(&flags, X86_64UnknownLinuxGnu, "app", &frame),
        Some("./existing")
    );
    one.output = None;
    one.out_dir = Some("./artifacts");
    let flags = one.engine_flags().expect("single-target directory");
    assert_eq!(
        crate::build::output_path_in(&flags, X86_64UnknownLinuxGnu, "app", &frame),
        Some("./artifacts/app")
    );
}

#[test]
fn directory_read_hint_parses_without_consuming_program_arguments() {
    let parsed =
        crate::clap_app::parse(&["run", "--grant", "fs-read=.", ".", "--", "ends up underfull"])
            .expect("parse directory grant");
    assert_eq!(parsed.pre_passthrough_positionals(), ["."]);
    assert_eq!(parsed.passthrough(), ["ends up underfull"]);
    assert_eq!(parsed.opt_all("grant"), ["fs-read=."]);
    let mut grants = crate::grant_spec::GrantSpec::new_in(blaze_own::testing::heap().alloc());
    grants.parse_shorthand("fs-read=.").expect("shorthand");
    assert_eq!(
        grants.encode_wire(blaze_own::testing::heap().alloc()).expect("grant wire").as_str(),
        "1:fs-read=."
    );
}

#[test]
fn extract_packages_handles_all_forms_and_passthrough() {
    let parsed = crate::clap_app::parse(&[
        "run",
        "-p",
        "blaze-own",
        "--package",
        "blaze-int",
        "--package=blaze-sim",
        "-p=blaze-rng",
        "--",
        "-p",
        "ignored",
    ])
    .expect("package options");
    assert_eq!(parsed.opt_all("package"), ["blaze-own", "blaze-int", "blaze-sim", "blaze-rng"]);
    assert_eq!(parsed.passthrough(), ["-p", "ignored"]);
    let opts = crate::CheckOpts { packages: parsed.opt_all("package"), ..Default::default() };
    assert_eq!(
        opts.engine_flags().expect("packages").packages,
        ["blaze-own", "blaze-int", "blaze-sim", "blaze-rng"]
    );
    let none = crate::clap_app::parse(&["check"]).expect("no packages");
    assert!(none.opt_all("package").is_empty());
}

#[test]
fn cli_spec_wires_help_build_rename_and_flags() {
    assert!(crate::clap_app::help(None).contains("build"));
    assert!(crate::clap_app::help(Some("build")).contains("build"));
    let build = crate::clap_app::parse(&[
        "build",
        "app_dir",
        "-p",
        "a",
        "--package=b",
        "--bin",
        "main",
        "-o",
        "./out",
        "--workers",
        "4",
        "--stats",
    ])
    .expect("build flags");
    assert_eq!(build.pre_passthrough_positionals(), ["app_dir"]);
    assert_eq!(build.opt_all("package"), ["a", "b"]);
    assert_eq!(build.opt("bin"), Some("main"));
    assert_eq!(build.opt("output"), Some("./out"));
    assert_eq!(build.opt("workers"), Some("4"));
    assert!(build.flag("stats"));
    let check = crate::clap_app::parse(&[
        "check",
        "--fix",
        "id1",
        "id2",
        "--view=json",
        "--color=never",
        "--driver=ready",
        "--names-oracle",
        "--block-scopes=bodies",
    ])
    .expect("check flags");
    assert_eq!(check.opt_span("fix"), Some((2, 4)));
    assert_eq!(check.opt("view"), Some("json"));
    assert_eq!(check.opt("driver"), Some("ready"));
    assert!(check.flag("names-oracle"));
    assert!(crate::clap_app::parse(&["export"]).is_err(), "old export command is retired");
    let jit = crate::clap_app::parse(&[
        "build",
        "--jit",
        "--allow-unsafe",
        "--grants",
        "{\"net\":true}",
        "--grant",
        "fs=ro:.",
    ])
    .expect("JIT flags");
    assert!(jit.flag("jit") && jit.flag("allow-unsafe"));
    assert_eq!(jit.opt_all("grants"), ["{\"net\":true}"]);
    assert_eq!(jit.opt_all("grant"), ["fs=ro:."]);
    let compile_all = crate::clap_app::parse(&["build", "--compile-all"]).expect("eager build");
    assert!(compile_all.flag("compile-all"));
    for removed in [
        vec!["build", "--aot"],
        vec!["build", "--standalone"],
        vec!["build", "--deny-stubs"],
        vec!["check", "--allow-unsafe-script=cc"],
    ] {
        assert!(crate::clap_app::parse(&removed).is_err(), "{removed:?}");
    }
}
