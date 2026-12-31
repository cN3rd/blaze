//! A checkout's `.git/objects` parsed from bytes supplied by the build-script `git` emulator.
//!
//! Formats, from git's documentation (`gitformat-pack`, `gitrepository-layout`):
//! - a loose object `objects/ab/cdef..` is the zlib of `<kind> <decimal size>\0<body>`;
//! - a pack index, version 2: `\377tOc`, the version (2), a fan-out of 256 big-endian counts
//!   (entry `b` counts the ids whose first byte is at most `b`), the sorted 20-byte ids, a CRC-32
//!   per id, a 4-byte offset per id (the high bit set: an index into the next table), the 8-byte
//!   offsets, then the pack's and the index's SHA-1s;
//! - a pack entry: a header of type (bits 4-6 of the first byte) and inflated size (a
//!   little-endian varint, 4 bits then 7 per byte), then for an `OFS_DELTA` (6) the distance back
//!   to its base (git's offset encoding, [`crate::git_store::pack`]), for a `REF_DELTA` (7) the base's id,
//!   then the zlib of the body or the delta.
//!
//! Every length is checked before it is used; a malformed file is a [`StoreWhy`] with the
//! offset, which the caller pairs with the file it read.

use std::io::Read as _;
use std::vec::Vec;

use crate::git_store::{
    oid::{Kind, Oid},
    pack::{self, InflateFailure, PackWhy},
};

/// Why an object-store file was refused, at which byte.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum StoreWhy {
    /// The pack index is shorter than its header, fan-out and tables say.
    IdxShort,
    IdxMagic,
    IdxVersion {
        version: u32,
    },
    /// A fan-out count smaller than the one before it.
    IdxFanout {
        byte: u8,
    },
    IdxOver {
        count: u32,
        most: u32,
    },
    /// An offset naming an 8-byte entry past the table, or past the pack's end.
    IdxOffset {
        entry: u32,
    },
    /// A pack entry: its header, type, inflate, size or delta.
    Entry(PackWhy),
    /// A loose object's `<kind> <size>\0` header is not what git writes.
    LooseHeader,
    Loose(InflateFailure),
    /// The bytes do not hash to the id they were found under.
    Id {
        want: Oid,
    },
}

/// A version 1 or version 2 pack index, borrowed.
#[derive(Clone, Copy)]
pub(crate) struct Idx<'i> {
    bytes: &'i [u8],
    count: u32,
    large: usize,
    version: u8,
}

