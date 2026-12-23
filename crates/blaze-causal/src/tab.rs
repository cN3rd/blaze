//! LLM-first compact `blaze-tab` formatters for causal provenance reports and `blaze why`.
//!
//! Each helper builds a structured [`blaze_data::Value`] shaped for automatic homogeneous
//! columnar table compression (`[[col1 col2 ...]; [row1] ...]`), minimizing token count while
//! staying 100% losslessly parseable by `blaze_tab::read`.
//!
//! Invalid requests produce an error document with `error` and `certified = false` only.
//! The renderers' `WriteError` describes serialization errors, not request validity.

use core::alloc::Allocator;

use blaze_data::{Int as DataInt, Map, Value};
use blaze_int::Int;
// Value owns its strings and lists, and the tab writer returns its native string directly.
use blaze_own::{Alloc, AllocFailure, DropWith, LinearGuard, String, Vec};
use blaze_tab::{KeyOrder, Limits, Style, TableMode, WriteError, WriteOptions};

use crate::graph::CausalGraph;
use crate::model::{CAUSAL_SCHEMA, CausalMeta, StageCutoffStats};

/// Default row cap for top-roots and overbroad-cells tables inside [`render_summary_tab`].
pub const DEFAULT_SUMMARY_TOP: usize = 10;

const TAB_OPTIONS: WriteOptions = WriteOptions {
    style: Style::Pretty { indent: 2 },
    keys: KeyOrder::Insertion,
    tables: TableMode::Auto { min_coverage_pct: 50 },
    most_depth: Limits::MOST_DEPTH,
};

fn key<'a>(name: &str, alloc: Alloc<'a>) -> String<Alloc<'a>> {
    String::from_str_in(name, alloc)
}

fn text<'a>(value: &str, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    Value::Text(String::from_str_in(value, alloc))
}

fn report_error<'a>(reason: &str, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut map = Map::with_capacity_in(2, alloc);
    map.insert(key("error", alloc), text(reason, alloc));
    map.insert(key("certified", alloc), Value::Bool(false));
    Value::Map(map)
}

fn u64_val<'a>(value: u64) -> Value<Alloc<'a>> {
    Value::Int(DataInt::from_u64(value))
}

fn u32_val<'a>(value: u32) -> Value<Alloc<'a>> {
    Value::Int(DataInt::from_u64(u64::from(value)))
}

fn digest_val<'a>(digest: u64, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut bytes = Vec::with_capacity_in(8, alloc);
    bytes.extend_from_slice(&digest.to_be_bytes());
    Value::Bytes(bytes)
}

/// Computes `numerator / denominator` as a percentage rounded to one decimal place without `as`.
fn pct_tenths(numerator: u32, denominator: u32) -> f64 {
    if denominator == 0 {
        return 0.0;
    }
    let num = u64::from(numerator.min(denominator));
    let den = u64::from(denominator);
    let tenths = (num * 1000 + den / 2) / den;
    f64::from(u16::try_from(tenths).unwrap_or(1000)) / 10.0
}

fn stage_cutoffs_value<'a>(stats: &[StageCutoffStats], alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    let mut list = Vec::new_in(alloc);
    for slot in stats {
        if slot.entered == 0 {
            continue;
        }
        let mut row = Map::with_capacity_in(6, alloc);
        row.insert(key("stage", alloc), text(slot.stage.as_str(), alloc));
        row.insert(key("entered", alloc), u32_val(slot.entered));
        row.insert(key("identical", alloc), u32_val(slot.identical));
        row.insert(key("cutoff_pct", alloc), Value::Float(pct_tenths(slot.identical, slot.entered)));
        row.insert(key("wasted_dur_ns", alloc), u64_val(slot.wasted_dur_ns));
        row.insert(key("total_dur_ns", alloc), u64_val(slot.total_dur_ns));
        list.push(Value::Map(row));
    }
    Value::List(list)
}

fn query_error<'a>(failure: AllocFailure, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    report_error(match failure {
        AllocFailure::CapacityOverflow { .. } => "causal query capacity overflow",
        AllocFailure::Refused { .. } => "allocator refused causal query storage",
    },
    alloc)
}

