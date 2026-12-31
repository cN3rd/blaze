//! The world's texts as a pool worker reads them: one home for body_types.rs's file jobs and
//! names.rs's crate scopes (rule 30). A worker shares no live world: it is handed the packs'
//! views and the corrections the command read (record bytes and a few words each), reads the
//! checkout's files itself, each once a job, and lists each it read or
//! looked for and did not find.

use core::cell::RefCell;

use blaze_fetch::pack::{FileBytes, PackView};
use blaze_scope::crate_env::CrateEnv;
use blaze_scope::resolve::{SourceTexts, Unread};
use elsa::FrozenVec;
use std::path::Path;

use crate::body_types::{LazyTrees, SharedTrees, SyncLazyTrees};
use crate::engine_tasks::Outlined;

/// Search the planner's outlines, sorted by slot name (engine_tasks::Tasks).
/// A physical x/mod.rs may have a literal DATA_FILE and a Rust module slot x.rs.
/// Names and the FileItems loader must agree on which outline supplies its bytes.
pub(crate) fn checkout_outline<'a>(
    outlines: &'a [Outlined],
    real: &str,
    edition: Option<u8>,
) -> Option<&'a Outlined> {
    use blaze_drive::Name;
    let locate = |slot: Name| {
        outlines
            .binary_search_by_key(&slot, |one| one.name)
            .ok()
            .and_then(|i| outlines.get(i))
            .filter(|one| {
                one.path.as_slice() == real.as_bytes() && !crate::data_include::is_data(one.edition)
            })
    };
    let literal = locate(Name::file(real.as_bytes()));
    let matches = |one: &Outlined| edition.map_or(true, |byte| one.edition == byte);
    if literal.map_or(false, matches) {
        return literal;
    }
    let module = crate::sweep::module_slot_stem(real).and_then(|stem| {
        let mut slot = std::vec::Vec::with_capacity(stem.len() + 3);
        slot.extend_from_slice(stem.as_bytes());
        slot.extend_from_slice(b".rs");
        locate(Name::file(slot.as_slice()))
    });
    module.filter(|one| matches(one)).or(literal).or(module)
}

/// Thread-safe subset of [`Packs`] for worker pools (`Open` or `SyncLazy`).
#[derive(Clone, Copy)]
pub(crate) enum SyncPacks<'n> {
    Open(&'n [PackView<'n>]),
    SyncLazy(&'n SyncLazyTrees),
}

impl<'n> From<SyncPacks<'n>> for Packs<'n> {
    fn from(packs: SyncPacks<'n>) -> Packs<'n> {
        match packs {
            SyncPacks::Open(views) => Packs::Open(views),
            SyncPacks::SyncLazy(lazy) => Packs::SyncLazy(lazy),
        }
    }
}

/// The packs of a crate list's trees as a job reads them, tree `k` (1-based; tree 0 is the
/// checkout) by [`Packs::tree`]: every tree opened before the job ([`Packs::Open`]: a check's
/// stages, whose pool jobs share one slice), or each opened on the first read of a text from it
/// ([`Packs::OnFirstRead`]: `blaze run`'s parent; [`Packs::SyncLazy`]: `Bodies` pool workers).
#[derive(Clone, Copy)]
pub(crate) enum Packs<'n> {
    Open(&'n [PackView<'n>]),
    OnFirstRead(&'n LazyTrees<'n>),
    Shared(SharedTrees<'n>),
    SyncLazy(&'n SyncLazyTrees),
}

impl<'n> Packs<'n> {
    /// Tree `k`'s pack; `None` past the list's trees, or (on first read) a tree that could not
    /// be opened, which `TreesSeen::refused` / `SyncLazyTrees::refused` (body_types.rs) names for
    /// the caller to stop on (rule 3).
    pub(crate) fn tree(&self, k: usize) -> Option<PackView<'n>> {
        match self {
            Packs::Open(views) => views.get(k.checked_sub(1)?).copied(),
            Packs::OnFirstRead(lazy) => lazy.tree(k),
            Packs::Shared(shared) => shared.tree(k),
            Packs::SyncLazy(lazy) => lazy.tree(k),
        }
    }

    /// Reads UTF-8 text of `inner` in pack `k`. On [`Packs::SyncLazy`] and [`Packs::Shared`],
    /// serves from the shared per-entry decompressed cache.
    pub(crate) fn read_str(
        &self,
        storage: &'n JobTextStorage<'n>,
        k: usize,
        inner: &str,
    ) -> Option<&'n str> {
        match self {
            Packs::SyncLazy(lazy) => lazy.read_str(k, inner),
            Packs::Shared(shared) => shared.read_str(k, inner),
            Packs::Open(_) | Packs::OnFirstRead(_) => {
                core::str::from_utf8(self.read_slice(storage, k, inner)?).ok()
            }
        }
    }

    /// Reads raw bytes of `inner` in pack `k`. On [`Packs::SyncLazy`] and [`Packs::Shared`],
    /// serves from the shared per-entry decompressed cache.
    pub(crate) fn read_slice(
        &self,
        storage: &'n JobTextStorage<'n>,
        k: usize,
        inner: &str,
    ) -> Option<&'n [u8]> {
        match self {
            Packs::SyncLazy(lazy) => lazy.read_slice(k, inner),
            Packs::Shared(shared) => shared.read_slice(k, inner),
            Packs::Open(_) | Packs::OnFirstRead(_) => {
                match self.tree(k)?.read(inner).ok()??.bytes {
                    FileBytes::Borrowed(bytes) => Some(bytes),
                    FileBytes::Owned(bytes) => Some(storage.bytes.push_get(bytes)),
                }
            }
        }
    }

    /// Reads checkout file `inner` through the shared [`SyncLazyTrees`] cache when active,
    /// returning `(cached_path, entry)` borrowed at `'n` (zero bytes in any stretch `Frame`).
    /// Returns `None` when not backed by [`Packs::SyncLazy`].
    pub(crate) fn read_checkout(
        &self,
        root: &Path,
        inner: &str,
    ) -> Option<(&'n str, &'n crate::body_types::CachedCheckout)> {
        match self {
            Packs::SyncLazy(lazy) => Some(lazy.read_checkout(root, inner)),
            Packs::Open(_) | Packs::OnFirstRead(_) | Packs::Shared(_) => None,
        }
    }

    /// Reads UTF-8 checkout file `inner` through [`Packs::SyncLazy`] when active (zero `frame`
    /// allocation, zero repeat disk read or UTF-8 check).
    pub(crate) fn read_checkout_str(
        &self,
        root: &Path,
        inner: &str,
    ) -> Option<(&'n str, Option<&'n str>)> {
        self.read_checkout(root, inner).map(|(path, entry)| (path, entry.as_str()))
    }

    /// Reads raw bytes of checkout file `inner` through [`Packs::SyncLazy`] when active (zero
    /// `frame` allocation, zero repeat disk read).
    pub(crate) fn read_checkout_bytes(
        &self,
        root: &Path,
        inner: &str,
    ) -> Option<(&'n str, Option<&'n [u8]>)> {
        self.read_checkout(root, inner).map(|(path, entry)| (path, entry.as_bytes()))
    }

    /// Returns the precomputed `FILE_DOMAIN` digest for an already-cached UTF-8 checkout file
    /// `inner` when backed by [`Packs::SyncLazy`].
    pub(crate) fn checkout_digest(&self, inner: &str) -> Option<blaze_ids::ContentId> {
        match self {
            Packs::SyncLazy(lazy) => lazy.checkout_digest(inner),
            Packs::Open(_) | Packs::OnFirstRead(_) | Packs::Shared(_) => None,
        }
    }

    /// Returns the cached path slice for an already-cached checkout file `inner` when backed by
    /// [`Packs::SyncLazy`].
    pub(crate) fn cached_checkout_path(&self, inner: &str) -> Option<&'n str> {
        match self {
            Packs::SyncLazy(lazy) => lazy.cached_checkout_path(inner),
            Packs::Open(_) | Packs::OnFirstRead(_) | Packs::Shared(_) => None,
        }
    }
}

