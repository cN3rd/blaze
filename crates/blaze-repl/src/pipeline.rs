//! Typed relational pipeline AST, parser, evaluator, and orthogonal `.blzrepl` session persistence.
//!
//! Enables LLM-first & human-friendly typed relational workflows directly in `blaze repl`,
//! `blaze eval --session <name>`, and `blaze_eval` MCP:
//!
//! ```text
//! crates
//!   .rdeps("blaze-flow")
//!   .where(|c| !c.is_proc_macro)
//!   .build(.{ emit: Precompiled, profile: Release })
//!   .test(.{ filter: "dst" })
//! ```
//!
//! Full Datalog expressive power via `fixpoint(seed, |s| step)`, `reachable_from(seed, edge)`,
//! `.sccs()`, `.cycles()`, `.edges()`, and relational `Table` operations (`.where`, `.sort_by`,
//! `.take`, `.distinct`, `.project`, `.join`), all dispatching `.check`/`.build`/`.test` in **ONE
//! batched parallel invocation** (never N serial calls) and rendering compact `blaze-tab` on
//! non-TTY/MCP or clean aligned human tables on interactive TTY!
//!
//! Orthogonal persistence (`.blzrepl` v1, Rule 51 `outputs-are-records`):
//! - Persists pure values (`CrateSet`, `Table`, `Record`/`BuildSpec`, `Scalar`), interpreted
//!   REPL closures (`Ast { params, body_src, captures, using_caps }`), and relocatable compiled
//!   closures (`Compiled { code_id, env_bytes, base_offset, using_caps }`).
//! - Explicitly types ephemeral runtime handles (`EphemeralHandle`) as non-persistent so they
//!   never corrupt the `.blzrepl` file.

#![blaze::sans_io]

use core::alloc::Allocator;
use core::fmt;

use blaze_api::{
    BuildSpec, CfgMatrixMode, CheckSpec, EmitMode, LinkMode, LtoMode, Profile, TestSpec,
};
use blaze_data::{Cursor, Int, Map, ShapeError, Value};
use blaze_json::{
    Limits as JsonLimits, WriteOptions as JsonWriteOptions, read_in, to_string_in,
};
use blaze_own::cap::{BTreeMap, BTreeSet, CompactString, CompactVec};
use blaze_own::{Alloc, DropWith, LinearGuard, String as DataString, Vec as DataVec, replace_linear};

use crate::{MAX_PREALLOC, ReplEdition};
use crate::pipeline_data::{
    CellValue, CrateSet, OutputFormat, TableValue, WorkspaceCatalog, canonical_f64, cmp_i64_f64, edges_table,
    fixpoint_crates, glob_match, push_f64, push_i64, push_tab_text, reachable_from_edge,
    tarjan_sccs_table,
};
use crate::runs::{
    AbPairObs, AbRequest, DEFAULT_AB_SEED, KpiLedger, MAX_AB_PAIRS, RunTelemetry,
    analyze_ab_table, detect_changepoints_table, parse_kpis_table, parse_run_last_table,
    parse_run_spans_table, rank_bottlenecks_table,
};
use crate::syntax::{Tok, TokKind, TokenIter, has_outer_blaze_operator};

/// Magic header for versioned `.blzrepl` persistent session snapshots.
pub const SNAPSHOT_MAGIC: &str = "BLZREPL1";
/// Current `.blzrepl` schema version.
pub const SNAPSHOT_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Sans-IO Host Seam (capabilities injected at command edge, never ambient)
// ---------------------------------------------------------------------------

/// Result of one batched parallel action (`.check()`, `.build(...)`, or `.test(...)`).
#[blaze::linear]
pub struct ActionExecution {
    pub ok: bool,
    pub exit_code: i32,
    pub summary: CompactString,
    pub wall_ms: u64,
}

impl ActionExecution {
    pub fn ok_in(
        summary: &str,
        wall_ms: u64,
        alloc: Alloc<'_>,
    ) -> Self {
        Self {
            ok: true,
            exit_code: 0,
            summary: CompactString::from_str(summary, alloc),
            wall_ms,
        }
    }

    pub fn err_in(
        exit_code: i32,
        summary: &str,
        wall_ms: u64,
        alloc: Alloc<'_>,
    ) -> Self {
        Self {
            ok: false,
            exit_code,
            summary: CompactString::from_str(summary, alloc),
            wall_ms,
        }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.summary.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for ActionExecution {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Grouping mode for `store.usage(.{ by: ... })` and `blaze store --by ...`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StoreUsageBy {
    /// Top-level `$BLAZE_HOME` buckets (`store`, `bin`, `cache`, `repl`, ...) with `store/`
    /// expanded internally by semantic record kind (`CodeRecord`, `AIR`, `ZIR`, `Checked`, ...)
    /// and reclaimable bytes.
    #[default]
    Hybrid,
    /// Aggregate storage usage by semantic record kind across store segments and home buckets.
    Kind,
    /// Raw filesystem directory/file hierarchy under `$BLAZE_HOME`.
    Path,
    /// Group store, source, and PGO usage by crate or shelf bucket.
    Crate,
}

impl StoreUsageBy {
    /// Canonical lowercase CLI/wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Kind => "kind",
            Self::Path => "path",
            Self::Crate => "crate",
        }
    }

    /// Strict parser accepting canonical lowercase or PascalCase variant names.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "hybrid" | "Hybrid" => Some(Self::Hybrid),
            "kind" | "Kind" => Some(Self::Kind),
            "path" | "Path" => Some(Self::Path),
            "crate" | "Crate" => Some(Self::Crate),
            _ => None,
        }
    }
}

/// Typed options for `store.usage(...)` in `blaze repl` / `blaze eval` / `blaze mcp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StoreUsageQuery {
    /// Maximum tree expansion depth (default: 2).
    pub depth: usize,
    /// Maximum visible rows before folding small entries into `(other)` (default: 24).
    pub top: usize,
    /// Grouping mode (default: [`StoreUsageBy::Hybrid`]).
    pub by: StoreUsageBy,
}

impl Default for StoreUsageQuery {
    fn default() -> Self {
        Self { depth: 2, top: 24, by: StoreUsageBy::Hybrid }
    }
}

/// Sans-IO execution host invoked by pipeline `.changed(...)`, `.check(...)`, `.build(...)`,
/// `.test(...)`, and `store.usage(...)`.
pub trait PipelineHost {
    /// Resolve changed workspace-relative file paths (or crate names) since `git_ref` (`None` =
    /// dirty working tree).
    fn changed_files(
        &mut self,
        git_ref: Option<&str>,
        alloc: Alloc<'_>,
    ) -> Result<CompactVec<CompactString>, CompactString>;

    /// Execute ONE parallel batched `check` covering `spec.packages`.
    fn execute_check(
        &mut self,
        spec: &CheckSpec<Alloc<'_>>,
        alloc: Alloc<'_>,
    ) -> ActionExecution;

    /// Execute ONE parallel batched `build` covering `spec.packages`.
    fn execute_build(
        &mut self,
        spec: &BuildSpec<Alloc<'_>>,
        alloc: Alloc<'_>,
    ) -> ActionExecution;

    /// Execute ONE parallel batched `test` covering `spec.packages`.
    fn execute_test(
        &mut self,
        spec: &TestSpec<Alloc<'_>>,
        alloc: Alloc<'_>,
    ) -> ActionExecution;

    /// Inspect `$BLAZE_HOME` and store disk usage read-only, returning a typed [`TableValue`]
    /// (`path`, `kind`, `bytes`, `human`, `pct`, `records`, `reclaimable_bytes`), optionally
    /// carrying a pre-rendered `dust`-style TTY view when `format == OutputFormat::Tty`.
    fn store_usage(
        &mut self,
        query: &StoreUsageQuery,
        format: OutputFormat,
        alloc: Alloc<'_>,
    ) -> Result<TableValue, CompactString>;

    /// Load `.blaze/profile.txt`, `.blaze/start.txt`, and logical core count for `runs.last()`
    /// and `runs.spans()`.
    fn load_run_telemetry(
        &mut self,
        alloc: Alloc<'_>,
    ) -> Result<RunTelemetry, CompactString>;

    /// Load layered `tools/orc/kpis.tab` + `~/.blaze/orc/kpis.tab` for `runs.kpis(...)`.
    fn load_kpi_ledger(
        &mut self,
        alloc: Alloc<'_>,
    ) -> Result<KpiLedger, CompactString>;

    /// Execute randomized interleaved A/B pairs (`A, B, B, A, ...`) for `runs.ab(...)`, returning
    /// raw paired timing observations for pure sans-IO Bayes Factor `BF10` analysis.
    fn run_ab(
        &mut self,
        req: &AbRequest,
        alloc: Alloc<'_>,
    ) -> Result<CompactVec<AbPairObs>, CompactString>;
}

// ---------------------------------------------------------------------------
// First-class Pipeline Values & Orthogonal Closure Persistence
// ---------------------------------------------------------------------------

/// One key-value field in a structural record literal (`.{ emit: Precompiled, profile: Release }`).
#[blaze::linear]
pub struct RecordField {
    pub key: CompactString,
    pub value: PipelineValue,
}