fn overbroad_cells_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Result<Value<Alloc<'a>>, AllocFailure> {
    let cells = LinearGuard::new(graph.overbroad_cells(limit, alloc)?, |v| v.drop_with(alloc));
    let mut list = Vec::with_capacity_in(cells.len().min(crate::graph::INITIAL_ROWS), alloc);
    for cell in cells.iter() {
        let mut row = Map::with_capacity_in(7, alloc);
        row.insert(key("definer_label", alloc), text(cell.definer_label.as_str(), alloc));
        row.insert(key("cell_kind", alloc), text(cell.cell_kind.as_str(), alloc));
        row.insert(key("identical_triggers", alloc), u32_val(cell.identical_triggers));
        row.insert(key("triggered_total", alloc), u32_val(cell.triggered_total));
        row.insert(
            key("waste_pct", alloc),
            Value::Float(pct_tenths(cell.identical_triggers, cell.triggered_total)),
        );
        row.insert(key("wasted_dur_ns", alloc), u64_val(cell.wasted_dur_ns));
        row.insert(key("total_dur_ns", alloc), u64_val(cell.total_dur_ns));
        list.push(Value::Map(row));
    }
    Ok(Value::List(list))
}

/// Converts the top `limit` causal roots into a tabular [`Value`].
pub fn top_roots_to_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    if !graph.is_valid() {
        return report_error("invalid causal forest", alloc);
    }
    match ranked_roots_value(graph, limit, alloc) {
        Ok(value) => value,
        Err(failure) => query_error(failure, alloc),
    }
}

fn ranked_roots_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Result<Value<Alloc<'a>>, AllocFailure> {
    let roots = LinearGuard::new(graph.top_roots(limit, alloc)?, |v| v.drop_with(alloc));
    let mut list = Vec::with_capacity_in(roots.len().min(crate::graph::INITIAL_ROWS), alloc);
    for root in roots.iter() {
        let mut row = Map::with_capacity_in(11, alloc);
        row.insert(key("root_idx", alloc), u32_val(root.root_idx));
        row.insert(key("label", alloc), text(root.label.as_str(), alloc));
        row.insert(key("crate", alloc), text(root.crate_name.as_str(), alloc));
        row.insert(key("stage", alloc), text(root.stage.as_str(), alloc));
        row.insert(key("cause", alloc), text(root.cause_kind.as_str(), alloc));
        row.insert(key("dur_ns", alloc), u64_val(root.dur_ns));
        row.insert(key("subtree_dur_ns", alloc), u64_val(root.subtree_dur_ns));
        row.insert(key("fanout_direct", alloc), u32_val(root.fanout_direct));
        row.insert(key("fanout_total", alloc), u32_val(root.fanout_total));
        row.insert(key("wasted", alloc), u32_val(root.wasted_descendants));
        row.insert(key("failed", alloc), Value::Bool(root.failed));
        list.push(Value::Map(row));
    }
    Ok(Value::List(list))
}

/// Renders the top `limit` causal roots as a compact `blaze-tab` table.
pub fn render_top_roots_tab<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    let value = { top_roots_to_value(graph, limit, alloc) };
    blaze_tab::write_with(&value, TAB_OPTIONS, alloc)
}

/// Converts per-stage early-cutoff stats and top `limit` overbroad cells into a [`Value`].
pub fn wasted_to_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    if !graph.is_valid() {
        return report_error("invalid causal forest", alloc);
    }
    let stages = graph.stage_cutoffs();
    let mut map = Map::with_capacity_in(2, alloc);
    map.insert(key("stages", alloc), stage_cutoffs_value(&stages, alloc));
    let cells = match overbroad_cells_value(graph, limit, alloc) {
        Ok(cells) => cells,
        Err(failure) => return query_error(failure, alloc),
    };
    map.insert(key("overbroad_cells", alloc), cells);
    Value::Map(map)
}

/// Renders per-stage wasted work and top `limit` overbroad cells as compact `blaze-tab`.
pub fn render_wasted_tab<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    limit: usize,
    alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    let value = { wasted_to_value(graph, limit, alloc) };
    blaze_tab::write_with(&value, TAB_OPTIONS, alloc)
}

