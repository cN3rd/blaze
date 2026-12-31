use super::{
    AuxSweepPlant, PidProbe, PidState, parse_session_lease, scan_session_leases, should_sweep_run,
};
use std::fs;

#[test]
fn budget_env_parsing_and_clamping() {
    use super::{GcError, parse_budget_values};
    use blaze_cas::plain::{MIN_MAX_STORE_BYTES, Settings};

    assert_eq!(parse_budget_values(None, None).expect("unset"), None);
    assert_eq!(parse_budget_values(Some(""), Some("  ")).expect("blank"), None);
    assert_eq!(parse_budget_values(Some("0"), None).expect("zero bytes"), Some(0));
    assert_eq!(parse_budget_values(None, Some("0")).expect("zero gb"), Some(0));
    assert_eq!(Settings { max_store_bytes: Some(0), ..Settings::default() }.cap_bytes(), u64::MAX);
    assert_eq!(
        parse_budget_values(Some("4096"), None).expect("clamped"),
        Some(MIN_MAX_STORE_BYTES)
    );
    assert_eq!(parse_budget_values(None, Some("1")).expect("1 gb"), Some(1 << 30));
    assert_eq!(parse_budget_values(None, Some("64")).expect("64 gb"), Some(64 << 30));
    assert_eq!(
        parse_budget_values(Some("2147483648"), Some("64")).expect("bytes wins"),
        Some(2 << 30)
    );
    assert!(matches!(
        parse_budget_values(Some("not-a-num"), None),
        Err(GcError::InvalidBudget { .. })
    ));
    assert!(matches!(parse_budget_values(None, Some("-5")), Err(GcError::InvalidBudget { .. })));
}

#[test]
fn gc_cli_arg_parsing() {
    use super::{GcError, GcOpts, parse_args};
    use crate::CliError;

    assert_eq!(parse_args(core::iter::empty()).expect("empty"), GcOpts::default());
    assert_eq!(
        parse_args(["--max-gb", "16", "--dry-run", "--all-formats"].into_iter()).expect("flags"),
        GcOpts {
            max_store_bytes: Some(16 << 30),
            dry_run: true,
            all_formats: true,
            background: false
        }
    );
    assert_eq!(
        parse_args(["--max-gb=0", "--background"].into_iter()).expect("unlimited"),
        GcOpts { max_store_bytes: Some(0), dry_run: false, all_formats: false, background: true }
    );
    assert_eq!(
        parse_args(["--max-bytes=16384"].into_iter()).expect("bytes"),
        GcOpts {
            max_store_bytes: Some(16384),
            dry_run: false,
            all_formats: false,
            background: false
        }
    );
    assert!(matches!(parse_args(["--unknown"].into_iter()), Err(CliError::Usage(_))));
    assert!(matches!(
        parse_args(["--max-gb", "abc"].into_iter()),
        Err(CliError::Gc(GcError::InvalidBudget { .. }))
    ));
}

#[test]
fn gc_dry_run_and_budget_eviction_reclaims_oldest_roots_and_old_formats() {
    use super::{Facts, run_dry};
    use crate::store::{Home, HomeRoot};
    use blaze_cas::plain::Settings;
    use blaze_keyed::kind::{Namespace, ReservedTag};
    let temp = tempfile::tempdir_in(".").expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let settings = Settings {
        max_store_bytes: Some(blaze_cas::plain::MIN_MAX_STORE_BYTES),
        ..Settings::default()
    };
    let facts = Facts { boot: Some(1), nonce: 1 };
    for i in 0..5u8 {
        let lent = home
            .open_store(
                &settings,
                Facts { boot: Some(1), nonce: u64::from(i) + 1 },
                std::alloc::Global,
            )
            .expect("store");
        let data = vec![i; 4000];
        let key = blaze_cas::Key(blaze_ids::ContentId::of("gc budget root", &data));
        lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), &data).expect("record");
        lent.root_for(&format!("ans.{i}"), &[key], blaze_cas::plain::ROOT_LIFE_NS).expect("root");
        lent.release_lease();
        lent.commit().expect("commit root");
    }
    let old_form = home.dir().join(crate::store::plain_place::STORE_ROOT).join("head");
    fs::write(&old_form, b"old store").expect("legacy form");
    let mut output = Vec::new();
    let summary =
        run_dry(&home, &settings, facts, true, super::now_ns(), None, true, &Dead, &mut output)
            .expect("dry-run");
    assert_eq!(summary.other_forms_removed, 1);
    assert_eq!(fs::read(old_form).expect("dry-run preserved legacy"), b"old store");
    let report = String::from_utf8(output).expect("utf-8 report");
    assert!(report.contains("dry-run"), "{report}");
    assert!(report.contains("would remove"), "{report}");

    let gc = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 10 },
            blaze_cas::plain::Liveness::Reached,
            std::alloc::Global,
        )
        .expect("GC");
    gc.release_lease();
    gc.set_cap(gc.total_bytes() * 3 / 4);
    let plan = gc.plan_gc().expect("budget plan");
    assert!(plan.evict_roots >= 1, "budget must evict older roots: {plan:?}");
    gc.fold_slice().expect("evict over-budget roots");
    gc.commit().expect("publish GC");
    assert!(gc.root_named("ans.0").is_none(), "oldest root should be evicted first");
    assert!(gc.root_named("ans.4").is_some(), "newest root should survive");
}

