//! Where a needed package's facts come from: its sources' record in the store, read in place
//! (docs/plan/design/units.md, "Where manifests come from").
//!
//! [`Resolution::pass`](crate::Resolution::pass) asks for packages by [`LockId`];
//! [`StoreSources::package`] answers one from the record blaze-fetch put for it (a crates.io
//! crate by its name, version and SHA-256; a git package by its commit), opened through the
//! reader the caller passes ([`Open`]: `PackView::open_source_put` for records this machine
//! fetched, `PackView::open_source` for any other), and read with blaze-manifest's `Layout` over
//! the record's files: the manifest and the directory listings the layout asks for are slices
//! of the record. Nothing is read from cargo's caches and nothing is guessed: a package whose
//! record the store lacks is [`SourceError::NotFetched`], naming it and its key.
//!
//! Path packages are not asked for here: the lock says no more of one than that it has no
//! `source`, and where it is is the manifests' to say (cargo's rule: the `path` of the
//! dependency line that names it, from that manifest's folder). Their one home is
//! blaze-manifest's layout, which reads each from its members' manifests and on through each
//! path package's own (`Units::members`, `Units::path_packages`); the caller hands those to
//! [`Resolution::member`](crate::Resolution::member) and
//! [`Resolution::package`](crate::Resolution::package). A path dependency the layout could not
//! read (outside its folder) is the resolution's
//! [`UnitError::PathOutsideAnchor`](crate::UnitError::PathOutsideAnchor), naming the line's
//! package, key and path; a path entry asked for here anyway is
//! [`SourceError::PathNotLaidOut`]: no manifest the layout read names it.
//!
//! A git package is found as cargo finds it in a checkout (every `Cargo.toml` of the commit
//! whose `package.name` is the one asked): first among the members of the layout started at
//! the commit's root, then by that scan. A name with the lock's version in two directories is
//! [`SourceError::TwoInCommit`]. Each commit's layouts are kept for the commit's next packages
//! (tempo's reth commit holds 110), so a workspace is laid out once.

// #![blaze::sans_io]

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use alloc::collections::BTreeMap;
use blaze_ids::git_oid::Oid;
use blaze_manifest::layout::{Entry, Layout, LayoutError, Member, Need, Pass as LayoutPass, Units};
use blaze_manifest::lock::{Lock, LockId, LockPackage, LockSource};
use blaze_pack::{Cut, Mode, PackRefused, PackView, SourceId, plan};

use crate::Package;

/// The reader a record is opened with: `PackView::open_source_put` (a record this machine
/// fetched and put, its digest checked then) or `PackView::open_source` (any other record:
/// every byte hashed once).
pub type Open<'b> = for<'k> fn(&SourceId<'k>, &'b [u8]) -> Result<PackView<'b>, PackRefused>;

/// The store, as the caller holds it: the record of `source` (found at `source.key()`), mapped
/// for `'b`, or `None` when the store holds none.
pub trait Records<'b> {
    fn record(&mut self, source: &SourceId<'_>) -> Option<&'b [u8]>;
}

/// Placeholder [`Records`] for a [`StoreSources`] whose records are supplied per call through
/// [`StoreSources::package_with`], allowing a stateful discovery session to keep its parsed plan,
/// opened views, and git layouts across waves without borrowing the driver's record store between
/// waves.
#[derive(Clone, Copy, Default)]
pub struct ExternalRecords;

