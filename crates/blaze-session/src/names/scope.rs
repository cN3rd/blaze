//! One crate's names resolved on a pool worker ([`resolve`]) from a [`ScopeJob`] the engine's
//! names stage makes (engine_names.rs). A job shares RECORD BYTES and read-only views only: its
//! dependencies' exports records ([`DepExports`], read in place), the packs' views and the
//! corrections, the crate's environment lent to be copied ([`EnvLent`]). The worker reads the
//! checkout files the crate names itself ([`JobTexts`]), compiles the macros it calls and holds
//! the solve's borrowed data in task-local storage. It returns an owned crate record.
//!
//! A crate's record is a function of its job: the same bytes whichever worker or order made it
//! (rule 25).

use core::cell::RefCell;
use core::sync::atomic::{AtomicBool, Ordering};
use std::string::String;

use blaze_drive::Input;
use blaze_ids::id::CrateItemKey;
use blaze_scope::body_scope::BlocksTally;
use blaze_scope::crate_env::EnvLent;
use blaze_scope::crate_scope::{CrateScopeError, resolve_crate_verified_with};
use blaze_scope::graph::Sysroot;
use blaze_scope::prepares::Prepares;
use blaze_scope::resolve::{
    CrateInput, ProcExport, ProcUnusable, ResolveOpts, ScopeStorage, SourceTexts, Unread,
};
use blaze_scope::scope_record::Verified;
use blaze_scope::task::Par;
use std::path::Path;

use super::{OUT_DOMAIN, Resolved, scope_record, sections, slot_of};
use crate::CliError;
use crate::engine_names::{NamesOracle, OracleCrate, OracleLinks};
use crate::engine_records::ReadError;
use crate::job_texts::{JobTextStorage, JobTexts};
use crate::store::Store;
use crate::work::Record;

/// Read-only inputs assembled by the engine Names worker or by the legacy check coordinator.
pub(crate) struct ScopeJob<'j> {
    /// The requested width of this job's file outline scope.
    pub(crate) workers: core::num::NonZeroU32,
    /// Where the crate's findings are kept: they leave the worker with its result, so the
    /// request's shared heap, named (never a conjured one).

    /// The crate's index in the world (its texts' `krate`).
    pub(crate) at: usize,
    /// Whether this crate belongs to a workspace member (only workspace members emit user-facing
    /// unresolved-path, missing-module, failed-call, include-outside, and test-mark findings).
    pub(crate) member: bool,
    /// Its input, its dependencies renumbered to `deps`' order.
    pub(crate) input: CrateInput<'j>,
    /// The exports record of each crate it reads, in its local order, each checked once where
    /// its bytes entered the command (engine_names.rs `checked`, rule 74): the job opens each in
    /// O(1) and checks none again.
    pub(crate) deps: &'j [Verified<'j>],
    pub(crate) sysroot: Sysroot,
    pub(crate) packs: crate::job_texts::Packs<'j>,
    pub(crate) outlined: Option<&'j [crate::engine_tasks::Outlined]>,
    pub(crate) corrected: &'j [(u32, &'j str, &'j str)],
    pub(crate) env: Option<EnvLent<'j, 'j>>,
    /// The command's proc-macro runner (`Names::procs`).
    pub(crate) procs: Option<&'j crate::proc_runner::ProcRunner<'static>>,
    /// `--names-oracle` (engine_names.rs [`NamesOracle`]): the crate's cells decided twice and
    /// compared; the clock the check is timed by.
    pub(crate) oracle: NamesOracle,
    pub(crate) clock: &'j blaze_core::wait::Monotonic,
    /// Status board for reporting live proc-macro expansion activity.
    pub(crate) board: Option<&'j crate::engine_status::Board<'j>>,
    /// D189 block-scope strategy (`BlockScopes::Bodies` for safe pure-Rust workspace members
    /// so `HeldBodiesRecord`, `TreeRecord`, and `MacroEffect` items emit from one resolve pass).
    pub(crate) block_scopes: blaze_scope::surface::BlockScopes,
}

impl ScopeJob<'_> {
    fn texts<'a>(
        &'a self,
        root: &'a Path,
        storage: &'a JobTextStorage<'a>,
        env: Option<&'a blaze_scope::crate_env::CrateEnv<'a>>,
        callers: &'a [(usize, usize, blaze_expand::Edition)],
    ) -> JobTexts<'a> {
        JobTexts {
            root,
            storage,
            packs: self.packs,
            outlined: self.outlined,
            corrected: self.corrected,
            env: env.map(|env| (self.at, env)),
            envs: None,
            read: RefCell::new(Vec::new()),
            unread: RefCell::new(Vec::new()),
            data: RefCell::new(Vec::new()),
            left: RefCell::new(Vec::new()),
            procs: crate::job_texts::Procs::of(self.procs),
            own: Some(self.at),
            callers,
            by_need: None,
            run_stopped: core::cell::Cell::new(None),
            proc_exports_cache: core::cell::OnceCell::new(),
            activity: self.board.map(|board| (board, self.clock)),
        }
    }
}

/// How a `CrateScope` job reads each dependency's exports section (rule 78: one seam). The
/// engine's names stage reads them in place through the request's one reader
/// (engine_records.rs `EngineRecords::exports`, engine_names.rs), so a wave's frame holds no
/// dependency's bytes. `krate` names the dependency for the names tests' watch (sections.rs
/// `watch`).
pub(crate) trait DepExports<'j, 's> {
    fn exports(
        &mut self,
        store: &mut dyn Store<'s>,
        input: &Input,
        krate: &str,
    ) -> Result<&'j [u8], ReadError>;
}

/// A crate's resolution as its job made it, owned: what the engine's names stage files.
pub(crate) enum Resolution {
    /// Resolved (or failed, its failure filed in `resolved`); `ok`: the resolution itself
    /// succeeded; `unresolved`: its unresolved paths; `oracle`: under `--names-oracle`, the
    /// comparison its check reported (`None` when none did); `d189`: when solved with
    /// `BlockScopes::Bodies`, the persisted D189 sidecar (`BZHB` v2, `BZMT` v5, `MacroEffect`
    /// `ItemsRecord` v21) encoded from that pass.
    Record {
        resolved: Resolved,
        ok: bool,
        unresolved: u32,
        oracle: Option<OracleCrate>,
        d189: Option<crate::engine_names::D189Sidecar>,
    },
    /// It needs these crates' records first.
    Need(std::vec::Vec<CrateItemKey>),
    /// A planned source changed before the worker read it. Publish no answer.
    Stale(String),
    /// Its solve panicked (its message went to the error stream): it fails alone (rule 20) as
    /// a panic, which stands on no reads (engine_scripts.rs `stands_on_reads`).
    Panicked { words: String },
}

