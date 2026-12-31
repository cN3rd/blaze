use blaze_cas::plain::Settings;
use blaze_drive::Key;
use blaze_ids::ContentId;

use super::{Facts, PlainPlace, after_answer};
use crate::store::{Home, HomeRoot};

#[test]
fn checkpoint_and_stage_flush_respect_zero_and_watermark() {
    use super::{
        CHECKPOINT_AGE_NS, COMMIT_BYTES, STAGE_FLUSH_BYTES, checkpoint_due, stage_flush_due,
    };
    assert!(!checkpoint_due(0, u64::MAX, COMMIT_BYTES));
    assert!(checkpoint_due(COMMIT_BYTES + 1, 0, COMMIT_BYTES));
    assert!(!checkpoint_due(COMMIT_BYTES, CHECKPOINT_AGE_NS - 1, COMMIT_BYTES));
    assert!(checkpoint_due(1, CHECKPOINT_AGE_NS, COMMIT_BYTES));
    assert!(!stage_flush_due(0, STAGE_FLUSH_BYTES));
    assert!(!stage_flush_due(STAGE_FLUSH_BYTES - 1, STAGE_FLUSH_BYTES));
    assert!(stage_flush_due(STAGE_FLUSH_BYTES, STAGE_FLUSH_BYTES));
}

#[test]
fn small_put_is_visible_to_snapshots_and_survives_answer_commit() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
    let home = Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("UTF-8 temp path"))))
        .expect("home");
    let alloc = std::alloc::Global;
    let key = Key(ContentId::of("small stage flush key", b"v1"));
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 5151 }, alloc)
        .expect("store");
    let mut place = PlainPlace::new(&lent, false);
    place.put(key, false, b"small edit record").expect("put");
    assert!(!place.flush_puts_if_large().expect("flush"));
    assert_eq!(place.commits(), 0);
    let snap = place.snapshot_in().expect("snapshot");
    assert_eq!(
        snap.get(&blaze_cas::Key(key.0)).expect("snapshot read"),
        Some(&b"small edit record"[..])
    );
    drop(snap);
    drop(place);
    assert_eq!(after_answer(&lent, 0).expect("answer").segments_written, 1);
    drop(lent);

    let reopened = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 5152 }, alloc)
        .expect("reopen");
    assert_eq!(
        reopened.get(&blaze_cas::Key(key.0)).expect("get").expect("durable record").bytes,
        b"small edit record"
    );
}

#[test]
pub(super) fn a_checkpoint_is_due_past_the_bytes_or_the_age_and_never_with_nothing_put() {
    use super::{CHECKPOINT_AGE_NS, COMMIT_BYTES, checkpoint_due};
    assert!(!checkpoint_due(0, u64::MAX, COMMIT_BYTES));
    assert!(checkpoint_due(COMMIT_BYTES + 1, 0, COMMIT_BYTES));
    assert!(!checkpoint_due(COMMIT_BYTES, CHECKPOINT_AGE_NS - 1, COMMIT_BYTES));
    assert!(checkpoint_due(1, CHECKPOINT_AGE_NS, COMMIT_BYTES));
}

#[test]
pub(super) fn small_stage_flush_stays_in_arena_visible_to_snapshots_and_commits_once_after_answer()
{
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("temporary home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let key = Key(ContentId::of("small stage flush key", b"v1"));
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 5151 }, alloc)
        .expect("store");
    let mut place = PlainPlace::new(&lent, false);
    place.put(key, false, b"small edit record").expect("put");
    assert!(!place.flush_puts_if_large().expect("flush"));
    assert_eq!(place.commits(), 0);
    let snap = place.snapshot_in().expect("snapshot");
    assert_eq!(snap.get(&blaze_cas::Key(key.0)).expect("read"), Some(&b"small edit record"[..]));
    drop(snap);
    drop(place);
    assert_eq!(after_answer(&lent, 0).expect("answer").segments_written, 1);
    drop(lent);
    let reopened = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 5152 }, alloc)
        .expect("reopen");
    assert_eq!(
        reopened.get(&blaze_cas::Key(key.0)).expect("get").expect("record").bytes,
        b"small edit record"
    );
}