impl<'b> Records<'b> for ExternalRecords {
    fn record(&mut self, _source: &SourceId<'_>) -> Option<&'b [u8]> {
        None
    }
}

/// The layout gives up after this many passes (its depth: the root above, globs, targets).
const LAYOUT_PASSES: u32 = 64;

/// How a locked package's sources are found.
#[derive(Clone, Copy)]
enum Where {
    /// A workspace member or another path package: not in the store; the layout answers it.
    Path,
    /// The plan's unit at this index.
    Unit(u32),
    /// The plan's skip at this index: no source blaze can verify.
    Skipped(u32),
}

/// One git commit's packages, as laid out so far.
struct Commit {
    commit: Oid,
    /// The root workspace guarantees unique names. Publish only after layout succeeds.
    root: Option<BTreeMap<String, Member>>,
    /// A nested workspace can answer a directory, never establish uniqueness by name.
    nested: BTreeMap<String, Member>,
    /// Every `(package.name, directory)` of the commit, made when first needed.
    scan: Option<Vec<(String, String)>>,
    /// Resolve inherited versions once per name, only after the root lookup misses.
    by_name: BTreeMap<String, NestedVersions>,
}

struct NestedVersions {
    /// Cursor into the immutable directory scan. An ambiguous lookup can stop early.
    next: usize,
    /// First two scan positions per resolved version, in lexical directory order.
    positions: BTreeMap<String, (usize, Option<usize>)>,
}

impl Commit {
    fn new(commit: Oid) -> Self {
        Self { commit, root: None, nested: BTreeMap::new(), scan: None, by_name: BTreeMap::new() }
    }
}

/// The facts of locked packages, from their records in the store.
pub struct StoreSources<'l, 'b, R: Records<'b>> {
    lock: &'l Lock,
    plan: plan::Plan<'l>,
    /// Per locked package.
    place: Vec<Where>,
    records: R,
    open: Open<'b>,
    /// Per plan unit, its record once opened.
    views: Vec<Option<PackView<'b>>>,
    /// Per locked package, its located directory in its pack (`""` for a crate; subdirectory for
    /// a git workspace member), cached on first lookup or seeded from an earlier discovery wave.
    dirs: Vec<Option<String>>,
    commits: Vec<Commit>,
}

/// Why a package's facts could not be read: each names the package (name and version).
#[derive(Debug)]
pub enum SourceError {
    /// The store holds no record of the package's sources: fetch the lock first.
    NotFetched { package: String, version: String, source: String, key: [u8; 32] },
    /// The lock gives no source blaze can fetch and verify (blaze-fetch's `Skip`).
    NotFetchable { package: String, version: String, why: String },
    /// The lock cannot be made into a fetch plan, including a Git object format the
    /// pack store cannot represent.
    Plan { why: String },
    /// The record found is refused by the reader.
    Refused { package: String, version: String, why: PackRefused },
    /// A path package (a lock entry with no `source`) that neither a member nor a path package
    /// of the layout answered: no manifest the layout read reaches it by a `path` line (a lock
    /// written for other manifests, or a `[patch]` path the layout did not read).
    PathNotLaidOut { package: String, version: String },
    /// No manifest of the package (that name and version) in its record.
    NoManifest { package: String, version: String },
    /// Two directories of one git commit hold the package at the lock's version.
    TwoInCommit { package: String, version: String, first: String, second: String },
    /// A manifest of the record is not UTF-8.
    NotUtf8 { package: String, path: String },
    /// A manifest failed UTF-8 decoding at a known byte offset.
    ManifestEncoding { package: String, path: String, error: core::str::Utf8Error },
    /// The layout refused the package's manifests.
    Layout { package: String, version: String, error: LayoutError },
    /// The layout did not end within [`LAYOUT_PASSES`] passes.
    LayoutPasses { package: String, version: String },
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SourceError::NotFetched { package, version, source, key } => {
                write!(
                    f,
                    "{package} {version}: source not fetched ({source}); the store holds no record {}",
                    const_hex::display(key)
                )
            }
            SourceError::NotFetchable { package, version, why } => {
                write!(f, "{package} {version}: no source blaze can verify: {why}")
            }
            SourceError::Plan { why } => write!(f, "the lock cannot be fetched: {why}"),
            SourceError::Refused { package, version, why } => {
                write!(f, "{package} {version}: its record is refused: {why}")
            }
            SourceError::PathNotLaidOut { package, version } => write!(
                f,
                "{package} {version}: a path package of Cargo.lock that no manifest blaze read reaches by a `path` line (not a member, not a path package of the layout): \
                 is Cargo.lock written for these manifests?"
            ),
            SourceError::NoManifest { package, version } => {
                write!(f, "{package} {version}: no manifest of it in its record")
            }
            SourceError::TwoInCommit { package, version, first, second } => {
                write!(
                    f,
                    "{package} {version}: two directories of its git commit hold it: `{first}` and `{second}`"
                )
            }
            SourceError::NotUtf8 { package, path } => {
                write!(f, "{package}: `{path}` in its record is not UTF-8")
            }
            SourceError::ManifestEncoding { package, path, error } => {
                write!(f, "{package}: `{path}` in its record is not UTF-8: {error}")
            }
            SourceError::Layout { package, version, error } => {
                write!(f, "{package} {version}: {error}")
            }
            SourceError::LayoutPasses { package, version } => {
                write!(f, "{package} {version}: no layout after {LAYOUT_PASSES} passes")
            }
        }
    }
}

