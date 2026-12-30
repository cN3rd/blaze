//! A sorted list of ids in Elias-Fano form (Elias 1974, Fano 1971; Vigna, "Quasi-succinct
//! indices", WSDM 2013): a strictly increasing sequence of `n` ids below a stated universe
//! bound `u` (a `u64`; a `u32` caller widens), read in place by value: `next_geq(x)` (the first
//! id not below `x`, the skip that makes intersections and "is any of these dirty" fast),
//! `contains`, `get(i)`, a forward iterator, and a leapfrog intersection. The record's reader
//! lists, a module's items and a read list are such lists.
//!
//! # Form
//!
//! Each id is split at `l = floor(log2(u / n))` bits (0 when `n` is 0 or `u / n` is below 2).
//! The low `l` bits of id `i` are packed by [`bits`](super::bits) at bit `i * l`. The high part
//! `h = id >> l` is written in unary: bit `h + i` of the upper bits is set. So the upper bits
//! hold `n` ones and one zero ending each bucket `0..=h_last`: the zero numbered `j` (from 0)
//! follows every id whose high part is at most `j`. Id `i` is `(select1(i) - i) << l | low(i)`.
//! To answer `select1` and `select0` with a short scan, the position of every [`QUANTUM`]-th one
//! and every [`QUANTUM`]-th zero (from the first) is kept as a `u32`: a scan then starts at the
//! sampled bit and counts whole words (one `count_ones` each) to the word that holds its target,
//! then selects within that word by two parallel byte-prefix comparisons.
//!
//! # Layout
//!
//! Little-endian, unaligned, a pure function of the ids and the universe (rule 25):
//!
//! | bytes | what |
//! |---|---|
//! | 1 | kind 4 (the form number; `ints` uses 0 and 1, `ids` 3) |
//! | 1 | `l`, the low bits' width |
//! | 4 | `n` |
//! | 8 | `u`, the universe bound |
//! | 4 | the upper bits' length, `n + h_last + 1` (0 when `n` is 0) |
//! | `ceil(upper / 8)` | the upper bits, bit `k` at bit `k % 8` of byte `k / 8`, unused bits zero |
//! | `4 * ceil(n / 256)` | the one hints: the position of one `256 k` |
//! | `4 * ceil(zeros / 256)` | the zero hints: the position of zero `256 k` |
//! | `ceil(n * l / 8)` | the low bits ([`bits::pack`](super::bits::pack)) |
//! | [`PAD`] | zero bytes, so the last low value's load stays inside (as every `enc` column ends) |
//!
//! Hints are written only when the upper bits are more than [`SHORT_WORDS`] words: a list that
//! short is scanned whole, faster than a hint is loaded. [`SortedIds::open`] checks the header,
//! the length its counts give, every padding bit, the ones' count, the last two upper bits, that
//! the ids increase and stay below `u`, and every hint, once (rule 74); a read after `open`
//! checks nothing again, cannot leave the bytes, and allocates nothing.
//!
//! # Size against the floor
//!
//! The floor for a list of `n` ids from `u` is about `2 + log2(u / n)` bits an id (Elias-Fano's
//! own bound; the information-theoretic `log2 C(u, n)` is about `1.44 + log2(u / n)`). The upper
//! bits cost at most `3` an id (`n` ones and at most `ceil(u / 2^l) <= 2n` zeros), the low bits
//! `l`, the hints at most 0.375 bits an id plus rounding of the two tables to whole entries,
//! and the header and pad 26 bytes.
//! With the ids spread to `u - 1` (the most upper bits a list of that `n` and `u` can take):
//!
//! | `u` | `n` | bytes | bits an id | floor | ratio |
//! |---|---|---|---|---|---|
//! | 2^20 | 10 | 50 | 40.0 | 18.68 | 2.14 |
//! | 2^20 | 1,000 | 1,561 | 12.49 | 12.03 | 1.04 |
//! | 2^20 | 100,000 | 70,022 | 5.60 | 5.39 | 1.04 |
//! | 2^32 | 10 | 65 | 52.0 | 30.68 | 1.69 |
//! | 2^32 | 1,000 | 3,061 | 24.49 | 24.03 | 1.02 |
//! | 2^32 | 100,000 | 220,022 | 17.60 | 17.39 | 1.01 |
//!
//! Bytes are `18 + ceil(upper / 8) + 4 * hints + ceil(n * l / 8) + 8`; the test
//! `sizes_are_the_module_docs_table` holds every row. [`SortedIds::most_bytes`] gives the same
//! bound for any `n` and `u`, so a caller can choose before it builds.
//!
//! # When a plain array is better
//!
//! The 26 bytes of header and pad dominate a short list. Against a plain array of `u32` ids (4
//! bytes an id) this form is smaller from 16 ids when `u` is 2^20 and from about 56 (58 and up
//! always; rounding makes 55 to 57 tie or alternate) when `u` is 2^32; against `u64` ids, from 5
//! and from 7. Below those, a plain array is smaller, and for a list of a few dozen ids, one or
//! two cache lines, a binary or linear search over it is also faster than a select (not
//! measured here; the reason is the work: a compare a probe against a word scan and a low load).
//!
//! Against an `ints` column of `block`s (frame of reference or delta over blocks of 1,024): a
//! block's size depends on how regular the values are, this form's only on `n` and `u`. A list
//! that is a line (`a + b * i`) or one run packs to almost nothing as a `Linear` block and should
//! be one; a list of scattered ids does not, and there a block pays its widest gap in every
//! value: `Delta` about `log2(u / n) + 3` to `4` bits an id for uniformly scattered ids (the
//! largest of 1,024 gaps is near 7 times the mean), `For` about `log2(u / n) + 10`, against this
//! form's `2 + log2(u / n)` and a fraction (a model, not a measurement). And a block is read by
//! position: `next_geq` there is a binary search over the block heads (`log2(n / 1024)` entry
//! loads) and then a decode of one block of up to 1,024 values (a `Delta` block's values are a
//! running sum, so all before the target), where here it is one hint load, a scan of a few words
//! (on average half of 256 zeros and the ones among them) and one low load an id of the bucket.
//! So: a column read by row stays an `ints` column; a set read by value is this form.