/// Which of the sysroot crates `all` (core, alloc, std, proc_macro, by world index) the
/// crate at `at`, whose own dependencies are `own`, is given. A toolchain crate (`toolchain`):
/// those its shelf row names, which are its edges (the cutter writes the sysroot crates a root
/// names as real dependencies: blaze_toolchain::implied), read here and nowhere else. A crate of
/// the program: every one the world holds (which `std` it names is its `Implicit`'s; what its
/// root's `#![no_std]` drops is blaze-scope graph.rs `externs`'). Never the crate itself.
pub(crate) fn sysroot_given(
    toolchain: bool,
    at: usize,
    all: [Option<usize>; 4],
    own: &[(&str, usize)],
) -> [bool; 4] {
    let mut given = [false; 4];
    for (slot, s) in given.iter_mut().zip(all) {
        let Some(s) = s else { continue };
        *slot = s != at && (!toolchain || own.iter().any(|(_, d)| *d == s));
    }
    given
}

/// Stage-scoped compiled declarative macro cache (`Prepares`) and optional Wave-0 pre-parsed ZIR
/// outline cache (`PreparsedOutlines`), shared across all crates in one `Names` stage so
/// `core`/`std`/`serde`/`cfg_if!` macros and source outlines are built once per build and freed
/// cleanly when the stage finishes (rule 70).
pub(crate) struct SharedPrepares {
    inner: std::sync::Arc<Prepares>,
    outlines: Option<crate::engine_names::engine_outlines::PreparsedOutlines>,
}

impl SharedPrepares {
    pub(crate) fn with_outlines(
        outlines: crate::engine_names::engine_outlines::PreparsedOutlines,
    ) -> Self {
        Self { inner: std::sync::Arc::new(Prepares::new()), outlines: Some(outlines) }
    }

    pub(crate) fn share(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            outlines: self
                .outlines
                .as_ref()
                .map(crate::engine_names::engine_outlines::PreparsedOutlines::share),
        }
    }

    pub(crate) fn outlines(
        &self,
    ) -> Option<&crate::engine_names::engine_outlines::PreparsedOutlines> {
        self.outlines.as_ref()
    }

    fn prepares(&self) -> &Prepares {
        &self.inner
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedPrepares>();
};

/// Thin wrapper over `&JobTexts<'n>` adding warmed, thread-safe `par_proc_macro` execution for
/// wave-batched parallel macro expansion while preserving 100% identical serial `SourceTexts`
/// behavior on the main thread.
struct ParTexts<'t, 'n> {
    inner: &'t JobTexts<'n>,
    warmed: AtomicBool,
}

impl<'t, 'n> ParTexts<'t, 'n> {
    fn new(inner: &'t JobTexts<'n>) -> Self {
        Self { inner, warmed: AtomicBool::new(false) }
    }
}

impl<'t, 'n> SourceTexts<'n> for ParTexts<'t, 'n> {
    fn dir_modules(&self, krate: usize, root: &str) -> Result<Option<&'n [&'n str]>, Unread<'n>> {
        self.inner.dir_modules(krate, root)
    }

    fn read(&self, krate: usize, path: &str) -> Option<&'n str> {
        self.inner.read(krate, path)
    }

    fn source(&self, krate: usize, path: &str) -> Result<Option<&'n str>, Unread<'n>> {
        self.inner.source(krate, path)
    }

    fn read_data(&self, krate: usize, from: &str, path: &str) -> Option<&'n [u8]> {
        self.inner.read_data(krate, from, path)
    }

    fn source_data(
        &self,
        krate: usize,
        from: &str,
        path: &str,
    ) -> Result<Option<&'n [u8]>, Unread<'n>> {
        self.inner.source_data(krate, from, path)
    }

    fn left_package(&self, krate: usize, left: blaze_scope::include_place::LeftPackage<'_>) {
        self.inner.left_package(krate, left);
    }

    fn proc_macro_key(&self, krate: usize) -> Option<CrateItemKey> {
        self.inner.proc_macro_key(krate)
    }

    fn proc_exports(&self, krate: usize) -> Result<Option<&'n [ProcExport<'n>]>, &'n str> {
        self.inner.proc_exports(krate)
    }

    fn run_proc_macro(
        &self,
        krate: usize,
        def: &blaze_expand::MacroDefinition,
        call: blaze_expand::ProcCall<'_>,
    ) -> Result<blaze_expand::Produced, blaze_expand::HostError> {
        self.inner.run_proc_macro(krate, def, call)
    }

    fn proc_macro_unusable(
        &self,
        krate: usize,
        def: &blaze_expand::MacroDefinition,
    ) -> Option<ProcUnusable<'n>> {
        self.inner.proc_macro_unusable(krate, def)
    }

    fn crate_env(&self, krate: usize) -> Option<&blaze_scope::crate_env::CrateEnv<'n>> {
        self.inner.crate_env(krate)
    }

    fn attr_plant(&self) -> blaze_scope::resolve::AttrPlant {
        self.inner.attr_plant()
    }

    fn attr_order(&self) -> blaze_scope::resolve::AttrOrder {
        self.inner.attr_order()
    }

    fn reach_plant(&self) -> blaze_scope::resolve::ReachPlant {
        self.inner.reach_plant()
    }

    fn prepare_par_proc(&self, krate: usize, def: &blaze_expand::MacroDefinition) {
        if self.warmed.load(Ordering::Acquire) {
            return;
        }
        let crate::job_texts::Procs::Made(procs) = self.inner.procs else { return };
        if !matches!(
            self.inner.packs,
            crate::job_texts::Packs::Open(_) | crate::job_texts::Packs::SyncLazy(_)
        ) {
            return;
        }
        if let Some(&(_, world_at, _)) = self.inner.callers.iter().find(|&&(k, _, _)| k == krate) {
            // Warm the caller on the main thread before workers can touch it.
            let _ = procs.unusable(self.inner.packs, world_at, def);
            self.warmed.store(true, Ordering::Release);
        }
    }

    fn par_proc_macro(
        &self,
        krate: usize,
        def: &blaze_expand::MacroDefinition,
        call: blaze_expand::ProcCall<'_>,
    ) -> Option<Result<blaze_expand::Produced, blaze_expand::HostError>> {
        if !self.warmed.load(Ordering::Acquire) {
            return None;
        }
        let crate::job_texts::Procs::Made(procs) = self.inner.procs else {
            return None;
        };
        if !matches!(
            self.inner.packs,
            crate::job_texts::Packs::Open(_) | crate::job_texts::Packs::SyncLazy(_)
        ) {
            return None;
        }
        let &(_, world_at, edition) = self.inner.callers.iter().find(|&&(k, _, _)| k == krate)?;
        procs.run(self.inner.packs, world_at, edition, def, call).ok().map(Ok)
    }
}

