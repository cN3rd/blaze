use blaze_ids::ContentId;

use crate::TestValue as _;
use super::{Answer, Kept, Table, Whole, file_of};
use super::super::{DirStore, SEAL_LEN};

fn krate() -> ContentId {
    ContentId::of("blaze-proc-macro table test crate", b"one")
}

fn key(k: u32) -> ContentId {
    ContentId::of("blaze-proc-macro table test", &k.to_le_bytes())
}

fn list() -> Vec<u8> {
    0u32.to_le_bytes().to_vec()
}

fn answer(k: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(&k.to_le_bytes());
    out
}

fn table_bytes(order: &[u32]) -> Vec<u8> {
    let owned: Vec<_> = order.iter().map(|&k| (key(k), list(), answer(k))).collect();
    let mut rows: Vec<_> = owned.iter().map(|(key, list, answer)| (&key.0[..], &list[..], Answer::Loose(&answer[..]))).collect();
    file_of(&krate(), None, &mut rows, blaze_own::testing::heap().alloc())
        .required("canonical table").as_slice().to_vec()
}

#[test]
fn table_is_canonical_and_reads_back_complete() {
    let one = table_bytes(&[2, 1, 3]);
    assert_eq!(one, table_bytes(&[3, 2, 1]));
    let table = Table::of(Whole { body: one[..one.len() - SEAL_LEN].to_vec() }).required("table shape");
    assert_eq!(table.len(), 3);
    for k in 1..=3 {
        let range = table.rows_of(&key(k));
        assert_eq!(range.len(), 1);
        assert_eq!(table.loose_answer(range.start, blaze_own::testing::heap().alloc()).required("answer").as_slice(), answer(k));
    }
}

#[test]
fn table_store_publishes_whole_and_reopens() {
    let dir = tempfile::Builder::new().prefix("blaze-pm-table-").tempdir_in(".").required("fixture");
    let store = DirStore::expansions(dir.path());
    let first = super::open(&store, krate(), blaze_own::testing::heap().shared()).required("open empty");
    first.insert_bytes(&store, key(1), list(), answer(1)).required("insert");
    assert!(matches!(first.keep(&store, &[]), Ok(Kept::Written { rows: 1, .. })));
    let again = super::open(&store, krate(), blaze_own::testing::heap().shared()).required("reopen");
    assert_eq!(again.table().len(), 1);
}