use core::fmt;

use alloc::vec::Vec;

use super::bits::{self, PAD};
use super::{EncError, Output, array_at, groups, len32, patch32};

/// The form number, the column's first byte.
const KIND_SORTED_IDS: u8 = 4;

/// Bytes of the header: kind, `l`, `n`, `u`, the upper bits' length.
pub(crate) const HEADER: usize = 18;

/// One hint every this many ones and every this many zeros. Above 64, so at most one sample
/// falls in a word of the upper bits.
pub(crate) const QUANTUM: usize = 256;
const _: () = assert!(QUANTUM > 64);

/// Upper bits of at most this many 64-bit words carry no hints: they are scanned whole.
pub(crate) const SHORT_WORDS: usize = 8;

/// The most ids a list holds: its upper bits, at most `3n`, stay positions a `u32` holds.
pub(crate) const MOST_IDS: usize = 1 << 30;

/// What `open` refuses, each named by its `EncError::Corrupt { what, .. }`.
pub(crate) const SHORT: &str = "a sorted id list shorter than its header";
pub(crate) const NOT_IDS: &str = "not a sorted id list (another form number)";
pub(crate) const COUNT: &str = "a sorted id list of more ids than its universe or than one holds";
pub(crate) const WIDTH: &str = "a sorted id list whose low-bit width is not the one its count and universe give";
pub(crate) const UPPER: &str = "a sorted id list whose upper bits do not fit its count and universe";
pub(crate) const LENGTH: &str = "a sorted id list whose length is not the one its header's counts give";
pub(crate) const PADDING: &str = "a sorted id list with a padding bit set";
pub(crate) const ONES: &str = "a sorted id list whose upper bits do not hold one one an id";
pub(crate) const END: &str = "a sorted id list whose upper bits do not end at its last id";
pub(crate) const ORDER: &str = "a sorted id list whose ids do not increase below its universe";
pub(crate) const HINT: &str = "a sorted id list with a select hint its upper bits do not give";