impl<'l, 'b, R: Records<'b>> StoreSources<'l, 'b, R> {
    /// The sources of `lock`'s packages in `records`, each record opened with `open`.
    pub fn new(
        lock: &'l Lock,
        records: R,
        open: Open<'b>,
    ) -> Result<StoreSources<'l, 'b, R>, SourceError> {
        // The fetch planner counts packages and assigns lock IDs in u32.
        if u32::try_from(lock.packages.len()).is_err() {
            return Err(SourceError::Plan {
                why: String::from("too many packages for the fetch plan"),
            });
        }
        let plan = plan::plan(lock).map_err(|why| {
            // Lock resolution supports both widths. The pack store's Oid is still
            // 20 bytes: never alias a SHA-256 checkout to its SHA-1-sized prefix.
            if let plan::PlanRefused::Commit { line, name } = why {
                return SourceError::Plan {
                    why: alloc::fmt::format(core::format_args!("Cargo.lock line {line}, package {name}: the pack store requires a SHA-1 Git commit and cannot fetch SHA-256 repositories")),
                };
            }
            SourceError::Plan { why: alloc::format!("{why}") }
        })?;
        let mut place = Vec::with_capacity((lock.packages.len()).min(crate::MAX_INITIAL_CAPACITY));
        place.resize(lock.packages.len(), Where::Path);
        let mut git: Vec<(Oid, u32)> = Vec::new();
        for (at, unit) in plan.units.iter().enumerate() {
            let at = u32::try_from(at).map_err(|error| SourceError::Plan {
                why: alloc::fmt::format(core::format_args!(
                    "fetch unit index {at} exceeds u32: {error}"
                )),
            })?;
            match unit {
                plan::Unit::Crate { package, .. } => {
                    let slot = place.as_mut_slice().get_mut(package.index()).ok_or_else(|| {
                        SourceError::Plan {
                            why: alloc::fmt::format(core::format_args!(
                                "fetch unit {at} references invalid lock ID {}",
                                package.0
                            )),
                        }
                    })?;
                    *slot = Where::Unit(at);
                }
                plan::Unit::Git { commit, .. } => git.push((*commit, at)),
            }
        }
        git.as_mut_slice().sort_unstable();
        // The plan emits skips in lock order, including distinct sources of the same name.
        let mut skipped = 0u32;
        for (slot, p) in place.iter_mut().zip(lock.packages.iter()) {
            if let LockSource::Git { url, commit, .. } = &p.source {
                // Only planned repositories may share a commit's record. An HTTP
                // skip can carry the very same OID as a planned HTTPS package.
                if plan::repo_url(url.as_str()) {
                    let oid =
                        Oid::parse_hex(commit.as_bytes()).ok_or_else(|| SourceError::Plan {
                            why: alloc::fmt::format(core::format_args!(
                                "{}: pack store cannot represent Git commit {commit}",
                                p.name
                            )),
                        })?;
                    let i = git.as_slice().binary_search_by_key(&oid, |pair| pair.0).map_err(
                        |position| SourceError::Plan {
                            why: alloc::fmt::format(core::format_args!(
                                "{}: fetch plan omitted Git commit {commit} at position {position}",
                                p.name
                            )),
                        },
                    )?;
                    let (_, at) = git.get(i).ok_or_else(|| SourceError::Plan {
                        why: alloc::fmt::format(core::format_args!(
                            "{}: invalid plan index for Git commit {commit}",
                            p.name
                        )),
                    })?;
                    *slot = Where::Unit(*at);
                }
            }
            if !matches!(p.source, LockSource::Path) && matches!(*slot, Where::Path) {
                *slot = Where::Skipped(skipped);
                // One skip at most per package, bounded by the checked lock count.
                skipped += 1;
            }
        }
        let mut views: Vec<Option<PackView<'b>>> =
            Vec::with_capacity((plan.units.len()).min(crate::MAX_INITIAL_CAPACITY));
        views.resize(plan.units.len(), None);
        let mut dirs: Vec<Option<String>> =
            Vec::with_capacity((lock.packages.len()).min(crate::MAX_INITIAL_CAPACITY));
        dirs.resize(lock.packages.len(), None);
        let mut commits: Vec<Commit> =
            Vec::with_capacity((git.len()).min(crate::MAX_INITIAL_CAPACITY));
        for &(commit, _) in git.iter() {
            commits.push(Commit::new(commit));
        }
        Ok(StoreSources { lock, plan, place, records, open, views, dirs, commits })
    }

    /// The store, as handed in.
    pub fn records(&self) -> &R {
        &self.records
    }

    /// Seeds the located directory of locked package `id` inside its pack (e.g. from a discovery
    /// session that already laid out its git commit workspace) so [`Self::files`] returns it
    /// without re-running `Layout`.
    pub fn seed_dir(&mut self, id: LockId, dir: &str) {
        if let Some(slot) = self.dirs.as_mut_slice().get_mut(id.index()) {
            *slot = Some(String::from(dir));
        }
    }

    /// Every non-empty located package directory discovered so far (git workspace subdirectories),
    /// as `(LockId, &str)`.
    pub fn located_git_dirs(&self) -> impl Iterator<Item = (LockId, &str)> {
        // Construction checked the package count before allocating dirs.
        self.dirs
            .iter()
            .zip(0..u32::MAX)
            .filter_map(|(dir, i)| dir.as_deref().filter(|d| !d.is_empty()).map(|d| (LockId(i), d)))
    }

    /// The facts of locked package `id`, from its record.
    pub fn package(&mut self, id: LockId) -> Result<Package, SourceError> {
        let StoreSources { lock, plan, place, records, open, views, dirs, commits, .. } = self;
        let opened =
            open_view_inner(lock, plan, place.as_slice(), records, open, views.as_mut_slice(), id)?;
        locate_inner(opened, plan, dirs.as_mut_slice(), commits, id).map(|(_, package, _)| package)
    }

    /// As [`Self::package`], reading any not-yet-opened pack record from `records` instead of the
    /// stored `R` (for stateful multi-wave discovery sessions).
    pub fn package_with<R2: Records<'b>>(
        &mut self,
        id: LockId,
        records: &mut R2,
    ) -> Result<Package, SourceError> {
        let StoreSources { lock, plan, place, open, views, dirs, commits, .. } = self;
        let opened =
            open_view_inner(lock, plan, place.as_slice(), records, open, views.as_mut_slice(), id)?;
        locate_inner(opened, plan, dirs.as_mut_slice(), commits, id).map(|(_, package, _)| package)
    }

    /// Where locked package `id`'s files are: its record, opened, and the package's directory
    /// in it (`""` for a crate; a git package's directory in its commit, as [`Self::package`]
    /// found it). What a runner serves as the package's sources.
    pub fn files(&mut self, id: LockId) -> Result<(PackView<'b>, String), SourceError> {
        let StoreSources { lock, plan, place, records, open, views, dirs, commits, .. } = self;
        let opened =
            open_view_inner(lock, plan, place.as_slice(), records, open, views.as_mut_slice(), id)?;
        let (at, view, p) = opened;
        // Fast path: directory already located (by an earlier `package`/`files` call or seeded
        // from the unit-graph discovery session) — skip re-parsing `Cargo.toml` and `Layout`.
        if let Some(Some(dir)) = dirs.get(id.index()) {
            return Ok((view, String::from(dir.as_str())));
        }
        // Fast path for crates.io archives: a `.crate` pack always has its package at `""`.
        // Verify `Cargo.toml` exists in the pack index without re-running full manifest layout.
        if matches!(plan.units.get(at), Some(plan::Unit::Crate { .. })) {
            if view.find_entry("Cargo.toml").is_some() {
                if let Some(slot) = dirs.as_mut_slice().get_mut(id.index()) {
                    *slot = Some(String::new());
                }
                return Ok((view, String::new()));
            }
            return Err(SourceError::NoManifest {
                package: String::from(p.name.as_str()),
                version: version_text(p),
            });
        }
        locate_inner(opened, plan, dirs.as_mut_slice(), commits, id)
            .map(|(view, _, dir)| (view, dir))
    }
}