/// File outlines may be shared; generic lowering and expansion stay on this worker.
struct FilePar<'p> {
    oracle: NamesOracle,
    now: &'p dyn Fn() -> u64,
    seen: RefCell<Option<Seen>>,
    /// D189 block-scope strategy selected by the enclosing [`ScopeJob`].
    block_scopes: blaze_scope::surface::BlockScopes,
    /// Stage-wide Wave-0 pre-parsed ZIR outline cache (`None` outside `engine_names`).
    outlines: Option<&'p crate::engine_names::engine_outlines::PreparsedOutlines>,
}

/// One crate's check as D116's `DecideCheck` reported it, before its items are named by path.
struct Seen {
    cells: u64,
    differences: u64,
    waits: u64,
    hops: u64,
    examples: std::vec::Vec<SeenDifference>,
    links: SeenLinks,
}

struct SeenDifference {
    module: blaze_ids::id::ItemKey,
    ns: blaze_surface::Namespace,
    name: String,
    layer: blaze_scope::CellLayer,
    whole: blaze_scope::CellValue,
    decided: Option<blaze_scope::CellValue>,
}

enum SeenLinks {
    NotRun,
    Agreed {
        modules: u64,
        names: u64,
        capped: u64,
    },
    /// agree.rs's first disagreement, as its `Display` says it.
    Differ(String),
}

impl Par for FilePar<'_> {
    fn decide_check(&self) -> Option<&dyn Fn() -> u64> {
        self.oracle.on().then_some(self.now)
    }

    fn decided(&self, _krate: &str, check: &blaze_scope::DecideCheck<&str>) {
        let mut examples = std::vec::Vec::with_capacity(check.examples.len());
        for d in check.examples.iter() {
            examples.push(SeenDifference {
                module: d.module,
                ns: d.ns,
                name: String::from(d.name),
                layer: d.layer,
                whole: d.whole,
                decided: d.decided,
            });
        }
        let links = match check.links() {
            None => SeenLinks::NotRun,
            Some(Ok(agreed)) => SeenLinks::Agreed {
                modules: agreed.modules,
                names: agreed.names,
                capped: agreed.capped,
            },
            Some(Err(differ)) => {
                SeenLinks::Differ(std::fmt::format(core::format_args!("{differ}")))
            }
        };
        *self.seen.borrow_mut() = Some(Seen {
            cells: check.cells,
            differences: check.differences,
            waits: check.waits,
            hops: check.hops,
            examples,
            links,
        });
    }

    fn decide_plant(&self) -> blaze_scope::task::DecidePlant {
        self.oracle.plant()
    }

    fn map<T, F: Fn(usize) -> T>(&self, n: usize, f: F, out: &mut Vec<T>) {
        out.extend((0..n).map(f));
    }

    fn track_by_place(&self) -> bool {
        false
    }

    fn block_scopes(&self) -> blaze_scope::surface::BlockScopes {
        self.block_scopes
    }

    fn outline_files<'a>(
        &self,
        krate: &'a str,
        files: &[(&'a str, &'a str)],
        edition: blaze_surface::Edition,
        defaults: blaze_zir::Extensions,
        out: &mut Vec<blaze_zir::file_items::Outline>,
    ) -> Result<(), blaze_scope::resolve::NamesError<'a>> {
        if let Some(cache) = self.outlines {
            use crate::engine_names::engine_outlines::OutlineCacheKey;
            out.reserve(files.len());
            for &(_path, text) in files {
                let key = OutlineCacheKey::of(text, edition, defaults);
                if let Some(hit) = cache.get_key_into(&key) {
                    out.push(hit);
                } else {
                    let parsed = blaze_scope::resolve::SharedOutline::parse_with_defaults(
                        text, edition, defaults,
                    );
                    out.push(parsed.copy_into());
                    cache.insert_key(key, parsed);
                }
            }
            return Ok(());
        }
        blaze_scope::task::Serial.outline_files(krate, files, edition, defaults, out)
    }
}

/// A crate whose resolution failed before or around its solve, `words` saying why.
fn failed_scope(words: String) -> Resolution {
    Resolution::Record {
        resolved: Resolved {
            out: crate::work::failed_out(),
            payload: (sections::write(0, [&[][..]; sections::SECTIONS])).into_vec(),
            files: std::vec::Vec::new(),
            absent: std::vec::Vec::new(),
            data: std::vec::Vec::new(),
            findings: std::vec::Vec::new(),
            left_package: std::vec::Vec::new(),
            failed: Some(words),
            failed_calls: std::vec::Vec::new(),
            module_missing: std::vec::Vec::new(),
            test_marks: std::vec::Vec::new(),
            expansions: crate::work::Extras::none(),
            used_dep_prefixes: None,
        },
        ok: false,
        unresolved: 0,
        oracle: None,
        d189: None,
    }
}