struct Dead;

impl PidProbe for Dead {
    fn probe(&self, _: u32) -> PidState {
        PidState::Dead
    }
}

#[test]
fn malformed_session_leases_are_not_trusted() {
    assert_eq!(parse_session_lease(b"pid=42\nopened_ns=123\n"), Some((42, 123)));
    assert_eq!(parse_session_lease(b"pid=0\nopened_ns=123\n"), None);
    assert_eq!(parse_session_lease(b"pid=42\nopened_ns=0\n"), None);
    assert_eq!(parse_session_lease(b"pid=42\nopened_ns=123\nextra\n"), None);
}

#[test]
fn dead_run_is_retained_while_viewer_grace_is_active() {
    let now = 90_000_000_000;
    assert!(!should_sweep_run(
        Some(PidState::Dead),
        true,
        now - 1_000_000_000,
        now,
        AuxSweepPlant::None
    ));
    assert!(should_sweep_run(
        Some(PidState::Dead),
        true,
        now - 61_000_000_000,
        now,
        AuxSweepPlant::None
    ));
    assert!(!should_sweep_run(Some(PidState::Alive), false, 0, now, AuxSweepPlant::None));
}

#[test]
fn stale_auxiliary_files_are_removed_but_live_files_are_not() {
    let root = tempfile::tempdir_in(".").expect("home");
    let sources = root.path().join("sources");
    fs::create_dir(&sources).expect("sources");
    fs::write(sources.join("old"), b"old").expect("old");
    fs::write(sources.join("new"), b"new").expect("new");
    let old = sources.join("old");
    let modified = std::time::SystemTime::now();
    fs::File::options()
        .write(true)
        .open(&old)
        .expect("old file")
        .set_modified(modified - std::time::Duration::from_secs(15 * 86_400))
        .expect("age old");
    let now = modified.duration_since(std::time::UNIX_EPOCH).expect("now").as_nanos() as u64;
    let result = super::aux::sweep_aux_for_budget_in_home(
        root.path(),
        now,
        0,
        &Dead,
        false,
        AuxSweepPlant::None,
    );
    assert!(!old.exists());
    assert!(sources.join("new").exists());
    assert!(result.files >= 1);
}

#[test]
fn unreadable_or_missing_lease_directory_is_not_a_live_session() {
    let root = tempfile::tempdir_in(".").expect("home");
    let scan = scan_session_leases(root.path(), None, &Dead, true);
    assert_eq!(scan.live_count, 0);
}

#[test]
fn gc_lock_prevents_concurrent_background_gc() {
    let root = tempfile::tempdir_in(".").expect("home");
    assert!(super::gc_lock_is_free(root.path()).expect("free lock"));
    let held = super::try_acquire_gc_lock(root.path()).expect("lock").expect("free");
    assert!(!super::gc_lock_is_free(root.path()).expect("contended"));
    assert!(super::try_acquire_gc_lock(root.path()).expect("second probe").is_none());
    drop(held);
    assert!(super::gc_lock_is_free(root.path()).expect("released"));
}

#[test]
fn unlimited_budget_preserves_unexpired_build_script_files() {
    let root = tempfile::tempdir_in(".").expect("home");
    for (name, bytes) in [
        ("build-script/files/fresh-lib.a", 7u8),
        ("sources/fresh-src.bin", 8u8),
        ("proc-macro/compiled/fresh-pm.cwasm", 9u8),
    ] {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, vec![bytes; 256]).expect("write");
    }
    let now_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    let sweep = super::aux::sweep_aux_for_budget_in_home(
        root.path(),
        now_ns,
        u64::MAX,
        &Dead,
        false,
        AuxSweepPlant::None,
    );
    assert_eq!(sweep.files, 0, "{sweep:?}");
    for name in [
        "build-script/files/fresh-lib.a",
        "sources/fresh-src.bin",
        "proc-macro/compiled/fresh-pm.cwasm",
    ] {
        assert!(root.path().join(name).exists(), "{name} removed");
    }
}

