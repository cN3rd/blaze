//! One world for run and check.
//! Tonight it holds the names library's inputs: a project's unit graph made into one
//! [`CrateInput`] per crate, for `blaze_scope::resolve::resolve_crates`.
//!
//! - **Which crates.** blaze-scope's units list, the one home of the crate list (AGENTS.md rule
//!   30; the `list` module's documentation): the target-side units the members reach, each proc
//!   macro, a MEMBER's proc macro's dependency closure again on the macro side (`wasm32-wasip1`,
//!   rule 10, [`Side::Macro`]) or its typed refusal ([`World::refused`]), and the toolchain's
//!   crates they need. Build scripts are not crates of the names set. A kept unit's dependency
//!   on a unit not kept is the list's typed error ([`WorldError::Units`]), never an index made up.
//! - **One crate per configuration.** Units with equal inputs (a library built for the host
//!   and for the target, the Mac's host being its target) are one crate: a crate's key is the
//!   digest of its package's identity, kind, edition, root, features, cfg and its dependencies'
//!   keys, computed before any file is read (rule 65).
//! - **Each crate's input.** Its root file, found by the names library's own walker from there;
//!   its extern prelude from the unit's dependency edges (renames as written) plus the implicit
//!   toolchain crates (blaze-unit-graph's `implicit`, through [`Sysroot`]); `proc_macro` as an
//!   edge of a proc-macro crate; its cfg the unit's atoms. A build script's outputs are NOT in
//!   the world (decision D115 (B)): the crate's task reads its unit's `Script` record and joins
//!   it then ([`joined`]: its `cargo::rustc-cfg` atoms, `CrateInput::script`).
//! - **Where files are.** Every crate's paths are `/<tree>/<path in the tree>`: tree 0 the
//!   checkout (workspace members and path dependencies, one tree so a `#[path]` between them
//!   resolves as on disk), then one tree per toolchain pack, then one per fetched package's
//!   record. No path of this machine is in an input (rule 25).
//! - **Order.** The toolchain's crates first, in its manifest's order; then the graph's, sorted
//!   by key: the same graph gives byte-equal inputs ([`World::write`]) whatever order its units
//!   are listed in.
//!
//! The function is sans-IO: the trees are values passed in ([`Packages`] for the fetch store,
//! [`Toolchain::open`] over a `Shelf`, a [`Tree`] for the checkout).

#![no_std]
#![forbid(unsafe_code)]
extern crate alloc;

#[cfg(any(test, feature = "std"))]
extern crate std;

pub mod check_scope;
#[cfg(feature = "std")]
mod checkout;
pub mod crate_list;
#[cfg(any(test, feature = "std"))]
pub mod fixture;
pub mod lib_features_record;
mod list;
pub mod panic;
#[cfg(feature = "procs")]
pub mod procs;
mod script;
pub mod script_setting;
#[cfg(test)]
mod script_setting_tests;
#[cfg(feature = "std")]
mod stored_files;
#[cfg(test)]
mod tests;
mod toolchain;

use alloc::{boxed::Box, string::String, vec::Vec};
use core::fmt;
use elsa::sync::FrozenVec;

use blaze_fetch::PackView;
use blaze_fetch::pack::FileBytes;
use blaze_ids::id::{ContentId, CrateItemKey};
use blaze_manifest::lock::{Lock, LockId};
use blaze_scope::crate_env::{CrateEnv, MemberDirError, RepoDirError};
use blaze_scope::graph::Sysroot;
use blaze_scope::resolve::Unread;
use blaze_scope::resolve::{
    CrateInput, Names, NamesError, ScopeStorage, SourceTexts, resolve_crates,
};
use blaze_scope::task::Par;
use blaze_scope::units::{RefusedCrate, UnitsError};
use blaze_unit_graph::sources::Records;
use blaze_unit_graph::{SourceError, StoreSources, UnitId};

#[cfg(feature = "std")]
pub use checkout::Checkout;
pub use list::{
    Listed, ScriptWorld, Side, crate_list, needs, open_list, open_list_light, script_world, world,
    world_from_list,
};
pub use script::{ScriptRecords, ScriptRecordsError, joined, script_subject};
#[cfg(feature = "std")]
pub use stored_files::StoredFiles;
pub use toolchain::{Needs, Toolchain, ToolchainCrate};

type CfgAtom<'w> = (&'w str, Option<&'w str>);
type Dependency<'w> = (&'w str, usize);
type ReadCause = dyn fmt::Display + Send + Sync;

/// Owns data produced while assembling and reading a world. The world can
/// lend these entries to the resolver while other readers append new entries.
#[derive(Default)]
pub struct WorldStorage {
    strings: FrozenVec<String>,
    bytes: FrozenVec<Vec<u8>>,
    paths: FrozenVec<Box<Paths>>,
    cfg: FrozenVec<Box<Config>>,
    deps: FrozenVec<Box<Dependencies>>,
    errors: FrozenVec<Box<ReadCause>>,
}

