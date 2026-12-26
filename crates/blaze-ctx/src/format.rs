//! Build deterministic JSON views of context search results.

use core::fmt;

use blaze_own::Alloc;
use serde_json::{Map, Value};

use crate::Text;
use crate::search::{
    AreaDoc, AreaExport, AreaNote, AreaReport, OutlineEntry, OutlineReport, SearchHit, SearchResult, SectionHit,
};
use crate::tree::{DomainSummary, IndexStats, KbSummary};

// Convert borrowed field names at the JSON boundary.
pub(crate) trait DataFields<'a> {
    fn field(&mut self, key: &str, value: Value, alloc: Alloc<'a>);
}

impl<'a> DataFields<'a> for Map<std::string::String, Value> {
    fn field(&mut self, key: &str, value: Value, _alloc: Alloc<'a>) {
        drop(self.insert(key.to_owned(), value));
    }
}

pub(crate) trait ToValue<A: core::alloc::Allocator + Clone> {
    fn to_value(&self, alloc: A) -> Value;
}

impl<'a> ToValue<Alloc<'a>> for str {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value {
        Value::String(self.to_owned())
    }
}
impl<'a> ToValue<Alloc<'a>> for bool {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value { Value::Bool(*self) }
}
impl<'a> ToValue<Alloc<'a>> for u8 {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value { Value::Number((*self).into()) }
}
impl<'a> ToValue<Alloc<'a>> for u32 {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value { Value::Number((*self).into()) }
}
impl<'a> ToValue<Alloc<'a>> for u64 {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value { Value::Number((*self).into()) }
}
impl<'a> ToValue<Alloc<'a>> for usize {
    fn to_value(&self, _alloc: Alloc<'a>) -> Value {
        Value::Number(blaze_own::blaze_int::Cast::<usize, u64>::widen(*self).into())
    }
}
impl<'a, T: ToValue<Alloc<'a>>> ToValue<Alloc<'a>> for [T] {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut values = std::vec::Vec::with_capacity(self.len());
        for item in self { values.push(item.to_value(alloc)); }
        Value::Array(values)
    }
}

impl<'a> ToValue<Alloc<'a>> for Text<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        self.as_str().to_value(alloc)
    }
}

/// JSON is the only supported interchange format.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputFormat { Json }

impl OutputFormat {
    pub fn from_label(s: &str) -> Option<Self> {
        (s == "json").then_some(Self::Json)
    }
}

pub enum FormatError { Json(serde_json::Error) }

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self { Self::Json(error) => write!(f, "JSON format error: {error}") }
    }
}

impl fmt::Debug for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FormatError({self})")
    }
}

impl core::error::Error for FormatError {}

pub(crate) fn render_json(value: &Value) -> Result<std::string::String, serde_json::Error> {
    serde_json::to_string_pretty(value)
}

pub fn render_value<'a>(
    value: &Value,
    format: OutputFormat,
    _alloc: Alloc<'a>,
) -> Result<Text<'a>, FormatError> {
    let rendered = match format {
        OutputFormat::Json => render_json(value).map_err(FormatError::Json)?,
    };
    Ok(Text::from_str(&rendered))
}

/// Converts a [`SearchResult`] into a tabular [`Value`] (`hits` + `sections` union-schema tables).
pub fn search_result_to_value<'a>(res: &SearchResult<'_>, alloc: Alloc<'a>) -> Value {
    let mut root = Map::with_capacity(8);
    root.field("query", res.query.as_str().to_value(alloc), alloc);
    root.field("budget_tokens", res.budget_tokens.to_value(alloc), alloc);
    root.field("used_tokens", res.used_tokens.to_value(alloc), alloc);
    root.field("total_candidates", res.total_candidates.to_value(alloc), alloc);
    root.field("omitted", res.omitted.to_value(alloc), alloc);
    root.field("kb_stale_omitted", res.kb_stale_omitted.to_value(alloc), alloc);

    root.field("hits", res.hits.as_slice().to_value(alloc), alloc);

    if !res.sections.is_empty() {
        root.field("sections", res.sections.as_slice().to_value(alloc), alloc);
    }

    Value::Object(root)
}

