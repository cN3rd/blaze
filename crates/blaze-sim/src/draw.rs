//! Small composite draws built on the seed's labelled choices.

use crate::Tape;
use std::ops::RangeInclusive;

impl Tape {
    pub fn bool(&self, label: &'static str) -> bool {
        self.coin(label)
    }
    pub fn option<T>(&self, label: &'static str, some: impl FnOnce(&Tape) -> T) -> Option<T> {
        (self.below(4, label) != 0).then(|| some(self))
    }
    pub fn one_of<'a, T>(&self, items: &'a [T], label: &'static str) -> &'a T {
        self.pick(items, label).unwrap_or_else(|| panic!("one of nothing (`{label}`)"))
    }
    pub fn array<T, const N: usize>(
        &self,
        _label: &'static str,
        mut element: impl FnMut(&Tape) -> T,
    ) -> [T; N] {
        std::array::from_fn(|_| element(self))
    }
    pub fn bytes(&self, sizes: RangeInclusive<usize>, label: &'static str) -> Vec<u8> {
        self.vec(sizes, label, |tape| tape.below(256, label) as u8)
    }
    pub fn char(&self, label: &'static str) -> char {
        let at = match self.below(8, label) {
            0..=4 => 0x20 + self.below(0x7f - 0x20, label),
            5 | 6 => self.below(0x1_0000 - 0x800, label),
            _ => self.below(0x11_0000 - 0x800, label),
        };
        let code = if at >= 0xd800 { at + 0x800 } else { at };
        char::from_u32(code as u32).unwrap_or(char::REPLACEMENT_CHARACTER)
    }
    pub fn text(&self, sizes: RangeInclusive<usize>, label: &'static str) -> String {
        self.vec(sizes, label, |tape| tape.char(label)).into_iter().collect()
    }
    pub fn text_from(
        &self,
        alphabet: &str,
        sizes: RangeInclusive<usize>,
        label: &'static str,
    ) -> String {
        let letters: Vec<_> = alphabet.chars().collect();
        assert!(!letters.is_empty(), "text_from `{label}` needs an alphabet");
        self.vec(sizes, label, |tape| *tape.one_of(&letters, label)).into_iter().collect()
    }
    pub fn u128(&self, label: &'static str) -> u128 {
        (u128::from(self.int::<u64>(label)) << 64) | u128::from(self.int::<u64>(label))
    }
    pub fn weighted(&self, weights: &[u32], label: &'static str) -> usize {
        let total: u128 = weights.iter().map(|&weight| u128::from(weight)).sum();
        assert!(total > 0, "weighted `{label}` needs positive weights");
        let mut remaining = self.below_wide(Some(total), label);
        for (index, &weight) in weights.iter().enumerate() {
            if remaining < u128::from(weight) {
                return index;
            }
            remaining -= u128::from(weight);
        }
        unreachable!("a weighted draw fits its total")
    }
    pub fn f64(&self, label: &'static str) -> f64 {
        match self.below(5, label) {
            0 => small_f64(self, label),
            1 => small_f64(self, label) * 2f64.powi(-(1 + self.below(52, label) as i32)),
            2 => {
                let negative = self.coin(label);
                let unit = self.unit_f64(label);
                if negative { -unit } else { unit }
            }
            3 => f64::from_bits(self.next_u64(label)),
            _ => *self.one_of(
                &[
                    0.0,
                    -0.0,
                    1.0,
                    -1.0,
                    f64::MIN_POSITIVE,
                    f64::EPSILON,
                    f64::MAX,
                    f64::MIN,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NAN,
                    f64::from_bits(1),
                ],
                label,
            ),
        }
    }
    pub fn f32(&self, label: &'static str) -> f32 {
        match self.below(5, label) {
            0 => small_f32(self, label),
            1 => small_f32(self, label) * 2f32.powi(-(1 + self.below(23, label) as i32)),
            2 => {
                let negative = self.coin(label);
                let unit = (self.below(1 << 24, label) as f32) / ((1 << 24) as f32);
                if negative { -unit } else { unit }
            }
            3 => f32::from_bits(self.next_u32(label)),
            _ => *self.one_of(
                &[
                    0.0,
                    -0.0,
                    1.0,
                    -1.0,
                    f32::MIN_POSITIVE,
                    f32::EPSILON,
                    f32::MAX,
                    f32::MIN,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NAN,
                    f32::from_bits(1),
                ],
                label,
            ),
        }
    }
}

fn small_f64(tape: &Tape, label: &'static str) -> f64 {
    let encoded = tape.int_in::<u64>(0..=(1 << 54), label);
    let magnitude = (encoded >> 1) as i64;
    (if encoded & 1 == 0 { magnitude } else { !magnitude }) as f64
}
fn small_f32(tape: &Tape, label: &'static str) -> f32 {
    let encoded = tape.int_in::<u64>(0..=(1 << 25), label);
    let magnitude = (encoded >> 1) as i32;
    (if encoded & 1 == 0 { magnitude } else { !magnitude }) as f32
}
