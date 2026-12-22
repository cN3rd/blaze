//! [`Put`] writes text to an owned [`String<A>`], a capability sink ([`TextSink`]),
//! or a fixed stack buffer ([`FixedString<N>`]).
//! [`Count`] measures the output so a buffer can be sized exactly before it is filled.

use blaze_own::cap::StringCompat;
use core::alloc::Allocator;

use blaze_own::{Alloc, Arena, DropWith, FixedString, LinearGuard, String, cap};

/// A sink of UTF-8 text. A writer never fails at the call: a sink that can run out
/// ([`FixedString`]) remembers that it did and says so when it is read.
pub trait Put {
    /// `text` at the end.
    fn put_str(&mut self, text: &str);

    /// One ASCII byte at the end.
    ///
    /// # Panics
    ///
    /// When `byte` is not ASCII (a bug at the caller: half a character is not text). For a
    /// literal byte the check folds away.
    #[inline]
    fn put_byte(&mut self, byte: u8) {
        assert!(byte.is_ascii(), "blaze_text::Put::put_byte: 0x{byte:02x} is not ASCII");
        self.put_str(char::from(byte).encode_utf8(&mut [0; 4]));
    }

    /// Room for `additional` more bytes, where the sink has a notion of room; a hint.
    #[inline]
    fn reserve(&mut self, additional: usize) {
        let _ = additional;
    }

    /// Active reflection frames. Forward this through sink adapters to bound recursive debug output.
    #[doc(hidden)]
    fn debug_depth(&self) -> usize {
        0
    }

    /// Accept a measured run without replaying it. Return false without side effects to request the text.
    #[doc(hidden)]
    fn put_count(&mut self, _count: Count, _newlines: usize, _ends_line: bool) -> bool {
        false
    }

    /// Whether debug forms written here take `{:#?}`'s multi-line layout: false for a plain
    /// sink, true inside [`crate::Writes::debug_pretty`] and a `{:#?}` bridge, and inside each
    /// field of a pretty form (where the sink also indents). As `Formatter::alternate` reaches
    /// every nested `Debug`, this reaches every nested [`crate::Writes::debug`].
    #[inline]
    fn pretty(&self) -> bool {
        false
    }
}

impl<P: Put + ?Sized> Put for &mut P {
    fn put_count(&mut self, count: Count, newlines: usize, ends_line: bool) -> bool {
        (**self).put_count(count, newlines, ends_line)
    }

    fn debug_depth(&self) -> usize {
        (**self).debug_depth()
    }

    #[inline]
    fn pretty(&self) -> bool {
        (**self).pretty()
    }

    #[inline]
    fn put_str(&mut self, text: &str) {
        (**self).put_str(text);
    }

    #[inline]
    fn put_byte(&mut self, byte: u8) {
        (**self).put_byte(byte);
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        (**self).reserve(additional);
    }
}

/// Grows in its allocator; an allocator that refuses panics with blaze-own's `AllocFailure`,
/// as `push_str` does (a `Count` first, then `try_reserve`, is the form that cannot).
impl<A: Allocator> Put for String<A> {
    #[inline]
    fn put_str(&mut self, text: &str) {
        self.push_str(text);
    }

    #[inline]
    fn put_byte(&mut self, byte: u8) {
        assert!(byte.is_ascii(), "blaze_text::Put::put_byte: 0x{byte:02x} is not ASCII");
        self.push(char::from(byte));
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        String::reserve(self, additional);
    }
}

/// Up to `N` bytes on the stack. A write that does not fit is refused whole, and every later
/// write too (the refusal is sticky until `clear`), so the text is never a silently cut one;
/// `FixedString::text` gives it, or the `Overflow` with the bytes all writes wanted.
impl<const N: usize> Put for FixedString<N> {
    #[inline]
    fn put_str(&mut self, text: &str) {
        // The refusal and the count are kept inside; `text()` reports them.
        if self.try_push_str(text).is_err() {
            debug_assert!(self.is_refused());
        }
    }
}

/// Counts what would be written: bytes (to size a buffer) and characters (to pad a column).
/// Both counts saturate independently at `usize::MAX`, beyond any allocatable string.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub bytes: usize,
    pub chars: usize,
}

impl Count {
    pub const fn new() -> Count {
        Count { bytes: 0, chars: 0 }
    }
}

impl Put for Count {
    fn put_count(&mut self, count: Count, _: usize, _: bool) -> bool {
        self.bytes = self.bytes.saturating_add(count.bytes);
        self.chars = self.chars.saturating_add(count.chars);
        true
    }

    #[inline]
    fn put_str(&mut self, text: &str) {
        self.bytes = self.bytes.saturating_add(text.len());
        self.chars = self.chars.saturating_add(text.chars().count());
    }

    #[inline]
    fn put_byte(&mut self, byte: u8) {
        assert!(byte.is_ascii(), "Put::put_byte requires ASCII");
        self.bytes = self.bytes.saturating_add(1);
        self.chars = self.chars.saturating_add(1);
    }
}