/// Resolves `id`'s plan unit and opens (or reuses) its [`PackView`].
#[expect(
    clippy::too_many_arguments,
    reason = "internal split-borrow helper shared by package, package_with, and files"
)]
fn open_view_inner<'l, 'b, R: Records<'b>>(
    lock: &'l Lock,
    plan: &plan::Plan<'l>,
    place: &[Where],
    records: &mut R,
    open: &Open<'b>,
    views: &mut [Option<PackView<'b>>],
    id: LockId,
) -> Result<(usize, PackView<'b>, &'l LockPackage), SourceError> {
    let (p, location) =
        lock.get_package(id).zip(place.get(id.index())).ok_or_else(|| SourceError::Plan {
            why: alloc::fmt::format(core::format_args!("invalid lock ID {}", id.0)),
        })?;
    let version = version_text(p);
    let at = match *location {
        Where::Path => {
            return Err(SourceError::PathNotLaidOut {
                package: String::from(p.name.as_str()),
                version,
            });
        }
        Where::Skipped(at) => {
            let why = match plan.skipped.get(usize::try_from(at).unwrap_or(usize::MAX)) {
                Some(skip) => alloc::format!("{skip}"),
                None => String::from("skipped"),
            };
            return Err(SourceError::NotFetchable {
                package: String::from(p.name.as_str()),
                version,
                why,
            });
        }
        Where::Unit(at) => usize::try_from(at).unwrap_or(usize::MAX),
    };
    let Some(unit) = plan.units.get(at) else {
        return Err(SourceError::NoManifest { package: String::from(p.name.as_str()), version });
    };
    // A record is mapped and opened once (a git commit's serves all its packages).
    let view = match views.get(at).copied().flatten() {
        Some(view) => view,
        None => {
            let source = unit.source();
            let Some(bytes) = records.record(&source) else {
                return Err(SourceError::NotFetched {
                    package: String::from(p.name.as_str()),
                    version,
                    source: String::from(p.source_text.as_str()),
                    key: source.key().0,
                });
            };
            let view = (open)(&source, bytes).map_err(|why| SourceError::Refused {
                package: String::from(p.name.as_str()),
                version,
                why,
            })?;
            if let Some(slot) = views.get_mut(at) {
                *slot = Some(view);
            }
            view
        }
    };
    Ok((at, view, p))
}

