//! A SORTED set of distinct byte strings, front-coded in buckets of [`BUCKET`]: a bucket's
//! first string whole, each next one as the length of the prefix it shares with the one before
//! and the rest of its bytes. String `i` decodes from its bucket alone (at most 16 entries read,
//! no neighbour bucket touched); a lookup by text binary-searches the buckets' first strings
//! where they lie, then scans one bucket comparing only the bytes each entry adds. The form for
//! a table whose readers compare or order names: an interned set's index IS its rank, so two
//! names compare as two `u32`s once each is found ([`FrontView::find`]).
//!
//! # Layout
//!
//! Little-endian, unaligned, a pure function of the strings (rule 25):
//!
//! - kind (1 byte, [`KIND_FRONT`]: none of [`super::strs`]'s kinds, so a column of the other
//!   form is refused by its first byte), count `n` (`u32`), the longest string's length
//!   (`u32`), the buckets' bytes (`u32`): a 13-byte header;
//! - `ceil(n / 16)` bucket starts (`u32` each, from the buckets' first byte, strictly
//!   increasing, the first 0);
//! - the buckets: the first entry `len, bytes`; every next one `shared, rest_len, rest bytes`;
//!   every length an unsigned LEB128 of at most 5 bytes, minimal. A bucket ends where the next
//!   starts (the last at the buckets' end), with no byte between.
//!
//! `shared` is the longest common prefix with the string before (the writer writes exactly
//! that); [`FrontView::find`]'s scan is right because of it.
//!
//! # Size against the plain column
//!
//! A plain column ([`super::strs`], `Plain`) is each string's bytes and an offsets column; the
//! a plain text table is the bytes and 4 bytes a string. Front coding costs, a string,
//! the bytes it does not share, one or two length bytes (one each under 128), and a quarter
//! byte of bucket start; a bucket's first string is whole.
//!
//! - Paths, sorted (`core::iter::adapters::map::Map`, about 32 bytes, neighbours sharing up to
//!   the last `::`): about 4 bytes of rest and 2 of lengths an entry, a whole first string
//!   amortised over 16 (about 2 bytes), so about 8 bytes against 36 for `Texts`: near 22%.
//!   The test `a_path_corpus_front_codes_to_under_half_of_plain` holds it under 50% of plain.
//! - Bare identifiers, sorted (`into_iter`, `Map`, about 8 bytes, sharing 2 or 3 with their
//!   neighbour): about 5.5 bytes of rest and 2 of lengths, about 8 against 12: near 65%.
//!
//! # Where it loses
//!
//! - Unsorted strings, or strings that repeat: it cannot hold them (the writer refuses them by
//!   index); a dictionary ([`super::strs`]) or FSST does.
//! - Time, not bytes: `get` reads up to 16 entries' lengths and copies the pieces of the string
//!   from up to 16 places, where a plain column is two offset loads and a borrow; a string is
//!   never borrowed in place, always copied into the caller's buffer.
//! - A table of few strings: 13 header bytes and 4 a bucket, so one string of 3 bytes takes 22
//!   bytes where `Texts` takes 7.
//! - Strings that share nothing (hashes, random keys): the saving is only the 4-byte end down
//!   to 1 or 2 length bytes; FSST or a dictionary may do better where bytes repeat inside.

use alloc::vec::Vec;

use super::{EncError, Output, len32, patch32, read8, read32};

/// Strings a bucket: the most entries `get` reads.
pub const BUCKET: usize = 16;

/// The column's kind byte.
pub const KIND_FRONT: u8 = 3;

/// The header: kind, count, longest, buckets' bytes.
const HEADER: usize = 13;

/// The most bytes of one LEB128 length (a `u32`).
const VARINT: usize = 5;

/// Why a front-coded column was not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontError {
    /// String `index` is not greater than the one before it: equal (`duplicate`) or less.
    NotIncreasing { index: usize, duplicate: bool },
    /// Room, or a count past `u32`.
    Enc(EncError),
}

impl From<EncError> for FrontError {
    fn from(error: EncError) -> FrontError {
        FrontError::Enc(error)
    }
}