/// Why a list was not written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BuildError {
    /// Id `index` is `id`, not above the one before it, `previous`.
    NotIncreasing { index: usize, previous: u64, id: u64 },
    /// Id `index` is `id`, not below the universe bound.
    NotBelow { index: usize, id: u64, universe: u64 },
    /// No room, or more ids than a list holds.
    Enc(EncError),
}

impl From<EncError> for BuildError {
    fn from(error: EncError) -> BuildError {
        BuildError::Enc(error)
    }
}


impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::NotIncreasing { index, previous, id } => write!(
                f,
                "blaze_columns::enc::ef: id {index} of a sorted id list is {id}, not above the one before it, {previous}"
            ),
            BuildError::NotBelow { index, id, universe } => write!(
                f,
                "blaze_columns::enc::ef: id {index} of a sorted id list is {id}, not below its universe bound {universe}"
            ),
            BuildError::Enc(error) => write!(f, "{error}"),
        }
    }
}

impl core::error::Error for BuildError {}

/// `l` for `n` ids below `universe`.
pub(crate) fn low_width_for(n: usize, universe: u64) -> u8 {
    if n == 0 {
        return 0;
    }
    bits::width_of(universe / (n as u64)).saturating_sub(1)
}

/// Where each part of a list lies, from its header's counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    upper_bytes: usize,
    one_hints: usize,
    zero_hints: usize,
    /// The start of the upper bits, the one hints, the zero hints and the low bits.
    upper_at: usize,
    ones_at: usize,
    zeros_at: usize,
    low_at: usize,
    total: usize,
}

impl Layout {
    /// The layout of `n` ids with low bits of `w` and upper bits of `upper_bits`; `None` when
    /// a size overflows.
    fn of(n: usize, w: u8, upper_bits: usize) -> Option<Layout> {
        let zeros = upper_bits.checked_sub(n)?;
        let low_bytes = groups(n.checked_mul(usize::from(w))?, 8);
        let upper_bytes = groups(upper_bits, 8);
        let (one_hints, zero_hints) = match groups(upper_bits, 64) > SHORT_WORDS {
            true => (groups(n, QUANTUM), groups(zeros, QUANTUM)),
            false => (0, 0),
        };
        let upper_at = HEADER;
        let ones_at = upper_at.checked_add(upper_bytes)?;
        let zeros_at = ones_at.checked_add(one_hints.checked_mul(4)?)?;
        let low_at = zeros_at.checked_add(zero_hints.checked_mul(4)?)?;
        let total = low_at.checked_add(low_bytes)?.checked_add(PAD)?;
        Some(Layout { upper_bytes, one_hints, zero_hints, upper_at, ones_at, zeros_at, low_at, total })
    }
}

/// The little-endian `u64` at byte `at` of `bytes`, zero past their end: the upper bits have
/// no pad, and their unused bits are zero (checked by `open`), so a word past them is empty.
#[inline(always)]
pub(crate) fn word_at(bytes: &[u8], at: usize) -> u64 {
    let mut word = [0u8; 8];
    if let Some(tail) = bytes.get(at..) {
        if let Some(full) = array_at::<8>(tail, 0) {
            return u64::from_le_bytes(*full);
        }
        word[..tail.len()].copy_from_slice(tail);
    }
    u64::from_le_bytes(word)
}

/// The `u32` at byte `at`, if it is inside `bytes`.
#[inline(always)]
fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    array_at::<4>(bytes, at).map(|b| u32::from_le_bytes(*b))
}

/// The low `bits` bits set, 0 to 64.
#[inline(always)]
fn low_mask(bits: usize) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << (bits as u32)) - 1 }
}

/// The bits of a word at and above `at`'s place in it.
#[inline(always)]
fn from_place(at: usize) -> u64 {
    u64::MAX << ((at % 64) as u32)
}

#[inline(always)]
fn ones(word: u64) -> usize {
    word.count_ones() as usize
}

