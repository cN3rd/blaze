//! Writer output is pinned byte by byte, including after buffer growth.

use core::mem::size_of;

use alloc::vec::Vec;

use crate::format_core::declared::{Fields, Reflected, assert_declared};
use crate::format_core::{
    AlignedIn, FormatError, Own, Part, Persist, Placed, Record, Rel, RelSpan, SchemaHash, Slice,
    Str, Writer, WriterIn, WriterOpts, must_ok, open, open_as, schema, schema_of, to_bytes,
};

#[derive(Clone, Copy)]
#[repr(C)]
struct NoteRoot {
    spans: Slice<RelSpan>,
    text: Str,
    id: u64,
}

impl NoteRoot {
    const SPANS: usize = Reflected::<Self>::checked_offset::<{ Reflected::<Self>::COUNT }>("spans");
    const TEXT: usize = Reflected::<Self>::checked_offset::<{ Reflected::<Self>::COUNT }>("text");
    const ID: usize = Reflected::<Self>::checked_offset::<{ Reflected::<Self>::COUNT }>("id");
}

const _: () = assert!(
    size_of::<NoteRoot>() == size_of::<Slice<RelSpan>>() + size_of::<Str>() + size_of::<u64>(),
    "NoteRoot has padding: order its fields by alignment",
);

impl crate::format_core::declared::Declared for NoteRoot {
    const SCHEMA: SchemaHash = schema_of(&[
        Part::Str("NoteRoot"),
        Part::U64(1),
        Part::Str("spans"),
        Part::U64(crate::format_core::wire_size(Self::SPANS)),
        Part::Schema(<Slice<RelSpan> as Record>::SCHEMA),
        Part::Str("text"),
        Part::U64(crate::format_core::wire_size(Self::TEXT)),
        Part::Schema(<Str as Record>::SCHEMA),
        Part::Str("id"),
        Part::U64(crate::format_core::wire_size(Self::ID)),
        Part::Schema(<u64 as Record>::SCHEMA),
    ]);
    type Layout = Fields<(Slice<RelSpan>, (Str, (u64, ())))>;
}

const _: () = assert_declared::<NoteRoot>();

struct Note {
    spans: [RelSpan; 2],
    text: &'static str,
    id: u64,
}

impl Persist for Note {
    const SCHEMA: SchemaHash = schema("blaze-format-core writer test Note");
    type Ref<'a> = (&'a [RelSpan], &'a str, u64);

    fn write<P: WriterIn>(&self, out: &mut Writer<P>) -> u64 {
        let spans = out.push_slice(&self.spans);
        let text = out.push_str(self.text);
        let at = out.next::<NoteRoot>();
        let field = |offset: usize| at + crate::format_core::derive_record::usize_to_u64(offset);
        let root = NoteRoot {
            spans: Slice::between(field(NoteRoot::SPANS), spans, self.spans.len()),
            text: Slice::between(field(NoteRoot::TEXT), text, self.text.len()),
            id: self.id,
        };
        let written = out.push(&root);
        assert_eq!(written, at);
        at
    }

    fn read(buffer: &[u8]) -> Result<Self::Ref<'_>, FormatError> {
        let root = open_as::<NoteRoot>(buffer, Self::SCHEMA)?;
        Ok((root.spans.follow(buffer)?, root.text.as_str(buffer)?, root.id))
    }
}

fn note() -> Note {
    Note {
        spans: [RelSpan { start: 1, len: 2 }, RelSpan { start: 3, len: 4 }],
        text: "ab",
        id: 0x0102_0304_0506_0708,
    }
}