impl RecordField {
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        self.clone_at(0, alloc)
    }

    fn clone_at(&self, depth: usize, alloc: Alloc<'_>) -> Self {
        Self { key: CompactString::from_str(self.key.as_str(), alloc), value: self.value.clone_at(depth, alloc) }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.key.free(alloc);
        self.value.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for RecordField {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Captured pure value saved alongside a persisted closure.
#[blaze::linear]
pub struct CapturedBinding {
    pub name: CompactString,
    pub value: PipelineValue,
}

impl CapturedBinding {
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        self.clone_at(0, alloc)
    }

    fn clone_at(&self, depth: usize, alloc: Alloc<'_>) -> Self {
        Self { name: CompactString::from_str(self.name.as_str(), alloc), value: self.value.clone_at(depth, alloc) }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.name.free(alloc);
        self.value.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for CapturedBinding {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Relocatable compiled closure image persisted in `.blzrepl` (`CodeId` + base-relative
/// `env_bytes` + `using` capability descriptors kept strictly separate from ephemeral OS handles).
#[blaze::linear]
pub struct CompiledClosureRef {
    /// Content-addressed 32-byte `CodeId` of the compiled closure body in the Blaze store.
    pub code_id: [u8; 32],
    /// Relocatable captured environment bytes (base-relative offsets, zero raw host pointers).
    pub env_bytes: CompactVec<u8>,
    /// Base-relative entry offset within the `CodeId` slice.
    pub base_offset: u64,
    /// Declared `using` capability descriptors (e.g. `"fs:ro"`, `"clock"`) re-bound on resume.
    pub using_caps: CompactVec<CompactString>,
}

impl CompiledClosureRef {
    pub fn new_in(
        code_id: [u8; 32],
        env_bytes: &[u8],
        base_offset: u64,
        using_caps: &[&str],
        alloc: Alloc<'_>,
    ) -> Self {
        let bytes = CompactVec::from_slice(env_bytes, alloc);
        let mut caps = CompactVec::with_capacity(using_caps.len().min(MAX_PREALLOC), alloc);
        for &c in using_caps {
            caps.push(CompactString::from_str(c, alloc), alloc);
        }
        Self { code_id, env_bytes: bytes, base_offset, using_caps: caps }
    }

    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        let env_bytes = self.env_bytes.clone_in(alloc);
        let mut using_caps = CompactVec::with_capacity(self.using_caps.len().min(MAX_PREALLOC), alloc);
        for c in self.using_caps.iter() {
            using_caps.push(CompactString::from_str(c.as_str(), alloc), alloc);
        }
        Self { code_id: self.code_id, env_bytes, base_offset: self.base_offset, using_caps }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.env_bytes.free(alloc);
        self.using_caps.drop_with_alloc_elems(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for CompiledClosureRef {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Persistable closure value: interpreted AST lambda (with captured pure values + `using_caps`)
/// and/or relocatable compiled closure `(CodeId, env_bytes, base_offset, using_caps)`.
#[blaze::linear]
pub struct PersistedClosure {
    pub params: CompactVec<CompactString>,
    pub body_src: CompactString,
    pub captures: CompactVec<CapturedBinding>,
    pub using_caps: CompactVec<CompactString>,
    pub compiled: Option<CompiledClosureRef>,
}

impl PersistedClosure {
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        self.clone_at(0, alloc)
    }

    fn clone_at(&self, depth: usize, alloc: Alloc<'_>) -> Self {
        let mut params = CompactVec::with_capacity(self.params.len().min(MAX_PREALLOC), alloc);
        for p in self.params.iter() {
            params.push(CompactString::from_str(p.as_str(), alloc), alloc);
        }
        let mut captures = CompactVec::with_capacity(self.captures.len().min(MAX_PREALLOC), alloc);
        for c in self.captures.iter() {
            captures.push(c.clone_at(depth + 1, alloc), alloc);
        }
        let mut using_caps = CompactVec::with_capacity(self.using_caps.len().min(MAX_PREALLOC), alloc);
        for u in self.using_caps.iter() {
            using_caps.push(CompactString::from_str(u.as_str(), alloc), alloc);
        }
        Self {
            params,
            body_src: CompactString::from_str(self.body_src.as_str(), alloc),
            captures,
            using_caps,
            compiled: self.compiled.as_ref().map(|c| c.clone_in(alloc)),
        }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.params.drop_with_alloc_elems(alloc);
        self.body_src.free(alloc);
        self.captures.drop_with_alloc_elems(alloc);
        self.using_caps.drop_with_alloc_elems(alloc);
        self.compiled.drop_with(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PersistedClosure {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// First-class value inside `PipelineEnv` (zero stored allocator).
#[blaze::linear]
pub enum PipelineValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(CompactString),
    List(CompactVec<PipelineValue>),
    /// Structural record `.{ k: v, ... }` or typed `BuildSpec`/`TestSpec`/`CheckSpec` map.
    Record {
        type_tag: Option<CompactString>,
        fields: CompactVec<RecordField>,
    },
    /// Selected workspace crate set in deterministic topological order.
    CrateSet(CrateSet),
    /// Structured columnar table (`blaze-tab` / aligned TTY).
    Table(TableValue),
    /// Persistable closure (AST + optional relocatable `CompiledClosureRef`).
    Closure(PersistedClosure),
    /// Explicitly non-persistent live OS/runtime handle (e.g. in-flight build job, socket, fd).
    /// Skipped cleanly when writing `.blzrepl` so ephemeral handles NEVER corrupt persistence.
    EphemeralHandle {
        kind: CompactString,
        label: CompactString,
    },
}

impl PipelineValue {
    /// Whether this value can be orthogonally persisted into `.blzrepl`.
    pub fn is_persistent(&self) -> bool {
        self.persistent_at(0)
    }

    fn persistent_at(&self, depth: usize) -> bool {
        if depth >= MAX_PIPELINE_DEPTH {
            return false;
        }
        match self {
            Self::EphemeralHandle { .. } => false,
            Self::List(items) => items.iter().all(|item| item.persistent_at(depth + 1)),
            Self::Record { fields, .. } => fields.iter().all(|f| f.value.persistent_at(depth + 1)),
            Self::Closure(cl) => cl.captures.iter().all(|c| c.value.persistent_at(depth + 1)),
            // JSON has no non-finite numbers. Skip the whole binding and count it
            // in SnapshotSaveStats instead of restoring a fabricated zero.
            Self::Float(n) => n.is_finite(),
            Self::Table(table) => table.rows.iter().all(|row| {
                row.iter().all(|cell| !matches!(cell, CellValue::Float(n) if !n.is_finite()))
            }),
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Text(_)
            | Self::CrateSet(_) => true,
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "Null",
            Self::Bool(_) => "Bool",
            Self::Int(_) => "Int",
            Self::Float(_) => "Float",
            Self::Text(_) => "Text",
            Self::List(_) => "List",
            Self::Record { .. } => "Record",
            Self::CrateSet(_) => "CrateSet",
            Self::Table(_) => "Table",
            Self::Closure(_) => "Closure",
            Self::EphemeralHandle { .. } => "EphemeralHandle",
        }
    }

    /// Host-built values beyond the evaluator's depth limit get a non-persistable marker.
    pub fn clone_in(&self, alloc: Alloc<'_>) -> Self {
        self.clone_at(0, alloc)
    }

    fn clone_at(&self, depth: usize, alloc: Alloc<'_>) -> Self {
        if depth >= MAX_PIPELINE_DEPTH {
            return Self::EphemeralHandle {
                kind: CompactString::from_str("limit", alloc),
                label: CompactString::from_str("pipeline value depth exceeded", alloc),
            };
        }
        match self {
            Self::Null => Self::Null,
            Self::Bool(b) => Self::Bool(*b),
            Self::Int(n) => Self::Int(*n),
            Self::Float(n) => Self::Float(*n),
            Self::Text(s) => Self::Text(CompactString::from_str(s.as_str(), alloc)),
            Self::List(items) => {
                let mut out = CompactVec::with_capacity(items.len().min(MAX_PREALLOC), alloc);
                for item in items.iter() {
                    out.push(item.clone_at(depth + 1, alloc), alloc);
                }
                Self::List(out)
            }
            Self::Record { type_tag, fields } => {
                let mut out = CompactVec::with_capacity(fields.len().min(MAX_PREALLOC), alloc);
                for f in fields.iter() {
                    out.push(f.clone_at(depth + 1, alloc), alloc);
                }
                Self::Record {
                    type_tag: type_tag.as_ref().map(|t| CompactString::from_str(t.as_str(), alloc)),
                    fields: out,
                }
            }
            Self::CrateSet(cs) => Self::CrateSet(cs.clone_in(alloc)),
            Self::Table(tb) => Self::Table(tb.clone_in(alloc)),
            Self::Closure(cl) => Self::Closure(cl.clone_at(depth, alloc)),
            Self::EphemeralHandle { kind, label } => Self::EphemeralHandle {
                kind: CompactString::from_str(kind.as_str(), alloc),
                label: CompactString::from_str(label.as_str(), alloc),
            },
        }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        // A host can supply an arbitrarily deep tree, even on a rejected binding.
        // Retain at most one unfinished container per level.
        let mut parents = CompactVec::new();
        let mut current = Some(self);
        while let Some(value) = current {
            match value {
                Self::Null | Self::Bool(_) | Self::Int(_) | Self::Float(_) => {}
                Self::Text(s) => s.free(alloc),
                Self::List(mut items) => {
                    if let Some(child) = items.pop() {
                        parents.push(Self::List(items), alloc);
                        current = Some(child);
                        continue;
                    }
                    items.free(alloc);
                }
                Self::Record { type_tag, mut fields } => {
                    if let Some(field) = fields.pop() {
                        field.key.free(alloc);
                        parents.push(Self::Record { type_tag, fields }, alloc);
                        current = Some(field.value);
                        continue;
                    }
                    type_tag.drop_with(alloc);
                    fields.free(alloc);
                }
                Self::CrateSet(cs) => cs.free(alloc),
                Self::Table(tb) => tb.free(alloc),
                Self::Closure(mut cl) => {
                    if let Some(cap) = cl.captures.pop() {
                        cap.name.free(alloc);
                        parents.push(Self::Closure(cl), alloc);
                        current = Some(cap.value);
                        continue;
                    }
                    cl.free(alloc);
                }
                Self::EphemeralHandle { kind, label } => {
                    kind.free(alloc);
                    label.free(alloc);
                }
            }
            current = parents.pop();
        }
        parents.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PipelineValue {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// One named binding inside [`PipelineEnv`].
#[blaze::linear]
pub struct PipelineBinding {
    pub name: CompactString,
    pub value: PipelineValue,
}

impl PipelineBinding {
    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.name.free(alloc);
        self.value.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PipelineBinding {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

const MAX_PIPELINE_BINDINGS: usize = 1024;
// Leave room for the snapshot envelope, including a full-width turn and fingerprint.
const MAX_PIPELINE_BYTES: usize = crate::MAX_SESSION_FRAME_BYTES - 256;
const MAX_PIPELINE_DEPTH: usize = 24;

fn charge_bytes(remaining: &mut usize, bytes: usize) -> bool {
    if bytes > *remaining {
        return false;
    }
    *remaining -= bytes;
    true
}

// Account for JSON escaping before a persistent binding can make the session
// too large to reload. Ordinary UTF-8 occupies exactly its original byte length.
pub(crate) fn charge_text(s: &str, remaining: &mut usize) -> bool {
    if !charge_bytes(remaining, s.len()) {
        return false;
    }
    for b in s.bytes() {
        let extra = match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 1,
            0..=31 => 5,
            _ => 0,
        };
        if !charge_bytes(remaining, extra) {
            return false;
        }
    }
    true
}

fn charge_strings(items: &[CompactString], remaining: &mut usize) -> bool {
    items.iter().all(|s| {
        charge_bytes(remaining, core::mem::size_of::<CompactString>())
            && charge_text(s.as_str(), remaining)
    })
}

fn valid_binding_name(name: &str) -> bool {
    !name.is_empty() && !name.chars().any(char::is_control)
}

// Count owned payloads, including captures and tables, before retaining a new binding.
// The depth bound also applies across turns, where shallow syntax can wrap an old value.
fn charge_value(
    value: &PipelineValue,
    depth: usize,
    remaining: &mut usize,
    catalog: &WorkspaceCatalog,
    alloc: Alloc<'_>,
) -> bool {
    if depth >= MAX_PIPELINE_DEPTH || !charge_bytes(remaining, core::mem::size_of::<PipelineValue>().max(96)) {
        return false;
    }
    match value {
        PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_) | PipelineValue::Float(_) => true,
        PipelineValue::Text(s) => charge_text(s.as_str(), remaining),
        PipelineValue::List(items) => items.iter().all(|v| charge_value(v, depth + 1, remaining, catalog, alloc)),
        PipelineValue::Record { type_tag, fields } => {
            let mut keys = BTreeSet::new();
            let valid = type_tag.as_ref().map_or(true, |tag| charge_text(tag.as_str(), remaining))
                && fields.iter().all(|f| {
                    charge_bytes(remaining, 24) && charge_text(f.key.as_str(), remaining)
                        && keys.insert(f.key.as_str(), alloc)
                        && charge_value(&f.value, depth + 1, remaining, catalog, alloc)
                });
            keys.free(alloc);
            valid
        }
        PipelineValue::CrateSet(cs) => cs.indices().iter().all(|&idx| {
            catalog.get(idx).is_some_and(|krate| {
                charge_bytes(remaining, 8) && charge_text(krate.name.as_str(), remaining)
            })
        }),
        PipelineValue::Table(tb) => {
            // TAB and JSON materialize each column name once per row map.
            let keys = tb.columns.iter().fold(0usize, |n, col| n.saturating_add(col.len()));
            let mut names = BTreeSet::new();
            let valid = charge_bytes(remaining, keys.saturating_mul(tb.rows.len()))
                && charge_strings(tb.columns.as_slice(), remaining)
                && tb.columns.iter().all(|col| names.insert(col.as_str(), alloc))
                && charge_strings(tb.plan_steps.as_slice(), remaining)
                && tb.tty_view.as_ref().map_or(true, |s| charge_text(s.as_str(), remaining))
                && tb.rows.iter().all(|row| {
                    row.len() == tb.columns.len()
                        && charge_bytes(remaining, core::mem::size_of::<CompactVec<CellValue>>())
                        && charge_bytes(remaining, row.len().saturating_mul(core::mem::size_of::<CellValue>().max(32)))
                        && row.iter().all(|cell| match cell {
                            CellValue::Null | CellValue::Bool(_) | CellValue::Int(_) | CellValue::Float(_) => true,
                            CellValue::Text(s) => charge_text(s.as_str(), remaining),
                            CellValue::List(items) => charge_strings(items.as_slice(), remaining),
                        })
                });
            names.free(alloc);
            valid
        }
        PipelineValue::Closure(cl) => {
            let mut names = BTreeSet::new();
            let valid = charge_text(cl.body_src.as_str(), remaining)
                && crate::validate_session_code(cl.body_src.as_str()).is_ok()
                && charge_strings(cl.params.as_slice(), remaining)
                && cl.params.iter().all(|p| {
                    valid_binding_name(p.as_str()) && (names.insert(p.as_str(), alloc) || p.as_str() == "_")
                })
                && charge_strings(cl.using_caps.as_slice(), remaining)
                && cl.using_caps.iter().all(|u| valid_binding_name(u.as_str()))
                && cl.compiled.as_ref().map_or(true, |c| {
                    charge_bytes(remaining, 192) && charge_bytes(remaining, c.env_bytes.len().saturating_mul(2))
                        && charge_strings(c.using_caps.as_slice(), remaining)
                        && c.using_caps.iter().all(|u| valid_binding_name(u.as_str()))
                })
                && cl.captures.iter().all(|cap| {
                    charge_bytes(remaining, 24) && charge_text(cap.name.as_str(), remaining)
                        && valid_binding_name(cap.name.as_str())
                        && names.insert(cap.name.as_str(), alloc)
                        && charge_value(&cap.value, depth + 1, remaining, catalog, alloc)
                });
            names.free(alloc);
            valid
        }
        PipelineValue::EphemeralHandle { kind, label } => {
            charge_bytes(remaining, kind.len()) && charge_bytes(remaining, label.len())
        }
    }
}

fn charge_binding(
    name: &str,
    value: &PipelineValue,
    remaining: &mut usize,
    catalog: &WorkspaceCatalog,
    alloc: Alloc<'_>,
) -> bool {
    charge_bytes(remaining, 24)
        && charge_text(name, remaining)
        && valid_binding_name(name)
        && charge_value(value, 0, remaining, catalog, alloc)
}

/// Stateful cross-turn bindings for relational REPL pipelines (zero stored allocator).
#[blaze::linear]
pub struct PipelineEnv {
    bindings: CompactVec<PipelineBinding>,
}

impl PipelineEnv {
    fn fits_binding(&self, name: &str, value: &PipelineValue, catalog: &WorkspaceCatalog, alloc: Alloc<'_>) -> bool {
        let mut remaining = MAX_PIPELINE_BYTES;
        charge_binding(name, value, &mut remaining, catalog, alloc) && self.bindings.iter().all(|b| {
            b.name.as_str() == name || charge_binding(b.name.as_str(), &b.value, &mut remaining, catalog, alloc)
        })
    }

    pub const fn new() -> Self {
        Self { bindings: CompactVec::new() }
    }

    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    pub fn bindings(&self) -> &[PipelineBinding] {
        self.bindings.as_slice()
    }

    pub fn get(&self, name: &str) -> Option<&PipelineValue> {
        self.bindings
            .iter()
            .find(|b| b.name.as_str() == name)
            .map(|b| &b.value)
    }

    pub fn set(
        &mut self,
        name: &str,
        value: PipelineValue,
        alloc: Alloc<'_>,
    ) {
        if let Some(slot) = self.bindings.as_mut_slice().iter_mut().find(|b| b.name.as_str() == name) {
            let entry = PipelineBinding { name: CompactString::from_str(name, alloc), value };
            let old = replace_linear(slot, entry);
            old.free(alloc);
        } else {
            self.bindings.push(
                PipelineBinding { name: CompactString::from_str(name, alloc), value },
                alloc,
            );
        }
    }

    pub fn clear(&mut self, alloc: Alloc<'_>) {
        while let Some(b) = self.bindings.pop() {
            b.free(alloc);
        }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.bindings.drop_with_alloc_elems(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PipelineEnv {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Typed pipeline error (zero stored allocator).
#[blaze::linear]
pub struct PipelineError {
    pub message: CompactString,
}

impl PipelineError {
    pub fn new_in(msg: &str, alloc: Alloc<'_>) -> Self {
        Self { message: CompactString::from_str(msg, alloc) }
    }

    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.message.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PipelineError {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message.as_str())
    }
}

impl fmt::Debug for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PipelineError").field(&self.message.as_str()).finish()
    }
}

/// Outcome of evaluating one pipeline turn.
#[blaze::linear]
pub struct PipelineOutcome {
    pub ok: bool,
    pub rendered: CompactString,
    pub actions_dispatched: u32,
    pub bound_name: Option<CompactString>,
}

impl PipelineOutcome {
    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.rendered.free(alloc);
        self.bound_name.drop_with(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for PipelineOutcome {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

impl fmt::Debug for PipelineOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineOutcome")
            .field("ok", &self.ok)
            .field("rendered", &self.rendered.as_str())
            .field("actions_dispatched", &self.actions_dispatched)
            .field("bound_name", &self.bound_name.as_ref().map(|s| s.as_str()))
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Pipeline detection
// ---------------------------------------------------------------------------

/// Return `true` when `raw` should be evaluated by the typed relational pipeline engine rather
/// than compiled as a standalone Rust JIT cell.
pub fn is_pipeline_snippet(
    raw: &str,
    env: &PipelineEnv,
    _alloc: Alloc<'_>,
) -> bool {
    // Detection runs before staging limits. Check the prefix first and keep
    // malformed nested `let` chains off both the stack and the heap.
    let mut toks = TokenIter::new(raw).peekable();
    let mut rhs = false;
    while let Some(first) = toks.next() {
        if rhs && first.kind == TokKind::Punct {
            return first.text == "|" || (first.text == "." && toks.next().is_some_and(|t| t.text == "{"));
        }
        if first.kind != TokKind::Ident {
            return false;
        }
        if first.text != "let" {
            let pipeline = matches!(first.text, "crates" | "edges" | "fixpoint" | "reachable_from")
                || (rhs && matches!(first.text, "BuildSpec" | "TestSpec" | "CheckSpec"))
                || (matches!(first.text, "store" | "runs")
                    && toks.peek().is_some_and(|t| t.kind == TokKind::Punct && t.text == "."))
                || env.get(first.text).is_some();
            // A Rust binding can have the same name as a relational source.
            return pipeline && !has_outer_blaze_operator(toks);
        }
        if !toks.any(|t| t.kind == TokKind::Punct && t.text == "=") {
            return false;
        }
        rhs = true;
    }
    false
}

fn pipeline_tokens<'s>(
    src: &'s str,
    alloc: Alloc<'_>,
) -> Result<CompactVec<Tok<'s>>, PipelineError> {
    const MAX_TOKENS: usize = 65_536;
    // Closure bodies are captured as source and evaluated later. Reject incomplete
    // input before it can replace a binding or dispatch an earlier action.
    let mut toks = CompactVec::new();
    let mut open = CompactVec::new();
    let mut tokens = TokenIter::new(src);
    for tok in tokens.by_ref() {
        if toks.len() == MAX_TOKENS {
            open.free(alloc);
            toks.free(alloc);
            return Err(PipelineError::new_in("pipeline token limit exceeded", alloc));
        }
        match tok.kind {
            TokKind::OpenDelim => open.push(tok.text, alloc),
            TokKind::CloseDelim => {
                if !matches!(
                    (open.pop(), tok.text),
                    (Some("("), ")") | (Some("["), "]") | (Some("{"), "}")
                ) {
                    open.free(alloc);
                    toks.free(alloc);
                    return Err(PipelineError::new_in("mismatched pipeline delimiter", alloc));
                }
            }
            TokKind::Ident | TokKind::Literal | TokKind::Punct => {}
        }
        toks.push(tok, alloc);
    }
    let complete = open.is_empty();
    open.free(alloc);
    if tokens.unterminated() {
        toks.free(alloc);
        return Err(PipelineError::new_in("unterminated pipeline literal or comment", alloc));
    }
    if !complete {
        toks.free(alloc);
        return Err(PipelineError::new_in("unclosed pipeline delimiter", alloc));
    }
    Ok(toks)
}

// ---------------------------------------------------------------------------
// Token-based recursive-descent pipeline parser & evaluator
// ---------------------------------------------------------------------------

struct Parser<'s, 't> {
    src: &'s str,
    toks: &'t [Tok<'s>],
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<Parser<'_, '_>>() == 32);

impl<'s, 't> Parser<'s, 't> {
    const fn new(src: &'s str, toks: &'t [Tok<'s>]) -> Self {
        Self { src, toks }
    }

    fn peek(&self) -> Option<Tok<'s>> {
        self.toks.first().copied()
    }

    fn bump(&mut self) -> Option<Tok<'s>> {
        let (&token, rest) = self.toks.split_first()?;
        self.toks = rest;
        Some(token)
    }

    fn eat_punct(&mut self, p: &str) -> bool {
        if self.peek().is_some_and(|t| (t.kind == TokKind::Punct || t.kind == TokKind::OpenDelim || t.kind == TokKind::CloseDelim) && t.text == p) {
            self.bump().is_some()
        } else {
            false
        }
    }

    fn expect_delim(
        &mut self,
        d: &str,
        alloc: Alloc<'_>,
    ) -> Result<(), PipelineError> {
        if self.eat_punct(d) {
            Ok(())
        } else {
            let mut msg = CompactString::from_str("expected `", alloc);
            msg.push_str(d, alloc);
            msg.push('`', alloc);
            if let Some(got) = self.peek() {
                msg.push_str(", found `", alloc);
                msg.push_str(got.text, alloc);
                msg.push('`', alloc);
            }
            Err(PipelineError { message: msg })
        }
    }
}

/// Evaluate one typed relational pipeline turn (`let x = ...;` or pipeline expression),
/// dispatching any `.check()` / `.build(...)` / `.test(...)` actions in ONE batched parallel
/// invocation per step and rendering in `format` (`Tab` for non-TTY/MCP, `Tty` for TTY).
pub fn eval_pipeline<H: PipelineHost>(
    raw: &str,
    catalog: &WorkspaceCatalog,
    env: &mut PipelineEnv,
    host: &mut H,
    format: OutputFormat,
    alloc: Alloc<'_>,
) -> Result<PipelineOutcome, PipelineError> {
    if raw.len() > crate::MAX_SESSION_FRAME_BYTES {
        return Err(PipelineError::new_in("pipeline source size limit exceeded", alloc));
    }
    let trimmed = raw.trim().trim_end_matches(';').trim();
    let toks = pipeline_tokens(trimmed, alloc)?;
    if toks.is_empty() {
        toks.free(alloc);
        return Ok(PipelineOutcome {
            ok: true,
            rendered: CompactString::new(),
            actions_dispatched: 0,
            bound_name: None,
        });
    }

    let mut parser = Parser::new(trimmed, toks.as_slice());

    // Optional `let [mut] <ident> = <expr>` binding.
    let bind_name: Option<&str> = if parser.peek().is_some_and(|t| t.kind == TokKind::Ident && t.text == "let") {
        let _ = parser.bump();
        if parser.peek().is_some_and(|t| t.kind == TokKind::Ident && t.text == "mut") {
            let _ = parser.bump();
        }
        let Some(id) = parser.bump().filter(|t| t.kind == TokKind::Ident) else {
            toks.free(alloc);
            return Err(PipelineError::new_in("expected identifier after `let`", alloc));
        };
        if !parser.eat_punct("=") {
            toks.free(alloc);
            return Err(PipelineError::new_in("expected `=` in `let` binding", alloc));
        }
        Some(id.text)
    } else {
        None
    };

    if let Some(name) = bind_name {
        if env.len() >= MAX_PIPELINE_BINDINGS && env.get(name).is_none() {
            toks.free(alloc);
            return Err(PipelineError::new_in("pipeline binding count limit exceeded", alloc));
        }
    }
    let mut action_log: CompactVec<ActionLogRow> = CompactVec::new();

    let mut ctx = EvalCtx {
        catalog,
        env,
        host,
        format,
        locals: CompactVec::new(),
        action_log: &mut action_log,
        in_pure_callback: false,
        short_circuit_skip: false,
        depth: 0,
        remaining: 64 * 1024 * 1024,
    };

    let val_res = eval_expr(&mut parser, &mut ctx, alloc);
    let all_actions_ok = ctx.all_actions_ok();
    ctx.locals.drop_with_alloc_elems(alloc);

    let trailing = parser.peek();
    let bind_owned = bind_name.filter(|_| all_actions_ok).map(|s| CompactString::from_str(s, alloc));
    toks.free(alloc);

    let val = match val_res {
        Ok(v) => v,
        Err(err) => {
            bind_owned.drop_with(alloc);
            action_log.drop_with_alloc_elems(alloc);
            return Err(err);
        }
    };

    if let Some(extra) = trailing {
        let mut msg = CompactString::from_str("unexpected trailing token `", alloc);
        msg.push_str(extra.text, alloc);
        msg.push('`', alloc);
        val.free(alloc);
        bind_owned.drop_with(alloc);
        action_log.drop_with_alloc_elems(alloc);
        return Err(PipelineError { message: msg });
    }

    if let Some(name) = bind_name.filter(|_| all_actions_ok) {
        if !env.fits_binding(name, &val, catalog, alloc) {
            val.free(alloc);
            bind_owned.drop_with(alloc);
            action_log.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in("pipeline binding size or depth limit exceeded", alloc));
        }
    }

    let (rendered, actions_dispatched) = if !action_log.is_empty() {
        let (tbl, dispatched) = build_action_report_table(action_log.as_slice(), alloc);
        let out = tbl.render_in(format, alloc);
        tbl.free(alloc);
        (out, dispatched)
    } else {
        (render_pipeline_value(&val, catalog, format, alloc), 0)
    };
    action_log.drop_with_alloc_elems(alloc);

    if let Some(ref bname) = bind_owned {
        env.set(bname.as_str(), val, alloc);
    } else {
        val.free(alloc);
    }

    Ok(PipelineOutcome {
        ok: all_actions_ok,
        rendered,
        actions_dispatched,
        bound_name: bind_owned,
    })
}

#[derive(Clone, Copy)]
enum ActionKind {
    Check,
    Build,
    Test,
}

#[blaze::linear]
struct ActionLogRow {
    mode: CompactString,
    summary: CompactString,
    wall_ms: u64,
    // Skipped batches have neither a host verdict nor an exit code.
    result: Option<(bool, i32)>,
    crates_count: u16,
    action: ActionKind,
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<ActionLogRow>() == 56);

impl ActionLogRow {
    #[blaze::consumes]
    fn free(self, alloc: Alloc<'_>) {
        self.mode.free(alloc);
        self.summary.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for ActionLogRow {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

fn build_action_report_table(
    log: &[ActionLogRow],
    alloc: Alloc<'_>,
) -> (TableValue, u32) {
    let cols = ["action", "status", "crates", "mode", "wall_ms", "summary", "exit_code"];
    let mut columns = CompactVec::with_capacity(cols.len().min(MAX_PREALLOC), alloc);
    for c in cols {
        columns.push(CompactString::from_str(c, alloc), alloc);
    }
    let mut rows = CompactVec::with_capacity(log.len().min(MAX_PREALLOC), alloc);
    let mut dispatched = 0u32;
    for entry in log {
        let action = match entry.action {
            ActionKind::Check => "check",
            ActionKind::Build => "build",
            ActionKind::Test => "test",
        };
        let (status, exit_code) = match entry.result {
            Some((ok, code)) => {
                dispatched += 1;
                (if ok { "ok" } else { "failed" }, CellValue::Int(i64::from(code)))
            }
            None => ("skipped", CellValue::Null),
        };
        let mut row = CompactVec::with_capacity(cols.len().min(MAX_PREALLOC), alloc);
        row.push(CellValue::Text(CompactString::from_str(action, alloc)), alloc);
        row.push(CellValue::Text(CompactString::from_str(status, alloc)), alloc);
        row.push(CellValue::Int(i64::from(entry.crates_count)), alloc);
        row.push(CellValue::Text(CompactString::from_str(entry.mode.as_str(), alloc)), alloc);
        row.push(CellValue::Int(i64::try_from(entry.wall_ms).unwrap_or(i64::MAX)), alloc);
        row.push(CellValue::Text(CompactString::from_str(entry.summary.as_str(), alloc)), alloc);
        row.push(exit_code, alloc);
        rows.push(row, alloc);
    }
    (TableValue::new(columns, rows), dispatched)
}

// Text at the document root may itself be an explicitly rendered .to_json(),
// .to_tab() or .explain() result. Inside a container it must be a single Tab token.
fn render_tab_member(
    value: &PipelineValue,
    catalog: &WorkspaceCatalog,
    depth: usize,
    alloc: Alloc<'_>,
) -> CompactString {
    if depth >= MAX_PIPELINE_DEPTH {
        return CompactString::from_str("\"pipeline value depth exceeded\"", alloc);
    }
    if let PipelineValue::Text(s) = value {
        let mut text = CompactString::new();
        push_tab_text(&mut text, s.as_str(), alloc);
        return text;
    }
    // A type prefix is display syntax. A nested record occupies one Tab map.
    if let PipelineValue::Record { fields, .. } = value {
        return render_record(None, fields.as_slice(), catalog, depth, alloc);
    }
    render_at(value, catalog, OutputFormat::Tab, depth, alloc)
}

fn render_record(
    type_tag: Option<&CompactString>,
    fields: &[RecordField],
    catalog: &WorkspaceCatalog,
    depth: usize,
    alloc: Alloc<'_>,
) -> CompactString {
    let mut out = CompactString::new();
    if let Some(tag) = type_tag {
        out.push_str(tag.as_str(), alloc);
        out.push(' ', alloc);
    }
    out.push('{', alloc);
    for (i, f) in fields.iter().enumerate() {
        if i > 0 {
            out.push(' ', alloc);
        }
        push_tab_text(&mut out, f.key.as_str(), alloc);
        out.push_str(": ", alloc);
        let vs = render_tab_member(&f.value, catalog, depth + 1, alloc);
        out.push_str(vs.as_str(), alloc);
        vs.free(alloc);
    }
    out.push('}', alloc);
    out
}

/// Render any [`PipelineValue`] into compact `blaze-tab` (non-TTY/MCP) or aligned TTY table.
pub fn render_pipeline_value(
    val: &PipelineValue,
    catalog: &WorkspaceCatalog,
    format: OutputFormat,
    alloc: Alloc<'_>,
) -> CompactString {
    render_at(val, catalog, format, 0, alloc)
}

fn render_at(
    val: &PipelineValue,
    catalog: &WorkspaceCatalog,
    format: OutputFormat,
    depth: usize,
    alloc: Alloc<'_>,
) -> CompactString {
    match val {
        PipelineValue::Null => CompactString::from_str("null", alloc),
        PipelineValue::Bool(true) => CompactString::from_str("true", alloc),
        PipelineValue::Bool(false) => CompactString::from_str("false", alloc),
        PipelineValue::Int(n) => {
            let mut s = CompactString::new();
            push_i64(&mut s, *n, alloc);
            s
        }
        PipelineValue::Float(n) if format == OutputFormat::Tab => {
            let float: Value<Alloc<'_>> = Value::Float(*n);
            match blaze_tab::write(&float, alloc) {
                Ok(encoded) => CompactString::from_str(encoded.as_str(), alloc),
                Err(_) => CompactString::from_str("\"failed to encode Tab float\"", alloc),
            }
        }
        PipelineValue::Float(n) => {
            let mut s = CompactString::new();
            push_f64(&mut s, *n, alloc);
            s
        }
        PipelineValue::Text(s) => CompactString::from_str(s.as_str(), alloc),
        PipelineValue::CrateSet(cs) => {
            let tbl = cs.to_table(catalog, alloc);
            let out = tbl.render_in(format, alloc);
            tbl.free(alloc);
            out
        }
        PipelineValue::Table(tb) => tb.render_in(format, alloc),
        PipelineValue::List(items) => {
            let mut out = CompactString::from_str("[", alloc);
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ', alloc);
                }
                let s = render_tab_member(item, catalog, depth + 1, alloc);
                out.push_str(s.as_str(), alloc);
                s.free(alloc);
            }
            out.push(']', alloc);
            out
        }
        PipelineValue::Record { type_tag, fields } => {
            render_record(type_tag.as_ref(), fields.as_slice(), catalog, depth, alloc)
        }
        PipelineValue::Closure(cl) => {
            let mut out = CompactString::from_str("|", alloc);
            for (i, p) in cl.params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ", alloc);
                }
                out.push_str(p.as_str(), alloc);
            }
            out.push_str("| ", alloc);
            out.push_str(cl.body_src.as_str(), alloc);
            out
        }
        PipelineValue::EphemeralHandle { kind, label } => {
            let mut out = CompactString::from_str("<ephemeral ", alloc);
            out.push_str(kind.as_str(), alloc);
            out.push(':', alloc);
            out.push_str(label.as_str(), alloc);
            out.push('>', alloc);
            out
        }
    }
}

#[cfg(test)]
#[test]
fn typed_records_are_single_tab_maps_inside_records_and_lists() {
    use blaze_own::testing::{Counting, TestHeap};
    use blaze_own::Erased;

    let counting = Counting::new(TestHeap);
    let erased = Erased::new(&counting);
    let alloc = erased.handle();
    {
        let catalog = WorkspaceCatalog::empty();
        let mut fields = CompactVec::new();
        fields.push(RecordField {
            key: CompactString::from_str("profile", alloc),
            value: PipelineValue::Text(CompactString::from_str("Release", alloc)),
        },
        alloc);
        let spec = PipelineValue::Record {
            type_tag: Some(CompactString::from_str("BuildSpec", alloc)),
            fields,
        };
        let root = render_pipeline_value(&spec, &catalog, OutputFormat::Tab, alloc);
        assert_eq!(root.as_str(), "BuildSpec {profile: Release}");
        root.free(alloc);

        let mut items = CompactVec::new();
        items.push(spec.clone_in(alloc), alloc);
        let mut fields = CompactVec::new();
        fields.push(RecordField { key: CompactString::from_str("spec", alloc), value: spec }, alloc);
        fields.push(RecordField {
            key: CompactString::from_str("specs", alloc),
            value: PipelineValue::List(items),
        },
        alloc);
        let record = PipelineValue::Record { type_tag: None, fields };
        let text = render_pipeline_value(&record, &catalog, OutputFormat::Tab, alloc);
        let Ok(parsed) = blaze_tab::read(text.as_str().as_bytes(), blaze_tab::Limits::SHIPPED, alloc) else {
            panic!("nested records must form valid Tab: {}", text.as_str());
        };
        let Some([listed]) = parsed.get("specs").and_then(|v| v.as_list()) else {
            panic!("expected exactly one entry in specs");
        };
        let Some(spec) = parsed.get("spec") else {
            panic!("missing spec record");
        };
        for value in [spec, listed] {
            assert_eq!(value.get("profile").and_then(|v| v.as_str()), Some("Release"));
        }
        text.free(alloc);
        record.free(alloc);
        catalog.free(alloc);
    }
    counting.assert_empty();
}

#[blaze::linear]
enum LocalValue {
    Pipeline(PipelineValue),
    CrateIdx(usize),
    TableRow {
        columns: CompactVec<CompactString>,
        cells: CompactVec<CellValue>,
    },
}

impl LocalValue {
    #[blaze::consumes]
    fn free(self, alloc: Alloc<'_>) {
        match self {
            Self::Pipeline(v) => v.free(alloc),
            Self::CrateIdx(_) => {}
            Self::TableRow { columns, cells } => {
                columns.drop_with_alloc_elems(alloc);
                cells.drop_with_alloc_elems(alloc);
            }
        }
    }
}

impl<'a> DropWith<Alloc<'a>> for LocalValue {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

#[blaze::linear]
struct LocalBinding {
    name: CompactString,
    value: LocalValue,
}

impl LocalBinding {
    #[blaze::consumes]
    fn free(self, alloc: Alloc<'_>) {
        self.name.free(alloc);
        self.value.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for LocalBinding {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

struct EvalCtx<'a, H> {
    catalog: &'a WorkspaceCatalog,
    env: &'a PipelineEnv,
    host: &'a mut H,
    locals: CompactVec<LocalBinding>,
    action_log: &'a mut CompactVec<ActionLogRow>,
    remaining: usize,
    depth: u8,
    format: OutputFormat,
    in_pure_callback: bool,
    short_circuit_skip: bool,
}

const _: () = assert!(MAX_PIPELINE_DEPTH <= 255);
#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<EvalCtx<'_, ()>>() == 64);

impl<H: PipelineHost> EvalCtx<'_, H> {
    fn all_actions_ok(&self) -> bool {
        // Every dispatcher stops after the first failed batch.
        !matches!(self.action_log.last().and_then(|row| row.result), Some((false, _)))
    }

    fn lookup_local(&self, name: &str) -> Option<&LocalValue> {
        self.locals
            .iter()
            .rev()
            .find(|b| b.name.as_str() == name)
            .map(|b| &b.value)
    }

    fn push_local(
        &mut self,
        name: &str,
        value: LocalValue,
        alloc: Alloc<'_>,
    ) {
        self.locals.push(
            LocalBinding { name: CompactString::from_str(name, alloc), value },
            alloc,
        );
    }

    // Captures are immutable across every invocation of one predicate or step.
    fn push_captures(&mut self, cl: &PersistedClosure, alloc: Alloc<'_>) -> usize {
        let base = self.locals.len();
        for cap in cl.captures.iter() {
            self.push_local(cap.name.as_str(), LocalValue::Pipeline(cap.value.clone_in(alloc)), alloc);
        }
        base
    }

    fn pop_locals(&mut self, target_len: usize, alloc: Alloc<'_>) {
        while self.locals.len() > target_len {
            if let Some(b) = self.locals.pop() {
                b.free(alloc);
            }
        }
    }
}

// Precedence ladder: `||` -> `&&` -> equality/comparison -> unary `!` -> postfix (`.`/`(...)`).
fn eval_expr<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    // Callbacks re-enter through this same context, even for a fresh parser.
    if usize::from(ctx.depth) >= MAX_PIPELINE_DEPTH {
        return Err(PipelineError::new_in("pipeline expression depth limit exceeded", alloc));
    }
    ctx.depth += 1;
    let result = eval_or(p, ctx, alloc);
    ctx.depth -= 1;
    let value = result?;
    // Charge each child before its parent can retain it in a list, record or argument list.
    if !charge_value(&value, 0, &mut ctx.remaining, ctx.catalog, alloc) {
        value.free(alloc);
        return Err(PipelineError::new_in("invalid pipeline value or evaluation size or depth limit exceeded", alloc));
    }
    Ok(value)
}

fn eval_or<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let mut lhs = eval_and(p, ctx, alloc)?;
    while p.eat_punct("||") {
        let lb = match as_bool(&lhs, alloc) {
            Ok(b) => b,
            Err(e) => {
                lhs.free(alloc);
                return Err(e);
            }
        };
        let prev_skip = ctx.short_circuit_skip;
        if lb {
            ctx.short_circuit_skip = true;
        }
        let rhs_res = eval_and(p, ctx, alloc);
        ctx.short_circuit_skip = prev_skip;
        let rhs = match rhs_res {
            Ok(v) => v,
            Err(e) => {
                lhs.free(alloc);
                return Err(e);
            }
        };
        if lb {
            lhs.free(alloc);
            rhs.free(alloc);
            lhs = PipelineValue::Bool(true);
            continue;
        }
        let rb = match as_bool(&rhs, alloc) {
            Ok(b) => b,
            Err(e) => {
                lhs.free(alloc);
                rhs.free(alloc);
                return Err(e);
            }
        };
        lhs.free(alloc);
        rhs.free(alloc);
        lhs = PipelineValue::Bool(rb);
    }
    Ok(lhs)
}

fn eval_and<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let mut lhs = eval_cmp(p, ctx, alloc)?;
    while p.eat_punct("&&") {
        let lb = match as_bool(&lhs, alloc) {
            Ok(b) => b,
            Err(e) => {
                lhs.free(alloc);
                return Err(e);
            }
        };
        let prev_skip = ctx.short_circuit_skip;
        if !lb {
            ctx.short_circuit_skip = true;
        }
        let rhs_res = eval_cmp(p, ctx, alloc);
        ctx.short_circuit_skip = prev_skip;
        let rhs = match rhs_res {
            Ok(v) => v,
            Err(e) => {
                lhs.free(alloc);
                return Err(e);
            }
        };
        if !lb {
            lhs.free(alloc);
            rhs.free(alloc);
            lhs = PipelineValue::Bool(false);
            continue;
        }
        let rb = match as_bool(&rhs, alloc) {
            Ok(b) => b,
            Err(e) => {
                lhs.free(alloc);
                rhs.free(alloc);
                return Err(e);
            }
        };
        lhs.free(alloc);
        rhs.free(alloc);
        lhs = PipelineValue::Bool(rb);
    }
    Ok(lhs)
}

fn eval_cmp<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let lhs = eval_unary(p, ctx, alloc)?;
    let op = match p.peek() {
        Some(t) if t.kind == TokKind::Punct && matches!(t.text, "==" | "!=" | "<" | "<=" | ">" | ">=") => {
            let _ = p.bump();
            t.text
        }
        Some(_) | None => return Ok(lhs),
    };
    let rhs = match eval_unary(p, ctx, alloc) {
        Ok(v) => v,
        Err(e) => {
            lhs.free(alloc);
            return Err(e);
        }
    };
    let res = compare_pipeline_values(&lhs, &rhs, op, alloc);
    lhs.free(alloc);
    rhs.free(alloc);
    res.map(PipelineValue::Bool)
}

fn eval_unary<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let start = p.toks;
    while p.eat_punct("!") || p.eat_punct("-") {}
    let ops = start.get(..start.len() - p.toks.len())
        .ok_or_else(|| PipelineError::new_in("invalid unary operator range", alloc))?;
    // The magnitude of i64::MIN is the one decimal integer that only fits
    // when paired with its innermost minus. Outer negations remain checked.
    let min_literal = ops.last().is_some_and(|op| op.text == "-")
        && p.peek().is_some_and(|tok| {
            tok.kind == TokKind::Literal
                && tok.text.bytes().filter(|&b| b != b'_').skip_while(|&b| b == b'0')
                    .eq("9223372036854775808".bytes())
        });
    let mut value = if min_literal {
        let _ = p.bump();
        PipelineValue::Int(i64::MIN)
    } else {
        eval_postfix(p, ctx, alloc)?
    };
    for op in ops.iter().rev().skip(usize::from(min_literal)) {
        let result = if op.text == "!" {
            as_bool(&value, alloc).map(|b| PipelineValue::Bool(!b))
        } else {
            match &value {
                PipelineValue::Int(n) => n.checked_neg().map(PipelineValue::Int)
                    .ok_or_else(|| PipelineError::new_in("integer negation overflows i64", alloc)),
                PipelineValue::Float(f) => Ok(PipelineValue::Float(-*f)),
                PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Text(_)
                | PipelineValue::List(_) | PipelineValue::Record { .. } | PipelineValue::CrateSet(_)
                | PipelineValue::Table(_) | PipelineValue::Closure(_) | PipelineValue::EphemeralHandle { .. }
                    => Err(PipelineError::new_in("unary `-` requires Int or Float", alloc)),
            }
        };
        value.free(alloc);
        value = result?;
    }
    Ok(value)
}

fn eval_postfix<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let mut val = eval_primary(p, ctx, alloc)?;
    while p.eat_punct(".") {
        val = eval_dot_step(val, p, ctx, alloc)?;
    }
    Ok(val)
}

fn eval_primary<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let Some(tok) = p.bump() else {
        return Err(PipelineError::new_in("unexpected end of pipeline expression", alloc));
    };

    // Parenthesized expression.
    if tok.kind == TokKind::OpenDelim && tok.text == "(" {
        let inner = eval_expr(p, ctx, alloc)?;
        if let Err(e) = p.expect_delim(")", alloc) {
            inner.free(alloc);
            return Err(e);
        }
        return Ok(inner);
    }

    // Anonymous structural record literal `.{ key: val, ... }`.
    if tok.kind == TokKind::Punct && tok.text == "." && p.peek().is_some_and(|t| t.text == "{") {
        return parse_record_body(None, p, ctx, alloc);
    }

    // Leading-dot enum variant shorthand (`.Kind`, `.Path`, `.Hybrid`, `.Crate`, `.Precompiled`,
    // `.Standalone`, `.Standalone(.{ link: .Full, lto: .Full })`, `.Thin`, `.Full`, `.Release`, ...).
    if tok.kind == TokKind::Punct
        && tok.text == "."
        && p.peek().is_some_and(|t| t.kind == TokKind::Ident)
    {
        let variant = p.bump().ok_or_else(|| PipelineError::new_in("expected enum variant", alloc))?;
        if matches!(
            variant.text,
            "Jit"
                | "Precompiled"
                | "Bundle"
                | "Standalone"
                | "Dev"
                | "Release"
                | "Full"
                | "Incremental"
                | "Thin"
                | "Default"
                | "AllCfgs"
        ) {
            return eval_enum_variant(None, variant.text, p, ctx, alloc);
        }
        return Ok(PipelineValue::Text(CompactString::from_str(variant.text, alloc)));
    }

    // List literal `[a, b, ...]`.
    if tok.kind == TokKind::OpenDelim && tok.text == "[" {
        let mut items = CompactVec::new();
        while !p.peek().is_some_and(|t| t.text == "]") {
            let item = match eval_expr(p, ctx, alloc) {
                Ok(v) => v,
                Err(e) => {
                    items.drop_with_alloc_elems(alloc);
                    return Err(e);
                }
            };
            items.push(item, alloc);
            if !p.eat_punct(",") {
                break;
            }
        }
        if let Err(e) = p.expect_delim("]", alloc) {
            items.drop_with_alloc_elems(alloc);
            return Err(e);
        }
        return Ok(PipelineValue::List(items));
    }

    // Closure literal `|c| expr` or `|a, b| expr`.
    if tok.kind == TokKind::Punct && tok.text == "|" {
        return parse_closure_literal(p, ctx, alloc);
    }

    // Literals.
    if tok.kind == TokKind::Literal {
        if tok.text.starts_with('"') {
            return unescape_str_literal(tok.text, alloc).map(PipelineValue::Text);
        }
        let clean = tok.text;
        if clean.contains('.') || clean.contains('e') || clean.contains('E') {
            if let Some(f) = parse_f64_literal(clean, alloc) {
                return Ok(PipelineValue::Float(f));
            }
            let mut msg = CompactString::from_str("unsupported float literal `", alloc);
            msg.push_str(tok.text, alloc);
            msg.push('`', alloc);
            return Err(PipelineError { message: msg });
        }
        let mut val: i64 = 0;
        let mut has_digit = false;
        let mut ok = !clean.is_empty();
        let mut overflow = false;
        for b in clean.bytes() {
            if b == b'_' {
                continue;
            }
            if b.is_ascii_digit() {
                has_digit = true;
                match val.checked_mul(10).and_then(|v| v.checked_add(i64::from(b - b'0'))) {
                    Some(next) => val = next,
                    None => {
                        overflow = true;
                        ok = false;
                        break;
                    }
                }
            } else {
                ok = false;
                break;
            }
        }
        if ok && has_digit {
            return Ok(PipelineValue::Int(val));
        }
        let mut msg = CompactString::from_str(
            if overflow { "integer literal overflows i64: `" } else { "unsupported literal `" },
            alloc,
        );
        msg.push_str(tok.text, alloc);
        msg.push('`', alloc);
        return Err(PipelineError { message: msg });
    }

    // Identifiers, enum paths, top-level Datalog combinators, typed record constructors.
    if tok.kind == TokKind::Ident {
        // Resolve local members before a bare crate becomes its name or a row is rejected.
        if p.peek().is_some_and(|t| t.kind == TokKind::Punct && t.text == ".") {
            match ctx.lookup_local(tok.text) {
                Some(LocalValue::CrateIdx(idx)) => {
                    let crate_idx = *idx;
                    p.expect_delim(".", alloc)?;
                    let Some(member) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
                        return Err(PipelineError::new_in("expected field or method name after `.`", alloc));
                    };
                    return if p.peek().is_some_and(|t| t.text == "(") {
                        eval_crate_method(crate_idx, member.text, p, ctx, alloc)
                    } else {
                        eval_crate_field(crate_idx, member.text, ctx.catalog, alloc)
                    };
                }
                Some(LocalValue::TableRow { columns, cells }) => {
                    p.expect_delim(".", alloc)?;
                    let Some(member) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
                        return Err(PipelineError::new_in("expected column name after `.`", alloc));
                    };
                    return eval_row_field(columns.as_slice(), cells.as_slice(), member.text, alloc);
                }
                Some(LocalValue::Pipeline(_)) | None => {}
            }
        }
        match tok.text {
            "true" => return Ok(PipelineValue::Bool(true)),
            "false" => return Ok(PipelineValue::Bool(false)),
            "null" | "None" => return Ok(PipelineValue::Null),
            "crates" => return Ok(PipelineValue::CrateSet(CrateSet::all(ctx.catalog, alloc))),
            "store" if p.eat_punct(".") => {
                let Some(method) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
                    return Err(PipelineError::new_in(
                        "expected method name after `store.` (known: `store.usage(...)`)",
                        alloc,
                    ));
                };
                if method.text == "usage" {
                    return eval_store_usage_call(p, ctx, alloc);
                }
                let mut msg = CompactString::from_str("unknown `store` method `.", alloc);
                msg.push_str(method.text, alloc);
                msg.push_str(
                    "` (known: `store.usage()`, `store.usage(.{ depth: 2, by: .Kind, top: 24 })`)",
                    alloc,
                );
                return Err(PipelineError { message: msg });
            }
            "runs" if p.eat_punct(".") => {
                let Some(method) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
                    return Err(PipelineError::new_in(
                        "expected method name after `runs.` (known: `runs.last()`, `runs.spans()`, `runs.kpis(...)`, `runs.ab(...)`)",
                        alloc,
                    ));
                };
                return eval_runs_method_call(method.text, p, ctx, alloc);
            }
            "edges" => {
                let all = CrateSet::all(ctx.catalog, alloc);
                let tbl = edges_table(ctx.catalog, &all, alloc);
                all.free(alloc);
                return Ok(PipelineValue::Table(tbl));
            }
            "fixpoint" if p.peek().is_some_and(|t| t.text == "(") => {
                return eval_fixpoint_call(None, p, ctx, alloc);
            }
            "reachable_from" if p.peek().is_some_and(|t| t.text == "(") => {
                return eval_reachable_from_call(None, p, ctx, alloc);
            }
            // Typed struct constructors `BuildSpec { ... }`, `TestSpec { ... }`, `CheckSpec { ... }`.
            "BuildSpec" | "TestSpec" | "CheckSpec" if p.peek().is_some_and(|t| t.text == "{") => {
                return parse_record_body(Some(tok.text), p, ctx, alloc);
            }
            // Enum path qualification (`EmitMode::Precompiled`, `Profile::Release`, `LinkMode::Full`, `LtoMode::Thin`, `CfgMatrixMode::AllCfgs`, `StoreUsageBy::Kind`).
            "EmitMode" | "Profile" | "LinkMode" | "LtoMode" | "CfgMatrixMode" | "StoreUsageBy"
                if p.eat_punct("::") =>
            {
                let Some(variant) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
                    return Err(PipelineError::new_in("expected enum variant after `::`", alloc));
                };
                if tok.text == "StoreUsageBy" {
                    if let Some(by) = StoreUsageBy::parse(variant.text) {
                        return Ok(PipelineValue::Text(CompactString::from_str(
                            by.as_str(),
                            alloc,
                        )));
                    }
                    return Err(PipelineError::new_in(
                        "unknown `StoreUsageBy` variant (valid: `Hybrid`, `Kind`, `Path`, `Crate`)",
                        alloc,
                    ));
                }
                return eval_enum_variant(Some(tok.text), variant.text, p, ctx, alloc);
            }
            // Unqualified canonical enum variants.
            "Jit" | "Precompiled" | "Bundle" | "Standalone" | "Dev" | "Release" | "Full"
            | "Incremental" | "Thin" | "Default" | "AllCfgs" => {
                return eval_enum_variant(None, tok.text, p, ctx, alloc);
            }
            "Hybrid" | "Kind" | "Path" | "Crate" => {
                return Ok(PipelineValue::Text(CompactString::from_str(tok.text, alloc)));
            }
            other => {
                let mut remaining = ctx.remaining;
                if let Some(local) = ctx.lookup_local(other) {
                    match local {
                        LocalValue::Pipeline(v) => {
                            if !charge_value(v, 0, &mut remaining, ctx.catalog, alloc) {
                                return Err(PipelineError::new_in("pipeline local copy limit exceeded", alloc));
                            }
                            let copy = v.clone_in(alloc);
                            ctx.remaining = remaining;
                            return Ok(copy);
                        }
                        LocalValue::CrateIdx(idx) => {
                            let name = ctx
                                .catalog
                                .get(*idx)
                                .map_or("", |c| c.name.as_str());
                            return Ok(PipelineValue::Text(CompactString::from_str(name, alloc)));
                        }
                        LocalValue::TableRow { .. } => {
                            return Err(PipelineError::new_in(
                                "table row variable must be accessed via `.column`",
                                alloc,
                            ));
                        }
                    }
                }
                if let Some(v) = ctx.env.get(other) {
                    if !charge_value(v, 0, &mut ctx.remaining, ctx.catalog, alloc) {
                        return Err(PipelineError::new_in("pipeline binding copy limit exceeded", alloc));
                    }
                    return Ok(v.clone_in(alloc));
                }
                let mut msg = CompactString::from_str("unknown identifier `", alloc);
                msg.push_str(other, alloc);
                msg.push_str(
                    "` (expected `crates`, `edges`, `fixpoint`, `reachable_from`, a bound variable, or an EmitMode/Profile/LinkMode variant)",
                    alloc,
                );
                return Err(PipelineError { message: msg });
            }
        }
    }

    let mut msg = CompactString::from_str("unexpected token `", alloc);
    msg.push_str(tok.text, alloc);
    msg.push('`', alloc);
    Err(PipelineError { message: msg })
}

fn eval_enum_variant<H: PipelineHost>(
    qualifier: Option<&str>,
    variant: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    if let Some(q) = qualifier {
        let valid = match q {
            "EmitMode" => matches!(variant, "Jit" | "Precompiled" | "Bundle" | "Standalone"),
            "Profile" => matches!(variant, "Dev" | "Release"),
            "LinkMode" => matches!(variant, "Full" | "Incremental"),
            "LtoMode" => matches!(variant, "Thin" | "Full"),
            "CfgMatrixMode" => matches!(variant, "Default" | "AllCfgs"),
            _ => false,
        };
        if !valid {
            let mut msg = CompactString::from_str("invalid enum variant `", alloc);
            msg.push_str(q, alloc);
            msg.push_str("::", alloc);
            msg.push_str(variant, alloc);
            msg.push('`', alloc);
            return Err(PipelineError { message: msg });
        }
    }
    match variant {
        "Jit" => Ok(PipelineValue::Text(CompactString::from_str("jit", alloc))),
        "Precompiled" => Ok(PipelineValue::Text(CompactString::from_str("precompiled", alloc))),
        "Bundle" => Ok(PipelineValue::Text(CompactString::from_str("bundle", alloc))),
        "Dev" => Ok(PipelineValue::Text(CompactString::from_str("dev", alloc))),
        "Release" => Ok(PipelineValue::Text(CompactString::from_str("release", alloc))),
        "Full" => Ok(PipelineValue::Text(CompactString::from_str("full", alloc))),
        "Incremental" => Ok(PipelineValue::Text(CompactString::from_str("incremental", alloc))),
        "Thin" => Ok(PipelineValue::Text(CompactString::from_str("thin", alloc))),
        "Default" => Ok(PipelineValue::Text(CompactString::from_str("default", alloc))),
        "AllCfgs" => Ok(PipelineValue::Text(CompactString::from_str("all_cfgs", alloc))),
        "Standalone" => {
            if p.peek().is_some_and(|t| t.text == "{") {
                let rec = parse_record_body(Some("Standalone"), p, ctx, alloc)?;
                Ok(rec)
            } else if p.eat_punct("(") {
                let arg_val = eval_expr(p, ctx, alloc)?;
                if let Err(e) = p.expect_delim(")", alloc) {
                    arg_val.free(alloc);
                    return Err(e);
                }
                match arg_val {
                    PipelineValue::Record { type_tag: None, fields } => Ok(PipelineValue::Record {
                        type_tag: Some(CompactString::from_str("Standalone", alloc)),
                        fields,
                    }),
                    other @ (PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_)
                    | PipelineValue::Float(_) | PipelineValue::Text(_) | PipelineValue::List(_)
                    | PipelineValue::Record { type_tag: Some(_), .. } | PipelineValue::CrateSet(_)
                    | PipelineValue::Table(_) | PipelineValue::Closure(_)
                    | PipelineValue::EphemeralHandle { .. }) => {
                        let mut fields = CompactVec::with_capacity(1, alloc);
                        fields.push(
                            RecordField {
                                key: CompactString::from_str("link", alloc),
                                value: other,
                            },
                            alloc,
                        );
                        Ok(PipelineValue::Record {
                            type_tag: Some(CompactString::from_str("Standalone", alloc)),
                            fields,
                        })
                    }
                }
            } else {
                Ok(PipelineValue::Text(CompactString::from_str("standalone", alloc)))
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown enum variant `", alloc);
            msg.push_str(other, alloc);
            msg.push_str(
                "` (valid EmitMode: Jit, Precompiled, Bundle, Standalone; Profile: Dev, Release; LinkMode: Full, Incremental; LtoMode: Thin, Full; CfgMatrixMode: Default, AllCfgs)",
                alloc,
            );
            Err(PipelineError { message: msg })
        }
    }
}

