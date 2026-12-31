//! Labelled seeded choices. The recording is only for reporting a failure.

use core::ops::{Range, RangeInclusive};
use rand_xoshiro::SplitMix64;
use rand_xoshiro::rand_core::{Rng, SeedableRng};
use std::sync::{Arc, Mutex};

fn sample_below(rng: &mut SplitMix64, n: u64) -> u64 {
    let mut draw = rng.next_u64();
    if n == 0 {
        return 0;
    }
    if draw < n {
        let threshold = n.wrapping_neg() % n;
        while draw < threshold {
            draw = rng.next_u64();
        }
    }
    draw % n
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: u64,
    pub most: u64,
    pub label: &'static str,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub at: u32,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tail {
    Calm,
    Seeded(SplitMix64),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub choices: Vec<Choice>,
    pub notes: Vec<Note>,
    pub reached: Vec<&'static str>,
    pub discarded: bool,
    pub overran: bool,
    pub clamped: u32,
    pub unused: u32,
}
impl Record {
    pub fn new() -> Self {
        Self::default()
    }
}

struct State {
    prefix: Vec<u64>,
    next: usize,
    tail: Tail,
    max: u32,
    recording: bool,
    record: Record,
}
#[derive(Clone)]
pub struct Tape {
    state: Arc<Mutex<State>>,
}
impl core::fmt::Debug for Tape {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Tape").finish_non_exhaustive()
    }
}

impl Tape {
    pub const MOST_CHOICES: u32 = 1 << 20;

