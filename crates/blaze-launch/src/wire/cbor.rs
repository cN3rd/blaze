//! The part of CBOR's core deterministic encoding (RFC 8949 section 4.2.1) the patch
//! protocol uses: unsigned integers, byte strings, text, arrays, maps keyed by text, true,
//! false and null, each head in the shortest form that holds it and every length definite.
//!
//! Heads use RFC 8949 shortest form, so one home writes
//! every head of the encoding. The rest is here: the messages are a dozen fixed shapes,
//! written onto any [`Bytes`] sink without allocating a temporary vector in the
//! order of their keys' encodings, which the caller keeps (a struct is a map keyed by its
//! field names), and read by expecting exactly that order with [`WireError`]s that name the
//! field, which a generic CBOR decoder does not have. `tests/wire.rs`
//! holds every message to [`check_deterministic`].

use super::WireError;
use crate::sink::Bytes;

const UNSIGNED: u8 = 0;
const BYTES: u8 = 2;
const TEXT: u8 = 3;
const ARRAY: u8 = 4;
const MAP: u8 = 5;
const SIMPLE: u8 = 7;

const FALSE: u8 = 0xf4;
const TRUE: u8 = 0xf5;
const NULL: u8 = 0xf6;

/// Writes items onto the end of the caller's buffer.
pub struct Writer<'a, O: Bytes> {
    out: &'a mut O,
}