fn parse_record_body<H: PipelineHost>(
    type_tag: Option<&str>,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    p.expect_delim("{", alloc)?;
    let mut fields: CompactVec<RecordField> = CompactVec::new();
    let mut keys = BTreeSet::new();
    while !p.peek().is_some_and(|t| t.text == "}") {
        let Some(key_tok) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
            keys.free(alloc);
            fields.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in("expected field name in record literal", alloc));
        };
        if !p.eat_punct(":") {
            keys.free(alloc);
            fields.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in("expected `:` after record field name", alloc));
        }
        if !keys.insert(key_tok.text, alloc) {
            let mut msg = CompactString::from_str("duplicate record field `", alloc);
            msg.push_str(key_tok.text, alloc);
            msg.push('`', alloc);
            keys.free(alloc);
            fields.drop_with_alloc_elems(alloc);
            return Err(PipelineError { message: msg });
        }
        let val = match eval_expr(p, ctx, alloc) {
            Ok(v) => v,
            Err(e) => {
                keys.free(alloc);
                fields.drop_with_alloc_elems(alloc);
                return Err(e);
            }
        };
        fields.push(
            RecordField {
                key: CompactString::from_str(key_tok.text, alloc),
                value: val,
            },
            alloc,
        );
        if !p.eat_punct(",") {
            break;
        }
    }
    keys.free(alloc);
    if let Err(e) = p.expect_delim("}", alloc) {
        fields.drop_with_alloc_elems(alloc);
        return Err(e);
    }
    Ok(PipelineValue::Record {
        type_tag: type_tag.map(|t| CompactString::from_str(t, alloc)),
        fields,
    })
}

