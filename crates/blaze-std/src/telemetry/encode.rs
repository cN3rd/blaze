//! The report's stored form: deterministic CBOR (minicbor), positional arrays
//! only, so there is no map and no map order; every row in the order [`Report::finish`] put it
//! in (by key); no host path, no time of day (times are durations or nanoseconds from the
//! run's start on the world's clock), no address of this process (the profile's functions are
//! names; an address outside the symbol table is written as its offset from the image's start).
//!
//! ```text
//! report = [ENCODING, level, exit, merges, open_spans,
//!           cells, waited, reconciled / null,
//!           [worker...], [effect...], [span...], other_span, [wait...], other_wait,
//!           chain / null, [site..., other_site], profile / null]
//! cells = [[count; COUNTS], [size; SIZES], [frame bytes; TAGS], [frame resets; TAGS], [call; CALLS], [call ns; CALLS]]
//! dist = [[bucket, count]...]      (non-zero buckets, ascending)
//! brief = [n; FIELDS]
//! ```

use core::alloc::Allocator;

use crate::cbor_wire::Writer;
use blaze_mem::meter::{Cells, Waited};
use crate::int::Cast;
use blaze_own::Vec;

use super::{Brief, ChainReport, Dist, Report, SpanPath, SpanRow, TelemetryError, Then, WaitDistRow, sampler::Profile};

/// The encoding's version: the first item of every report.
pub const ENCODING: u64 = 1;

fn opt<B: Allocator>(writer: &mut Writer<'_, B>, n: Option<u64>) -> Result<(), TelemetryError> {
    match n {
        Some(n) => writer.uint(n)?,
        None => writer.null()?,
    }
    Ok(())
}

fn uints<B: Allocator>(writer: &mut Writer<'_, B>, ns: &[u64]) -> Result<(), TelemetryError> {
    writer.array(Cast::<usize, u64>::widen(ns.len()))?;
    for n in ns {
        writer.uint(*n)?;
    }
    Ok(())
}

pub(super) fn dist<B: Allocator>(writer: &mut Writer<'_, B>, dist: &Dist) -> Result<(), TelemetryError> {
    let held = dist.buckets().iter().filter(|n| **n > 0).count();
    writer.array(Cast::<usize, u64>::widen(held))?;
    for (at, n) in dist.buckets().iter().enumerate() {
        if *n > 0 {
            writer.array(2)?;
            writer.uint(Cast::<usize, u64>::widen(at))?;
            writer.uint(*n)?;
        }
    }
    Ok(())
}

fn brief<B: Allocator>(writer: &mut Writer<'_, B>, brief: &Brief) -> Result<(), TelemetryError> {
    uints(writer, &brief.v)
}

fn cells<B: Allocator>(writer: &mut Writer<'_, B>, cells: &Cells) -> Result<(), TelemetryError> {
    writer.array(6)?;
    uints(writer, &cells.counts)?;
    uints(writer, &cells.sizes)?;
    uints(writer, &cells.frame_bytes)?;
    uints(writer, &cells.frame_resets)?;
    uints(writer, &cells.calls)?;
    uints(writer, &cells.call_ns)?;
    Ok(())
}

fn waited<B: Allocator>(writer: &mut Writer<'_, B>, waited: &Waited) -> Result<(), TelemetryError> {
    // Rows by name, so the tally's own row order (first met) never reaches the bytes.
    let mut rows = [None; blaze_mem::meter::WAIT_ROWS];
    let mut held = 0;
    for row in waited.rows.iter().flatten() {
        rows[held] = Some(*row);
        held += 1;
    }
    let rows = &mut rows[..held];
    rows.sort_unstable_by(|a, b| match (a, b) {
        (Some(a), Some(b)) => a.on.cmp(b.on).then(a.id.cmp(&b.id)),
        (None, _) | (Some(_), None) => core::cmp::Ordering::Equal,
    });
    writer.array(3)?;
    writer.array(Cast::<usize, u64>::widen(held))?;
    for row in rows.iter().flatten() {
        writer.array(4)?;
        writer.text(row.on)?;
        opt(writer, row.id)?;
        writer.uint(row.count)?;
        writer.uint(row.ns)?;
    }
    writer.uint(waited.other_count)?;
    writer.uint(waited.other_ns)?;
    Ok(())
}

fn path<B: Allocator>(writer: &mut Writer<'_, B>, path: &SpanPath) -> Result<(), TelemetryError> {
    writer.array(2)?;
    writer.array(Cast::<usize, u64>::widen(path.names().len()))?;
    for name in path.names() {
        writer.text(name)?;
    }
    writer.boolean(path.deeper())?;
    Ok(())
}

fn span<B: Allocator>(writer: &mut Writer<'_, B>, row: &SpanRow) -> Result<(), TelemetryError> {
    writer.array(6)?;
    path(writer, &row.path)?;
    writer.uint(row.count)?;
    writer.uint(row.wall_ns)?;
    writer.uint(row.wall_most)?;
    brief(writer, &row.sum)?;
    brief(writer, &row.most)?;
    Ok(())
}

fn wait<B: Allocator>(writer: &mut Writer<'_, B>, row: &WaitDistRow) -> Result<(), TelemetryError> {
    writer.array(5)?;
    writer.text(row.on)?;
    writer.uint(row.count)?;
    writer.uint(row.ns)?;
    writer.uint(row.most)?;
    dist(writer, &row.dist)?;
    Ok(())
}