    fn make(prefix: &[u64], tail: Tail, max: u32, recording: bool) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                prefix: prefix.to_vec(),
                next: 0,
                tail,
                max,
                recording,
                record: Record::new(),
            })),
        }
    }
    pub fn new(prefix: &[u64], tail: Tail, most_choices: u32) -> Self {
        Self::make(prefix, tail, most_choices, true)
    }
    pub fn seeded(seed: u64) -> Self {
        Self::make(&[], Tail::Seeded(SplitMix64::seed_from_u64(seed)), u32::MAX, false)
    }
    pub fn calm() -> Self {
        Self::new(&[], Tail::Calm, Self::MOST_CHOICES)
    }
    pub fn replay(values: &[u64]) -> Self {
        Self::new(values, Tail::Calm, Self::MOST_CHOICES)
    }

    fn with<R>(&self, label: &'static str, f: impl FnOnce(&mut State) -> R) -> R {
        let mut guard = self.state.try_lock().unwrap_or_else(|error| match error {
            std::sync::TryLockError::Poisoned(guard) => guard.into_inner(),
            std::sync::TryLockError::WouldBlock => {
                panic!("two draws at once on one tape (`{label}`)")
            }
        });
        f(&mut guard)
    }
    fn draw_with(
        &self,
        label: &'static str,
        most: u64,
        sampled: impl FnOnce(&mut SplitMix64) -> u64,
    ) -> u64 {
        let answer = self.with(label, |state| {
            if state.recording && state.record.choices.len() >= state.max as usize {
                state.record.overran = true;
                return None;
            }
            let value = if let Some(&given) = state.prefix.get(state.next) {
                state.next += 1;
                if given > most {
                    state.record.clamped = state.record.clamped.saturating_add(1);
                }
                given.min(most)
            } else {
                match &mut state.tail {
                    Tail::Calm => 0,
                    Tail::Seeded(rng) => sampled(rng),
                }
            };
            if state.recording {
                state.record.choices.push(Choice { value, most, label });
            }
            Some(value)
        });
        answer.unwrap_or_else(|| {
            panic!("a case drew more than its bound of choices (the last: `{label}`)")
        })
    }
    fn draw(&self, label: &'static str, most: u64, sampled: impl FnOnce(u64) -> u64) -> u64 {
        self.draw_with(label, most, |rng| sampled(rng.next_u64()))
    }
    pub fn reset(&self, prefix: &[u64], tail: Tail) {
        self.with("reset", |state| {
            state.prefix.clear();
            state.prefix.extend_from_slice(prefix);
            state.next = 0;
            state.tail = tail;
            state.record = Record::new();
        });
    }
    pub fn finish(&self, into: &mut Record) {
        self.with("finish", |state| {
            *into = state.record.clone();
            into.unused =
                u32::try_from(state.prefix.len().saturating_sub(state.next)).unwrap_or(u32::MAX);
        });
    }
    pub fn next_u64(&self, label: &'static str) -> u64 {
        self.draw(label, u64::MAX, |raw| raw)
    }
    pub fn next_u32(&self, label: &'static str) -> u32 {
        self.draw(label, u32::MAX.into(), |raw| raw >> 32) as u32
    }
    pub fn below(&self, n: u64, label: &'static str) -> u64 {
        self.draw_with(label, n.saturating_sub(1), |rng| sample_below(rng, n))
    }
    pub fn index(&self, len: usize, label: &'static str) -> usize {
        self.below(len as u64, label) as usize
    }
    pub fn range(&self, range: Range<u64>, label: &'static str) -> u64 {
        range.start + self.below(range.end.saturating_sub(range.start), label)
    }
    pub fn one_in(&self, n: u64, label: &'static str) -> bool {
        n != 0 && self.draw_with(label, 1, |rng| u64::from(sample_below(rng, n) == 0)) != 0
    }
    pub fn chance(&self, p: f64, label: &'static str) -> bool {
        if p.is_nan() || p <= 0.0 {
            return false;
        }
        if p >= 1.0 {
            return true;
        }
        self.draw(label, 1, |raw| u64::from((raw >> 11) as f64 * (1.0 / (1u64 << 53) as f64) < p))
            != 0
    }
    pub fn coin(&self, label: &'static str) -> bool {
        self.draw(label, 1, |raw| raw & 1) != 0
    }
    pub fn unit_f64(&self, label: &'static str) -> f64 {
        self.draw(label, (1u64 << 53) - 1, |raw| raw >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }
    pub fn pick<'a, T>(&self, items: &'a [T], label: &'static str) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.index(items.len(), label)])
    }
    pub fn fill(&self, out: &mut [u8], label: &'static str) {
        for chunk in out.chunks_mut(8) {
            let mask = u64::MAX >> (8 * (8 - chunk.len()));
            let raw = self.draw(label, mask, |raw| raw & mask).to_le_bytes();
            chunk.copy_from_slice(&raw[..chunk.len()]);
        }
    }
    pub fn shuffle<T>(&self, items: &mut [T], label: &'static str) {
        for at in (1..items.len()).rev() {
            let moved =
                self.draw(label, at as u64, |raw| at as u64 - raw % (at as u64 + 1)) as usize;
            items.swap(at, at - moved);
        }
    }
    pub fn span<R>(&self, _label: &'static str, body: impl FnOnce(&Tape) -> R) -> R {
        body(self)
    }
    pub fn more(&self, stop_one_in: u64, label: &'static str) -> bool {
        self.draw(label, 1, |raw| u64::from(stop_one_in > 1 && raw % stop_one_in != 0)) != 0
    }
    pub fn vec<T>(
        &self,
        sizes: RangeInclusive<usize>,
        label: &'static str,
        mut element: impl FnMut(&Tape) -> T,
    ) -> Vec<T> {
        let (min, max) = sizes.into_inner();
        assert!(min <= max, "the list `{label}` has an empty size range");
        let stop = ((max - min) / 2 + 1).clamp(2, 16) as u64;
        let mut items = Vec::new();
        for len in 0..max {
            if len >= min && !self.more(stop, label) {
                break;
            }
            items.push(element(self));
        }
        items
    }
    pub fn int<T: Int>(&self, label: &'static str) -> T {
        T::draw_int(self, label)
    }
    pub fn int_in<T: Int>(&self, range: RangeInclusive<T>, label: &'static str) -> T {
        let (lo, hi) = (range.start().to_ordered(), range.end().to_ordered());
        assert!(lo <= hi, "the range of `{label}` is empty");
        T::from_ordered(self.ordered_in(lo, hi, label))
    }
    pub(crate) fn ordered_in(&self, lo: u128, hi: u128, label: &'static str) -> u128 {
        let width = hi - lo;
        if width < 256 {
            return lo + self.below_wide(Some(width + 1), label);
        }
        let kind = self.below(8, label);
        if kind >= 6 {
            return lo + self.below_wide(width.checked_add(1), label);
        }
        let bits = self.below(u64::from(128 - width.leading_zeros()) + 1, label);
        let count = 1u128.checked_shl(bits as u32);
        let offset = self.below_wide(count, label).min(width);
        if kind == 5 { hi - offset } else { lo + offset }
    }
    pub(crate) fn below_wide(&self, count: Option<u128>, label: &'static str) -> u128 {
        match count {
            Some(n) if n < (1u128 << 64) => u128::from(self.below(n as u64, label)),
            Some(n) if n == (1u128 << 64) => u128::from(self.next_u64(label)),
            count => {
                let bits =
                    (u128::from(self.next_u64(label)) << 64) | u128::from(self.next_u64(label));
                count.map_or(bits, |n| bits % n)
            }
        }
    }
    pub fn note(&self, text: core::fmt::Arguments<'_>) {
        self.with("note", |state| {
            if state.recording {
                state.record.notes.push(Note {
                    at: state.record.choices.len().try_into().unwrap_or(u32::MAX),
                    text: text.to_string(),
                });
            }
        });
    }
    pub fn reached(&self, label: &'static str) {
        self.with(label, |state| {
            if state.recording && !state.record.reached.contains(&label) {
                state.record.reached.push(label);
            }
        });
    }
    pub fn reach(&self, point: impl crate::limits::Point) {
        self.reached(point.id().path());
    }
    pub fn limit<T: Int>(&self, shipped: T, smallest: T, label: &'static str) -> T {
        let (lo, hi) = (smallest.to_ordered(), shipped.to_ordered());
        assert!(lo <= hi, "the limit `{label}` is empty");
        if lo == hi {
            return shipped;
        }
        let kind = self.below(crate::limits::LIMIT_KINDS, label);
        T::from_ordered(
            crate::limits::limit_of_kind(kind, lo, hi)
                .unwrap_or_else(|| self.ordered_in(lo, hi, label)),
        )
    }
    pub fn limits<L: crate::limits::Limits>(&self) -> L {
        L::draw(self)
    }
    pub fn tiny_cap<T: Int>(&self, min: T, max: T, label: &'static str) -> T {
        let (lo, hi) = (min.to_ordered(), max.to_ordered());
        assert!(lo <= hi, "the tiny cap `{label}` is empty");
        if lo == hi {
            return min;
        }
        let kind = self.below(crate::limits::TINY_CAP_KINDS, label);
        let value = match crate::limits::tiny_cap_of_kind::<T>(kind, lo, hi) {
            crate::limits::TinyCapChoice::Fixed(value) => value,
            crate::limits::TinyCapChoice::Uniform => self.ordered_in(lo, hi, label),
            crate::limits::TinyCapChoice::LogScale => {
                let span = hi - lo;
                let exp = self.below(u64::from(128 - span.leading_zeros()) + 1, label);
                if exp == 0 {
                    lo
                } else {
                    let high = if exp >= 128 { span } else { ((1u128 << exp) - 1).min(span) };
                    let low = if exp == 1 { 1 } else { (1u128 << (exp - 1)).min(high) };
                    lo + self.ordered_in(low, high, label)
                }
            }
        };
        T::from_ordered(value)
    }
    pub fn tiny_cap_or_shipped<T: Int>(
        &self,
        shipped: T,
        min: T,
        max: T,
        label: &'static str,
    ) -> Option<T> {
        crate::limits::CapRange::new(shipped, min, max).map(|range| range.draw(self, label))
    }
    pub fn discard(&self) -> ! {
        self.with("discard", |state| state.record.discarded = true);
        panic!("discarded")
    }
    pub fn assume(&self, holds: bool) {
        if !holds {
            self.discard();
        }
    }
}

