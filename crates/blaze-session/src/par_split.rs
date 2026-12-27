//! Bounded chunk walks over disjoint ranges and mutable slices.

use std::num::NonZeroU32;
use std::ops::Range;

pub fn for_each_range<E>(
    len: usize,
    grain: usize,
    mut work: impl FnMut(Range<usize>) -> Result<(), E>,
) -> Result<(), E> {
    for start in (0..len).step_by(grain.max(1)) {
        work(start..start.saturating_add(grain.max(1)).min(len))?;
    }
    Ok(())
}

pub fn for_each_range_with<S, E>(
    len: usize,
    grain: usize,
    init: impl FnOnce() -> Result<S, E>,
    mut work: impl FnMut(Range<usize>, &mut S) -> Result<(), E>,
) -> Result<(), E> {
    let mut state = init()?;
    for_each_range(len, grain, |range| work(range, &mut state))
}

pub fn for_each_mut<T, E>(
    items: &mut [T],
    grain: usize,
    mut work: impl FnMut(usize, &mut [T]) -> Result<(), E>,
) -> Result<(), E> {
    for (chunk, items) in items.chunks_mut(grain.max(1)).enumerate() {
        work(chunk * grain.max(1), items)?;
    }
    Ok(())
}

pub fn for_each_mut_with<T, S, E>(
    items: &mut [T],
    grain: usize,
    init: impl FnOnce() -> Result<S, E>,
    mut work: impl FnMut(usize, &mut [T], &mut S) -> Result<(), E>,
) -> Result<(), E> {
    let mut state = init()?;
    for_each_mut(items, grain, |base, slice| work(base, slice, &mut state))
}

pub fn balanced_grain(len: usize, workers: NonZeroU32, min_grain: usize) -> usize {
    let leaves = (workers.get() as usize).saturating_mul(4).min(512).max(1);
    len.div_ceil(leaves).max(min_grain.max(1))
}

#[cfg(test)]
mod tests {
    use super::{for_each_mut, for_each_range};

    #[test]
    fn for_each_range_and_mut_cover_every_index_once() {
        for (len, grain) in [(0, 1), (1, 1), (7, 2), (65, 4), (513, 8)] {
            let mut seen = vec![0; len];
            for_each_range(len, grain, |range| {
                for i in range {
                    seen[i] += 1;
                }
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(seen, vec![1; len]);

            for_each_mut(&mut seen, grain, |base, slice| {
                for (offset, value) in slice.iter_mut().enumerate() {
                    *value = (base + offset) * 3 + 1;
                }
                Ok::<_, ()>(())
            })
            .unwrap();
            assert_eq!(seen, (0..len).map(|i| i * 3 + 1).collect::<Vec<_>>());
        }
    }
}