impl<'a: 'n, 'p: 'a, 'n> From<&'a [PackView<'p>]> for Packs<'n> {
    fn from(views: &'a [PackView<'p>]) -> Packs<'n> {
        Packs::Open(views)
    }
}

impl<'n> From<&'n LazyTrees<'n>> for Packs<'n> {
    fn from(lazy: &'n LazyTrees<'n>) -> Packs<'n> {
        Packs::OnFirstRead(lazy)
    }
}

impl<'n> From<SharedTrees<'n>> for Packs<'n> {
    fn from(shared: SharedTrees<'n>) -> Packs<'n> {
        Packs::Shared(shared)
    }
}

impl<'n> From<&'n SyncLazyTrees> for Packs<'n> {
    fn from(lazy: &'n SyncLazyTrees) -> Packs<'n> {
        Packs::SyncLazy(lazy)
    }
}

#[derive(Default)]
pub(crate) struct JobTextStorage<'n> {
    bytes: FrozenVec<Vec<u8>>,
    strings: FrozenVec<String>,
    errors: FrozenVec<Box<dyn core::fmt::Display + Send + Sync>>,
    directories: FrozenVec<Vec<&'n str>>,
    exports: FrozenVec<Vec<blaze_scope::resolve::ProcExport<'n>>>,
}

impl<'n> JobTextStorage<'n> {
    fn unread(
        &'n self,
        path: &str,
        why: impl core::fmt::Display + Send + Sync + 'static,
    ) -> Unread<'n> {
        Unread {
            path: self.strings.push_get(path.to_owned()),
            why: self.errors.push_get(Box::new(why)),
        }
    }
}

pub(crate) struct JobTexts<'n> {
    pub(crate) root: &'n Path,
    pub(crate) storage: &'n JobTextStorage<'n>,
    pub(crate) packs: Packs<'n>,
    pub(crate) outlined: Option<&'n [Outlined]>,
    pub(crate) corrected: &'n [(u32, &'n str, &'n str)],
    /// The environment of the one crate the job is about, by its index among the job's crates
    /// (a names job's world index; a body job's owner, 0: body_types.rs `owner_env`): what
    /// `env!` reads. Any other crate's is `envs`' (a run's crates, run_names.rs `RunEnvs`); with
    /// neither, every `env!` asked through these texts is refused by name.
    pub(crate) env: Option<(usize, &'n CrateEnv<'n>)>,
    /// The environment of every OTHER crate of the job, each made at the first ask of it
    /// ([`EnvsByNeed`]: a run's crates, run_names.rs `RunEnvs`). `None`: only `env`'s crate has
    /// one, and any other crate's `env!` and include are refused by name (body_host.rs).
    pub(crate) envs: Option<&'n dyn EnvsByNeed<'n>>,
    /// Each checkout path asked (tree 0, after `/0/`), in the order first asked, with its text
    /// or `None` when there is no such file.
    pub(crate) read: RefCell<std::vec::Vec<(&'n str, Option<&'n str>)>>,
    /// Each checkout path [`SourceTexts::source`] answered `Unknown` (there, and not read as
    /// module text: not UTF-8, or the file system's error), with its cause, in the order asked.
    /// A read of the file all the same: the job's answer, a failure too, lists it as a read
    /// file (names/scope.rs), so the file's next content asks the job again.
    pub(crate) unread: RefCell<std::vec::Vec<Unread<'n>>>,
    /// Each checkout path read as DATA (`include_str!`, `include_bytes!`; tree 0, after `/0/`),
    /// with the checkout file whose call read it, in the order asked: no module, so never in
    /// `read` (a reader wants its bytes' digest, never its `Surface`: data_include.rs). Each
    /// with what the reader was handed ([`SourceTexts::read_data`]), `None` when it had nothing:
    /// the body digests it in the domain of the cell it reads (engine_bodies.rs `data_read`).
    pub(crate) data: RefCell<std::vec::Vec<(&'n str, &'n str, Option<&'n [u8]>)>>,
    /// Each include told to have left its own package inside the workspace (D111), in the order
    /// told: filed as warning findings at their calls (names/include_outside.rs).
    pub(crate) left: RefCell<std::vec::Vec<crate::names::include_outside::Left<'n>>>,
    /// The command's proc-macro runner (proc_runner.rs), lent read-only, or its maker by need
    /// ([`Procs`]). [`Procs::None`]: no runner, so a proc-macro crate gets no key and a
    /// proc-macro call is refused by name where lowered.
    pub(crate) procs: Procs<'n>,
    /// The names job's one crate, by its world index: the crate whose runner key is asked.
    /// `None` for a body job (a body reads its dependencies' keys from their items records).
    pub(crate) own: Option<usize>,
    /// Each crate whose code this job may expand a proc-macro call in, by its `krate` index:
    /// its index in the NAMES world (the runner's key: one per unit, so a package's lib and
    /// bin are two, macro-env-per-unit) and its edition.
    pub(crate) callers: &'n [(usize, usize, blaze_expand::Edition)],
    /// The crates after the owner in a scope opened by need (run_names.rs `ScopeCrates::ByNeed`):
    /// crate `k > 0` of this job is `rest[k - 1]`, and it is a proc-macro caller too. A body job
    /// lowers a dependency's body here (front2 opaque_auto.rs checks another crate's defining
    /// body). The crate's edition is read from its records, opened at its first call and never
    /// at setup, which keeps piece C (a)'s floor. `None`: every caller is in `callers`.
    pub(crate) by_need:
        Option<(&'n [crate::front_load::Unopened], &'n dyn crate::front_load::OpenByNeed)>,
    /// The words of this job's last proc-macro run that stopped (its `CallError`), held in
    /// the job: [`SourceTexts::proc_macro_unusable`] gives them for the call the solve asks
    /// about just after the run (one job, one thread: the run and the ask are in order).
    pub(crate) run_stopped: core::cell::Cell<Option<&'n str>>,
    /// Cached result of [`SourceTexts::proc_exports`] for `self.own`, populated at most once per
    /// job so repeated held-body solves (`--block-scopes=bodies`) reuse the same slice.
    pub(crate) proc_exports_cache:
        core::cell::OnceCell<Result<Option<&'n [blaze_scope::resolve::ProcExport<'n>]>, &'n str>>,
    /// Live status board and clock, when running inside `engine_check`: reports active
    /// Native proc-macro expansions (`WorkKind::ProcMacro`) while they execute.
    pub(crate) activity:
        Option<(&'n crate::engine_status::Board<'n>, &'n blaze_core::wait::Monotonic)>,
}

/// The environments of a job's crates past its one owner ([`JobTexts::envs`]), each made at
/// the first ask for it by the one construction the check's owner has too (body_types.rs
/// `row_env`, rule 30): Rust's `env!` reads "the environment of the crate being compiled"
/// (for a dependency, ITS package's `CARGO_PKG_*`, its `CARGO_MANIFEST_DIR`, its build
/// script's `cargo:rustc-env`), and its includes are "relative to the current file" of that
/// crate, so a body lowered by need is answered from its own crate, never from the job's owner.
pub(crate) trait EnvsByNeed<'n> {
    /// Crate `krate` of the job's environment; `None` when it could not be made (the reason
    /// kept by the maker for its own report) or there is no such crate: every `env!` and
    /// include of that crate is then refused by name (blaze-expand `HostError`).
    fn env_of(&self, krate: usize) -> Option<&'n CrateEnv<'n>>;
}