impl core::fmt::Display for FrontError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            FrontError::NotIncreasing { index, duplicate: true } => write!(
                f,
                "blaze_columns::enc::front: string {index} equals the one before: a front-coded column holds each string once"
            ),
            FrontError::NotIncreasing { index, duplicate: false } => write!(
                f,
                "blaze_columns::enc::front: string {index} sorts before the one before: a front-coded column is sorted by bytes"
            ),
            FrontError::Enc(error) => write!(f, "{error}"),
        }
    }
}

impl core::error::Error for FrontError {}

/// The longest common prefix of `a` and `b`.
fn lcp(a: &[u8], b: &[u8]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// `v` as minimal unsigned LEB128.
fn put_varint(out: &mut Vec<u8>, v: u32) -> Result<(), EncError> {
    let mut bytes = [0u8; 5];
    let n = leb128::write::unsigned(&mut &mut bytes[..], u64::from(v))
        .map_err(|_| EncError::Corrupt { what: "invalid encoded length", at: out.len() })?;
    let encoded = bytes.get(..n).ok_or(EncError::Corrupt { what: "invalid encoded length", at: out.len() })?;
    out.put(encoded)
}

/// The LEB128 length at `*at`, before `end`: minimal, at most 5 bytes, a `u32`; else the
/// corruption, at `base + ` its byte.
fn read_varint(data: &[u8], at: &mut usize, end: usize, base: usize) -> Result<u32, EncError> {
    let corrupt = |what, off: usize| EncError::Corrupt { what, at: base + off };
    let start = *at;
    // At most five bytes, none at or past `end`: a fifth byte that goes on, or holds bits past
    // 32, is past u32 at that byte.
    let window = data.get(start..end.min(start + VARINT)).unwrap_or(&[]);
    let past = || corrupt("a length past u32", start + VARINT - 1);
    let mut input = window;
    let wide = leb128::read::unsigned(&mut input).map_err(|error| match error {
        leb128::read::Error::IoError(_) if window.len() < VARINT =>
            corrupt("a length past its bucket's end", start + window.len()),
        leb128::read::Error::IoError(_) | leb128::read::Error::Overflow => past(),
    })?;
    let read = window.len() - input.len();
    if read != leb128::write::unsigned_len(wide) {
        return Err(corrupt("a length not in its fewest bytes", start + read - 1));
    }
    let Ok(v) = u32::try_from(wide) else { return Err(past()) };
    *at = start + read;
    Ok(v)
}

/// The LEB128 length at `*at` of a column [`FrontView::open`] checked.
#[inline(always)]
fn varint_at(data: &[u8], at: &mut usize) -> Result<usize, EncError> {
    read_varint(data, at, data.len(), 0).map(|value| value as usize)
}

/// Appends `strs`, sorted by bytes and each once, as a front-coded column; refuses the first
/// string out of order by its index. Two passes over `strs`, no scratch: the bucket starts are
/// reserved and patched as the buckets are written. The column's bytes.
pub fn encode_front(strs: &[&[u8]], out: &mut Vec<u8>) -> Result<usize, FrontError> {
    let n = strs.len();
    let count = len32(n, "a front-coded column")?;
    let mut longest = 0usize;
    for (i, (&before, &after)) in strs.iter().zip(strs.iter().skip(1)).enumerate() {
        match before.cmp(after) {
            core::cmp::Ordering::Less => {}
            core::cmp::Ordering::Equal => return Err(FrontError::NotIncreasing { index: i + 1, duplicate: true }),
            core::cmp::Ordering::Greater => return Err(FrontError::NotIncreasing { index: i + 1, duplicate: false }),
        }
    }
    for s in strs {
        let _ = len32(s.len(), "a front-coded string")?;
        longest = longest.max(s.len());
    }
    let buckets = super::groups(n, BUCKET);
    let start = out.len();
    out.put(&[KIND_FRONT])?;
    out.put(&count.to_le_bytes())?;
    out.put(&len32(longest, "a front-coded string")?.to_le_bytes())?;
    let data_len_at = out.len();
    out.put(&[0; 4])?;
    let starts_at = out.len();
    for _ in 0..buckets {
        out.put(&[0; 4])?;
    }
    let data_at = out.len();
    let mut previous: &[u8] = &[];
    for (i, &s) in strs.iter().enumerate() {
        // Each length was checked to fit a u32 above, and a shared prefix is no longer.
        if i % BUCKET == 0 {
            let at = len32(out.len() - data_at, "a front-coded column's buckets")?;
            patch32(out, starts_at + 4 * (i / BUCKET), at)?;
            put_varint(out, len32(s.len(), "a front-coded string")?)?;
            out.put(s)?;
        } else {
            let shared = lcp(previous, s);
            put_varint(out, len32(shared, "a shared prefix")?)?;
            put_varint(out, len32(s.len() - shared, "a front-coded string")?)?;
            out.put(s.get(shared..).ok_or(EncError::Corrupt { what: "invalid prefix", at: i })?)?;
        }
        previous = s;
    }
    let data_len = len32(out.len() - data_at, "a front-coded column's buckets")?;
    patch32(out, data_len_at, data_len)?;
    Ok(out.len() - start)
}

/// One entry of a bucket, read: its shared prefix, and where and how long its rest is.
#[derive(Clone, Copy)]
struct Entry {
    shared: usize,
    rest_at: usize,
    rest_len: usize,
}

impl Entry {
    const EMPTY: Entry = Entry { shared: 0, rest_at: 0, rest_len: 0 };

    fn len(self) -> usize {
        self.shared + self.rest_len
    }
}

/// A front-coded column, checked whole once by [`FrontView::open`]: every bucket's lengths
/// read, every rest inside its bucket, every shared prefix no longer than the string before,
/// the longest string as the header says. Reads through it check nothing again and index only
/// inside what `open` checked. The ORDER of the strings is not checked: it is the writer's,
/// held by the record's digest (the module doc of [`super`]); a column out of order still reads
/// without a panic, and `find` on it answers wrong.
#[derive(Clone, Copy, Debug)]
pub struct FrontView<'a> {
    count: usize,
    longest: usize,
    starts: &'a [u8],
    data: &'a [u8],
}