/// Zero-based select for k < popcount(word). All byte sums are <= 64.
#[inline(always)]
pub(crate) fn select_in_word(word: u64, k: u32) -> u32 {
    const LANES: u64 = 0x0101_0101_0101_0101;
    const TOP: u64 = LANES << 7;
    // First byte whose inclusive prefix reaches the one-based target.
    // Each biased prefix is 128..=192 and the target is 1..=64.
    // No lane borrows, and its top bit survives exactly when prefix >= target.
    let pairs = word - ((word >> 1) & 0x5555_5555_5555_5555);
    let nibbles = (pairs & 0x3333_3333_3333_3333) + ((pairs >> 2) & 0x3333_3333_3333_3333);
    let counts = (nibbles + (nibbles >> 4)) & 0x0f0f_0f0f_0f0f_0f0f;
    let prefix = counts.wrapping_mul(LANES);
    let target = u64::from(k + 1);
    let reached = ((prefix | TOP) - target * LANES) & TOP;
    let base = reached.trailing_zeros() & !7;
    let before = ((prefix << 8) >> base) & 255;
    // Broadcast the chosen byte, isolate bit j in lane j, normalize to 0/1
    // (adding 127 sets the top bit for any nonzero low seven bits).
    let lanes = (((word >> base) & 255) * LANES) & 0x8040_2010_0804_0201;
    let flags = ((((lanes & !TOP) + !TOP) | lanes) >> 7) & LANES;
    let bits = flags.wrapping_mul(LANES);
    // The previous prefix missed, so the local target is in 1..=8.
    let hit = ((bits | TOP) - (target - before) * LANES) & TOP;
    base + hit.trailing_zeros() / 8
}

/// The clear bits of upper word `w` that lie inside the upper bits, as set bits.
#[inline(always)]
fn zeros_in(word: u64, w: usize, upper_bits: usize) -> u64 {
    let start = w.saturating_mul(64);
    if start >= upper_bits {
        return 0;
    }
    !word & low_mask(upper_bits - start)
}

/// Which bits a sample counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bit {
    One,
    Zero,
}

/// Calls `each(rank, position)` for every [`QUANTUM`]-th one (or zero) of the upper bits, from
/// the first: the hints. One home for the encoder, which writes them, and `open`, which checks
/// them. One pass over the words; at most one sample a word (`QUANTUM > 64`).
pub(crate) fn samples<E>(
    word: impl Fn(usize) -> u64,
    upper_bits: usize,
    bit: Bit,
    mut each: impl FnMut(usize, usize) -> Result<(), E>,
) -> Result<(), E> {
    let (mut seen, mut next, mut rank) = (0usize, 0usize, 0usize);
    for w in 0..groups(upper_bits, 64) {
        let bits = match bit {
            Bit::One => word(w),
            Bit::Zero => zeros_in(word(w), w, upper_bits),
        };
        let here = ones(bits);
        if next < seen + here {
            each(rank, w * 64 + (select_in_word(bits, (next - seen) as u32) as usize))?;
            rank += 1;
            next = next.saturating_add(QUANTUM);
        }
        seen += here;
    }
    Ok(())
}

/// Both wire formats sample exact bit positions. Return the remaining word
/// as well, so an adjacent read needs no second sample or word reload.
#[inline(always)]
pub(crate) fn select_from(
    rank: usize, hints: &[u8], words: usize, bits_of: impl Fn(usize) -> u64,
) -> Option<(usize, u64)> {
    let (start, mut rest) = if hints.is_empty() {
        (0, rank)
    } else {
        (((u32_at(hints, 4 * (rank / QUANTUM))?) as usize), rank % QUANTUM)
    };
    let mut keep = from_place(start);
    for w in start / 64..words {
        let bits = bits_of(w) & keep;
        let here = ones(bits);
        if rest < here {
            let offset = select_in_word(bits, rest as u32);
            return Some((w * 64 + (offset as usize), bits & ((u64::MAX - 1) << offset)));
        }
        rest -= here;
        keep = u64::MAX;
    }
    None
}