/// D189 step 4's `--block-scopes=bodies` differential of one crate (blaze-scope crate_scope.rs
/// `block_scopes_modules_side` then `block_scopes_bodies_side`). Each solve drops its own
/// storage before returning. A panic fails the comparison, not the crate's primary solve.
fn blocks_differential(
    root: &Path,
    job: &ScopeJob<'_>,
    env: Option<&blaze_scope::crate_env::CrateEnv<'_>>,
    callers: &[(usize, usize, blaze_expand::Edition)],
    now: &dyn Fn() -> u64,
) -> (BlocksTally, Option<String>) {
    let crate_name = job.input.name;
    // The oracle checks the dependencies again independently of the primary solve.
    let deps: Vec<_> = job.deps.iter().map(|proof| proof.bytes()).collect();
    let par = FilePar {
        oracle: NamesOracle::Off,
        now,
        seen: RefCell::new(None),
        block_scopes: blaze_scope::surface::BlockScopes::Modules,
        outlines: None,
    };
    let modules = {
        let ran = crate::work::unwinding(|| {
            let storage = ScopeStorage::default();
            let text_storage = JobTextStorage::default();
            let texts = job.texts(root, &text_storage, env, callers);
            blaze_scope::crate_scope::block_scopes_modules_side(
                &job.input,
                &deps,
                job.sysroot,
                &texts,
                job.at,
                &par,
                &Prepares::new(),
                &storage,
            )
            .map_err(|error| {
                std::fmt::format(core::format_args!(
                    "block scopes differential: crate `{crate_name}`: DID NOT RUN: {error}"
                ))
            })
        });
        match ran {
            Ok(Ok(side)) => side,
            Ok(Err(words)) => return (BlocksTally::failed(), Some(words)),
            Err(crate::work::Panicked) => {
                return (
                    BlocksTally::failed(),
                    Some(std::format!(
                        "block scopes differential: crate `{crate_name}`: DID NOT RUN: the `Modules` solve panicked"
                    )),
                );
            }
        }
    };

    let ran = crate::work::unwinding(|| {
        let storage = ScopeStorage::default();
        let text_storage = JobTextStorage::default();
        let texts = job.texts(root, &text_storage, env, callers);
        match blaze_scope::crate_scope::block_scopes_bodies_side(
            &modules,
            &job.input,
            &deps,
            job.sysroot,
            &texts,
            job.at,
            &par,
            &Prepares::new(),
            &storage,
        ) {
            Ok(verdict) if verdict.agrees() => (BlocksTally::of(&verdict), None),
            Ok(verdict) => {
                (BlocksTally::of(&verdict), Some(std::fmt::format(core::format_args!("{verdict}"))))
            }
            Err(error) => (
                BlocksTally::failed(),
                Some(std::fmt::format(core::format_args!(
                    "block scopes differential: crate `{crate_name}`: DID NOT RUN: {error}"
                ))),
            ),
        }
    });
    match ran {
        Ok(out) => out,
        Err(crate::work::Panicked) => (
            BlocksTally::failed(),
            Some(std::format!(
                "block scopes differential: crate `{crate_name}`: DID NOT RUN: the `Bodies` solve panicked"
            )),
        ),
    }
}

/// Resolve a crate and return its owned record and read lists. Shared prepares let the
/// Names stage reuse compiled declarative macros across workers.
pub(crate) fn resolve_with_prepares(
    root: &Path,
    job: &ScopeJob<'_>,
    shared_prepares: Option<&SharedPrepares>,
) -> Resolution {
    match resolve_single_pass(root, job, job.block_scopes, shared_prepares) {
        SinglePass::Done(resolution) => resolution,
        SinglePass::NeedModulesSections { d189 } => {
            debug_assert!(job.block_scopes == blaze_scope::surface::BlockScopes::Bodies);
            // blaze_scope::resolve::blocks_of either holds a body (D189) or enters its items
            // into the crate's scopes (Sections 2/3). Later body jobs can read the held scopes, but
            // omitting those items from the primary records would change their bytes and cells.
            match resolve_single_pass(
                root,
                job,
                blaze_scope::surface::BlockScopes::Modules,
                shared_prepares,
            ) {
                SinglePass::Done(mut resolution) => {
                    if let Resolution::Record { d189: slot, .. } = &mut resolution {
                        *slot = d189;
                    }
                    resolution
                }
                SinglePass::NeedModulesSections { .. } => failed_scope(std::format!(
                    "crate `{}`: `BlockScopes::Modules` pass unexpectedly requested module sections",
                    job.input.name
                )),
            }
        }
    }
}

enum SinglePass {
    Done(Resolution),
    NeedModulesSections { d189: Option<crate::engine_names::D189Sidecar> },
}