impl WorldStorage {
    pub fn new() -> Self {
        Self::default()
    }

    fn text(&self, text: impl Into<String>) -> &str {
        self.strings.push_get(text.into())
    }

    pub fn paths(&self, paths: Vec<String>) -> &[&str] {
        let paths = Paths::new(paths, |paths| paths.iter().map(String::as_str).collect());
        self.paths.push_get(Box::new(paths)).borrow_dependent()
    }

    fn cfg(&self, cfg: Vec<CfgAtom<'_>>) -> &[CfgAtom<'_>] {
        let rows = cfg
            .into_iter()
            .map(|(key, value)| (String::from(key), value.map(String::from)))
            .collect();
        let config = Config::new(rows, |rows| {
            rows.iter().map(|(key, value)| (key.as_str(), value.as_deref())).collect()
        });
        self.cfg.push_get(Box::new(config)).borrow_dependent()
    }

    fn deps(&self, deps: Vec<Dependency<'_>>) -> &[Dependency<'_>] {
        let rows = deps.into_iter().map(|(name, index)| (String::from(name), index)).collect();
        let list = Dependencies::new(rows, |rows| {
            rows.iter().map(|(name, index)| (name.as_str(), *index)).collect()
        });
        self.deps.push_get(Box::new(list)).borrow_dependent()
    }

    fn pack_bytes<'a>(
        &'a self,
        pack: PackView<'a>,
        path: &str,
    ) -> Result<Option<&'a [u8]>, blaze_fetch::PackRefused> {
        Ok(pack.read(path)?.map(|file| match file.bytes {
            FileBytes::Borrowed(bytes) => bytes,
            FileBytes::Owned(bytes) => self.bytes.push_get(bytes),
        }))
    }

    fn unread(&self, path: &str, why: impl fmt::Display + Send + Sync + 'static) -> Unread<'_> {
        Unread { path: self.text(path), why: self.errors.push_get(Box::new(why)) }
    }
}

type ConfigInputs = Vec<(String, Option<String>)>;
type ConfigRows<'w> = Vec<CfgAtom<'w>>;
type DependencyInputs = Vec<(String, usize)>;
type DependencyRows<'w> = Vec<Dependency<'w>>;

self_cell::self_cell! {
    struct Config {
        owner: ConfigInputs,
        #[covariant]
        dependent: ConfigRows,
    }
}

self_cell::self_cell! {
    struct Dependencies {
        owner: DependencyInputs,
        #[covariant]
        dependent: DependencyRows,
    }
}

fn initial_vec<T>(capacity: usize) -> Vec<T> {
    // Initial reservations are bounded even when the final count is known.
    Vec::with_capacity(capacity.min(65_536 / core::mem::size_of::<T>().max(1)))
}

fn initial_text(capacity: usize) -> String {
    String::with_capacity(capacity.min(65_536))
}

#[cfg(test)]
fn world_storage() -> &'static WorldStorage {
    static STORAGE: std::sync::LazyLock<WorldStorage> = std::sync::LazyLock::new(WorldStorage::new);
    &STORAGE
}

#[cfg(test)]
#[track_caller]
fn must_ok<T, E: fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expected Ok, got Err({error:?})"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_some<T>(option: Option<T>) -> T {
    match option {
        Some(value) => value,
        None => panic!("expected Some, got None"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_err<T, E>(result: Result<T, E>) -> E {
    match result {
        Err(error) => error,
        Ok(_) => panic!("expected Err, got Ok"),
    }
}

// World indices are u32 on disk. All supported hosts can address every index.
const _: () = assert!(usize::BITS >= u32::BITS && usize::BITS <= u64::BITS);

fn index(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn manifest_error<'w>(
    id: blaze_toolchain::ToolchainId,
    shelf: blaze_toolchain::shelf::ShelfAt,
    why: blaze_toolchain::record::RecordRefused,
) -> WorldError<'w> {
    use blaze_toolchain::shelf::{ToolchainError, What, Why};
    WorldError::Toolchain(ToolchainError {
        toolchain: id,
        what: What::Manifest,
        digest: id.0,
        shelf,
        why: Why::Record(why),
    })
}

// A shelf's AsRef implementation need not return the same slice on every call.
fn manifest_view<'b, 'w>(
    bytes: &'b [u8],
    id: blaze_toolchain::ToolchainId,
    shelf: &impl blaze_toolchain::Shelf,
) -> Result<blaze_toolchain::ToolchainView<'b>, WorldError<'w>> {
    blaze_toolchain::ToolchainView::open(bytes, id)
        .map_err(|why| manifest_error(id, shelf.at(), why))
}

/// A tree of files a crate is read from: a path is `/`-separated, relative to the tree's root,
/// without `.` or `..`.
pub trait Tree {
    /// Optional checkout inventory for a tree-relative root. Return paths in
    /// [`SourceTexts::dir_modules`] form, held by the tree or the world arena.
    fn dir_modules<'w>(
        &'w self,
        _root: &str,
        _storage: &'w WorldStorage,
    ) -> Result<Option<&'w [&'w str]>, Unread<'w>> {
        Ok(None)
    }

    /// A TABLE's bytes of the file at `path`, or `None` when the table has none: the form for a
    /// tree that cannot fail to read (a test's table, an empty tree), reached through
    /// [`Tree::source`]'s default. A tree that reads a disk or a store
    /// gives [`Tree::source`] itself, with its failures as [`Unread`], as
    /// [`SourceTexts::source`] does one level up.
    fn file(&self, path: &str) -> Option<&[u8]> {
        let _ = path;
        None
    }

    /// The bytes of the file at `path`: `Ok(Some(bytes))`, `Ok(None)` when the tree has
    /// none, or [`Unread`] when it could not be read (a permission, the driver): the
    /// asker fails naming the file, never reads it as absent. By default the table's
    /// [`Tree::file`].
    fn source(&self, path: &str) -> Result<Option<&[u8]>, Unread<'_>> {
        Ok(self.file(path))
    }
}

