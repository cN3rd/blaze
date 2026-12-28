//! Driver hooks for outlining files, solving name cells and expanding macros.

// #![blaze::sans_io]

use blaze_ids::id::ItemKey;
use blaze_zir::{Extensions, file_items::{Bodies, Outline, outline_with_defaults}};
use alloc::vec::Vec;

/// Runs `f` for each index below `n` and appends results in index order.
/// Neither the captures nor the results have thread bounds. Drivers must
/// keep both on the calling thread. Typed hooks can distribute independent work.
pub trait Par {
    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>);

    /// Independent files discovered by the same module walk, in discovery order. A driver
    /// can distribute these texts without lending the crate's allocator to another worker.
    fn outline_files<'a>(
        &self,
        _krate: &'a str,
        files: &[(&'a str, &'a str)],
        edition: blaze_surface::Edition,
        defaults: Extensions,
        out: &mut Vec<Outline>,
    ) -> Result<(), crate::resolve::NamesError<'a>> {
        for &(path, text) in files {
            let file_defaults = defaults;
            out.push(outline_with_defaults(text, edition, Bodies::Skipped, file_defaults));
        }
        Ok(())
    }

    /// The calling thread's solve passes into the stretch `stage` (rule 16: every stretch of
    /// a solve has a name the caller's clock can time). The stretch lasts until the thread's
    /// next mark. The library holds no clock: nothing by default.
    fn stage(&self, stage: Stage) {
        let _ = stage;
    }

    /// Inside [`Stage::Expand`]: the calling thread's expansion of a call of the macro named
    /// `macro_name` passes into `part`, which works on `size` units (bytes of text or tokens,
    /// by the part; 0 where a part has no size). The part lasts until the thread's next mark;
    /// [`ExpandPart::End`] closes the call. The library holds no clock: nothing by default.
    fn expand_part(&self, part: ExpandPart, macro_name: &str, size: usize) {
        let _ = (part, macro_name, size);
    }

    /// Inside [`Stage::Expand`]: the calling thread expands a call of the macro defined by the
    /// item `def` whose input text is `input` (for a caller that counts the calls a record
    /// keyed by the definition and the input would answer). Nothing by default.
    fn expand_call(&self, def: ItemKey, input: &str) {
        let _ = (def, input);
    }

    /// D116's equality check (end-state.md D158): a clock in nanoseconds asks
    /// each crate's solve to decide every cell again on demand over its frozen tables and
    /// compare. The library holds no clock: `None` by default, and the check does not run.
    fn decide_check(&self) -> Option<&dyn Fn() -> u64> {
        None
    }

    /// The check's report for crate `krate`. Nothing by default.
    fn decided(&self, krate: &str, check: &crate::DecideCheck<&str>) {
        let _ = (krate, check);
    }

    /// The on-demand decision of D116's check, planted wrong for a driver's control of its
    /// oracle (rule 23; blaze-cli names_oracle_tests.rs). Read only while [`Par::decide_check`]
    /// asks for the check, and it plants the decision alone: the whole solve, whose answers
    /// every later stage reads, is the same. [`DecidePlant::None`] by default.
    fn decide_plant(&self) -> DecidePlant {
        DecidePlant::None
    }

    /// E4: each crate's names written per group too ([`crate::CrateNames::groups`],
    /// cells/groups.rs). Off by default: only a caller that reads the groups asks (its tests,
    /// and the engine once it plans names by group); the command's `CrateScope` does not.
    fn names_groups(&self) -> bool {
        false
    }

    /// E4's one-group solve (cells/edit.rs `OneGroup`): solve only these modules from their
    /// text, every other module of the crate answered from its group's record, and write the
    /// members' groups alone. `None` by default: the whole crate.
    fn names_members(&self) -> Option<crate::cells::Members<'_>> {
        None
    }

    /// Inside [`Stage::Solve`]: the calling thread's cell solve passes into `part` (rule 16:
    /// the solve's own stretches, for the cost of a one-group solve). The part lasts until the
    /// thread's next mark. The library holds no clock: nothing by default.
    fn names_part(&self, part: NamesPart) {
        let _ = part;
    }

    /// A one-group solve decoded the crate's module tree record of `bytes` bytes
    /// (tree_record.rs): a count of the solve's cost (rule 16), nothing by default.
    fn tree_record_read(&self, bytes: usize) {
        let _ = bytes;
    }

    /// D189's strategy seam (rule 78): whether a body's blocks are modules of the crate
    /// ([`crate::surface::BlockScopes::Modules`], the default) or each body's own, solved by
    /// [`crate::body_scope`] after the crate's names are finished
    /// ([`crate::surface::BlockScopes::Bodies`]: the crate solve holds the bodies,
    /// `CrateNames::bodies`).
    fn block_scopes(&self) -> crate::surface::BlockScopes {
        crate::surface::BlockScopes::Modules
    }

    /// Whether to populate `Tables::by_place` (only in-memory `Names::item_at` / `blaze-ladder`
    /// link tests read it; record-based `crate_scope` builds skip it to save ~15–20 MB on `core`).
    fn track_by_place(&self) -> bool {
        true
    }
}

/// A planted bug of D116's on-demand decision ([`Par::decide_plant`]): a control, never the
/// command's choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecidePlant {
    None,
    /// The walk keeps a node's value at once though it read a node still open on its stack
    /// (cells `CellPlant::DecideCachesOpenCycle`): a glob cycle keeps the bottom it saw, so a
    /// name reached through the cycle is not found on demand.
    CachesOpenCycle,
}