/// Resolve the package in the same record that passed the directory fast paths.
fn locate_inner<'l, 'b>(
    opened: (usize, PackView<'b>, &'l LockPackage),
    plan: &plan::Plan<'l>,
    dirs: &mut [Option<String>],
    commits: &mut Vec<Commit>,
    id: LockId,
) -> Result<(PackView<'b>, Package, String), SourceError> {
    let (at, view, p) = opened;
    let name = p.name.as_str();
    let version = version_text(p);
    match plan.units.get(at) {
        Some(plan::Unit::Crate { .. }) => {
            let units = lay_out(&view, "", name, &version)?;
            match units.members.iter().find(|m| {
                m.dir.is_empty() && m.name.as_str() == name && member_version(m) == version.as_str()
            }) {
                Some(member) => {
                    if let Some(slot) = dirs.get_mut(id.index()) {
                        *slot = Some(String::from(member.dir.as_str()));
                    }
                    Ok((view, Package::from_member(member), String::from(member.dir.as_str())))
                }
                None => {
                    Err(SourceError::NoManifest { package: String::from(p.name.as_str()), version })
                }
            }
        }
        Some(plan::Unit::Git { commit, .. }) => {
            let at = commits.as_slice().binary_search_by_key(commit, |c| c.commit).map_err(
                |position| SourceError::Plan {
                    why: alloc::fmt::format(core::format_args!(
                        "{name}: source index omitted Git commit {commit} at position {position}"
                    )),
                },
            )?;
            let state = commits.get_mut(at).ok_or_else(|| SourceError::Plan {
                why: alloc::fmt::format(core::format_args!(
                    "{name}: invalid source index for Git commit {commit}"
                )),
            })?;
            let (package, dir) = git_package(state, &view, name, &version)?;
            if let Some(slot) = dirs.get_mut(id.index()) {
                *slot = Some(String::from(dir.as_str()));
            }
            Ok((view, package, dir))
        }
        None => Err(SourceError::NoManifest { package: String::from(p.name.as_str()), version }),
    }
}

