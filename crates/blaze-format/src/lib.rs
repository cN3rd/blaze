//! blaze v2's data format (docs/plan/design/bottom.md section 13): **the bytes in memory are the
//! bytes on disk**.
//!
//! The format itself (records, their views, [`Writer`], [`record!`]) is blaze-format-core's,
//! on `core` alone so a `#![no_std]` crate defines and reads records; this crate re-exports all
//! of it at the paths it always had, and adds the [`cursor`] codec and the
//! span side table ([`Spans`]). LEB128 uses crates.io `leb128`. See blaze-format-core's crate
//! docs for the format.
//!
//! Spans are never in a record that is hashed: they sit in a side table ([`Spans`]), and a
//! record names one by [`SpanRef`].
//!
//! # `core` and `alloc`
//!
//! The crate is `#![no_std]`. Use [`cursor::Put`] with `&mut Vec<u8>`.
//! [`Persist`] takes its writer explicitly. [`Spans`] owns a standard `Vec`.
// Tests use std's collections and printing; the crate itself sees `std` only under its feature.
#![cfg_attr(not(test), no_std)]
#![cfg_attr(not(test), forbid(unsafe_code))]
extern crate alloc;
// #![blaze::sans_io]
// #![deny(blaze::sans_io_core)]

#[cfg(all(feature = "std", not(test)))]
extern crate std;

pub mod cursor;
pub mod wire_codec;
pub mod zero_copy;

use alloc::vec::Vec;
use core::mem::{align_of, size_of, size_of_val};

use blaze_format_core::declared::{Fields, Reflected, assert_declared};
use blaze_format_core::derive_record::usize_to_u64;
use blaze_ids::ContentId;

// Every public item of blaze-format-core, named one by one: a path of this crate is a promise
// to the hundred crates that use it, so none appears or goes by a glob.
/// DEPRECATED (the `std` feature): a copy on the global heap; use [`AlignedIn`] directly.
#[cfg(feature = "std")]
pub use blaze_format_core::Aligned;
pub use blaze_format_core::{
    ALIGN, AlignedIn, BUFFER_DOMAIN, ColumnError, FormatError, HEADER_LEN, Header, Items, MAGIC,
    Offset, Own, Part, Persist, Placed, Record, Rel, RelSpan, SCHEMA_DOMAIN, SchemaHash, Slice,
    SpanRef, Str, Text, Unfit, Verified, WRITER_CAPACITY, WordTable, WordTables, WriteBuffer,
    Writer, WriterIn, WriterOpts, buffer_id, bytes_of_slice, check_field, check_field_shallow,
    declared, field, field_columns, header, open, open_as, open_verified, read_verified, record,
    record_at, reopen, row_words, rows, schema, schema_of, to_bytes,
};

/// A [`Spans`] buffer's root.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct SpansRoot {
    anchor: ContentId,
    spans: Slice<RelSpan>,
}

impl SpansRoot {
    const ANCHOR: usize =
        Reflected::<Self>::checked_offset::<{ Reflected::<Self>::COUNT }>("anchor");
    const SPANS: usize = Reflected::<Self>::checked_offset::<{ Reflected::<Self>::COUNT }>("spans");
}

const _: () = assert!(
    size_of::<SpansRoot>() == size_of::<ContentId>() + size_of::<Slice<RelSpan>>(),
    "SpansRoot has padding: order its fields by alignment",
);

impl declared::Declared for SpansRoot {
    const SCHEMA: SchemaHash = schema_of(&[
        Part::Str("SpansRoot"),
        Part::U64(1),
        Part::Str("anchor"),
        Part::U64(usize_to_u64(Self::ANCHOR)),
        Part::Schema(<ContentId as Record>::SCHEMA),
        Part::Str("spans"),
        Part::U64(usize_to_u64(Self::SPANS)),
        Part::Schema(<Slice<RelSpan> as Record>::SCHEMA),
    ]);
    type Layout = Fields<(ContentId, (Slice<RelSpan>, ()))>;
}

const _: () = assert_declared::<SpansRoot>();

/// Why a span could not be appended to its anchor's table.
#[derive(Debug)]
pub enum SpanError {
    Index(core::num::TryFromIntError),
}

/// The span side table of one anchor: what a [`SpanRef`] of that anchor indexes.
/// Reading needs none of it ([`SpansRef`]).
pub struct Spans {
    pub anchor: ContentId,
    spans: Vec<RelSpan>,
}

impl PartialEq for Spans {
    fn eq(&self, other: &Spans) -> bool {
        self.anchor == other.anchor && self.as_slice() == other.as_slice()
    }
}

impl Eq for Spans {}

