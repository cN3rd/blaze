//! Item-layer name resolution. The cell solver decides imports, glob edges and macro
//! paths from module declarations and the scopes exported by dependencies. It expands
//! item macros as their paths become known and incorporates the declarations they write.
//!
//! The solver writes the resulting module scopes and can record the cell dependencies of
//! each group of modules for on-demand resolution. [`ScopeFacts`] supplies declarations,
//! crate roots and macro expansions. [`resolve::resolve_crates`] drives a graph of crates,
//! and [`crate_scope`] handles the records for individual crates.

#![no_std]
#![deny(unsafe_code)]
// `#![blaze::sans_io]` in each sans-IO module; inert under rustc.
#![feature(box_into_inner)]
#![feature(portable_simd)]

// The tests' `std` (their collections, threads, `thread_local!` plants); shipped code has none.
extern crate alloc;
#[cfg(any(test, feature = "records"))]
extern crate std;

pub mod apart;
pub mod asked;
// `#[link_name = concat!(..)]`: an attribute value written as a macro call, expanded at its item.
pub mod attr_values;
pub mod blocks;
mod builtin;
pub mod call_refusal;
pub mod crate_roots;
pub mod expanded_blocks;
pub mod expansion_origins;
#[cfg(feature = "records")]
pub mod expansion_records;
pub mod nested_input;
// The cell core (bottom.md section 6): the names records' one writer.
pub mod cell_key;
mod cells;
pub mod compact_index;
#[allow(unsafe_code)]
pub mod crate_env;
pub mod crate_scope;
mod dir_modules;
pub use dir_modules::{LowerDirModulesError, PositionOverflow, lower_with_dir_modules};
pub use task::lower;
pub mod expansions;
mod facts;
pub mod failed_call;
// D189 Step 1: held bodies record (`BZHB` v2) isolating function body scopes from CrateScope.
pub mod held_bodies_record;
pub mod macro_effect;
pub mod main_call;
pub mod surface;
// D189 step 4: a body's block scopes solved as the body's own.
/// Macro names and prepared definitions for expanding ZIR bodies.
pub mod body_macros;
#[cfg(feature = "records")]
pub mod body_scope;
pub mod graph;
pub mod include_place;
pub mod left_reads;
// The library features a toolchain crate declares for one cfg (the build-script probe's E0635).
pub mod included;
#[cfg(feature = "records")]
pub mod items_record;
pub mod lib_features;
// D116: names at module grain (tables of links, `Imports`, their part reads and the hop walk).
pub mod links;
pub mod names;
#[cfg(feature = "records")]
pub mod names_cells;
#[allow(unsafe_code)]
pub mod names_record;
pub mod package_path;
pub mod prepares;
pub mod public_api;
pub use public_api::PublicApiSlice;
mod read;
pub mod refused;
#[allow(unsafe_code)]
pub mod resolve;
mod scope;
#[allow(unsafe_code)]
pub mod scope_record;
mod shards;
pub mod task;
pub mod tests_record;
pub mod tree_record;
pub mod units;
// A path that failed behind a failed dependency: unknown, not absent (turso c1647).
pub mod waits_on;

#[cfg(test)]
mod tests;

pub use builtin::{
    BUILTIN_TYPES, Builtin, PREFIX as BUILTIN_PREFIX, SMALL_FLOAT_TYPES, arbitrary_int_type,
    builtin_of, builtin_type, builtin_type_in, is_builtin_type,
};
pub use facts::{Name, RecordFacts, ScopeFacts};

pub use cells::{
    DecideCheck, DecideError, DemandError as GroupDemandError, Demanded as GroupsDemanded,
    DemandedOpts as GroupsDemandedOpts, Difference as DecideDifference, Edit as GroupsEdit,
    EditError as GroupsEditError, Edited as GroupsEdited, GROUP_ABSENT, GroupOwnError, GroupRead,
    GroupRecordError, GroupRecords, GroupRef, GroupSeen, GroupShape, GroupSolver, GroupsError,
    ItemResult as CellResult, Layer as CellLayer, LazyDep, MOST_DEMAND_DEPTH, MOST_DEMAND_SOLVES,
    MOST_WANT_ROUNDS, MemberRefusal as GroupMemberRefusal, MemberRefusalOf as GroupMemberRefusalOf,
    Members as GroupMembers, NameGroup, NodeAt as GroupNodeAt, OnDemand as NamesOnDemand,
    OnDemandError as NamesOnDemandError, OnDemandRefused as NamesOnDemandRefused,
    OneGroup as OneGroupSolver, OneGroupRefusal, Outcome as CellOutcome, Solved as GroupsSolved,
    Value as CellValue, Want as NamesWant, demand as demand_groups, globs_cell as group_globs_cell,
    most_entries as group_most_entries, names_on_demand, own_digest as group_own_digest,
    re_solve as re_solve_groups, textual_cell as group_textual_cell, write_groups,
};

/// Measures the cell core on one crate's module tree under `root` (bottom.md section 6).
/// `expand(call, def)` makes the expansion and [`ScopeFacts::with_expansion`] lends it
/// to the solver. At the end, `visit` receives each import's and call's answer.
pub fn cells_count<F: ScopeFacts>(
    facts: &F,
    root: blaze_ids::id::ItemKey,
    now: &dyn Fn() -> u64,
    expand: &dyn Fn(blaze_ids::id::ItemKey, Def),
    visit: &mut dyn FnMut(CellResult<'_, F::Name>),
) -> Result<cells::CellRun, cells::CellError> {
    let t0 = now();
    let mut c = cells::Cells::load(facts, root)?;
    let t1 = now();
    c.run(facts, expand, &[])?;
    let t2 = now();
    for r in c.results() {
        visit(r);
    }
    Ok(cells::CellRun {
        stats: c.stats,
        load_ns: t1.saturating_sub(t0),
        run_ns: t2.saturating_sub(t1),
        probe_centi_ns: c.probe_cost(now),
    })
}
pub use read::{NameAnswer, Read};
pub use scope::Resolved;

/// The bound on walks through macro expansion origins.
pub const MAX_EXPANSIONS: usize = 1 << 16;

/// The module nesting bound.
pub const MAX_MODULE_DEPTH: usize = 128;

/// The default expansion depth limit, overridden by a crate's `recursion_limit`.
pub const RECURSION_LIMIT: u16 = 128;

// The item layer's words and working forms, from their one home.
pub use blaze_surface::{
    AmbiguityKind, AnonImport, Asker, Binding, BindingState, CallShape, ChildModDecl,
    CrateRootBuilder, CrateRootHead, DeclaredItem, DeclsBuilder, Def, DefKind, Dep, Edition,
    ExpandedDecls, ExternCrateDecl, ExternTarget, GlobEdge, MacroCallDecl, MacroRulesDecl,
    MacroShapes, MacroUse, ModuleInfo, NameListView, Namespace, Node, Origin, Passed, Path,
    PathKind, Rename, ScopeBuilder, ScopeEntry, ScopeError, SeenFrom, Site, Sources, TextualDef,
    TextualMark, Through, Unresolved, UseDecl, UseForm, UseSite, Visibility, VisibilityClass,
    WrittenVis, globs_digest, through,
};
