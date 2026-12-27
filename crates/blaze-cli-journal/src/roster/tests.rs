use super::{Form, Version, decode, encode, entry_name, live, write_entry};

#[test]
fn roster_round_trips_and_rejects_corrupt_entries() {
    let id = Version::of(b"build").unwrap();
    let mut bytes = [0; super::ENTRY_MAX];
    let len = encode("/bin/blaze", &id, 42, &mut bytes).unwrap();
    let decoded = decode(&bytes[..len]).unwrap();
    assert_eq!((decoded.path, decoded.id, decoded.day), ("/bin/blaze", id, 42));
    assert_eq!(decode(&bytes[..len - 1]).err(), Some(Form::Cut));
    bytes[4] = 9;
    assert_eq!(decode(&bytes[..len]).err(), Some(Form::Version(9)));
}

#[test]
fn roster_lists_entries_sorted_and_stale_without_binary_reads() {
    let home = tempfile::tempdir().unwrap();
    let id = Version::of(b"old build").unwrap();
    write_entry(home.path(), "/nonexistent/example-b", &id, 1).unwrap();
    write_entry(home.path(), "/nonexistent/example-a", &id, 1).unwrap();
    let rows = live(home.path(), 40, blaze_own::Alloc::global()).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows.row(0).unwrap().state, super::State::Stale);
    assert_eq!(rows.row(1).unwrap().state, super::State::Stale);
    assert!(rows.row(0).unwrap().name < rows.row(1).unwrap().name);
    assert_eq!(rows.row(0).unwrap().name, entry_name(rows.path(0).unwrap()));
}