/// The buffer [`note`] is, written out by hand from the format's rules: the header, the spans
/// at 56, the text at 72, the root at 80 (aligned to 8), the end padded to 112.
fn pinned() -> Vec<u8> {
    let mut bytes = Vec::with_capacity(112);
    assert!(bytes.capacity() >= 112);
    bytes.extend_from_slice(b"BLAZEV2\0");
    bytes.extend_from_slice(&Note::SCHEMA.0.0);
    bytes.extend_from_slice(&112u64.to_le_bytes());
    bytes.extend_from_slice(&80u64.to_le_bytes());
    for word in [1u32, 2, 3, 4] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.extend_from_slice(b"ab");
    bytes.extend_from_slice(&[0; 6]);
    bytes.extend_from_slice(&(56i32 - 80).to_le_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&(72i32 - 88).to_le_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    bytes
}

#[test]
fn a_record_is_the_same_bytes_after_growth() {
    let note = note();
    let bytes = to_bytes(&note, Own);
    assert_eq!(bytes.as_slice(), pinned().as_slice(), "the bytes the format's rules give");

    let mut small = Writer::new(WriterOpts { schema: Note::SCHEMA, alloc: Own, capacity: Some(1) });
    let root = note.write(&mut small);
    assert_eq!(
        small.finish(root).as_slice(),
        bytes.as_slice(),
        "a writer that grew writes the same bytes"
    );

    let aligned = AlignedIn::copy_from(bytes.as_slice());
    assert_eq!(
        Note::read(&aligned),
        Ok((&note.spans[..], note.text, note.id)),
        "read back in place"
    );
}

#[test]
fn aligned_copy_skips_empty_and_reads_pinned_bytes() {
    assert!(must_ok(AlignedIn::try_copy_from(&[]), "empty copy").is_empty());
    let aligned = must_ok(AlignedIn::try_copy_from(pinned().as_slice()), "pinned copy");
    let expected = note();
    assert_eq!(Note::read(&aligned), Ok((&expected.spans[..], expected.text, expected.id)));
}

#[test]
fn aligned_clone_preserves_bytes_after_original_drops() {
    let bytes = [7; crate::format_core::ALIGN + 1];
    let original = must_ok(AlignedIn::try_copy_from(&bytes), "copy");
    let copy = original.clone();
    drop(original);
    assert_eq!(&*copy, &bytes[..]);
}

#[test]
fn a_standalone_zero_sized_record_can_be_a_root_or_rel_target() {
    type Empty = [u64; 0];
    let writer = |schema| Writer::new(WriterOpts { schema, alloc: Own, capacity: None });
    let mut out = writer(Empty::SCHEMA);
    let at = out.push(&[0u64; 0]);
    let root = must_ok(AlignedIn::try_copy_from(out.finish(at).as_slice()), "root copy");
    assert!(must_ok(open::<Empty>(&root), "empty root").is_empty());

    let mut out = writer(Rel::<Empty>::SCHEMA);
    let target = out.push(&[0u64; 0]);
    let at = out.next::<Rel<Empty>>();
    out.push(&Rel::<Empty>::between(at, target));
    let root = must_ok(AlignedIn::try_copy_from(out.finish(at).as_slice()), "root copy");
    assert!(must_ok(open::<Rel<Empty>>(&root), "relative reference").target().is_some());
}

#[test]
fn zero_sized_columns_have_no_per_item_padding() {
    type Column = Slice<[u64; 0]>;
    let mut out = Writer::new(WriterOpts { schema: Column::SCHEMA, alloc: Own, capacity: None });
    let values = [[0u64; 0]; 3];
    let placed = Placed::push(&mut out, &values);
    let each = Placed::push_each(&mut out, values.len(), values.into_iter());
    assert_eq!(placed, each);
    assert_eq!(out.next::<u8>(), each.at);

    let at = out.next::<Column>();
    assert_eq!(at, each.at);
    out.push(&each.slice::<[u64; 0]>(at));
    let bytes = must_ok(AlignedIn::try_copy_from(out.finish(at).as_slice()), "column copy");
    let column = must_ok(open::<Column>(&bytes), "zero-sized column");
    assert_eq!(column.items().len(), values.len());
}