/// Converts the Level-0 Domain Map into a tabular [`Value`].
pub fn domain_map_to_value<'a>(
    domains: &[DomainSummary<'_>],
    total_crates: usize,
    total_docs: usize,
    total_notes: usize,
    total_edges: usize,
    kb: KbSummary,
    alloc: Alloc<'a>,
) -> Value {
    let mut root = Map::with_capacity(7);
    root.field("reality_ptr", "agents/LIVE_REALITY.md".to_value(alloc), alloc);
    root.field("crates", total_crates.to_value(alloc), alloc);
    root.field("docs", total_docs.to_value(alloc), alloc);
    root.field("notes", total_notes.to_value(alloc), alloc);
    root.field("edges", total_edges.to_value(alloc), alloc);

    let mut kb_map = Map::with_capacity(4);
    kb_map.field("fresh", kb.fresh.to_value(alloc), alloc);
    kb_map.field("stale", kb.stale.to_value(alloc), alloc);
    kb_map.field("dead_ends", kb.dead_ends.to_value(alloc), alloc);
    kb_map.field("baselines", kb.baselines.to_value(alloc), alloc);
    root.field("kb", Value::Object(kb_map), alloc);

    root.field("domains", domains.to_value(alloc), alloc);
    Value::Object(root)
}

/// Converts a document [`OutlineReport`] into a tabular [`Value`].
pub fn outline_to_value<'a>(report: &OutlineReport<'_>, alloc: Alloc<'a>) -> Value {
    let mut root = Map::with_capacity(7);
    root.field("path", report.path.as_str().to_value(alloc), alloc);
    root.field("status", report.status.as_str().to_value(alloc), alloc);
    if let Some(date) = &report.date {
        root.field("date", date.as_str().to_value(alloc), alloc);
    }
    root.field("title", report.title.as_str().to_value(alloc), alloc);
    root.field("summary", report.summary.as_str().to_value(alloc), alloc);
    root.field("lines", report.line_count.to_value(alloc), alloc);

    root.field("headings", report.headings.as_slice().to_value(alloc), alloc);
    Value::Object(root)
}

/// Converts an [`AreaReport`] into a tabular [`Value`].
pub fn area_to_value<'a>(report: &AreaReport<'_>, alloc: Alloc<'a>) -> Value {
    let mut root = Map::with_capacity(11);
    root.field("target", report.target.as_str().to_value(alloc), alloc);
    root.field("domain", report.domain.as_str().to_value(alloc), alloc);

    if report.found_crate {
        if let Some(name) = &report.crate_name {
            root.field("crate", name.as_str().to_value(alloc), alloc);
        }
        if let Some(st) = &report.status {
            root.field("status", st.as_str().to_value(alloc), alloc);
        }
        if let Some(ptr) = &report.ptr {
            root.field("ptr", ptr.as_str().to_value(alloc), alloc);
        }
        if let Some(sum) = &report.summary {
            root.field("summary", sum.as_str().to_value(alloc), alloc);
        }
        root.field("deps", report.deps.as_slice().to_value(alloc), alloc);
        root.field("dependents", report.dependents.as_slice().to_value(alloc), alloc);

        root.field("exports", report.exports.as_slice().to_value(alloc), alloc);
    }

    root.field("design_docs", report.design_docs.as_slice().to_value(alloc), alloc);

    root.field("kb", report.kb.as_slice().to_value(alloc), alloc);
    root.field("kb_stale_omitted", report.kb_stale_omitted.to_value(alloc), alloc);

    Value::Object(root)
}