fn resolve_single_pass(
    root: &Path,
    job: &ScopeJob<'_>,
    block_scopes: blaze_scope::surface::BlockScopes,
    shared_prepares: Option<&SharedPrepares>,
) -> SinglePass {
    let failed_with = |words| SinglePass::Done(failed_scope(words));
    let par_workers = usize::try_from(job.workers.get()).unwrap_or(1);
    let resolve_opts = ResolveOpts { write_inner: false, parallel: par_workers > 1, par_workers };
    let storage = ScopeStorage::default();
    let crate_name = job.input.name;
    let env = match job.env {
        None => None,
        Some(lent) => match lent.copy_in(&storage) {
            Ok(env) => Some(env),
            Err(error) => {
                return failed_with(std::format!(
                    "crate `{crate_name}`: its environment's build-script record did not open again: {error:?}"
                ));
            }
        },
    };
    let callers = [(job.at, job.at, job.input.edition)];
    let text_storage = JobTextStorage::default();
    let texts = job.texts(root, &text_storage, env.as_ref(), &callers);
    let now = || crate::engine_times::ns(blaze_core::wait::Clock::now(job.clock));
    let (done, seen) = {
        let par_texts = ParTexts::new(&texts);
        let par = FilePar {
            oracle: job.oracle,
            now: &now,
            seen: RefCell::new(None),
            block_scopes,
            outlines: shared_prepares.and_then(SharedPrepares::outlines),
        };
        #[cfg(test)]
        tests::SOLVES.with(|count| count.set(count.get() + 1));
        let solved = crate::work::unwinding_msg(|| match shared_prepares {
            Some(shared) => resolve_crate_verified_with(
                &job.input,
                job.deps,
                job.sysroot,
                &par_texts,
                job.at,
                &par,
                shared.prepares(),
                resolve_opts,
                &storage,
            ),
            None => {
                let local_prepares = Prepares::new();
                resolve_crate_verified_with(
                    &job.input,
                    job.deps,
                    job.sysroot,
                    &par_texts,
                    job.at,
                    &par,
                    &local_prepares,
                    resolve_opts,
                    &storage,
                )
            }
        });
        let done = match solved {
            Ok(done) => done,
            Err(message) => {
                let words =
                    std::format!("crate `{crate_name}`: resolving its names panicked: {message}");
                return SinglePass::Done(Resolution::Panicked { words });
            }
        };
        (done, par.seen.into_inner())
    };
    if let Some(path) = texts.stale_checkout() {
        return SinglePass::Done(Resolution::Stale(String::from(path)));
    }
    if let crate::job_texts::Packs::SyncLazy(lazy) = job.packs {
        if let Some(why) = lazy.refused() {
            let words = std::fmt::format(core::format_args!("crate `{crate_name}`: {why}"));
            return failed_with(String::from(words.as_str()));
        }
    }
    // Single-pass D189 sidecar encoding (`BZHB` v2, `BZMT` v5, and `ItemsRecord` v21 with
    // `MacroEffect`s) directly from this `BlockScopes::Bodies` solve.
    let d189 = if let (blaze_scope::surface::BlockScopes::Bodies, Ok(done_ok)) =
        (block_scopes, done.as_ref())
    {
        let sidecar = crate::engine_names::encode_d189_sidecar(done_ok.names);
        if !done_ok.names.bodies.is_empty() {
            return SinglePass::NeedModulesSections { d189: sidecar };
        }
        sidecar
    } else {
        None
    };
    // The crate's comparison, its items named by path while its names are at hand.
    let oracle = match (job.oracle.on(), seen) {
        (true, Some(seen)) => {
            Some(oracle_crate(crate_name, seen, done.as_ref().ok().map(|done| done.names)))
        }
        (false, _) | (true, None) => None,
    };
    // `--block-scopes=bodies` (D189 step 4, proof 3): the crate solved again under each
    // block-scope strategy, its own texts read afresh (the crate's read list above is not
    // touched), and its impl tables compared. Every crate adds its tally to the oracle's
    // block-scopes count line (`o.blocks`); one that differs or did not run also gives its
    // verdict line (`o.blocks_line`), listed under its own cap (engine_check.rs). The span is the
    // proof it ran (rule 61).
    let oracle = match (job.oracle.blocks(), oracle) {
        (true, Some(mut o)) => {
            let (tally, line) = blocks_differential(root, job, env.as_ref(), &callers, &now);
            o.blocks = Some(tally);
            o.blocks_line = line;
            Some(o)
        }
        (_, o) => o,
    };
    // Each include that left its package inside the workspace (D111): a warning finding at
    // its call, placed in the crate's own files (none when the crate failed or is external).
    let left_package = match (job.member, &done) {
        (true, Ok(done)) => crate::names::include_outside::findings(
            done.names,
            &texts.left.borrow(),
            job.input.shown_from,
        ),
        (false, _) | (true, Err(_)) => std::vec::Vec::new(),
    };
    // The out of a resolved crate: its names record here, its files below ([`OUT_DOMAIN`]);
    // `None`: failed ([`crate::work::failed_out`]).
    // Each failed or refused macro call of the crate's own code (a `main` the implicit
    // `::std::main` did not write among them): an error finding at the call with its reason.
    let failed_calls = match (job.member, &done) {
        (true, Ok(done)) => crate::names::failed_call::findings(done.names),
        (false, _) | (true, Err(_)) => std::vec::Vec::new(),
    };
    // Each `mod` of the crate's own code whose file is at neither place (or whose `#[path]`
    // names none): an error finding at the `mod` item (E0583; cfg decided by the walk). The
    // module is empty for the rest of the crate, which is still solved.
    let module_missing = match (job.member, &done) {
        (true, Ok(done)) => crate::names::module_missing::findings(done.names),
        (false, _) | (true, Err(_)) => std::vec::Vec::new(),
    };
    // The crate's failed dependencies (each handed as an error record, engine_names.rs): a path
    // that fails behind one (written into it, or through a glob or import that failed into it)
    // waits on it, counted, never a finding (plan row A8, rule 19; blaze-scope waits_on.rs).
    let failed_deps = {
        let mut failed_deps = std::vec::Vec::new();
        failed_deps.extend(job.input.deps.iter().filter_map(|(called, at)| {
            let (key, name) =
                blaze_scope::crate_scope::error_record_crate(job.deps.get(*at)?.bytes())?;
            Some(blaze_scope::waits_on::FailedDep { called: Some(*called), name, key })
        }));
        failed_deps
    };
    let has_surface = !texts.read.borrow().is_empty() || !texts.unread.borrow().is_empty();
    let used_dep_prefixes = match (job.member, &done) {
        (true, Ok(done)) => Some(done.used_dep_prefixes()),
        (false, _) | (true, Err(_)) => None,
    };
    let (out, payload, findings, failed, ok, unresolved, test_marks, expansions) = match done {
        Ok(done) => match scope_record(
            job.workers,
            &done,
            crate_name,
            job.member,
            has_surface,
            &blaze_scope::waits_on::WaitsOn::of(done.names, &failed_deps),
        ) {
            Ok(record) => {
                // Exports + Section 2 (`names_record`) + Section 3 (`items_record`) + expansion
                // directory digest (rule 21): replaces the dead `done.inner` serialization while
                // covering every public and private name, item, and expansion of the crate.
                let mut out = blaze_ids::Hasher::new(OUT_DOMAIN);
                out.update(&u64::try_from(done.record.len()).unwrap_or(u64::MAX).to_le_bytes())
                    .update(&done.record);
                out.id(&record.names_out);
                out.id(&record.items_out);
                out.id(&record.expansions_out);
                (
                    Some(out),
                    record.payload,
                    record.findings,
                    record.tests_refused,
                    true,
                    record.unresolved,
                    record.test_marks,
                    record.expansions,
                )
            }
            Err(unwritten) => (
                None,
                (sections::write(0, [&[][..]; sections::SECTIONS])).into_vec(),
                std::vec::Vec::new(),
                Some(std::format!("{unwritten}")),
                true,
                0,
                std::vec::Vec::new(),
                crate::work::Extras::none(),
            ),
        },
        Err(CrateScopeError::Need(keys)) => {
            return SinglePass::Done(Resolution::Need(keys.iter().copied().collect()));
        }
        // The crate's typed failure is its answer: a record whose out
        // says failed, with the files it read so far as its read list, so it stands until
        // one of them moves and a reader of it fails `Waited` on it.
        Err(error) => (
            None,
            (sections::write(0, [&[][..]; sections::SECTIONS])).into_vec(),
            std::vec::Vec::new(),
            Some(std::format!("crate `{crate_name}`: its names could not be resolved: {error:?}")),
            false,
            0,
            std::vec::Vec::new(),
            crate::work::Extras::none(),
        ),
    };
    // The drive names a module file by its slot (`x.rs` for `x/mod.rs` too, sweep.rs): a
    // read of either place is a read of the slot's `Surface`.
    let (mut read, mut lacked): (std::vec::Vec<String>, std::vec::Vec<String>) =
        (std::vec::Vec::new(), std::vec::Vec::new());
    for (path, text) in texts.read.into_inner() {
        match text {
            Some(_) => read.push(String::from(path)),
            None => lacked.push(String::from(path)),
        }
    }
    // A file read `Unknown` (there, not module text: job_texts.rs `unread`) is a read of the
    // file as any other, so the answer (this job's failure) is asked again when it moves.
    for entry in texts.unread.into_inner().iter() {
        read.push(String::from(entry.path));
    }
    read.sort_unstable();
    lacked.sort_unstable();
    let (mut files, mut absent) = (read.clone(), lacked.clone());
    let looked = |slot: &str| {
        [&read, &lacked]
            .iter()
            .any(|list| list.binary_search_by(|path| path.as_str().cmp(slot)).is_ok())
    };
    for path in files.iter_mut().chain(absent.iter_mut()) {
        *path = slot_of(core::mem::take(path), looked);
    }
    files.sort_unstable();
    files.dedup();
    absent.sort_unstable();
    absent.dedup();
    absent.retain(|path| files.binary_search(path).is_err());
    // Each file read as data, with the slot of the file whose call read it: that file's
    // outline lists it as a data part, so it is the home its want names.
    let mut data: std::vec::Vec<(String, String)> = texts
        .data
        .into_inner()
        .into_iter()
        .map(|(path, from, _)| (String::from(path), slot_of(String::from(from), looked)))
        .collect();
    data.sort_unstable();
    data.dedup();
    // The checkout files the crate holds, each at its own place (`x/mod.rs`, not its slot:
    // a body's file is matched by its path), sorted: what a body's check reads of the
    // items record to find its owner.
    let out = match out {
        Some(mut hasher) => {
            hasher.update(&(u64::try_from(read.len()).unwrap_or(u64::MAX)).to_le_bytes());
            for path in read.iter() {
                hasher
                    .update(&(u64::try_from(path.len()).unwrap_or(u64::MAX)).to_le_bytes())
                    .update(path.as_bytes());
            }
            hasher.finish()
        }
        None => crate::work::failed_out(),
    };
    SinglePass::Done(Resolution::Record {
        resolved: Resolved {
            out,
            payload,
            files,
            absent,
            data,
            findings,
            left_package,
            failed,
            failed_calls,
            module_missing,
            test_marks,
            expansions,
            used_dep_prefixes: if ok { used_dep_prefixes } else { None },
        },
        ok,
        unresolved,
        oracle,
        d189: if ok { d189 } else { None },
    })
}