#[test]
fn gc_session_lease_pins_live_store_and_aux_records_and_reclaims_after_release() {
    struct Alive;
    impl PidProbe for Alive {
        fn probe(&self, _: u32) -> PidState {
            PidState::Alive
        }
    }
    let root = tempfile::tempdir_in(".").expect("home");
    let old = root.path().join("sources/old-source");
    fs::create_dir_all(old.parent().expect("sources")).expect("mkdir");
    fs::write(&old, b"old").expect("source");
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(15 * 86_400);
    fs::File::options().write(true).open(&old).expect("source").set_modified(past).expect("age");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    let mut lease = super::acquire_session_lease(
        root.path(),
        std::process::id(),
        77,
        now - 16 * 86_400 * 1_000_000_000,
    )
    .expect("lease");
    assert!(root.path().join(lease.rel_path()).exists());
    assert_eq!(scan_session_leases(root.path(), None, &Alive, false).live_count, 1);
    let pinned = super::aux::sweep_aux_for_budget_in_home(
        root.path(),
        now,
        u64::MAX,
        &Alive,
        false,
        AuxSweepPlant::None,
    );
    assert_eq!(pinned.files, 0, "{pinned:?}");
    assert!(old.exists(), "live reader's source was unlinked");
    lease.release();
    assert!(!root.path().join(lease.rel_path()).exists());
    let freed = super::aux::sweep_aux_for_budget_in_home(
        root.path(),
        now,
        u64::MAX,
        &Alive,
        false,
        AuxSweepPlant::None,
    );
    assert!(freed.files >= 1, "{freed:?}");
    assert!(!old.exists(), "expired source retained after lease release");
}

#[test]
fn gc_aux_size_budget_lru_evicts_oldest_and_preserves_newest_and_live_jobs() {
    use super::{AuxCaps, AuxLimits};
    let root = tempfile::tempdir_in(".").expect("home");
    let folder = root.path().join("build-script/files");
    fs::create_dir_all(&folder).expect("folder");
    let old = folder.join("old.bin");
    let recent = folder.join("recent.bin");
    for path in [&old, &recent] {
        fs::write(path, vec![7u8; 120]).expect("file");
    }
    fs::File::options()
        .write(true)
        .open(&old)
        .expect("old")
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(10))
        .expect("age old");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    let limits = AuxLimits {
        caps: AuxCaps { build_script_files: 200, ..AuxCaps::DEFAULT },
        ..AuxLimits::DEFAULT
    };
    let summary = super::aux::sweep_aux_with_limits_for_test(
        root.path(),
        now,
        limits,
        &["build-script/files"],
    );
    assert_eq!(summary.files, 1, "{summary:?}");
    assert!(!old.exists(), "oldest cache file was retained");
    assert_eq!(fs::read(recent).expect("newest kept"), vec![7u8; 120]);
}

#[test]
fn gc_aux_bounded_work_cap_limits_removals_and_converges_cleanly() {
    use super::{AuxCaps, AuxLimits};
    let root = tempfile::tempdir_in(".").expect("home");
    for (dir, n) in [("build-script/files", 12), ("run/records", 10)] {
        for i in 0..n {
            let path = root.path().join(dir).join(format!("stale-{i:02}"));
            fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            fs::write(&path, [3u8; 64]).expect("file");
            fs::File::options()
                .write(true)
                .open(&path)
                .expect("stale")
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(15))
                .expect("age");
        }
        for i in 0..2 {
            fs::write(root.path().join(dir).join(format!("fresh-{i:02}")), [9u8; 64])
                .expect("fresh");
        }
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    let limits = AuxLimits {
        caps: AuxCaps { build_script_files: 200, run_records: 200, native_work: 200 },
        max_ops: 8,
        max_visits: 1024,
    };
    let mut total = 0;
    let mut passes = 0;
    for _ in 0..32 {
        let step = super::aux::sweep_aux_with_limits_for_test(
            root.path(),
            now,
            limits,
            &["build-script/files", "run/records"],
        );
        assert!(step.files <= 8, "exceeded removal cap: {step:?}");
        if step.files == 0 {
            break;
        }
        total += step.files;
        passes += 1;
    }
    assert!(passes >= 3, "work was not bounded: {passes}");
    assert_eq!(total, 22, "stale files were not fully reclaimed");
    for dir in ["build-script/files", "run/records"] {
        for i in 0..2 {
            assert!(
                root.path().join(dir).join(format!("fresh-{i:02}")).exists(),
                "newest file removed"
            );
        }
    }
    let tiny = AuxLimits { max_visits: 1, ..limits };
    let limited =
        super::aux::sweep_aux_with_limits_for_test(root.path(), now, tiny, &["build-script/files"]);
    assert!(limited.files <= tiny.max_ops as u32);
}

