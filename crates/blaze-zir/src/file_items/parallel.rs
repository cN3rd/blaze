use alloc::vec::Vec;
use blaze_surface::{Edition, Range};

use super::{Assembled, Bodies, ByTokens, Extensions, Outline, OutlineScratch, SideBySide, walk};
use crate::parallel::OutlinePar;
use crate::{parser_edition, skip_options, split_top_level_par_with};

/// [`super::outline_with_extensions`] using the caller's scoped parallel driver.
/// A file with just one part is parsed as a whole. If a part needs syntax
/// recovery or could interpret its prefix as a new file, the whole-file grammar
/// determines the result, including diagnostic positions and order.
pub fn outline_parallel(
    text: &str,
    edition: Edition,
    bodies: Bodies,
    extensions: Extensions,
    chunks: usize,
    par: &impl OutlinePar,
) -> Outline {
    if chunks <= 1 {
        return super::outline_with_extensions(text, edition, bodies, extensions);
    }
    let ranges = split_top_level_par_with(text, chunks, skip_options(edition), par);
    outline_parts(text, edition, bodies, extensions, chunks, par, &ranges)
}

/// [`outline_parallel`] plus the exact split ranges for hashing or incremental
/// reuse. The ranges cover the input in source order, including on malformed files.
pub fn outline_parallel_with_ranges(
    text: &str,
    edition: Edition,
    bodies: Bodies,
    extensions: Extensions,
    chunks: usize,
    par: &impl OutlinePar,
) -> (Outline, Vec<Range>) {
    // The CLI retains these ranges alongside its outline through this boundary.
    let ranges = split_top_level_par_with(text, chunks, skip_options(edition), par);
    let outline = outline_parts(text, edition, bodies, extensions, chunks, par, &ranges);
    (outline, ranges)
}

struct Job<'r> {
    ranges: &'r [Range],
    rows: &'r mut [Option<Outline>],
}

/// Divide contiguous parts near the remaining byte budget per job. Cap any one
/// part's weight at the initial budget, since a large item is indivisible and
/// should not starve the surrounding items of workers.
fn batches<'r>(
    mut ranges: &'r [Range],
    mut rows: &'r mut [Option<Outline>],
    len: usize,
    count: usize,
) -> Option<Vec<Job<'r>>> {
    if count == 0 || count > ranges.len() || ranges.len() != rows.len() {
        return None;
    }
    let cap = (len / count + usize::from(len % count != 0)).max(1);
    let weight = |range: Range| range.to_usize().len().clamp(1, cap);
    let mut remaining = ranges.iter().copied().map(weight).try_fold(0usize, usize::checked_add)?;
    let mut jobs = Vec::with_capacity(count.min(super::INITIAL_ROWS));
    for jobs_left in (1..=count).rev() {
        let target = remaining / jobs_left + usize::from(remaining % jobs_left != 0);
        let mut end = 1;
        let mut bytes = weight(*ranges.first()?);
        while end <= ranges.len().checked_sub(jobs_left)? && bytes < target {
            let next = weight(*ranges.get(end)?);
            let short = target - bytes;
            if jobs_left > 1 && next.saturating_sub(short) > short {
                break;
            }
            bytes = bytes.checked_add(next)?;
            end += 1;
        }
        if end > ranges.len() || end > rows.len() {
            return None;
        }
        let (batch, rest) = ranges.split_at(end);
        let (slots, tail) = rows.split_at_mut(end);
        jobs.push(Job { ranges: batch, rows: slots });
        rows = tail;
        ranges = rest;
        remaining = remaining.checked_sub(bytes)?;
    }
    Some(jobs)
}

fn outline_parts(
    text: &str,
    edition: Edition,
    bodies: Bodies,
    extensions: Extensions,
    chunks: usize,
    par: &impl OutlinePar,
    ranges: &[Range],
) -> Outline {
    let count = chunks.min(ranges.len());
    if count > 1 {
        if let Some(outline) =
            try_outline_parts(text, edition, bodies, extensions, count, par, ranges)
        {
            return outline;
        }
    }
    super::outline_with_extensions(text, edition, bodies, extensions)
}

fn try_outline_parts(
    text: &str,
    edition: Edition,
    bodies: Bodies,
    extensions: Extensions,
    count: usize,
    par: &impl OutlinePar,
    ranges: &[Range],
) -> Option<Outline> {
    let mut rows: Vec<_> = ranges.iter().map(|_| None).collect();
    let mut jobs = batches(ranges, &mut rows, text.len(), count)?;
    let edition = parser_edition(edition);
    let verification = crate::detect_verification_enabled(text);
    par.for_each_mut(jobs.as_mut_slice(), |job| {
        let mut scratch = OutlineScratch::new();
        for (&range, slot) in job.ranges.iter().zip(job.rows.iter_mut()) {
            let bytes = range.to_usize();
            let first = bytes.start == 0;
            let last = bytes.end == text.len();
            let Some(part) = text.get(bytes) else { return };
            let Some(token_end) = walk::rows::outline_source_part::<SideBySide, ByTokens>(
                part,
                edition,
                bodies,
                extensions,
                verification,
                first,
                &mut scratch,
            ) else {
                return;
            };
            let out = &scratch.out;
            // A nonfinal cut must end a complete item. A parser recovering at
            // synthetic EOF or treating a late inner attribute as file-level
            // has not established a boundary the file parser can resume from.
            if !out.errors.is_empty()
                || (!first && (!out.file_attrs().is_empty() || !out.own_flags.is_empty()))
                || (!last
                    && !out
                        .keys
                        .last()
                        .and_then(|(at, _)| out.items.get(at.at()))
                        .is_some_and(|item| item.range.end == token_end))
            {
                return;
            }
            *slot = Some(out.copy_rows());
        }
    });
    drop(jobs);
    let outlines: Vec<Outline> = rows.into_iter().collect::<Option<_>>()?;
    let parts = ranges.iter().zip(outlines.iter()).map(|(range, out)| (range.start, out));
    let assembled = Assembled::new(parts);
    Some(assembled.to_outline())
}

#[cfg(test)]
mod tests;
