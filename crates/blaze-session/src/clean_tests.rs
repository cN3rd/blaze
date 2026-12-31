use std::path::{Path, PathBuf};

use super::{CleanError, CleanOpts, NOTHING, run_options};
use crate::{CliError, store::HomeRoot};

struct Fixture {
    _dir: tempfile::TempDir,
    checkout: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("clean-").tempdir_in(".").expect("fixture");
        let checkout = dir.path().join("ws");
        let home = dir.path().join("home");
        std::fs::create_dir_all(&checkout).expect("checkout");
        std::fs::create_dir_all(&home).expect("home");
        Self { _dir: dir, checkout, home }
    }

    fn write(path: &Path, data: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, data).expect("write");
    }

    fn tagged_store(&self) -> PathBuf {
        let store = self.home.join(blaze_paths::home::names::STORE);
        Self::write(
            &store.join(blaze_cas::plain::CACHEDIR_TAG),
            blaze_cas::plain::CACHEDIR_SIGNATURE,
        );
        Self::write(&store.join("seg-0000000000000001"), b"segment");
        store
    }

    fn clean(&self, store: bool, all: bool) -> (Result<u8, CliError>, String) {
        let mut out = Vec::new();
        let result = run_options(
            CleanOpts { checkout: self.checkout.to_str(), store, all },
            Some(HomeRoot::BlazeHome(self.home.to_str().expect("home path"))),
            &mut out,
        );
        (result, String::from_utf8(out).expect("output"))
    }
}

#[test]
fn clean_removes_exactly_the_checkouts_state() {
    let fixture = Fixture::new();
    let state = fixture.checkout.join(blaze_paths::checkout::STATE);
    Fixture::write(&state.join(blaze_paths::checkout::names::PROFILE), b"profile");
    Fixture::write(&fixture.checkout.join("src/lib.rs"), b"pub fn live() {}");
    let store = fixture.tagged_store();

    assert_eq!(fixture.clean(false, false).0.expect("clean"), 0);
    assert!(!state.exists());
    assert!(fixture.checkout.join("src/lib.rs").exists());
    assert!(store.exists());
    let (second, output) = fixture.clean(false, false);
    assert_eq!(second.expect("second clean"), 0);
    assert_eq!(output.trim(), NOTHING);
}

#[test]
fn clean_store_removes_the_store_and_leaves_the_toolchain() {
    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    let shelf = fixture.home.join(blaze_paths::home::names::TOOLCHAIN).join("marker");
    Fixture::write(&shelf, b"toolchain");

    assert_eq!(fixture.clean(true, false).0.expect("store clean"), 0);
    assert!(!store.exists());
    assert!(shelf.exists());
}

#[test]
fn a_checkout_folder_not_blazes_is_refused_and_nothing_goes() {
    let fixture = Fixture::new();
    let unknown = fixture.checkout.join(blaze_paths::checkout::STATE).join("notes.md");
    Fixture::write(&unknown, b"not blaze's");
    let store = fixture.tagged_store();

    let (result, output) = fixture.clean(true, false);
    assert!(matches!(result, Err(CliError::Clean(CleanError::Unknown { .. }))));
    assert!(output.is_empty());
    assert!(unknown.exists());
    assert!(store.exists());
}

#[test]
fn a_store_without_blazes_tag_is_refused_and_nothing_goes() {
    let fixture = Fixture::new();
    let state = fixture
        .checkout
        .join(blaze_paths::checkout::STATE)
        .join(blaze_paths::checkout::names::PROFILE);
    Fixture::write(&state, b"profile");
    let store = fixture.home.join(blaze_paths::home::names::STORE);
    Fixture::write(&store.join("seg-0000000000000001"), b"segment");

    let (result, output) = fixture.clean(true, false);
    assert!(matches!(result, Err(CliError::Clean(CleanError::NotTheStore { .. }))));
    assert!(output.is_empty());
    assert!(state.exists());
    assert!(store.exists());
}

#[test]
fn clean_all_removes_store_and_derived_caches_and_keeps_toolchain_and_sources() {
    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    let derived = fixture
        .home
        .join(crate::layout::of(crate::layout::Scope::All).next().expect("derived row").short());
    Fixture::write(&derived.join("cached"), b"rebuildable");
    let shelf = fixture.home.join(blaze_paths::home::names::TOOLCHAIN).join("marker");
    Fixture::write(&shelf, b"keep");

    assert_eq!(fixture.clean(false, true).0.expect("all clean"), 0);
    assert!(!derived.exists());
    assert!(!store.exists());
    assert!(shelf.exists());
}

