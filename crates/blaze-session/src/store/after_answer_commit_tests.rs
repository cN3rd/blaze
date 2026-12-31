use super::{
    AnswerDisposition, CertificateRenewals, CommandStore, ContentId, CxPar, Facts, Home, HomeRoot,
    Key, Settings, Store, commit_answer, default_local_durability, plain_place,
};
use blaze_cas::plain::{CommitDurability, Par as _, Serial};
use blaze_keyed::kind::{Namespace, ReservedTag};

fn home() -> (tempfile::TempDir, Home) {
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("home path")))).expect("home");
    (temp, home)
}

#[test]
fn after_answer_zero_slice_commits_without_seal_barrier_and_gc_lock_check_skips_active_gc() {
    let (_temp, home) = home();
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 83 }, std::alloc::Global)
        .expect("open");
    let key = blaze_cas::Key(ContentId::of("after answer zero slice key", b"v1"));
    lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"hello").expect("put");
    let cleanup = commit_answer(&lent, None, AnswerDisposition::Close { inline_gc: false })
        .expect("commit")
        .cleanup;
    assert_eq!(cleanup.put.after_answer.commits, 1);
    assert!(
        cleanup.put.after_answer.disk.barriers <= 1,
        "zero-slice commit must not add a seal barrier"
    );
    assert_eq!(cleanup.put.after_answer.disk.syncs, 0);
    assert_eq!(cleanup.slices, 0);
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 84 }, std::alloc::Global)
        .expect("reopen");
    assert_eq!(lent.get(&key).expect("get").expect("committed").bytes, b"hello");
    let noop = commit_answer(&lent, None, AnswerDisposition::Close { inline_gc: false })
        .expect("noop")
        .cleanup;
    assert_eq!(noop.put.after_answer.commits, 0);
    assert_eq!(noop.put.after_answer.disk.barriers, 0);
    assert_eq!(noop.put.after_answer.disk.syncs, 0);
    assert!(crate::gc::gc_lock_is_free(home.dir()).expect("free lock"));
    let held = crate::gc::try_acquire_gc_lock(home.dir()).expect("acquire").expect("free lock");
    assert!(!crate::gc::gc_lock_is_free(home.dir()).expect("contended"));
    drop(held);
    assert!(crate::gc::gc_lock_is_free(home.dir()).expect("released"));
}

#[test]
fn default_local_durability_uses_unsynced_when_off_and_barrier_when_durable() {
    let durable = Settings { durable: true, ..Settings::default() };
    assert_eq!(default_local_durability(&Settings::default()), CommitDurability::Unsynced);
    assert_eq!(default_local_durability(&durable), CommitDurability::Barrier);
    let (_temp, home) = home();
    let lent = home
        .open_store(&durable, Facts { boot: Some(1), nonce: 85 }, std::alloc::Global)
        .expect("open");
    let key = blaze_cas::Key(ContentId::of("barrier default durability key", b"v1"));
    lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"barrier-payload").expect("put");
    let mut err = Vec::new();
    let cleanup = super::after_answer_printed(lent, &home, false, &mut err).expect("commit");
    assert_eq!(cleanup.put.after_answer.commits, 1);
    assert!(cleanup.put.after_answer.disk.barriers >= 2, "{cleanup:?}");
    assert_eq!(cleanup.put.after_answer.disk.syncs, 0);
    let reopened = home
        .open_store(&durable, Facts { boot: Some(1), nonce: 86 }, std::alloc::Global)
        .expect("reopen");
    assert_eq!(reopened.get(&key).expect("get").expect("record").bytes, b"barrier-payload");
}

#[test]
fn forms_note_once_uses_has_root_and_single_small_commit_does_not_trigger_bg_gc() {
    let (_temp, home) = home();
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 87 }, std::alloc::Global)
        .expect("open");
    assert!(!lent.has_root(plain_place::forms::OTHER_FORMS_LOOKED));
    let mut err = Vec::new();
    assert_eq!(plain_place::forms::note_once(home.dir(), &lent, &mut err).expect("note"), 0);
    super::after_answer_printed(lent, &home, false, &mut err).expect("commit");
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 88 }, std::alloc::Global)
        .expect("reopen");
    assert!(lent.has_root(plain_place::forms::OTHER_FORMS_LOOKED));
    assert_eq!(plain_place::forms::note_once(home.dir(), &lent, &mut err).expect("second note"), 0);
    let now = lent.wall_ns();
    let driven = lent.into_store();
    assert!(driven.needs_housekeeping(now));
    assert!(!driven.needs_bg_gc(now));
}

#[test]
fn cx_par_map_range_and_for_each_mut_chunks_match_serial_and_preserve_order() {
    let alloc = std::alloc::Global;
    let one = CxPar::with_workers(core::num::NonZeroU32::MIN);
    let many = CxPar::with_workers(core::num::NonZeroU32::new(4).expect("four"));
    let want = Serial.map_range(137, 9, alloc, |lo, hi| (lo, hi, lo * 31 + hi));
    for par in [&one, &many] {
        assert_eq!(
            par.map_range(137, 9, alloc, |lo, hi| (lo, hi, lo * 31 + hi)).as_slice(),
            want.as_slice()
        );
        assert!(par.map_range(0, 8, alloc, |lo, hi| (lo, hi)).is_empty());
        assert_eq!(par.map_range(5, 16, alloc, |lo, hi| (lo, hi)).as_slice(), &[(0, 5)]);
        let mut expected = [0usize; 137];
        let mut got = expected;
        let fill = |start: usize, chunk: &mut [usize]| {
            for (i, slot) in chunk.iter_mut().enumerate() {
                *slot = (start + i) * 17 + 3;
            }
        };
        Serial.for_each_mut_chunks(&mut expected, 11, fill);
        par.for_each_mut_chunks(&mut got, 11, fill);
        assert_eq!(got, expected);
    }
}