/// Prefer the root workspace, then require one matching directory in the scan.
fn git_package(
    c: &mut Commit,
    view: &PackView<'_>,
    name: &str,
    version: &String,
) -> Result<(Package, String), SourceError> {
    if c.root.is_none() {
        let mut root = BTreeMap::new();
        if view.find_entry("Cargo.toml").is_some() {
            for member in lay_out(view, "", name, version)?.members {
                root.insert(member.name.clone(), member);
            }
        }
        c.root = Some(root);
    }
    let root = c.root.as_ref().and_then(|members| members.get(name));
    if let Some(member) = root {
        if member_version(member) == version.as_str() {
            return Ok((Package::from_member(member), member.dir.clone()));
        }
    }
    if c.scan.is_none() {
        let mut entries = Some({ scan(view, name, version) }?);
        core::mem::swap(&mut c.scan, &mut entries);
    }
    let invalid_scan = || SourceError::Plan {
        why: alloc::fmt::format(core::format_args!(
            "{name} {version}: inconsistent Git manifest index"
        )),
    };
    let scanned = c.scan.as_ref().ok_or_else(invalid_scan)?.as_slice();
    let index = c.by_name.entry(String::from(name)).or_insert_with(|| NestedVersions {
        next: scanned.partition_point(|(n, _)| n.as_str() < name),
        positions: BTreeMap::new(),
    });
    // Stop at the second match before attempting a later, possibly broken layout.
    // A different version resumes at the next directory. Only an exhausted name
    // range can establish that a match is unique or absent.
    while !matches!(index.positions.get(version.as_str()), Some((_, Some(_)))) {
        let Some((n, d)) = scanned.get(index.next) else { break };
        if n.as_str() != name {
            break;
        }
        if !root.is_some_and(|m| m.dir.as_str() == d.as_str()) {
            if !c.nested.contains_key(d.as_str()) {
                for member in lay_out(view, d, name, version)?.members {
                    // Keep the facts that established an already indexed version.
                    c.nested.entry(member.dir.clone()).or_insert(member);
                }
            }
            if let Some(member) = c.nested.get(d.as_str()).filter(|m| m.name.as_str() == name) {
                let slots = index
                    .positions
                    .entry(String::from(member_version(member)))
                    .or_insert((index.next, None));
                if slots.0 != index.next && slots.1.is_none() {
                    slots.1 = Some(index.next);
                }
            }
        }
        index.next += 1;
    }
    let directory = |at: usize| scanned.get(at).map(|(_, dir)| dir).ok_or_else(invalid_scan);
    let first = match index.positions.get(version.as_str()) {
        Some(&(first, Some(second))) => {
            return Err(SourceError::TwoInCommit {
                package: String::from(name),
                version: version.clone(),
                first: directory(first)?.clone(),
                second: directory(second)?.clone(),
            });
        }
        Some(&(first, None)) => first,
        None => {
            return Err(SourceError::NoManifest {
                package: String::from(name),
                version: version.clone(),
            });
        }
    };
    let member = c.nested.get(directory(first)?.as_str()).ok_or_else(invalid_scan)?;
    Ok((Package::from_member(member), member.dir.clone()))
}

/// A member's version as cargo reads it: `0.0.0` when none is written.
fn member_version<'m>(m: &'m blaze_manifest::layout::Member) -> &'m str {
    m.version.as_ref().map_or("0.0.0", |v| v.as_str())
}

/// Both the commit scan and the layout read the original manifest bytes.
fn manifest_text<'b>(bytes: &'b [u8], package: &str, path: &str) -> Result<&'b str, SourceError> {
    core::str::from_utf8(bytes).map_err(|error| SourceError::ManifestEncoding {
        package: String::from(package),
        path: String::from(path),
        error,
    })
}