/// Appends strictly increasing `ids` below `universe`. Invalid input leaves `out`
/// unchanged. Equal ids and universe produce equal bytes.
pub(crate) fn encode_sorted_ids(ids: &[u64], universe: u64, out: &mut Vec<u8>) -> Result<usize, BuildError> {
    let n = ids.len();
    if n > MOST_IDS {
        return Err(BuildError::Enc(EncError::TooLong { what: "a sorted id list", len: n }));
    }
    let mut previous: Option<u64> = None;
    for (index, &id) in ids.iter().enumerate() {
        if id >= universe {
            return Err(BuildError::NotBelow { index, id, universe });
        }
        if let Some(previous) = previous {
            if id <= previous {
                return Err(BuildError::NotIncreasing { index, previous, id });
            }
        }
        previous = Some(id);
    }
    let w = low_width_for(n, universe);
    // Every id is below the universe and `n` at most `MOST_IDS`, so a high part is below `2n`
    // and fits a `usize`; one that does not is refused as too long, never cut.
    let too_long = || BuildError::Enc(EncError::TooLong { what: "a sorted id list's upper bits", len: n });
    let high = |id: u64| {
        let size = id >> w;
        let Ok(value) = usize::try_from(size) else {
            return Err(BuildError::Enc(EncError::AddressSpace { what: "a sorted id list's upper bits", size }));
        };
        Ok(value)
    };
    let upper_bits = match ids.last() {
        None => 0,
        Some(&last) => n.checked_add(high(last)?).and_then(|b| b.checked_add(1)).ok_or_else(too_long)?,
    };
    let layout = Layout::of(n, w, upper_bits).ok_or_else(too_long)?;
    let count = len32(n, "a sorted id list")?;
    let upper_len = len32(upper_bits, "a sorted id list's upper bits")?;
    // Use only offsets from the checked layout, relative to this column.
    let bytes = out.zeros(layout.total)?;
    bytes.get_mut(..2).ok_or(corrupt(SHORT, 0))?.copy_from_slice(&[KIND_SORTED_IDS, w]);
    patch32(bytes, 2, count)?;
    bytes.get_mut(6..14).ok_or(corrupt(SHORT, 6))?.copy_from_slice(&universe.to_le_bytes());
    patch32(bytes, 14, upper_len)?;
    let upper = bytes.get_mut(layout.upper_at..layout.low_at).ok_or(corrupt(LENGTH, layout.upper_at))?;
    let (upper, hints) = upper.split_at_mut(layout.upper_bytes);
    for (index, &id) in ids.iter().enumerate() {
        let at = high(id)? + index;
        *upper.get_mut(at / 8).ok_or(corrupt(UPPER, layout.upper_at + at / 8))? |= 1u8 << ((at % 8) as u32);
    }
    if layout.one_hints > 0 {
        let upper: &[u8] = upper;
        let word = |w: usize| word_at(upper, w * 8);
        for (bit, first) in [(Bit::One, 0), (Bit::Zero, 4 * layout.one_hints)] {
            samples(word, upper_bits, bit, |rank, at| {
                patch32(hints, first + 4 * rank, len32(at, "a sorted id list's upper bits")?)
            })?;
        }
    }
    let low = bytes.get_mut(layout.low_at..layout.total - PAD).ok_or(corrupt(LENGTH, layout.low_at))?;
    bits::pack_into(n, w, low, ids.iter().copied())?;
    Ok(layout.total)
}

/// A sorted id list, checked once by [`SortedIds::open`]: reads through it check nothing
/// again and allocate nothing.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SortedIds<'a> {
    n: usize,
    w: u8,
    universe: u64,
    upper_bits: usize,
    upper: &'a [u8],
    one_hints: &'a [u8],
    zero_hints: &'a [u8],
    /// The low bits and the pad after them, so `bits::get` of the last stays inside.
    low: &'a [u8],
}

fn corrupt(what: &'static str, at: usize) -> EncError {
    EncError::Corrupt { what, at }
}