#[test]
fn clean_refuses_legacy_v2_checkout_subdir_with_unknown_file_or_link() {
    let fixture = Fixture::new();
    let unknown = fixture.checkout.join(blaze_paths::checkout::STATE).join("v2").join("unknown");
    Fixture::write(&unknown, b"keep");

    let (result, _) = fixture.clean(false, false);
    assert!(matches!(result, Err(CliError::Clean(CleanError::Unknown { .. }))));
    assert!(unknown.exists());
}

#[cfg(unix)]
#[test]
fn linked_checkout_state_is_refused_without_touching_its_target() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let outside = fixture._dir.path().join("outside");
    Fixture::write(&outside.join("notes.md"), b"keep me");
    symlink(&outside, fixture.checkout.join(blaze_paths::checkout::STATE)).expect("link");

    let (result, output) = fixture.clean(false, false);
    assert!(matches!(result, Err(CliError::Clean(_))));
    assert!(output.is_empty());
    assert!(outside.join("notes.md").exists());
}

#[cfg(unix)]
#[test]
fn clean_all_refuses_a_linked_folder_and_removes_nothing() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    let outside = fixture._dir.path().join("outside");
    Fixture::write(&outside.join("keep"), b"keep");
    let derived = fixture
        .home
        .join(crate::layout::of(crate::layout::Scope::All).next().expect("derived row").short());
    std::fs::create_dir_all(derived.parent().expect("derived parent")).expect("parent");
    symlink(&outside, &derived).expect("linked cache");

    let (result, output) = fixture.clean(false, true);
    assert!(matches!(result, Err(CliError::Clean(_))));
    assert!(output.is_empty());
    assert!(store.exists());
    assert!(outside.join("keep").exists());
}

#[test]
fn nothing_there_is_nothing_to_remove() {
    let fixture = Fixture::new();
    let (result, output) = fixture.clean(false, false);
    assert_eq!(result.expect("clean empty checkout"), 0);
    assert_eq!(output.trim(), NOTHING);
    assert!(fixture.checkout.exists());
}

#[test]
fn a_home_with_no_store_is_nothing_to_remove() {
    let fixture = Fixture::new();
    let (result, output) = fixture.clean(true, false);
    assert_eq!(result.expect("clean absent store"), 0);
    assert_eq!(output.trim(), NOTHING);
    assert!(fixture.home.exists());
}

#[test]
fn clean_after_a_watch_removes_its_cookies() {
    let fixture = Fixture::new();
    let cookies = fixture
        .checkout
        .join(blaze_paths::checkout::STATE)
        .join(blaze_paths::checkout::names::FSEVENTS);
    Fixture::write(&cookies.join("cookie"), b"watch");
    assert_eq!(fixture.clean(false, false).0.expect("clean watch state"), 0);
    assert!(!cookies.exists());
}

#[test]
fn clean_after_run_removes_the_starts_profile() {
    let fixture = Fixture::new();
    let profile = fixture
        .checkout
        .join(blaze_paths::checkout::STATE)
        .join(blaze_paths::checkout::names::PROFILE);
    Fixture::write(&profile, b"sample");
    assert_eq!(fixture.clean(false, false).0.expect("clean profile"), 0);
    assert!(!profile.exists());
}

#[test]
fn clean_removes_legacy_v2_checkout_subdir_when_all_entries_are_blazes() {
    let fixture = Fixture::new();
    let state = fixture.checkout.join(blaze_paths::checkout::STATE);
    let legacy = state.join("v2");
    Fixture::write(&legacy.join(blaze_paths::checkout::names::PROFILE), b"old profile");
    assert_eq!(fixture.clean(false, false).0.expect("clean legacy state"), 0);
    assert!(!state.exists());
}

#[test]
pub(super) fn clean_store_from_subdirectory_checkout_removes_home_store() {
    let fixture = Fixture::new();
    let nested = fixture.checkout.join("nested");
    std::fs::create_dir(&nested).expect("nested checkout");
    let store = fixture.tagged_store();
    let mut out = Vec::new();
    let result = run_options(
        CleanOpts {
            checkout: Some(nested.to_str().expect("nested path")),
            store: true,
            all: false,
        },
        Some(HomeRoot::BlazeHome(fixture.home.to_str().expect("home path"))),
        &mut out,
    );
    assert_eq!(result.expect("clean store from nested checkout"), 0);
    assert!(!store.exists());
}