/// Whether a checkout path package is a workspace member or an external path package (from
/// `[patch.*]` or a path dependency outside `workspace.members`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PathKind {
    Member,
    External,
}

/// One path package in the checkout (tree 0): its lock entry, directory (relative to the
/// checkout root), and whether it is a workspace member or an external path dependency.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CheckoutPath<'w> {
    pub id: LockId,
    pub dir: &'w str,
    pub kind: PathKind,
}

/// Where a package's files are.
#[derive(Clone, Copy)]
pub enum Place<'w> {
    /// A workspace member in the checkout (tree 0), under this directory (relative to the
    /// checkout's root, no trailing `/`; `""` for the root).
    Checkout { dir: &'w str },
    /// A non-member path package in the checkout (tree 0), e.g. from `[patch.*]` or a path
    /// dependency outside `workspace.members`: files are read from tree 0 under `dir`, and it
    /// is treated as a dependency rather than a workspace member.
    Path { dir: &'w str },
    /// In a record of the fetch store, under this directory of it (`""` for a crate; a git
    /// package's directory in its commit).
    Pack { view: PackView<'w>, dir: &'w str },
}

/// Where each locked package's files are: the caller's store and checkout.
pub trait Packages<'w> {
    fn place(&mut self, package: LockId) -> Result<Place<'w>, WorldError<'w>>;
}

/// The fetch store and the checkout's path packages: a registry or git package from its record
/// (`StoreSources::files`), a path package from the directory the caller's layout found it in.
pub struct Fetched<'s, 'l, 'w, R: Records<'w>> {
    pub store: &'s mut StoreSources<'l, 'w, R>,
    /// Each path package in the checkout, by lock id.
    pub paths: &'s [CheckoutPath<'w>],
    pub lock: &'l Lock,
    pub storage: &'w WorldStorage,
}

fn checkout_place<'w>(
    paths: &[CheckoutPath<'w>],
    package: LockId,
    name: &str,
    storage: &'w WorldStorage,
) -> Result<Place<'w>, WorldError<'w>> {
    let mut entries = paths.iter().filter(|entry| entry.id == package);
    let Some(first) = entries.next() else {
        return Err(WorldError::PathNotPlaced { package: storage.text(name) });
    };
    if entries.any(|entry| entry != first) {
        return Err(WorldError::PathNotPlaced { package: storage.text(name) });
    }
    Ok(match first.kind {
        PathKind::Member => Place::Checkout { dir: first.dir },
        PathKind::External => Place::Path { dir: first.dir },
    })
}

impl<'w, R: Records<'w>> Packages<'w> for Fetched<'_, '_, 'w, R> {
    fn place(&mut self, package: LockId) -> Result<Place<'w>, WorldError<'w>> {
        let p = self
            .lock
            .packages
            .get(package.index())
            .ok_or(WorldError::SourceRecord { package: "invalid lock package index" })?;
        if matches!(p.source, blaze_manifest::lock::LockSource::Path) {
            return checkout_place(self.paths, package, &p.name, self.storage);
        }
        let (view, dir) = self.store.files(package).map_err(WorldError::Source)?;
        Ok(Place::Pack { view, dir: self.storage.text(dir) })
    }
}

/// What a crate is made from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Origin {
    /// A toolchain unit (its index in the toolchain manifest's unit list).
    Toolchain(u32),
    /// The first unit of the graph (in the graph's order) with these inputs.
    Unit(UnitId),
}

/// Whether a crate has a build script whose outputs its tasks read (decision D115 (B)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Script {
    /// Its package has no build script.
    None,
    /// It has one, run for THIS crate's side (ruling D115 (2): a macro-side copy reads its
    /// macro-side run, TARGET wasm32-wasip1): each task of the crate Needs the `Script` record
    /// named by `subject` ([`script_subject`]) and joins it ([`joined`]); the world's input
    /// holds the unit's cfg alone and no record.
    Read { subject: ContentId },
}