impl<'a> SortedIds<'a> {
    /// The list that is all of `bytes`, checked whole (see the module).
    pub(crate) fn open(bytes: &'a [u8]) -> Result<SortedIds<'a>, EncError> {
        let Some(header) = array_at::<HEADER>(bytes, 0) else {
            return Err(corrupt(SHORT, bytes.len()));
        };
        let [kind, w, n0, n1, n2, n3, u0, u1, u2, u3, u4, u5, u6, u7, b0, b1, b2, b3] = *header;
        if kind != KIND_SORTED_IDS {
            return Err(corrupt(NOT_IDS, 0));
        }
        let n = u32::from_le_bytes([n0, n1, n2, n3]) as usize;
        let universe = u64::from_le_bytes([u0, u1, u2, u3, u4, u5, u6, u7]);
        let upper_bits = u32::from_le_bytes([b0, b1, b2, b3]) as usize;
        if n > MOST_IDS || (n as u64) > universe {
            return Err(corrupt(COUNT, 2));
        }
        if w != low_width_for(n, universe) {
            return Err(corrupt(WIDTH, 1));
        }
        let fits = match n {
            0 => upper_bits == 0,
            // `universe` is at least `n`, so at least 1 here.
            _ => upper_bits > n && ((upper_bits - n) as u64) <= ((universe - 1) >> w) + 1,
        };
        if !fits {
            return Err(corrupt(UPPER, 14));
        }
        let Some(layout) = Layout::of(n, w, upper_bits) else {
            return Err(corrupt(LENGTH, bytes.len()));
        };
        if bytes.len() != layout.total {
            return Err(corrupt(LENGTH, bytes.len().min(layout.total)));
        }
        let part = |from: usize, to: usize| bytes.get(from..to).ok_or(corrupt(LENGTH, from));
        let ids = SortedIds {
            n,
            w,
            universe,
            upper_bits,
            upper: part(layout.upper_at, layout.ones_at)?,
            one_hints: part(layout.ones_at, layout.zeros_at)?,
            zero_hints: part(layout.zeros_at, layout.low_at)?,
            low: part(layout.low_at, layout.total)?,
        };
        ids.check(&layout)?;
        Ok(ids)
    }

    /// The bytes a list of `n` ids below `universe` takes at most (its ids spread to the
    /// bound); `None` when no such list exists (`n` above `universe` or [`MOST_IDS`]).
    pub(crate) fn most_bytes(n: usize, universe: u64) -> Option<usize> {
        if n > MOST_IDS || (n as u64) > universe {
            return None;
        }
        let w = low_width_for(n, universe);
        let upper_bits = match n {
            0 => 0,
            _ => {
                let Ok(buckets) = usize::try_from(((universe - 1) >> w) + 1) else { return None };
                n.checked_add(buckets)?
            }
        };
        Layout::of(n, w, upper_bits).map(|layout| layout.total)
    }

    /// Everything `open` promises past the header's counts, checked in one pass each.
    fn check(&self, layout: &Layout) -> Result<(), EncError> {
        // Unused bits zero, so equal ids give equal bytes and a word past the upper bits reads
        // empty.
        let upper_used = self.upper_bits % 8;
        if let Some(&last) = self.upper.last() {
            if upper_used != 0 && last >> (upper_used as u32) != 0 {
                return Err(corrupt(PADDING, layout.ones_at - 1));
            }
        }
        let low_bits = self.n * usize::from(self.w);
        let low_bytes = groups(low_bits, 8);
        if low_bits % 8 != 0 {
            if let Some(&last) = self.low.get(low_bytes - 1) {
                if last >> ((low_bits % 8) as u32) != 0 {
                    return Err(corrupt(PADDING, layout.low_at + low_bytes - 1));
                }
            }
        }
        if let Some(at) = self.low.get(low_bytes..).and_then(|pad| pad.iter().position(|&b| b != 0)) {
            return Err(corrupt(PADDING, layout.low_at + low_bytes + at));
        }
        let words = groups(self.upper_bits, 64);
        let found: usize = (0..words).map(|w| ones(self.word(w))).sum();
        if found != self.n {
            return Err(corrupt(ONES, layout.upper_at));
        }
        // The last bit is the zero that ends the last bucket, the one before it the last id.
        if self.n > 0 && (self.bit(self.upper_bits - 1) || !self.bit(self.upper_bits - 2)) {
            return Err(corrupt(END, layout.upper_at + (self.upper_bits - 1) / 8));
        }
        let mut iter = self.iter();
        let mut previous: Option<u64> = None;
        for _ in 0..self.n {
            let Some((index, id)) = iter.step() else {
                return Err(corrupt(ONES, layout.upper_at));
            };
            if id >= self.universe || previous.is_some_and(|p| id <= p) {
                return Err(corrupt(ORDER, layout.low_at + index * usize::from(self.w) / 8));
            }
            previous = Some(id);
        }
        if layout.one_hints > 0 {
            for (bit, stored, count, at) in [
                (Bit::One, self.one_hints, layout.one_hints, layout.ones_at),
                (Bit::Zero, self.zero_hints, layout.zero_hints, layout.zeros_at),
            ] {
                let mut seen = 0;
                samples(|w| self.word(w), self.upper_bits, bit, |rank, position| {
                    if u32_at(stored, 4 * rank).map(|value| value as usize) != Some(position) {
                        return Err(corrupt(HINT, at + 4 * rank));
                    }
                    seen += 1;
                    Ok(())
                })?;
                if seen != count {
                    return Err(corrupt(HINT, at + 4 * seen));
                }
            }
        }
        Ok(())
    }

    /// Ids in the list.
    pub(crate) fn len(&self) -> usize {
        self.n
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.n == 0
    }

    /// The bound every id is below.
    pub(crate) fn universe(&self) -> u64 {
        self.universe
    }

    #[inline(always)]
    fn word(&self, w: usize) -> u64 {
        word_at(self.upper, w.saturating_mul(8))
    }

    #[inline(always)]
    fn bit(&self, at: usize) -> bool {
        (self.word(at / 64) >> ((at % 64) as u32)) & 1 == 1
    }

    /// Id `index` from its one's position `at` in the upper bits.
    #[inline(always)]
    fn value(&self, at: usize, index: usize) -> u64 {
        // `open` saw each one at or after its index: no id's high part is negative.
        ((at.saturating_sub(index) as u64) << self.w) | bits::get(self.low, index, self.w)
    }

    /// The position of the one (or zero) of rank `rank` in the upper bits: from the sample
    /// before it (or from bit 0 in a list without hints), whole words counted, then a select
    /// within the word. At most the upper bits' words.
    #[inline(always)]
    fn select(&self, bit: Bit, rank: usize) -> Option<usize> {
        let hints = match bit {
            Bit::One => self.one_hints,
            Bit::Zero => self.zero_hints,
        };
        let bits_of = |w: usize| match bit {
            Bit::One => self.word(w),
            Bit::Zero => zeros_in(self.word(w), w, self.upper_bits),
        };
        select_from(rank, hints, groups(self.upper_bits, 64), bits_of).map(|(at, _)| at)
    }

    /// Id `index`, or `None` at or past `len`.
    #[inline(always)]
    pub(crate) fn get(&self, index: usize) -> Option<u64> {
        if index >= self.n {
            return None;
        }
        Some(self.value(self.select(Bit::One, index)?, index))
    }

    /// The first id not below `x`, and its index; `None` when every id is below `x`. The
    /// bucket of `x`'s high part starts after zero `high - 1` (one select on the zeros); its
    /// ids are then read forward, and the first past the bucket is above `x`.
    pub(crate) fn next_geq(&self, x: u64) -> Option<(usize, u64)> {
        if self.n == 0 || x >= self.universe {
            return None;
        }
        let buckets = self.upper_bits - self.n;
        let high = x >> self.w;
        if high >= (buckets as u64) {
            return None;
        }
        // Below `buckets`, a `usize`.
        let Ok(high) = usize::try_from(high) else { return None };
        let start = match high {
            0 => 0,
            _ => self.select(Bit::Zero, high - 1)? + 1,
        };
        // Before `start` lie `high` zeros, so `start - high` ones: the first id's index.
        let mut ids = Iter::at(*self, start, start - high);
        for _ in 0..self.n {
            let (index, id) = ids.step()?;
            if id >= x {
                return Some((index, id));
            }
        }
        None
    }

    pub(crate) fn contains(&self, x: u64) -> bool {
        self.next_geq(x).is_some_and(|(_, id)| id == x)
    }

    /// The ids in order, decoded forward a word of the upper bits at a time.
    pub(crate) fn iter(&self) -> Iter<'a> {
        Iter::at(*self, 0, 0)
    }