#[test]
fn records_are_read_in_place_and_reach_the_next_process_by_the_commit_after_the_answer() {
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 1 }, alloc)
        .expect("store");
    let mut place = PlainPlace::new(&lent, false);
    let keys: Vec<_> =
        (0u32..100).map(|n| Key(ContentId::of("plain place record", &n.to_le_bytes()))).collect();
    for (n, &key) in keys.iter().enumerate() {
        let value = format!("value {n}");
        place.put(key, false, value.as_bytes()).expect("put");
        assert_eq!(place.get(key).expect("get").expect("arena record").bytes, value.as_bytes());
    }
    drop(place);
    assert_eq!(after_answer(&lent, 0).expect("answer").segments_written, 1);
    drop(lent);
    let reopened = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 2 }, alloc)
        .expect("reopen");
    let mut place = PlainPlace::new(&reopened, false);
    for (n, &key) in keys.iter().enumerate() {
        let value = format!("value {n}");
        assert_eq!(place.get(key).expect("get").expect("committed record").bytes, value.as_bytes());
    }
    assert!(
        place
            .get(Key(ContentId::of("plain place record", &5000u32.to_le_bytes())))
            .expect("absent")
            .is_none()
    );
    assert!(matches!(
        place.put(keys[7], false, b"different"),
        Err(super::PlaceError::Lent(blaze_cas::plain::LentError::TwoValues { .. }))
    ));
    place.put(keys[7], false, b"value 7").expect("identical put");
}

#[test]
fn a_refused_put_names_its_record_and_where_the_two_differ()
-> Result<(), blaze_drive::record::EncodeError> {
    use crate::store::{Clash, Form};
    use blaze_cas::plain::LentError;
    use blaze_drive::record::write_plain;
    use blaze_drive::{Kind, Name};
    use blaze_keyed::store::{Holder, TwoValues};

    let name = Name::new(Kind::CrateScope, ContentId([2; 32]));
    let held_record = write_plain(name, ContentId([6; 32]), ContentId([7; 32]), &[], &[1, 2, 3, 4]);
    let other_record =
        write_plain(name, ContentId([6; 32]), ContentId([7; 32]), &[], &[1, 2, 9, 4]);
    let held = held_record.try_as_slice()?;
    let other = other_record.try_as_slice()?;
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let key = Key(ContentId::of("refused put", b"same key"));
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 3 }, std::alloc::Global)
        .expect("open");
    let mut place = PlainPlace::new(&lent, false);
    place.put(key, false, held).expect("first put");
    place.put(key, false, held).expect("identical put");
    let refused = match place.put(key, false, other) {
        Err(super::PlaceError::Lent(
            refused @ LentError::TwoValues {
                two: TwoValues { held: Holder::ThisProcess, differs_at: Some(_), .. },
                ..
            },
        )) => refused,
        value => panic!("different put not refused: {value:?}"),
    };
    let clash = Clash::of(place.get(key).expect("get").map(|got| got.bytes), other);
    assert_eq!(
        (clash.name, clash.held, clash.put, clash.field, clash.payload_at),
        (Some(name), Form::Whole, Form::Whole, "payload", Some(2)),
        "{clash}"
    );
    let line = crate::store::StoreFailure::TwoValues { key, lent: refused, clash }.to_string();
    assert!(
        line.contains(&format!("{name}"))
            && line.contains("first differing in payload at payload byte 2"),
        "{line}"
    );
    assert!(
        line.contains("put earlier by this command") && line.contains("does not get past it"),
        "{line}"
    );
    drop(place);
    after_answer(&lent, 0).expect("commit");
    drop(lent);

    let reopened = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 4 }, std::alloc::Global)
        .expect("reopen");
    let mut place = PlainPlace::new(&reopened, false);
    let refused = match place.put(key, false, other) {
        Err(super::PlaceError::Lent(
            refused @ LentError::TwoValues {
                two: TwoValues { held: Holder::Committed, differs_at: Some(_), .. },
                ..
            },
        )) => refused,
        value => panic!("committed put not refused: {value:?}"),
    };
    let clash = Clash::of(place.get(key).expect("get").map(|got| got.bytes), other);
    let line = crate::store::StoreFailure::TwoValues { key, lent: refused, clash }.to_string();
    assert!(line.contains("committed") && line.contains("blaze clean --store"), "{line}");
    Ok(())
}

