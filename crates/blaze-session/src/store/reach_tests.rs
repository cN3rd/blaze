use super::plain_place::after_answer;
use super::roots::{self, RootName};
use super::{Facts, Home, HomeRoot};
use blaze_cas::plain::{Liveness, Settings};
use blaze_ids::ContentId;
use blaze_keyed::kind::{Namespace, ReservedTag};

fn home() -> (tempfile::TempDir, Home) {
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    (temp, home)
}

#[test]
fn std_s_code_outlives_the_program_that_made_it() {
    let (_dir, home) = home();
    let alloc = std::alloc::Global;
    let key = blaze_cas::Key(ContentId::of("std code of a program", b"core::fmt"));
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 1 },
            Liveness::Reached,
            alloc,
        )
        .expect("store");
    lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"std code").expect("put");
    roots::keep_toolchain(&lent, blaze_toolchain::PINNED, &[key], &[])
        .expect("toolchain root")
        .expect("root");
    lent.root_for("old.program", &[key], 1).expect("short program root");
    after_answer(&lent, 0).expect("commit");
    drop(lent);
    std::thread::sleep(std::time::Duration::from_millis(2));

    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 2 },
            Liveness::Reached,
            alloc,
        )
        .expect("next process");
    assert!(lent.root_named("old.program").is_none(), "expired program root is still live");
    assert!(
        lent.root_named(RootName::toolchain(blaze_toolchain::PINNED).as_str()).is_some(),
        "toolchain root lost"
    );
    lent.fold_slice().expect("reach sweep");
    lent.commit().expect("publish sweep");
    assert_eq!(lent.get(&key).expect("read std").expect("toolchain code").bytes, b"std code");
}

#[test]
fn keep_toolchain_with_empty_puts_renews_in_o1_and_keeps_std_alive() {
    let (_dir, home) = home();
    let alloc = std::alloc::Global;
    let key = blaze_cas::Key(ContentId::of("toolchain renewable code", b"std"));
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 3 },
            Liveness::Reached,
            alloc,
        )
        .expect("store");
    lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"std bytecode").expect("put");
    roots::keep_toolchain(&lent, blaze_toolchain::PINNED, &[key], &[])
        .expect("keep toolchain")
        .expect("root");
    after_answer(&lent, 0).expect("commit");
    drop(lent);

    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 4 },
            Liveness::Reached,
            alloc,
        )
        .expect("reopen");
    let before = lent.put_tally();
    assert!(
        roots::keep_toolchain(&lent, blaze_toolchain::PINNED, &[], &[]).expect("renew").is_some()
    );
    assert_eq!(lent.uncommitted_bytes(), 0, "empty renewal wrote record bytes");
    assert_eq!(lent.put_tally(), before, "empty renewal made an index");
    after_answer(&lent, 0).expect("commit renewal");
    drop(lent);
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 5 },
            Liveness::Reached,
            alloc,
        )
        .expect("reopen after renewal");
    lent.fold_slice().expect("reach sweep");
    lent.commit().expect("publish sweep");
    assert_eq!(lent.get(&key).expect("get").expect("std code").bytes, b"std bytecode");
}

#[test]
fn every_record_a_later_run_reads_is_reached_from_a_root() {
    let (_dir, home) = home();
    let alloc = std::alloc::Global;
    let keys: Vec<_> =
        (0u32..32).map(|n| blaze_cas::Key(ContentId::of("run code", &n.to_le_bytes()))).collect();
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 6 },
            Liveness::Reached,
            alloc,
        )
        .expect("store");
    for (n, &key) in keys.iter().enumerate() {
        lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), format!("code-{n}").as_bytes())
            .expect("put code");
    }
    lent.root_for("expired.checkout", &keys[..16], 1).expect("short checkout root");
    lent.root_for("live.checkout", &keys[16..], blaze_cas::plain::ROOT_LIFE_NS)
        .expect("live checkout root");
    after_answer(&lent, 0).expect("commit");
    drop(lent);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let lent = home
        .open_store_with_liveness(
            &Settings::default(),
            Facts { boot: Some(1), nonce: 7 },
            Liveness::Reached,
            alloc,
        )
        .expect("next process");
    assert!(lent.root_named("expired.checkout").is_none());
    assert!(lent.root_named("live.checkout").is_some());
    lent.fold_slice().expect("sweep");
    lent.commit().expect("publish sweep");
    for (n, &key) in keys.iter().enumerate().skip(16) {
        assert_eq!(
            lent.get(&key).expect("get").expect("live run code").bytes,
            format!("code-{n}").as_bytes()
        );
    }
}