    /// Leapfrog forward through both lists without rescanning crowded buckets.
    pub(crate) fn intersection<'b>(&self, other: &SortedIds<'b>) -> Intersection<'a, 'b> {
        Intersection { left: self.iter(), right: other.iter(), from: Some(0) }
    }

    /// Whether any id is in both lists: the first step of [`SortedIds::intersection`].
    pub(crate) fn intersects(&self, other: &SortedIds<'_>) -> bool {
        self.intersection(other).next().is_some()
    }
}

/// A list's ids in order ([`SortedIds::iter`]).
#[derive(Clone, Debug)]
pub(crate) struct Iter<'a> {
    ids: SortedIds<'a>,
    /// The upper word read, and its ones not yet taken.
    word: usize,
    bits: u64,
    index: usize,
}

impl<'a> Iter<'a> {
    /// Reading from bit `at` of the upper bits, whose next one is id `index`.
    fn at(ids: SortedIds<'a>, at: usize, index: usize) -> Iter<'a> {
        let word = at / 64;
        Iter { ids, word, bits: ids.word(word) & from_place(at), index }
    }

    /// The next id and its index.
    #[inline]
    fn step(&mut self) -> Option<(usize, u64)> {
        if self.index >= self.ids.n {
            return None;
        }
        let words = groups(self.ids.upper_bits, 64);
        // Bounded: the word grows to the last.
        while self.bits == 0 {
            self.word += 1;
            if self.word >= words {
                return None;
            }
            self.bits = self.ids.word(self.word);
        }
        let at = self.word * 64 + (self.bits.trailing_zeros() as usize);
        self.bits &= self.bits - 1;
        let index = self.index;
        self.index += 1;
        Some((index, self.ids.value(at, index)))
    }
}

impl Iterator for Iter<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        self.step().map(|(_, id)| id)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.ids.n.saturating_sub(self.index);
        (left, Some(left))
    }
}

