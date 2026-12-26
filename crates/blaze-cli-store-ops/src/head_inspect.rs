//! Read the committed store head without scanning segment payloads.

use blaze_cas::plain;
use bstd::Cx;
use bstd::fs::{Dir, Entries, EntryKind, FsKind, ReadOnly};
use bstd::int::Cast;
use bstd::mem::Bytes;

/// Both diagnostics read only the ranges requested by the store's replay engine.
/// A missing log may be a torn commit. A failed confined read must stop inspection.
struct ManifestLogs<'a> {
    cx: &'a Cx,
    home: &'a Dir<ReadOnly>,
    entries: &'a Entries,
    bytes: Bytes<'a>,
}

impl plain::ManifestReader for ManifestLogs<'_> {
    fn read(&mut self, log: u64, at: u64, len: usize) -> Option<&[u8]> {
        let name = blaze_own::text::format(self.cx.frame(), core::format_args!("manifests-{log:016x}"));
        let Some(index) = self.entries.find(name.as_str()) else { return Some(&[]) };
        if self.entries.kind(index) != EntryKind::File {
            return None;
        }
        if at.checked_add(Cast::<usize, u64>::widen(len))? > self.entries.len_of(index) {
            return Some(&[]);
        }
        let path = self.entries.path(index).ok()?;
        self.bytes.clear();
        match self.home.read_range_confined(self.cx, &path, at, len, &mut self.bytes) {
            Ok(_) => Some(self.bytes.as_slice()),
            Err(error) if error.kind == FsKind::NotFound => Some(&[]),
            Err(_) => None,
        }
    }
}

pub fn inspect_store_head(
    cx: &Cx,
    home: &Dir<ReadOnly>,
    entries: &Entries,
    index: usize,
) -> Option<plain::HeadInspection> {
    if entries.kind(index) != EntryKind::File || entries.len_of(index) > Cast::<usize, u64>::widen(plain::HEAD_LEN) {
        return None;
    }
    let path = entries.path(index).ok()?;
    let mut head = Bytes::new_in(cx.frame(), "store head");
    // A cut second slot can leave the first slot and its entire chain intact.
    // Read one extra byte so CAS also rejects a head that grew past its limit.
    home.read_range_confined(cx, &path, 0, plain::HEAD_LEN + 1, &mut head).ok()?;
    let mut logs = ManifestLogs { cx, home, entries, bytes: Bytes::new_in(cx.frame(), "store manifest") };
    plain::inspect_head(head.as_slice(), &mut logs)
}