fn parse_closure_literal<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let mut params = CompactVec::new();
    while !p.peek().is_some_and(|t| t.kind == TokKind::Punct && t.text == "|") {
        let Some(id) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
            params.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in("expected parameter name in closure", alloc));
        };
        params.push(CompactString::from_str(id.text, alloc), alloc);
        if !p.eat_punct(",") {
            break;
        }
    }
    if let Err(e) = p.expect_delim("|", alloc) {
        params.drop_with_alloc_elems(alloc);
        return Err(e);
    }
    // Capture the raw slice of the closure body up to the matching `,` or closing delimiter at depth 0.
    let Some(first_tok) = p.peek() else {
        params.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in("expected closure body after `|...|`", alloc));
    };
    let start_tok = p.toks;
    let start_byte = first_tok.start_in(p.src);
    let mut end_byte = start_byte;
    let mut depth = 0usize;
    while let Some(tok) = p.peek() {
        match tok.kind {
            TokKind::OpenDelim => depth += 1,
            TokKind::CloseDelim if depth == 0 => break,
            TokKind::CloseDelim => depth -= 1,
            TokKind::Punct if depth == 0 && matches!(tok.text, "," | ";") => break,
            TokKind::Ident | TokKind::Literal | TokKind::Punct => {}
        }
        end_byte = tok.start_in(p.src) + tok.text.len();
        let _ = p.bump();
    }
    let body_slice = p.src.get(start_byte..end_byte).unwrap_or("").trim();
    if body_slice.is_empty() {
        params.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in("expected closure body after `|...|`", alloc));
    }
    // Capture by value even for non-persistent bindings. Otherwise rebinding a
    // non-finite value changes the closure and makes it appear serializable.
    let mut captures = CompactVec::new();
    let Some(body_toks) = start_tok.get(..start_tok.len() - p.toks.len()) else {
        params.drop_with_alloc_elems(alloc);
        captures.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in("invalid closure body range", alloc));
    };
    let mut referenced = BTreeSet::new();
    if params.iter().any(|p| !referenced.insert(p.as_str(), alloc) && p.as_str() != "_") {
        referenced.free(alloc);
        params.drop_with_alloc_elems(alloc);
        captures.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in("duplicate closure parameter", alloc));
    }
    let mut bindings = BTreeMap::new();
    for binding in ctx.env.bindings() {
        let _ = bindings.insert(binding.name.as_str(), &binding.value, alloc);
    }
    for (i, bt) in body_toks.iter().enumerate() {
        if bt.kind == TokKind::Ident
            && !i.checked_sub(1).and_then(|j| body_toks.get(j)).is_some_and(|prev| prev.text == ".")
            && referenced.insert(bt.text, alloc)
        {
            if let Some(&ev) = bindings.get(bt.text) {
                if !charge_value(ev, 1, &mut ctx.remaining, ctx.catalog, alloc) {
                    bindings.free(alloc);
                    referenced.free(alloc);
                    params.drop_with_alloc_elems(alloc);
                    captures.drop_with_alloc_elems(alloc);
                    return Err(PipelineError::new_in("invalid capture or pipeline capture limit exceeded", alloc));
                }
                captures.push(CapturedBinding {
                    name: CompactString::from_str(bt.text, alloc),
                    value: ev.clone_in(alloc),
                },
                alloc);
            }
        }
    }
    bindings.free(alloc);
    referenced.free(alloc);

    Ok(PipelineValue::Closure(PersistedClosure {
        params,
        body_src: CompactString::from_str(body_slice, alloc),
        captures,
        using_caps: CompactVec::new(),
        compiled: None,
    }))
}

fn eval_dot_step<H: PipelineHost>(
    recv: PipelineValue,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    // Postfix chains stay in one eval_expr frame. Account for intermediate
    // tables before another transform can copy their rows and plan history.
    if !charge_value(&recv, 0, &mut ctx.remaining, ctx.catalog, alloc) {
        recv.free(alloc);
        return Err(PipelineError::new_in("pipeline intermediate value limit exceeded", alloc));
    }
    let Some(name_tok) = p.bump().filter(|t| t.kind == TokKind::Ident) else {
        recv.free(alloc);
        return Err(PipelineError::new_in("expected method or field name after `.`", alloc));
    };
    let name = name_tok.text;

    // Field access on Record (without `(`).
    if !p.peek().is_some_and(|t| t.text == "(") {
        if let PipelineValue::Record { fields, .. } = &recv {
            if let Some(f) = fields.iter().find(|f| f.key.as_str() == name) {
                let out = f.value.clone_in(alloc);
                recv.free(alloc);
                return Ok(out);
            }
        }
        let mut msg = CompactString::from_str("unknown field `", alloc);
        msg.push_str(name, alloc);
        msg.push_str("` on ", alloc);
        msg.push_str(recv.type_name(), alloc);
        recv.free(alloc);
        return Err(PipelineError { message: msg });
    }

    // Method dispatch.
    match recv {
        PipelineValue::CrateSet(cs) => eval_crate_set_method(cs, name, p, ctx, alloc),
        PipelineValue::Table(tb) => eval_table_method(tb, name, p, ctx, alloc),
        PipelineValue::Text(s) => eval_text_method(s, name, p, ctx, alloc),
        other @ (PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_)
        | PipelineValue::Float(_) | PipelineValue::List(_) | PipelineValue::Record { .. }
        | PipelineValue::Closure(_) | PipelineValue::EphemeralHandle { .. }) => {
            let mut msg = CompactString::from_str("no method `.`", alloc);
            msg.push_str(name, alloc);
            msg.push_str("` on ", alloc);
            msg.push_str(other.type_name(), alloc);
            other.free(alloc);
            Err(PipelineError { message: msg })
        }
    }
}

fn parse_call_args<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<CompactVec<PipelineValue>, PipelineError> {
    p.expect_delim("(", alloc)?;
    let mut args = CompactVec::new();
    while !p.peek().is_some_and(|t| t.text == ")") {
        let arg = match eval_expr(p, ctx, alloc) {
            Ok(v) => v,
            Err(e) => {
                args.drop_with_alloc_elems(alloc);
                return Err(e);
            }
        };
        args.push(arg, alloc);
        if !p.eat_punct(",") {
            break;
        }
    }
    if let Err(e) = p.expect_delim(")", alloc) {
        args.drop_with_alloc_elems(alloc);
        return Err(e);
    }
    Ok(args)
}

fn eval_crate_field(
    idx: usize,
    field: &str,
    catalog: &WorkspaceCatalog,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let Some(krate) = catalog.get(idx) else {
        return Err(PipelineError::new_in("crate index out of bounds", alloc));
    };
    match field {
        "name" => Ok(PipelineValue::Text(CompactString::from_str(krate.name.as_str(), alloc))),
        "path" => Ok(PipelineValue::Text(CompactString::from_str(krate.path.as_str(), alloc))),
        "edition" => Ok(PipelineValue::Text(CompactString::from_str(krate.edition.as_str(), alloc))),
        "is_proc_macro" => Ok(PipelineValue::Bool(krate.is_proc_macro)),
        "has_bin" => Ok(PipelineValue::Bool(krate.has_bin)),
        "has_lib" => Ok(PipelineValue::Bool(krate.has_lib)),
        "deps_count" | "deps" => Ok(PipelineValue::Int(i64::try_from(catalog.ws_deps_count(idx)).unwrap_or(i64::MAX))),
        "rdeps_count" | "rdeps" => Ok(PipelineValue::Int(i64::try_from(catalog.ws_rdeps_count(idx)).unwrap_or(i64::MAX))),
        other => {
            let mut msg = CompactString::from_str("unknown crate field `", alloc);
            msg.push_str(other, alloc);
            msg.push_str(
                "` (known: name, path, edition, is_proc_macro, has_bin, has_lib, deps_count, rdeps_count)",
                alloc,
            );
            Err(PipelineError { message: msg })
        }
    }
}

fn eval_crate_method<H: PipelineHost>(
    idx: usize,
    method: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let args = parse_call_args(p, ctx, alloc)?;
    let res = match method {
        "depends_on" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`depends_on` expects 1 argument (crate or name)", alloc))
            } else if let Some(PipelineValue::Text(dep_name)) = args.as_slice().first() {
                let hit = ctx
                    .catalog
                    .get(idx)
                    .is_some_and(|k| k.depends_on(dep_name.as_str()));
                Ok(PipelineValue::Bool(hit))
            } else {
                Err(PipelineError::new_in("`depends_on` expects a crate or crate name string", alloc))
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown crate method `", alloc);
            msg.push_str(other, alloc);
            msg.push_str("` (known: depends_on)", alloc);
            Err(PipelineError { message: msg })
        }
    };
    args.drop_with_alloc_elems(alloc);
    res
}

fn eval_row_field(
    columns: &[CompactString],
    cells: &[CellValue],
    col_name: &str,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let Some(pos) = columns.iter().position(|c| c.as_str() == col_name) else {
        let mut msg = CompactString::from_str("unknown table column `", alloc);
        msg.push_str(col_name, alloc);
        msg.push('`', alloc);
        return Err(PipelineError { message: msg });
    };
    let cell = cells.get(pos);
    Ok(match cell {
        None | Some(CellValue::Null) => PipelineValue::Null,
        Some(CellValue::Bool(b)) => PipelineValue::Bool(*b),
        Some(CellValue::Int(n)) => PipelineValue::Int(*n),
        Some(CellValue::Float(f)) => PipelineValue::Float(*f),
        Some(CellValue::Text(s)) => PipelineValue::Text(CompactString::from_str(s.as_str(), alloc)),
        Some(CellValue::List(items)) => {
            let mut out = CompactVec::with_capacity(items.len().min(MAX_PREALLOC), alloc);
            for item in items.iter() {
                out.push(PipelineValue::Text(CompactString::from_str(item.as_str(), alloc)), alloc);
            }
            PipelineValue::List(out)
        }
    })
}

fn eval_text_method<H: PipelineHost>(
    text: CompactString,
    method: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let args = match parse_call_args(p, ctx, alloc) {
        Ok(a) => a,
        Err(e) => {
            text.free(alloc);
            return Err(e);
        }
    };
    let res = match method {
        "starts_with" | "ends_with" | "contains" | "matches" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("string predicate expects 1 string argument", alloc))
            } else if let Some(PipelineValue::Text(pat)) = args.as_slice().first() {
                let b = match method {
                    "starts_with" => text.as_str().starts_with(pat.as_str()),
                    "ends_with" => text.as_str().ends_with(pat.as_str()),
                    "contains" => text.as_str().contains(pat.as_str()),
                    _ => glob_match(pat.as_str(), text.as_str()),
                };
                Ok(PipelineValue::Bool(b))
            } else {
                Err(PipelineError::new_in("string predicate expects a string literal argument", alloc))
            }
        }
        "len" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`len()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Int(i64::try_from(text.len()).unwrap_or(i64::MAX)))
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown string method `", alloc);
            msg.push_str(other, alloc);
            msg.push_str("` (known: starts_with, ends_with, contains, matches, len)", alloc);
            Err(PipelineError { message: msg })
        }
    };
    text.free(alloc);
    args.drop_with_alloc_elems(alloc);
    res
}

fn eval_crate_set_method<H: PipelineHost>(
    cs: CrateSet,
    method: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    if method == "fixpoint" {
        return eval_fixpoint_call(Some(cs), p, ctx, alloc);
    }
    if method == "reachable_from" {
        return eval_reachable_from_call(Some(cs), p, ctx, alloc);
    }

    let args = match parse_call_args(p, ctx, alloc) {
        Ok(a) => a,
        Err(e) => {
            cs.free(alloc);
            return Err(e);
        }
    };

    let res: Result<PipelineValue, PipelineError> = match method {
        "named" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`.named(pattern)` expects 1 string glob argument", alloc))
            } else if let Some(PipelineValue::Text(pat)) = args.as_slice().first() {
                Ok(PipelineValue::CrateSet(cs.named(ctx.catalog, pat.as_str(), alloc)))
            } else {
                Err(PipelineError::new_in("`.named(pattern)` expects a string argument", alloc))
            }
        }
        "package" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`.package(name)` expects 1 string argument", alloc))
            } else if let Some(PipelineValue::Text(name)) = args.as_slice().first() {
                Ok(PipelineValue::CrateSet(cs.package(ctx.catalog, name.as_str(), alloc)))
            } else {
                Err(PipelineError::new_in("`.package(name)` expects a string argument", alloc))
            }
        }
        "deps" => match args.len() {
            0 => Ok(PipelineValue::CrateSet(cs.deps(ctx.catalog, None, alloc))),
            1 => if let Some(PipelineValue::Text(name)) = args.as_slice().first() {
                Ok(PipelineValue::CrateSet(cs.deps(ctx.catalog, Some(name.as_str()), alloc)))
            } else {
                Err(PipelineError::new_in("`.deps(name)` expects a string argument", alloc))
            },
            _ => Err(PipelineError::new_in("`.deps([name])` takes 0 or 1 arguments", alloc)),
        },
        "rdeps" => match args.len() {
            0 => Ok(PipelineValue::CrateSet(cs.rdeps(ctx.catalog, None, alloc))),
            1 => if let Some(PipelineValue::Text(name)) = args.as_slice().first() {
                Ok(PipelineValue::CrateSet(cs.rdeps(ctx.catalog, Some(name.as_str()), alloc)))
            } else {
                Err(PipelineError::new_in("`.rdeps(name)` expects a string argument", alloc))
            },
            _ => Err(PipelineError::new_in("`.rdeps([name])` takes 0 or 1 arguments", alloc)),
        },
        "direct_deps" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.direct_deps()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::CrateSet(cs.direct_deps(ctx.catalog, alloc)))
            }
        }
        "direct_rdeps" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.direct_rdeps()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::CrateSet(cs.direct_rdeps(ctx.catalog, alloc)))
            }
        }
        "changed" => {
            let git_ref = match args.len() {
                0 => Ok(None),
                1 => if let Some(PipelineValue::Text(r)) = args.as_slice().first() {
                    Ok(Some(r.as_str()))
                } else {
                    Err(PipelineError::new_in("`.changed([git_ref])` expects a string ref", alloc))
                },
                _ => Err(PipelineError::new_in("`.changed([git_ref])` takes 0 or 1 arguments", alloc)),
            };
            match git_ref {
                Err(e) => Err(e),
                Ok(_) if ctx.in_pure_callback => Err(PipelineError::new_in(
                    "`.changed(...)` cannot read workspace changes inside a pure callback",
                    alloc,
                )),
                Ok(_) if ctx.short_circuit_skip || !ctx.all_actions_ok() => {
                    Ok(PipelineValue::CrateSet(cs.clone_in(alloc)))
                }
                Ok(ref_opt) => match ctx.host.changed_files(ref_opt, alloc) {
                    Ok(files) => {
                        let mut slices = CompactVec::with_capacity(files.len().min(MAX_PREALLOC), alloc);
                        for f in files.iter() {
                            slices.push(f.as_str(), alloc);
                        }
                        let matched = ctx.catalog.crates_for_changed_files(slices.as_slice(), alloc);
                        let scoped = cs.intersect(&matched, alloc);
                        matched.free(alloc);
                        slices.free(alloc);
                        files.drop_with_alloc_elems(alloc);
                        Ok(PipelineValue::CrateSet(scoped))
                    }
                    Err(err_msg) => Err(PipelineError { message: err_msg }),
                },
            }
        }
        "where" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`.where(|c| ...)` expects 1 closure argument", alloc))
            } else if let Some(PipelineValue::Closure(cl)) = args.as_slice().first() {
                eval_crate_where(&cs, cl, ctx, alloc).map(PipelineValue::CrateSet)
            } else {
                Err(PipelineError::new_in("`.where(...)` expects a closure `|c| ...`", alloc))
            }
        }
        "union" | "intersect" | "minus" | "diff" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("set combinator expects 1 CrateSet argument", alloc))
            } else if let Some(PipelineValue::CrateSet(other)) = args.as_slice().first() {
                let out = match method {
                    "union" => cs.union(ctx.catalog, other, alloc),
                    "intersect" => cs.intersect(other, alloc),
                    _ => cs.minus(other, alloc),
                };
                Ok(PipelineValue::CrateSet(out))
            } else {
                Err(PipelineError::new_in("set combinator expects a CrateSet argument", alloc))
            }
        }
        "sccs" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.sccs()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Table(tarjan_sccs_table(ctx.catalog, &cs, alloc)))
            }
        }
        "cycles" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.cycles()` takes 0 arguments", alloc))
            } else {
                let all_sccs = tarjan_sccs_table(ctx.catalog, &cs, alloc);
                let filtered = filter_cycle_rows(all_sccs, alloc);
                Ok(PipelineValue::Table(filtered))
            }
        }
        "edges" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.edges()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Table(edges_table(ctx.catalog, &cs, alloc)))
            }
        }
        "inspect" | "table" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.inspect()` / `.table()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Table(cs.to_table(ctx.catalog, alloc)))
            }
        }
        "count" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.count()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Int(i64::try_from(cs.len()).unwrap_or(i64::MAX)))
            }
        }
        "names" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`.names()` takes 0 arguments", alloc))
            } else {
                let names = cs.names_in(ctx.catalog, alloc);
                let mut list = CompactVec::with_capacity(names.len().min(MAX_PREALLOC), alloc);
                for n in names.iter() {
                    list.push(PipelineValue::Text(CompactString::from_str(n.as_str(), alloc)), alloc);
                }
                names.drop_with_alloc_elems(alloc);
                Ok(PipelineValue::List(list))
            }
        }
        "check" => {
            let opt_rec = match args.len() {
                0 | 1 => Ok(args.as_slice().first()),
                _ => Err(PipelineError::new_in("`.check([.{ ... }])` takes 0 or 1 arguments", alloc)),
            };
            match opt_rec {
                Err(e) => Err(e),
                Ok(rec) => dispatch_check_batch(&cs, rec, ctx, alloc)
                    .map(|()| PipelineValue::CrateSet(cs.clone_in(alloc))),
            }
        }
        "build" => {
            let opt_rec = match args.len() {
                0 | 1 => Ok(args.as_slice().first()),
                _ => Err(PipelineError::new_in("`.build([.{ ... }])` takes 0 or 1 arguments", alloc)),
            };
            match opt_rec {
                Err(e) => Err(e),
                Ok(rec) => dispatch_build_batch(&cs, rec, ctx, alloc)
                    .map(|()| PipelineValue::CrateSet(cs.clone_in(alloc))),
            }
        }
        "test" => {
            let opt_rec = match args.len() {
                0 | 1 => Ok(args.as_slice().first()),
                _ => Err(PipelineError::new_in("`.test([.{ ... }])` takes 0 or 1 arguments", alloc)),
            };
            match opt_rec {
                Err(e) => Err(e),
                Ok(rec) => dispatch_test_batch(&cs, rec, ctx, alloc)
                    .map(|()| PipelineValue::CrateSet(cs.clone_in(alloc))),
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown CrateSet method `.", alloc);
            msg.push_str(other, alloc);
            msg.push_str(
                "` (known: named, package, deps, rdeps, direct_deps, direct_rdeps, changed, where, union, intersect, minus, fixpoint, reachable_from, sccs, cycles, edges, inspect, table, count, names, check, build, test)",
                alloc,
            );
            Err(PipelineError { message: msg })
        }
    };

    cs.free(alloc);
    args.drop_with_alloc_elems(alloc);
    res
}