/// A string in `alloc` from one chain of writers, so a format site is one expression:
/// `text_in(alloc, |out| out.str("x = ").int(x))` (`alloc` the caller's frame or handed `Alloc`). It grows as it is written; for one
/// allocation at the exact size, [`text_exact_in`].
#[inline]
pub fn text_in<A: Allocator>(alloc: A, write: impl for<'o> FnOnce(&'o mut String<A>) -> &'o mut String<A>) -> String<A> {
    let mut out = String::new_in(alloc);
    write(&mut out);
    out
}

/// A string in `alloc` from one chain of writers, allocated once at its exact size: the chain
/// is run twice, first into a [`Count`], then into a string of that capacity. For a string
/// that is kept (a key, a record's text), where `text_in`'s growth would leave slack.
#[inline]
pub fn text_exact_in<A: Allocator>(alloc: A, write: impl for<'o> Fn(&'o mut dyn Put) -> &'o mut dyn Put) -> String<A> {
    let mut count = Count::new();
    write(&mut count);
    let mut out = String::with_capacity_in(count.bytes, alloc);
    write(&mut out);
    out
}

/// A writer can inspect the prefix it has written without replacing the arena's buffer.
pub struct TextSink<'s, 'a>(&'s mut cap::String, Alloc<'a>);

impl TextSink<'_, '_> {
    /// The complete UTF-8 prefix written so far.
    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Put for TextSink<'_, '_> {
    #[inline]
    fn put_str(&mut self, text: &str) {
        { let alloc = self.1; self.0.push_str(text) };
    }

    #[inline]
    fn reserve(&mut self, additional: usize) {
        { let alloc = self.1; self.0.reserve(additional) };
    }
}

/// A growable string from one chain of writers. Supply the same capability on later growth.
#[inline]
#[track_caller]
pub fn frame_text_in(
    write: impl for<'o, 's, 'a> FnOnce(&'o mut TextSink<'s, 'a>) -> &'o mut TextSink<'s, 'a>,
    alloc: Alloc<'_>,
) -> cap::String {
    write_cap(0, write, alloc)
}

#[inline]
#[track_caller]
fn write_cap(
    capacity: usize,
    write: impl for<'o, 's, 'a> FnOnce(&'o mut TextSink<'s, 'a>) -> &'o mut TextSink<'s, 'a>,
    alloc: Alloc<'_>,
) -> cap::String {
    let mut text = LinearGuard::new(cap::String::with_capacity(capacity), |s: cap::String| s.drop_with(alloc));
    write(&mut TextSink(&mut *text, alloc));
    LinearGuard::dismiss(text)
}

/// Finished text in the arena from one chain of writers, a `&'a str` living as long as the
/// arena borrow: `text_in_arena(&arena, |out| out.str(name).byte(b'-').int(n))`.
#[inline]
#[track_caller]
pub fn text_in_arena<'a>(
    arena: &Arena<'a>,
    write: impl for<'o, 's, 'b> FnOnce(&'o mut TextSink<'s, 'b>) -> &'o mut TextSink<'s, 'b>,
) -> &'a str {
    arena_text(arena, 0, write)
}

#[inline]
#[track_caller]
fn arena_text<'a>(
    arena: &Arena<'a>,
    capacity: usize,
    write: impl for<'o, 's, 'b> FnOnce(&'o mut TextSink<'s, 'b>) -> &'o mut TextSink<'s, 'b>,
) -> &'a str {
    let text = { let alloc = arena.alloc(); write_cap(capacity, write, alloc) };
    copy_into(arena.alloc(), &text)
}

/// `text` copied into the arena behind `alloc`, which keeps it until it is reset: the text was
/// written into a std string, which frees its buffer when it drops.
fn copy_into<'a>(alloc: Alloc<'a>, text: &str) -> &'a str {
    if text.is_empty() {
        return "";
    }
    let layout = core::alloc::Layout::for_value(text.as_bytes());
    let Ok(block) = alloc.allocate(layout) else { panic!("blaze-text: the arena refused {} bytes of text", text.len()) };
    let ptr = block.cast::<u8>().as_ptr();
    // SAFETY: the block is fresh, `text.len()` bytes long and disjoint from `text`; the bytes
    // copied are `text`'s UTF-8, and the arena keeps the block for 'a.
    unsafe {
        ptr.copy_from_nonoverlapping(text.as_ptr(), text.len());
        core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, text.len()))
    }
}

/// [`text_in_arena`] at the exact size. The chain runs first into a [`Count`], then
/// into a string of that capacity, so no slack is left in the arena.
#[inline]
#[track_caller]
pub fn text_exact_in_arena<'a>(arena: &Arena<'a>, write: impl for<'o> Fn(&'o mut dyn Put) -> &'o mut dyn Put) -> &'a str {
    let mut count = Count::new();
    write(&mut count);
    let text = arena_text(arena, count.bytes, |out| {
        write(&mut *out);
        out
    });
    debug_assert_eq!(text.len(), count.bytes, "the chain wrote what it counted");
    text
}