const FANOUT: usize = 8;
const IDS: usize = FANOUT + 256 * 4;
const V1_IDS: usize = 256 * 4;

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl<'i> Idx<'i> {
    /// `bytes` read as a version 1 or version 2 pack index of at most `most` objects.
    pub(crate) fn parse(bytes: &'i [u8], most: u32) -> Result<Idx<'i>, (u64, StoreWhy)> {
        if bytes.len() >= 8 && bytes.get(..4) == Some(&[0xff, b't', b'O', b'c']) {
            if bytes.len() < IDS + 40 {
                return Err((0, StoreWhy::IdxShort));
            }
            let version = be32(bytes, 4);
            if version != 2 {
                return Err((4, StoreWhy::IdxVersion { version }));
            }
            let mut last = 0;
            for byte in 0..=u8::MAX {
                let at = FANOUT + usize::from(byte) * 4;
                let count = be32(bytes, at);
                if count < last {
                    return Err(((at as u64), StoreWhy::IdxFanout { byte }));
                }
                last = count;
            }
            if last > most {
                return Err((((IDS - 4) as u64), StoreWhy::IdxOver { count: last, most }));
            }
            // Each row requires a 20-byte id, 4-byte CRC and 4-byte offset.
            let rows = (last as usize).checked_mul(28).ok_or((0, StoreWhy::IdxShort))?;
            let extra =
                (bytes.len() - IDS - 40).checked_sub(rows).ok_or((0, StoreWhy::IdxShort))?;
            if extra % 8 != 0 {
                return Err((0, StoreWhy::IdxShort));
            }
            return Ok(Idx { bytes, count: last, large: extra / 8, version: 2 });
        }
        // Version 1 pack index: no 8-byte signature, starts directly with the 256-entry fanout,
        // followed by `count` 24-byte (u32 offset, 20-byte SHA-1) entries and 40-byte trailer.
        if bytes.len() < V1_IDS + 40 {
            return Err((0, StoreWhy::IdxShort));
        }
        let mut last = 0;
        for byte in 0..=u8::MAX {
            let count = be32(bytes, usize::from(byte) * 4);
            if count < last {
                return Err((u64::from(byte) * 4, StoreWhy::IdxFanout { byte }));
            }
            last = count;
        }
        if last > most {
            return Err((((V1_IDS - 4) as u64), StoreWhy::IdxOver { count: last, most }));
        }
        let expected = (V1_IDS as u64) + u64::from(last) * 24 + 40;
        if (bytes.len() as u64) != expected {
            return Err((0, StoreWhy::IdxMagic));
        }
        Ok(Idx { bytes, count: last, large: 0, version: 1 })
    }

    pub(crate) fn len(&self) -> u32 {
        self.count
    }

    /// Verifies the trailing 20-byte SHA-1 checksum over all preceding bytes of this index.
    pub(crate) fn verify_checksum(&self) -> Result<(), (u64, StoreWhy)> {
        let Some(body_len) = self.bytes.len().checked_sub(20) else {
            return Err((0, StoreWhy::IdxShort));
        };
        let (Some(body), Some(trailer)) = (self.bytes.get(..body_len), self.bytes.get(body_len..))
        else {
            return Err((0, StoreWhy::IdxShort));
        };
        let Ok(want) = <[u8; 20]>::try_from(trailer) else {
            return Err((0, StoreWhy::IdxShort));
        };
        if <[u8; 20]>::from(<sha1::Sha1 as sha1::Digest>::digest(body)) != want {
            return Err(((body_len as u64), StoreWhy::Id { want: Oid(want) }));
        }
        Ok(())
    }

    /// Verifies that every OID lies in the fanout bucket matching its first byte and that the OID
    /// table is strictly ascending (no unsorted or duplicate entries), guaranteeing binary search
    /// in [`Idx::search`] is sound.
    pub(crate) fn verify_ordering(&self) -> Result<(), (u64, StoreWhy)> {
        let fanout = if self.version == 1 { 0 } else { FANOUT };
        for byte in 0..256usize {
            let low = if byte == 0 { 0 } else { be32(self.bytes, fanout + (byte - 1) * 4) };
            let high = be32(self.bytes, fanout + byte * 4);
            let expected = u8::try_from(byte).unwrap_or(u8::MAX);
            let mut prev: Option<&[u8]> = None;
            for at in low..high {
                let id = self.id(at);
                if id.first() != Some(&expected) {
                    let off = (fanout + byte * 4) as u64;
                    return Err((off, StoreWhy::IdxFanout { byte: expected }));
                }
                if prev.is_some_and(|last| id <= last) {
                    let off = (fanout + byte * 4) as u64;
                    return Err((off, StoreWhy::IdxFanout { byte: expected }));
                }
                prev = Some(id);
            }
        }
        Ok(())
    }

    /// The `at`-th id in sorted order, or an empty slice outside the table.
    pub(crate) fn id(&self, at: u32) -> &'i [u8] {
        if at >= self.count {
            return &[];
        }
        if self.version == 1 {
            let start = V1_IDS + (at as usize) * 24 + 4;
            return self.bytes.get(start..start + 20).unwrap_or(&[]);
        }
        let start = IDS + (at as usize) * 20;
        &self.bytes[start..start + 20]
    }

    /// Where `oid` sits among the sorted ids: `Ok` found, `Err` where it would go.
    pub(crate) fn search(&self, oid: &Oid) -> Result<u32, u32> {
        let fanout = if self.version == 1 { 0 } else { FANOUT };
        let first = usize::from(oid.0[0]);
        let mut low = if first == 0 { 0 } else { be32(self.bytes, fanout + (first - 1) * 4) };
        let mut high = be32(self.bytes, fanout + first * 4);
        while low < high {
            let mid = low + (high - low) / 2;
            match self.id(mid).cmp(&oid.0[..]) {
                core::cmp::Ordering::Less => low = mid + 1,
                core::cmp::Ordering::Greater => high = mid,
                core::cmp::Ordering::Equal => return Ok(mid),
            }
        }
        Err(low)
    }

    /// The pack offset of the `at`-th id, checked to lie before `pack_end` (the trailer's start).
    pub(crate) fn offset(&self, at: u32, pack_end: u64) -> Result<u64, (u64, StoreWhy)> {
        if at >= self.count {
            return Err((0, StoreWhy::IdxOffset { entry: at }));
        }
        if self.version == 1 {
            let off_at = V1_IDS + (at as usize) * 24;
            let offset = u64::from(be32(self.bytes, off_at));
            if offset < 12 || offset >= pack_end {
                return Err(((off_at as u64), StoreWhy::IdxOffset { entry: at }));
            }
            return Ok(offset);
        }
        let small_at = IDS + (self.count as usize) * 24 + (at as usize) * 4;
        let small = be32(self.bytes, small_at);
        let offset = if small & 0x8000_0000 == 0 {
            u64::from(small)
        } else {
            let entry = (small & 0x7fff_ffff) as usize;
            if entry >= self.large {
                return Err(((small_at as u64), StoreWhy::IdxOffset { entry: at }));
            }
            let big_at = IDS + (self.count as usize) * 28 + entry * 8;
            let bytes = self
                .bytes
                .get(big_at..)
                .and_then(|rest| rest.first_chunk::<8>())
                .ok_or(((big_at as u64), StoreWhy::IdxShort))?;
            u64::from_be_bytes(*bytes)
        };
        if offset < 12 || offset >= pack_end {
            return Err(((small_at as u64), StoreWhy::IdxOffset { entry: at }));
        }
        Ok(offset)
    }

    /// The most leading hex digits `oid` shares with any other id here.
    pub(crate) fn shared_hex(&self, oid: &Oid) -> usize {
        let at = match self.search(oid) {
            Ok(at) => [at.checked_sub(1), at.checked_add(1).filter(|next| *next < self.count)],
            Err(at) => [at.checked_sub(1), Some(at).filter(|next| *next < self.count)],
        };
        at.into_iter().flatten().map(|other| shared_hex(self.id(other), &oid.0)).max().unwrap_or(0)
    }
}