impl<'a> FrontView<'a> {
    /// The front-coded column that is all of `bytes`.
    pub fn open(bytes: &'a [u8]) -> Result<FrontView<'a>, EncError> {
        let corrupt = |what, at: usize| EncError::Corrupt { what, at };
        if read8(bytes, 0, "a front-coded column's kind")? != KIND_FRONT {
            return Err(corrupt("not a front-coded column", 0));
        }
        let count = (read32(bytes, 1, "a front-coded column's count")?) as usize;
        let longest = (read32(bytes, 5, "a front-coded column's longest string")?) as usize;
        let data_len = (read32(bytes, 9, "a front-coded column's buckets' size")?) as usize;
        let buckets = super::groups(count, BUCKET);
        let data_at = HEADER + 4 * buckets;
        let size = data_at.checked_add(data_len)
            .ok_or(corrupt("a front-coded column's size exceeds the address space", 9))?;
        if bytes.len() < size {
            return Err(corrupt("a front-coded column shorter than its header says", bytes.len()));
        }
        if bytes.len() > size {
            return Err(corrupt("bytes after the column", size));
        }
        let offsets = bytes.get(HEADER..data_at).ok_or(corrupt("truncated offsets", HEADER))?;
        let starts = offsets;
        let data = bytes.get(data_at..).ok_or(corrupt("missing buckets", data_at))?;
        let view = FrontView { count, longest, starts, data };
        if count == 0 && data_len != 0 {
            return Err(corrupt("buckets in a column of no string", 9));
        }
        let mut before = 0usize;
        for b in 0..buckets {
            let at = view.start(b)?;
            if (b == 0 && at != 0) || (b > 0 && at <= before) || at >= data_len {
                return Err(corrupt("a bucket's start past the end or not past the one before", HEADER + 4 * b));
            }
            before = at;
        }
        let mut seen_longest = 0usize;
        for b in 0..buckets {
            let mut at = view.start(b)?;
            let end = if b + 1 < buckets { view.start(b + 1)? } else { data_len };
            let mut previous = 0usize;
            for k in 0..view.bucket_len(b) {
                let shared = if k == 0 { 0 } else { (read_varint(view.data, &mut at, end, data_at)?) as usize };
                if shared > previous {
                    return Err(corrupt("a shared prefix longer than the string before", data_at + at));
                }
                let rest_len = (read_varint(view.data, &mut at, end, data_at)?) as usize;
                if rest_len > end - at {
                    return Err(corrupt("a string's bytes past its bucket's end", data_at + at));
                }
                at += rest_len;
                previous = shared + rest_len;
                seen_longest = seen_longest.max(previous);
            }
            if at != end {
                return Err(corrupt("bytes between a bucket's last string and the next bucket", data_at + at));
            }
        }
        if seen_longest != longest {
            return Err(corrupt("a longest string other than the header's", 5));
        }
        Ok(view)
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// The longest string's length: a buffer this long holds any string ([`FrontView::walk`]).
    pub fn longest(&self) -> usize {
        self.longest
    }

    fn bucket_len(&self, b: usize) -> usize {
        (self.count - b * BUCKET).min(BUCKET)
    }

    #[inline(always)]
    fn start(&self, b: usize) -> Result<usize, EncError> {
        // The checked directory holds exactly four bytes per bucket.
        let bytes: &[u8; 4] = self.starts.get(b * 4..b * 4 + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(EncError::Corrupt { what: "missing bucket offset", at: HEADER })?;
        Ok(u32::from_le_bytes(*bytes) as usize)
    }

    /// Bucket `b`'s first string, where it lies.
    fn head(&self, b: usize) -> Result<&'a [u8], EncError> {
        let mut at = self.start(b)?;
        let len = varint_at(self.data, &mut at)?;
        self.data.get(at..at + len).ok_or(EncError::Corrupt { what: "truncated bucket head", at })
    }

    /// String `i` (below `len`), copied into `buf`: refused by [`EncError::Buffer`] when `buf`
    /// is shorter than it, nothing cut. Reads one bucket, writing the pieces from the last
    /// entry back, so no string before it in the bucket is built (one longer than `buf` may
    /// be there).
    #[inline(always)]
    pub fn get<'b>(&self, i: usize, buf: &'b mut [u8]) -> Result<&'b [u8], EncError> {
        if i >= self.count {
            return Err(EncError::Corrupt { what: "a string past the front-coded column's count", at: 1 });
        }
        let (b, k) = (i / BUCKET, i % BUCKET);
        let mut entries = [Entry::EMPTY; BUCKET];
        let mut at = self.start(b)?;
        for (j, entry) in entries.iter_mut().enumerate().take(k + 1) {
            let shared = if j == 0 { 0 } else { varint_at(self.data, &mut at)? };
            let rest_len = varint_at(self.data, &mut at)?;
            *entry = Entry { shared, rest_at: at, rest_len };
            at += rest_len;
        }
        let need = entries.get(k).ok_or(EncError::Corrupt { what: "missing bucket entry", at })?.len();
        if buf.len() < need {
            return Err(EncError::Buffer { index: i, need, have: buf.len() });
        }
        // Bytes `lo..end` of string `j` are the first `end - lo` of its rest when `lo` is its
        // shared prefix; `end` never passes string `j`'s length, as `open` checked every shared
        // prefix against the string before.
        let mut end = need;
        for entry in entries.iter().take(k + 1).rev() {
            if entry.shared < end {
                let len = end - entry.shared;
                let rest = self.data.get(entry.rest_at..entry.rest_at + len)
                    .ok_or(EncError::Corrupt { what: "truncated string suffix", at: entry.rest_at })?;
                let have = buf.len();
                buf.get_mut(entry.shared..end).ok_or(EncError::Buffer { index: i, need, have })?
                    .copy_from_slice(rest);
                end = entry.shared;
            }
            if end == 0 {
                break;
            }
        }
        buf.get(..need).ok_or(EncError::Buffer { index: i, need, have: buf.len() })
    }