/// Every `(package.name, directory)` of a commit's record, sorted. A manifest that does not
/// parse names no package here (cargo skips a nested manifest it cannot read the same way); a
/// package that lives only in one is then [`SourceError::NoManifest`], never guessed.
fn scan(
    view: &PackView<'_>,
    package: &str,
    version: &String,
) -> Result<Vec<(String, String)>, SourceError> {
    let mut out: Vec<(String, String)> = Vec::new();
    for entry in view.entries() {
        if entry.mode == Mode::Submodule {
            continue;
        }
        let dir = match entry.path {
            "Cargo.toml" => "",
            path => match path.strip_suffix("/Cargo.toml") {
                Some(dir) => dir,
                None => continue,
            },
        };
        let bytes = entry.read_in().map_err(|why| SourceError::Refused {
            package: String::from(package),
            version: String::from(version.as_str()),
            why,
        })?;
        let text = manifest_text(bytes.as_slice(), package, entry.path)?;
        // A nested malformed manifest does not declare a package in this commit.
        let Ok(manifest) = toml::from_str::<toml::Value>(text) else {
            continue;
        };
        let Some(name) =
            manifest.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str())
        else {
            continue;
        };
        out.push((String::from(name), String::from(dir)));
    }
    out.as_mut_slice()
        .sort_unstable_by(|a, b| (a.0.as_str(), a.1.as_str()).cmp(&(b.0.as_str(), b.1.as_str())));
    Ok(out)
}

/// The layout of the record's files, started at `start` (the record's root is the anchor).
fn lay_out(
    view: &PackView<'_>,
    start: &str,
    package: &str,
    version: &String,
) -> Result<Units, SourceError> {
    let refused = |error| SourceError::Layout {
        package: String::from(package),
        version: version.clone(),
        error,
    };
    let mut reader = Layout::new(start).map_err(refused)?;
    for _ in 0..LAYOUT_PASSES {
        let needs = match reader.pass().map_err(refused)? {
            LayoutPass::Done(units) => return Ok(units),
            LayoutPass::Need(needs) => needs,
        };
        for need in needs.iter() {
            match need {
                Need::Manifest(path) => {
                    let loaded = view.read(path).map_err(|why| SourceError::Refused {
                        package: String::from(package),
                        version: String::from(version.as_str()),
                        why,
                    })?;
                    let text = match loaded.as_ref() {
                        Some(file) => {
                            Some(manifest_text(file.bytes.as_slice(), package, path.as_str())?)
                        }
                        None => None,
                    };
                    reader.manifest(path, text).map_err(refused)?;
                }
                Need::Listing(dir) => {
                    let entries = { listing(view, dir) }.map_err(|why| SourceError::Refused {
                        package: String::from(package),
                        version: String::from(version.as_str()),
                        why,
                    })?;
                    reader.listing(dir, entries.as_ref().map(Vec::as_slice));
                }
            }
        }
    }
    Err(SourceError::LayoutPasses { package: String::from(package), version: version.clone() })
}

/// The entries of directory `dir` of a record (`""` is its root): the first path segment after
/// `dir/` of each file under it. Files are sorted by path, so the files under one entry are
/// together; `None` when no file is under `dir`.
fn listing<'v>(view: &PackView<'v>, dir: &str) -> Result<Option<Vec<Entry<'v>>>, PackRefused> {
    if !dir.is_empty() {
        if let Some(sub) = view.submodule_covering(dir) {
            return Err(PackRefused::Submodule {
                path: Cut::of(dir.as_bytes()),
                submodule: Cut::of(sub.path.as_bytes()),
                commit: sub.submodule_commit().unwrap_or([0; 20]),
            });
        }
    }
    // Compare against dir + "/" without allocating a temporary string.
    // The root has an empty prefix and therefore starts at the first file.
    let (mut lo, mut hi) = (0usize, view.len());
    while !dir.is_empty() && lo < hi {
        let mid = lo + (hi - lo) / 2;
        let path = view.entry(mid).path;
        let before = match path.strip_prefix(dir) {
            Some(suffix) => suffix < "/",
            None => path < dir,
        };
        match before {
            true => lo = mid + 1,
            false => hi = mid,
        }
    }
    let mut entries: Vec<Entry<'v>> = Vec::new();
    for at in lo..view.len() {
        let entry = view.entry(at);
        let rest = if dir.is_empty() {
            entry.path
        } else {
            let Some(rest) =
                entry.path.strip_prefix(dir).and_then(|suffix| suffix.strip_prefix('/'))
            else {
                break;
            };
            rest
        };
        let (name, is_dir) = match rest.split_once('/') {
            Some((name, _)) => (name, true),
            None => (rest, entry.mode == Mode::Submodule),
        };
        if entries.as_slice().last().is_some_and(|e| e.name == name) {
            continue;
        }
        entries.push(Entry { name, is_dir });
    }
    Ok(match entries.is_empty() && !dir.is_empty() {
        true => None,
        false => Some(entries),
    })
}

