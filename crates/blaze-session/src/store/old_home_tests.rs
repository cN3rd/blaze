use blaze_cas::plain::Settings;

use super::plain_place::after_answer;
use super::{Facts, Home, HomeRoot, StoreFailure, old_home};
use crate::CliError;

#[test]
fn old_home_is_reported_once_and_not_touched() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let user = temp.path().join("home");
    let checkout = temp.path().join("one");
    let own = user.join(blaze_paths::home::ROOT).join("own/0123456789abcdef");
    let packs = checkout.join(blaze_paths::checkout::PACKS).join("fedcba9876543210");
    let at = checkout.join(blaze_paths::checkout::AT);
    for path in [&own, &packs, &at] {
        std::fs::create_dir_all(path.parent().unwrap()).expect("old folder");
        std::fs::write(path, b"an old pack").expect("old file");
    }
    let user = user.to_str().expect("UTF-8 temp path");
    let home = Home::of(Some(HomeRoot::UserHome(user))).expect("home");
    let mut err = std::vec::Vec::new();
    for (nonce, expected) in [(1, 3), (2, 0)] {
        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
        assert_eq!(old_home(&home, &checkout, "/one", &lent, &mut err).expect("look"), expected);
        after_answer(&lent, 0).expect("commit");
    }
    let said = std::string::String::from_utf8(err).expect("UTF-8");
    for name in [blaze_paths::home::ROOT, blaze_paths::checkout::PACKS, blaze_paths::checkout::AT] {
        assert!(said.contains(name), "{name} not reported: {said}");
    }
    for path in [&own, &packs, &at] {
        assert_eq!(std::fs::read(path).expect("old file kept"), b"an old pack");
    }
}

#[test]
fn the_old_home_is_reported_by_name_once_and_never_touched() {
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("temporary home");
        let user = temp.path().join("home");
        let checkout = temp.path().join("one");
        let own = user.join(blaze_paths::home::ROOT).join("own/0123456789abcdef");
        let packs = checkout.join(blaze_paths::checkout::PACKS).join("fedcba9876543210");
        let at = checkout.join(blaze_paths::checkout::AT);
        for path in [&own, &packs, &at] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("old folder");
            std::fs::write(path, b"an old pack").expect("old file");
        }
        std::fs::write(checkout.join("Cargo.toml"), b"[package]\n").expect("checkout");
        let home = Home::of(Some(HomeRoot::UserHome(user.to_str().expect("user path")))).expect("home");
        let mut err = std::vec::Vec::new();
        for (nonce, expected) in [(1, 3), (2, 0)] {
            let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, blaze_own::testing::heap().alloc()).expect("store");
            assert_eq!(old_home(&home, &checkout, "/one", &lent, &mut err).expect("look"), expected);
            after_answer(&lent, 0).expect("commit");
        }
        let said = std::string::String::from_utf8(err).expect("UTF-8");
        for name in [blaze_paths::home::ROOT, blaze_paths::checkout::PACKS, blaze_paths::checkout::AT] {
            assert!(said.contains(name), "{name} not reported: {said}");
        }
        assert!(!said.contains("shared"), "absent folder reported: {said}");
        for path in [&own, &packs, &at] {
            assert_eq!(std::fs::read(path).expect("old file kept"), b"an old pack");
        }
    }


#[test]
fn no_home_is_a_typed_refusal() {
    assert!(matches!(Home::of(None), Err(CliError::Store(StoreFailure::NoHome))));
}