/// One crate of the world.
#[derive(Clone, Copy)]
pub struct Crate<'w> {
    pub input: CrateInput<'w>,
    pub origin: Origin,
    /// How many units of the graph are this crate (0 for the toolchain's).
    pub units: u32,
    pub script: Script,
    pub proc_macro: bool,
    /// Whether this crate belongs to a workspace member (`Place::Checkout`), as opposed to an
    /// external path package (`Place::Path`), fetched package, or toolchain crate.
    pub member: bool,
    /// The package's name and version, as the lock writes them (the toolchain's crate's for its).
    pub package: &'w str,
    pub version: &'w str,
    /// Which side it is built for: a member proc macro, its library test harness, their
    /// dependencies (and that side's toolchain crates) are [`Side::Macro`]'s.
    pub side: Side,
}

/// Every crate's input, and where their files are.
pub struct World<'w> {
    pub crates: Vec<Crate<'w>>,
    pub texts: Texts<'w>,
    pub sysroot: Sysroot,
    /// The toolchain's crates are the first this many.
    pub toolchain_crates: u32,
    /// Per unit of the graph, the crate it is, `None` when it is not one of the names set.
    pub crate_of_unit: Vec<Option<u32>>,
    /// The source corrections (D58) read, one per package, in placement order.
    pub corrections: Vec<Corrected<'w>>,
    /// The crates that cannot be made, each at its index in [`Self::crates`] with its typed
    /// refusal (the list's: a member proc macro with no `wasm32-wasip1` cut is
    /// [`UnitsError::NoMacroToolchain`]). Sorted by index, each once. Whoever asks for such a
    /// crate's names is given this, naming it (rule 20); it is never dropped.
    pub refused: Vec<RefusedCrate<'w>>,
}

impl<'w> World<'w> {
    /// Why the crate at `krate` cannot be made, when it cannot ([`Self::refused`]).
    pub fn refusal(&self, krate: usize) -> Option<&UnitsError<'w>> {
        match self.refused.binary_search_by_key(&krate, |r| r.krate) {
            Ok(index) => self.refused.get(index).map(|r| &r.why),
            Err(_) => None,
        }
    }

    /// The inputs `resolve_crates` takes, in crate order.
    pub fn inputs(&self) -> Vec<CrateInput<'w>> {
        let mut out = crate::initial_vec(self.crates.len());
        out.extend(self.crates.iter().map(|c| c.input));
        out
    }

    /// Every crate's names, resolved together.
    pub fn resolve<P: Par>(
        &self,
        inputs: &[CrateInput<'w>],
        par: &P,
        storage: &'w ScopeStorage<'w>,
    ) -> Result<Names<'w>, NamesError<'w>> {
        resolve_crates(inputs, self.sysroot, &self.texts, par, storage)
    }

    /// Every input as bytes, in crate order: what two builders of one graph write equal.
    /// Variable lengths and indices in the crate and refusal rows use a u32 prefix.
    /// A prefix of u32::MAX is followed by the full eight-byte value.
    pub fn write(&self, out: &mut Vec<u8>) {
        // Preserve compact fields below u32::MAX. Escape larger values, including
        // the marker itself, so different inputs cannot alias by truncation.
        let number = |out: &mut Vec<u8>, n: usize| match u32::try_from(n) {
            Ok(small) if small != u32::MAX => out.extend_from_slice(&small.to_le_bytes()),
            Ok(_) | Err(_) => {
                out.extend_from_slice(&u32::MAX.to_le_bytes());
                out.extend_from_slice(&len_bytes(n));
            }
        };
        let text = |out: &mut Vec<u8>, s: &str| {
            number(out, s.len());
            out.extend_from_slice(s.as_bytes());
        };
        for id in self.sysroot.all() {
            out.extend_from_slice(&id.map_or(u32::MAX, |it| it.0).to_le_bytes());
        }
        out.extend_from_slice(&len_bytes(self.crates.len()));
        for c in self.crates.iter() {
            text(out, c.package);
            text(out, c.version);
            out.push(u8::from(c.member));
            let i = &c.input;
            text(out, i.name);
            out.extend_from_slice(&i.key.0.0);
            out.push(i.edition.byte());
            out.extend_from_slice(&implicit_bytes(&i.implicit));
            text(out, i.root);
            text(out, i.shown_from);
            number(out, i.features.len());
            for f in i.features {
                text(out, f);
            }
            number(out, i.deps.len());
            for (name, at) in i.deps {
                text(out, name);
                number(out, *at);
            }
            number(out, i.cfg.len());
            for (name, value) in i.cfg {
                text(out, name);
                match value {
                    Some(v) => {
                        out.push(1);
                        text(out, v);
                    }
                    None => out.push(0),
                }
            }
            match c.script {
                Script::None => out.push(0),
                Script::Read { subject } => {
                    out.push(1);
                    out.extend_from_slice(&subject.0);
                }
            }
            out.push(u8::from(c.proc_macro));
            out.push(crate_list::side_byte(c.side));
        }
        number(out, self.refused.len());
        for r in self.refused.iter() {
            number(out, r.krate);
        }
    }
}