#[test]
fn store_snapshot_expansion_demands_is_cache_padded() {
    assert!(
        core::mem::align_of::<crossbeam_utils::CachePadded<core::sync::atomic::AtomicU64>>() >= 64
    );
    let (_temp, home) = home();
    let lent = home
        .open_store_par(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 91 },
            std::alloc::Global,
        )
        .expect("open");
    let key = Key(ContentId::of("snapshot demand key", b"v1"));
    let mut store = CommandStore::new(&lent, false, 0).expect("store");
    store.put(key, b"payload").expect("put");
    store.commit_puts().expect("commit");
    let snap = store.snapshot().expect("snapshot").expect("available");
    assert_eq!(snap.expansion_demands(), 0);
    assert_eq!(snap.expansion_get(key).expect("read"), Some(&b"payload"[..]));
    assert_eq!(snap.expansion_demands(), 1);
}

#[test]
fn certificate_skips_only_clean_replays() {
    let (_temp, home) = home();
    let seed = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 84 }, std::alloc::Global)
        .expect("open");
    let key = blaze_cas::Key(ContentId::of("certificate renewal test", b"payload"));
    seed.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"payload").expect("put");
    seed.root_for("fresh", &[key], blaze_cas::plain::ROOT_LIFE_NS).expect("fresh");
    seed.root_for("short", &[key], blaze_cas::plain::ROOT_LIFE_NS / 2).expect("short");
    seed.root_for("missing-edge", &[key], 1).expect("short");
    commit_answer(&seed, None, AnswerDisposition::Close { inline_gc: false }).expect("seed");
    let initial = seed.generation();
    drop(seed);
    let mut names = std::vec::Vec::new();
    names.push(String::from("fresh"));
    names.push(String::from("missing"));
    let warm = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 85 }, std::alloc::Global)
        .expect("reopen");
    let before = warm.put_tally();
    let renewals =
        CertificateRenewals::Check { names, toolchain: blaze_toolchain::ToolchainId([84; 32]) };
    let answer =
        commit_answer(&warm, Some(renewals), AnswerDisposition::Close { inline_gc: false })
            .expect("clean");
    assert_eq!(warm.put_tally(), before);
    assert_eq!(answer.cleanup.put.after_answer, blaze_cas::plain::PutTally::default());
    assert_eq!(warm.generation(), initial);
    drop(warm);
    let mut names = std::vec::Vec::new();
    names.push(String::from("short"));
    let extend = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 86 }, std::alloc::Global)
        .expect("extend");
    let renewals =
        CertificateRenewals::Check { names, toolchain: blaze_toolchain::ToolchainId([84; 32]) };
    commit_answer(&extend, Some(renewals), AnswerDisposition::Reuse).expect("extend TTL");
    assert!(extend.generation() > initial, "a TTL extension alone must publish");
    drop(extend);
    let reopened = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 87 }, std::alloc::Global)
        .expect("reopen");
    assert!(!reopened.has_root("missing-edge"), "expired root revived");
    assert!(reopened.has_root("short"), "renewed root lost");
}

#[test]
fn blaze_home_overrides_user_home_and_falls_back_when_unset_or_empty() {
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("homes");
    let user = temp.path().join("user");
    let custom = temp.path().join("custom");
    let user = user.to_str().expect("user path");
    let custom = custom.to_str().expect("custom path");
    let selected = HomeRoot::resolve(Some(custom), Some(user)).expect("custom home");
    assert_eq!(selected, HomeRoot::BlazeHome(custom));
    let home = Home::of(Some(selected)).expect("open custom");
    let key = blaze_cas::Key(ContentId::of("home override key", b"v1"));
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 9701 }, std::alloc::Global)
        .expect("custom store");
    lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"from-custom").expect("put");
    plain_place::after_answer(&lent, 0).expect("commit");
    assert!(std::path::Path::new(custom).join(plain_place::STORE_DIR).join("head").exists());
    assert!(!std::path::Path::new(user).join(blaze_paths::home::ROOT).exists());
    for blaze in [Some(""), None] {
        let fallback = HomeRoot::resolve(blaze, Some(user)).expect("fallback");
        assert_eq!(fallback, HomeRoot::UserHome(user));
        let home = Home::of(Some(fallback)).expect("open fallback");
        let lent = home
            .open_store(
                &Settings::default(),
                Facts { boot: Some(1), nonce: 9702 },
                std::alloc::Global,
            )
            .expect("fallback store");
        lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"from-user").expect("put");
        plain_place::after_answer(&lent, 0).expect("commit");
        assert!(
            std::path::Path::new(user)
                .join(blaze_paths::home::ROOT)
                .join(plain_place::STORE_DIR)
                .join("head")
                .exists()
        );
    }
    assert!(HomeRoot::resolve(None, None).is_none());
    for bad in ["relative/blaze", "/", "x/../y"] {
        assert!(Home::of(Some(HomeRoot::BlazeHome(bad))).is_err(), "{bad} was accepted");
    }
}
