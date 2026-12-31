use blaze_build_script::record::{Kind, Store};
use blaze_ids::ContentId;

use super::{DirStore, FilesError};
use crate::TestValue as _;

fn key() -> ContentId {
    ContentId::of("blaze-proc-macro record test", b"one")
}

#[test]
fn records_reject_conflicts_and_repair_torn_files() {
    let dir =
        tempfile::Builder::new().prefix("blaze-proc-record-").tempdir_in(".").required("fixture");
    let store = DirStore::expansions(dir.path());
    store.put(Kind::Answer, key(), b"one").required("publish");
    assert_eq!(store.get(Kind::Answer, &key()).required("read"), Some(b"one".to_vec()));
    assert!(matches!(store.put(Kind::Answer, key(), b"two"), Err(FilesError::OtherBytes { .. })));

    let file = dir.path().join("proc-macro/records/answer").join(const_hex::encode(key().0));
    std::fs::write(&file, b"torn").required("corrupt record");
    assert_eq!(store.get(Kind::Answer, &key()).required("read torn"), None);
    store.put(Kind::Answer, key(), b"repaired").required("repair");
    assert_eq!(
        store.get(Kind::Answer, &key()).required("read repaired"),
        Some(b"repaired".to_vec())
    );
}

#[test]
fn loose_count_requires_space_for_origins_and_tail() {
    let mut bytes = [0u8; 4 + 17 + 8];
    bytes[..4].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(super::Cursor { bytes: &bytes }.loose_count().required("exact fit"), 1);
    assert!(matches!(
        super::Cursor { bytes: &bytes[..bytes.len() - 1] }.loose_count(),
        Err(super::Corrupt::Shape("the token count"))
    ));
    bytes[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(super::Cursor { bytes: &bytes }.loose_count().is_err());
    assert!(super::Cursor { bytes: &[0; 11] }.loose_count().is_err());
}

#[test]
fn token_of_rejects_noncanonical_flags_and_padding() {
    assert_eq!(super::token_of([0, 2, 0, 0, 0, 0, 0, 0]), None);
    assert_eq!(super::token_of([0, 0, 0, 1, 0, 0, 0, 0]), None);
    assert_eq!(super::token_of([1, 0, 1, 0, b'+', 0, 0, 0]), None);
    assert_eq!(super::token_of([2, 0, 4, 1, 0, 0, 0, 0]), None);
    assert_eq!(super::token_of([3, 0, 0, 0, 0, 0, 0, 1]), None);
    assert_eq!(super::token_of([4, 1, 1, 0, 0, 0, 0, 0]), None);
    assert!(super::token_of([0, 1, 0, 0, 0, 0, 0, 0]).is_some());
    assert!(super::token_of([2, 0, 5, 2, 0, 0, 0, 0]).is_some());
}