/// Lengths occupy eight little-endian bytes even on 32-bit hosts.
fn len_bytes(n: usize) -> [u8; 8] {
    let mut bytes = [0; 8];
    for (slot, byte) in bytes.iter_mut().zip(n.to_le_bytes()) {
        *slot = byte;
    }
    bytes
}

/// A fixed encoding shared by the world, crate key and implicit extern key.
fn implicit_bytes(i: &blaze_unit_graph::Implicit) -> [u8; 5] {
    use blaze_unit_graph::{Prelude, StdIs};
    // The Rust case keeps its original zero std, prelude-kind and entry bytes.
    let std = match i.std {
        StdIs::Rust => 0,
    };
    let (kind, edition) = match i.prelude {
        Prelude::Rust(edition) => (
            0,
            u8::from(edition.at_least_2018())
                + u8::from(edition.at_least_2021())
                + u8::from(edition.at_least_2024()),
        ),
    };
    [std, kind, edition, u8::from(i.proc_macro), 0]
}

/// Where a tree's pack is kept, by content, never by a path of this machine (rule 25): what a
/// reader that makes no world opens it by, through the crate list's tree table
/// (crate_list.rs, blaze-cli body_types.rs `Kept::packs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PackOrigin {
    /// A toolchain crate's pack on the toolchain's shelf: the file named by its BLAKE3, which is
    /// the pack's footer (`blaze_toolchain::shelf::open_pack` checked the two are one).
    Shelf { digest: [u8; 32] },
    /// A fetched package's record in the machine's sources store, at the key the lock's fetch
    /// plan gives its unit (`blaze_fetch::SourceId::key`).
    Source { key: ContentId },
}

/// The texts `resolve_crates` reads: tree 0 the checkout, then each pack.
pub struct Texts<'w> {
    checkout: &'w dyn Tree,
    packs: Vec<PackView<'w>>,
    /// Each pack's origin, in [`Self::packs`]'s order: tree `k` (1 and up) is `origins[k - 1]`.
    origins: Vec<PackOrigin>,
    /// Files read corrected (D58): `(tree, path in it, corrected text)`, read in place of the
    /// pack's bytes.
    corrected: Vec<(u32, &'w str, &'w str)>,
    /// Each crate's environment, by crate index ([`SourceTexts::crate_env`]): what its `env!`
    /// reads, `CARGO_MANIFEST_DIR` the root it sees (D96).
    envs: Vec<CrateEnv<'w>>,
    storage: &'w WorldStorage,
}

impl<'w> Texts<'w> {
    /// The trees after the checkout: the toolchain's packs, then the fetched packages'.
    pub fn packs(&self) -> &[PackView<'w>] {
        &self.packs
    }

    /// Where each pack of [`Self::packs`] is kept, in the same order.
    pub fn origins(&self) -> &[PackOrigin] {
        &self.origins
    }

    /// The files read corrected (D58), each `(tree, path in it, corrected text)`: what a reader
    /// of the packs without the checkout (a pool worker's, blaze-cli body_types.rs) reads in
    /// place of the pack's bytes, as [`SourceTexts::read`] here does.
    pub fn corrected(&self) -> &[(u32, &'w str, &'w str)] {
        &self.corrected
    }
}

impl<'w> Texts<'w> {
    /// The bytes at `path` (`/<tree>/<path in it>`), read corrected (D58) where a correction
    /// was made: `Absent` for a path in no tree or a file no tree holds; `Unknown` when the
    /// checkout's read failed for another reason than absence, or a pack refused the read (a
    /// submodule's path, a compressed file that does not inflate).
    fn bytes(&self, path: &str) -> Result<Option<&'w [u8]>, Unread<'w>> {
        let Some((tree, inner)) = tree_path(path) else {
            return Ok(None);
        };
        if let Some((_, _, text)) =
            self.corrected.iter().find(|(t, p, _)| index(*t) == tree && *p == inner)
        {
            return Ok(Some(text.as_bytes()));
        }
        match tree {
            0 => self.checkout.source(inner),
            n => {
                let Some(pack) = self.packs.get(n - 1) else { return Ok(None) };
                self.storage
                    .pack_bytes(*pack, inner)
                    .map_err(|why| self.storage.unread(path, PackReadRefused(why)))
            }
        }
    }
}

fn tree_path(path: &str) -> Option<(usize, &str)> {
    let (tree, inner) = path.strip_prefix('/')?.split_once('/')?;
    let Ok(index) = tree.parse::<usize>() else { return None };
    Some((index, inner))
}

/// Both checkout and pack discovery receive paths relative to the root's parent.
/// Discovery removes one layout prefix, so even a literal nested src/ survives.
struct ModuleFiles<'w> {
    storage: &'w WorldStorage,
    files: Vec<String>,
}

type ModulePaths<'w> = Vec<&'w str>;