/// The crate's comparison, owned on `kept`: its counts, and a line for each disagreement its
/// check kept naming the crate, the module by path, the namespace, the name and both answers,
/// each found item by its path where `names` declares it (else its key).
fn oracle_crate(
    krate: &str,
    seen: Seen,
    names: Option<&blaze_scope::resolve::CrateNames<'_>>,
) -> OracleCrate {
    let mut lines = std::vec::Vec::with_capacity(seen.examples.len() + 1);
    for d in seen.examples.iter() {
        let module = Module { key: d.module, names };
        let whole = Answer { value: Some(d.whole), names };
        let decided = Answer { value: d.decided, names };
        lines.push(std::fmt::format(core::format_args!("crate `{krate}` module {module} {} `{}` ({:?}): whole solve {whole}, on demand {decided}", d.ns.name(), d.name, d.layer)));
    }
    let links = match seen.links {
        SeenLinks::NotRun => OracleLinks::NotRun,
        SeenLinks::Agreed { modules, names, capped } => {
            OracleLinks::Agreed { modules, names, capped }
        }
        SeenLinks::Differ(words) => {
            lines.push(std::fmt::format(core::format_args!(
                "crate `{krate}` names records: {words}"
            )));
            OracleLinks::Differ
        }
    };
    let modules = names.map_or(0, |names| {
        u64::try_from(names.tree.modules.len() + names.made.len()).unwrap_or(u64::MAX)
    });
    OracleCrate {
        krate: String::from(krate),
        cells: seen.cells,
        differences: seen.differences,
        waits: seen.waits,
        hops: seen.hops,
        modules,
        links,
        lines,
        blocks: None,
        blocks_line: None,
    }
}

/// A module, printed by its path (`krate::a::b`) where the crate's names hold it, else its key.
struct Module<'n, 'a> {
    key: blaze_ids::id::ItemKey,
    names: Option<&'n blaze_scope::resolve::CrateNames<'a>>,
}

impl core::fmt::Display for Module<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.names.and_then(|names| names.path_of(self.key)) {
            Some(path) => write!(f, "`{path}`"),
            None => write!(f, "{:x}", self.key),
        }
    }
}

/// A decided cell's value, a found item by its path.
struct Answer<'n, 'a> {
    value: Option<blaze_scope::CellValue>,
    names: Option<&'n blaze_scope::resolve::CrateNames<'a>>,
}

impl core::fmt::Display for Answer<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        use blaze_scope::CellValue;
        let item =
            |f: &mut core::fmt::Formatter<'_>, def: blaze_surface::Def| -> core::fmt::Result {
                match self.names.and_then(|names| item_path(names, def)) {
                    Some((path, "")) => write!(f, "`{path}` ({:?})", def.kind),
                    Some((module, name)) => write!(f, "`{module}::{name}` ({:?})", def.kind),
                    None => write!(f, "{:?} {:x}", def.kind, def.key),
                }
            };
        match self.value {
            None => write!(f, "undecided"),
            Some(CellValue::NotFound) => write!(f, "not found"),
            Some(CellValue::Outside) => write!(f, "outside (an import stage 1 does not follow)"),
            Some(CellValue::Found(def, vis)) => {
                item(f, def)?;
                write!(f, " {vis:?}")
            }
            Some(CellValue::Ambiguous(def, vis)) => {
                write!(f, "ambiguous, the first ")?;
                item(f, def)?;
                write!(f, " {vis:?}")
            }
        }
    }
}