/// A job's proc-macro runner ([`JobTexts::procs`]): none, one the command made already (the
/// check's, made on a Names miss: engine_names.rs `runner`), or one made at the job's FIRST
/// proc-macro call ([`ProcsByNeed`]: `blaze run` and `blaze test`, engine_start.rs
/// `RunProcs`), so a command whose bodies call no proc macro never makes one. Whichever, it is
/// the one runner `proc_runner::make` makes (the sandboxed wasm host, rules 9 and 10), and its
/// answers are the records `check` keeps (rule 77).
#[derive(Clone, Copy)]
pub(crate) enum Procs<'n> {
    None,
    Made(&'n crate::proc_runner::ProcRunner<'n>),
    ByNeed(&'n dyn ProcsByNeed),
}

impl<'n> Procs<'n> {
    /// The form of a caller that holds a runner made already, or none.
    pub(crate) const fn of(made: Option<&'n crate::proc_runner::ProcRunner<'n>>) -> Procs<'n> {
        match made {
            Some(made) => Procs::Made(made),
            None => Procs::None,
        }
    }
}

/// The maker of a command's runner at its first ask ([`Procs::ByNeed`]): made once, the same
/// answer on every later ask, success or not ([`MadeOnce`]).
pub(crate) trait ProcsByNeed {
    fn procs(&self) -> &MadeProcs;
}

/// What a maker by need answered: the runner, or why none could be made.
pub(crate) type MadeProcs =
    Result<&'static crate::proc_runner::ProcRunner<'static>, std::sync::Arc<str>>;

/// THE [`ProcsByNeed`]: `make` run at the first ask and never again; every later ask, and the
/// command's end ([`MadeOnce::made`]: the runner's `keep`, or the refusal's one line), reads
/// what it answered.
pub(crate) struct MadeOnce<F> {
    make: F,
    made: core::cell::OnceCell<MadeProcs>,
}

impl<F: Fn() -> MadeProcs> MadeOnce<F> {
    pub(crate) fn new(make: F) -> Self {
        MadeOnce { make, made: core::cell::OnceCell::new() }
    }

    /// What the first ask made; `None` when nothing asked (no proc-macro call was met).
    pub(crate) fn made(&self) -> Option<&MadeProcs> {
        self.made.get()
    }
}

impl<F: Fn() -> MadeProcs> ProcsByNeed for MadeOnce<F> {
    fn procs(&self) -> &MadeProcs {
        self.made.get_or_init(|| (self.make)())
    }
}

/// Why crate `krate` of a job is not a proc-macro caller of it ([`JobTexts::caller`]).
#[derive(Clone, Copy, Debug)]
enum NotCaller {
    /// Neither listed in `callers` nor in a scope opened by need.
    NotGiven { krate: usize },
    /// Past the crates of the scope opened by need.
    PastScope { krate: usize, crates: usize },
    /// Its records did not open: the store's words.
    DidNotOpen { krate: usize, name: &'static str, why: &'static str },
}

impl core::fmt::Display for NotCaller {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NotCaller::NotGiven { krate } => write!(
                f,
                "the calling crate (index {krate} of this job) is not one this job was given as a proc-macro caller"
            ),
            NotCaller::PastScope { krate, crates } => write!(
                f,
                "the calling crate (index {krate} of this job) is past the {crates} crates of its scope"
            ),
            NotCaller::DidNotOpen { krate, name, why } => write!(
                f,
                "the calling crate `{name}` (index {krate} of this job): its records did not open, so its edition is unknown: {why}"
            ),
        }
    }
}

impl<'n> JobTexts<'n> {
    fn keep_text(&self, text: impl Into<String>) -> &'n str {
        self.storage.strings.push_get(text.into())
    }

    /// This job's runner: `Ok(None)` when it has none, the maker's words when a runner by need
    /// could not be made. A runner by need is made here, at the first ask.
    fn runner(&self) -> Result<Option<&'n crate::proc_runner::ProcRunner<'n>>, &'n str> {
        match self.procs {
            Procs::None => Ok(None),
            Procs::Made(made) => Ok(Some(made)),
            Procs::ByNeed(maker) => {
                maker.procs().as_ref().map(|&made| Some(made)).map_err(AsRef::as_ref)
            }
        }
    }

    /// Crate `krate` of this job as a proc-macro caller: its index in the names world and its
    /// edition. It is either in `callers` or a crate of the scope opened by need (`by_need`);
    /// in the second case its records are opened here, once per crate (front_load.rs
    /// `ScopeRecords`: the same borrow for every later ask).
    fn caller(&self, krate: usize) -> Result<(usize, blaze_expand::Edition), NotCaller> {
        if let Some(&(_, world_at, edition)) = self.callers.iter().find(|(at, _, _)| *at == krate) {
            return Ok((world_at, edition));
        }
        let Some((rest, records)) = self.by_need else { return Err(NotCaller::NotGiven { krate }) };
        let Some(one) = krate.checked_sub(1).and_then(|k| rest.get(k)) else {
            return Err(NotCaller::PastScope { krate, crates: rest.len() + 1 });
        };
        match records.open(one) {
            Ok(opened) => Ok((one.world_at, opened.edition)),
            Err(why) => Err(NotCaller::DidNotOpen { krate, name: one.name, why }),
        }
    }

    fn checkout(&self, inner: &str) -> Option<&'n str> {
        core::str::from_utf8(self.checkout_bytes(inner)?).ok()
    }

    /// The checkout file `inner` as [`SourceTexts::source`] answers: its bytes, `Absent` when no
    /// file is there (a path with `.` or `..`, one no `Path` names, not found, a directory),
    /// `Unknown` with the file system's error for any other failure (a permission, a read that
    /// moved, the driver), which [`JobTexts::checkout_bytes`] reads as absent. The bytes and
    /// the error are retained for the job.
    fn checkout_found(&self, inner: &str) -> Result<Option<&'n [u8]>, Unread<'n>> {
        if crate::sweep::split_above(inner).is_none()
            && inner.split('/').any(|part| part == ".." || part == ".")
        {
            return Ok(None);
        }
        let mut bytes = std::vec::Vec::new();
        if let Err(error) = crate::sweep::read_checkout_file(self.root, inner, &mut bytes) {
            return match error {
                crate::work::Unread::Fs(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::IsADirectory
                            | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    Ok(None)
                }
                crate::work::Unread::Fs(error) => Err(self.storage.unread(inner, error)),
                crate::work::Unread::Text(_) | crate::work::Unread::Changed => Ok(None),
            };
        }
        Ok(Some(self.storage.bytes.push_get(bytes)))
    }

    fn checkout_bytes(&self, inner: &str) -> Option<&'n [u8]> {
        if crate::sweep::split_above(inner).is_none()
            && inner.split('/').any(|part| part == ".." || part == ".")
        {
            return None;
        }
        let mut bytes = std::vec::Vec::new();
        crate::sweep::read_checkout_file(self.root, inner, &mut bytes).ok()?;
        Some(self.storage.bytes.push_get(bytes))
    }

    fn snapshot(&self, inner: &str) -> Option<&'n crate::sweep::SourceSnapshot> {
        let outlines = self.outlined?;
        let one = checkout_outline(outlines, inner, None)?;
        let record = one.made.as_ref().ok()?;
        record.outlined_text.get_or_init(|| crate::sweep::outlined_source(one)).as_ref()
    }

    /// A names solve consumes text directly, bypassing StoreLoad's FileItems checks.
    /// Refuse even a failed solve before it can be filed against a different outline.
    pub(crate) fn stale_checkout(&self) -> Option<&'n str> {
        let outlines = self.outlined?;
        let reads = self.read.borrow();
        let unread = self.unread.borrow();
        let data = self.data.borrow();
        // A literal DATA_FILE can coexist with the module slot for the same
        // physical path. Names records the literal cell for a data read.
        for &(path, _, bytes) in data.iter() {
            let file = blaze_drive::Name::file(path.as_bytes());
            let Ok(at) = outlines.binary_search_by_key(&file, |one| one.name) else { continue };
            let one = &outlines[at];
            if !crate::data_include::is_data(one.edition) {
                continue;
            }
            let Ok(record) = &one.made else { continue };
            let digest = bytes.map_or_else(crate::data_include::absent_out, |read| {
                self.snapshot(path)
                    .filter(|pin| core::ptr::eq(read, pin.text.as_bytes()))
                    .map(|pin| pin.digest)
                    .or_else(|| self.cached_digest(path, read))
                    .unwrap_or_else(|| crate::data_include::data_out(read))
            });
            if digest != record.out {
                return Some(path);
            }
        }
        let sources = reads
            .iter()
            .map(|&(path, text)| (path, text.map(str::as_bytes)))
            .chain(unread.iter().map(|entry| (entry.path, None)))
            .chain(data.iter().map(|&(path, _, bytes)| (path, bytes)));
        for (path, bytes) in sources {
            let Some(one) = checkout_outline(outlines, path, None) else { continue };
            let Ok(record) = &one.made else { continue };
            if let Some(Some(pin)) = record.outlined_text.get() {
                if bytes.map_or(false, |read| core::ptr::eq(read, pin.text.as_bytes())) {
                    continue;
                }
            }
            if crate::engine_tasks::surface_of(record).is_none() {
                continue;
            }
            let Some(bytes) = bytes else { return Some(path) };
            let digest = self
                .cached_digest(path, bytes)
                .unwrap_or_else(|| crate::data_include::data_out(bytes));
            if crate::engine_tasks::edition_source(digest, one.edition) != one.source {
                return Some(path);
            }
        }
        None
    }

    fn cached_digest(&self, inner: &str, bytes: &[u8]) -> Option<blaze_ids::ContentId> {
        let digest = self.packs.checkout_digest(inner)?;
        let (_, Some(cached)) = self.packs.read_checkout_bytes(self.root, inner)? else {
            return None;
        };
        core::ptr::eq(bytes, cached).then_some(digest)
    }

    /// Returns the precomputed `FILE_DOMAIN` digest for an already-cached checkout file `inner`,
    /// skipping when `(0, inner)` is overridden by `self.corrected`.
    pub(crate) fn checkout_digest(&self, inner: &str) -> Option<blaze_ids::ContentId> {
        if self.corrected.iter().any(|(t, p, _)| *t == 0 && *p == inner) {
            return None;
        }
        // A body worker may have seeded `read` with its own bytes. Never pair those
        // with a digest obtained from another read of the same pathname.
        let reads = self.read.borrow();
        let &(_, Some(text)) = reads.iter().find(|(path, _)| *path == inner)? else { return None };
        if let Some(source) = self.snapshot(inner) {
            return core::ptr::eq(text, source.text.as_str()).then_some(source.digest);
        }
        self.cached_digest(inner, text.as_bytes())
    }
}