self_cell::self_cell! {
    struct Paths {
        owner: Vec<String>,
        #[covariant]
        dependent: ModulePaths,
    }
}

impl<'w> ModuleFiles<'w> {
    fn new(storage: &'w WorldStorage) -> Self {
        Self { storage, files: Vec::new() }
    }

    fn add(&mut self, entry: &str, path: &str) {
        if path != entry && path.ends_with(".rs") {
            self.files.push(join("src", path));
        }
    }

    fn finish(self) -> &'w [&'w str] {
        self.storage.paths(self.files)
    }
}

/// A pack's refusal of a read, as the seam's `Display`.
struct PackReadRefused(blaze_fetch::PackRefused);

impl fmt::Display for PackReadRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the pack refused the read: {:?}", self.0)
    }
}

/// A file's bytes that are not UTF-8, as the seam's `Display`.
struct NotUtf8(core::str::Utf8Error);

impl fmt::Display for NotUtf8 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not UTF-8 ({})", self.0)
    }
}

impl<'w> SourceTexts<'w> for Texts<'w> {
    fn dir_modules(&self, _krate: usize, root: &str) -> Result<Option<&'w [&'w str]>, Unread<'w>> {
        let invalid = || Unread { path: self.storage.text(root), why: &"invalid world crate root" };
        let (tree, inner) = tree_path(root).ok_or_else(invalid)?;
        if inner.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(invalid());
        }
        let Some(at) = tree.checked_sub(1) else {
            return self.checkout.dir_modules(inner, self.storage);
        };
        let pack = self.packs.get(at).ok_or_else(invalid)?;
        let (prefix, entry) = inner.split_at(inner.rfind('/').map_or(0, |i| i + 1));
        let row = |index| {
            pack.try_entry(index).map_err(|cause| self.storage.unread(root, PackReadRefused(cause)))
        };
        // A git pack may contain many packages. Seek to this directory's first
        // row, then walk only its contiguous range of verified metadata.
        let (mut low, mut high) = (0, pack.len());
        while low < high {
            let mid = low + (high - low) / 2;
            if row(mid)?.path < prefix {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let mut files = ModuleFiles::new(self.storage);
        for at in low..pack.len() {
            let file = row(at)?;
            let Some(path) = file.path.strip_prefix(prefix) else { break };
            match file.mode {
                blaze_fetch::Mode::File | blaze_fetch::Mode::Exec => files.add(entry, path),
                blaze_fetch::Mode::Link | blaze_fetch::Mode::Submodule => {}
            }
        }
        Ok(Some(files.finish()))
    }

    /// The table form, for the readers blaze-scope has not yet moved to
    /// [`SourceTexts::source`] (its `PORT IN PROGRESS` note: the include read, `file_at`,
    /// the front2 wrappers): what they cannot express, an unknown read, they
    /// see as `None`. Feature scanning uses ShelfTexts to preserve the cause.
    /// Every read this crate can answer truly goes through
    /// [`SourceTexts::source`] / [`SourceTexts::source_data`] below; this goes with the trait
    /// method once those callers are ported.
    fn read(&self, krate: usize, path: &str) -> Option<&'w str> {
        match self.source(krate, path) {
            Ok(Some(text)) => Some(text),
            Ok(None) | Err(_) => None,
        }
    }

    fn source(&self, _krate: usize, path: &str) -> Result<Option<&'w str>, Unread<'w>> {
        match self.bytes(path) {
            Ok(Some(bytes)) => match core::str::from_utf8(bytes) {
                Ok(text) => Ok(Some(text)),
                Err(error) => Err(self.storage.unread(path, NotUtf8(error))),
            },
            Ok(None) => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// Data (`include_bytes!`, `include_str!`) is bytes: a file that is not UTF-8 is read as it
    /// is, never absent (the table default read it through [`SourceTexts::read`]'s UTF-8 check).
    fn source_data(
        &self,
        _krate: usize,
        _from: &str,
        path: &str,
    ) -> Result<Option<&'w [u8]>, Unread<'w>> {
        self.bytes(path)
    }

    fn crate_env(&self, krate: usize) -> Option<&CrateEnv<'w>> {
        self.envs.get(krate)
    }
}