pub trait Int: Copy {
    const BITS: u32;
    const SIGNED: bool;
    fn to_ordered(self) -> u128;
    fn from_ordered(value: u128) -> Self;
    fn draw_int(tape: &Tape, label: &'static str) -> Self;
}
pub(crate) const SIGN: u128 = 1 << 127;
fn draw_signed<T: Int>(tape: &Tape, label: &'static str) -> T {
    let mask = u128::MAX >> (128 - T::BITS);
    let zigzag = tape.ordered_in(0, mask, label);
    let bits = if zigzag & 1 == 0 { zigzag >> 1 } else { !(zigzag >> 1) };
    T::from_ordered(bits ^ SIGN)
}
macro_rules! ints {
    ($($unsigned:ty => $signed:ty),+ $(,)?) => {$(
        impl Int for $unsigned {
            const BITS: u32 = <$unsigned>::BITS;
            const SIGNED: bool = false;
            fn to_ordered(self) -> u128 { self as u128 }
            fn from_ordered(value: u128) -> Self { value as Self }
            fn draw_int(tape: &Tape, label: &'static str) -> Self { tape.int_in(0..=Self::MAX, label) }
        }
        impl Int for $signed {
            const BITS: u32 = <$signed>::BITS;
            const SIGNED: bool = true;
            fn to_ordered(self) -> u128 { (self as i128 as u128) ^ SIGN }
            fn from_ordered(value: u128) -> Self { (value ^ SIGN) as $unsigned as Self }
            fn draw_int(tape: &Tape, label: &'static str) -> Self { draw_signed(tape, label) }
        }
    )+};
}
ints!(u8 => i8, u16 => i16, u32 => i32, u64 => i64, u128 => i128, usize => isize);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_draws_keep_the_saved_stream() {
        let tape = Tape::seeded(0);
        assert_eq!(tape.below(17, "first"), 12);
        assert_eq!(tape.below(2, "second"), 0);
        assert_eq!(tape.below(0, "empty"), 0);
        assert!(!tape.one_in(17, "fourth"));
    }
}
