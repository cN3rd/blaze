use super::*;
use std::{path::Path, time::Duration};

fn p(path: &str) -> &Path {
    Path::new(path)
}

#[test]
fn per_sector_loss_is_seeded_and_keeps_synced_bytes() {
    let old = vec![0x11; 4 * SECTOR];
    let new = vec![0x22; 4 * SECTOR];
    let outcomes = |seed| {
        let disk = FaultStorage::seeded(seed);
        disk.write(p("d/file"), &old).unwrap();
        disk.write_at(p("d/file"), 0, &new).unwrap();
        disk.crash();
        disk.contents(p("d/file"))
    };
    let mut seen = std::collections::BTreeSet::new();
    for seed in 0..80 {
        let got = outcomes(seed);
        assert_eq!(got, outcomes(seed));
        for sector in got.chunks(SECTOR) {
            assert!(sector.iter().all(|&b| b == 0x11) || sector.iter().all(|&b| b == 0x22));
        }
        seen.insert(got);
    }
    assert!(
        seen.iter()
            .any(|v| v.chunks(SECTOR).any(|s| s[0] == 0x11)
                && v.chunks(SECTOR).any(|s| s[0] == 0x22))
    );
    let disk = FaultStorage::seeded(3);
    disk.write(p("d/file"), &old).unwrap();
    disk.write_at(p("d/file"), 0, &new).unwrap();
    disk.sync(p("d/file")).unwrap();
    disk.crash();
    assert_eq!(disk.contents(p("d/file")), new);
}

#[test]
fn names_need_directory_sync_and_rename_restores_both_names() {
    let mut undone = false;
    let mut kept = false;
    for seed in 0..100 {
        let disk = FaultStorage::seeded(seed);
        disk.change(p("a/from"), b"from");
        disk.change(p("b/to"), b"to");
        disk.rename_unsynced(p("a/from"), p("b/to")).unwrap();
        disk.crash();
        match (disk.exists(p("a/from")), disk.contents(p("b/to")).as_slice()) {
            (true, b"to") => undone = true,
            (false, b"from") => kept = true,
            other => panic!("{seed}: {other:?}"),
        }
    }
    assert!(undone && kept);
    let disk = FaultStorage::seeded(1);
    disk.change(p("a/from"), b"from");
    disk.rename(p("a/from"), p("b/to")).unwrap();
    disk.crash();
    assert!(!disk.exists(p("a/from")));
    assert_eq!(disk.contents(p("b/to")), b"from");

    let mut lost = false;
    for seed in 0..100 {
        let disk = FaultStorage::seeded(seed);
        disk.truncate(p("d/file"), 2).unwrap();
        disk.sync(p("d/file")).unwrap();
        disk.crash();
        if !disk.exists(p("d/file")) {
            lost = true;
        }
        let disk = FaultStorage::seeded(seed);
        disk.truncate(p("d/file"), 2).unwrap();
        disk.sync(p("d/file")).unwrap();
        disk.sync_dir(p("d")).unwrap();
        disk.crash();
        assert!(disk.exists(p("d/file")));
    }
    assert!(lost);
}

#[test]
fn barrier_orders_later_names_and_a_later_sync_flushes_it() {
    for seed in 0..100 {
        let disk = FaultStorage::seeded(seed);
        disk.write(p("d/file"), &[1; 2 * SECTOR]).unwrap();
        disk.write_at(p("d/file"), 0, &[2; 2 * SECTOR]).unwrap();
        disk.barrier(p("d/file")).unwrap();
        disk.rename_unsynced(p("d/file"), p("d/head")).unwrap();
        disk.crash();
        if disk.exists(p("d/head")) {
            assert_eq!(disk.contents(p("d/head")), [2; 2 * SECTOR]);
        }
    }
    let disk = FaultStorage::seeded(9);
    disk.write(p("d/file"), b"old").unwrap();
    disk.write_at(p("d/file"), 0, b"new").unwrap();
    disk.barrier(p("d/file")).unwrap();
    disk.sync(p("other")).unwrap();
    disk.crash();
    assert_eq!(disk.contents(p("d/file")), b"new");
}