/// The stretches of one crate's solve finer than a [`Stage`] ([`Par::names_part`]), in the
/// order a solve passes them; `Outside` and `Run` repeat once per round of made modules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NamesPart {
    /// Inside [`Stage::Files`]: the module tree walked over the files read so far.
    Walk,
    /// Inside [`Stage::Files`]: the files a walk named read and outlined.
    Outline,
    /// Inside [`Stage::Files`]: a one-group solve handed the module tree record found its
    /// inputs moved (a member in no row, a file gone, rows, lines, exports or macros not the
    /// record's) and makes the tree again from the files (tree_record.rs: the stated path).
    TreeAgain,
    /// The files' blocks made modules, before the cell core.
    Blocks,
    /// The cell core loaded: the module tree and the members' texts.
    Load,
    /// The modules outside a one-group solve's members filled from their groups' records.
    Outside,
    /// The cells decided (expansions included).
    Run,
    /// Every module's scope written from the decided cells.
    Scopes,
    /// The crate's groups found (`Par::names_groups`).
    Groups,
    /// Inside [`Stage::Publish`], after the root's exports and the refused calls: each group's
    /// record written over the final scopes.
    Records,
}

/// The stretches of one crate's solve, in the order a solve passes them ([`Par::stage`]).
/// `Expand` is entered from `Solve` and returns to it, once per macro call expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Stage {
    /// A try starts: the handed crates' records are gathered and the local graph is made. A
    /// try that ends in a `Need` is followed by another `Try` of the same crate, never `Done`.
    Try,
    /// Files read, outlined and walked into the module tree.
    Files,
    /// Each walked module's own text lowered to declarations; the crate root planned.
    Lower,
    /// The declaration records written and read back; the module chains.
    Decls,
    /// Imports and macro paths solved to a fixed point (expansion excluded).
    Solve,
    /// One macro call expanded: the macro run, its output outlined and lowered.
    Expand,
    /// After the solve: exports published, tables merged.
    Publish,
    /// The exports and inner records written.
    Write,
    /// The read list encoded and handed to the store with the two records.
    ReadList,
    /// The names record encoded and handed to the store.
    NamesRecord,
    /// The items record encoded and handed to the store.
    ItemsRecord,
    /// The crate's kept expansions written as one set and handed to the store.
    ExpansionsRecord,
    /// The crate's own exports record decoded for its dependents.
    Decode,
    /// The crate is done on this thread.
    Done,
}

impl Stage {
    /// Every stage in discriminant order.
    pub const ALL: [Stage; 14] = [
        Stage::Try,
        Stage::Files,
        Stage::Lower,
        Stage::Decls,
        Stage::Solve,
        Stage::Expand,
        Stage::Publish,
        Stage::Write,
        Stage::ReadList,
        Stage::NamesRecord,
        Stage::ItemsRecord,
        Stage::ExpansionsRecord,
        Stage::Decode,
        Stage::Done,
    ];
}

/// The parts of one macro call's expansion ([`Stage::Expand`]), in the order a call passes
/// them ([`Par::expand_part`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ExpandPart {
    /// The call and its macro found in the crate's tables, or asked of the defining crate.
    Find,
    /// The call's key made from its text and looked up in the crate's kept expansions
    /// ([`crate::expansions`]); on a hit its read list asked again and its record read back, and
    /// the call passes to [`ExpandPart::Render`] (size: the input's bytes).
    Kept,
    /// The definition: found prepared, or else its text lexed and its rules compiled.
    Define,
    /// The call's input text lexed into tokens (size: its bytes).
    LexInput,
    /// The call's shape taken from the input: an attribute's item, a derive's facts.
    Shape,
    /// A `macro_rules!` or `macro` run: matching and transcription (size: input tokens).
    RunRules,
    /// A function-like builtin run, its eager nested calls included (size: input tokens).
    RunBuiltin,
    /// A builtin derive or attribute run (size: input tokens).
    RunDerive,
    /// A proc macro run by the host (size: input tokens).
    RunProc,
    /// A fresh expansion written as its kept entry (size: tokens).
    Keep,
    /// The expansion's tokens written as text (size: tokens).
    Render,
    /// The text outlined: lexed and parsed again (size: its bytes).
    Outline,
    /// The outline lowered to declarations (size: the text's bytes).
    Lower,
    /// The expansion's modules made.
    Modules,
    /// The lowered tables merged into the run's.
    Tables,
    /// The blocks of the expansion's bodies that hold impls made modules.
    Blocks,
    /// The call's result stored for the solver.
    Store,
    /// The call is over.
    End,
}

impl ExpandPart {
    /// Every part in discriminant order.
    pub const ALL: [ExpandPart; 18] = [
        ExpandPart::Find,
        ExpandPart::Kept,
        ExpandPart::Define,
        ExpandPart::LexInput,
        ExpandPart::Shape,
        ExpandPart::RunRules,
        ExpandPart::RunBuiltin,
        ExpandPart::RunDerive,
        ExpandPart::RunProc,
        ExpandPart::Keep,
        ExpandPart::Render,
        ExpandPart::Outline,
        ExpandPart::Lower,
        ExpandPart::Modules,
        ExpandPart::Tables,
        ExpandPart::Blocks,
        ExpandPart::Store,
        ExpandPart::End,
    ];
}

/// One thread.
pub struct Serial;

impl Par for Serial {
    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>) {
        for at in 0..n {
            out.push(f(at));
        }
    }
}