/// The leading hex digits two ids share.
pub(crate) fn shared_hex(a: &[u8], b: &[u8]) -> usize {
    for (at, (x, y)) in a.iter().zip(b).enumerate() {
        if x != y {
            return at * 2 + usize::from(x >> 4 == y >> 4);
        }
    }
    a.len().min(b.len()) * 2
}

/// A pack entry's base, when it is a delta.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Base {
    Whole(Kind),
    /// The base starts this many bytes before the entry.
    Ofs {
        back: u64,
    },
    Ref {
        base: Oid,
    },
}

/// A pack entry's header: its base and its inflated size, and where its zlib starts.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct EntryHead {
    pub base: Base,
    pub size: u64,
    pub data: usize,
}

/// The header of the entry at the start of `window` (the pack from the entry's offset on).
pub(crate) fn entry_head(window: &[u8]) -> Result<EntryHead, StoreWhy> {
    let mut pos = 0;
    let (number, size) =
        pack::entry_header(window, &mut pos).ok_or(StoreWhy::Entry(PackWhy::Header))?;
    let base = match number {
        6 => Base::Ofs {
            back: pack::ofs_back(window, &mut pos).ok_or(StoreWhy::Entry(PackWhy::Header))?,
        },
        7 => {
            let id = window
                .get(pos..)
                .and_then(|rest| rest.first_chunk::<20>())
                .ok_or(StoreWhy::Entry(PackWhy::Header))?;
            pos += 20;
            Base::Ref { base: Oid(*id) }
        }
        number => {
            Base::Whole(Kind::of_pack(number).ok_or(StoreWhy::Entry(PackWhy::Type { number }))?)
        }
    };
    Ok(EntryHead { base, size, data: pos })
}