fn filter_cycle_rows(
    table: TableValue,
    alloc: Alloc<'_>,
) -> TableValue {
    let is_cycle_col = table.col_index("is_cycle");
    let mut columns = CompactVec::with_capacity(table.columns.len().min(MAX_PREALLOC), alloc);
    for c in table.columns.iter() {
        columns.push(CompactString::from_str(c.as_str(), alloc), alloc);
    }
    let mut rows: CompactVec<CompactVec<CellValue>> = CompactVec::new();
    for r in table.rows.iter() {
        let keep = is_cycle_col
            .and_then(|ci| r.as_slice().get(ci))
            .is_some_and(|cell| matches!(cell, CellValue::Bool(true)));
        if keep {
            let mut row = CompactVec::with_capacity(r.len().min(MAX_PREALLOC), alloc);
            for cell in r.iter() {
                row.push(cell.clone_in(alloc), alloc);
            }
            rows.push(row, alloc);
        }
    }
    table.free(alloc);
    TableValue::new(columns, rows)
}

fn eval_store_usage_call<H: PipelineHost>(
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    if ctx.in_pure_callback {
        return Err(PipelineError::new_in(
            "`store.usage(...)` cannot be called inside a pure `.where(...)` / `.fixpoint(...)` callback",
            alloc,
        ));
    }
    let args = parse_call_args(p, ctx, alloc)?;
    let query_res = if args.is_empty() {
        Ok(StoreUsageQuery::default())
    } else if let [options] = args.as_slice() {
        decode_store_usage_query(options, alloc)
    } else {
        Err(PipelineError::new_in(
            "`store.usage(...)` expects 0 or 1 options record (e.g. `store.usage(.{ depth: 2, by: .Kind })`)",
            alloc,
        ))
    };
    args.drop_with_alloc_elems(alloc);
    let query = query_res?;
    if ctx.short_circuit_skip || !ctx.all_actions_ok() {
        return Ok(PipelineValue::Table(TableValue::new(CompactVec::new(), CompactVec::new())));
    }
    ctx.host
        .store_usage(&query, ctx.format, alloc)
        .map(PipelineValue::Table)
        .map_err(|message| PipelineError { message })
}

fn integer_option<T: Copy + TryFrom<i64, Error = core::num::TryFromIntError>>(
    value: &PipelineValue,
    requirement: &str,
    valid: impl FnOnce(T) -> bool,
    alloc: Alloc<'_>,
) -> Result<T, PipelineError> {
    let PipelineValue::Int(n) = value else {
        return Err(PipelineError::new_in(requirement, alloc));
    };
    match T::try_from(*n) {
        Ok(number) => {
            if valid(number) {
                return Ok(number);
            }
            let mut message = CompactString::from_str(requirement, alloc);
            message.push_str(", got ", alloc);
            push_i64(&mut message, *n, alloc);
            Err(PipelineError { message })
        }
        Err(err) => {
            let message = blaze_own::text::format(alloc, core::format_args!("{requirement}, got {n}: {err}"));
            Err(PipelineError::new_in(message.as_str(), alloc))
        }
    }
}

fn decode_store_usage_query(
    val: &PipelineValue,
    alloc: Alloc<'_>,
) -> Result<StoreUsageQuery, PipelineError> {
    let PipelineValue::Record { type_tag, fields } = val else {
        return Err(PipelineError::new_in(
            "`store.usage(...)` expects an options record `.{ depth: 2, by: .Kind, top: 24 }`",
            alloc,
        ));
    };
    if type_tag.as_ref().is_some_and(|tag| tag.as_str() != "StoreUsageQuery") {
        return Err(PipelineError::new_in(
            "`store.usage(...)` expects an untagged record `.{ ... }` or `StoreUsageQuery { ... }`",
            alloc,
        ));
    }
    let mut query = StoreUsageQuery::default();
    for f in fields.iter() {
        match f.key.as_str() {
            "depth" => {
                query.depth = integer_option(
                    &f.value,
                    "`store.usage` `depth` must be an integer in 0..=16",
                    |n| n <= 16,
                    alloc,
                )?;
            }
            "top" => {
                query.top = integer_option(
                    &f.value,
                    "`store.usage` `top` must be an integer in 1..=256",
                    |n| (1..=256).contains(&n),
                    alloc,
                )?;
            }
            "by" => {
                let PipelineValue::Text(s) = &f.value else {
                    return Err(PipelineError::new_in(
                        "`store.usage` `by` must be `.Hybrid`, `.Kind`, `.Path`, or `.Crate`",
                        alloc,
                    ));
                };
                query.by = StoreUsageBy::parse(s.as_str()).ok_or_else(|| {
                    PipelineError::new_in(
                        "invalid `store.usage` `by` mode (valid: `.Hybrid`, `.Kind`, `.Path`, `.Crate`)",
                        alloc,
                    )
                })?;
            }
            unknown => {
                let mut msg = CompactString::from_str("unknown `store.usage` option `", alloc);
                msg.push_str(unknown, alloc);
                msg.push_str("` (known: depth, top, by)", alloc);
                return Err(PipelineError { message: msg });
            }
        }
    }
    Ok(query)
}

fn eval_runs_method_call<H: PipelineHost>(
    method: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    if ctx.in_pure_callback {
        return Err(PipelineError::new_in(
            "`runs.*` cannot be called inside a pure `.where(...)` / `.fixpoint(...)` callback",
            alloc,
        ));
    }
    let args = parse_call_args(p, ctx, alloc)?;
    let res = match method {
        "last" | "spans" | "kpis" if ctx.short_circuit_skip || !ctx.all_actions_ok() => {
            Ok(PipelineValue::Table(TableValue::new(CompactVec::new(), CompactVec::new())))
        }
        "last" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`runs.last()` takes 0 arguments", alloc))
            } else {
                match ctx.host.load_run_telemetry(alloc) {
                    Ok(telemetry) => {
                        let tbl = parse_run_last_table(&telemetry, alloc);
                        telemetry.free(alloc);
                        Ok(PipelineValue::Table(tbl))
                    }
                    Err(message) => Err(PipelineError { message }),
                }
            }
        }
        "spans" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`runs.spans()` takes 0 arguments", alloc))
            } else {
                match ctx.host.load_run_telemetry(alloc) {
                    Ok(telemetry) => {
                        let tbl = parse_run_spans_table(&telemetry, alloc);
                        telemetry.free(alloc);
                        Ok(PipelineValue::Table(tbl))
                    }
                    Err(message) => Err(PipelineError { message }),
                }
            }
        }
        "kpis" => {
            let filter_res: Result<Option<&str>, PipelineError> = if args.is_empty() {
                Ok(None)
            } else if args.len() == 1 {
                if let Some(PipelineValue::Text(s)) = args.as_slice().first() {
                    Ok(Some(s.as_str()))
                } else {
                    Err(PipelineError::new_in(
                        "`runs.kpis(crate_name)` expects a crate name string (e.g. `runs.kpis(\"blaze-cli\")`)",
                        alloc,
                    ))
                }
            } else {
                Err(PipelineError::new_in(
                    "`runs.kpis(...)` expects 0 or 1 crate name string argument",
                    alloc,
                ))
            };
            match filter_res {
                Err(e) => Err(e),
                Ok(crate_filter) => match ctx.host.load_kpi_ledger(alloc) {
                    Ok(ledger) => {
                        let out = parse_kpis_table(&ledger, crate_filter, alloc)
                            .map(PipelineValue::Table)
                            .map_err(|message| PipelineError { message });
                        ledger.free(alloc);
                        out
                    }
                    Err(message) => Err(PipelineError { message }),
                },
            }
        }
        "ab" => {
            if args.len() != 1 {
                Err(PipelineError::new_in(
                    "`runs.ab(...)` expects 1 options record (e.g. `runs.ab(.{ a: \"main\", b: \"HEAD\", cmd: \"blaze check\", pairs: 6 })`)",
                    alloc,
                ))
            } else {
                match args.as_slice().first()
                    .ok_or_else(|| PipelineError::new_in("missing runs.ab options", alloc))
                    .and_then(|options| decode_ab_request(options, alloc))
                {
                    Err(e) => Err(e),
                    Ok(req) if ctx.short_circuit_skip || !ctx.all_actions_ok() => {
                        req.free(alloc);
                        Ok(PipelineValue::Table(TableValue::new(CompactVec::new(), CompactVec::new())))
                    }
                    Ok(req) => match ctx.host.run_ab(&req, alloc) {
                        Ok(obs) => {
                            let result = if obs.len() == req.pairs && obs.iter().enumerate().all(|(i, s)| {
                                s.pair_index == i
                                    && s.a_wall_ms.is_finite() && s.a_wall_ms >= 0.0
                                    && s.b_wall_ms.is_finite() && s.b_wall_ms >= 0.0
                            }) {
                                Ok(PipelineValue::Table(analyze_ab_table(&req, obs.as_slice(), alloc)))
                            } else {
                                Err(PipelineError::new_in("invalid or incomplete runs.ab observations", alloc))
                            };
                            obs.free(alloc);
                            req.free(alloc);
                            result
                        }
                        Err(message) => {
                            req.free(alloc);
                            Err(PipelineError { message })
                        }
                    },
                }
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown `runs` method `.", alloc);
            msg.push_str(other, alloc);
            msg.push_str(
                "` (known: `runs.last()`, `runs.spans()`, `runs.kpis(...)`, `runs.ab(.{ a, b, cmd, pairs })`)",
                alloc,
            );
            Err(PipelineError { message: msg })
        }
    };
    args.drop_with_alloc_elems(alloc);
    res
}

fn decode_ab_request(
    val: &PipelineValue,
    alloc: Alloc<'_>,
) -> Result<AbRequest, PipelineError> {
    let PipelineValue::Record { type_tag, fields } = val else {
        return Err(PipelineError::new_in(
            "`runs.ab(...)` expects an options record `.{ a: \"main\", b: \"HEAD\", cmd: \"...\", pairs: 6 }`",
            alloc,
        ));
    };
    if type_tag.as_ref().is_some_and(|tag| tag.as_str() != "AbRequest") {
        return Err(PipelineError::new_in(
            "`runs.ab(...)` expects an untagged record `.{ ... }` or `AbRequest { ... }`",
            alloc,
        ));
    }
    let mut rev_a: Option<&str> = None;
    let mut rev_b: Option<&str> = None;
    let mut cmd: Option<&str> = None;
    let mut pairs: usize = 6;
    let mut seed: u64 = DEFAULT_AB_SEED;

    for f in fields.iter() {
        match f.key.as_str() {
            "a" => {
                let invalid = || PipelineError::new_in("`runs.ab` `a` must be a non-empty revision string", alloc);
                let PipelineValue::Text(s) = &f.value else { return Err(invalid()) };
                if s.is_empty() {
                    return Err(invalid());
                }
                rev_a = Some(s.as_str());
            }
            "b" => {
                let invalid = || PipelineError::new_in("`runs.ab` `b` must be a non-empty revision string", alloc);
                let PipelineValue::Text(s) = &f.value else { return Err(invalid()) };
                if s.is_empty() {
                    return Err(invalid());
                }
                rev_b = Some(s.as_str());
            }
            "cmd" => {
                let invalid = || PipelineError::new_in("`runs.ab` `cmd` must be a non-empty command string", alloc);
                let PipelineValue::Text(s) = &f.value else { return Err(invalid()) };
                if s.is_empty() {
                    return Err(invalid());
                }
                cmd = Some(s.as_str());
            }
            "pairs" => {
                pairs = integer_option(
                    &f.value,
                    "`runs.ab` `pairs` must be an integer in 1..=64",
                    |n| (1..=MAX_AB_PAIRS).contains(&n),
                    alloc,
                )?;
            }
            "seed" => {
                seed = integer_option(
                    &f.value,
                    "`runs.ab` `seed` must be a non-negative integer",
                    |_| true,
                    alloc,
                )?;
            }
            unknown => {
                let mut msg = CompactString::from_str("unknown `runs.ab` option `", alloc);
                msg.push_str(unknown, alloc);
                msg.push_str("` (known: a, b, cmd, pairs, seed)", alloc);
                return Err(PipelineError { message: msg });
            }
        }
    }

    let Some(a) = rev_a else {
        return Err(PipelineError::new_in("`runs.ab` requires `a` revision string", alloc));
    };
    let Some(b) = rev_b else {
        return Err(PipelineError::new_in("`runs.ab` requires `b` revision string", alloc));
    };
    let Some(c) = cmd else {
        return Err(PipelineError::new_in("`runs.ab` requires `cmd` command string", alloc));
    };
    Ok(AbRequest {
        rev_a: CompactString::from_str(a, alloc),
        rev_b: CompactString::from_str(b, alloc),
        cmd: CompactString::from_str(c, alloc),
        pairs,
        seed,
    })
}

fn eval_fixpoint_call<H: PipelineHost>(
    recv: Option<CrateSet>,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let args = match parse_call_args(p, ctx, alloc) {
        Ok(a) => a,
        Err(e) => {
            recv.drop_with(alloc);
            return Err(e);
        }
    };

    // Supports both `fixpoint(seed, |s| step)` AND `seed.fixpoint(|s| step)`.
    let (seed, closure_arg_idx) = match (recv, args.len()) {
        (Some(r), 1) => (r, 0),
        (None, 2) => {
            let Some(PipelineValue::CrateSet(s)) = args.as_slice().first() else {
                args.drop_with_alloc_elems(alloc);
                return Err(PipelineError::new_in(
                    "`fixpoint(seed, |s| ...)` expects a CrateSet as its first argument",
                    alloc,
                ));
            };
            (s.clone_in(alloc), 1)
        }
        (Some(r), 2) => {
            r.free(alloc);
            let Some(PipelineValue::CrateSet(s)) = args.as_slice().first() else {
                args.drop_with_alloc_elems(alloc);
                return Err(PipelineError::new_in(
                    "`crates.fixpoint(seed, |s| ...)` expects a CrateSet seed",
                    alloc,
                ));
            };
            (s.clone_in(alloc), 1)
        }
        (r @ (Some(_) | None), _) => {
            r.drop_with(alloc);
            args.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in(
                "`fixpoint` expects `(seed, |s| step)` or `seed.fixpoint(|s| step)`",
                alloc,
            ));
        }
    };

    let Some(PipelineValue::Closure(cl)) = args.as_slice().get(closure_arg_idx) else {
        seed.free(alloc);
        args.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in(
            "`fixpoint` step must be a 1-argument closure `|s| ...`",
            alloc,
        ));
    };
    let [param] = cl.params.as_slice() else {
        seed.free(alloc);
        args.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in(
            "`fixpoint` closure must take exactly 1 parameter (`|s| ...`)",
            alloc,
        ));
    };

    let catalog = ctx.catalog;
    let outer = ctx.push_captures(cl, alloc);
    let res = fixpoint_crates(
        catalog,
        seed,
        |current| {
            let base = ctx.locals.len();
            ctx.push_local(
                param.as_str(),
                LocalValue::Pipeline(PipelineValue::CrateSet(current.clone_in(alloc))),
                alloc,
            );
            let step_val = eval_snippet_expr(cl.body_src.as_str(), ctx, alloc);
            ctx.pop_locals(base, alloc);
            match step_val? {
                PipelineValue::CrateSet(next) => Ok(next),
                other @ (PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_)
                | PipelineValue::Float(_) | PipelineValue::Text(_) | PipelineValue::List(_)
                | PipelineValue::Record { .. } | PipelineValue::Table(_) | PipelineValue::Closure(_)
                | PipelineValue::EphemeralHandle { .. }) => {
                    let ty = other.type_name();
                    other.free(alloc);
                    let mut msg = CompactString::from_str("`fixpoint` step must return a CrateSet, got ", alloc);
                    msg.push_str(ty, alloc);
                    Err(PipelineError { message: msg })
                }
            }
        },
        alloc,
    );
    ctx.pop_locals(outer, alloc);
    args.drop_with_alloc_elems(alloc);
    res.map(PipelineValue::CrateSet)
}

fn eval_reachable_from_call<H: PipelineHost>(
    recv: Option<CrateSet>,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let args = match parse_call_args(p, ctx, alloc) {
        Ok(a) => a,
        Err(e) => {
            recv.drop_with(alloc);
            return Err(e);
        }
    };

    let (seed, edge_idx) = match (recv, args.len()) {
        (Some(r), 1) => (r, 0),
        (None, 2) => {
            let Some(PipelineValue::CrateSet(s)) = args.as_slice().first() else {
                args.drop_with_alloc_elems(alloc);
                return Err(PipelineError::new_in(
                    "`reachable_from(seed, edge)` expects a CrateSet as its first argument",
                    alloc,
                ));
            };
            (s.clone_in(alloc), 1)
        }
        (Some(r), 2) => {
            r.free(alloc);
            let Some(PipelineValue::CrateSet(s)) = args.as_slice().first() else {
                args.drop_with_alloc_elems(alloc);
                return Err(PipelineError::new_in(
                    "`crates.reachable_from(seed, edge)` expects a CrateSet seed",
                    alloc,
                ));
            };
            (s.clone_in(alloc), 1)
        }
        (r @ (Some(_) | None), _) => {
            r.drop_with(alloc);
            args.drop_with_alloc_elems(alloc);
            return Err(PipelineError::new_in(
                "`reachable_from` expects `(seed, edge)` where edge is \"deps\"|\"rdeps\"|\"both\" or `|a, b| ...`",
                alloc,
            ));
        }
    };

    let catalog = ctx.catalog;
    let Some(edge) = args.as_slice().get(edge_idx) else {
        seed.free(alloc);
        args.drop_with_alloc_elems(alloc);
        return Err(PipelineError::new_in("missing reachable_from edge", alloc));
    };
    let res = match edge {
        PipelineValue::Text(mode) => match mode.as_str() {
            "deps" => Ok(seed.reachable_workspace(catalog, true, false, alloc)),
            "rdeps" => Ok(seed.reachable_workspace(catalog, false, true, alloc)),
            "both" => Ok(seed.reachable_workspace(catalog, true, true, alloc)),
            other => {
                let mut msg = CompactString::from_str("unknown edge relation `", alloc);
                msg.push_str(other, alloc);
                msg.push_str("` (expected \"deps\", \"rdeps\", \"both\", or a closure `|a, b| ...`)", alloc);
                Err(PipelineError { message: msg })
            }
        },
        PipelineValue::Closure(cl) => {
            if let [left, right] = cl.params.as_slice() {
                let outer = ctx.push_captures(cl, alloc);
                let result = reachable_from_edge(
                    catalog,
                    &seed,
                    |a, b| {
                        let base = ctx.locals.len();
                        ctx.push_local(left.as_str(), LocalValue::CrateIdx(a), alloc);
                        ctx.push_local(right.as_str(), LocalValue::CrateIdx(b), alloc);
                        let val = eval_snippet_expr(cl.body_src.as_str(), ctx, alloc);
                        ctx.pop_locals(base, alloc);
                        let v = val?;
                        let keep = as_bool(&v, alloc);
                        v.free(alloc);
                        keep
                    },
                    alloc,
                );
                ctx.pop_locals(outer, alloc);
                result
            } else {
                Err(PipelineError::new_in(
                    "`reachable_from` edge closure must take 2 parameters (`|a, b| ...`)",
                    alloc,
                ))
            }
        }
        PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_) | PipelineValue::Float(_)
        | PipelineValue::List(_) | PipelineValue::CrateSet(_) | PipelineValue::Table(_)
        | PipelineValue::Record { .. } | PipelineValue::EphemeralHandle { .. } => Err(PipelineError::new_in(
            "`reachable_from` edge must be \"deps\", \"rdeps\", \"both\", or a closure `|a, b| ...`",
            alloc,
        )),
    };

    seed.free(alloc);
    args.drop_with_alloc_elems(alloc);
    res.map(PipelineValue::CrateSet)
}