#[test]
fn flock_modes_contention_and_crash() {
    let disk = FaultStorage::seeded(8);
    let a = disk.lock(p("lock"), LockMode::Shared).unwrap();
    let b = disk.lock(p("lock"), LockMode::Shared).unwrap();
    assert!(matches!(a, LockResult::Locked(_)));
    assert!(matches!(b, LockResult::Locked(_)));
    assert_eq!(disk.lock(p("lock"), LockMode::Exclusive).unwrap(), LockResult::Contended);
    if let LockResult::Locked(a) = a {
        disk.unlock(a).unwrap();
    }
    assert_eq!(disk.lock(p("lock"), LockMode::Exclusive).unwrap(), LockResult::Contended);
    drop(b);
    let a = disk.lock(p("lock"), LockMode::Exclusive).unwrap();
    assert!(matches!(a, LockResult::Locked(_)));
    assert_eq!(disk.lock(p("lock"), LockMode::Shared).unwrap(), LockResult::Contended);
    disk.hold_lock(p("outside"), LockMode::Exclusive);
    assert_eq!(disk.lock(p("outside"), LockMode::Shared).unwrap(), LockResult::Contended);
    disk.release_lock(p("outside"));
    assert!(matches!(disk.lock(p("outside"), LockMode::Shared).unwrap(), LockResult::Locked(_)));
    disk.crash();
    assert!(matches!(disk.lock(p("lock"), LockMode::Exclusive).unwrap(), LockResult::Locked(_)));
    let held = disk.lock(p("old"), LockMode::Exclusive).unwrap();
    disk.rename_unsynced(p("old"), p("new")).unwrap();
    assert_eq!(disk.lock(p("new"), LockMode::Shared).unwrap(), LockResult::Contended);
    drop(held);
    assert!(matches!(disk.lock(p("new"), LockMode::Shared).unwrap(), LockResult::Locked(_)));
}

#[test]
fn fault_mappings_follow_live_bytes_and_publish_on_drop() {
    let disk = FaultStorage::seeded(12);
    disk.change(p("d/file"), b"abc");
    assert_eq!(disk.map(p("d/file"), Extent::Whole).unwrap().bytes(), b"abc");
    assert!(disk.map(p("d/file"), Extent::Range { at: 2, len: 2 }).is_err());
    assert!(disk.map(p("missing"), Extent::Whole).unwrap().bytes().is_empty());
    let mut map = disk.map_write(p("d/file"), 3).unwrap();
    map.bytes_mut().copy_from_slice(b"new");
    drop(map);
    assert_eq!(disk.contents(p("d/file")), b"new");
    disk.sync(p("d/file")).unwrap();
    disk.crash();
    assert_eq!(disk.contents(p("d/file")), b"new");
}