/// Where `def` is declared among the crate's modules and calls: its module's path and its name
/// (a module: its own path and no name); an item a macro call wrote, by the call's module.
fn item_path<'n, 'a: 'n>(
    names: &'n blaze_scope::resolve::CrateNames<'a>,
    def: blaze_surface::Def,
) -> Option<(&'n str, &'n str)> {
    if def.kind == blaze_surface::DefKind::Module {
        return Some((names.path_of(def.key)?, ""));
    }
    let declares = |decls: &blaze_surface::DeclsBuilder<&'a str>| -> Option<&'a str> {
        decls
            .items
            .iter()
            .find(|item| item.def.key == def.key)
            .map(|item| item.name)
            .or_else(|| decls.macro_rules.iter().find(|m| m.def == def.key).map(|m| m.name))
    };
    for (module, (_, decls)) in names.decls.iter() {
        if let Some(name) = declares(decls) {
            return Some((names.path_of(*module)?, name));
        }
    }
    for (module, made) in names.made.iter() {
        if let Some(name) = declares(&made.decls) {
            return Some((names.path_of(*module)?, name));
        }
    }
    for (call, expansion) in names.expansions.iter() {
        if let Some(name) = expansion.decls().and_then(declares) {
            return Some((names.path_of(call_module(names, *call)?)?, name));
        }
    }
    None
}

/// The module whose text, or whose call's expansion, holds macro call `call` (expansions
/// nest at most [`blaze_scope::MAX_EXPANSIONS`] deep: the walk is bounded by it, rule 18).
fn call_module<'a>(
    names: &blaze_scope::resolve::CrateNames<'a>,
    mut call: blaze_ids::id::ItemKey,
) -> Option<blaze_ids::id::ItemKey> {
    let holds = |decls: &blaze_surface::DeclsBuilder<&'a str>, call: blaze_ids::id::ItemKey| {
        decls.calls.iter().any(|c| c.call == call)
    };
    for _ in 0..blaze_scope::MAX_EXPANSIONS {
        if let Some((module, _)) = names.decls.iter().find(|(_, (_, decls))| holds(decls, call)) {
            return Some(*module);
        }
        if let Some((module, _)) = names.made.iter().find(|(_, made)| holds(&made.decls, call)) {
            return Some(*module);
        }
        call = *names
            .expansions
            .iter()
            .find(|(_, expansion)| expansion.decls().map_or(false, |d| holds(d, call)))?
            .0;
    }
    None
}