impl core::fmt::Debug for Spans {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Spans")
            .field("anchor", &self.anchor)
            .field("spans", &self.as_slice())
            .finish()
    }
}

impl Spans {
    /// An empty table of `anchor`'s spans.
    pub fn new(anchor: ContentId) -> Spans {
        Spans { anchor, spans: Vec::new() }
    }

    /// All spans in index order.
    pub fn as_slice(&self) -> &[RelSpan] {
        self.spans.as_slice()
    }

    /// Adds a span `len` bytes long, `start` bytes from the anchor's start.
    /// Leaves the table unchanged on index overflow.
    pub fn push(&mut self, start: u32, len: u32) -> Result<SpanRef, SpanError> {
        let index = u32::try_from(self.spans.len()).map_err(SpanError::Index)?;
        self.spans.push(RelSpan { start, len });
        Ok(SpanRef { anchor: self.anchor, index })
    }

    /// The span `span` names, `None` for a span of another anchor or past this table.
    pub fn get(&self, span: SpanRef) -> Option<RelSpan> {
        SpansRef { anchor: self.anchor, spans: self.as_slice() }.get(span)
    }
}

/// [`Spans`] read in place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SpansRef<'a> {
    pub anchor: ContentId,
    pub spans: &'a [RelSpan],
}

impl SpansRef<'_> {
    pub fn get(&self, span: SpanRef) -> Option<RelSpan> {
        if span.anchor != self.anchor {
            return None;
        }
        let Ok(index) = usize::try_from(span.index) else { return None };
        self.spans.get(index).copied()
    }

    /// An owned copy.
    pub fn to_spans(&self) -> Spans {
        let spans = <[_]>::to_vec(self.spans);
        Spans { anchor: self.anchor, spans }
    }
}

/// The schema a [`Spans`] buffer is written under.
pub const SPANS_SCHEMA: SchemaHash =
    schema_of(&[Part::Str("Spans"), Part::U64(1), Part::Schema(SpansRoot::SCHEMA)]);

/// A [`Spans`] buffer read in place: with no `std` feature too.
pub fn read_spans(buffer: &[u8]) -> Result<SpansRef<'_>, FormatError> {
    let root = open_as::<SpansRoot>(buffer, SPANS_SCHEMA)?;
    let spans = field!(root, SpansRoot, spans).items().as_slice();
    Ok(SpansRef { anchor: root.anchor, spans })
}

impl Persist for Spans {
    const SCHEMA: SchemaHash = SPANS_SCHEMA;
    type Ref<'a> = SpansRef<'a>;

    fn write<P: WriterIn>(&self, out: &mut Writer<P>) -> u64 {
        // The column and root share alignment, so there is no intervening pad.
        // Check the entire backwards edge and reserve both before appending either.
        const { assert!(align_of::<RelSpan>() == align_of::<SpansRoot>()) };
        let Ok(start) = usize::try_from(out.next::<RelSpan>()) else {
            return u64::MAX;
        };
        let Some(at) = start.checked_add(size_of_val(self.as_slice())) else {
            return u64::MAX;
        };
        let Some(end) = at.checked_add(size_of::<SpansRoot>()) else {
            return u64::MAX;
        };
        if isize::try_from(end).is_err() {
            return u64::MAX;
        }
        // SPANS lies inside the root whose end just fit.
        let field = usize_to_u64(at + SpansRoot::SPANS);
        let Ok(spans) = Slice::<RelSpan>::between_as(field, usize_to_u64(start), self.spans.len())
        else {
            return u64::MAX;
        };
        let Some(additional) = end.checked_sub(out.bytes.len()) else {
            return u64::MAX;
        };
        out.bytes.reserve(additional);
        out.push_slice(self.as_slice());
        out.push(&SpansRoot { anchor: self.anchor, spans })
    }

    fn read(buffer: &[u8]) -> Result<SpansRef<'_>, FormatError> {
        read_spans(buffer)
    }
}

#[cfg(test)]
mod placed_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
#[track_caller]
pub(crate) fn must_ok<T, E: core::fmt::Debug>(result: Result<T, E>, msg: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{msg}: {error:?}"),
    }
}

#[cfg(test)]
#[track_caller]
pub(crate) fn must_err<T: core::fmt::Debug, E>(result: Result<T, E>, msg: &str) -> E {
    match result {
        Err(error) => error,
        Ok(value) => panic!("{msg}: unexpected success {value:?}"),
    }
}

#[cfg(test)]
#[track_caller]
pub(crate) fn must_some<T>(value: Option<T>, msg: &str) -> T {
    match value {
        Some(value) => value,
        None => panic!("{msg}"),
    }
}