#[test]
fn fault_injection_inspection_and_virtual_clock() {
    let disk = FaultStorage::seeded(4);
    disk.change(p("d/file"), b"abcdef");
    disk.write_at(p("d/file"), 0, b"x").unwrap();
    disk.fail_syncs(p("d"));
    assert!(disk.sync(p("d/file")).is_err());
    disk.repair_syncs();
    disk.sync(p("d/file")).unwrap();
    disk.rot(p("d/file"), 2, b"Z");
    assert_eq!(disk.contents(p("d/file")), b"xbZdef");
    disk.short_reads(p("d"), 1);
    let mut bytes = [0; 6];
    let got = disk.read_at(p("d/file"), 0, &mut bytes).unwrap();
    assert!(got > 0 && got < 6);
    disk.fail_reads(p("d"), 1);
    assert!(disk.read_at(p("d/file"), 0, &mut bytes).is_err());
    disk.crash();
    assert_eq!(disk.read_at(p("d/file"), 0, &mut bytes).unwrap(), 6);
    disk.fill(p("d"), 3);
    assert_eq!(disk.append(p("d/file"), b"12345").unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(disk.contents(p("d/file")), b"xbZdef123");
    assert_eq!(disk.write(p("d/file"), b"no room").unwrap_err().kind(), io::ErrorKind::StorageFull);
    assert_eq!(disk.contents(p("d/file")), b"xbZdef123");
    disk.delete(p("d/file"));
    assert!(!disk.exists(p("d/file")));
    assert!(disk.contents(p("d/file")).is_empty());
    let start = disk.wall_ns();
    disk.advance(Duration::from_nanos(19));
    assert_eq!(disk.wall_ns(), start + 19);
    let boot = disk.boot().unwrap();
    disk.crash();
    assert_ne!(disk.boot().unwrap(), boot);
}

#[test]
fn standard_storage_root_operations_and_mapping() {
    let temp = tempfile::tempdir().unwrap();
    let disk = StdStorage::new(temp.path());
    disk.write(p("d/file"), b"abc").unwrap();
    disk.write_at(p("d/file"), 1, b"ZZ").unwrap();
    disk.append(p("d/file"), b"!").unwrap();
    disk.sync_existing(p("d/file")).unwrap();
    assert_eq!(disk.read_all(p("d/file")).unwrap(), b"aZZ!");
    assert_eq!(disk.map(p("d/file"), Extent::Range { at: 1, len: 2 }).unwrap().bytes(), b"ZZ");
    assert_eq!(disk.stat(p("d/file")).unwrap().unwrap().len, 4);
    assert_eq!(disk.list(p("d")).unwrap(), [PathBuf::from("d/file")]);
    disk.rename_unsynced(p("d/file"), p("d/next")).unwrap();
    disk.rename(p("d/next"), p("d/final")).unwrap();
    disk.sync_dir(p("d")).unwrap();
    assert!(disk.truncate_existing(p("missing"), 1).is_err());
    assert!(disk.sync_existing(p("missing")).is_err());
    disk.truncate(p("missing"), 3).unwrap();
    disk.allocate(p("d/final"), 4096).unwrap();
    assert_eq!(disk.stat(p("d/final")).unwrap().unwrap().len, 4096);
    let mut map = disk.map_write(p("d/writable"), 6).unwrap();
    map.bytes_mut().copy_from_slice(b"mapped");
    drop(map);
    assert_eq!(disk.read_all(p("d/writable")).unwrap(), b"mapped");
    let a = disk.lock(p("d/lock"), LockMode::Shared).unwrap();
    let b = disk.lock(p("d/lock"), LockMode::Shared).unwrap();
    assert!(matches!(a, LockResult::Locked(_)));
    assert!(matches!(b, LockResult::Locked(_)));
    assert_eq!(disk.lock(p("d/lock"), LockMode::Exclusive).unwrap(), LockResult::Contended);
    drop((a, b));
    assert!(matches!(disk.lock(p("d/lock"), LockMode::Exclusive).unwrap(), LockResult::Locked(_)));
    assert!(disk.read_all(p("absent")).unwrap().is_empty());
    disk.remove(p("d/writable")).unwrap();
    assert!(disk.stat(p("d/writable")).unwrap().is_none());
    assert!(disk.stat(Path::new("../outside")).is_err());
    assert!(disk.wall_ns() > 0);
    assert!(disk.boot().is_ok());
}

#[test]
fn short_positioned_reads_are_completed_before_decoding() {
    let disk = FaultStorage::seeded(9);
    disk.change(p("statement"), b"complete");
    disk.short_next_reads(1);
    let mut bytes = [0u8; 9];
    assert_eq!(disk.read_up_to_at(p("statement"), 0, &mut bytes).unwrap(), 8);
    assert_eq!(&bytes[..8], b"complete");
    assert_eq!(
        disk.read_exact_at(p("statement"), 0, &mut bytes).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}