/// Converts the `[root -> ... -> task]` causal chain for `task_idx` into a tabular [`Value`].
pub fn path_to_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    task_idx: u32,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    if !graph.is_valid() {
        return report_error("invalid causal forest", alloc);
    }
    let hops = graph.shortest_path_to(task_idx);
    if hops.is_empty() {
        return report_error("no rooted path for requested task index", alloc);
    }
    let mut list = Vec::with_capacity_in(hops.len().min(crate::graph::INITIAL_ROWS), alloc);
    for hop in hops.iter() {
        let mut row = Map::with_capacity_in(12, alloc);
        row.insert(key("depth", alloc), u32_val(hop.depth));
        row.insert(key("task_idx", alloc), u32_val(hop.task_idx));
        row.insert(key("label", alloc), text(hop.label.as_str(), alloc));
        row.insert(key("crate", alloc), text(hop.crate_name.as_str(), alloc));
        row.insert(key("stage", alloc), text(hop.stage.as_str(), alloc));
        row.insert(key("cause", alloc), text(hop.cause_kind.as_str(), alloc));
        row.insert(key("definer_label", alloc), text(hop.definer_label.as_str(), alloc));
        row.insert(key("cell_kind", alloc), text(hop.cell_kind.as_str(), alloc));
        row.insert(key("was_digest", alloc), digest_val(hop.was_digest, alloc));
        row.insert(key("now_digest", alloc), digest_val(hop.now_digest, alloc));
        row.insert(key("dur_ns", alloc), u64_val(hop.dur_ns));
        row.insert(key("identical", alloc), Value::Bool(hop.identical));
        list.push(Value::Map(row));
    }
    Value::List(list)
}

/// Renders the causal chain for `task_idx` as a compact `blaze-tab` table.
pub fn render_path_tab<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    task_idx: u32,
    alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    let value = { path_to_value(graph, task_idx, alloc) };
    blaze_tab::write_with(&value, TAB_OPTIONS, alloc)
}

/// Converts request metadata, aggregate counters, stage cutoffs, top roots, and overbroad cells
/// into a single structured [`Value`].
pub fn summary_to_value<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    top_limit: usize,
    alloc: Alloc<'a>,
) -> Value<Alloc<'a>> {
    if !graph.is_valid() {
        return report_error("invalid causal forest", alloc);
    }
    if meta.schema != CAUSAL_SCHEMA {
        return report_error("unsupported causal schema", alloc);
    }
    if graph.len() > meta.total_tasks.widen_to::<usize>() {
        return report_error("causal row count exceeds total_tasks", alloc);
    }
    // A valid forest bounds both the row count and the sum of all durations.
    let mut root_count = 0u32;
    let mut identical_count = 0u32;
    let mut failed_count = 0u32;
    let mut total_dur_ns = 0u64;
    let mut wasted_dur_ns = 0u64;

    for (index, row) in graph.rows().iter().enumerate() {
        if row.is_root_at(index) {
            root_count += 1;
        }
        if row.identical {
            identical_count += 1;
            wasted_dur_ns += row.dur_ns;
        }
        if row.failed {
            failed_count += 1;
        }
        total_dur_ns += row.dur_ns;
    }

    let stages = graph.stage_cutoffs();
    let mut map = Map::with_capacity_in(13, alloc);
    map.insert(key("schema", alloc), text(meta.schema, alloc));
    map.insert(key("request_gen", alloc), u64_val(meta.request_gen));
    map.insert(key("wall_ns", alloc), u64_val(meta.wall_ns));
    map.insert(key("total_tasks", alloc), u32_val(meta.total_tasks));
    map.insert(key("certified", alloc), Value::Bool(meta.certified));
    map.insert(key("roots", alloc), u32_val(root_count));
    map.insert(key("identical_tasks", alloc), u32_val(identical_count));
    map.insert(key("failed_tasks", alloc), u32_val(failed_count));
    map.insert(key("total_dur_ns", alloc), u64_val(total_dur_ns));
    map.insert(key("wasted_dur_ns", alloc), u64_val(wasted_dur_ns));
    map.insert(key("stages", alloc), stage_cutoffs_value(&stages, alloc));
    let roots = match ranked_roots_value(graph, top_limit, alloc) {
        Ok(roots) => roots,
        Err(failure) => return query_error(failure, alloc),
    };
    let cells = match overbroad_cells_value(graph, top_limit, alloc) {
        Ok(cells) => cells,
        Err(failure) => return query_error(failure, alloc),
    };
    map.insert(key("top_roots", alloc), roots);
    map.insert(key("overbroad_cells", alloc), cells);
    Value::Map(map)
}

/// Renders a full causal summary report as compact `blaze-tab` using [`DEFAULT_SUMMARY_TOP`].
pub fn render_summary_tab<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    render_summary_tab_with_limit(graph, meta, DEFAULT_SUMMARY_TOP, alloc)
}

/// Renders a full causal summary report as compact `blaze-tab` with a custom `top_limit`.
pub fn render_summary_tab_with_limit<'a, A: Allocator + Copy + core::alloc::AllocatorClone>(
    graph: &CausalGraph<A>,
    meta: &CausalMeta,
    top_limit: usize,
    alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    let value = { summary_to_value(graph, meta, top_limit, alloc) };
    blaze_tab::write_with(&value, TAB_OPTIONS, alloc)
}