#[test]
fn gc_sweeps_native_work_caches_and_superseded_toolchain_packs_preserving_active_and_bootstrap() {
    struct Live;
    impl PidProbe for Live {
        fn probe(&self, pid: u32) -> PidState {
            if pid == 1001 { PidState::Alive } else { PidState::Dead }
        }
    }
    let root = tempfile::tempdir_in(".").expect("home");
    let home = root.path();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(15 * 86_400);
    for (name, bytes, age) in [
        ("native-work/build-script/out/oldkey/libfoo.a", b"old".as_slice(), true),
        ("native-work/build-script/jobs/1001", b"live", false),
        ("native-work/build-script/jobs/2002", b"dead", false),
        ("proc-macro/modules/keep.wasm", b"bootstrap", false),
        ("proc-macro/compiled/old.cwasm", b"old", true),
        ("build-script/modules/keep.wasm", b"bootstrap", false),
        ("build-script/files/old.out", b"old", true),
    ] {
        let path = home.join(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(&path, bytes).expect("write");
        if age {
            fs::File::options()
                .write(true)
                .open(path)
                .expect("old file")
                .set_modified(old)
                .expect("age");
        }
    }
    let work = home.join("native-work/build-script/out/oldkey");
    fs::File::options().read(true).open(&work).expect("work").set_modified(old).expect("age work");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    let swept = super::aux::sweep_aux_for_budget_in_home(
        home,
        now,
        u64::MAX,
        &Live,
        false,
        AuxSweepPlant::None,
    );
    assert!(swept.files >= 4, "{swept:?}");
    for gone in [
        "native-work/build-script/out/oldkey",
        "native-work/build-script/jobs/2002",
        "proc-macro/compiled/old.cwasm",
        "build-script/files/old.out",
    ] {
        assert!(!home.join(gone).exists(), "{gone} kept");
    }
    for kept in [
        "native-work/build-script/jobs/1001",
        "proc-macro/modules/keep.wasm",
        "build-script/modules/keep.wasm",
    ] {
        assert!(home.join(kept).exists(), "{kept} removed");
    }

    let pack = [0xabu8; 32];
    let stale_pack = [0xcdu8; 32];
    let krate = blaze_toolchain::record::CrateIn {
        name: "core",
        version: "0.0.0",
        edition: "2024",
        lib: "core",
        root: "src/lib.rs",
        dir: "core",
        role: blaze_toolchain::Role::Core,
        pack_kind: 3,
        pack_len: 16,
        pack,
    };
    let manifest = blaze_toolchain::record::write(&[krate], &[]).expect("manifest");
    let pinned = blaze_toolchain::ToolchainView::id_of_bytes(manifest.as_slice());
    let hex = |id| {
        String::from_utf8(crate::fetch::key_hex(&blaze_ids::ContentId(id)).to_vec()).expect("hex")
    };
    let folder = home.join("toolchain");
    fs::create_dir_all(&folder).expect("toolchain");
    for (name, bytes) in [
        (hex(pinned.0), manifest.as_slice()),
        (hex(pack), b"active".as_slice()),
        (hex(stale_pack), b"stale".as_slice()),
    ] {
        let path = folder.join(name);
        fs::write(&path, bytes).expect("pack");
        fs::File::options().write(true).open(path).expect("pack").set_modified(old).expect("age");
    }
    fs::create_dir_all(folder.join("clang/bin")).expect("clang");
    fs::write(folder.join("clang/bin/clang"), b"elf").expect("clang binary");
    let swept = super::aux::sweep_toolchain_for_test(home, now, pinned);
    assert_eq!(swept.files, 1, "{swept:?}");
    assert!(folder.join(hex(pack)).exists(), "active pack removed");
    assert!(folder.join(hex(pinned.0)).exists(), "pinned manifest removed");
    assert!(!folder.join(hex(stale_pack)).exists(), "stale pack retained");
    assert!(folder.join("clang/bin/clang").exists(), "clang removed");
}
