use blaze_cas::plain::Settings;

use super::super::{Facts, STORE_ROOT};
use super::{FormKind, STORE_DIR, list, note_once};
use crate::store::{Home, HomeRoot};

#[test]
fn other_store_forms_are_reported_once_and_preserved() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("UTF-8 temp path")))).expect("home");
    let root = home.dir().join(STORE_ROOT);
    std::fs::create_dir_all(root.join("f6s2")).expect("other form");
    std::fs::write(root.join("head"), b"legacy head").expect("legacy");
    std::fs::write(root.join("f6s2/head"), b"new head").expect("other head");
    std::fs::write(root.join("notes"), b"not a store").expect("unrelated file");
    let found = list(home.dir()).expect("list");
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|form| form.kind == FormKind::Legacy && form.bytes == 11));
    assert!(found.iter().any(|form| matches!(form.kind, FormKind::Folder(_)) && form.bytes == 8));

    let mut err = std::vec::Vec::new();
    for (nonce, expected) in [(1, 2), (2, 0)] {
        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
        assert_eq!(note_once(home.dir(), &lent, &mut err).expect("note"), expected);
        super::super::after_answer(&lent, 0).expect("commit");
    }
    assert_eq!(std::fs::read(root.join("head")).expect("legacy kept"), b"legacy head");
    assert_eq!(std::fs::read(root.join("f6s2/head")).expect("other kept"), b"new head");
    assert_eq!(std::fs::read(root.join("notes")).expect("notes kept"), b"not a store");
}

#[test]
fn a_legacy_store_is_said_once_by_size_and_kept_byte_for_byte() {
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
        let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
        let root = home.dir().join(STORE_ROOT);
        let files = [("head", b"legacy head".as_slice()), ("seg-0000000000000001", b"segment"), ("flip", b"flip"), ("manifests-1", b"manifest")];
        for (name, bytes) in files {
            std::fs::create_dir_all(&root).expect("store root");
            std::fs::write(root.join(name), bytes).expect("legacy");
        }
        let mut err = Vec::new();
        for (nonce, expected) in [(1, 1), (2, 0)] {
            let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
            assert_eq!(note_once(home.dir(), &lent, &mut err).expect("note"), expected);
            super::super::after_answer(&lent, 0).expect("commit");
        }
        let said = String::from_utf8(err).expect("output");
        assert!(said.contains("format <=4"), "{said}");
        assert_eq!(said.matches("format <=4").count(), 1);
        for (name, bytes) in files {
            assert_eq!(std::fs::read(root.join(name)).expect("kept"), bytes);
        }
    }

    #[test]
    fn a_newer_blazes_folder_is_said_once_and_kept() {
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
        let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
        let newer = home.dir().join(STORE_ROOT).join("f6s2");
        std::fs::create_dir_all(&newer).expect("newer");
        std::fs::write(newer.join("head"), b"new head").expect("head");
        let mut err = Vec::new();
        for (nonce, expected) in [(1, 1), (2, 0)] {
            let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
            assert_eq!(note_once(home.dir(), &lent, &mut err).expect("note"), expected);
            super::super::after_answer(&lent, 0).expect("commit");
        }
        let said = String::from_utf8(err).expect("output");
        assert!(said.contains("other version"), "{said}");
        assert_eq!(said.matches("other version").count(), 1);
        assert_eq!(std::fs::read(newer.join("head")).expect("kept"), b"new head");
    }

    #[test]
    fn a_home_of_this_form_alone_says_nothing() {
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
        let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
        let mut err = Vec::new();
        for nonce in [1, 2] {
            let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
            assert_eq!(note_once(home.dir(), &lent, &mut err).expect("note"), 0);
            super::super::after_answer(&lent, 0).expect("commit");
            assert!(lent.has_root(super::OTHER_FORMS_LOOKED), "the look is not recorded");
        }
        assert!(err.is_empty(), "unexpected note: {}", String::from_utf8_lossy(&err));
    }

    #[test]
    fn a_name_of_no_stores_shape_is_none_of_blazes() {
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
        let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
        let root = home.dir().join(STORE_ROOT);
        for name in ["notes", "f05s2", "f6s02"] {
            std::fs::create_dir_all(root.join(name)).expect("not a store");
            std::fs::write(root.join(name).join("keep"), b"mine").expect("keep");
        }
        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 1 }, blaze_own::testing::heap().alloc()).expect("store");
        let mut err = Vec::new();
        assert_eq!(list(home.dir()).expect("list").len(), 0);
        assert_eq!(note_once(home.dir(), &lent, &mut err).expect("note"), 0);
        assert!(err.is_empty());
        for name in ["notes", "f05s2", "f6s02"] {
            assert_eq!(std::fs::read(root.join(name).join("keep")).expect("kept"), b"mine");
        }
    }

    #[test]
    fn expiry_is_strictly_past_the_period() {
        use super::{EXPIRY_DAYS, OtherForm, expired};
        let form = |used_ns| OtherForm { kind: FormKind::Legacy, files: 1, bytes: 1, used_ns };
        let day_ns = 86_400 * 1_000_000_000;
        let used = 1_000 * day_ns;
        assert!(!expired(&form(used), used));
        assert!(!expired(&form(used), used + EXPIRY_DAYS * day_ns));
        assert!(expired(&form(used), used + EXPIRY_DAYS * day_ns + 1));
        assert!(!expired(&form(used), used - day_ns));
    }

    #[test]
    fn the_sweep_removes_exactly_the_expired_other_forms() {
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
        let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 1 }, blaze_own::testing::heap().alloc()).expect("store");
        super::super::after_answer(&lent, 0).expect("commit");
        drop(lent);
        let root = home.dir().join(STORE_ROOT);
        std::fs::write(root.join(blaze_cas::plain::CACHEDIR_TAG), blaze_cas::plain::CACHEDIR_SIGNATURE).expect("tag");
        std::fs::write(root.join("head"), b"old legacy head").expect("legacy");
        let old = root.join("f4s2");
        let recent = root.join("f6s2");
        for (folder, content) in [(&old, b"old".as_slice()), (&recent, b"recent")] {
            std::fs::create_dir_all(folder).expect("folder");
            std::fs::write(folder.join("head"), content).expect("head");
        }
        let stale = SystemTime::now() - Duration::from_secs((super::EXPIRY_DAYS + 2) * 86_400);
        for path in [&root, &root.join("head"), &old, &old.join("head")] {
            std::fs::File::options().read(true).open(path).expect("form").set_modified(stale).expect("age");
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos() as u64;
        let mut err = Vec::new();
        assert_eq!(crate::clean::sweep_other_forms(home.dir(), now, &mut err).expect("sweep"), 2);
        assert!(!root.join("head").exists(), "expired legacy kept");
        assert!(!old.exists(), "expired folder kept");
        assert_eq!(std::fs::read(recent.join("head")).expect("recent form"), b"recent");
        assert!(root.join(STORE_DIR.strip_prefix("store/").expect("form")).exists(), "active store removed");
        assert!(root.join(blaze_cas::plain::CACHEDIR_TAG).exists(), "tag removed");
        assert_eq!(String::from_utf8(err).expect("report").matches("unused for").count(), 2);
    }