pub(crate) fn version_text(package: &LockPackage) -> String {
    alloc::fmt::format(core::format_args!("{}", package.version))
}

#[test]
fn manifest_encoding_keeps_the_failure_offset_and_path() {
    let result = manifest_text(b"ok\xff", "shared", "a/Cargo.toml");
    assert!(matches!(result, Err(SourceError::ManifestEncoding { package, path, error })
        if package.as_str() == "shared" && path.as_str() == "a/Cargo.toml" && error.valid_up_to() == 2));
}

#[test]
fn sha256_lock_is_resolvable_but_not_a_sha1_pack_key() {
    let lock = crate::must_ok(
        Lock::read(
            br#"
[[package]]
name = "sha1"
version = "1.0.0"
source = "git+https://host/repo#0123456789abcdef0123456789abcdef01234567"
[[package]]
name = "sha256"
version = "1.0.0"
source = "git+https://host/repo#0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
"#,
        ),
        "both Git object formats are valid lock sources",
    );
    let sources = StoreSources::new(&lock, ExternalRecords, PackView::open_source);
    assert!(
        matches!(sources, Err(SourceError::Plan { why }) if why.contains("SHA-256") && why.contains("sha256"))
    );
}

#[test]
fn skipped_git_source_cannot_borrow_a_planned_commit() {
    let lock = crate::must_ok(
        Lock::read(
            br#"
version = 3
[[package]]
name = "shared"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
[[package]]
name = "shared"
version = "1.0.0"
source = "git+http://host/repo#0123456789abcdef0123456789abcdef01234567"
[[package]]
name = "shared"
version = "1.0.0"
source = "git+https://host/repo#0123456789abcdef0123456789abcdef01234567"
"#,
        ),
        "lock",
    );
    let mut sources =
        crate::must_ok(StoreSources::new(&lock, ExternalRecords, PackView::open_source), "plan");
    assert!(
        matches!(sources.package(LockId(0)), Err(SourceError::NotFetchable { why, .. }) if why.contains("checksum"))
    );
    assert!(
        matches!(sources.files(LockId(1)), Err(SourceError::NotFetchable { why, .. }) if why.contains("http://host/repo"))
    );
    assert!(matches!(sources.package(LockId(2)), Err(SourceError::NotFetched { .. })));
}

#[test]
fn git_versions_resume_after_an_ambiguous_directory_pair() {
    use blaze_pack::pack::{Builder, Kind, Limits};

    let limits = Limits { most_files: 16, most_bytes: 1 << 16, most_path: 128 };
    let mut pack = crate::must_ok(Builder::new(Kind::Git, [0; 32], limits, 0), "git pack");
    for (prefix, major) in [("", 1), ("z/", 3), ("b/", 2), ("a/", 2), ("c/", 1)] {
        let manifest = alloc::fmt::format(format_args!(
            "[package]\nname = \"shared\"\nversion = \"{major}.0.0\"\n"
        ));
        crate::must_ok(
            pack.file(
                &alloc::fmt::format(format_args!("{prefix}Cargo.toml")),
                Mode::File,
                manifest.as_bytes(),
            ),
            "manifest",
        );
        crate::must_ok(
            pack.file(&alloc::fmt::format(format_args!("{prefix}src/lib.rs")), Mode::File, b""),
            "library",
        );
    }
    let bytes = crate::must_ok(pack.finish(), "record");
    let view = crate::must_ok(PackView::open(&bytes), "verified record");
    let mut commit = Commit::new(Oid([0; 20]));
    for _ in 0..2 {
        let duplicate = git_package(&mut commit, &view, "shared", &String::from("2.0.0"));
        assert!(
            matches!(duplicate, Err(SourceError::TwoInCommit { first, second, .. }) if first.as_str() == "a" && second.as_str() == "b")
        );
        let (_, dir) = crate::must_ok(
            git_package(&mut commit, &view, "shared", &String::from("3.0.0")),
            "unique nested package",
        );
        assert_eq!(dir.as_str(), "z");
        let (_, root) = crate::must_ok(
            git_package(&mut commit, &view, "shared", &String::from("1.0.0")),
            "root wins",
        );
        assert!(root.is_empty());
    }
}