impl ExactSizeIterator for Iter<'_> {}

/// The ids two lists share, in order ([`SortedIds::intersection`]).
#[derive(Clone, Debug)]
pub(crate) struct Intersection<'a, 'b> {
    left: Iter<'a>,
    right: Iter<'b>,
    /// The least id not yet answered; `None` once done.
    from: Option<u64>,
}

impl Iterator for Intersection<'_, '_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        let x = self.from.take()?;
        let advance = |it: &mut Iter<'_>, target: u64| -> Option<u64> {
            let ids = it.ids;
            let high = target >> ids.w;
            if target >= ids.universe || high >= ((ids.upper_bits - ids.n) as u64) {
                return None;
            }
            // Jump only to a later word. Zero of rank r ends bucket r,
            // with exactly position - r ids preceding it.
            if high > 0 && !ids.zero_hints.is_empty() {
                let sample = ((high as usize) - 1) / QUANTUM;
                let pos = (u32_at(ids.zero_hints, 4 * sample)?) as usize;
                if (pos + 1) / 64 > it.word {
                    *it = Iter::at(ids, pos + 1, pos - sample * QUANTUM);
                }
            }
            it.find(|&id| id >= target)
        };
        let mut a = advance(&mut self.left, x)?;
        let mut b = advance(&mut self.right, a)?;
        // Keep the larger candidate until the other cursor catches up.
        while a != b {
            if a < b {
                a = advance(&mut self.left, b)?;
            } else {
                b = advance(&mut self.right, a)?;
            }
        }
        self.from = a.checked_add(1);
        Some(a)
    }
}
