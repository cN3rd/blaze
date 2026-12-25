//! `blaze-ctx`: hierarchical 3-level repository context engine and hybrid search core.
//!
//! The indexing and retrieval library is independent of filesystem and process access.
//!
//! - **Level 0** ([`DomainSummary`]): grouped architectural domain map across crates, docs, and `agents/`.
//! - **Level 1** ([`CrateNode`], [`DocNode`], [`AgentNoteNode`]): unified concept nodes with status badges.
//! - **Level 2** ([`SlicePtr`]): exact `file#Lstart-Lend` pointers on headings, exports, and notes.
//! - **Hybrid Retrieval** ([`search`]): identifier-aware BM25 + character 3-gram overlap + optional
//!   dense [`EmbeddingStore`] cosine similarity + 1-hop typed concept graph expansion, packed into
//!   a strict token budget and rendered in compact LLM-first `blaze-tab` (or serde JSON).
//! - **Incremental Cache**: per-file BLAKE3 content hashes persisted in deterministic RFC 8949 CBOR.

#![forbid(unsafe_code)]

extern crate alloc;

use core::borrow::Borrow;
use core::cmp::Ordering;
use core::fmt;

use blaze_own::Alloc;
use blaze_own::cap::String;
use blaze_tool_rt::guarded::{Guarded, guard};
pub mod cache_wire;

/// Index text can move independently through maps, vectors and fallible decoders.
/// Keep its teardown attached so replacing a key or dropping a partial record
/// releases each buffer through its original allocator.
#[derive(PartialEq, Eq)]
pub struct Text<'a>(Guarded<'a, String>);

impl<'a> Text<'a> {
    pub fn new() -> Self {
        Self(guard(String::new(), Alloc::global()))
    }

    pub fn from_str(text: &str) -> Self {
        Self(guard(String::from(text), Alloc::global()))
    }

    pub fn formatted(args: fmt::Arguments<'_>) -> Self {
        Self(guard(format!("{args}"), Alloc::global()))
    }

    pub fn as_str(&self) -> &str {
        self.0.0.as_str()
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.0.0.as_bytes()
    }

    pub fn len(&self) -> usize {
        self.as_str().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.0.is_empty()
    }

    pub fn push_str(&mut self, text: &str) {
        self.0.0.push_str(text);
    }

    fn push(&mut self, ch: char) {
        self.0.0.push(ch);
    }

    fn truncate(&mut self, len: usize) {
        self.0.0.truncate(len);
    }
}

impl Borrow<str> for Text<'_> {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl Ord for Text<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialOrd for Text<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Text<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

pub mod embed;
pub mod format;
pub mod graph;
mod math;
pub mod search;
mod source;
pub mod tree;

#[cfg(test)]
mod tests;

pub use embed::{EmbedError, EmbeddingStore, cosine_similarity};
pub use format::{
    FormatError, OutputFormat, area_to_value, domain_map_to_value, index_stats_to_value, outline_to_value,
    render_value, search_result_to_value,
};
pub use graph::{EdgeKind, ExpandedNeighbor, GraphEdge, expand_1hop};
pub use search::{
    AREA_KB_BUDGET_TOKENS, AREA_KB_MAX_ENTRIES, AreaDoc, AreaExport, AreaNote, AreaOpts, AreaReport,
    DEFAULT_BUDGET_TOKENS, DEFAULT_MAX_HITS, HybridWeights, NodeKind, OutlineEntry, OutlineReport,
    QUERY_KB_BUDGET_PCT, QUERY_KB_MAX_ENTRIES, QueryOpts, SearchError, SearchHit, SearchResult, SectionHit,
    area_report, doc_outline, estimate_tokens, extract_trigrams, search, tokenize,
};
pub use tree::{
    AgentNoteNode, CacheError, CrateNode, CrateSnapshot, CrateStatus, CtxIndex, DocNode, DocStatus, DomainSummary,
    ExportItem, FileSnapshot, HeadingSlice, IndexStats, KbSummary, NoteKind, RepoSnapshot, SCHEMA_VERSION, SlicePtr,
    classify_domain, collect_kb_anchor_paths, format_slice_ptr,
};