/// Converts [`IndexStats`] plus cache path/size/elapsed timing into a [`Value`].
pub fn index_stats_to_value<'a>(
    stats: IndexStats,
    cache_path: &str,
    cache_bytes: usize,
    elapsed_ms: f64,
    alloc: Alloc<'a>,
) -> Value {
    let mut root = Map::with_capacity(11);
    root.field("cache", cache_path.to_value(alloc), alloc);
    root.field("cache_bytes", cache_bytes.to_value(alloc), alloc);
    root.field("elapsed_ms", Value::from(crate::math::round3(elapsed_ms)), alloc);
    root.field("domains", stats.total_domains.to_value(alloc), alloc);
    root.field("crates", stats.total_crates.to_value(alloc), alloc);
    root.field("docs", stats.total_docs.to_value(alloc), alloc);
    root.field("notes", stats.total_notes.to_value(alloc), alloc);
    root.field("edges", stats.total_edges.to_value(alloc), alloc);
    root.field("reused", stats.reused.to_value(alloc), alloc);
    root.field("reindexed", stats.reindexed.to_value(alloc), alloc);
    root.field("removed", stats.removed.to_value(alloc), alloc);
    Value::Object(root)
}

impl<'a> ToValue<Alloc<'a>> for SectionHit<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(4);
        row.field("status", self.doc_status.as_str().to_value(alloc), alloc);
        row.field("score", Value::from(self.score), alloc);
        row.field("heading", self.heading.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for SearchHit<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(9);
        row.field("rank", self.rank.to_value(alloc), alloc);
        row.field("kind", self.kind.as_str().to_value(alloc), alloc);
        row.field("status", self.status.as_str().to_value(alloc), alloc);
        row.field("score", Value::from(self.score), alloc);
        row.field("match", self.match_source.as_str().to_value(alloc), alloc);
        row.field("id", self.id.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        row.field("summary", self.summary.as_str().to_value(alloc), alloc);
        if let Some(via) = &self.via {
            row.field("via", via.as_str().to_value(alloc), alloc);
        }
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for AreaNote<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(5);
        row.field("kind", self.kind.as_str().to_value(alloc), alloc);
        row.field("id", self.note_id.as_str().to_value(alloc), alloc);
        row.field("state", self.state.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        row.field("summary", self.summary.as_str().to_value(alloc), alloc);
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for DomainSummary<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(10);
        row.field("domain", self.domain.as_str().to_value(alloc), alloc);
        row.field("crates", self.crate_count.to_value(alloc), alloc);
        row.field("live", self.live_crates.to_value(alloc), alloc);
        row.field("parked", self.parked_crates.to_value(alloc), alloc);
        row.field("exp", self.experimental_crates.to_value(alloc), alloc);
        row.field("docs", self.doc_count.to_value(alloc), alloc);
        row.field("notes", self.note_count.to_value(alloc), alloc);
        row.field("kb_fresh", self.kb_fresh.to_value(alloc), alloc);
        row.field("key_crates", self.key_crates.as_slice().to_value(alloc), alloc);
        row.field("key_docs", self.key_docs.as_slice().to_value(alloc), alloc);
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for OutlineEntry<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(4);
        row.field("level", self.level.to_value(alloc), alloc);
        row.field("heading", self.heading.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        row.field("lines", self.lines.to_value(alloc), alloc);
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for AreaExport<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(4);
        row.field("kind", self.kind.as_str().to_value(alloc), alloc);
        row.field("name", self.name.as_str().to_value(alloc), alloc);
        row.field("signature", self.signature.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        Value::Object(row)
    }
}

impl<'a> ToValue<Alloc<'a>> for AreaDoc<'_> {
    fn to_value(&self, alloc: Alloc<'a>) -> Value {
        let mut row = Map::with_capacity(5);
        row.field("status", self.status.as_str().to_value(alloc), alloc);
        row.field("rel", self.relation.as_str().to_value(alloc), alloc);
        row.field("title", self.title.as_str().to_value(alloc), alloc);
        row.field("ptr", self.ptr.as_str().to_value(alloc), alloc);
        Value::Object(row)
    }
}