#[test]
fn the_fixtures_name_this_blazes_store() {
    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    assert_eq!(store, fixture.home.join(blaze_paths::home::names::STORE));
    assert_eq!(
        std::fs::read(store.join(blaze_cas::plain::CACHEDIR_TAG)).expect("tag"),
        blaze_cas::plain::CACHEDIR_SIGNATURE
    );
}

#[test]
fn the_tag_blaze_writes_is_the_tag_clean_wants() {
    assert_eq!(super::HOME_STORE, blaze_paths::home::STORE);
    assert!(crate::store::plain_place::STORE_DIR.starts_with("store/"));
    assert!(super::blazes_tag(blaze_cas::plain::CACHEDIR_SIGNATURE));
    assert!(!super::blazes_tag(
        b"Signature: 8a477f597d28d172789f06886806bc55\n# made by another tool\n"
    ));
    assert!(!super::blazes_tag(b""));
}

#[test]
fn the_checkout_list_is_the_writers_list() {
    use super::{CHECKOUT_ENTRIES, CHECKOUT_STATE, CheckoutEntry};
    for (entry, name) in CheckoutEntry::ALL.iter().zip(CHECKOUT_ENTRIES) {
        assert_eq!(entry.name(), name);
        assert_eq!(entry.path(), format!("{CHECKOUT_STATE}/{name}"));
    }
    for written in [
        crate::print::PROFILE,
        crate::engine_start::START_PROFILE,
        crate::store::OLD_CHECKOUT[0],
        crate::store::OLD_CHECKOUT[1],
    ] {
        let name = written.strip_prefix(&format!("{CHECKOUT_STATE}/")).expect("writer in state");
        assert!(CHECKOUT_ENTRIES.contains(&name), "{written} is written but clean refuses it");
    }
}

#[test]
fn the_home_as_a_checkout_is_refused() {
    let fixture = Fixture::new();
    let user = fixture._dir.path().join("user");
    let store = user.join(blaze_paths::home::STORE);
    Fixture::write(
        &store.join(blaze_cas::plain::CACHEDIR_TAG),
        blaze_cas::plain::CACHEDIR_SIGNATURE,
    );
    let shelf = user.join(blaze_paths::home::TOOLCHAIN).join("marker");
    Fixture::write(&shelf, b"toolchain");
    let mut out = Vec::new();
    let result = run_options(
        CleanOpts { checkout: user.to_str(), store: false, all: false },
        Some(HomeRoot::UserHome(user.to_str().expect("user path"))),
        &mut out,
    );
    assert!(matches!(result, Err(CliError::Clean(CleanError::Unknown { .. }))));
    assert!(out.is_empty());
    assert!(store.exists());
    assert!(shelf.exists());
}

#[test]
fn an_untagged_store_root_is_said_and_left_without_store() {
    let fixture = Fixture::new();
    let profile = fixture.checkout.join(blaze_paths::checkout::PROFILE);
    Fixture::write(&profile, b"profile\n");
    let segment = fixture.home.join(blaze_paths::home::names::STORE).join("seg-0000000000000001");
    Fixture::write(&segment, b"segment bytes");
    let (result, said) = fixture.clean(false, false);
    assert_eq!(result.expect("clean checkout"), 0);
    assert!(said.contains("holds no CACHEDIR.TAG"), "{said}");
    assert!(segment.exists());
    assert!(!profile.exists());
}

#[test]
fn clean_removes_the_other_forms_and_keeps_this_blazes_store() {
    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    let home =
        crate::store::Home::of(Some(HomeRoot::BlazeHome(fixture.home.to_str().expect("home"))))
            .expect("home");
    let lent = home
        .open_store(
            &blaze_cas::plain::Settings::default(),
            crate::store::Facts {
                boot: crate::store::boot_or_said(&mut std::io::sink()).expect("boot"),
                nonce: 1,
            },
            std::alloc::Global,
        )
        .expect("store");
    crate::store::plain_place::after_answer(&lent, 0).expect("commit");
    drop(lent);
    let own = store
        .join(crate::store::plain_place::STORE_DIR.strip_prefix("store/").expect("store form"));
    for (name, bytes) in [
        ("head", b"old head".as_slice()),
        ("seg-0000000000000009", b"old segment"),
        ("f4s2/head", b"older"),
        ("notes", b"mine"),
    ] {
        Fixture::write(&store.join(name), bytes);
    }
    let (result, said) = fixture.clean(false, false);
    assert_eq!(result.expect("clean foreign forms"), 0);
    assert!(said.contains("format 4"), "{said}");
    assert!(said.contains("f4s2"), "{said}");
    for gone in ["head", "seg-0000000000000009", "f4s2"] {
        assert!(!store.join(gone).exists(), "{gone} kept");
    }
    for kept in [own.join("head"), store.join("notes"), store.join(blaze_cas::plain::CACHEDIR_TAG)]
    {
        assert!(kept.exists(), "{} removed", kept.display());
    }
    let (again, said) = fixture.clean(false, false);
    assert_eq!(again.expect("second clean"), 0);
    assert_eq!(said.trim(), NOTHING);
}

