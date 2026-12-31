use super::{AuxSweepPlant, PidProbe, PidState, sweep_aux_for_budget_in_home};
use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct FixedPids(&'static [u32]);

impl PidProbe for FixedPids {
    fn probe(&self, pid: u32) -> PidState {
        if self.0.contains(&pid) { PidState::Alive } else { PidState::Dead }
    }
}

fn write(root: &std::path::Path, rel: &str, bytes: &[u8], age_days: u64) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    fs::write(&path, bytes).expect("write");
    if age_days > 0 {
        fs::File::options()
            .write(true)
            .open(path)
            .expect("file")
            .set_modified(SystemTime::now() - Duration::from_secs(age_days * 86_400))
            .expect("age file");
    }
}

#[test]
fn unified_gc_budget_and_expiry_constants_are_tightened() {
    assert_eq!(blaze_cas::plain::DEFAULT_MAX_STORE_BYTES, 12 << 30);
    assert_eq!(super::BUILD_SCRIPT_FILES_MAX_BYTES, 4 << 30);
    assert_eq!(super::NATIVE_WORK_MAX_BYTES, 2 << 30);
    assert_eq!(super::RUN_RECORDS_MAX_BYTES, 2 << 30);
    assert_eq!(super::SOURCES_MAX_BYTES, 2 << 30);
    assert_eq!(super::PROC_MACRO_MAX_BYTES, 1 << 30);
    assert_eq!(super::forms::EXPIRY_DAYS, 3);
}

#[test]
fn gc_sweeps_elf_inode_records_on_expiry_and_lru_cap() {
    let root = tempfile::tempdir_in(".").expect("home");
    let dir = super::ELF_INODE_RECORDS_DIR;
    write(root.path(), &format!("{dir}/old-rec"), b"old", 15);
    write(root.path(), &format!("{dir}/fresh-rec"), b"fresh", 0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos() as u64;
    let swept = sweep_aux_for_budget_in_home(
        root.path(),
        now,
        u64::MAX,
        &FixedPids(&[]),
        false,
        AuxSweepPlant::None,
    );
    assert!(swept.files >= 1, "{swept:?}");
    assert!(!root.path().join(dir).join("old-rec").exists());
    assert_eq!(fs::read(root.path().join(dir).join("fresh-rec")).expect("kept"), b"fresh");
}

#[test]
fn gc_sweeps_sources_proc_macro_lru_legacy_dirs_and_scratch_tmp_protecting_live_pids() {
    assert_eq!(super::parse_scratch_pid("bd-1001-0"), Some(1001));
    assert_eq!(super::parse_scratch_pid("bd-2002-foo-bar"), Some(2002));
    assert_eq!(super::parse_scratch_pid("work-3003-9"), Some(3003));
    assert_eq!(super::parse_scratch_pid("4004-tmp"), Some(4004));
    assert_eq!(super::parse_scratch_pid("bd-orphan"), None);
    assert_eq!(super::parse_scratch_pid("bd-0-1"), None);
    let root = tempfile::tempdir_in(".").expect("home");
    write(root.path(), "sources/old", b"old", 15);
    write(root.path(), "sources/new", b"new", 0);
    write(root.path(), "proc-macro/compiled/old", b"old", 15);
    write(root.path(), "proc-macro/compiled/new", b"new", 0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos() as u64;
    let swept = sweep_aux_for_budget_in_home(
        root.path(),
        now,
        u64::MAX,
        &FixedPids(&[1001]),
        false,
        AuxSweepPlant::None,
    );
    assert!(swept.files >= 2, "{swept:?}");
    for name in ["sources/old", "proc-macro/compiled/old"] {
        assert!(!root.path().join(name).exists(), "{name} kept");
    }
    for name in ["sources/new", "proc-macro/compiled/new"] {
        assert!(root.path().join(name).exists(), "{name} removed");
    }
}