#[test]
fn active_form_reopens_a_delta_chain_and_is_excluded_from_cleanup() {
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let mut keys: Vec<Key> = Vec::new();
    for i in 0..4u32 {
        let key = Key(ContentId::of("active delta chain", &i.to_le_bytes()));
        let lent = home
            .open_store(
                &Settings::default(),
                Facts { boot: Some(1), nonce: u64::from(i) + 20 },
                alloc,
            )
            .expect("open");
        for (n, &previous) in keys.iter().enumerate() {
            assert_eq!(
                lent.get(&blaze_cas::Key(previous.0)).expect("get").expect("held").bytes,
                format!("delta-{n}").as_bytes()
            );
        }

        let mut place = PlainPlace::new(&lent, false);
        place.put(key, false, format!("delta-{i}").as_bytes()).expect("put");

        drop(place);
        after_answer(&lent, 0).expect("commit");
        keys.push(key);
    }
    let foreign = home.dir().join(super::STORE_ROOT).join("f4s2");
    std::fs::create_dir_all(&foreign).expect("foreign form");
    std::fs::write(foreign.join("head"), b"other").expect("foreign head");
    let mut said = Vec::new();
    assert_eq!(crate::clean::sweep_other_forms(home.dir(), u64::MAX, &mut said).expect("sweep"), 1);
    assert!(!foreign.exists());
    let lent = home
        .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 25 }, alloc)
        .expect("reopen active form");
    for (n, &key) in keys.iter().enumerate() {
        assert_eq!(
            lent.get(&blaze_cas::Key(key.0)).expect("get").expect("held").bytes,
            format!("delta-{n}").as_bytes()
        );
    }
}

#[test]
fn a_pin_keeps_a_programs_records_through_compaction_past_the_cap() {
    use blaze_cas::plain::Liveness;
    use blaze_keyed::kind::{Namespace, ReservedTag};
    let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("home");
    let home =
        Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("path")))).expect("home");
    let alloc = std::alloc::Global;
    let settings = Settings {
        max_store_bytes: Some(blaze_cas::plain::MIN_MAX_STORE_BYTES),
        ..Settings::default()
    };
    let lent = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 300 },
            Liveness::Reached,
            alloc,
        )
        .expect("store");
    let keys: Vec<_> = (0u32..20)
        .map(|n| blaze_cas::Key(ContentId::of("pinned program record", &n.to_le_bytes())))
        .collect();
    for (n, &key) in keys.iter().enumerate() {
        lent.put(&key, Namespace::LOCAL, ReservedTag::Drive.tag(), format!("entry-{n}").as_bytes())
            .expect("put");
    }
    lent.root_for("program.keep", &keys, blaze_cas::plain::ROOT_LIFE_NS).expect("pin");
    after_answer(&lent, 0).expect("commit");
    drop(lent);
    let lent = home
        .open_store_with_liveness(
            &settings,
            Facts { boot: Some(1), nonce: 301 },
            Liveness::Reached,
            alloc,
        )
        .expect("reopen");
    lent.fold_slice().expect("compact");
    lent.commit().expect("publish");
    for (n, &key) in keys.iter().enumerate() {
        assert_eq!(
            lent.get(&key).expect("get").expect("pinned entry").bytes,
            format!("entry-{n}").as_bytes()
        );
    }
}