/// The entry's body (or delta) inflated into `out`, refused past `most` bytes.
pub(crate) fn inflate_entry(
    window: &[u8],
    head: &EntryHead,
    most: u64,
    out: &mut Vec<u8>,
) -> Result<(), StoreWhy> {
    let input = entry_input(window, head, most)?;
    out.clear();
    let size = pack::inflated_len(input, head.size).map_err(StoreWhy::Entry)?;
    out.try_reserve(size).map_err(|e| StoreWhy::Entry(PackWhy::Alloc(e)))?;
    out.resize(size, 0);
    let result = pack::inflate_into(input, out.as_mut_slice())
        .map_err(StoreWhy::Entry)
        .and_then(|used| check_consumed(input, used));
    if result.is_err() {
        out.clear();
    }
    result
}

fn entry_input<'a>(window: &'a [u8], head: &EntryHead, most: u64) -> Result<&'a [u8], StoreWhy> {
    if head.size > most {
        return Err(StoreWhy::Entry(PackWhy::ObjectOver { size: head.size, most }));
    }
    window.get(head.data..).ok_or(StoreWhy::Entry(PackWhy::Header))
}

fn check_consumed(input: &[u8], used: usize) -> Result<(), StoreWhy> {
    if used != input.len() {
        return Err(StoreWhy::Entry(PackWhy::Size {
            declared: (input.len() as u64),
            got: (used as u64),
        }));
    }
    Ok(())
}

/// `delta` applied to `base` into `out`, the result refused past `most` bytes.
pub(crate) fn apply_delta(
    base: &[u8],
    delta: &[u8],
    most: u64,
    out: &mut Vec<u8>,
) -> Result<(), StoreWhy> {
    out.clear();
    let result = pack::apply(base, delta, most, |chunk| {
        out.try_reserve(chunk.len())?;
        out.extend_from_slice(chunk);
        Ok(())
    });
    if result.is_err() {
        out.clear();
    }
    result.map_err(StoreWhy::Entry)
}

/// A loose object's file inflated into `out` (header and body), refused past `most` bytes:
/// returns its kind and where its body starts. The bytes are checked to hash to `want`.
pub(crate) fn loose(
    file: &[u8],
    want: &Oid,
    most: u64,
    out: &mut Vec<u8>,
) -> Result<(Kind, usize), (u64, StoreWhy)> {
    out.clear();
    let most_out =
        most.saturating_add(32).min((file.len() as u64).saturating_mul(1032).saturating_add(4096));
    let mut zlib = flate2::bufread::ZlibDecoder::new(file);
    let mut inflated = std::vec::Vec::new();
    zlib.by_ref()
        .take(most_out.saturating_add(1))
        .read_to_end(&mut inflated)
        .map_err(|error| (0, StoreWhy::Loose(pack::inflate_io_failure(&error))))?;
    if (inflated.len() as u64) > most_out {
        return Err((
            (file.len() as u64),
            StoreWhy::Loose(InflateFailure::OutputOver { most: most_out }),
        ));
    }
    out.try_reserve(inflated.len())
        .map_err(|failure| (0, StoreWhy::Entry(PackWhy::Alloc(failure))))?;
    out.extend_from_slice(&inflated);
    let file_len = file.len() as u64;
    let stream_len = file.len().saturating_sub(zlib.into_inner().len()) as u64;
    if stream_len != file_len {
        out.clear();
        return Err((
            stream_len,
            StoreWhy::Entry(PackWhy::Size { declared: file_len, got: stream_len }),
        ));
    }
    const BAD_HEADER: (u64, StoreWhy) = (0, StoreWhy::LooseHeader);
    let nul = out.iter().take(32).position(|b| *b == 0).ok_or(BAD_HEADER)?;
    let header = core::str::from_utf8(&out[..nul])
        .map_err(|e| ((e.valid_up_to() as u64), StoreWhy::LooseHeader))?;
    let (name, size) = header.split_once(' ').ok_or(BAD_HEADER)?;
    let kind = [Kind::Commit, Kind::Tree, Kind::Blob, Kind::Tag]
        .into_iter()
        .find(|kind| kind.name() == name)
        .ok_or(BAD_HEADER)?;
    if size.is_empty() || (size.len() > 1 && size.starts_with('0')) {
        return Err(BAD_HEADER);
    }
    let size = size.bytes().enumerate().try_fold(0u64, |n, (at, digit)| {
        let invalid = (((name.len() + 1 + at) as u64), StoreWhy::LooseHeader);
        if !digit.is_ascii_digit() {
            return Err(invalid);
        }
        n.checked_mul(10).and_then(|n| n.checked_add(u64::from(digit - b'0'))).ok_or(invalid)
    })?;
    if size > most {
        return Err((0, StoreWhy::Entry(PackWhy::ObjectOver { size, most })));
    }
    let got = (out.len() - nul - 1) as u64;
    if size != got {
        return Err((0, StoreWhy::Entry(PackWhy::Size { declared: size, got })));
    }
    if <[u8; 20]>::from(<sha1::Sha1 as sha1::Digest>::digest(out)) != want.0 {
        return Err((0, StoreWhy::Id { want: *want }));
    }
    Ok((kind, nul + 1))
}