fn eval_crate_where<H: PipelineHost>(
    cs: &CrateSet,
    cl: &PersistedClosure,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<CrateSet, PipelineError> {
    let [param] = cl.params.as_slice() else {
        return Err(PipelineError::new_in("`.where(|c| ...)` closure must take 1 parameter", alloc));
    };
    let param = param.as_str();
    let body = cl.body_src.as_str();
    let outer = ctx.push_captures(cl, alloc);
    let mut kept = CompactVec::new();
    for &idx in cs.indices() {
        let base = ctx.locals.len();
        ctx.push_local(param, LocalValue::CrateIdx(idx), alloc);
        let res = eval_snippet_expr(body, ctx, alloc);
        ctx.pop_locals(base, alloc);
        let v = match res {
            Ok(v) => v,
            Err(e) => {
                kept.free(alloc);
                ctx.pop_locals(outer, alloc);
                return Err(e);
            }
        };
        let pass = match as_bool(&v, alloc) {
            Ok(b) => b,
            Err(e) => {
                v.free(alloc);
                kept.free(alloc);
                ctx.pop_locals(outer, alloc);
                return Err(e);
            }
        };
        v.free(alloc);
        if pass {
            kept.push(idx, alloc);
        }
    }
    ctx.pop_locals(outer, alloc);
    Ok(CrateSet::from_indices_topo(ctx.catalog, kept, alloc))
}

fn eval_table_method<H: PipelineHost>(
    mut tb: TableValue,
    method: &str,
    p: &mut Parser<'_, '_>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    let args = match parse_call_args(p, ctx, alloc) {
        Ok(a) => a,
        Err(e) => {
            tb.free(alloc);
            return Err(e);
        }
    };

    let res: Result<PipelineValue, PipelineError> = match method {
        "where" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`Table.where(|r| ...)` expects 1 closure argument", alloc))
            } else if let Some(PipelineValue::Closure(cl)) = args.as_slice().first() {
                eval_table_where(&tb, cl, ctx, alloc).map(PipelineValue::Table)
            } else {
                Err(PipelineError::new_in("`Table.where(...)` expects a closure `|r| ...`", alloc))
            }
        }
        "sort_by" | "sort_by_desc" => {
            let desc = method == "sort_by_desc";
            if args.len() != 1 {
                Err(PipelineError::new_in("`sort_by(col)` expects 1 column name argument", alloc))
            } else if let Some(PipelineValue::Text(col)) = args.as_slice().first() {
                if !tb.sort_by_col(col.as_str(), desc) {
                    let mut msg = CompactString::from_str("unknown table column `", alloc);
                    msg.push_str(col.as_str(), alloc);
                    msg.push('`', alloc);
                    Err(PipelineError { message: msg })
                } else {
                    let mut out = tb.clone_rows_in(alloc);
                    let mut step = CompactString::from_str("Sort(", alloc);
                    step.push_str(col.as_str(), alloc);
                    step.push_str(if desc { " DESC)" } else { " ASC)" }, alloc);
                    out.push_plan_step(step.as_str(), alloc);
                    step.free(alloc);
                    Ok(PipelineValue::Table(out))
                }
            } else {
                Err(PipelineError::new_in("`sort_by(col)` expects a column name string", alloc))
            }
        }
        "take" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`take(n)` expects 1 non-negative integer argument", alloc))
            } else if let Some(PipelineValue::Int(n)) = args.as_slice().first() {
                let n = *n;
                match usize::try_from(n) {
                    Ok(count) => {
                        tb.take_rows(count, alloc);
                        let mut out = tb.clone_rows_in(alloc);
                        let mut step = CompactString::from_str("Limit(", alloc);
                        push_i64(&mut step, n, alloc);
                        step.push(')', alloc);
                        out.push_plan_step(step.as_str(), alloc);
                        step.free(alloc);
                        Ok(PipelineValue::Table(out))
                    }
                    Err(_) => Err(PipelineError::new_in(
                        "`take(n)` expects a non-negative integer within usize range",
                        alloc,
                    )),
                }
            } else {
                Err(PipelineError::new_in("`take(n)` expects a non-negative integer", alloc))
            }
        }
        "count" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`count()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Int(i64::try_from(tb.row_count()).unwrap_or(i64::MAX)))
            }
        }
        "distinct" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`distinct()` takes 0 arguments", alloc))
            } else {
                let mut out = tb.distinct(alloc);
                out.copy_plan_from(&tb, alloc);
                out.push_plan_step("Distinct()", alloc);
                Ok(PipelineValue::Table(out))
            }
        }
        "project" => {
            if args.len() != 1 {
                Err(PipelineError::new_in("`project([\"col1\", ...])` expects 1 list argument", alloc))
            } else if let Some(PipelineValue::List(items)) = args.as_slice().first() {
                let mut cols = CompactVec::with_capacity(items.len().min(MAX_PREALLOC), alloc);
                let mut ok = true;
                for it in items.iter() {
                    if let PipelineValue::Text(s) = it {
                        cols.push(s.as_str(), alloc);
                    } else {
                        ok = false;
                        break;
                    }
                }
                let out = if !ok {
                    Err(PipelineError::new_in("`project` expects a list of column name strings", alloc))
                } else if let Some(mut proj) = tb.project(cols.as_slice(), alloc) {
                    proj.copy_plan_from(&tb, alloc);
                    let mut step = CompactString::from_str("Project([", alloc);
                    for (i, &c) in cols.iter().enumerate() {
                        if i > 0 {
                            step.push_str(", ", alloc);
                        }
                        step.push_str(c, alloc);
                    }
                    step.push_str("])", alloc);
                    proj.push_plan_step(step.as_str(), alloc);
                    step.free(alloc);
                    Ok(PipelineValue::Table(proj))
                } else {
                    Err(PipelineError::new_in("`project`: unknown column name", alloc))
                };
                cols.free(alloc);
                out
            } else {
                Err(PipelineError::new_in("`project` expects a list of column name strings", alloc))
            }
        }
        "join" => {
            if args.len() != 3 {
                Err(PipelineError::new_in("`join(other, left_col, right_col)` expects 3 arguments", alloc))
            } else if let [
                PipelineValue::Table(other),
                PipelineValue::Text(lcol),
                PipelineValue::Text(rcol),
            ] = args.as_slice()
            {
                match tb.equi_join(other, lcol.as_str(), rcol.as_str(), alloc) {
                    Some(mut joined) => {
                        joined.copy_plan_from(&tb, alloc);
                        let mut step = CompactString::from_str("HashJoin(", alloc);
                        step.push_str(lcol.as_str(), alloc);
                        step.push_str(" == ", alloc);
                        step.push_str(rcol.as_str(), alloc);
                        step.push(')', alloc);
                        joined.push_plan_step(step.as_str(), alloc);
                        step.free(alloc);
                        Ok(PipelineValue::Table(joined))
                    }
                    None => Err(PipelineError::new_in(
                        "`join`: unknown join column name, ambiguous columns, malformed row, or output limit exceeded",
                        alloc,
                    )),
                }
            } else {
                Err(PipelineError::new_in(
                    "`join(other, left_col, right_col)` expects `(Table, String, String)`",
                    alloc,
                ))
            }
        }
        "bottlenecks" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`bottlenecks()` takes 0 arguments", alloc))
            } else {
                rank_bottlenecks_table(&tb, alloc)
                    .map(PipelineValue::Table)
                    .map_err(|message| PipelineError { message })
            }
        }
        "changepoints" => {
            if args.is_empty() {
                detect_changepoints_table(&tb, None, alloc)
                    .map(PipelineValue::Table)
                    .map_err(|message| PipelineError { message })
            } else if args.len() == 1 {
                if let Some(PipelineValue::Text(metric)) = args.as_slice().first() {
                    detect_changepoints_table(&tb, Some(metric.as_str()), alloc)
                        .map(PipelineValue::Table)
                        .map_err(|message| PipelineError { message })
                } else {
                    Err(PipelineError::new_in(
                        "`changepoints(metric)` expects a metric column name string (default: \"cold_ms\")",
                        alloc,
                    ))
                }
            } else {
                Err(PipelineError::new_in(
                    "`changepoints(...)` expects 0 or 1 metric name argument",
                    alloc,
                ))
            }
        }
        "explain" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`explain()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Text(tb.explain_in(alloc)))
            }
        }
        "to_tab" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`to_tab()` takes 0 arguments", alloc))
            } else {
                Ok(PipelineValue::Text(tb.render_tab_in(alloc)))
            }
        }
        "to_json" => {
            if !args.is_empty() {
                Err(PipelineError::new_in("`to_json()` takes 0 arguments", alloc))
            } else {
                let val = tb.to_data_value(alloc);
                match to_string_in(&val, JsonWriteOptions::COMPACT, alloc) {
                    Ok(s) => Ok(PipelineValue::Text(CompactString::from_str(s.as_str(), alloc))),
                    Err(_) => Err(PipelineError::new_in("failed to encode table as JSON", alloc)),
                }
            }
        }
        other => {
            let mut msg = CompactString::from_str("unknown Table method `.", alloc);
            msg.push_str(other, alloc);
            msg.push_str(
                "` (known: where, sort_by, sort_by_desc, take, count, distinct, project, join, bottlenecks, changepoints, explain, to_tab, to_json)",
                alloc,
            );
            Err(PipelineError { message: msg })
        }
    };

    tb.free(alloc);
    args.drop_with_alloc_elems(alloc);
    res
}

fn eval_table_where<H: PipelineHost>(
    tb: &TableValue,
    cl: &PersistedClosure,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<TableValue, PipelineError> {
    let [param] = cl.params.as_slice() else {
        return Err(PipelineError::new_in("`Table.where(|r| ...)` closure must take 1 parameter", alloc));
    };
    let param = param.as_str();
    let body = cl.body_src.as_str();
    let outer = ctx.push_captures(cl, alloc);

    let mut columns = CompactVec::with_capacity(tb.columns.len().min(MAX_PREALLOC), alloc);
    for c in tb.columns.iter() {
        columns.push(CompactString::from_str(c.as_str(), alloc), alloc);
    }
    let mut rows: CompactVec<CompactVec<CellValue>> = CompactVec::new();

    for r in tb.rows.iter() {
        let mut rcols = CompactVec::with_capacity(tb.columns.len().min(MAX_PREALLOC), alloc);
        for c in tb.columns.iter() {
            rcols.push(CompactString::from_str(c.as_str(), alloc), alloc);
        }
        let mut rcells = CompactVec::with_capacity(r.len().min(MAX_PREALLOC), alloc);
        for cell in r.iter() {
            rcells.push(cell.clone_in(alloc), alloc);
        }
        let base = ctx.locals.len();
        ctx.push_local(param, LocalValue::TableRow { columns: rcols, cells: rcells }, alloc);
        let res = eval_snippet_expr(body, ctx, alloc);
        ctx.pop_locals(base, alloc);
        let v = match res {
            Ok(v) => v,
            Err(e) => {
                TableValue::new(columns, rows).free(alloc);
                ctx.pop_locals(outer, alloc);
                return Err(e);
            }
        };
        let keep = match as_bool(&v, alloc) {
            Ok(b) => b,
            Err(e) => {
                v.free(alloc);
                TableValue::new(columns, rows).free(alloc);
                ctx.pop_locals(outer, alloc);
                return Err(e);
            }
        };
        v.free(alloc);
        if keep {
            let mut row = CompactVec::with_capacity(r.len().min(MAX_PREALLOC), alloc);
            for cell in r.iter() {
                row.push(cell.clone_in(alloc), alloc);
            }
            rows.push(row, alloc);
        }
    }

    ctx.pop_locals(outer, alloc);
    let mut out = TableValue::new(columns, rows);
    out.copy_plan_from(tb, alloc);
    let mut step = CompactString::from_str("Filter(pure: ", alloc);
    step.push_str(body, alloc);
    step.push(')', alloc);
    out.push_plan_step(step.as_str(), alloc);
    step.free(alloc);
    Ok(out)
}

fn eval_snippet_expr<H: PipelineHost>(
    src: &str,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<PipelineValue, PipelineError> {
    if usize::from(ctx.depth) >= MAX_PIPELINE_DEPTH || !charge_bytes(&mut ctx.remaining, src.len()) {
        return Err(PipelineError::new_in("pipeline callback size or depth limit exceeded", alloc));
    }
    let toks = pipeline_tokens(src, alloc)?;
    let mut p = Parser::new(src, toks.as_slice());
    let prev_pure = ctx.in_pure_callback;
    ctx.in_pure_callback = true;
    let res = eval_expr(&mut p, ctx, alloc);
    ctx.in_pure_callback = prev_pure;
    let trailing = p.peek();
    toks.free(alloc);
    match res {
        Ok(v) => {
            if let Some(extra) = trailing {
                let mut msg = CompactString::from_str("unexpected token `", alloc);
                msg.push_str(extra.text, alloc);
                msg.push_str("` inside closure", alloc);
                v.free(alloc);
                Err(PipelineError { message: msg })
            } else {
                Ok(v)
            }
        }
        Err(e) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// Batched parallel DAG action dispatch (ONE invocation per action!)
// ---------------------------------------------------------------------------

fn batch_crate_count(count: usize, alloc: Alloc<'_>) -> Result<u16, PipelineError> {
    u16::try_from(count).map_err(|_| PipelineError::new_in("action batch exceeds u16 crate count", alloc))
}

fn dispatch_check_batch<H: PipelineHost>(
    cs: &CrateSet,
    opt_rec: Option<&PipelineValue>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<(), PipelineError> {
    if ctx.in_pure_callback {
        return Err(PipelineError::new_in(
            "`.check(...)` cannot be called inside a pure predicate or fixpoint step",
            alloc,
        ));
    }
    let spec = build_check_spec_from_value(cs, ctx.catalog, opt_rec, alloc)?;
    if ctx.short_circuit_skip || !ctx.all_actions_ok() {
        return Ok(());
    }
    if cs.is_empty() {
        ctx.action_log.push(
            ActionLogRow {
                action: ActionKind::Check,
                crates_count: 0,
                mode: CompactString::from_str("empty", alloc),
                wall_ms: 0,
                summary: CompactString::from_str("empty CrateSet (0 crates matched)", alloc),
                result: None,
            },
            alloc,
        );
        return Ok(());
    }
    let crates_count = batch_crate_count(spec.packages.len(), alloc)?;
    let exec = ctx.host.execute_check(&spec, alloc);
    ctx.action_log.push(
        ActionLogRow {
            action: ActionKind::Check,
            crates_count,
            mode: CompactString::from_str("check", alloc),
            wall_ms: exec.wall_ms,
            summary: exec.summary,
            result: Some((exec.ok, exec.exit_code)),
        },
        alloc,
    );
    Ok(())
}

fn dispatch_build_batch<H: PipelineHost>(
    cs: &CrateSet,
    opt_rec: Option<&PipelineValue>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<(), PipelineError> {
    if ctx.in_pure_callback {
        return Err(PipelineError::new_in(
            "`.build(...)` cannot be called inside a pure predicate or fixpoint step",
            alloc,
        ));
    }
    let spec = build_spec_from_value(cs, ctx.catalog, opt_rec, alloc)?;
    if ctx.short_circuit_skip || !ctx.all_actions_ok() {
        return Ok(());
    }
    if cs.is_empty() {
        ctx.action_log.push(
            ActionLogRow {
                action: ActionKind::Build,
                crates_count: 0,
                mode: CompactString::from_str("empty", alloc),
                wall_ms: 0,
                summary: CompactString::from_str("empty CrateSet (0 crates matched)", alloc),
                result: None,
            },
            alloc,
        );
        return Ok(());
    }
    let crates_count = batch_crate_count(spec.packages.len(), alloc)?;
    let mode_label = CompactString::from_str(spec.emit.cli_str(), alloc);
    let exec = ctx.host.execute_build(&spec, alloc);
    ctx.action_log.push(
        ActionLogRow {
            action: ActionKind::Build,
            crates_count,
            mode: mode_label,
            wall_ms: exec.wall_ms,
            summary: exec.summary,
            result: Some((exec.ok, exec.exit_code)),
        },
        alloc,
    );
    Ok(())
}

fn dispatch_test_batch<H: PipelineHost>(
    cs: &CrateSet,
    opt_rec: Option<&PipelineValue>,
    ctx: &mut EvalCtx<'_, H>,
    alloc: Alloc<'_>,
) -> Result<(), PipelineError> {
    if ctx.in_pure_callback {
        return Err(PipelineError::new_in(
            "`.test(...)` cannot be called inside a pure predicate or fixpoint step",
            alloc,
        ));
    }
    let spec = build_test_spec_from_value(cs, ctx.catalog, opt_rec, alloc)?;
    if ctx.short_circuit_skip || !ctx.all_actions_ok() {
        return Ok(());
    }
    if cs.is_empty() {
        ctx.action_log.push(
            ActionLogRow {
                action: ActionKind::Test,
                crates_count: 0,
                mode: CompactString::from_str("empty", alloc),
                wall_ms: 0,
                summary: CompactString::from_str("empty CrateSet (0 crates matched)", alloc),
                result: None,
            },
            alloc,
        );
        return Ok(());
    }
    let crates_count = batch_crate_count(spec.packages.len(), alloc)?;
    let mode_label = match &spec.filter {
        Some(f) => CompactString::from_str(f.as_str(), alloc),
        None => CompactString::from_str("all", alloc),
    };
    let exec = ctx.host.execute_test(&spec, alloc);
    ctx.action_log.push(
        ActionLogRow {
            action: ActionKind::Test,
            crates_count,
            mode: mode_label,
            wall_ms: exec.wall_ms,
            summary: exec.summary,
            result: Some((exec.ok, exec.exit_code)),
        },
        alloc,
    );
    Ok(())
}

fn worker_count(value: &PipelineValue, alloc: Alloc<'_>) -> Result<u32, PipelineError> {
    integer_option(value, "`workers` must be an integer >= 1 within u32 range", |n| n > 0, alloc)
}

fn build_spec_from_value<'a>(
    cs: &CrateSet,
    catalog: &WorkspaceCatalog,
    opt_rec: Option<&PipelineValue>,
    alloc: Alloc<'a>,
) -> Result<BuildSpec<Alloc<'a>>, PipelineError> {
    let mut spec = BuildSpec::default_in(alloc);
    for &idx in cs.indices() {
        let krate = catalog.get(idx).ok_or_else(|| {
            PipelineError::new_in("stale CrateSet index outside the current workspace", alloc)
        })?;
        spec.packages.push(DataString::from_str_in(krate.name.as_str(), alloc));
    }
    let Some(val) = opt_rec else {
        return Ok(spec);
    };
    let PipelineValue::Record { type_tag, fields } = val else {
        return Err(PipelineError::new_in(
            "`.build(...)` expects a record `.{ emit: ..., profile: ... }` or `BuildSpec { ... }`",
            alloc,
        ));
    };
    if type_tag.as_ref().is_some_and(|tag| tag.as_str() != "BuildSpec") {
        return Err(PipelineError::new_in(
            "`.build(...)` expects an untagged record `.{ ... }` or `BuildSpec { ... }`",
            alloc,
        ));
    }

    // Pass 1: parse `profile` first so `emit: Standalone` resolves its default `LinkMode`.
    for f in fields.iter() {
        if f.key.as_str() == "profile" {
            let PipelineValue::Text(ref s) = f.value else {
                return Err(PipelineError::new_in("`profile` must be `Dev` or `Release`", alloc));
            };
            spec.profile = Profile::parse(s.as_str()).ok_or_else(|| {
                PipelineError::new_in("invalid `profile` (valid: `Dev`/`\"dev\"`, `Release`/`\"release\"`)", alloc)
            })?;
        }
    }

    // Pass 2: validate and apply every field strictly (unknown keys refused!).
    for f in fields.iter() {
        match f.key.as_str() {
            "profile" => {}
            "emit" => {
                spec.emit = decode_emit_from_pipeline_value(&f.value, spec.profile, alloc)?;
            }
            "bin" => {
                spec.bin = if let PipelineValue::Text(s) = &f.value {
                    Some(DataString::from_str_in(s.as_str(), alloc))
                } else if matches!(&f.value, PipelineValue::Null) {
                    None
                } else {
                    return Err(PipelineError::new_in("`bin` must be a string", alloc));
                };
            }
            "out" => {
                spec.out = if let PipelineValue::Text(s) = &f.value {
                    Some(DataString::from_str_in(s.as_str(), alloc))
                } else if matches!(&f.value, PipelineValue::Null) {
                    None
                } else {
                    return Err(PipelineError::new_in("`out` must be a string", alloc));
                };
            }
            "out_dir" => {
                spec.out_dir = if let PipelineValue::Text(s) = &f.value {
                    Some(DataString::from_str_in(s.as_str(), alloc))
                } else if matches!(&f.value, PipelineValue::Null) {
                    None
                } else {
                    return Err(PipelineError::new_in("`out_dir` must be a string", alloc));
                };
            }
            "pgo_profile" => {
                spec.pgo_profile = if let PipelineValue::Text(s) = &f.value {
                    Some(DataString::from_str_in(s.as_str(), alloc))
                } else if matches!(&f.value, PipelineValue::Null) {
                    None
                } else {
                    return Err(PipelineError::new_in("`pgo_profile` must be a string", alloc));
                };
            }
            "targets" => {
                let PipelineValue::List(items) = &f.value else {
                    return Err(PipelineError::new_in("`targets` must be a list of target triples", alloc));
                };
                for it in items.iter() {
                    let PipelineValue::Text(s) = it else {
                        return Err(PipelineError::new_in("`targets` entries must be strings", alloc));
                    };
                    spec.targets.push(DataString::from_str_in(s.as_str(), alloc));
                }
            }
            "opt_all" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`opt_all` must be a boolean", alloc));
                };
                spec.opt_all = b;
            }
            "allow_unsafe" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`allow_unsafe` must be a boolean", alloc));
                };
                spec.allow_unsafe = b;
            }
            "workers" => {
                spec.workers = Some(worker_count(&f.value, alloc)?);
            }
            "stats" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`stats` must be a boolean", alloc));
                };
                spec.debug.stats = b;
            }
            unknown => {
                let mut msg = CompactString::from_str("unknown BuildSpec field `", alloc);
                msg.push_str(unknown, alloc);
                msg.push_str(
                    "` (known: emit, profile, bin, targets, out, out_dir, pgo_profile, opt_all, allow_unsafe, workers, stats)",
                    alloc,
                );
                return Err(PipelineError { message: msg });
            }
        }
    }

    if let Err((field, reason)) = spec.validate() {
        let mut message = CompactString::from_str("invalid build option `", alloc);
        message.push_str(field, alloc);
        message.push_str("`: ", alloc);
        message.push_str(reason, alloc);
        return Err(PipelineError { message });
    }
    Ok(spec)
}