impl<'n> SourceTexts<'n> for JobTexts<'n> {
    fn dir_modules(&self, _krate: usize, root: &str) -> Result<Option<&'n [&'n str]>, Unread<'n>> {
        use crate::source_tree::{Lookup, active_source_tree};
        use blaze_fetch::pack::Mode;

        let unread = |args: core::fmt::Arguments<'_>| self.storage.unread(root, args.to_string());
        let (tree, inner) = root
            .strip_prefix('/')
            .and_then(|path| path.split_once('/'))
            .filter(|(_, path)| blaze_expand::is_root_relative(path))
            .ok_or_else(|| unread(format_args!("invalid crate root")))?;
        let tree =
            tree.parse::<usize>().map_err(|error| unread(format_args!("source tree: {error}")))?;
        let (parent, entry) = inner.rsplit_once('/').unwrap_or(("", inner));
        let prefix = inner.get(..inner.len() - entry.len()).unwrap_or("");
        let mut files = Vec::new();
        // Discovery strips one layout prefix, including for a literal src/ child.
        let mut add = |dir: &str, path: &str| {
            if (!dir.is_empty() || path != entry) && path.ends_with(".rs") {
                let sep = if dir.is_empty() { "" } else { "/" };
                files.push(self.keep_text(format!("src/{dir}{sep}{path}")));
            }
        };
        if tree != 0 {
            // A verified pack may hold many packages. Seek to the root's directory.
            let view = self
                .packs
                .tree(tree)
                .ok_or_else(|| unread(format_args!("source pack {tree} unavailable")))?;
            let row = |at| {
                view.try_entry(at)
                    .map_err(|error| unread(format_args!("pack entry {at}: {error:?}")))
            };
            let mut low = 0;
            let mut high = view.len();
            while low < high {
                let mid = low + (high - low) / 2;
                if row(mid)?.path < prefix {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            for at in low..view.len() {
                let file = row(at)?;
                let Some(path) = file.path.strip_prefix(prefix) else { break };
                match file.mode {
                    Mode::File | Mode::Exec => add("", path),
                    Mode::Link | Mode::Submodule => {}
                }
            }
        } else {
            // Mirror checkout reads: a virtual listing is authoritative, even when
            // empty. The manifest layout's filtered listings omit ordinary modules.
            let source = active_source_tree();
            let mut dirs = vec![parent.to_owned()];
            while let Some(dir) = dirs.pop() {
                let listing = source.as_ref().map_or(Lookup::Miss, |tree| tree.list_dir(&dir));
                let tagged = dir.is_empty()
                    && matches!(&listing, Lookup::Miss)
                    && crate::sweep::cargo_target_tagged(self.root).map_err(|error| {
                        let cause = unread(format_args!("{error}"));
                        drop(error);
                        cause
                    })?;
                let relative = if dir == parent {
                    ""
                } else {
                    dir.strip_prefix(prefix)
                        .ok_or_else(|| unread(format_args!("directory outside crate: {dir}")))?
                };
                let mut visit = |name: &str, directory: bool| {
                    if dir.is_empty() && crate::sweep::not_the_checkouts(name, tagged) {
                        return;
                    }
                    if directory {
                        let sep = if dir.is_empty() { "" } else { "/" };
                        dirs.push(format!("{dir}{sep}{name}"));
                    } else {
                        add(relative, name);
                    }
                };
                let missing = || unread(format_args!("missing source directory `{dir}`"));
                match listing {
                    Lookup::Hit(entries) => {
                        for (name, directory) in entries.ok_or_else(missing)? {
                            visit(&name, directory);
                        }
                    }
                    Lookup::Miss => {
                        let directory = self.root.join(&dir);
                        let entries = std::fs::read_dir(&directory)
                            .map_err(|error| unread(format_args!("{dir}: {error}")))?;
                        for entry in entries {
                            let entry =
                                entry.map_err(|error| unread(format_args!("{dir}: {error}")))?;
                            let name = entry.file_name();
                            let Some(name) = name.to_str() else { continue };
                            let kind = entry
                                .file_type()
                                .map_err(|error| unread(format_args!("{dir}/{name}: {error}")))?;
                            if kind.is_dir() {
                                visit(name, true);
                            } else if kind.is_file() {
                                visit(name, false);
                            }
                        }
                    }
                }
            }
        }
        files.sort_unstable();
        Ok(Some(self.storage.directories.push_get(files)))
    }

    fn read(&self, _krate: usize, path: &str) -> Option<&'n str> {
        let rest = path.strip_prefix('/')?;
        let (tree, inner) = rest.split_once('/')?;
        let tree: usize = tree.parse().ok()?;
        if let Some((_, _, text)) = self
            .corrected
            .iter()
            .find(|(t, p, _)| usize::try_from(*t).unwrap_or(usize::MAX) == tree && *p == inner)
        {
            return Some(text);
        }
        if tree != 0 {
            return self.packs.read_str(self.storage, tree, inner);
        }
        if let Some((_, text)) = self.read.borrow().iter().find(|(p, _)| *p == inner) {
            return *text;
        }
        if let Some(source) = self.snapshot(inner) {
            let text = Some(source.text.as_str());
            self.read.borrow_mut().push((self.keep_text(inner), text));
            return text;
        }
        let (path_held, text) = match self.packs.read_checkout_str(self.root, inner) {
            Some((cached_path, text)) => (cached_path, text),
            None => (self.keep_text(inner), self.checkout(inner)),
        };
        self.read.borrow_mut().push((path_held, text));
        text
    }

    /// [`SourceTexts::read`]'s answer with an unread checkout file kept apart from an absent
    /// one: `Unknown` names the file and the error, and is not listed in `read` (a listed
    /// absence would be kept as a fact of the crate; an unread file is none). A file that is
    /// not UTF-8 is `Unknown` with its UTF-8 error: it is there, and is no module text.
    fn source(&self, krate: usize, path: &str) -> Result<Option<&'n str>, Unread<'n>> {
        let Some(rest) = path.strip_prefix('/') else { return Ok(None) };
        let Some((tree, inner)) = rest.split_once('/') else { return Ok(None) };
        let Ok(tree) = tree.parse::<usize>() else { return Ok(None) };
        if tree != 0
            || self
                .corrected
                .iter()
                .any(|(t, p, _)| usize::try_from(*t).unwrap_or(usize::MAX) == tree && *p == inner)
        {
            // A pack's file or a corrected text: tables, read in memory.
            return Ok(self.read(krate, path));
        }
        if let Some((_, text)) = self.read.borrow().iter().find(|(p, _)| *p == inner) {
            return Ok(*text);
        }
        if let Some(unread) = self.unread.borrow().iter().find(|entry| entry.path == inner) {
            return Err(*unread);
        }
        let unknown = |unread: Unread<'n>| {
            {
                self.unread.borrow_mut().push(unread);
            }
            Err(unread)
        };
        if let Some(source) = self.snapshot(inner) {
            let text = source.text.as_str();
            self.read.borrow_mut().push((self.keep_text(inner), Some(text)));
            return Ok(Some(text));
        }
        if let Some((cached_path, entry)) = self.packs.read_checkout(self.root, inner) {
            return match entry.as_source(cached_path) {
                Ok(Some(text)) => {
                    self.read.borrow_mut().push((cached_path, Some(text)));
                    Ok(Some(text))
                }
                Ok(None) => {
                    self.read.borrow_mut().push((cached_path, None));
                    Ok(None)
                }
                Err(unread) => unknown(unread),
            };
        }
        let text = match self.checkout_found(inner) {
            Ok(Some(bytes)) => match core::str::from_utf8(bytes) {
                Ok(text) => Some(text),
                Err(error) => {
                    return unknown(self.storage.unread(inner, error));
                }
            },
            Ok(None) => None,
            Err(unread) => return unknown(unread),
        };
        self.read.borrow_mut().push((self.keep_text(inner), text));
        Ok(text)
    }

    /// A file read as data: its bytes (any bytes: `include_bytes!` of a binary file), from the
    /// pack or the checkout as [`SourceTexts::read`] reads a text. A checkout file is listed in
    /// `data` with the calling file `from`, found or not (a missing one is read absent, so
    /// creating it asks the reader again). `from` is in the same tree: blaze-scope's
    /// `include_place` keeps a member's include inside the workspace (the checkout, D111) and a
    /// dependency's inside its package.
    fn read_data(&self, _krate: usize, from: &str, path: &str) -> Option<&'n [u8]> {
        let rest = path.strip_prefix('/')?;
        let (tree, inner) = rest.split_once('/')?;
        let tree: usize = tree.parse().ok()?;
        if tree != 0 {
            return self.packs.read_slice(self.storage, tree, inner);
        }
        let (path_held, bytes) = if let Some(source) = self.snapshot(inner) {
            (self.keep_text(inner), Some(source.text.as_bytes()))
        } else {
            match self.packs.read_checkout_bytes(self.root, inner) {
                Some((cached_path, bytes)) => (cached_path, bytes),
                None => (self.keep_text(inner), self.checkout_bytes(inner)),
            }
        };
        let from = from.strip_prefix("/0/").unwrap_or(from);
        let from_held =
            self.packs.cached_checkout_path(from).unwrap_or_else(|| self.keep_text(from));
        // What the reader was handed, the one read (rule 77: never read twice), so a body's row
        // holds the digest of what it read whichever cell defines the file.
        self.data.borrow_mut().push((path_held, from_held, bytes));
        bytes
    }

    /// A read of a call (an include, a member's proc macro) that left its package inside the
    /// workspace (D111): kept, to be filed as a warning finding at its call by the crate's names
    /// record.
    fn left_package(&self, _krate: usize, left: blaze_scope::include_place::LeftPackage<'_>) {
        let from = self.keep_text(left.from);
        let path = self.keep_text(left.path);
        // The macro as written at the call (`macros::sol`), no longer a builtin's static name.
        let call = self.keep_text(left.call);
        self.left.borrow_mut().push((from, left.at, left.shape, call, path));
    }

    /// The owner's environment (`env`), else crate `krate`'s made by need (`envs`).
    fn crate_env(&self, krate: usize) -> Option<&CrateEnv<'n>> {
        match self.env {
            Some((at, env)) if at == krate => Some(env),
            Some(_) | None => self.envs?.env_of(krate),
        }
    }

    /// The runner key of the names job's crate when it is a proc-macro crate: its module
    /// identity's key (proc_runner.rs). It does not depend on whether the store has the
    /// module, so a missing module is refused at each call and named by the `MacroModule` task,
    /// never `NoDefinition` (pm-call-expand).
    fn proc_macro_key(&self, krate: usize) -> Option<blaze_ids::id::CrateItemKey> {
        if self.own != Some(krate) {
            return None;
        }
        // A maker's refusal gives no key here; each call of the crate is then refused with the
        // maker's words ([`Self::run_proc_macro`], [`Self::proc_macro_unusable`]).
        self.runner().ok().flatten()?.key_of(krate)
    }

    /// The macros the built module of the names job's proc-macro crate declares to the host
    /// (`proc_runner.rs` `exports_of`): used in place of source `#[proc_macro*]` attributes so
    /// macro-generated proc-macro exports (e.g. `askama_derive::make_derive_template!`,
    /// `synstructure::decl_derive!`) resolve even when the proc-macro crate's dependencies are
    /// stripped on the target side.
    ///
    /// Rule 3 (`no-fallback`): if `krate` is a registered proc-macro crate whose module is
    /// missing or unreadable (or the runner itself could not be made), returns `Err(words)` so
    /// `blaze-scope` stops with `NamesError::ProcExports` instead of silently falling back to
    /// parsing source text and caching an incomplete `CrateScope`.
    fn proc_exports(
        &self,
        krate: usize,
    ) -> Result<Option<&'n [blaze_scope::resolve::ProcExport<'n>]>, &'n str> {
        if self.own != Some(krate) {
            return Ok(None);
        }
        *self.proc_exports_cache.get_or_init(|| {
            let Some(procs) = self.runner()? else {
                return Ok(None);
            };
            match procs.exports_of(krate) {
                Ok(Some(exports)) => Ok(Some(self.proc_exports_in(exports))),
                Ok(None) => Ok(None),
                Err(error) => Err(self.keep_text(error.to_string())),
            }
        })
    }

    /// A proc-macro call written in the crate `krate`: through the runner's one path
    /// (`ProcMacros::run`), shown the crate's own package at its edition. No runner, or a crate
    /// this job was not given as a caller, is refused with the expander's typed `HostError`.
    fn run_proc_macro(
        &self,
        krate: usize,
        def: &blaze_expand::MacroDefinition,
        call: blaze_expand::ProcCall<'_>,
    ) -> Result<blaze_expand::Produced, blaze_expand::HostError> {
        let refused = blaze_expand::HostError {
            ask: blaze_expand::HostAsk::ProcMacro,
            why: blaze_expand::HostWhy::Refused,
        };
        // Each run starts with no stopped run kept: what `proc_macro_unusable` names is this one's.
        self.run_stopped.set(None);
        let procs = match self.runner() {
            Ok(Some(procs)) => procs,
            Ok(None) => return Err(refused),
            // The runner could not be made: its words kept for the ask after this run, and the
            // call failed by its runner (`Failed`), never `Refused` as by a job given none.
            Err(words) => {
                self.run_stopped.set(Some(words));
                return Err(blaze_expand::HostError {
                    ask: blaze_expand::HostAsk::ProcMacro,
                    why: blaze_expand::HostWhy::Failed,
                });
            }
        };
        let Ok((world_at, edition)) = self.caller(krate) else { return Err(refused) };
        let _active = self.activity.map(|(board, clock)| {
            let name = procs.crate_name(def).or_else(|| def.proc_name()).unwrap_or("proc-macro");
            board.show_activity(
                blaze_cli_core::status::WorkKind::ProcMacro,
                crate::engine_status::Label::of(name),
                board.now_monotonic(clock),
            )
        });
        procs.run(self.packs, world_at, edition, def, call).map_err(|stopped| {
            if let Some(error) = &stopped.call {
                self.run_stopped.set(Some(self.keep_text(error.to_string())));
            }
            stopped.host
        })
    }

    /// Why a refused run of `def` was refused, by the same steps [`Self::run_proc_macro`]
    /// takes: no runner in this job, a crate this job was not given as a caller, the runner's
    /// reason (proc_runner.rs `unusable`: the macro's crate and its module), or, the module able
    /// to run it, the words of the run that stopped (a sandbox limit naming the path as the
    /// macro named it, a variable, a failure: blaze-proc-macro `CallError`). Kept in the job's
    /// frame: the names record's failed-call row holds these words.
    fn proc_macro_unusable(
        &self,
        krate: usize,
        def: &blaze_expand::MacroDefinition,
    ) -> Option<blaze_scope::resolve::ProcUnusable<'n>> {
        use blaze_scope::resolve::ProcUnusable;
        let words = match self.runner() {
            Ok(None) => {
                return Some(ProcUnusable::Module(
                    "this names job has no proc-macro runner (the command made none: proc_runner.rs `make`)",
                ));
            }
            // Held in the frame by the maker already.
            Err(words) => return Some(ProcUnusable::Module(words)),
            Ok(Some(procs)) => match self.caller(krate) {
                Err(not) => return Some(ProcUnusable::Module(self.keep_text(not.to_string()))),
                Ok((world_at, _)) => match procs.unusable(self.packs, world_at, def) {
                    Some(words) => words,
                    None => return self.run_stopped.take().map(ProcUnusable::Run),
                },
            },
        };
        Some(ProcUnusable::Module(self.keep_text(words)))
    }
}