fn chain<B: Allocator>(writer: &mut Writer<'_, B>, chain: &ChainReport) -> Result<(), TelemetryError> {
    let links = chain.links.iter().flatten().count();
    writer.array(5)?;
    writer.uint(chain.total_ns)?;
    writer.uint(u64::from(chain.len))?;
    writer.uint(chain.partial.tasks_past)?;
    writer.uint(chain.partial.waits_past)?;
    writer.array(Cast::<usize, u64>::widen(links))?;
    for link in chain.links.iter().flatten() {
        writer.array(5)?;
        writer.uint(link.task)?;
        writer.text(link.name)?;
        writer.uint(link.own_ns)?;
        writer.uint(link.value_ns)?;
        match link.then {
            Then::Nothing => writer.null()?,
            Then::Task(id) => {
                writer.array(2)?;
                writer.uint(0)?;
                writer.uint(id)?;
            }
            Then::Wait { on, ns } => {
                writer.array(3)?;
                writer.uint(1)?;
                writer.text(on)?;
                writer.uint(ns)?;
            }
        }
    }
    Ok(())
}

impl<A: Allocator + Copy> Report<A> {
    /// The report's bytes appended to `out`. Refused before [`Report::finish`].
    pub fn encode_into<B: Allocator>(&self, out: &mut Vec<u8, B>) -> Result<(), TelemetryError> {
        if !self.finished() {
            return Err(TelemetryError::Unfinished);
        }
        let start = out.len();
        let result = (|| -> Result<(), TelemetryError> {
        let mut raw = Writer::new(out);
        let writer = &mut raw;
        writer.array(17)?;
        writer.uint(ENCODING)?;
        writer.uint(self.level.code())?;
        opt(writer, self.exit.map(|exit| exit.code()))?;
        writer.uint(u64::from(self.merges))?;
        writer.uint(self.open_spans)?;
        cells(writer, &self.cells)?;
        waited(writer, &self.waited)?;
        match &self.reconciled {
            Some(r) => {
                writer.array(8)?;
                writer.uint(r.wall_ns)?;
                writer.uint(u64::from(r.workers))?;
                writer.uint(r.lifetime_ns)?;
                writer.uint(r.accounted_ns)?;
                writer.uint(r.working_ns)?;
                opt(writer, r.process_cpu_ns)?;
                opt(writer, r.span_cpu_ns)?;
                opt(writer, r.most_resident)?;
            }
            None => writer.null()?,
        }
        writer.array(Cast::<usize, u64>::widen(self.workers.len()))?;
        for row in self.workers.iter() {
            let p = &row.pool;
            writer.array(10)?;
            writer.uint(u64::from(row.worker))?;
            writer.uint(p.working_ns)?;
            writer.uint(p.parked_ns)?;
            writer.uint(p.idle_ns)?;
            writer.uint(p.tasks)?;
            writer.uint(p.failed)?;
            match p.longest {
                Some(longest) => {
                    writer.array(2)?;
                    writer.text(longest.name)?;
                    writer.uint(longest.ns)?;
                }
                None => writer.null()?,
            }
            opt(writer, p.lifetime())?;
            writer.uint(row.open_spans)?;
            let samples = p.samples().count();
            writer.array(Cast::<usize, u64>::widen(samples))?;
            for sample in p.samples() {
                writer.array(3)?;
                writer.uint(sample.at_ns)?;
                writer.uint(u64::from(sample.depth))?;
                opt(writer, sample.idle.map(|idle| idle.code()))?;
            }
        }
        writer.array(Cast::<usize, u64>::widen(self.effects.len()))?;
        for (row, distribution) in self.effects.iter().zip(&self.effect_dists) {
            writer.array(5)?;
            writer.uint(row.count)?;
            writer.uint(row.bytes)?;
            writer.uint(row.ns)?;
            writer.uint(row.most_ns)?;
            dist(writer, distribution)?;
        }
        writer.array(Cast::<usize, u64>::widen(self.spans.len()))?;
        for row in self.spans.iter() {
            span(writer, row)?;
        }
        span(writer, &self.other_span)?;
        writer.array(Cast::<usize, u64>::widen(self.waits.len()))?;
        for row in self.waits.iter() {
            wait(writer, row)?;
        }
        wait(writer, &self.other_wait)?;
        match &self.chain {
            Some(c) => chain(writer, c)?,
            None => writer.null()?,
        }
        // The sites, then the `other` row last.
        writer.array(Cast::<usize, u64>::widen(self.sites.len()) + 1)?;
        for row in self.sites.iter().chain(core::iter::once(&self.other_site)) {
            writer.array(4)?;
            writer.text(row.site)?;
            writer.uint(row.count)?;
            writer.uint(row.bytes)?;
            dist(writer, &row.sizes)?;
        }
        match &self.profile {
            Some(profile) => encode_profile(writer, profile)?,
            None => writer.null()?,
        }
        Ok(())
        })();
        if result.is_err() {
            out.truncate(start);
        }
        result
    }
}

fn encode_profile<B: Allocator>(writer: &mut Writer<'_, B>, profile: &Profile) -> Result<(), TelemetryError> {
    profile.encode_into(writer)
}