/// A commit's fields that `log` and `describe` read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Commit<'c> {
    pub tree: Oid,
    _body: core::marker::PhantomData<&'c [u8]>,
    /// Author timestamp in seconds since the epoch, and zone as git writes it (`+0130` is 130).
    pub authored: i64,
    pub author_zone: i32,
    /// Committer timestamp in seconds since the epoch, and zone as git writes it (`+0130` is 130).
    pub committed: i64,
    pub zone: i32,
}

/// Why a commit object was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommitWhy {
    /// A header line before `committer` is not `tree`, `parent` or `author` as git writes it.
    Header,
    /// An `author` line whose date is not `<seconds> <+|-HHMM>`.
    Author,
    /// No `committer` line, or one whose date is not `<seconds> <+|-HHMM>`.
    Committer,
}

/// Parses `<prefix><name> <email> <seconds> <+|-HHMM>` and returns `(seconds, zone)`.
fn parse_identity_date(line: &[u8], prefix: &[u8]) -> Option<(i64, i32)> {
    let line = line.strip_prefix(prefix)?;
    let close = line.iter().rposition(|b| *b == b'>')?;
    let date = core::str::from_utf8(&line[close + 1..]).ok()?;
    let (seconds, zone) = date.trim_start_matches(' ').split_once(' ')?;
    if seconds.is_empty() || seconds.len() > 18 || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let zone_bytes = zone.as_bytes();
    if zone_bytes.len() != 5
        || !matches!(zone_bytes[0], b'+' | b'-')
        || !zone_bytes[1..].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let magnitude: i32 = zone[1..].parse().ok()?;
    let timestamp: i64 = seconds.parse().ok()?;
    let signed_zone = if zone_bytes[0] == b'-' { -magnitude } else { magnitude };
    Some((timestamp, signed_zone))
}

impl<'c> Commit<'c> {
    /// A commit object's body read (git's header order: `tree`, `parent`*, `author`,
    /// `committer`; whatever follows is not read).
    pub(crate) fn parse(body: &'c [u8]) -> Result<Commit<'c>, (u64, CommitWhy)> {
        let line_at = |at: usize| -> Option<(&'c [u8], usize)> {
            let rest = body.get(at..)?;
            let end = rest.iter().position(|b| *b == b'\n')?;
            Some((&rest[..end], at + end + 1))
        };
        let header = |at: usize| ((at as u64), CommitWhy::Header);
        let (line, mut at) = line_at(0).ok_or(header(0))?;
        let tree = line.strip_prefix(b"tree ").and_then(Oid::parse_hex).ok_or(header(0))?;
        loop {
            let (line, next) = line_at(at).ok_or(header(at))?;
            if !line.starts_with(b"parent ") {
                break;
            }
            Oid::parse_hex(&line[7..]).ok_or(header(at))?;
            at = next;
        }
        let (line, next) = line_at(at).ok_or(header(at))?;
        if !line.starts_with(b"author ") {
            return Err(header(at));
        }
        let (authored, author_zone) =
            parse_identity_date(line, b"author ").ok_or(((at as u64), CommitWhy::Author))?;
        let committer_at = next;
        let bad = ((committer_at as u64), CommitWhy::Committer);
        let (line, _) = line_at(committer_at).ok_or(bad)?;
        let (committed, zone) = parse_identity_date(line, b"committer ").ok_or(bad)?;
        Ok(Commit {
            tree,
            _body: core::marker::PhantomData,
            authored,
            author_zone,
            committed,
            zone,
        })
    }
}