impl<'a, O: Bytes> Writer<'a, O> {
    pub fn new(out: &'a mut O) -> Writer<'a, O> {
        Writer { out }
    }

    /// Write the shortest head directly to an arbitrary byte sink.
    fn head(&mut self, major: u8, value: u64) {
        let prefix = major << 5;
        let bytes = value.to_be_bytes();
        match value {
            0..=23 => self.out.push(prefix | bytes[7]),
            24..=0xff => self.out.extend_from_slice(&[prefix | 24, bytes[7]]),
            0x100..=0xffff => {
                self.out.push(prefix | 25);
                self.out.extend_from_slice(&bytes[6..]);
            }
            0x1_0000..=0xffff_ffff => {
                self.out.push(prefix | 26);
                self.out.extend_from_slice(&bytes[4..]);
            }
            _ => {
                self.out.push(prefix | 27);
                self.out.extend_from_slice(&bytes);
            }
        }
    }

    pub fn uint(&mut self, value: u64) {
        self.head(UNSIGNED, value);
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        self.head(BYTES, crate::wide(bytes.len()));
        self.out.extend_from_slice(bytes);
    }

    pub fn text(&mut self, text: &str) {
        self.head(TEXT, crate::wide(text.len()));
        self.out.extend_from_slice(text.as_bytes());
    }

    pub fn array(&mut self, items: usize) {
        self.head(ARRAY, crate::wide(items));
    }

    pub fn map(&mut self, entries: usize) {
        self.head(MAP, crate::wide(entries));
    }

    pub fn bool(&mut self, value: bool) {
        self.out.push(if value { TRUE } else { FALSE });
    }

    pub fn null(&mut self) {
        self.out.push(NULL);
    }
}

/// Reads items from bytes, refusing any that is not in the deterministic encoding, with the
/// offset of the first offence.
#[derive(Clone)]
pub struct Reader<'a> {
    bytes: Option<&'a [u8]>,
    start: usize,
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes: Some(bytes), start: 0, at: 0 }
    }

    /// Direct decoders may receive an item without going through `split`.
    pub(super) fn frame(item: &'a [u8]) -> Result<Reader<'a>, WireError> {
        let len = crate::wide(item.len());
        if len > u64::from(super::LONGEST_FRAME) {
            return Err(WireError::Long { len });
        }
        Ok(Self::new(item))
    }

    /// Where the next item begins.
    pub fn at(&self) -> usize {
        self.at
    }

    /// A reader of `bytes[from..to]` whose offsets are those of `bytes`.
    /// Invalid bounds leave the reader unable to consume anything or finish successfully.
    pub fn within(bytes: &'a [u8], from: usize, to: usize) -> Reader<'a> {
        Reader { bytes: bytes.get(..to).filter(|_| from <= to), start: from, at: from }
    }

    fn input(&self) -> Result<&'a [u8], WireError> {
        self.bytes.ok_or(WireError::Range { at: self.at, what: "invalid reader range" })
    }

    /// `from` must be an earlier [`Reader::at`] of this reader. An invalid range
    /// yields an empty slice. Decoders that need to distinguish it use `checked_since`.
    pub fn since(&self, from: usize) -> &'a [u8] {
        self.checked_since(from).unwrap_or(&[])
    }

    pub(super) fn checked_since(&self, from: usize) -> Result<&'a [u8], WireError> {
        self.input()?
            .get(from..self.at)
            .filter(|_| from >= self.start)
            .ok_or(WireError::Range { at: from, what: "invalid reader range" })
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        let bytes = self.input()?;
        let short = WireError::Short { at: bytes.len() };
        let end = self.at.checked_add(len).ok_or(short)?;
        let taken = bytes.get(self.at..end).ok_or(short)?;
        self.at = end;
        Ok(taken)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let at = self.at;
        let Ok(bytes) = self.take(N)?.try_into() else { return Err(WireError::Short { at }) };
        Ok(bytes)
    }

    /// The next head: its major type and its value, which must be in its shortest form.
    fn head(&mut self) -> Result<(u8, u64), WireError> {
        let start = self.at;
        let first = u8::from_be_bytes(self.take_array()?);
        let (major, info) = (first >> 5, first & 0x1f);
        let (value, least) = match info {
            0..=23 => (u64::from(info), 0),
            24 => (u64::from(u8::from_be_bytes(self.take_array()?)), 24),
            25 => (u64::from(u16::from_be_bytes(self.take_array()?)), 0x100),
            26 => (u64::from(u32::from_be_bytes(self.take_array()?)), 0x1_0000),
            27 => (u64::from_be_bytes(self.take_array()?), 0x1_0000_0000),
            _ => return Err(WireError::Type { at: start, want: "a definite length" }),
        };
        if value < least {
            return Err(WireError::NotShortest { at: start });
        }
        Ok((major, value))
    }

    fn read_major(&mut self, major: u8, want: &'static str) -> Result<u64, WireError> {
        let start = self.at;
        match self.head()? {
            (found, value) if found == major => Ok(value),
            _ => Err(WireError::Type { at: start, want }),
        }
    }

    pub fn uint(&mut self) -> Result<u64, WireError> {
        self.read_major(UNSIGNED, "an unsigned integer")
    }

    /// An unsigned integer that fits a `u32`; `what` names the field for the refusal.
    pub fn uint32(&mut self, what: &'static str) -> Result<u32, WireError> {
        let start = self.at;
        let Ok(word) = u32::try_from(self.uint()?) else {
            return Err(WireError::Range { at: start, what });
        };
        Ok(word)
    }

    pub fn bytes(&mut self) -> Result<&'a [u8], WireError> {
        let start = self.at;
        let len = self.read_major(BYTES, "a byte string")?;
        let Ok(len) = usize::try_from(len) else { return Err(WireError::Short { at: start }) };
        self.take(len)
    }

    pub fn text(&mut self) -> Result<&'a str, WireError> {
        let start = self.at;
        let len = self.read_major(TEXT, "text")?;
        let Ok(len) = usize::try_from(len) else { return Err(WireError::Short { at: start }) };
        let Ok(text) = core::str::from_utf8(self.take(len)?) else {
            return Err(WireError::Utf8 { at: start });
        };
        Ok(text)
    }

    /// An array's head: how many items follow. More items than bytes are left is refused
    /// here, so no count is believed past what the frame can hold.
    pub fn array(&mut self) -> Result<usize, WireError> {
        let start = self.at;
        let items = self.read_major(ARRAY, "an array")?;
        self.item_count(start, items)
    }

    fn item_count(&self, start: usize, items: u64) -> Result<usize, WireError> {
        let Ok(count) = usize::try_from(items) else { return Err(WireError::Short { at: start }) };
        if count > self.input()?.len() - self.at {
            return Err(WireError::Short { at: start });
        }
        Ok(count)
    }

    fn map_items(&self, start: usize, pairs: u64) -> Result<usize, WireError> {
        let items = pairs.checked_mul(2).ok_or(WireError::Short { at: start })?;
        self.item_count(start, items)
    }

    pub(super) fn map_len(&mut self, want: &'static str) -> Result<u64, WireError> {
        let start = self.at;
        let pairs = self.read_major(MAP, want)?;
        self.map_items(start, pairs)?;
        Ok(pairs)
    }

    /// A map's head, which must say `entries`.
    pub fn map(&mut self, entries: usize, want: &'static str) -> Result<(), WireError> {
        let start = self.at;
        match self.map_len(want)? {
            said if said == crate::wide(entries) => Ok(()),
            _ => Err(WireError::Type { at: start, want }),
        }
    }

    /// A map's key, which must be `want`: the keys of a deterministic map come in one order,
    /// so the next key is known.
    pub fn key(&mut self, want: &'static str) -> Result<(), WireError> {
        let start = self.at;
        match self.text() {
            Ok(found) if found == want => Ok(()),
            Ok(_) | Err(WireError::Type { .. }) => Err(WireError::Key { at: start, want }),
            Err(other) => Err(other),
        }
    }

    pub fn bool(&mut self) -> Result<bool, WireError> {
        let start = self.at;
        match u8::from_be_bytes(self.take_array()?) {
            TRUE => Ok(true),
            FALSE => Ok(false),
            _ => Err(WireError::Type { at: start, want: "true or false" }),
        }
    }

    /// Takes a null when the next item is one.
    pub fn null(&mut self) -> bool {
        let is = self.bytes.and_then(|bytes| bytes.get(self.at)) == Some(&NULL);
        if is {
            self.at += 1;
        }
        is
    }

    /// Passes over one item, limited by both the caller's depth and the wire schema.
    pub fn skip(&mut self, depth: u32) -> Result<(), WireError> {
        let depth = depth.min(super::DEPTH);
        let start = self.at;
        if self.input()?.get(start).is_some_and(|it| matches!(*it, FALSE | TRUE | NULL)) {
            self.at += 1;
            return Ok(());
        }
        let (major, value) = self.head()?;
        let items = match major {
            UNSIGNED => return Ok(()),
            BYTES | TEXT => {
                let Ok(len) = usize::try_from(value) else {
                    return Err(WireError::Short { at: start });
                };
                return self.take(len).map(|_| ());
            }
            ARRAY => self.item_count(start, value)?,
            MAP => self.map_items(start, value)?,
            _ => return Err(WireError::Type { at: start, want: "an item of the schema" }),
        };
        if depth == 0 {
            return Err(WireError::Type { at: start, want: "an item nested less deeply" });
        }
        for _ in 0..items {
            self.skip(depth - 1)?;
        }
        Ok(())
    }

    /// Nothing may follow the item.
    pub fn end(&self) -> Result<(), WireError> {
        match self.at == self.input()?.len() {
            true => Ok(()),
            false => Err(WireError::Left { at: self.at }),
        }
    }
}