fn decode_emit_from_pipeline_value(
    val: &PipelineValue,
    profile: Profile,
    alloc: Alloc<'_>,
) -> Result<EmitMode, PipelineError> {
    match val {
        PipelineValue::Text(s) => {
            EmitMode::parse_cli_shorthand(s.as_str(), profile).map_err(|e| PipelineError::new_in(e, alloc))
        }
        PipelineValue::Record { type_tag, fields } => {
            let tag_is_standalone = type_tag.as_ref().is_some_and(|t| t.as_str() == "Standalone");
            if type_tag.is_some() && !tag_is_standalone {
                return Err(PipelineError::new_in(
                    "invalid `emit` record tag (expected `Standalone { link: Full | Incremental }`)",
                    alloc,
                ));
            }
            let kind_field = fields.iter().find(|f| f.key.as_str() == "kind");
            let kind_is_standalone = match kind_field {
                Some(kf) => matches!(&kf.value, PipelineValue::Text(s) if s.as_str() == "standalone"),
                None => false,
            };
            if kind_field.is_some() && !kind_is_standalone {
                return Err(PipelineError::new_in(
                    "invalid `emit` record `kind` (expected `\"standalone\"`)",
                    alloc,
                ));
            }
            if !tag_is_standalone && !kind_is_standalone {
                return Err(PipelineError::new_in(
                    "invalid `emit` record (expected `Jit`, `Precompiled`, `Bundle`, or `Standalone { link: Full | Incremental, lto: Thin | Full }`)",
                    alloc,
                ));
            }
            let mut link = LinkMode::default_for_profile(profile);
            let mut lto = LtoMode::Thin;
            for f in fields.iter() {
                match f.key.as_str() {
                    "kind" => {}
                    "link" => {
                        let PipelineValue::Text(ref ls) = f.value else {
                            return Err(PipelineError::new_in("`Standalone.link` must be `Full` or `Incremental`", alloc));
                        };
                        link = LinkMode::parse(ls.as_str()).ok_or_else(|| {
                            PipelineError::new_in("invalid `link` mode (valid: `Full`, `Incremental`)", alloc)
                        })?;
                    }
                    "lto" => {
                        let PipelineValue::Text(ref ls) = f.value else {
                            return Err(PipelineError::new_in("`Standalone.lto` must be `Thin` or `Full`", alloc));
                        };
                        lto = LtoMode::parse(ls.as_str()).ok_or_else(|| {
                            PipelineError::new_in("invalid `lto` mode (valid: `Thin`, `Full`)", alloc)
                        })?;
                    }
                    unknown => {
                        let mut msg = CompactString::from_str("unknown Standalone field `", alloc);
                        msg.push_str(unknown, alloc);
                        msg.push_str("` (known: link, lto)", alloc);
                        return Err(PipelineError { message: msg });
                    }
                }
            }
            Ok(EmitMode::Standalone { link, lto })
        }
        PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_) | PipelineValue::Float(_)
        | PipelineValue::List(_) | PipelineValue::CrateSet(_) | PipelineValue::Table(_)
        | PipelineValue::Closure(_) | PipelineValue::EphemeralHandle { .. } => Err(PipelineError::new_in(
            "`emit` must be `Jit`, `Precompiled`, `Bundle`, or `Standalone { link: Full | Incremental, lto: Thin | Full }`",
            alloc,
        )),
    }
}

fn build_test_spec_from_value<'a>(
    cs: &CrateSet,
    catalog: &WorkspaceCatalog,
    opt_rec: Option<&PipelineValue>,
    alloc: Alloc<'a>,
) -> Result<TestSpec<Alloc<'a>>, PipelineError> {
    let mut spec = TestSpec::default_in(alloc);
    for &idx in cs.indices() {
        let krate = catalog.get(idx).ok_or_else(|| {
            PipelineError::new_in("stale CrateSet index outside the current workspace", alloc)
        })?;
        spec.packages.push(DataString::from_str_in(krate.name.as_str(), alloc));
    }
    let Some(val) = opt_rec else {
        return Ok(spec);
    };
    let PipelineValue::Record { type_tag, fields } = val else {
        return Err(PipelineError::new_in(
            "`.test(...)` expects a record `.{ filter: \"...\", workers: ... }` or `TestSpec { ... }`",
            alloc,
        ));
    };
    if type_tag.as_ref().is_some_and(|tag| tag.as_str() != "TestSpec") {
        return Err(PipelineError::new_in(
            "`.test(...)` expects an untagged record `.{ ... }` or `TestSpec { ... }`",
            alloc,
        ));
    }
    for f in fields.iter() {
        match f.key.as_str() {
            "filter" => {
                spec.filter = if let PipelineValue::Text(s) = &f.value {
                    blaze_api::validate_test_filter(s.as_str())
                        .map_err(|msg| PipelineError::new_in(msg, alloc))?;
                    Some(DataString::from_str_in(s.as_str(), alloc))
                } else if matches!(&f.value, PipelineValue::Null) {
                    None
                } else {
                    return Err(PipelineError::new_in("`filter` must be a string", alloc));
                };
            }
            "workers" => {
                spec.workers = Some(worker_count(&f.value, alloc)?);
            }
            "lib" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`lib` must be a boolean", alloc));
                };
                spec.lib = b;
            }
            "doc" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`doc` must be a boolean", alloc));
                };
                spec.doc = b;
            }
            "fail_fast" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`fail_fast` must be a boolean", alloc));
                };
                spec.fail_fast = Some(b);
            }
            "allow_unsafe" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`allow_unsafe` must be a boolean", alloc));
                };
                spec.allow_unsafe = b;
            }
            "stats" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`stats` must be a boolean", alloc));
                };
                spec.debug.stats = b;
            }
            unknown => {
                let mut msg = CompactString::from_str("unknown TestSpec field `", alloc);
                msg.push_str(unknown, alloc);
                msg.push_str(
                    "` (known: filter, workers, lib, doc, fail_fast, allow_unsafe, stats)",
                    alloc,
                );
                return Err(PipelineError { message: msg });
            }
        }
    }
    Ok(spec)
}

fn build_check_spec_from_value<'a>(
    cs: &CrateSet,
    catalog: &WorkspaceCatalog,
    opt_rec: Option<&PipelineValue>,
    alloc: Alloc<'a>,
) -> Result<CheckSpec<Alloc<'a>>, PipelineError> {
    let mut spec = CheckSpec::default_in(alloc);
    for &idx in cs.indices() {
        let krate = catalog.get(idx).ok_or_else(|| {
            PipelineError::new_in("stale CrateSet index outside the current workspace", alloc)
        })?;
        spec.packages.push(DataString::from_str_in(krate.name.as_str(), alloc));
    }
    let Some(val) = opt_rec else {
        return Ok(spec);
    };
    let PipelineValue::Record { type_tag, fields } = val else {
        return Err(PipelineError::new_in("`.check(...)` expects a record `.{ ... }`", alloc));
    };
    if type_tag.as_ref().is_some_and(|tag| tag.as_str() != "CheckSpec") {
        return Err(PipelineError::new_in(
            "`.check(...)` expects an untagged record `.{ ... }` or `CheckSpec { ... }`",
            alloc,
        ));
    }
    for f in fields.iter() {
        match f.key.as_str() {
            "targets" => {
                let PipelineValue::List(items) = &f.value else {
                    return Err(PipelineError::new_in("`targets` must be a list of target triples", alloc));
                };
                for it in items.iter() {
                    let PipelineValue::Text(s) = it else {
                        return Err(PipelineError::new_in("`targets` entries must be strings", alloc));
                    };
                    blaze_api::validate_target_entry(s.as_str())
                        .map_err(|msg| PipelineError::new_in(msg, alloc))?;
                    spec.targets.push(DataString::from_str_in(s.as_str(), alloc));
                }
            }
            "verify" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`verify` must be a boolean", alloc));
                };
                spec.verify = Some(b);
            }
            "certify" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`certify` must be a boolean", alloc));
                };
                spec.certify = b;
            }
            "matrix" => {
                let PipelineValue::Text(s) = &f.value else {
                    return Err(PipelineError::new_in(
                        "`matrix` must be `Default` or `AllCfgs`",
                        alloc,
                    ));
                };
                spec.matrix = CfgMatrixMode::parse(s.as_str()).ok_or_else(|| {
                    PipelineError::new_in(
                        "invalid `matrix` mode (valid: `Default`/`\"default\"`, `AllCfgs`/`\"all_cfgs\"`)",
                        alloc,
                    )
                })?;
            }
            "allow_unsafe" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`allow_unsafe` must be a boolean", alloc));
                };
                spec.allow_unsafe = b;
            }
            "workers" => {
                spec.workers = Some(worker_count(&f.value, alloc)?);
            }
            "stats" => {
                let PipelineValue::Bool(b) = f.value else {
                    return Err(PipelineError::new_in("`stats` must be a boolean", alloc));
                };
                spec.debug.stats = b;
            }
            unknown => {
                let mut msg = CompactString::from_str("unknown CheckSpec field `", alloc);
                msg.push_str(unknown, alloc);
                msg.push_str(
                    "` (known: targets, verify, certify, matrix, allow_unsafe, workers, stats)",
                    alloc,
                );
                return Err(PipelineError { message: msg });
            }
        }
    }
    Ok(spec)
}

// ---------------------------------------------------------------------------
// Orthogonal `.blzrepl` v1 session persistence (file-backed first, Rule 51)
// ---------------------------------------------------------------------------

/// Result of restoring a `.blzrepl` persistent session snapshot.
#[blaze::linear]
pub struct RestoredSession {
    pub edition: ReplEdition,
    pub turn: u64,
    pub workspace_fingerprint: [u8; 32],
    pub fingerprint_matched: bool,
    pub env: PipelineEnv,
}

impl RestoredSession {
    #[blaze::consumes]
    pub fn free(self, alloc: Alloc<'_>) {
        self.env.free(alloc);
    }
}

impl<'a> DropWith<Alloc<'a>> for RestoredSession {
    #[inline]
    #[blaze::consumes]
    fn drop_with(self, cx: Alloc<'a>) {
        { let alloc = cx; self.free(alloc) }
    }
}

/// Telemetry returned by [`encode_session_snapshot_json`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotSaveStats {
    pub persisted_bindings: usize,
    /// Whole bindings omitted because they cannot be restored, including stale or oversized values.
    pub skipped_ephemeral: usize,
}

/// Serialize persistent bindings (`CrateSet`, `Table`, `Record`, `Scalar`, `Closure::Ast`, and
/// relocatable `CompiledClosureRef`) to a deterministic `BLZREPL1` JSON snapshot.
///
/// Explicitly skips [`PipelineValue::EphemeralHandle`] bindings (reporting the skipped count) so
/// non-persistent OS/runtime handles NEVER corrupt the `.blzrepl` file.
pub fn encode_session_snapshot_json(
    env: &PipelineEnv,
    catalog: &WorkspaceCatalog,
    edition: ReplEdition,
    turn: u64,
    alloc: Alloc<'_>,
) -> (CompactString, SnapshotSaveStats) {
    let mut root = Map::new_in(alloc);
    put_str(&mut root, "magic", SNAPSHOT_MAGIC, &alloc);
    root.insert(
        DataString::from_str_in("version", alloc),
        Value::Int(Int::from_u64(u64::from(SNAPSHOT_VERSION))),
    );
    put_str(&mut root, "edition", edition.as_str(), &alloc);
    root.insert(DataString::from_str_in("turn", alloc), Value::Int(Int::from_u64(turn)));
    let fp = catalog.fingerprint();
    let fp_hex = blaze_hex::encode_array::<32, 64>(&fp);
    if let Ok(fp_str) = core::str::from_utf8(&fp_hex) {
        put_str(&mut root, "workspace_fingerprint", fp_str, &alloc);
    }

    let mut persisted_bindings = 0usize;
    let mut skipped_ephemeral = 0usize;
    let mut binding_list = DataVec::new_in(alloc);
    let mut remaining = MAX_PIPELINE_BYTES;
    for b in env.bindings() {
        // Public PipelineEnv::set also accepts host values. Check depth before
        // recursive persistence checks and commit the budget only on success.
        let mut next = remaining;
        if persisted_bindings >= MAX_PIPELINE_BINDINGS
            || !charge_binding(b.name.as_str(), &b.value, &mut next, catalog, alloc)
            || !b.value.is_persistent()
        {
            skipped_ephemeral += 1;
            continue;
        }
        let Some(encoded) = encode_pipeline_value(&b.value, catalog, 0, alloc) else {
            skipped_ephemeral += 1;
            continue;
        };
        remaining = next;
        let mut bm = Map::with_capacity_in(2, alloc);
        put_str(&mut bm, "name", b.name.as_str(), &alloc);
        bm.insert(
            DataString::from_str_in("value", alloc),
            encoded,
        );
        binding_list.push(Value::Map(bm));
        persisted_bindings += 1;
    }
    root.insert(DataString::from_str_in("bindings", alloc), Value::List(binding_list));

    let text = match to_string_in(&Value::Map(root), JsonWriteOptions::COMPACT, alloc) {
        Ok(s) => CompactString::from_str(s.as_str(), alloc),
        Err(_) => {
            // Never report a successful save or emit a restorable partial snapshot.
            persisted_bindings = 0;
            skipped_ephemeral = env.bindings().len();
            CompactString::from_str(r#"{"error":"failed to encode BLZREPL1 snapshot"}"#, alloc)
        }
    };
    (text, SnapshotSaveStats { persisted_bindings, skipped_ephemeral })
}

/// Strictly decode a `BLZREPL1` `.blzrepl` snapshot against the current `catalog`, re-resolving
/// `CrateSet` package names into deterministic topological order and restoring all pure values
/// and relocatable closures.
pub fn decode_session_snapshot_json(
    json: &str,
    catalog: &WorkspaceCatalog,
    alloc: Alloc<'_>,
) -> Result<RestoredSession, PipelineError> {
    if json.len() > crate::MAX_SESSION_FRAME_BYTES {
        return Err(PipelineError::new_in("session snapshot exceeds 4 MiB", alloc));
    }
    let val = read_in(json.as_bytes(), JsonLimits::SHIPPED, alloc).map_err(|err| {
        let message = blaze_own::text::format(alloc, core::format_args!("corrupt `.blzrepl` snapshot: {err}"));
        PipelineError::new_in(message.as_str(), alloc)
    })?;
    let cursor = Cursor::root(&val, alloc);

    let mut built_snapshot: Option<(ReplEdition, u64, [u8; 32], PipelineEnv)> = None;
    let parsed: Result<(), ShapeError<Alloc<'_>>> = cursor.fields(|f| {
        let magic = f.cursor("magic")?;
        if magic.text()? != SNAPSHOT_MAGIC {
            return Err(magic.invalid("BLZREPL1.magic", &"unsupported snapshot magic"));
        }
        let version: u32 = f.take("version")?;
        if version != SNAPSHOT_VERSION {
            return Err(
                f.cursor("version")?.invalid("BLZREPL1.version", &"unsupported snapshot version"),
            );
        }
        let edition: ReplEdition = f.take("edition")?;
        let turn: u64 = f.take("turn")?;
        let fp = decode_hex_32(f.cursor("workspace_fingerprint")?.text()?).ok_or_else(|| {
            cursor.invalid("workspace_fingerprint", &"expected 64 lowercase hex chars")
        })?;

        let b_cursor = f.cursor("bindings")?;
        let items = b_cursor.list()?;
        if items.len() > MAX_PIPELINE_BINDINGS {
            return Err(b_cursor.invalid("bindings", &"too many pipeline bindings"));
        }
        let mut remaining = MAX_PIPELINE_BYTES;
        let mut env = PipelineEnv::new();
        let mut names = BTreeSet::new();
        for item_val in items.iter() {
            let ic = Cursor::root(item_val, alloc);
            let mut built_entry: Option<(&str, PipelineValue)> = None;
            let entry_res: Result<(), ShapeError<Alloc<'_>>> = ic.fields(|ef| {
                let name = ef.cursor("name")?.text()?;
                let vc = ef.cursor("value")?;
                let pv = decode_pipeline_value(&vc, catalog, 0, alloc)?;
                if let Some((_, old_pv)) = replace_linear(&mut built_entry, Some((name, pv))) {
                    old_pv.free(alloc);
                }
                Ok(())
            });
            match entry_res {
                Ok(()) => {
                    let Some((name, pv)) = built_entry else {
                        names.free(alloc);
                        env.free(alloc);
                        return Err(ic.invalid("bindings", &"missing binding entry"));
                    };
                    if !charge_binding(name, &pv, &mut remaining, catalog, alloc) {
                        pv.free(alloc);
                        names.free(alloc);
                        env.free(alloc);
                        return Err(ic.invalid(
                            "bindings",
                            &"invalid binding name or closure source, or pipeline value size or depth limit exceeded",
                        ));
                    }
                    if !names.insert(name, alloc) {
                        pv.free(alloc);
                        names.free(alloc);
                        env.free(alloc);
                        return Err(ic.invalid("bindings", &"duplicate binding name in snapshot"));
                    }
                    env.bindings.push(PipelineBinding {
                        name: CompactString::from_str(name, alloc),
                        value: pv,
                    },
                    alloc);
                }
                Err(err) => {
                    if let Some((_, pv)) = built_entry {
                        pv.free(alloc);
                    }
                    names.free(alloc);
                    env.free(alloc);
                    return Err(err);
                }
            }
        }
        names.free(alloc);
        if let Some((_, _, _, old_env)) =
            replace_linear(&mut built_snapshot, Some((edition, turn, fp, env)))
        {
            old_env.free(alloc);
        }
        Ok(())
    });

    match parsed {
        Ok(()) => {
            let (edition, turn, workspace_fingerprint, env) = built_snapshot
                .ok_or_else(|| PipelineError::new_in("missing session snapshot", alloc))?;
            Ok(RestoredSession {
                edition,
                turn,
                workspace_fingerprint,
                fingerprint_matched: workspace_fingerprint == catalog.fingerprint(),
                env,
            })
        }
        Err(err) => {
            if let Some((_, _, _, env)) = built_snapshot {
                env.free(alloc);
            }
            let mut msg = CompactString::from_str("invalid `.blzrepl` snapshot: ", alloc);
            let rendered = blaze_own::text::format(alloc, core::format_args!("{err}"));
            msg.push_str(rendered.as_str(), alloc);
            Err(PipelineError { message: msg })
        }
    }
}

fn encode_pipeline_value<'a>(
    val: &PipelineValue,
    catalog: &WorkspaceCatalog,
    depth: usize,
    alloc: Alloc<'a>,
) -> Option<Value<Alloc<'a>>> {
    if depth >= MAX_PIPELINE_DEPTH {
        return None;
    }
    let mut m = Map::new_in(alloc.clone());
    match val {
        PipelineValue::Null => {
            put_str(&mut m, "kind", "null", &alloc);
        }
        PipelineValue::Bool(b) => {
            put_str(&mut m, "kind", "bool", &alloc);
            m.insert(DataString::from_str_in("v", alloc), Value::Bool(*b));
        }
        PipelineValue::Int(n) => {
            put_str(&mut m, "kind", "int", &alloc);
            m.insert(DataString::from_str_in("v", alloc), Value::Int(Int::from_i64(*n)));
        }
        PipelineValue::Float(n) => {
            put_str(&mut m, "kind", "float", &alloc);
            m.insert(
                DataString::from_str_in("v", alloc),
                Value::Float(*n),
            );
        }
        PipelineValue::Text(s) => {
            put_str(&mut m, "kind", "text", &alloc);
            put_str(&mut m, "v", s.as_str(), &alloc);
        }
        PipelineValue::List(items) => {
            put_str(&mut m, "kind", "list", &alloc);
            let mut list = DataVec::with_capacity_in(items.len().min(MAX_PREALLOC), alloc.clone());
            for item in items.iter() {
                list.push(encode_pipeline_value(item, catalog, depth + 1, alloc)?);
            }
            m.insert(DataString::from_str_in("items", alloc), Value::List(list));
        }
        PipelineValue::Record { type_tag, fields } => {
            put_str(&mut m, "kind", "record", &alloc);
            if let Some(tag) = type_tag {
                put_str(&mut m, "type_tag", tag.as_str(), &alloc);
            }
            let mut flist = DataVec::with_capacity_in(fields.len().min(MAX_PREALLOC), alloc.clone());
            for f in fields.iter() {
                let mut fm = Map::with_capacity_in(2, alloc.clone());
                put_str(&mut fm, "k", f.key.as_str(), &alloc);
                fm.insert(
                    DataString::from_str_in("v", alloc.clone()),
                    encode_pipeline_value(&f.value, catalog, depth + 1, alloc)?,
                );
                flist.push(Value::Map(fm));
            }
            m.insert(DataString::from_str_in("fields", alloc), Value::List(flist));
        }
        PipelineValue::CrateSet(cs) => {
            put_str(&mut m, "kind", "crate_set", &alloc);
            let mut names = DataVec::with_capacity_in(cs.len().min(MAX_PREALLOC), alloc.clone());
            for &idx in cs.indices() {
                let krate = catalog.get(idx)?;
                names.push(Value::Text(DataString::from_str_in(krate.name.as_str(), alloc.clone())));
            }
            m.insert(DataString::from_str_in("packages", alloc), Value::List(names));
        }
        PipelineValue::Table(tb) => {
            put_str(&mut m, "kind", "table", &alloc);
            let mut cols = DataVec::with_capacity_in(tb.columns.len().min(MAX_PREALLOC), alloc.clone());
            for c in tb.columns.iter() {
                cols.push(Value::Text(DataString::from_str_in(c.as_str(), alloc.clone())));
            }
            m.insert(DataString::from_str_in("columns", alloc.clone()), Value::List(cols));
            let mut rows = DataVec::with_capacity_in(tb.rows.len().min(MAX_PREALLOC), alloc.clone());
            for r in tb.rows.iter() {
                let mut row_vals = DataVec::with_capacity_in(r.len().min(MAX_PREALLOC), alloc.clone());
                for cell in r.iter() {
                    row_vals.push(cell.to_data_value(alloc.clone()));
                }
                rows.push(Value::List(row_vals));
            }
            m.insert(DataString::from_str_in("rows", alloc), Value::List(rows));
        }
        PipelineValue::Closure(cl) => {
            // Hosts can insert closures without parsing them. Skip the whole
            // binding if any nested body would prevent restoring the snapshot.
            match pipeline_tokens(cl.body_src.as_str(), alloc) {
                Ok(toks) => toks.free(alloc),
                Err(err) => {
                    err.free(alloc);
                    return None;
                }
            }
            put_str(&mut m, "kind", "closure", &alloc);
            let mut params = DataVec::with_capacity_in(cl.params.len().min(MAX_PREALLOC), alloc.clone());
            for p in cl.params.iter() {
                params.push(Value::Text(DataString::from_str_in(p.as_str(), alloc.clone())));
            }
            m.insert(DataString::from_str_in("params", alloc.clone()), Value::List(params));
            put_str(&mut m, "body_src", cl.body_src.as_str(), &alloc);
            let mut caps = DataVec::with_capacity_in(cl.captures.len().min(MAX_PREALLOC), alloc.clone());
            for cap in cl.captures.iter() {
                let mut cm = Map::with_capacity_in(2, alloc.clone());
                put_str(&mut cm, "name", cap.name.as_str(), &alloc);
                cm.insert(
                    DataString::from_str_in("value", alloc.clone()),
                    encode_pipeline_value(&cap.value, catalog, depth + 1, alloc)?,
                );
                caps.push(Value::Map(cm));
            }
            m.insert(DataString::from_str_in("captures", alloc.clone()), Value::List(caps));
            let mut ucaps = DataVec::with_capacity_in(cl.using_caps.len().min(MAX_PREALLOC), alloc.clone());
            for u in cl.using_caps.iter() {
                ucaps.push(Value::Text(DataString::from_str_in(u.as_str(), alloc.clone())));
            }
            m.insert(DataString::from_str_in("using_caps", alloc.clone()), Value::List(ucaps));
            if let Some(comp) = &cl.compiled {
                let mut cm = Map::new_in(alloc.clone());
                let cid_hex = blaze_hex::encode_array::<32, 64>(&comp.code_id);
                if let Ok(cid_str) = core::str::from_utf8(&cid_hex) {
                    put_str(&mut cm, "code_id", cid_str, &alloc);
                }
                let env_hex = encode_hex_bytes(comp.env_bytes.as_slice(), alloc.clone())?;
                cm.insert(DataString::from_str_in("env_hex", alloc.clone()), Value::Text(env_hex));
                cm.insert(
                    DataString::from_str_in("base_offset", alloc.clone()),
                    Value::Int(Int::from_u64(comp.base_offset)),
                );
                let mut cucaps = DataVec::with_capacity_in(comp.using_caps.len().min(MAX_PREALLOC), alloc.clone());
                for u in comp.using_caps.iter() {
                    cucaps.push(Value::Text(DataString::from_str_in(u.as_str(), alloc.clone())));
                }
                cm.insert(DataString::from_str_in("using_caps", alloc.clone()), Value::List(cucaps));
                m.insert(DataString::from_str_in("compiled", alloc), Value::Map(cm));
            }
        }
        PipelineValue::EphemeralHandle { .. } => return None,
    }
    Some(Value::Map(m))
}