impl<'n> JobTexts<'n> {
    fn proc_exports_in(
        &self,
        exports: &'n [blaze_proc_macro::module::Exported],
    ) -> &'n [blaze_scope::resolve::ProcExport<'n>] {
        if exports.is_empty() {
            return &[];
        }
        self.storage.exports.push_get(
            exports
                .iter()
                .map(|export| {
                    let helpers = match export.helpers.as_slice() {
                        [] => "",
                        [one] => one.as_str(),
                        many => self.keep_text(many.join(",")),
                    };
                    blaze_scope::resolve::ProcExport {
                        kind: export.kind,
                        name: export.name.as_str(),
                        helpers,
                    }
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::{JobTexts, MadeOnce, Packs, Path, Procs, RefCell, SourceTexts};

    /// A maker's planted refusal: what the job's refusals must name.
    const WORDS: &str = "the proc-macro runner: planted refusal (job_texts.rs tests)";

    #[test]
    fn module_inventory_preserves_nested_src_and_omits_only_the_root_file() {
        let temp = tempfile::Builder::new().tempdir_in(".").unwrap();
        let root = temp.path();
        for dir in ["pkg", "pkg/src", "other"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for path in
            ["pkg/lib.rs", "pkg/helper.rs", "pkg/src/lib.rs", "pkg/data.txt", "other/lib.rs"]
        {
            std::fs::write(root.join(path), b"").unwrap();
        }
        let text_storage = super::JobTextStorage::default();
        let job = texts(&text_storage, root, Procs::None);
        let files = job.dir_modules(0, "/0/pkg/lib.rs").unwrap();
        assert_eq!(files, Some(&["src/helper.rs", "src/src/lib.rs"][..]));
    }

    /// A names job of the crate 0 (so its runner key is asked) with no files and `procs`.
    fn texts<'n>(
        storage: &'n super::JobTextStorage<'n>,
        root: &'n Path,
        procs: Procs<'n>,
    ) -> JobTexts<'n> {
        JobTexts {
            root,
            storage,
            packs: Packs::Open(&[]),
            outlined: None,
            corrected: &[],
            env: None,
            envs: None,
            read: RefCell::new(std::vec::Vec::new()),
            unread: RefCell::new(Vec::new()),
            data: RefCell::new(std::vec::Vec::new()),
            left: RefCell::new(std::vec::Vec::new()),
            procs,
            own: Some(0),
            callers: &[],
            by_need: None,
            run_stopped: core::cell::Cell::new(None),
            proc_exports_cache: core::cell::OnceCell::new(),
            activity: None,
        }
    }

    /// C9 (wave-1119; `blaze run` and `blaze test` had no runner, so every proc-macro call a
    /// run's body met was refused): a runner by need is made at the FIRST ask and never at setup
    /// or for a crate that asks nothing; it is made once, every later ask reading that answer; a
    /// maker's refusal is named by its words (rule 19), never a bare refusal. Control: a job given
    /// no runner (`Procs::None`, what engine_start.rs passed before) has none and asks no maker.
    #[test]
    fn a_runner_by_need_is_made_at_the_first_ask_once_and_its_refusal_is_named() {
        let temp = tempfile::Builder::new().tempdir_in(".").expect("temporary checkout");
        let root = temp.path();
        let asked = Cell::new(0u32);
        let maker = MadeOnce::new(|| {
            asked.set(asked.get() + 1);
            Err(WORDS.into())
        });
        let text_storage = super::JobTextStorage::default();
        let job = texts(&text_storage, root, Procs::ByNeed(&maker));
        assert_eq!(asked.get(), 0, "nothing is made at setup");
        assert!(job.proc_macro_key(1).is_none(), "crate 1 is not the job's own: no key asked");
        assert_eq!(asked.get(), 0, "a crate whose key is not asked makes no runner");
        assert!(job.proc_macro_key(0).is_none(), "the maker refused: no key");
        assert_eq!(asked.get(), 1, "the first ask makes the runner");
        assert_eq!(
            job.runner().err(),
            Some(WORDS),
            "the maker's words are the job's refusal (rule 19)"
        );
        assert_eq!(asked.get(), 1, "made once: a later ask reads what the first made");
        assert_eq!(
            maker.made().and_then(|made| made.as_ref().err().map(AsRef::as_ref)),
            Some(WORDS),
            "the command's end reads the same answer"
        );

        let text_storage = super::JobTextStorage::default();
        let none = texts(&text_storage, root, Procs::None);
        assert!(matches!(none.runner(), Ok(None)), "control: a job given no runner has none");
        assert!(none.proc_macro_key(0).is_none(), "control: no runner, no key");
        assert_eq!(none.proc_exports(0), Ok(None), "control: no runner, no exports");
        assert_eq!(asked.get(), 1, "control: a job given no runner asks no maker");
    }

    #[cfg(feature = "sandbox")]
    fn fake_module(
        name: &str,
        macros: std::vec::Vec<blaze_proc_macro::module::Exported>,
    ) -> blaze_proc_macro::module::ModuleRecord {
        blaze_proc_macro::module::ModuleRecord {
            key: std::string::String::from("deadbeef"),
            name: std::string::String::from(name),
            version: std::string::String::from("0.1.0"),
            wasm_sha256: std::string::String::from("00"),
            macros,
            decls: std::string::String::from("_DECLS"),
            dir: std::path::PathBuf::new(),
            compiled: std::path::PathBuf::new(),
        }
    }

    /// Positive + negative unit test for `JobTexts::proc_exports`:
    /// - Loaded module with derive (0, 1, and multiple helpers), attr, and fn-like macros maps
    ///   cleanly into `ProcExport` slices retained with the job's text.
    /// - Loaded module with 0 exports returns `Ok(Some(&[]))`, distinct from unregistered (`Ok(None)`).
    /// - Registered proc-macro whose module is missing returns `Err(words)` (never silently
    ///   collapsed to `Ok(None)`, rule 3).
    /// - Non-`own` crate index, unregistered crate index, and `Procs::None` return `Ok(None)`.
    #[cfg(feature = "sandbox")]
    #[test]
    fn proc_exports_maps_loaded_module_exports_and_refuses_missing_module() {
        use blaze_expand::ProcKind;
        use blaze_ids::id::{ContentId, CrateItemKey};
        use blaze_proc_macro::module::{Exported, ModuleError};
        use blaze_scope::resolve::ProcExport;

        let temp = tempfile::Builder::new().tempdir_in(".").expect("temporary checkout");
        let root = temp.path();

        let key_loaded = CrateItemKey(ContentId([1; 32]));
        let key_empty = CrateItemKey(ContentId([2; 32]));
        let key_missing = CrateItemKey(ContentId([3; 32]));
        let env = crate::proc_runner::TestProcEnv::new();
        let runner = env.runner(std::vec![
            (
                0,
                key_loaded,
                "askama_macros",
                Ok(fake_module(
                    "askama_macros",
                    std::vec![
                        Exported {
                            index: 0,
                            kind: ProcKind::Derive,
                            name: "Template".into(),
                            helpers: std::vec!["template".into()]
                        },
                        Exported {
                            index: 1,
                            kind: ProcKind::Derive,
                            name: "Multi".into(),
                            helpers: std::vec!["alpha".into(), "beta".into()]
                        },
                        Exported {
                            index: 2,
                            kind: ProcKind::Derive,
                            name: "Bare".into(),
                            helpers: std::vec::Vec::new()
                        },
                        Exported {
                            index: 3,
                            kind: ProcKind::Attr,
                            name: "route".into(),
                            helpers: std::vec::Vec::new()
                        },
                        Exported {
                            index: 4,
                            kind: ProcKind::FnLike,
                            name: "sql".into(),
                            helpers: std::vec::Vec::new()
                        },
                    ],
                )),
            ),
            (1, key_empty, "empty_macros", Ok(fake_module("empty_macros", std::vec::Vec::new()))),
            (
                2,
                key_missing,
                "missing_macros",
                Err(ModuleError::Missing {
                    name: "missing_macros".into(),
                    version: "0.1.0".into(),
                    key: "missing".into()
                }),
            ),
        ]);

        let text_storage = super::JobTextStorage::default();
        let loaded_job = texts(&text_storage, root, Procs::Made(&runner));
        let exports = loaded_job
            .proc_exports(0)
            .expect("loaded proc-macro crate must not error")
            .expect("loaded proc-macro crate must return Some(exports)");
        let second = loaded_job
            .proc_exports(0)
            .expect("cached proc-macro exports must not error")
            .expect("cached proc-macro exports must return Some(exports)");
        assert!(
            core::ptr::eq(exports.as_ptr(), second.as_ptr()),
            "repeated proc_exports calls must reuse the cached slice"
        );
        assert_eq!(
            exports,
            &[
                ProcExport { kind: ProcKind::Derive, name: "Template", helpers: "template" },
                ProcExport { kind: ProcKind::Derive, name: "Multi", helpers: "alpha,beta" },
                ProcExport { kind: ProcKind::Derive, name: "Bare", helpers: "" },
                ProcExport { kind: ProcKind::Attr, name: "route", helpers: "" },
                ProcExport { kind: ProcKind::FnLike, name: "sql", helpers: "" },
            ]
        );
        assert_eq!(
            loaded_job.proc_exports(1),
            Ok(None),
            "non-own crate index must return Ok(None)"
        );

        let text_storage = super::JobTextStorage::default();
        let mut empty_job = texts(&text_storage, root, Procs::Made(&runner));
        empty_job.own = Some(1);
        assert_eq!(
            empty_job.proc_exports(1),
            Ok(Some(&[][..])),
            "loaded module with 0 exports must return Ok(Some(&[]))"
        );

        let text_storage = super::JobTextStorage::default();
        let mut missing_job = texts(&text_storage, root, Procs::Made(&runner));
        missing_job.own = Some(2);
        let err = missing_job
            .proc_exports(2)
            .expect_err("missing registered module must return Err, never Ok(None)");
        let err2 =
            missing_job.proc_exports(2).expect_err("cached missing module error must stay Err");
        assert!(
            core::ptr::eq(err.as_ptr(), err2.as_ptr()),
            "repeated proc_exports error calls must reuse the cached message"
        );
        assert!(err.contains("missing_macros"), "error must name the missing macro crate: {err}");

        let text_storage = super::JobTextStorage::default();
        let mut unregistered_job = texts(&text_storage, root, Procs::Made(&runner));
        unregistered_job.own = Some(9);
        assert_eq!(
            unregistered_job.proc_exports(9),
            Ok(None),
            "unregistered crate index must return Ok(None)"
        );

        let text_storage = super::JobTextStorage::default();
        let none_job = texts(&text_storage, root, Procs::None);
        assert_eq!(none_job.proc_exports(0), Ok(None), "Procs::None must return Ok(None)");
    }

    /// End-to-end `blaze-scope` regression test (Wave 15, `askama_macros` / `cloudinit`):
    /// - Positive: a registry proc-macro crate whose `#[proc_macro_derive(Template, attributes(template))]`
    ///   is generated by a helper macro (with no literal `#[proc_macro_derive]` in `lib.rs` and
    ///   stripped dependencies) resolves `Template` (and helper `template`) via `JobTexts::proc_exports`
    ///   and allows downstream `pub use askama_macros::Template;` to resolve with zero errors.
    /// - Rule 3 refusal: when the registered proc-macro crate's module is missing, `resolve_crate`
    ///   refuses with `NamesError::ProcExports` naming the missing module instead of silently
    ///   falling back to `ProcDecls::Text` and caching an incomplete `CrateScope`.
    /// - Control (`Procs::None`, no runner): text parsing (`ProcDecls::Text`) still resolves literal
    ///   `#[proc_macro]` items while macro-generated `Template` cannot be discovered from text.
    #[cfg(feature = "sandbox")]
    #[test]
    fn macro_generated_proc_macro_resolves_through_job_texts_proc_exports() {
        use blaze_expand::ProcKind;
        use blaze_ids::id::{ContentId, CrateItemKey};
        use blaze_proc_macro::module::{Exported, ModuleError};
        use blaze_scope::crate_scope::{CrateScopeError, resolve_crate};
        use blaze_scope::graph::Sysroot;
        use blaze_scope::prepares::Prepares;
        use blaze_scope::resolve::{CrateInput, NamesError, ScopeStorage};
        use blaze_scope::task::{MacroBody, Serial};
        use blaze_surface::Edition;
        use blaze_unit_graph::{Implicit, Prelude, StdIs};

        const ASKAMA_MACROS_SRC: &str = "#![no_core]
askama_derive::make_derive_template! {
    #[proc_macro_derive(Template, attributes(template))]
    pub fn derive_template(input: proc_macro::TokenStream) -> proc_macro::TokenStream { input }
}
#[proc_macro]
pub fn only_in_text(input: proc_macro::TokenStream) -> proc_macro::TokenStream { input }
";
        const ASKAMA_SRC: &str = "#![no_core]
pub use askama_macros::Template;
";

        let temp = tempfile::Builder::new().tempdir_in(".").expect("temporary checkout");
        let root = temp.path();

        let pm_key = CrateItemKey(ContentId([0x41; 32]));
        let consumer_key = CrateItemKey(ContentId([0x43; 32]));
        let runner_key = CrateItemKey(ContentId([0x42; 32]));
        let env = crate::proc_runner::TestProcEnv::new();
        let runner_loaded = env.runner(std::vec![(
            0,
            runner_key,
            "askama_macros",
            Ok(fake_module(
                "askama_macros",
                std::vec![Exported {
                    index: 0,
                    kind: ProcKind::Derive,
                    name: "Template".into(),
                    helpers: std::vec!["template".into()],
                }],
            )),
        )]);
        let runner_missing = env.runner(std::vec![(
            0,
            runner_key,
            "askama_macros",
            Err(ModuleError::Missing {
                name: "askama_macros".into(),
                version: "0.15.6".into(),
                key: "missing".into()
            }),
        )]);

        let pm_input = CrateInput {
            key: pm_key,
            name: "askama_macros",
            root: "/1/src/lib.rs",
            shown_from: "/1/",
            edition: Edition::E2021,
            features: &[],
            cfg: &[],
            script: None,
            deps: &[],
            implicit: Implicit {
                std: StdIs::Rust,
                prelude: Prelude::Rust(edition::Edition::Edition2021),
                proc_macro: true,
            },
        };
        let consumer_input = CrateInput {
            key: consumer_key,
            name: "askama",
            root: "/2/src/lib.rs",
            shown_from: "/2/",
            edition: Edition::E2021,
            features: &[],
            cfg: &[],
            script: None,
            deps: &[("askama_macros", 0)],
            implicit: Implicit {
                std: StdIs::Rust,
                prelude: Prelude::Rust(edition::Edition::Edition2021),
                proc_macro: false,
            },
        };
        let corrected: [(u32, &str, &str); 2] =
            [(1, "src/lib.rs", ASKAMA_MACROS_SRC), (2, "src/lib.rs", ASKAMA_SRC)];
        let sysroot = Sysroot { core: None, alloc: None, std: None, proc_macro: None };

        // 1. Positive case: loaded module provides `Template` (with helper `template`) via `ProcDecls::Module`.
        {
            let prepares_pm = &Prepares::new();
            let text_storage = super::JobTextStorage::default();
            let scope_pm = ScopeStorage::default();
            let mut loaded_texts = texts(&text_storage, root, Procs::Made(&runner_loaded));
            loaded_texts.corrected = &corrected;
            let done_ok = resolve_crate(
                &pm_input,
                &[],
                sysroot,
                &loaded_texts,
                0,
                &Serial,
                prepares_pm,
                &scope_pm,
            )
            .expect("resolve loaded");
            let template_macro =
                done_ok.names.tables.macros.values().find(|src| src.name == "Template").expect(
                    "macro-generated `Template` derive must be declared from module exports",
                );
            assert!(
                matches!(
                    template_macro.body,
                    MacroBody::Proc { kind: ProcKind::Derive, helpers: "template" }
                ),
                "expected derive helper `template`, got {:?}",
                template_macro.body
            );
            assert!(
                !done_ok.names.tables.macros.values().any(|src| src.name == "only_in_text"),
                "when module exports are loaded, only module exports are declared (not unlisted text attrs)"
            );

            // Downstream `pub use askama_macros::Template;` resolves with zero errors against `done_ok.record`.
            let prepares_c = &Prepares::new();
            let text_storage = super::JobTextStorage::default();
            let scope_c = ScopeStorage::default();
            let mut consumer_texts = texts(&text_storage, root, Procs::None);
            consumer_texts.corrected = &corrected;
            consumer_texts.own = Some(1);
            let dep_ok = blaze_scope::resolve::aligned(&done_ok.record, &scope_c);
            let consumer_ok = resolve_crate(
                &consumer_input,
                &[dep_ok],
                sysroot,
                &consumer_texts,
                1,
                &Serial,
                prepares_c,
                &scope_c,
            )
            .expect("resolve consumer against loaded proc-macro");
            let consumer_root =
                consumer_ok.names.done.get(&consumer_ok.names.root).expect("consumer root");
            assert!(
                consumer_root.scope.errors.is_empty(),
                "pub use askama_macros::Template must resolve with zero errors, got {:?}",
                consumer_root.scope.errors
            );
        }

        // 2. Rule 3 refusal: a registered proc-macro crate whose module is missing MUST refuse
        //    with `NamesError::ProcExports`, never silently fall back to `ProcDecls::Text`.
        {
            let prepares_pm = &Prepares::new();
            let text_storage = super::JobTextStorage::default();
            let scope_pm = ScopeStorage::default();
            let mut missing_texts = texts(&text_storage, root, Procs::Made(&runner_missing));
            missing_texts.corrected = &corrected;
            let err = resolve_crate(
                &pm_input,
                &[],
                sysroot,
                &missing_texts,
                0,
                &Serial,
                prepares_pm,
                &scope_pm,
            )
            .expect_err(
                "missing registered module must fail CrateScope rather than falling back to text",
            );
            match err {
                CrateScopeError::Names(NamesError::ProcExports { krate, why }) => {
                    assert_eq!(krate, "askama_macros");
                    assert!(why.contains("askama_macros"), "refusal must name the crate: {why}");
                }
                other => panic!("expected NamesError::ProcExports, got {other:?}"),
            }
        }

        // 3. Control (`Procs::None`, no runner): text parsing resolves literal `#[proc_macro]`
        //    items while macro-generated `Template` is absent without module exports.
        {
            let prepares_pm = &Prepares::new();
            let text_storage = super::JobTextStorage::default();
            let scope_pm = ScopeStorage::default();
            let mut no_runner_texts = texts(&text_storage, root, Procs::None);
            no_runner_texts.corrected = &corrected;
            let done_text = resolve_crate(
                &pm_input,
                &[],
                sysroot,
                &no_runner_texts,
                0,
                &Serial,
                prepares_pm,
                &scope_pm,
            )
            .expect("resolve without runner");
            assert!(
                !done_text.names.tables.macros.values().any(|src| src.name == "Template"),
                "control: without module exports, macro-generated `Template` cannot be parsed from text"
            );
            let lit_macro = done_text
                .names
                .tables
                .macros
                .values()
                .find(|src| src.name == "only_in_text")
                .expect("control: without a runner, literal `#[proc_macro]` is parsed from text");
            assert!(matches!(
                lit_macro.body,
                MacroBody::Proc { kind: ProcKind::FnLike, helpers: "" }
            ));
        }
    }
}