/// Why no world: each names the package or crate.
#[derive(Debug)]
pub enum WorldError<'w> {
    /// A fetched package's sources: not in the store, refused, or without its manifest.
    Source(SourceError),
    /// A path package without one consistent checkout placement.
    PathNotPlaced { package: &'w str },
    /// The crate list (blaze-scope's units list) cannot be made: a kept unit depends on one not
    /// kept, a root leaves its package, no sysroot for the triple (each names the crate).
    Units(UnitsError<'w>),
    /// A crate of the list whose toolchain crate was not opened ([`Listed`]'s packs).
    ToolchainCrateNotOpened { krate: &'w str },
    /// A macro-side toolchain crate's root is not under the folder it is read from.
    ToolchainRoot { krate: &'w str, root: &'w str },
    /// The held units' dependencies make a cycle through this crate.
    Cycle { krate: &'w str },
    /// The toolchain: its manifest or a pack.
    Toolchain(blaze_toolchain::ToolchainError),
    /// The toolchain holds no units for the triple.
    NoTarget { triple: &'w str },
    /// std's build-script cfg is not tabled for the triple (`toolchain::STD_SCRIPT_CFG`, interim).
    NoStdScriptCfg { triple: &'w str },
    /// The toolchain holds no crate of a role the graph needs.
    NoToolchainCrate { role: &'static str },
    /// A toolchain crate has an unknown package edition.
    ToolchainEdition { krate: &'w str, written: &'w str },
    /// A toolchain unit kept depends on a unit not kept (not a target-side library).
    ToolchainDependencyNotKept { krate: &'w str, dep: &'w str },
    /// The toolchain's kept crates depend on each other in a cycle, so none of them has a key.
    ToolchainCycle { krate: &'w str },
    /// A toolchain pack read and verified is no pack form.
    Pack { krate: &'w str, cause: blaze_fetch::PackRefused },
    /// The package has no matching crate row, or its source kind or digest does not
    /// match a record in the lock's fetch plan ([`PackOrigin::Source`]).
    SourceRecord { package: &'w str },
    /// A source correction (D58, `blaze_fetch::correct`) refused this package: the words say
    /// which file and why (a stale row, a missing file).
    Correction { package: &'w str, version: &'w str, why: &'w str },
    /// A member's directory cannot be seen at `/workspace/<dir>` (D96).
    MemberDir { package: &'w str, error: MemberDirError<'w> },
    /// A git package's directory in its commit cannot be seen at `/repo/<dir>` (D230).
    RepoDir { package: &'w str, error: RepoDirError<'w> },
    /// A crate's environment cannot be made (its version has not three parts).
    Env(blaze_scope::crate_env::CrateEnvError<'w>),
    /// One crate key names different build-script runs, or distinct lock entries
    /// claim the same build-script subject ([`script_subject`]).
    ScriptClash { first: &'w str, second: &'w str },
}

impl fmt::Display for WorldError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorldError::Source(e) => write!(f, "{e}"),
            WorldError::MemberDir { package, error } => {
                write!(f, "the member `{package}`: {error}")
            }
            WorldError::RepoDir { package, error } => {
                write!(f, "the git package `{package}`: {error}")
            }
            WorldError::Env(e) => write!(f, "{e}"),
            WorldError::ScriptClash { first, second } => write!(
                f,
                "ambiguous build-script identity for `{first}` and `{second}` (one crate key names different runs or distinct lock entries share a script subject)"
            ),
            WorldError::PathNotPlaced { package } => write!(
                f,
                "the path package `{package}` has no unambiguous directory and membership in the workspace layout"
            ),
            WorldError::Correction { package, version, why } => {
                write!(f, "{package} {version}: {why}")
            }
            WorldError::Units(e) => write!(f, "the crate list: {e}"),
            WorldError::ToolchainCrateNotOpened { krate } => write!(
                f,
                "the toolchain crate `{krate}` of the crate list was not opened from the shelf"
            ),
            WorldError::ToolchainRoot { krate, root } => write!(
                f,
                "the macro side's toolchain crate `{krate}`: its root `{root}` is not under its folder"
            ),
            WorldError::Cycle { krate } => {
                write!(f, "the crates' dependencies make a cycle through `{krate}`")
            }
            WorldError::Toolchain(e) => write!(f, "{e}"),
            WorldError::NoTarget { triple } => {
                write!(f, "the toolchain holds no units for `{triple}`")
            }
            WorldError::NoStdScriptCfg { triple } => {
                write!(
                    f,
                    "std's build-script cfg is not known for `{triple}` (blaze-world toolchain.rs STD_SCRIPT_CFG: its build script is not run yet)"
                )
            }
            WorldError::NoToolchainCrate { role } => {
                write!(f, "the toolchain holds no `{role}` crate, which the graph needs")
            }
            WorldError::ToolchainEdition { krate, written } => write!(
                f,
                "the toolchain crate `{krate}` has the edition `{written}`, neither a Rust edition nor a Blaze edition"
            ),
            WorldError::ToolchainCycle { krate } => write!(
                f,
                "the toolchain crate `{krate}` is in a dependency cycle among the toolchain's crates"
            ),
            WorldError::ToolchainDependencyNotKept { krate, dep } => {
                write!(
                    f,
                    "the toolchain crate `{krate}` depends on `{dep}`, which is not a target-side library of the toolchain"
                )
            }
            WorldError::Pack { krate, cause } => {
                write!(f, "the toolchain's pack of `{krate}` was refused: {cause:?}")
            }
            WorldError::SourceRecord { package } => write!(
                f,
                "no matching crate row or verified source record for `{package}` in the locked fetch plan"
            ),
        }
    }
}

/// `a` then `b`, joined by one `/` (none when either is empty).
fn join(a: &str, b: &str) -> String {
    let mut out = crate::initial_text(a.len() + b.len() + 1);
    out.push_str(a);
    if !a.is_empty() && !b.is_empty() && !a.ends_with('/') {
        out.push_str("/");
    }
    out.push_str(b);
    out
}

/// One package's source corrections (D58) applied: each corrected file's text kept under
/// `(tree, path in the pack)` for [`Texts`] to read in place of the pack's, and what was done
/// noted for the output. A row that does not apply cleanly is the package's error.
#[expect(clippy::too_many_arguments, reason = "one call site, the placement loop's state")]
fn correct_pack<'w>(
    row: &blaze_fetch::correct::Row,
    view: PackView<'w>,
    tree: u32,
    dir: &'w str,
    unit: &'w blaze_unit_graph::Unit,
    corrected: &mut Vec<(u32, &'w str, &'w str)>,
    used: &mut Vec<Corrected<'w>>,
    storage: &'w WorldStorage,
) -> Result<(), WorldError<'w>> {
    let path_of = |file: &str| -> alloc::string::String {
        let mut path = crate::initial_text(dir.len() + file.len() + 1);
        if !dir.is_empty() {
            path.push_str(dir);
            path.push_str("/");
        }
        path.push_str(file);
        path
    };
    // correct_crate accepts only Option and stops at the first missing file. Keep
    // a pack refusal alongside it so a failed read cannot become MissingFile.
    let mut failure = None;
    let files = row
        .correct_crate(&unit.version, |file| {
            let path = path_of(file);
            match storage.pack_bytes(view, &path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    failure = Some((path, PackReadRefused(error)));
                    None
                }
            }
        })
        .map_err(|why| {
            let mut words = alloc::string::String::new();
            let formatted = match failure {
                Some((path, error)) => {
                    fmt::write(&mut words, format_args!("{}: {error}", path.as_str()))
                }
                None => fmt::write(&mut words, format_args!("{why}")),
            };
            let why: &str = match formatted {
                Ok(()) => storage.text(words),
                Err(_) => "failed to format the source correction error",
            };
            WorldError::Correction { package: &unit.name, version: &unit.version, why }
        })?;
    let mut predicates = 0usize;
    for (file, fixed) in files.iter() {
        predicates =
            predicates.checked_add(fixed.replaced.len()).ok_or(WorldError::Correction {
                package: &unit.name,
                version: &unit.version,
                why: "source correction predicate count overflow",
            })?;
        corrected.push((tree, storage.text(path_of(file)), storage.text(fixed.text.as_str())));
    }
    used.push(Corrected {
        package: &unit.name,
        version: &unit.version,
        files: files.len(),
        predicates,
        decision: storage.text(row.decision.as_str()),
    });
    Ok(())
}

/// A source correction a world used (D58): named in the output.
#[derive(Clone, Copy, Debug)]
pub struct Corrected<'w> {
    pub package: &'w str,
    pub version: &'w str,
    pub files: usize,
    pub predicates: usize,
    pub decision: &'w str,
}

impl fmt::Display for Corrected<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "corrected: {} {}: {} predicates ({})",
            self.package, self.version, self.predicates, self.decision
        )
    }
}

fn push_u32(out: &mut alloc::string::String, mut n: u32) {
    let mut digits = [0u8; 10];
    for digit in digits.iter_mut().rev() {
        let [ones, ..] = (n % 10).to_le_bytes();
        *digit = b'0' + ones;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    for digit in digits.into_iter().skip_while(|&digit| digit == 0) {
        out.push(char::from(digit));
    }
}

/// The key of what a unit given `implicit` reaches of the toolchain without naming it: its
/// Rust's `std` (whose key holds `alloc`'s and `core`'s) and `proc_macro`
/// (in the extern prelude of a proc-macro unit, and nameable by `extern crate proc_macro;`
/// on any Rust-edition unit). A toolchain change moves it, so it moves every unit's key.
pub fn implicit_key<'w, B: AsRef<[u8]>>(
    toolchain: &Toolchain<'w, B>,
    implicit: blaze_unit_graph::Implicit,
) -> Result<CrateItemKey, WorldError<'w>> {
    let (std, role) = (toolchain.std(), "std");
    let std = std
        .and_then(|at| toolchain.crates().get(at))
        .ok_or(WorldError::NoToolchainCrate { role })?;
    let pm_key = if matches!(implicit.std, blaze_unit_graph::StdIs::Rust) || implicit.proc_macro {
        let pm = toolchain
            .proc_macro()
            .and_then(|pm| toolchain.crates().get(pm))
            .ok_or(WorldError::NoToolchainCrate { role: "proc_macro" })?;
        pm.key.0.0
    } else {
        [0; 32]
    };
    let mut bytes = [0u8; 69];
    for (slot, byte) in
        bytes.iter_mut().zip(std.key.0.0.into_iter().chain(pm_key).chain(implicit_bytes(&implicit)))
    {
        *slot = byte;
    }
    Ok(CrateItemKey(ContentId::of("blaze world implicit 3", &bytes)))
}