#[test]
fn clean_all_removes_only_the_tables_folders() {
    let fixture = Fixture::new();
    let store = fixture.tagged_store();
    let home = fixture.home.clone();
    let mut removed = Vec::new();
    for row in crate::layout::of(crate::layout::Scope::All) {
        let path = home.join(row.short());
        Fixture::write(&path.join("f"), b"x");
        removed.push((path, row.holds));
    }
    let mut kept = Vec::new();
    for (row, why) in crate::layout::kept_at_home() {
        let path = home.join(row.short());
        Fixture::write(&path.join("f"), b"x");
        kept.push((path, row.short(), why));
    }
    let mine = home.join("mine/notes");
    Fixture::write(&mine, b"mine");
    let (result, said) = fixture.clean(false, true);
    assert_eq!(result.expect("clean all"), 0);
    for (path, holds) in removed {
        assert!(!path.exists(), "{} kept", path.display());
        assert!(said.contains(holds), "{holds} not reported: {said}");
    }
    for (path, short, why) in kept {
        assert!(path.exists(), "{} removed", path.display());
        assert!(said.contains(&format!("kept: {short}: {why}")), "{said}");
    }
    assert!(mine.exists());
    assert!(!store.exists());
}

#[test]
fn clean_unroots_checkouts_cached_answers_and_keeps_other_checkouts() {
    use blaze_cas::plain::{Namespace, ROOT_LIFE_NS, Settings};
    use blaze_keyed::kind::ReservedTag;

    let fixture = Fixture::new();
    fixture.tagged_store();
    let other = fixture._dir.path().join("other");
    std::fs::create_dir(&other).expect("other checkout");
    let canonical = fixture.checkout.canonicalize().expect("checkout path");
    let ws_root = crate::engine_answer::root_name(canonical.to_str().expect("checkout"));
    let ws_scoped = format!("{}.s.test", ws_root.as_str());
    let other_root = crate::engine_answer::root_name(other.to_str().expect("other"));
    let home =
        crate::store::Home::of(Some(HomeRoot::BlazeHome(fixture.home.to_str().expect("home"))))
            .expect("home");
    let alloc = std::alloc::Global;
    let boot = crate::store::boot_or_said(&mut std::io::sink()).expect("boot");
    let record = blaze_cas::Key(blaze_ids::ContentId::of("clean test payload", b"payload"));
    let lent = home
        .open_store(&Settings::default(), crate::store::Facts { boot, nonce: 11 }, alloc)
        .expect("store");
    lent.put(&record, Namespace::LOCAL, ReservedTag::Drive.tag(), b"payload").expect("put");
    for name in [ws_root.as_str(), ws_scoped.as_str(), other_root.as_str()] {
        lent.root_for(name, &[record], ROOT_LIFE_NS).expect("pin");
    }
    crate::store::plain_place::after_answer(&lent, 0).expect("commit");
    drop(lent);
    assert!(
        home.dir().join(crate::store::plain_place::STORE_DIR).join("head").exists(),
        "native store head missing"
    );

    let (result, said) = fixture.clean(false, false);
    assert_eq!(result.expect("clean"), 0);
    assert!(said.contains("cleared 2 cached answer roots for this checkout"), "{said}");
    let lent = home
        .open_store(&Settings::default(), crate::store::Facts { boot, nonce: 12 }, alloc)
        .expect("reopen");
    assert!(!lent.has_root(ws_root.as_str()), "whole answer retained");
    assert!(!lent.has_root(&ws_scoped), "scoped answer retained");
    assert!(lent.has_root(other_root.as_str()), "other checkout's answer removed");
    assert!(lent.get(&record).expect("get").is_some(), "shared record removed");
    drop(lent);
    let (again, said) = fixture.clean(false, false);
    assert_eq!(again.expect("second clean"), 0);
    assert_eq!(said.trim(), NOTHING);
}