pub(crate) struct FindingText(pub(crate) &'static str);

impl Resolved {
    /// File the resolver's ordered diagnostics in either check driver's record.
    pub(crate) fn file_findings(&self, made: &mut Record) -> Result<(), FindingText> {
        let mut finding = |rule, at, bytes: &[u8], what| -> Result<(), FindingText> {
            let words = core::str::from_utf8(bytes).map_err(|_| FindingText(what))?;
            made.find(rule, at, &[words]);
            Ok(())
        };
        for (rule, f) in &self.findings {
            finding(*rule, f.at, &f.message, "a path's segment is not UTF-8")?;
        }
        for f in &self.failed_calls {
            finding(
                super::failed_call::FAILED_CALL,
                f.at,
                &f.message,
                "a failed call's words are not UTF-8",
            )?;
        }
        for f in self.module_missing.iter() {
            finding(f.rule, f.at, &f.message, "a module file's path is not UTF-8")?;
        }
        for (rule, f) in &self.test_marks {
            finding(*rule, f.at, &f.message, "a test finding's words are not UTF-8")?;
        }
        if let Some(words) = &self.failed {
            finding(
                crate::work::TASK_FAILED,
                (0, 0),
                words.as_bytes(),
                "a crate's failure is not UTF-8",
            )?;
        }
        for f in &self.left_package {
            finding(
                super::include_outside::INCLUDE_OUTSIDE_PACKAGE,
                f.at,
                &f.message,
                "an included file's path is not UTF-8",
            )?;
        }
        Ok(())
    }
}

/// Hands `resolved`'s payload to its record `made`, moved, never copied (rules 11 and 51): the
/// bytes stay in `Global`, where the crate's resolution made them, until the batch's answer is
/// written. A copy into the task's frame bounded the record by the frame: `core`'s payload,
/// 76,367,791 bytes, against a 64 MiB frame, failed `core` and left every crate above it
/// unchecked (2026-11-16 23:11). A crate's record is answered once a command; a second answer
/// finds the payload gone (a written one is never empty: [`sections::write`] puts its head
/// first) and is refused (rule 3), never answered with an empty record.
pub(crate) fn hand_payload(resolved: &mut Resolved, made: &mut Record) -> Result<(), CliError> {
    if resolved.payload.is_empty() {
        return Err(CliError::Text {
            what: "a crate's `CrateScope` record answered twice this command: its payload went to the first answer (names/scope.rs `hand_payload`)",
        });
    }
    let payload = core::mem::replace(&mut resolved.payload, std::vec::Vec::new());
    made.hand(payload)?;
    // Its expansion records with it, moved: the directory in the payload names them, so they
    // go to the store after it (engine_store.rs `put_all`).
    made.hand_extras(core::mem::replace(&mut resolved.expansions, crate::work::Extras::none()))
}

#[cfg(test)]
mod tests {
    use super::sysroot_given;

    std::thread_local! {
        pub(super) static SOLVES: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    }

    #[test]
    fn bodies_keeps_module_payload_and_only_resolves_again_for_held_items() {
        use blaze_scope::surface::BlockScopes;

        for (src, held) in [
            ("#![no_core]\npub fn outer() { let _ = 1; }\n", false),
            ("#![no_core]\npub fn outer() { struct Local; let _ = Local; }\n", true),
        ] {
            let root = tempfile::Builder::new().tempdir_in(".").expect("checkout");
            std::fs::write(root.path().join("lib.rs"), src).expect("source");
            let clock = blaze_core::wait::Monotonic::new();
            let run = |block_scopes, expected: usize| {
                let job = super::ScopeJob {
                    workers: core::num::NonZeroU32::MIN,
                    at: 0,
                    member: true,
                    input: super::CrateInput {
                        key: super::CrateItemKey(blaze_ids::ContentId::of(
                            "d189-test-crate",
                            b"demo",
                        )),
                        name: "demo",
                        root: "/0/lib.rs",
                        shown_from: "/0/",
                        edition: blaze_surface::Edition::E2021,
                        features: &[],
                        deps: &[],
                        cfg: &[],
                        implicit: blaze_unit_graph::Implicit {
                            std: blaze_unit_graph::StdIs::Rust,
                            prelude: blaze_unit_graph::Prelude::Rust(edition::Edition::Edition2021),
                            proc_macro: false,
                        },
                        script: None,
                    },
                    deps: &[],
                    sysroot: super::Sysroot::default(),
                    packs: crate::job_texts::Packs::Open(&[]),
                    outlined: None,
                    corrected: &[],
                    env: None,
                    procs: None,
                    oracle: super::NamesOracle::Off,
                    clock: &clock,
                    board: None,
                    block_scopes,
                };
                SOLVES.with(|count| count.set(0));
                let answer = super::resolve_with_prepares(root.path(), &job, None);
                SOLVES.with(|count| assert_eq!(count.get(), expected, "{block_scopes:?}: {src}"));
                match answer {
                    super::Resolution::Record { resolved, ok, d189, .. } => {
                        assert!(ok, "{:?}", resolved.failed);
                        (resolved, d189)
                    }
                    super::Resolution::Need(keys) => {
                        panic!("unexpected dependency count {}", keys.len())
                    }
                    super::Resolution::Stale(path) => panic!("unexpected stale source {path}"),
                    super::Resolution::Panicked { words, .. } => panic!("{words}"),
                }
            };
            let (baseline, none) = run(BlockScopes::Modules, 1);
            assert!(none.is_none());
            let (actual, sidecar) = run(BlockScopes::Bodies, if held { 2 } else { 1 });
            assert_eq!(sidecar.expect("D189").held_count, u32::from(held));
            assert_eq!(actual.payload.as_slice(), baseline.payload.as_slice());
            assert_eq!(actual.out, baseline.out);
        }
    }

    /// The real shelf's rows as the cutter writes them (blaze_toolchain::implied
    /// `crate_facts`): `core` (`#![no_core]`) names nothing; `alloc` (`#![no_std]`) core; `std`
    /// (itself `#![no_std]`) alloc and core; bstd (`cfg_attr(not(test), no_std)`, `extern
    /// crate alloc` in its root, `extern crate std;` in `mod rt`: blaze-std rt.rs) core, alloc
    /// and std, and its crate `blaze_ids` (std's prelude: `Vec<u64>`) core and std, edges
    /// written in its row though its manifest lists neither. A toolchain crate is given what
    /// its row names: blaze_ids std, and bstd std too (the Rust Reference, "Extern crate
    /// declarations": the item asks for its crate in whatever module it is written, binding
    /// the name there; `#![no_std]` only keeps `std` out of the extern prelude); a program
    /// crate (`app`) every sysroot crate. Before the cutter read every module file, bstd's row
    /// named no std, its `extern crate std;` bound nothing, and hello world's `blaze run`
    /// refused `std::thread::ThreadId` in `rt` NotFound (2026-11-17). CONTROL: runner 5's
    /// closure walk gave a toolchain crate the target sysroot whatever its row said. Prints
    /// `sysroot given: helper [true, false, true, false], app [true, true, true, true]`.
    #[test]
    fn a_toolchain_crate_is_given_what_its_row_names() {
        // World indexes: 0 core, 1 alloc, 2 std, 3 proc_macro, 4 helper, 5 app.
        let deps: [&[(&str, usize)]; 6] = [
            &[],
            &[("core", 0)],
            &[("alloc", 1), ("core", 0)],
            &[("core", 0), ("std", 2)],
            &[("core", 0), ("std", 2)],
            &[],
        ];
        let all = [Some(0), Some(1), Some(2), Some(3)];
        let given = |at: usize| sysroot_given(at != 5, at, all, deps[at]);
        assert_eq!(given(0), [false, false, false, false], "core");
        assert_eq!(given(1), [true, false, false, false], "alloc");
        assert_eq!(given(2), [true, true, false, false], "std: never itself");
        assert_eq!(given(3), [true, false, true, false], "proc_macro: never itself");
        assert_eq!(given(4), [true, false, true, false], "helper: its row names std");
        assert_eq!(given(5), [true, true, true, true], "a program crate: every sysroot crate");
    }

    #[test]
    fn a_scope_payload_is_handed_not_copied_and_cannot_be_handed_twice() {
        const LEN: usize = 1 << 20;
        let bytes: std::vec::Vec<u8> =
            (0..LEN).map(|i| u8::try_from(i * 31 % 251).expect("remainder below 251")).collect();
        let payload = bytes.clone();
        let at = payload.as_ptr();
        let mut resolved = super::Resolved {
            payload,
            out: blaze_ids::ContentId([7; 32]),
            files: std::vec::Vec::new(),
            absent: std::vec::Vec::new(),
            data: std::vec::Vec::new(),
            findings: std::vec::Vec::new(),
            left_package: std::vec::Vec::new(),
            failed: None,
            failed_calls: std::vec::Vec::new(),
            module_missing: std::vec::Vec::new(),
            test_marks: std::vec::Vec::new(),
            expansions: crate::work::Extras::none(),
            used_dep_prefixes: None,
        };
        let name = blaze_drive::Name::unit_graph();
        let mut made = crate::work::Record::new(name);
        super::hand_payload(&mut resolved, &mut made).expect("the payload handed");
        assert!(
            made.payload_bytes().unwrap() == &bytes[..],
            "the record reads the payload's exact bytes"
        );
        assert_eq!(
            made.payload_bytes().unwrap().as_ptr(),
            at,
            "the record reads the payload where it was made: it was copied"
        );
        let mut again = crate::work::Record::new(name);
        match super::hand_payload(&mut resolved, &mut again) {
            Err(crate::CliError::Text { .. }) => {}
            Err(other) => panic!("a second answer of the crate was refused otherwise: {other}"),
            Ok(()) => panic!("a second answer of the crate was not refused"),
        }
        assert!(again.payload_bytes().unwrap().is_empty(), "a refused answer holds no payload");
    }
}