    /// The index of `key`, or where it would go: a binary search of the buckets' first strings
    /// compared where they lie, then one bucket scanned keeping only how much of `key` the
    /// string so far matches (each entry's shared prefix says the rest, comparing only the
    /// bytes it adds). Nothing is decoded or copied.
    /// The inner result follows slice binary search. A decoding error is independent of a miss.
    pub fn find(&self, key: &[u8]) -> Result<Result<usize, usize>, EncError> {
        let (mut low, mut high) = (0usize, self.starts.len() / 4);
        while low < high {
            let mid = low + (high - low) / 2;
            if self.head(mid)? <= key {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        if low == 0 {
            return Ok(Err(0));
        }
        let b = low - 1;
        let head = self.head(b)?;
        if head == key {
            return Ok(Ok(b * BUCKET));
        }
        // The string before is less than `key` and matches its first `matched` bytes.
        let mut matched = lcp(head, key);
        let mut at = self.start(b)?;
        let head_len = varint_at(self.data, &mut at)?;
        at += head_len;
        let n = self.bucket_len(b);
        for k in 1..n {
            let i = b * BUCKET + k;
            let shared = varint_at(self.data, &mut at)?;
            let rest_len = varint_at(self.data, &mut at)?;
            let rest = self.data.get(at..at + rest_len).ok_or(EncError::Corrupt { what: "truncated suffix", at })?;
            at += rest_len;
            match shared.cmp(&matched) {
                // It equals the string before past where that one and `key` part: still less.
                core::cmp::Ordering::Greater => {}
                // It parts from the string before, upward, where that one still matched `key`.
                core::cmp::Ordering::Less => return Ok(Err(i)),
                core::cmp::Ordering::Equal => {
                    let tail = key.get(matched..).ok_or(EncError::Corrupt { what: "prefix past search key", at })?;
                    let l = lcp(rest, tail);
                    if l == rest.len() && l == tail.len() {
                        return Ok(Ok(i));
                    }
                    if l == tail.len() {
                        return Ok(Err(i));
                    }
                    if rest.get(l) < tail.get(l) {
                        matched += l;
                    } else {
                        return Ok(Err(i));
                    }
                }
            }
        }
        Ok(Err(b * BUCKET + n))
    }

    /// Every string in order, each written over the last in `buf` (at least
    /// [`FrontView::longest`] long): only the bytes an entry adds are copied.
    pub fn walk<'b>(&self, buf: &'b mut [u8]) -> Result<Walk<'a, 'b>, EncError> {
        if buf.len() < self.longest {
            return Err(EncError::Buffer { index: 0, need: self.longest, have: buf.len() });
        }
        Ok(Walk { view: *self, buf, next: 0, at: 0 })
    }
}

/// The strings of a [`FrontView`] in order, through one buffer ([`FrontView::walk`]).
#[derive(Debug)]
pub struct Walk<'a, 'b> {
    view: FrontView<'a>,
    buf: &'b mut [u8],
    next: usize,
    /// Where the next entry starts in the buckets: they are end to end.
    at: usize,
}

impl Walk<'_, '_> {
    /// The next string, borrowed from the buffer until the next call; `None` after the last.
    pub fn next_text(&mut self) -> Option<&[u8]> {
        if self.next >= self.view.count {
            return None;
        }
        let data = self.view.data;
        let shared = if self.next % BUCKET == 0 {
            0
        } else {
            let Ok(len) = varint_at(data, &mut self.at) else { return None };
            len
        };
        let Ok(rest_len) = varint_at(data, &mut self.at) else { return None };
        // `shared + rest_len` is a string's length, never past `longest`, which `buf` holds.
        let end = shared.checked_add(rest_len)?;
        let rest = data.get(self.at..self.at.checked_add(rest_len)?)?;
        self.buf.get_mut(shared..end)?.copy_from_slice(rest);
        self.at += rest_len;
        self.next += 1;
        self.buf.get(..end)
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_reject_unordered_strings() {
        let mut bytes = Vec::new();
        let strings: [&[u8]; 3] = [b"alpha", b"alphabet", b"beta"];
        encode_front(&strings, &mut bytes).unwrap();
        let view = FrontView::open(&bytes).unwrap();
        let mut buf = [0; 32];
        for (i, string) in strings.iter().enumerate() {
            assert_eq!(view.get(i, &mut buf).unwrap(), *string);
        }
        assert!(FrontView::open(&bytes[..bytes.len() - 1]).is_err());
        let original = bytes.len();
        assert_eq!(encode_front(&[b"b", b"a"], &mut bytes), Err(FrontError::NotIncreasing { index: 1, duplicate: false }));
        assert_eq!(bytes.len(), original);
    }
}