fn decode_text_list<'a>(
    cursor: &Cursor<'_, '_, Alloc<'a>>,
    alloc: Alloc<'a>,
) -> Result<CompactVec<CompactString>, ShapeError<Alloc<'a>>> {
    let items = CompactVec::<CompactString>::with_capacity(cursor.list()?.len().min(MAX_PREALLOC), alloc);
    let mut items = LinearGuard::new(items, |v| v.drop_with_alloc_elems(alloc));
    cursor.each(|item| {
        items.push(CompactString::from_str(item.text()?, alloc), alloc);
        Ok::<(), ShapeError<Alloc<'a>>>(())
    })?;
    Ok(LinearGuard::dismiss(items))
}

fn decode_pipeline_value<'a>(
    c: &Cursor<'_, '_, Alloc<'a>>,
    catalog: &WorkspaceCatalog,
    depth: usize,
    alloc: Alloc<'a>,
) -> Result<PipelineValue, ShapeError<Alloc<'a>>> {
    if depth >= MAX_PIPELINE_DEPTH {
        return Err(c.invalid("bindings", &"pipeline value depth limit exceeded"));
    }
    let mut built: Option<PipelineValue> = None;
    let res: Result<(), ShapeError<Alloc<'_>>> = c.fields(|f| {
        let val = match f.cursor("kind")?.one_of(&[
            "null",
            "bool",
            "int",
            "text",
            "list",
            "record",
            "crate_set",
            "table",
            "closure",
            "float",
        ])? {
            0 => PipelineValue::Null,
            1 => PipelineValue::Bool(f.cursor("v")?.bool()?),
            2 => PipelineValue::Int(f.take("v")?),
            9 => PipelineValue::Float(f.cursor("v")?.f64_or_int()?),
            3 => PipelineValue::Text(CompactString::from_str(f.cursor("v")?.text()?, alloc)),
            4 => {
                let items = f.cursor("items")?.list()?;
                let mut out = CompactVec::with_capacity(items.len().min(MAX_PREALLOC), alloc);
                for item in items {
                    let ic = Cursor::root(item, alloc);
                    match decode_pipeline_value(&ic, catalog, depth + 1, alloc) {
                        Ok(v) => out.push(v, alloc),
                        Err(e) => {
                            out.drop_with_alloc_elems(alloc);
                            return Err(e);
                        }
                    }
                }
                PipelineValue::List(out)
            }
            5 => {
                let type_tag = match f.cursor_opt("type_tag")? {
                    Some(t) if !t.is_null() => Some(t.text()?),
                    Some(_) | None => None,
                };
                let flist = f.cursor("fields")?.list()?;
                let mut fields: CompactVec<RecordField> =
                    CompactVec::with_capacity(flist.len().min(MAX_PREALLOC), alloc);
                let mut keys = BTreeSet::new();
                for item in flist {
                    let ic = Cursor::root(item, alloc);
                    let mut built_pair: Option<(&str, PipelineValue)> = None;
                    let pair = ic.fields(|ff| {
                        let k = ff.cursor("k")?.text()?;
                        let vc = ff.cursor("v")?;
                        let v = decode_pipeline_value(&vc, catalog, depth + 1, alloc)?;
                        if let Some((_, old_v)) = replace_linear(&mut built_pair, Some((k, v))) {
                            old_v.free(alloc);
                        }
                        Ok::<(), ShapeError<Alloc<'_>>>(())
                    });
                    match pair {
                        Ok(()) => {
                            let Some((k, v)) = built_pair else {
                                keys.free(alloc);
                                fields.drop_with_alloc_elems(alloc);
                                return Err(ic.invalid("record.fields", &"missing record field"));
                            };
                            if !keys.insert(k, alloc) {
                                v.free(alloc);
                                keys.free(alloc);
                                fields.drop_with_alloc_elems(alloc);
                                return Err(ic.invalid("record.fields", &"duplicate record field key"));
                            }
                            fields.push(
                                RecordField {
                                    key: CompactString::from_str(k, alloc),
                                    value: v,
                                },
                                alloc,
                            );
                        }
                        Err(e) => {
                            if let Some((_, v)) = built_pair {
                                v.free(alloc);
                            }
                            keys.free(alloc);
                            fields.drop_with_alloc_elems(alloc);
                            return Err(e);
                        }
                    }
                }
                keys.free(alloc);
                PipelineValue::Record {
                    type_tag: type_tag.map(|t| CompactString::from_str(t, alloc)),
                    fields,
                }
            }
            6 => {
                let pkgs = f.cursor("packages")?;
                let count = pkgs.list()?.len();
                let refs = CompactVec::with_capacity(count.min(MAX_PREALLOC), alloc);
                let mut refs = LinearGuard::new(refs, |v| v.drop_with(alloc));
                pkgs.each(|p| {
                    refs.push(p.text()?, alloc);
                    Ok::<(), ShapeError<Alloc<'a>>>(())
                })?;
                if count > catalog.len() {
                    return Err(c.invalid("packages", &"unknown or duplicate crate in snapshot"));
                }
                let cs = CrateSet::from_names(catalog, refs.as_slice(), alloc);
                if cs.len() != count {
                    cs.free(alloc);
                    return Err(c.invalid("packages", &"unknown or duplicate crate in snapshot"));
                }
                PipelineValue::CrateSet(cs)
            }
            7 => {
                let columns = LinearGuard::new(decode_text_list(&f.cursor("columns")?, alloc)?, |v| {
                    v.drop_with_alloc_elems(alloc)
                });
                let rows_v = f.cursor("rows")?.list()?;
                let mut names = BTreeSet::new();
                for col in columns.iter() {
                    if !names.insert(col.as_str(), alloc) {
                        names.free(alloc);
                        return Err(c.invalid("table.columns", &"duplicate column name"));
                    }
                }
                names.free(alloc);
                let columns = LinearGuard::dismiss(columns);
                let mut rows: CompactVec<CompactVec<CellValue>> =
                    CompactVec::with_capacity(rows_v.len().min(MAX_PREALLOC), alloc);
                for r in rows_v {
                    let Value::List(cells_v) = r else {
                        TableValue::new(columns, rows).free(alloc);
                        return Err(c.invalid("table.rows", &"each row must be a list"));
                    };
                    if cells_v.len() != columns.len() {
                        TableValue::new(columns, rows).free(alloc);
                        return Err(c.invalid("table.rows", &"row width must match column count"));
                    }
                    let mut row = CompactVec::with_capacity(cells_v.len().min(MAX_PREALLOC), alloc);
                    for cv in cells_v.iter() {
                        match value_to_cell(cv, alloc) {
                            Ok(cell) => row.push(cell, alloc),
                            Err(msg) => {
                                row.drop_with_alloc_elems(alloc);
                                TableValue::new(columns, rows).free(alloc);
                                return Err(c.invalid("table.rows", &msg));
                            }
                        }
                    }
                    rows.push(row, alloc);
                }
                PipelineValue::Table(TableValue::new(columns, rows))
            }
            8 => {
                let params = LinearGuard::new(decode_text_list(&f.cursor("params")?, alloc)?, |v| {
                    v.drop_with_alloc_elems(alloc)
                });
                let body_s = f.cursor("body_src")?.text()?;
                match pipeline_tokens(body_s, alloc) {
                    Ok(toks) => toks.free(alloc),
                    Err(err) => {
                        let cause = c.invalid("closure.body_src", &err);
                        err.free(alloc);
                        return Err(cause);
                    }
                }
                let cap_list_opt = match f.cursor_opt("captures")? {
                    Some(cc) => Some(cc.list()?),
                    None => None,
                };
                let using_caps = match f.cursor_opt("using_caps")? {
                    Some(uc) => decode_text_list(&uc, alloc)?,
                    None => CompactVec::new(),
                };
                let using_caps = LinearGuard::new(using_caps, |v| v.drop_with_alloc_elems(alloc));
                let comp_cursor = f.cursor_opt("compiled")?;
                let mut captures = LinearGuard::new(CompactVec::<CapturedBinding>::new(), |v| {
                    v.drop_with_alloc_elems(alloc)
                });
                if let Some(cap_list) = cap_list_opt {
                    for cap in cap_list {
                        let ic = Cursor::root(cap, alloc);
                        let mut built_cap: Option<(&str, PipelineValue)> = None;
                        let pair = ic.fields(|cf| {
                            let name = cf.cursor("name")?.text()?;
                            let vc = cf.cursor("value")?;
                            let v = decode_pipeline_value(&vc, catalog, depth + 1, alloc)?;
                            if let Some((_, old_v)) =
                                replace_linear(&mut built_cap, Some((name, v)))
                            {
                                old_v.free(alloc);
                            }
                            Ok::<(), ShapeError<Alloc<'_>>>(())
                        });
                        match pair {
                            Ok(()) => {
                                let Some((name, value)) = built_cap else {
                                    return Err(ic.invalid("captures", &"missing closure capture"));
                                };
                                captures.push(
                                    CapturedBinding {
                                        name: CompactString::from_str(name, alloc),
                                        value,
                                    },
                                    alloc,
                                );
                            }
                            Err(e) => {
                                if let Some((_, v)) = built_cap {
                                    v.free(alloc);
                                }
                                return Err(e);
                            }
                        }
                    }
                }
                let compiled = if let Some(comp_c) = comp_cursor {
                    let mut built_comp: Option<CompiledClosureRef> = None;
                    let parsed_comp = comp_c.fields(|cf| {
                        let code_id = decode_hex_32(cf.cursor("code_id")?.text()?).ok_or_else(|| {
                            comp_c.invalid("compiled.code_id", &"expected 64 hex chars")
                        })?;
                        let env_hex = cf.cursor("env_hex")?.text()?;
                        let base_offset: u64 = cf.take("base_offset")?;
                        let cucaps = decode_text_list(&cf.cursor("using_caps")?, alloc)?;
                        let Some(env_bytes) = decode_hex_bytes(env_hex, alloc) else {
                            cucaps.drop_with_alloc_elems(alloc);
                            return Err(comp_c.invalid(
                                "compiled.env_hex",
                                &"expected even-length hex string",
                            ));
                        };
                        if let Some(old_comp) = replace_linear(
                            &mut built_comp,
                            Some(CompiledClosureRef {
                                code_id,
                                env_bytes,
                                base_offset,
                                using_caps: cucaps,
                            }),
                        ) {
                            old_comp.free(alloc);
                        }
                        Ok::<(), ShapeError<Alloc<'_>>>(())
                    });
                    match parsed_comp {
                        Ok(()) => {
                            let Some(comp) = built_comp else {
                                return Err(comp_c.invalid("compiled", &"missing compiled closure"));
                            };
                            Some(comp)
                        }
                        Err(e) => {
                            if let Some(comp) = built_comp {
                                comp.free(alloc);
                            }
                            return Err(e);
                        }
                    }
                } else {
                    None
                };
                PipelineValue::Closure(PersistedClosure {
                    params: LinearGuard::dismiss(params),
                    body_src: CompactString::from_str(body_s, alloc),
                    captures: LinearGuard::dismiss(captures),
                    using_caps: LinearGuard::dismiss(using_caps),
                    compiled,
                })
            }
            _ => return Err(c.invalid("kind", &"unknown pipeline value kind")),
        };
        if let Some(old_val) = replace_linear(&mut built, Some(val)) {
            old_val.free(alloc);
        }
        Ok(())
    });
    match res {
        Ok(()) => built.ok_or_else(|| c.invalid("bindings", &"missing pipeline value")),
        Err(err) => {
            if let Some(v) = built {
                v.free(alloc);
            }
            Err(err)
        }
    }
}

fn value_to_cell<B: Allocator>(
    v: &Value<B>,
    alloc: Alloc<'_>,
) -> Result<CellValue, &'static str> {
    match v {
        Value::Null => Ok(CellValue::Null),
        Value::Bool(b) => Ok(CellValue::Bool(*b)),
        Value::Int(n) => match n.as_i64() {
            Some(i) => Ok(CellValue::Int(i)),
            None => Err("table cell integer out of i64 range"),
        },
        Value::Float(f) => Ok(CellValue::Float(*f)),
        Value::Text(s) => Ok(CellValue::Text(CompactString::from_str(s.as_str(), alloc))),
        Value::List(items) => {
            let mut out = CompactVec::with_capacity(items.len().min(MAX_PREALLOC), alloc);
            for it in items.iter() {
                if let Value::Text(s) = it {
                    out.push(CompactString::from_str(s.as_str(), alloc), alloc);
                } else {
                    out.drop_with_alloc_elems(alloc);
                    return Err("table cell list elements must be strings");
                }
            }
            Ok(CellValue::List(out))
        }
        Value::Map(_) | Value::Bytes(_) => Err("unsupported table cell value kind"),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn as_bool(
    v: &PipelineValue,
    alloc: Alloc<'_>,
) -> Result<bool, PipelineError> {
    let PipelineValue::Bool(b) = v else {
        let mut msg = CompactString::from_str("expected Bool, found ", alloc);
        msg.push_str(v.type_name(), alloc);
        return Err(PipelineError { message: msg });
    };
    Ok(*b)
}

fn compare_pipeline_values(
    lhs: &PipelineValue,
    rhs: &PipelineValue,
    op: &str,
    alloc: Alloc<'_>,
) -> Result<bool, PipelineError> {
    match (lhs, rhs) {
        (PipelineValue::Bool(a), PipelineValue::Bool(b)) => match op {
            "==" => Ok(a == b),
            "!=" => Ok(a != b),
            _ => Err(PipelineError::new_in("ordered comparison not valid on Bool", alloc)),
        },
        (PipelineValue::Int(a), PipelineValue::Int(b)) => cmp_ord_op(a.cmp(b), op, alloc),
        (PipelineValue::Float(a), PipelineValue::Float(b)) => {
            cmp_ord_op(canonical_f64(*a).total_cmp(&canonical_f64(*b)), op, alloc)
        }
        (PipelineValue::Float(a), PipelineValue::Int(b)) => {
            cmp_ord_op(cmp_i64_f64(*b, canonical_f64(*a)).reverse(), op, alloc)
        }
        (PipelineValue::Int(a), PipelineValue::Float(b)) => {
            cmp_ord_op(cmp_i64_f64(*a, canonical_f64(*b)), op, alloc)
        }
        (PipelineValue::Text(a), PipelineValue::Text(b)) => cmp_ord_op(a.as_str().cmp(b.as_str()), op, alloc),
        (PipelineValue::Null, PipelineValue::Null) => match op {
            "==" => Ok(true),
            "!=" => Ok(false),
            _ => Err(PipelineError::new_in("ordered comparison not valid on Null", alloc)),
        },
        (
            PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_) | PipelineValue::Float(_)
            | PipelineValue::Text(_) | PipelineValue::List(_) | PipelineValue::Record { .. }
            | PipelineValue::CrateSet(_) | PipelineValue::Table(_) | PipelineValue::Closure(_)
            | PipelineValue::EphemeralHandle { .. },
            PipelineValue::Null | PipelineValue::Bool(_) | PipelineValue::Int(_) | PipelineValue::Float(_)
            | PipelineValue::Text(_) | PipelineValue::List(_) | PipelineValue::Record { .. }
            | PipelineValue::CrateSet(_) | PipelineValue::Table(_) | PipelineValue::Closure(_)
            | PipelineValue::EphemeralHandle { .. },
        ) => {
            if matches!(op, "==" | "!=")
                && (matches!(lhs, PipelineValue::Null) || matches!(rhs, PipelineValue::Null))
            {
                return Ok(op == "!=");
            }
            let mut msg = CompactString::from_str("cannot compare ", alloc);
            msg.push_str(lhs.type_name(), alloc);
            msg.push_str(" and ", alloc);
            msg.push_str(rhs.type_name(), alloc);
            Err(PipelineError { message: msg })
        }
    }
}

fn cmp_ord_op(ord: core::cmp::Ordering, op: &str, alloc: Alloc<'_>) -> Result<bool, PipelineError> {
    Ok(match op {
        "==" => ord == core::cmp::Ordering::Equal,
        "!=" => ord != core::cmp::Ordering::Equal,
        "<" => ord == core::cmp::Ordering::Less,
        "<=" => ord != core::cmp::Ordering::Greater,
        ">" => ord == core::cmp::Ordering::Greater,
        ">=" => ord != core::cmp::Ordering::Less,
        _ => return Err(PipelineError::new_in("invalid comparison operator", alloc)),
    })
}

fn parse_f64_literal(s: &str, alloc: Alloc<'_>) -> Option<f64> {
    let parsed = if s.contains('_') {
        let mut clean = CompactString::new();
        for ch in s.chars() {
            if ch != '_' {
                clean.push(ch, alloc);
            }
        }
        let parsed = clean.as_str().parse::<f64>();
        clean.free(alloc);
        parsed
    } else {
        s.parse::<f64>()
    };
    match parsed {
        Ok(value) if value.is_finite() => Some(value),
        Ok(_) | Err(_) => None,
    }
}

fn unescape_str_literal(
    lit: &str,
    alloc: Alloc<'_>,
) -> Result<CompactString, PipelineError> {
    let inner = lit.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
        .ok_or_else(|| PipelineError::new_in("unterminated string literal", alloc))?;
    let mut out = CompactString::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n', alloc),
                Some('r') => out.push('\r', alloc),
                Some('t') => out.push('\t', alloc),
                Some('"') => out.push('"', alloc),
                Some('\\') => out.push('\\', alloc),
                Some(other) => {
                    out.push('\\', alloc);
                    out.push(other, alloc);
                }
                None => {
                    out.free(alloc);
                    return Err(PipelineError::new_in("unterminated string literal", alloc));
                }
            }
        } else {
            out.push(c, alloc);
        }
    }
    Ok(out)
}

fn put_str<B: Allocator + Clone>(map: &mut Map<B>, key: &str, val: &str, alloc: &B) {
    map.insert(
        DataString::from_str_in(key, alloc.clone()),
        Value::Text(DataString::from_str_in(val, alloc.clone())),
    );
}

fn encode_hex_bytes<B: Allocator>(bytes: &[u8], alloc: B) -> Option<DataString<B>> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let len = bytes.len().checked_mul(2)?;
    if len > MAX_PIPELINE_BYTES {
        return None;
    }
    let mut out = DataString::with_capacity_in(len.min(MAX_PREALLOC), alloc);
    for &b in bytes {
        out.push(char::from(*HEX.get(usize::from(b >> 4))?));
        out.push(char::from(*HEX.get(usize::from(b & 0x0f))?));
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let hi = hex_nibble(*pair.first()?)?;
        let lo = hex_nibble(*pair.last()?)?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn decode_hex_bytes(
    s: &str,
    alloc: Alloc<'_>,
) -> Option<CompactVec<u8>> {
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = CompactVec::with_capacity((bytes.len() / 2).min(MAX_PREALLOC), alloc);
    for chunk in bytes.chunks_exact(2) {
        let Some(hi) = chunk.first().copied().and_then(hex_nibble) else {
            out.free(alloc);
            return None;
        };
        let Some(lo) = chunk.last().copied().and_then(hex_nibble) else {
            out.free(alloc);
            return None;
        };
        out.push((hi << 4) | lo, alloc);
    }
    Some(out)
}