/// Validate the launch protocol's deterministic CBOR subset independently of any message schema.
#[cfg(test)]
pub(crate) fn check_deterministic(bytes: &[u8]) -> Result<(), WireError> {
    let mut reader = Reader::frame(bytes)?;
    reader.check_item(super::DEPTH)?;
    reader.end()
}

#[cfg(test)]
impl Reader<'_> {
    fn check_item(&mut self, depth: u32) -> Result<(), WireError> {
        let start = self.at;
        if self.input()?.get(start).is_some_and(|byte| matches!(*byte, FALSE | TRUE | NULL)) {
            self.at += 1;
            return Ok(());
        }
        let (major, value) = self.head()?;
        match major {
            UNSIGNED => Ok(()),
            BYTES | TEXT => {
                let Ok(len) = usize::try_from(value) else {
                    return Err(WireError::Short { at: start });
                };
                let bytes = self.take(len)?;
                if major == TEXT && core::str::from_utf8(bytes).is_err() {
                    return Err(WireError::Utf8 { at: start });
                }
                Ok(())
            }
            ARRAY => {
                let count = self.item_count(start, value)?;
                if depth == 0 {
                    return Err(WireError::Type { at: start, want: "an item nested less deeply" });
                }
                for _ in 0..count {
                    self.check_item(depth - 1)?;
                }
                Ok(())
            }
            MAP => {
                self.map_items(start, value)?;
                if depth == 0 {
                    return Err(WireError::Type { at: start, want: "an item nested less deeply" });
                }
                let mut previous: &[u8] = &[];
                for _ in 0..value {
                    let at = self.at;
                    self.text()?;
                    let encoded = self.checked_since(at)?;
                    if !previous.is_empty()
                        && (encoded.len() < previous.len()
                            || (encoded.len() == previous.len() && encoded <= previous))
                    {
                        return Err(WireError::Key {
                            at,
                            want: "a strictly increasing encoded map key",
                        });
                    }
                    previous = encoded;
                    self.check_item(depth - 1)?;
                }
                Ok(())
            }
            _ => Err(WireError::Type { at: start, want: "an item of the launch CBOR schema" }),
        }
    }
}

// The major type of a simple value is named for the reader of this file: true, false and
// null are written and read as their one byte.
const _: () = assert!(TRUE >> 5 == SIMPLE && FALSE >> 5 == SIMPLE && NULL >> 5 == SIMPLE);
