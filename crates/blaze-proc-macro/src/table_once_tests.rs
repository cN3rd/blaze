//! A run's pending row has the same bytes as the canonical encoding and decodes back to it.

use blaze_expand::{
    Edition, ProcDiagnostic, ProcLevel, Produced, ReadAnswer, ReadKind, Reads, Text, TokenOrigin,
    Transparency, lex,
};
use blaze_ids::ContentId;

use super::{open, produced_of, row_bytes};
use crate::TestValue;
use crate::record::DirStore;

const EDITION: Edition = Edition::E2024;

/// A run's answer with every part a row holds: tokens with origins, two reads, both kinds of
/// diagnostic and their text, in `alloc`.
fn produced() -> Produced {
    let tokens = lex("struct S { a: u32, b: (u8, [u16; 4]) } impl S { fn f() {} }", EDITION)
        .required("lexes");
    let mut reads = Reads::new();
    reads
        .push(
            ReadKind::Env,
            "CARGO_PKG_NAME",
            ReadAnswer::Digest(ContentId::of("table once test", b"name")),
        )
        .required("a read");
    reads.push(ReadKind::Env, "ABSENT", ReadAnswer::Absent).required("a read");
    let text: &[u8] = b"a note on S; the macro panicked";
    let mut out = { crate::record::new_produced(tokens, reads) };
    for at in 0..out.tokens.len() {
        out.origins.push(if at % 3 == 0 {
            TokenOrigin::Input(0)
        } else {
            TokenOrigin::Made(Transparency::Transparent)
        });
    }
    out.text.extend_from_slice(text);
    out.diagnostics.push(ProcDiagnostic::Emitted {
        level: ProcLevel::Note,
        message: Text { at: 0, len: 11 },
        at: Some(TokenOrigin::Input(0)),
    });
    out.diagnostics.push(ProcDiagnostic::Panicked { message: Text { at: 13, len: 18 } });
    out
}

#[test]
fn table_once_a_row_round_trips_its_encoding() {
    let produced = produced();
    let dir =
        tempfile::Builder::new().prefix("blaze-pm-table-once-").tempdir_in(".").required("fixture");
    let store = DirStore::expansions(dir.path());
    let krate = ContentId::of("table once test crate", b"one");
    let base = ContentId::of("table once test base", b"one");
    let results = open(&store, krate).unwrap_or_else(|error| panic!("opened: {error}"));
    results.insert(base, &produced).unwrap_or_else(|error| panic!("inserted: {error}"));

    // Oracle: the pending row's bytes are the one encoding's, and decode back to the run.
    let pending = results.pending().unwrap_or_else(|error| panic!("pending: {error}"));
    let row = pending.rows.iter().find(|row| row.key == base).required("the row is pending");
    let whole = row_bytes(&produced).required("keepable");
    let (list, answer) = whole.split_at(row.list.len());
    assert!(
        list == row.list.as_slice() && answer == row.answer.as_slice(),
        "the row's bytes are not row_bytes'"
    );
    let back = produced_of(row.list.as_slice(), row.answer.as_slice(), EDITION)
        .required("the row decodes");
    assert_eq!(
        row_bytes(&back).required("keepable"),
        whole,
        "the row decoded and encoded again is other bytes"
    );
    drop(pending);
}
