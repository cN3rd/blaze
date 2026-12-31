//! The units task (drive.md, "Units"): the workspace's layout, read once per request by
//! blaze-manifest's sans-IO `Layout` ([`lay`]) when what it read last moved (or on a cold run, or
//! when a units record must be made), each manifest it asks for and each directory it lists a
//! row of the leaf table (sweep.rs). The root's units list each member's manifest as a part at
//! `Locate::Source`, the digest of that member's share (its parts and findings), so an edit of
//! one member's manifest re-makes that member's units and no other's; a member's units list its
//! crate roots (`Locate::File` in the package's edition, each with its path) and the units of
//! each workspace member it depends on (normal and build dependencies, at the root's
//! `Locate::Source` for that member: `run`'s closure follows them, blaze-drive run_scope.rs),
//! and each dependency not built yet is a finding on its key. A manifest the layout refuses is a finding
//! on the line it names, never a refusal of the whole workspace.

use blaze_drive::{Locate, Name, Part, Task, WireError, WireWhy};
pub(crate) use blaze_driver::edition::syntax_of;
pub(crate) use blaze_driver::package_selectors::{all_selectors_simple, package_selector_matches};
use blaze_ids::ContentId;
use blaze_manifest::layout::{self, Entry, Layout, LayoutError, Need, Pass, Source, Span};
use blaze_unit_graph::{UnitKind, implicit};
use std::{borrow::Cow, path::Path};

use crate::CliError;
use crate::sweep::{self, Rows, Stamps};
use crate::work::{Did, Record, parts_out};

/// The finding number of what the layout refuses in a manifest, on the line it names. Its one
/// argument is the refusal.
pub(crate) const UNREAD: u16 = 3;
/// The finding number of a member's integration test, example or bench the layout refused
/// (blaze-manifest `Member::refused_targets`): on its table's line, the target left out and the
/// rest of the workspace checked. Its arguments: the kind's table name (`test`, `example`,
/// `bench`), the target's name, the package's name and the rule that refused it.
pub(crate) const TARGET_REFUSED: u16 = 15;
/// The workspace's manifest and lock, at its root.
const MANIFEST: &str = "Cargo.toml";
const LOCK: &str = "Cargo.lock";

type ScopeStr = String;
type ScopeList = std::vec::Vec<ScopeStr>;

struct ActiveCliScope {
    manifest_path: Option<ScopeStr>,
    packages: Option<ScopeList>,
    include_tests: bool,
    cargo_lock: Option<bool>,
}

impl ActiveCliScope {
    const fn new() -> Self {
        Self { manifest_path: None, packages: None, include_tests: true, cargo_lock: None }
    }
}

std::thread_local! {
    static ACTIVE_CLI_SCOPE: core::cell::RefCell<ActiveCliScope> = const { core::cell::RefCell::new(ActiveCliScope::new()) };
}

/// Lock generation is a command-boundary effect, not part of reading a layout.
/// In particular a layout probe may contain dependencies Cargo cannot resolve.
pub(crate) struct CargoLockGuard(Option<bool>);

impl CargoLockGuard {
    pub(crate) fn enter(offline: bool) -> Self {
        Self(
            ACTIVE_CLI_SCOPE
                .with(|cell| core::mem::replace(&mut cell.borrow_mut().cargo_lock, Some(offline))),
        )
    }
}

impl Drop for CargoLockGuard {
    fn drop(&mut self) {
        ACTIVE_CLI_SCOPE.with(|cell| cell.borrow_mut().cargo_lock = self.0);
    }
}

/// RAII guard binding `--manifest-path` for the duration of a single CLI command on the current
/// thread, restoring the previous value on drop (including early return or panic).
pub(crate) struct ActiveManifestGuard {
    prev: Option<ScopeStr>,
}

impl ActiveManifestGuard {
    pub(crate) fn enter(manifest_path: Option<&str>) -> Self {
        let next = manifest_path.map(str::to_owned);
        let prev = ACTIVE_CLI_SCOPE
            .with(|cell| core::mem::replace(&mut cell.borrow_mut().manifest_path, next));
        Self { prev }
    }
}

impl Drop for ActiveManifestGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_CLI_SCOPE.with(|cell| cell.borrow_mut().manifest_path = prev);
    }
}

/// Returns the active command's `--manifest-path`, if set.
pub(crate) fn active_manifest_path() -> Option<String> {
    ACTIVE_CLI_SCOPE.with(|cell| cell.borrow().manifest_path.clone())
}

/// Active root manifest path relative to the checkout anchor: [`active_manifest_path`] when
/// anchored above a nested/widened workspace (e.g. `"verify-worker/Cargo.toml"`), else `"Cargo.toml"`.
pub(crate) fn active_root_manifest() -> Cow<'static, str> {
    active_manifest_path().map_or(Cow::Borrowed(MANIFEST), Cow::Owned)
}

/// Active `Cargo.lock` path relative to the checkout anchor, matching [`active_root_manifest`].
pub(crate) fn active_lock_path() -> Cow<'static, str> {
    ACTIVE_CLI_SCOPE.with(|cell| {
        match cell.borrow().manifest_path.as_deref().and_then(|path| path.strip_suffix(MANIFEST)) {
            Some(prefix) if !prefix.is_empty() => Cow::Owned(format!("{prefix}{LOCK}")),
            _ => Cow::Borrowed(LOCK),
        }
    })
}

/// RAII guard binding explicit `-p` / `--package` selections (and whether dev-dependencies /
/// test targets are active) for the duration of a single CLI command or scoped check on the
/// current thread, restoring the previous selection on drop.
pub(crate) struct ActivePackagesGuard {
    prev: Option<ScopeList>,
    prev_include_tests: bool,
}

impl ActivePackagesGuard {
    pub(crate) fn enter(packages: &[&str]) -> Self {
        Self::enter_with_tests(packages, true)
    }

    pub(crate) fn enter_with_tests(packages: &[&str], include_tests: bool) -> Self {
        let next = if packages.is_empty() {
            None
        } else {
            let mut list = std::vec::Vec::with_capacity(packages.len());
            for s in packages {
                list.push(String::from(*s));
            }
            Some(list)
        };
        let (prev, prev_include_tests) = ACTIVE_CLI_SCOPE.with(|cell| {
            let mut borrowed = cell.borrow_mut();
            let prev = core::mem::replace(&mut borrowed.packages, next);
            let prev_include_tests = core::mem::replace(&mut borrowed.include_tests, include_tests);
            (prev, prev_include_tests)
        });
        Self { prev, prev_include_tests }
    }
}

impl Drop for ActivePackagesGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        let prev_include_tests = self.prev_include_tests;
        ACTIVE_CLI_SCOPE.with(|cell| {
            let mut borrowed = cell.borrow_mut();
            borrowed.packages = prev;
            borrowed.include_tests = prev_include_tests;
        });
    }
}

/// Whether the active command includes test targets and selected roots' `[dev-dependencies]`
/// (`true` for `blaze check` / `blaze test`, `false` for `blaze build` / `blaze run`).
pub(crate) fn active_include_tests() -> bool {
    ACTIVE_CLI_SCOPE.with(|cell| cell.borrow().include_tests)
}

/// Returns the active command's `-p` / `--package` selections, empty when
/// the whole workspace is selected.
pub(crate) fn active_packages() -> Vec<String> {
    ACTIVE_CLI_SCOPE.with(|cell| cell.borrow().packages.clone().unwrap_or_default())
}

/// Normalizes a `--manifest-path` CLI argument to its anchor-relative start directory
/// (e.g. `"Cargo.toml"` / `"./Cargo.toml"` -> `""`, `"apps/Cargo.toml"` / `"./apps/Cargo.toml"` -> `"apps"`).
/// Refuses empty, rooted (`/..`), parent-escaping (`..`), or non-`Cargo.toml` paths by name (Rule 3).
pub(crate) fn manifest_start_dir(manifest_path: &str) -> Result<String, CliError> {
    if manifest_path.is_empty() {
        return Err(CliError::Usage("--manifest-path requires a path to a `Cargo.toml` file"));
    }
    if manifest_path.starts_with('/') {
        return Err(CliError::Usage(
            "--manifest-path must be relative to the checkout root (no leading `/`)",
        ));
    }
    let mut parts = Vec::new();
    for part in manifest_path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(CliError::Usage(
                "--manifest-path cannot contain `..` (must stay beneath the checkout root)",
            ));
        }
        parts.push(part);
    }
    if parts.last().copied() != Some("Cargo.toml") {
        return Err(CliError::Usage("--manifest-path must name a `Cargo.toml` file"));
    }
    parts.pop();
    Ok(parts.join("/"))
}

/// The anchor-relative lockfile path for a workspace rooted at `root_dir` (`""` -> `"Cargo.lock"`,
/// `"apps"` -> `"apps/Cargo.lock"`).
pub(crate) fn lock_path_for(root_dir: &str) -> Cow<'static, str> {
    if root_dir.is_empty() {
        return Cow::Borrowed(LOCK);
    }
    Cow::Owned(format!("{root_dir}/{LOCK}"))
}

/// Parent directory of a manifest path returned by `Layout` (`"Cargo.toml"` -> `""`,
/// `"apps/Cargo.toml"` -> `"apps"`).
fn manifest_parent(path: &str) -> &str {
    match path.strip_suffix("Cargo.toml") {
        Some("") => "",
        Some(dir) => dir.strip_suffix('/').unwrap_or(dir),
        None => "",
    }
}

/// Changes to the unit output encoding must change this domain.
const UNITS_OUT_DOMAIN: &str = "blaze-cli units out 11";
const MEMBER_SOURCE_DOMAIN: &str = "blaze-cli member source 1";
/// Passes the layout may ask for: the depth of its search (root, globs, path dependencies,
/// target directories), far under this on any workspace (rule 18).
const MOST_PASSES: usize = 64;

/// A row in the packed workspace's member directory, in manifest-name order.
#[derive(Clone, Copy)]
pub(crate) struct MemberIdx(usize);

/// The workspace root's Units payload. The directory holds each member's subject, exact
/// early-cutoff digest, and cumulative byte end in the adjoining slab of listed records.
#[derive(Clone, Copy)]
pub(crate) struct WorkspaceUnits<'a> {
    directory: &'a [u8],
    slab: &'a [u8],
}

impl<'a> WorkspaceUnits<'a> {
    const MAGIC: [u8; 4] = *b"BWU1";
    const ROW: usize = 68;

    fn pack(members: &[(Name, Record)], source: ContentId) -> Result<Vec<u8>, CliError> {
        let overflow =
            || CliError::Text { what: "the packed workspace units exceed the record's size limit" };
        let count = u32::try_from(members.len()).map_err(|_| overflow())?;
        let directory_end = Self::directory_end(members.len()).ok_or_else(overflow)?;
        let mut order = Vec::with_capacity(members.len());
        order.extend(members.iter());
        order.sort_unstable_by_key(|(name, _)| *name);
        if order.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(CliError::Text {
                what: "the packed workspace units list a member manifest twice",
            });
        }
        let mut bytes = Vec::with_capacity(directory_end);
        bytes.extend_from_slice(&Self::MAGIC);
        bytes.extend_from_slice(&count.to_le_bytes());
        bytes.resize(directory_end, 0);
        let mut findings = Vec::new();
        for (i, (name, made)) in order.iter().copied().enumerate() {
            findings.clear();
            for &(rule, start, end, at, to) in made.findings.iter() {
                let message = made
                    .messages
                    .get(at..to)
                    .ok_or_else(|| CliError::Text { what: "invalid member finding span" })?;
                findings.push(blaze_drive::Finding { rule, start, end, message });
            }
            let listed =
                blaze_drive::record::Listed { parts: &made.parts, paths: &[], findings: &findings };
            let record = blaze_drive::record::write_listed(
                *name,
                source,
                made.out,
                &made.reads,
                &listed,
                made.payload_bytes()?,
            );
            bytes.extend_from_slice(record.try_as_slice().map_err(CliError::RecordEncode)?);
            let end = u32::try_from(bytes.len() - directory_end).map_err(|_| overflow())?;
            let row =
                bytes.get_mut(8 + i * Self::ROW..8 + (i + 1) * Self::ROW).ok_or_else(overflow)?;
            row[..32].copy_from_slice(&name.subject.0);
            row[32..64].copy_from_slice(&made.out.0);
            row[64..].copy_from_slice(&end.to_le_bytes());
        }
        Ok(bytes)
    }

    fn directory_end(count: usize) -> Option<usize> {
        count.checked_mul(Self::ROW)?.checked_add(8)
    }

    fn error(at: usize, why: WireWhy) -> WireError {
        WireError { what: "workspace units", at: u32::try_from(at).unwrap_or(u32::MAX), why }
    }

    pub(crate) fn open(bytes: &'a [u8]) -> Result<Self, WireError> {
        if bytes.get(..4) != Some(&Self::MAGIC) {
            return Err(Self::error(0, WireWhy::Magic));
        }
        let count = bytes.get(4..8).ok_or_else(|| Self::error(4, WireWhy::Short))?;
        let count =
            u32::from_le_bytes(count.try_into().map_err(|_| Self::error(4, WireWhy::Short))?);
        let end = Self::directory_end(usize::try_from(count).unwrap_or(usize::MAX))
            .filter(|&end| end <= bytes.len())
            .ok_or_else(|| Self::error(4, WireWhy::Count(count)))?;
        let packed = Self { directory: &bytes[8..end], slab: &bytes[end..] };
        let mut prev_subject = None;
        let mut prev_end = 0;
        for (i, row) in packed.directory.chunks_exact(Self::ROW).enumerate() {
            let subject = &row[..32];
            if prev_subject.map_or(false, |prev| prev >= subject) {
                return Err(Self::error(8 + i * Self::ROW, WireWhy::Unsorted));
            }
            let to = Self::end(row)?;
            if to <= prev_end || to > packed.slab.len() {
                return Err(Self::error(8 + i * Self::ROW + 64, WireWhy::Short));
            }
            prev_subject = Some(subject);
            prev_end = to;
        }
        if prev_end != packed.slab.len() {
            return Err(Self::error(end + prev_end, WireWhy::Trailing));
        }
        Ok(packed)
    }

    fn len(self) -> usize {
        self.directory.len() / Self::ROW
    }

    fn row(self, idx: MemberIdx) -> Option<&'a [u8]> {
        let start = idx.0.checked_mul(Self::ROW)?;
        self.directory.get(start..start.checked_add(Self::ROW)?)
    }

    fn end(row: &[u8]) -> Result<usize, WireError> {
        let bytes = row
            .get(64..)
            .and_then(|end| end.try_into().ok())
            .ok_or_else(|| Self::error(64, WireWhy::Short))?;
        Ok(usize::try_from(u32::from_le_bytes(bytes)).unwrap_or(usize::MAX))
    }

    pub(crate) fn index(self, name: Name) -> Option<MemberIdx> {
        if name.kind != blaze_drive::Kind::Units {
            return None;
        }
        let mut lo = 0;
        let mut hi = self.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match self.row(MemberIdx(mid))?.get(..32)?.cmp(&name.subject.0) {
                core::cmp::Ordering::Less => lo = mid + 1,
                core::cmp::Ordering::Greater => hi = mid,
                core::cmp::Ordering::Equal => return Some(MemberIdx(mid)),
            }
        }
        None
    }

    pub(crate) fn out(self, idx: MemberIdx) -> Result<ContentId, WireError> {
        let digest = self
            .row(idx)
            .and_then(|row| row.get(32..64))
            .ok_or_else(|| Self::error(32, WireWhy::Short))?;
        Ok(ContentId(digest.try_into().map_err(|_| Self::error(32, WireWhy::Short))?))
    }

    pub(crate) fn member(
        self,
        idx: MemberIdx,
    ) -> Result<blaze_drive::record::WholeView<'a>, WireError> {
        let row = self.row(idx).ok_or_else(|| Self::error(8, WireWhy::Short))?;
        let start = match idx.0.checked_sub(1) {
            Some(prev) => {
                Self::end(self.row(MemberIdx(prev)).ok_or_else(|| Self::error(8, WireWhy::Short))?)?
            }
            None => 0,
        };
        let bytes = self
            .slab
            .get(start..Self::end(row)?)
            .ok_or_else(|| Self::error(start, WireWhy::Short))?;
        let member = blaze_drive::record::open(bytes)?;
        match member {
            blaze_drive::record::Stored::Whole(member)
                if member.name.kind == blaze_drive::Kind::Units
                    && member.name.subject.0 == row[..32]
                    && member.out == self.out(idx)? =>
            {
                Ok(member)
            }
            blaze_drive::record::Stored::Whole(_) | blaze_drive::record::Stored::Shape(_) => {
                Err(Self::error(start, WireWhy::Magic))
            }
        }
    }
}

/// The layout's answer, as the units records it makes: the root's, and each member's by its
/// manifest's units name.
pub(crate) struct Laid<'f> {
    pub(crate) root: Record,
    pub(crate) members: std::vec::Vec<(Name, Record)>,
    /// Each non-member checkout path package's crate root path (checkout-relative) and source
    /// edition byte, from `[patch.*]` and excluded/transitive path dependencies: used to outline
    /// reached non-member checkout crates as sweep leaves without checking them as members.
    pub(crate) path_roots: std::vec::Vec<(String, u8)>,
    /// The workspace's `Cargo.lock` planned (fetch.rs): `None` when there is none, or when it
    /// is refused (then a [`crate::fetch::LOCK_UNREAD`] finding on the root's units).
    pub(crate) lock: Option<crate::fetch::Lockfile<'f>>,
    /// The members matched to the lock (graph.rs): `None` with no lock, or when the match is
    /// refused (then a [`crate::fetch::LOCK_UNREAD`] finding on the root's units).
    pub(crate) parts: Option<crate::graph::Parts>,
    /// The `UnitGraph` job, made from `parts` once the units' source is known (main.rs).
    pub(crate) graph: Option<crate::graph::Graph<'f>>,
    /// The `rustflags` of the checkout's cargo config (graph.rs `rustflags_config`), each file a
    /// row the layout read: what `graph::target_of` gives the units' cfg.
    pub(crate) rustflags: blaze_manifest::rustflags::RustflagsConfig,
    /// Candidate declared dependencies of each workspace member, for unused-dependency detection
    /// (unused_deps.rs).
    pub(crate) member_deps: std::vec::Vec<crate::unused_deps::MemberDeps>,
    /// Sorted manifest [`Name`]s of workspace members reachable from the active `-p` / `--package`
    /// selection (`None` when the whole workspace is in scope): guarantees scoped file-walk
    /// pruning even when `UnitGraph` construction is unavailable (e.g. `LOCK_UNREAD`).
    pub(crate) selected_members: Option<std::vec::Vec<Name>>,
}

impl Laid<'_> {}

/// Read the workspace's layout from the checkout's root: every manifest and listing it asks for
/// is pushed onto `rows`.
pub(crate) fn lay<'f>(
    root: &Path,
    stamps: &impl Stamps,
    rows: &mut Rows,
    // The toolchain the command opens, given by `main`: in the units' output (rule 75).
    toolchain: blaze_toolchain::ToolchainId,
    locks: &'f crate::fetch::FetchStorage,
) -> Result<Laid<'f>, CliError> {
    let manifest_path = active_manifest_path();
    lay_with_manifest(root, stamps, rows, toolchain, locks, manifest_path.as_deref())
}

/// Read the workspace's layout from the checkout's root, starting at `manifest_path` when given
/// (e.g. `Some("apps/Cargo.toml")` anchors `Layout` at `.` with `start = "apps"` and reads
/// `"apps/Cargo.lock"` so `../crates/*` path dependencies resolve inside the anchor).
pub(crate) fn lay_with_manifest<'f>(
    root: &Path,
    stamps: &impl Stamps,
    rows: &mut Rows,
    // The toolchain the command opens, given by `main`: in the units' output (rule 75).
    toolchain: blaze_toolchain::ToolchainId,
    locks: &'f crate::fetch::FetchStorage,
    manifest_path: Option<&str>,
) -> Result<Laid<'f>, CliError> {
    let start = match manifest_path {
        Some(path) => manifest_start_dir(path)?,
        None => String::new(),
    };
    let start = start.as_str();
    // Each manifest answered, in the order answered (a `ManifestId` is its index): its path,
    // its text ("" when none is there) and whether one is.
    let mut paths = sweep::CapTexts::new();
    let mut texts = sweep::CapTexts::new();
    let mut present: Vec<bool> = Vec::new();
    let laid = (|| -> Result<Result<layout::Units, LayoutError>, CliError> {
        // The workspace's own members read their test, example and bench targets, and the
        // workspace's root `[patch.*]` and excluded/transitive path packages are discovered too;
        // a fetched dependency's layout never reads either.
        let mut layout = match Layout::new(start) {
            Ok(layout) => layout.with_test_targets().with_path_packages(),
            Err(error) => return Ok(Err(error)),
        };
        for _ in 0..MOST_PASSES {
            let needs = match layout.pass() {
                Err(error) => return Ok(Err(error)),
                Ok(Pass::Done(units)) => return Ok(Ok(units)),
                Ok(Pass::Need(needs)) => needs,
            };
            for need in needs.iter() {
                match need {
                    Need::Manifest(path) => {
                        let path = path.as_str();
                        let mut text = std::vec::Vec::new();
                        let found = sweep::read_manifest(root, stamps, path, rows, &mut text)?;
                        let text = match found {
                            true => {
                                Some(core::str::from_utf8(text.as_slice()).map_err(|_| {
                                    CliError::Text { what: "a manifest is not UTF-8" }
                                })?)
                            }
                            false => None,
                        };
                        // A path asked again is answered once (the layout keeps the first).
                        if !paths.iter().any(|known| known == path) {
                            paths.try_push(path).map_err(|_| CliError::Text { what: "cannot store workspace manifest paths in the 32-bit text slab" })?;
                            texts.try_push(text.unwrap_or("")).map_err(|_| CliError::Text {
                                what: "cannot store workspace manifests in the 32-bit text slab",
                            })?;
                            present.push(found);
                        }
                        if let Err(error) = layout.manifest(path, text) {
                            return Ok(Err(error));
                        }
                    }
                    Need::Listing(dir) => {
                        let dir = dir.as_str();
                        let listing = sweep::read_listing(root, stamps, dir, rows)?;
                        let entries: Option<Vec<Entry<'_>>> = listing.as_ref().map(|listing| {
                            let mut entries = { Vec::with_capacity(listing.len()) };
                            entries.extend(
                                listing.entries().map(|(name, is_dir)| Entry { name, is_dir }),
                            );
                            entries
                        });
                        layout.listing(dir, entries.as_ref().map(|items| items.as_slice()));
                    }
                }
            }
        }
        Err(CliError::Text { what: "the workspace's layout asked for more than 64 passes" })
    })()?;
    let mut members = std::vec::Vec::new();
    let mut path_roots = Vec::new();
    let mut member_deps: std::vec::Vec<crate::unused_deps::MemberDeps> = std::vec::Vec::new();
    let mut root_made = Record::new(Name::units());
    let mut facts = None;
    let mut laid_units: Option<layout::Units> = None;
    let mut manifest_reach: Option<SelectedReach> = None;
    let mut selected_members: Option<std::vec::Vec<Name>> = None;
    match laid {
        Ok(units) => {
            let invalid_manifest =
                || CliError::Text { what: "invalid manifest index in the workspace layout" };
            let root_text = texts
                .get(usize::try_from(units.root.0).unwrap_or(usize::MAX))
                .ok_or_else(invalid_manifest)?;
            member_deps =
                crate::unused_deps::extract_from_layout(&units, &paths, &texts, root_text)?;
            manifest_reach = reachable_for_selected_packages(&units, None, None);
            if let Some(reach) = manifest_reach.as_ref() {
                let mut picked = std::vec::Vec::new();
                for (idx, member) in units.members.iter().enumerate() {
                    if reach.members.get(idx).copied().unwrap_or(false) {
                        picked.push(Name::manifest(
                            paths
                                .get(usize::try_from(member.manifest.0).unwrap_or(usize::MAX))
                                .ok_or_else(invalid_manifest)?
                                .as_bytes(),
                        ));
                    }
                }
                picked.sort_unstable();
                picked.dedup();
                selected_members = Some(picked);
            }
            // With no dependency outside the workspace and the toolchain (within the active `-p`
            // cone when scoped) there is no external lock dependency: the lock is not read
            // (nothing in it can change the answer), so a stale one costs nothing and a lock edit
            // moves no key. Then the members' own lock stands in (graph.rs `members_lock`): the
            // graph and the names world are the toolchain's crates and the local packages alone.
            let own = match crate::graph::reaches_outside(
                &units,
                manifest_reach.as_ref().map(SelectedReach::as_graph_scope),
            ) {
                true => None,
                false => Some(crate::graph::members_lock(&units)),
            };
            facts = Some((crate::graph::Members::of(&units), own));
            // Outside dependencies are read by the unit-graph job (unit_graph_task), which
            // fetches what the roots reach: nothing is said of them here. A member's units list
            // the units of each member it depends on, at the source the root lists them by, so
            // they are made dependencies first ([`deps_first`]).
            let mut listed: Vec<Option<(Name, ContentId)>> =
                { Vec::with_capacity(units.members.len()) };
            listed.extend(units.members.iter().map(|_| None));
            let mut made_of: Vec<Option<Record>> = { Vec::with_capacity(units.members.len()) };
            made_of.extend(units.members.iter().map(|_| None));
            for k in deps_first(&units.members)?.iter().copied() {
                let invalid = || CliError::Text {
                    what: "invalid member index in the layout's dependency order",
                };
                let member = units.members.get(k).ok_or_else(invalid)?;
                let id = usize::try_from(member.manifest.0).unwrap_or(usize::MAX);
                let name = Name::manifest(paths.get(id).ok_or_else(invalid_manifest)?.as_bytes());
                let text = texts.get(id).ok_or_else(invalid_manifest)?;
                let made =
                    member_units(name, member, text, toolchain, (&units.members[..], &listed[..]))?;
                *listed.get_mut(k).ok_or_else(invalid)? = Some((made.name, member_source(&made)?));
                *made_of.get_mut(k).ok_or_else(invalid)? = Some(made);
            }
            for made in made_of.iter_mut() {
                let Some(made) = made.take() else {
                    return Err(CliError::Text {
                        what: "a member's units were not made in the layout's dependency order (units.rs `deps_first`)",
                    });
                };
                root_made.parts.push(Part {
                    name: made.name,
                    locate: Locate::Source(member_source(&made)?),
                    place: 0,
                });
                members.push((made.name, made));
            }
            // Non-member path packages: keep each target root's edition for the file walk.
            for pkg in units.path_packages.iter() {
                let edition = crate::work::FileEdition::of_package(pkg.edition).byte();
                for target in pkg.lib.iter().chain(pkg.bins.iter()).chain(pkg.build.iter()) {
                    path_roots.push((target.root.as_str().to_owned(), edition));
                }
            }
            laid_units = Some(units);
        }
        // A refusal is a finding on the line it names: the root's, or a member's whose own
        // units then hold it.
        Err(error) => {
            let (manifest, span) = place_of(&error);
            let at = span.map_or((0, 0), |span| (span.start, span.end));
            let emit = |made: &mut Record| match &error {
                LayoutError::Expected { .. }
                | LayoutError::Semver { .. }
                | LayoutError::NoPackageName { .. }
                | LayoutError::NotARoot { .. }
                | LayoutError::Edition { .. }
                | LayoutError::NotInherited { .. }
                | LayoutError::OutsideAnchor { .. }
                | LayoutError::Pattern { .. }
                | LayoutError::RecursiveGlob { .. }
                | LayoutError::NoTargetFile { .. }
                | LayoutError::AmbiguousTarget { .. }
                | LayoutError::GitReferences { .. }
                | LayoutError::GitAndPath { .. }
                | LayoutError::Underscored { .. }
                | LayoutError::Target { .. }
                | LayoutError::DuplicateName { .. }
                | LayoutError::Toml { .. }
                | LayoutError::NoManifest { .. }
                | LayoutError::NotAPackage { .. }
                | LayoutError::NotAMember { .. } => {
                    made.find(UNREAD, at, &[refusal(&error).as_str()])
                }
            };
            match manifest.filter(|id| {
                *id != 0
                    && present.get(usize::try_from(*id).unwrap_or(usize::MAX)).copied()
                        == Some(true)
            }) {
                None => emit(&mut root_made),
                Some(id) => {
                    let path =
                        paths.get(usize::try_from(id).unwrap_or(usize::MAX)).ok_or_else(|| {
                            CliError::Text { what: "invalid manifest index in a layout refusal" }
                        })?;
                    let name = Name::manifest(path.as_bytes());
                    let mut made = Record::new(name);
                    emit(&mut made);
                    made.out = parts_out(&made.parts);
                    root_made.parts.push(Part {
                        name,
                        locate: Locate::Source(member_source(&made)?),
                        place: 0,
                    });
                    members.push((name, made));
                }
            }
        }
    }
    // The lock, when a member reaches outside: one of the layout's reads, so an edit to it
    // moves the units' source. When `--manifest-path` starts at a nested workspace (e.g.
    // `apps/Cargo.toml`), the lock lives beside that workspace root (`apps/Cargo.lock`).
    let lock_dir = laid_units
        .as_ref()
        .and_then(|units| units.manifests.get(usize::try_from(units.root.0).unwrap_or(usize::MAX)))
        .map(|manifest| manifest_parent(manifest.as_str()))
        .unwrap_or(start);
    let lock_path = lock_path_for(lock_dir);
    let lock_path = lock_path.as_ref();
    let has_external_path_pkgs = match manifest_reach.as_ref() {
        Some(reach) => reach.paths.iter().any(|&reached| reached),
        None => laid_units.as_ref().map_or(false, |u| !u.path_packages.is_empty()),
    };
    let mut text = std::vec::Vec::new();
    let lock_text = match facts.as_mut() {
        None => None,
        Some((_, Some(own))) if !has_external_path_pkgs => {
            // The members' own lock names the workspace the save keeps its base by
            // (engine_answer.rs `BASES_ROOT`).
            rows.members_read(own);
            Some(std::mem::take(own))
        }
        Some((_, Some(own))) => {
            match sweep::read_manifest(root, stamps, lock_path, rows, &mut text)? {
                true => Some(text),
                false => {
                    rows.members_read(own);
                    Some(std::mem::take(own))
                }
            }
        }
        Some((_, None)) => {
            if let Some(offline) = ACTIVE_CLI_SCOPE
                .with(|cell| cell.borrow().cargo_lock)
                .filter(|_| !root.join(lock_path).is_file())
            {
                // Cargo owns the lockfile: resolving metadata writes it and fetches the
                // package manifests used by the resolved package graph.
                blaze_manifest::cargo::metadata(
                    &root.join(lock_dir).join(MANIFEST),
                    crate::graph::TRIPLE,
                    &[],
                    false,
                    false,
                    offline,
                )
                .map_err(|error| CliError::CargoMetadata(error.to_string()))?;
            }
            match sweep::read_manifest(root, stamps, lock_path, rows, &mut text)? {
                false => None,
                true => Some(text),
            }
        }
    };
    let lock = match lock_text {
        None => None,
        Some(lock_text) => match crate::fetch::Lockfile::read(lock_text, locks) {
            Ok(lock) => Some(lock),
            Err(words) => {
                root_made.find(crate::fetch::LOCK_UNREAD, (0, 0), &[words.as_str()]);
                None
            }
        },
    };
    let parts = match (facts, &lock) {
        (Some((facts, _)), Some(lockfile)) => match facts
            .locked(lockfile.lock, manifest_reach.as_ref().map(|r| r.members.as_slice()))
        {
            Ok(parts) => Some(parts),
            Err(unlocked) => {
                let words = std::fmt::format(core::format_args!("{unlocked}"));
                root_made.find(crate::fetch::LOCK_UNREAD, (0, 0), &[words.as_str()]);
                None
            }
        },
        (None, _) | (Some(_), None) => None,
    };
    if let Some(units) = &laid_units {
        emit_macro_files(root, stamps, units, lock.as_ref(), parts.as_ref(), rows)?;
    }
    // The cargo config's rustflags: its files are the layout's reads, so an edit to one moves the
    // units' source and lays the graph again (rule 21).
    let rustflags = crate::graph::rustflags_config(root, lock_dir, stamps, rows)?;
    root_made.parts.sort_unstable_by_key(|part| part.name);
    root_made.parts.dedup_by_key(|part| part.name);
    root_made.out = parts_out(&root_made.parts);
    Ok(Laid {
        root: root_made,
        members,
        path_roots,
        lock,
        parts,
        graph: None,
        rustflags,
        member_deps,
        selected_members,
    })
}

struct SelectedReach {
    members: std::vec::Vec<bool>,
    paths: std::vec::Vec<bool>,
    roots: std::vec::Vec<bool>,
    include_root_dev: bool,
}

impl SelectedReach {
    fn as_graph_scope(&self) -> crate::graph::ScopeReach<'_> {
        crate::graph::ScopeReach {
            members: self.members.as_slice(),
            path_packages: self.paths.as_slice(),
            root_members: self.roots.as_slice(),
            include_root_dev: self.include_root_dev,
        }
    }
}

/// Computes the set of workspace members and checkout path packages reachable from the active
/// `-p` / `--package` selection (or `None` when the whole workspace is in scope with tests on).
/// Selected root members walk `Normal | Build` edges — plus `Dev` edges ONLY when
/// [`active_include_tests`] is `true` (`blaze test` / `blaze check`); transitive packages ALWAYS
/// walk `Normal | Build` edges only (never `[dev-dependencies]`), hopping across non-path
/// `Registry | Git` dependencies through `Cargo.lock` so `[patch.*]` checkout crates reached
/// through registry deps stay included (Rule 21).
fn reachable_for_selected_packages<'a>(
    units: &'a layout::Units,
    lock: Option<&'a crate::fetch::Lockfile<'_>>,
    parts: Option<&'a crate::graph::Parts>,
) -> Option<SelectedReach> {
    let selected = active_packages();
    let selected: Vec<&str> = selected.iter().map(String::as_str).collect();
    let include_root_dev = active_include_tests()
        || matches!(
            blaze_unit_graph::Resolver::of(
                units.resolver.as_ref().map(|(text, _)| text.as_str()),
                units.root_edition
            ),
            Ok(blaze_unit_graph::Resolver::V1)
        );
    if selected.is_empty() || !all_selectors_simple(&selected) {
        return None;
    }
    let all_matched = selected
        .iter()
        .all(|sel| units.members.iter().any(|m| package_selector_matches(sel, m.name.as_str())));
    if !all_matched {
        return None;
    }
    let mut reach_members = std::vec::Vec::with_capacity(units.members.len());
    reach_members.resize(units.members.len(), false);
    let mut reach_paths = std::vec::Vec::with_capacity(units.path_packages.len());
    reach_paths.resize(units.path_packages.len(), false);
    let mut root_members = std::vec::Vec::with_capacity(units.members.len());
    root_members.resize(units.members.len(), false);

    // `(is_path, idx, is_root)`
    let mut stack: Vec<(bool, usize, bool)> = Vec::new();
    let mut root_count = 0usize;
    for (idx, m) in units.members.iter().enumerate() {
        if selected.iter().any(|sel| package_selector_matches(sel, m.name.as_str())) {
            let slot = reach_members.get_mut(idx)?;
            *slot = true;
            if let Some(rslot) = root_members.get_mut(idx) {
                *rslot = true;
            }
            {
                stack.push((false, idx, true));
            }
            root_count += 1;
        }
    }
    if root_count == 0 || (include_root_dev && root_count == units.members.len()) {
        return None;
    }

    let mut dir_of_lock: Vec<Option<&'a str>> = Vec::new();
    let mut seen_lock: Vec<bool> = Vec::new();
    let mut lock_stack: Vec<blaze_manifest::lock::LockId> = Vec::new();
    if let (Some(lockfile), Some(parts)) = (lock, parts) {
        let pkg_count = lockfile.lock.packages.len();
        dir_of_lock.resize(pkg_count, None);
        for entry in parts.member_dirs().iter() {
            if let Some(slot) = dir_of_lock.get_mut(entry.id.index()) {
                *slot = Some(entry.dir.as_str());
            }
        }
        {
            seen_lock.resize(pkg_count, false);
        }
    }

    let push_checkout = |is_path: bool,
                         idx: usize,
                         reach_m: &mut [bool],
                         reach_p: &mut [bool],
                         stk: &mut Vec<(bool, usize, bool)>| {
        let slot = if is_path { reach_p.get_mut(idx) } else { reach_m.get_mut(idx) };
        if let Some(slot) = slot.filter(|slot| !**slot) {
            *slot = true;
            stk.push((is_path, idx, false));
        }
    };

    loop {
        while let Some((is_path, idx, is_root)) = stack.pop() {
            let Some(pkg) =
                (if is_path { units.path_packages.get(idx) } else { units.members.get(idx) })
            else {
                continue;
            };
            let lock_pkg = lock.zip(parts).and_then(|(lf, p)| {
                let entry = p.member_dirs().iter().find(|e| e.dir.as_str() == pkg.dir.as_str())?;
                lf.lock.packages.get(entry.id.index())
            });
            for dep in pkg.dependencies.iter() {
                if dep.kind == blaze_manifest::layout::DepKind::Dev
                    && (!is_root || !include_root_dev)
                {
                    continue;
                }
                match &dep.source {
                    blaze_manifest::layout::Source::Member(m_idx) => {
                        push_checkout(
                            false,
                            *m_idx,
                            &mut reach_members,
                            &mut reach_paths,
                            &mut stack,
                        );
                    }
                    blaze_manifest::layout::Source::Path(dir) => {
                        if let Some(p_idx) =
                            units.path_packages.iter().position(|p| p.dir.as_str() == dir.as_str())
                        {
                            push_checkout(
                                true,
                                p_idx,
                                &mut reach_members,
                                &mut reach_paths,
                                &mut stack,
                            );
                        } else if let Some(m_idx) =
                            units.members.iter().position(|m| m.dir.as_str() == dir.as_str())
                        {
                            push_checkout(
                                false,
                                m_idx,
                                &mut reach_members,
                                &mut reach_paths,
                                &mut stack,
                            );
                        }
                    }
                    Source::Registry { .. } | Source::Git { .. } | Source::Outside(_) => {
                        if let (Some(lockfile), Some(lpkg)) = (lock, lock_pkg) {
                            for &child in lpkg.deps.iter() {
                                if lockfile
                                    .lock
                                    .packages
                                    .get(child.index())
                                    .map_or(false, |p| p.name.as_str() == dep.package.as_str())
                                {
                                    let slot = seen_lock.get_mut(child.index())?;
                                    if *slot {
                                        continue;
                                    }
                                    *slot = true;
                                    lock_stack.push(child);
                                }
                            }
                        }
                    }
                }
            }
        }
        if lock_stack.is_empty() {
            break;
        }
        while let Some(id) = lock_stack.pop() {
            if let Some(Some(dir)) = dir_of_lock.get(id.index()) {
                if let Some(p_idx) = units.path_packages.iter().position(|p| p.dir.as_str() == *dir)
                {
                    push_checkout(true, p_idx, &mut reach_members, &mut reach_paths, &mut stack);
                } else if let Some(m_idx) =
                    units.members.iter().position(|m| m.dir.as_str() == *dir)
                {
                    push_checkout(false, m_idx, &mut reach_members, &mut reach_paths, &mut stack);
                }
                continue;
            }
            if let Some(pkg) = lock.and_then(|lockfile| lockfile.lock.packages.get(id.index())) {
                for &dep in pkg.deps.iter() {
                    if let Some(slot) = seen_lock.get_mut(dep.index()).filter(|slot| !**slot) {
                        *slot = true;
                        lock_stack.push(dep);
                    }
                }
            }
        }
    }
    Some(SelectedReach {
        members: reach_members,
        paths: reach_paths,
        roots: root_members,
        include_root_dev,
    })
}

/// Emit `LeafKind::MacroFiles` (whole-package files digest) and `LeafKind::MacroFile`
/// (build-script file) sweep rows for workspace members and checkout path packages whose files
/// enter a proc-macro or build-script module key (rule 21), without eagerly sweeping unrelated
/// regular workspace members (rule 60). When `-p` / `--package` selects a subset of workspace
/// members, only proc-macro crates and build scripts reachable from that selection are scanned.
fn emit_macro_files<'a>(
    root: &Path,
    stamps: &impl Stamps,
    units: &'a layout::Units,
    lock: Option<&'a crate::fetch::Lockfile<'_>>,
    parts: Option<&'a crate::graph::Parts>,
    rows: &mut Rows,
) -> Result<(), CliError> {
    let scoped_reach = reachable_for_selected_packages(units, lock, parts);
    let member_in_scope = |idx: usize| {
        scoped_reach.as_ref().map_or(true, |r| r.members.get(idx).copied().unwrap_or(false))
    };
    let path_in_scope = |idx: usize| {
        scoped_reach.as_ref().map_or(true, |r| r.paths.get(idx).copied().unwrap_or(false))
    };

    let mut whole_dirs: std::collections::BTreeSet<&'a str> = std::collections::BTreeSet::new();
    let mut dep_stack: Vec<(bool, usize)> = Vec::new();
    let mut seen_pkgs: std::collections::BTreeSet<(bool, usize)> =
        std::collections::BTreeSet::new();
    let push_pkg = |is_path: bool,
                    idx: usize,
                    seen: &mut std::collections::BTreeSet<(bool, usize)>,
                    stack: &mut Vec<(bool, usize)>| {
        if seen.insert((is_path, idx)) {
            stack.push((is_path, idx));
        }
    };
    let push_dep_target = |dep: &blaze_manifest::layout::Dependency,
                           units: &layout::Units,
                           seen: &mut std::collections::BTreeSet<(bool, usize)>,
                           stack: &mut Vec<(bool, usize)>| {
        match &dep.source {
            blaze_manifest::layout::Source::Member(idx) => push_pkg(false, *idx, seen, stack),
            blaze_manifest::layout::Source::Path(dir) => {
                if let Some(idx) =
                    units.path_packages.iter().position(|p| p.dir.as_str() == dir.as_str())
                {
                    push_pkg(true, idx, seen, stack);
                } else if let Some(idx) =
                    units.members.iter().position(|m| m.dir.as_str() == dir.as_str())
                {
                    push_pkg(false, idx, seen, stack);
                }
            }
            Source::Registry { .. } | Source::Git { .. } | Source::Outside(_) => {}
        }
    };
    for (idx, m) in units.members.iter().enumerate() {
        if !member_in_scope(idx) {
            continue;
        }
        if m.lib.iter().any(|lib| lib.proc_macro) {
            push_pkg(false, idx, &mut seen_pkgs, &mut dep_stack);
        }
        if m.build.is_some() {
            for dep in m.dependencies.iter() {
                if dep.kind == blaze_manifest::layout::DepKind::Build {
                    push_dep_target(dep, units, &mut seen_pkgs, &mut dep_stack);
                }
            }
        }
    }
    for (idx, p) in units.path_packages.iter().enumerate() {
        if !path_in_scope(idx) {
            continue;
        }
        if p.lib.iter().any(|lib| lib.proc_macro) {
            push_pkg(true, idx, &mut seen_pkgs, &mut dep_stack);
        }
        if p.build.is_some() {
            for dep in p.dependencies.iter() {
                if dep.kind == blaze_manifest::layout::DepKind::Build {
                    push_dep_target(dep, units, &mut seen_pkgs, &mut dep_stack);
                }
            }
        }
    }
    while let Some((is_path, idx)) = dep_stack.pop() {
        let Some(pkg) =
            (if is_path { units.path_packages.get(idx) } else { units.members.get(idx) })
        else {
            continue;
        };
        whole_dirs.insert(pkg.dir.as_str());
        for dep in pkg.dependencies.iter() {
            if matches!(
                dep.kind,
                blaze_manifest::layout::DepKind::Normal | blaze_manifest::layout::DepKind::Build
            ) {
                push_dep_target(dep, units, &mut seen_pkgs, &mut dep_stack);
            }
        }
    }
    // Augment `whole_dirs` from the resolved `Cargo.lock` dependency graph:
    // `LockedPackages::closure_with` walks the full `Cargo.lock` `dependencies` closure
    // (including dev-deps and registry-to-path `[patch.*]` hops) of every reachable proc-macro crate
    // and asks `Place::member_files(LockId)` for every reached `LockSource::Path` package.
    if let (Some(lockfile), Some(parts)) = (lock, parts) {
        let lock = lockfile.lock;
        let checkout_dirs = parts.member_dirs();
        let pkg_count = lock.packages.len();
        let mut dir_of_lock: Vec<Option<&'a str>> = { Vec::with_capacity(pkg_count) };
        dir_of_lock.resize(pkg_count, None);
        for entry in checkout_dirs.iter() {
            if let Some(slot) = dir_of_lock.get_mut(entry.id.index()) {
                *slot = Some(entry.dir.as_str());
            }
        }
        let mut seen_lock: Vec<bool> = { Vec::with_capacity(pkg_count) };
        seen_lock.resize(pkg_count, false);
        let mut lock_stack: Vec<blaze_manifest::lock::LockId> = Vec::new();
        let push_lock = |id: blaze_manifest::lock::LockId,
                         seen: &mut [bool],
                         stack: &mut Vec<blaze_manifest::lock::LockId>| {
            if let Some(slot) = seen.get_mut(id.index()).filter(|slot| !**slot) {
                *slot = true;
                stack.push(id);
            }
        };
        // Seed every in-scope checkout proc-macro crate (member or external path package) so its
        // full `Cargo.lock` transitive closure (including dev-deps and registry hops) is pinned.
        // Registry/git proc-macro roots are NOT known until `UnitGraph` resolves and are handled
        // surgically by [`emit_proc_macro_lock_files`] so used runtime `[patch.*]` dependencies
        // never pollute `units_source` (rule 60).
        let mut proc_macro_dirs: std::collections::BTreeSet<&'a str> =
            std::collections::BTreeSet::new();
        for (idx, pkg) in units.members.iter().enumerate() {
            if member_in_scope(idx) && pkg.lib.iter().any(|lib| lib.proc_macro) {
                proc_macro_dirs.insert(pkg.dir.as_str());
            }
        }
        for (idx, pkg) in units.path_packages.iter().enumerate() {
            if path_in_scope(idx) && pkg.lib.iter().any(|lib| lib.proc_macro) {
                proc_macro_dirs.insert(pkg.dir.as_str());
            }
        }
        for entry in checkout_dirs.iter() {
            if proc_macro_dirs.contains(entry.dir.as_str()) {
                push_lock(entry.id, &mut seen_lock, &mut lock_stack);
            }
        }
        while let Some(id) = lock_stack.pop() {
            if let Some(Some(dir)) = dir_of_lock.get(id.index()) {
                whole_dirs.insert(dir);
            }
            if let Some(pkg) = lock.packages.get(id.index()) {
                for &dep in pkg.deps.iter() {
                    push_lock(dep, &mut seen_lock, &mut lock_stack);
                }
            }
        }
        // Also follow non-path (`Registry`/`Git`) `[build-dependencies]` of in-scope checkout
        // packages with `build.rs` through `Cargo.lock` so `[patch.*]` checkout path crates
        // reached by a build script are swept into `units_source` too (rule 21). Stop the lock
        // walk at checkout path packages and continue only via manifest `Normal | Build` edges
        // (`dep_stack`) so member `[dev-dependencies]` in `Cargo.lock` never enter `units_source`
        // (rule 60).
        let mut build_seen: Vec<bool> = { Vec::with_capacity(pkg_count) };
        build_seen.resize(pkg_count, false);
        let mut build_lock_stack: Vec<blaze_manifest::lock::LockId> = Vec::new();
        let scoped_pkgs = units
            .members
            .iter()
            .enumerate()
            .filter(|(idx, _)| member_in_scope(*idx))
            .map(|(_, pkg)| pkg)
            .chain(
                units
                    .path_packages
                    .iter()
                    .enumerate()
                    .filter(|(idx, _)| path_in_scope(*idx))
                    .map(|(_, pkg)| pkg),
            );
        for pkg in scoped_pkgs {
            if pkg.build.is_none() {
                continue;
            }
            let Some(entry) =
                checkout_dirs.iter().find(|entry| entry.dir.as_str() == pkg.dir.as_str())
            else {
                continue;
            };
            let Some(lock_pkg) = lock.packages.get(entry.id.index()) else {
                continue;
            };
            for dep in pkg.dependencies.iter() {
                if dep.kind != blaze_manifest::layout::DepKind::Build
                    || matches!(
                        dep.source,
                        blaze_manifest::layout::Source::Member(_)
                            | blaze_manifest::layout::Source::Path(_)
                    )
                {
                    continue;
                }
                for &child in lock_pkg.deps.iter() {
                    if lock
                        .packages
                        .get(child.index())
                        .map_or(false, |p| p.name.as_str() == dep.package.as_str())
                    {
                        push_lock(child, &mut build_seen, &mut build_lock_stack);
                    }
                }
            }
        }
        while let Some(id) = build_lock_stack.pop() {
            if let Some(Some(dir)) = dir_of_lock.get(id.index()) {
                if let Some(idx) = units.path_packages.iter().position(|p| p.dir.as_str() == *dir) {
                    push_pkg(true, idx, &mut seen_pkgs, &mut dep_stack);
                } else if let Some(idx) = units.members.iter().position(|m| m.dir.as_str() == *dir)
                {
                    push_pkg(false, idx, &mut seen_pkgs, &mut dep_stack);
                } else {
                    whole_dirs.insert(dir);
                }
                continue;
            }
            if let Some(pkg) = lock.packages.get(id.index()) {
                for &dep in pkg.deps.iter() {
                    push_lock(dep, &mut build_seen, &mut build_lock_stack);
                }
            }
        }
        while let Some((is_path, idx)) = dep_stack.pop() {
            let Some(pkg) =
                (if is_path { units.path_packages.get(idx) } else { units.members.get(idx) })
            else {
                continue;
            };
            whole_dirs.insert(pkg.dir.as_str());
            for dep in pkg.dependencies.iter() {
                if matches!(
                    dep.kind,
                    blaze_manifest::layout::DepKind::Normal
                        | blaze_manifest::layout::DepKind::Build
                ) {
                    push_dep_target(dep, units, &mut seen_pkgs, &mut dep_stack);
                }
            }
        }
    }
    let mut emitted_dirs: std::collections::BTreeSet<&'a str> = std::collections::BTreeSet::new();
    for (idx, pkg) in units.members.iter().enumerate() {
        let dir = pkg.dir.as_str();
        if !emitted_dirs.insert(dir) {
            continue;
        }
        if whole_dirs.contains(dir) {
            crate::macro_files::read_row(root, stamps, dir, rows)?;
        } else if let Some(build) = pkg.build.as_ref().filter(|_| member_in_scope(idx)) {
            let rel = if dir.is_empty() {
                build.root.as_str()
            } else {
                build
                    .root
                    .as_str()
                    .strip_prefix(dir)
                    .and_then(|s| s.strip_prefix('/'))
                    .unwrap_or(build.root.as_str())
            };
            crate::macro_files::read_script_files(root, stamps, dir, rel, rows)?;
        }
    }
    for (idx, pkg) in units.path_packages.iter().enumerate() {
        let dir = pkg.dir.as_str();
        if !emitted_dirs.insert(dir) {
            continue;
        }
        if whole_dirs.contains(dir) {
            crate::macro_files::read_row(root, stamps, dir, rows)?;
        } else if let Some(build) = pkg.build.as_ref().filter(|_| path_in_scope(idx)) {
            let rel = if dir.is_empty() {
                build.root.as_str()
            } else {
                build
                    .root
                    .as_str()
                    .strip_prefix(dir)
                    .and_then(|s| s.strip_prefix('/'))
                    .unwrap_or(build.root.as_str())
            };
            crate::macro_files::read_script_files(root, stamps, dir, rel, rows)?;
        }
    }
    Ok(())
}

/// Emit `LeafKind::MacroFiles` (plus `MacroFile` and `MacroFolder`) sweep rows for any checkout
/// path package (`PathKind::Member` or `PathKind::External`) reachable in `lock` from the actual
/// proc-macro crates in `proc_macros` (each `(package_name, version)`) that was not already
/// emitted during [`lay`] (e.g. `[patch.*]` path dependencies reached by registry or git
/// proc-macro crates such as `sqlx-macros` / `rasn-derive`).
///
/// Newly emitted rows are tagged with [`crate::sweep::POST_GRAPH_MACRO`] so they stay out of
/// `units_source` and do not set `layout_moved` (preserving `Stood` graph read-back when a
/// patched path dep under a registry/git proc-macro is edited, rule 60). Unrelated used runtime
/// `[patch.*]` dependencies are never reached from any proc-macro root and stay out of both
/// `rows` and `units_source`. Under a standing read-back (`standing_followed = Some`), each
/// unchanged directory's rows are copied straight from `standing_followed` with zero filesystem
/// I/O while any edited directory is re-read fresh (rules 74 & 77).
///
/// Returns `(subject, closure_digest)` sorted by proc-macro `subject` so each `Kind::MacroModule`
/// task key covers ONLY its own proc-macro closure's path dependencies (rules 21 & 60).
pub(crate) fn emit_proc_macro_lock_files<'a>(
    root: &Path,
    stamps: &impl Stamps,
    proc_macros: impl Iterator<Item = (&'a str, &'a str)>,
    lock: &blaze_manifest::lock::Lock,
    checkout_dirs: &[crate::graph::CheckoutDir],
    standing_followed: Option<&crate::sweep::Followed>,
    rows: &mut Rows,
) -> Result<std::vec::Vec<(ContentId, ContentId)>, CliError> {
    let roots = proc_macros.map(|(package, version)| ClosureRoot {
        subject: crate::macros::subject_of(package, version),
        package,
        version,
        own: OwnDir::In,
    });
    let walked =
        closure_digests(root, stamps, roots, lock, checkout_dirs, standing_followed, rows)?;
    let mut digests = std::vec::Vec::with_capacity(walked.len());
    digests.extend(walked.iter().map(|one| (one.subject, one.digest)));
    Ok(digests)
}

/// The lock-closure files digest of each build-script module (`modules`: subject, the script's
/// package and version), as [`emit_proc_macro_lock_files`] digests a proc macro's: every checkout
/// path package the script's package reaches in `Cargo.lock`, ITS OWN DIRECTORY LEFT OUT (its
/// build script's files are in the units source, units.rs `lay`, and its library's files are no
/// input of its build script; blaze-proc-macro script_unit.rs `script_deps_digest` leaves the
/// root out too), read as post-graph rows. The content a module lookup compiles from that the
/// graph's key does not cover: folded into the lookup's source (names.rs
/// `script_module_source`), never into the crate list (rule 21). A package with no lock entry is
/// the typed refusal [`crate::names::ScriptClosure::NoLockEntry`] (rule 3: no empty closure in
/// its place). Sorted by subject.
pub(crate) fn script_closure_digests<'a>(
    root: &Path,
    stamps: &impl Stamps,
    modules: impl Iterator<Item = (ContentId, &'a str, &'a str)>,
    lock: &blaze_manifest::lock::Lock,
    checkout_dirs: &[crate::graph::CheckoutDir],
    standing_followed: Option<&crate::sweep::Followed>,
    rows: &mut Rows,
) -> Result<
    Result<blaze_run::guarded::GuardedVec<(ContentId, ContentId)>, crate::names::ScriptClosure>,
    CliError,
> {
    let roots = modules.map(|(subject, package, version)| ClosureRoot {
        subject,
        package,
        version,
        own: OwnDir::Out,
    });
    let walked =
        closure_digests(root, stamps, roots, lock, checkout_dirs, standing_followed, rows)?;
    let mut digests = blaze_run::guarded::GuardedVec::with_capacity(walked.len());
    for one in walked.iter() {
        if !one.locked {
            return Ok(Err(crate::names::ScriptClosure::NoLockEntry {
                package: one.package.into(),
                version: one.version.into(),
            }));
        }
        digests.push((one.subject, one.digest));
    }
    Ok(Ok(digests))
}

/// One root of a lock walk ([`closure_digests`]): the module's subject and its package.
#[derive(Clone, Copy)]
struct ClosureRoot<'a> {
    subject: ContentId,
    package: &'a str,
    version: &'a str,
    own: OwnDir,
}

/// Whether a walk's root package's own directory is in its closure: a proc macro's is (its
/// crate's files are what the module compiles), a build script's is not (its script's files are
/// in the units source and its library is no input of it).
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnDir {
    In,
    Out,
}

/// What one walk found: its root, whether the lock holds its package (`false`: no closure was
/// walked, and `digest` is of no directory), and the digest of its closure's rows.
struct Walked<'a> {
    subject: ContentId,
    package: &'a str,
    version: &'a str,
    locked: bool,
    digest: ContentId,
}

/// Read through the same checkout view as layout, including on a standing graph read-back.
/// A missing or malformed manifest must not change which lock edges key the script.
fn with_script_manifest<R>(
    root: &Path,
    path: &str,
    read: impl FnOnce(&toml::Value) -> R,
) -> Result<R, CliError> {
    let mut bytes = std::vec::Vec::new();
    sweep::read_checkout_file(root, path, &mut bytes).map_err(CliError::from)?;
    let refused = |err: &dyn core::fmt::Display| {
        CliError::Program(crate::ManifestRefused::of(&format_args!("{path}: {err}")))
    };
    let text = core::str::from_utf8(bytes.as_slice()).map_err(|err| refused(&err))?;
    let doc = toml::from_str::<toml::Value>(text).map_err(|err| refused(&err))?;
    Ok(read(&doc))
}

fn script_manifest_path(dir: &str) -> Cow<'static, str> {
    if dir.is_empty() { Cow::Borrowed(MANIFEST) } else { Cow::Owned(format!("{dir}/{MANIFEST}")) }
}

/// Like layout's root search, stop at the nearest enclosing workspace that
/// hasn't excluded the package. The checkout anchor bounds the search.
fn enclosing_script_workspace(root: &Path, dir: &str) -> Result<Cow<'static, str>, CliError> {
    let mut ancestor = dir;
    while !ancestor.is_empty() {
        ancestor = ancestor.rsplit_once('/').map_or("", |(parent, _)| parent);
        let path = script_manifest_path(ancestor);
        let relative = dir[ancestor.len()..].trim_start_matches('/');
        if sweep::stat_checkout_entry(root, &path)?.is_some()
            && with_script_manifest(root, &path, |doc| {
                doc.get("workspace").map_or(false, |ws| !crate::run_package::left_out(ws, relative))
            })?
        {
            return Ok(path);
        }
    }
    Err(CliError::Program(crate::ManifestRefused::of(&format_args!(
        "{}: no workspace for inherited build dependencies",
        script_manifest_path(dir)
    ))))
}

/// Reconstruct the layout's `DepKind::Build` names for a checkout script. The persisted
/// graph's lock edges do not distinguish build, runtime and dev dependencies.
fn build_dep_package_names(
    root: &Path,
    dir: &str,
    kind: blaze_world::PathKind,
) -> Result<std::collections::BTreeSet<String>, CliError> {
    let manifest = script_manifest_path(dir);
    let mut names = std::collections::BTreeSet::new();
    let mut workspace_keys = Vec::new();
    let (own_workspace, explicit) = with_script_manifest(root, &manifest, |doc| {
        let mut collect = |table: &toml::Value| {
            // Match blaze-manifest layout/raw.rs dep_tables, including pre-2024 spelling.
            for spelling in ["build-dependencies", "build_dependencies"] {
                let Some(deps) = table.get(spelling) else { continue };
                for (key, dep) in deps.as_table().into_iter().flat_map(|table| table.iter()) {
                    if dep.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                        workspace_keys.push(key.to_owned());
                    } else {
                        let package = dep.get("package").and_then(|p| p.as_str()).unwrap_or(key);
                        names.insert(package.to_owned());
                    }
                }
            }
        };
        collect(doc);
        if let Some(targets) = doc.get("target").and_then(toml::Value::as_table) {
            for target in targets.values() {
                collect(target);
            }
        }
        let explicit = doc
            .get("package")
            .and_then(|p| p.get("workspace"))
            .and_then(|w| w.as_str())
            .map(str::to_owned);
        (doc.get("workspace").is_some(), explicit)
    })?;
    if !workspace_keys.is_empty() {
        let path = match kind {
            blaze_world::PathKind::Member => active_root_manifest(),
            blaze_world::PathKind::External if own_workspace => Cow::Borrowed(manifest.as_ref()),
            blaze_world::PathKind::External => match explicit {
                Some(rel) => {
                    let base =
                        crate::run_package::join_within_ceiling(dir, &rel).ok_or_else(|| {
                            CliError::Program(crate::ManifestRefused::of(&format_args!(
                                "{manifest}: package.workspace '{rel}' leaves the checkout"
                            )))
                        })?;
                    script_manifest_path(&base)
                }
                None => enclosing_script_workspace(root, dir)?,
            },
        };
        with_script_manifest(root, &path, |doc| {
            let deps = doc.get("workspace").and_then(|w| w.get("dependencies"));
            for key in &workspace_keys {
                let Some(dep) = deps.and_then(|table| table.get(key.as_str())) else {
                    return Err(CliError::Program(crate::ManifestRefused::of(&format_args!(
                        "{path}: missing workspace.dependencies.{key} required by {manifest}"
                    ))));
                };
                let package = dep.get("package").and_then(|p| p.as_str()).unwrap_or(key);
                names.insert(package.to_owned());
            }
            Ok(())
        })??;
    }
    Ok(names)
}

/// The one lock walk of [`emit_proc_macro_lock_files`] and [`script_closure_digests`] (rule 30):
/// for each root (first of a subject), the checkout path packages it reaches in `lock`; each such
/// directory's rows read once (copied from `standing_followed` when it stood), tagged
/// [`sweep::POST_GRAPH_MACRO`]; each root's digest of its directories' `MacroFiles` rows.
/// Sorted by subject.
fn closure_digests<'a>(
    root: &Path,
    stamps: &impl Stamps,
    roots: impl Iterator<Item = ClosureRoot<'a>>,
    lock: &blaze_manifest::lock::Lock,
    checkout_dirs: &[crate::graph::CheckoutDir],
    standing_followed: Option<&crate::sweep::Followed>,
    rows: &mut Rows,
) -> Result<std::vec::Vec<Walked<'a>>, CliError> {
    let pkg_count = lock.packages.len();
    let mut dir_of_lock: Vec<Option<&crate::graph::CheckoutDir>> =
        { Vec::with_capacity(pkg_count) };
    dir_of_lock.resize(pkg_count, None);
    for entry in checkout_dirs.iter() {
        if let Some(slot) = dir_of_lock.get_mut(entry.id.index()) {
            *slot = Some(entry);
        }
    }
    let mut seen_gen: Vec<u32> = { Vec::with_capacity(pkg_count) };
    seen_gen.resize(pkg_count, 0);
    let mut epoch = 0u32;
    // The generation stamp admits each package at most once per root. Reuse
    // the workspace and retain only each root's actual directory slice.
    let mut lock_stack = { Vec::with_capacity(pkg_count) };
    let mut closure_dirs: Vec<&str> = { Vec::with_capacity(checkout_dirs.len()) };
    let mut ver_buf = String::new();
    let mut seen_subjects: std::collections::BTreeSet<ContentId> =
        std::collections::BTreeSet::new();
    let mut needed_dirs: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    let mut per_macro: Vec<(ClosureRoot<'a>, bool, Vec<&str>)> =
        { Vec::with_capacity(roots.size_hint().0.min(pkg_count)) };
    for one in roots {
        let ClosureRoot { subject, package: pkg_name, version: pkg_version, own } = one;
        if !seen_subjects.insert(subject) {
            continue;
        }
        // Match `LockedPackages::closure_with`: first lock entry of `(pkg_name, pkg_version)`.
        let found = lock.named(pkg_name).find(|&id| {
            let Some(pkg) = lock.packages.get(id.index()) else { return false };
            ver_buf.clear();
            let _ = core::fmt::Write::write_fmt(&mut ver_buf, format_args!("{}", pkg.version));
            ver_buf.as_str() == pkg_version
        });
        closure_dirs.clear();
        if let Some(root_id) = found {
            epoch = epoch.wrapping_add(1);
            if epoch == 0 {
                seen_gen.fill(0);
                epoch = 1;
            }
            lock_stack.clear();
            // For a checkout build script (`OwnDir::Out`), `Cargo.lock`'s `pkg.deps` mixes normal
            // `[dependencies]` and `[dev-dependencies]` with `[build-dependencies]`. Restrict the
            // root hop to declared `[build-dependencies]` from its `Cargo.toml` so normal runtime
            // workspace deps (e.g. `blaze-cli`'s 141 workspace deps) are never swept or hashed as
            // build-script inputs (Rules 21 & 60).
            let build_dep_filter = match (own, dir_of_lock.get(root_id.index())) {
                (OwnDir::Out, Some(Some(root_dir))) => {
                    Some(build_dep_package_names(root, root_dir.dir.as_str(), root_dir.kind)?)
                }
                (OwnDir::In, _) | (OwnDir::Out, None | Some(None)) => None,
            };
            if let Some(slot) = seen_gen.get_mut(root_id.index()) {
                *slot = epoch;
            }
            if let Some(filter) = build_dep_filter {
                if let Some(pkg) = lock.packages.get(root_id.index()) {
                    for &dep in pkg.deps.iter() {
                        let Some(dep_pkg) = lock.packages.get(dep.index()) else { continue };
                        let slot = seen_gen.get_mut(dep.index()).ok_or_else(|| CliError::Text {
                            what: "invalid build dependency index",
                        })?;
                        if *slot != epoch && filter.contains(dep_pkg.name.as_str()) {
                            *slot = epoch;
                            lock_stack.push(dep);
                        }
                    }
                }
            } else {
                lock_stack.push(root_id);
            }
            while let Some(id) = lock_stack.pop() {
                let kept = own == OwnDir::In || id != root_id;
                let dir = dir_of_lock
                    .get(id.index())
                    .copied()
                    .ok_or_else(|| CliError::Text { what: "invalid lock package index" })?;
                if let Some(entry) = dir.filter(|_| kept) {
                    let dir = entry.dir.as_str();
                    closure_dirs.push(dir);
                    needed_dirs.insert(dir);
                }
                if let Some(pkg) = lock.packages.get(id.index()) {
                    for &dep in pkg.deps.iter() {
                        let Some(slot) = seen_gen.get_mut(dep.index()) else { continue };
                        if *slot != epoch {
                            *slot = epoch;
                            lock_stack.push(dep);
                        }
                    }
                }
            }
            closure_dirs.sort_unstable();
            closure_dirs.dedup();
        }
        per_macro.push((one, found.is_some(), closure_dirs.clone()));
    }
    for leaf in rows.of(sweep::LeafKind::MacroFiles) {
        if !leaf.absent() {
            needed_dirs.remove(rows.path(leaf));
        }
    }
    for &dir in needed_dirs.iter() {
        let copied = standing_followed
            .map_or(false, |followed| crate::macro_files::copy_standing_rows(followed, dir, rows));
        if !copied {
            crate::macro_files::read_row_with_flags(
                root,
                stamps,
                dir,
                sweep::POST_GRAPH_MACRO,
                rows,
            )?;
        }
    }
    let present = crate::macro_files::present_macro_files(rows);
    let mut digests = std::vec::Vec::with_capacity(per_macro.len());
    for (one, locked, closure_dirs) in per_macro.iter() {
        digests.push(Walked {
            subject: one.subject,
            package: one.package,
            version: one.version,
            locked: *locked,
            digest: crate::macro_files::closure_digest(&present, closure_dirs),
        });
    }
    digests.sort_unstable_by_key(|one| one.subject);
    Ok(digests)
}

/// Where a refusal is: the manifest's id and the span, when it names one.
fn place_of(error: &LayoutError) -> (Option<u32>, Option<Span>) {
    let span = match error {
        LayoutError::Expected { at, .. }
        | LayoutError::Semver { at, .. }
        | LayoutError::NoPackageName { at }
        | LayoutError::NotARoot { at }
        | LayoutError::Edition { at, .. }
        | LayoutError::NotInherited { at, .. }
        | LayoutError::OutsideAnchor { at }
        | LayoutError::Pattern { at, .. }
        | LayoutError::RecursiveGlob { at }
        | LayoutError::NoTargetFile { at }
        | LayoutError::AmbiguousTarget { at, .. }
        | LayoutError::GitReferences { at }
        | LayoutError::GitAndPath { at }
        | LayoutError::Underscored { at }
        | LayoutError::Target { at, .. } => Some(*at),
        LayoutError::DuplicateName { second, .. } => Some(*second),
        LayoutError::Toml { .. }
        | LayoutError::NoManifest { .. }
        | LayoutError::NotAPackage { .. }
        | LayoutError::NotAMember { .. } => None,
    };
    (span.map(|span| span.manifest.0), span)
}

/// A refusal's words, without the reader's own `manifest N bytes a..b: ` place (the finding is
/// placed by its range).
fn refusal(error: &LayoutError) -> String {
    let whole = std::fmt::format(core::format_args!("{error}"));
    let words = match whole.strip_prefix("manifest ").and_then(|rest| rest.split_once(": ")) {
        Some((_, words)) => words,
        None => whole.as_str(),
    };
    String::from(words)
}

/// The digest a member's part is found by in the root's record: its share of the layout.
fn member_source(made: &Record) -> Result<ContentId, CliError> {
    let mut h = blaze_ids::Hasher::new(MEMBER_SOURCE_DOMAIN);
    h.update(&made.out.0);
    for (rule, start, end, at, to) in made.findings.iter() {
        let message = made
            .messages
            .get(*at..*to)
            .ok_or_else(|| CliError::Text { what: "invalid member finding span" })?;
        h.update(&rule.to_le_bytes())
            .update(&start.to_le_bytes())
            .update(&end.to_le_bytes())
            .part(message);
    }
    for (name, at, to, module) in made.paths.iter() {
        let path = made
            .path_bytes
            .get(
                usize::try_from(*at).unwrap_or(usize::MAX)
                    ..usize::try_from(*to).unwrap_or(usize::MAX),
            )
            .ok_or_else(|| CliError::Text { what: "invalid member path span" })?;
        h.update(&name.subject.0).part(path).update(&[u8::from(*module)]);
    }
    Ok(h.finish())
}

/// The workspace members a member depends on as its code is built: its normal and build
/// dependencies that are members ([`Source::Member`]), each by its index in the layout's
/// members, in manifest order. Never a dev-dependency: a program does not reach its packages'
/// tests' dependencies. Every one written is followed, an optional one and one under a
/// `[target.'cfg(..)']` table too: which of them the features and the target turn on is the
/// unit graph's to resolve, later, and a listing that holds one more member only checks more
/// (`run`'s closure is a superset of what the program reaches, never a subset: run_scope.rs).
fn member_deps<'m>(
    member: &'m layout::Member,
) -> impl Iterator<Item = (usize, &'m layout::Dependency)> + 'm {
    member.dependencies.iter().filter(|dep| dep.kind != layout::DepKind::Dev).filter_map(|dep| {
        match dep.source {
            Source::Member(to) => Some((to, dep)),
            Source::Path(_) | Source::Registry { .. } | Source::Git { .. } | Source::Outside(_) => {
                None
            }
        }
    })
}

/// The members' indices, each after every member it depends on ([`member_deps`]): a
/// depth-first walk in the layout's order, each member placed when its dependencies are, so the
/// order is the layout's alone (rule 25). A dependency back onto a member still being walked (a
/// cycle, which Rust's packages cannot have outside dev-dependencies) is not followed; that
/// member's units say so by a finding ([`member_units`]). COST: each member once, and each of
/// its dependencies found again by its place (`nth`), so the sum of each member's dependency
/// count squared: a few hundred steps on tempo's 60 members.
fn deps_first(members: &[layout::Member]) -> Result<Vec<usize>, CliError> {
    let invalid = || CliError::Text { what: "invalid member index during dependency traversal" };
    let mut order: Vec<usize> = { Vec::with_capacity(members.len()) };
    // 0: not met, 1: being walked, 2: placed.
    let mut state: Vec<u8> = { Vec::with_capacity(members.len()) };
    state.extend(members.iter().map(|_| 0u8));
    // Each member being walked, with how many of its dependencies were looked at.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for start in 0..members.len() {
        let slot = state.get_mut(start).ok_or_else(invalid)?;
        if *slot != 0 {
            continue;
        }
        *slot = 1;
        stack.push((start, 0));
        while let Some((at, next)) = stack.last().copied() {
            match member_deps(members.get(at).ok_or_else(invalid)?).nth(next) {
                Some((to, _)) => {
                    if let Some(top) = stack.last_mut() {
                        top.1 += 1;
                    }
                    if let Some(slot) = state.get_mut(to).filter(|slot| **slot == 0) {
                        *slot = 1;
                        stack.push((to, 0));
                    }
                }
                None => {
                    stack.pop();
                    *state.get_mut(at).ok_or_else(invalid)? = 2;
                    order.push(at);
                }
            }
        }
    }
    Ok(order)
}

/// A member's units: its crate roots, the units of each member it depends on, and a finding on
/// a blaze-edition line naming the toolchain's crate.
///
/// `(members, listed)`: the layout's members and, by the same index, each member's units name
/// and source once made ([`deps_first`] makes a member's dependencies first). A dependency's
/// part is at the source the root's units list it by (`member_source`), so both records name
/// one part one way; one not made yet is a member this one is being walked from, a cycle.
fn member_units(
    name: Name,
    member: &layout::Member,
    _text: &str,
    toolchain: blaze_toolchain::ToolchainId,
    (members, listed): (&[layout::Member], &[Option<(Name, ContentId)>]),
) -> Result<Record, CliError> {
    let mut made = Record::new(name);
    let edition = crate::work::FileEdition::of_package(member.edition).byte();
    // Every crate root the graph makes a unit of is a part: the library, the binaries, and the
    // integration tests, examples and benches the layout read (`extras`: a unit whose root no
    // units record lists is `DriveError::NoPart` at its first want).
    let roots = member
        .lib
        .iter()
        .chain(member.bins.iter())
        .map(|target| &target.root)
        .chain(member.extras.iter().map(|extra| &extra.root));
    for root in roots {
        let file = Name::file(root.as_bytes());
        if made.parts.iter().any(|part| part.name == file) {
            continue;
        }
        made.parts.push(Part { name: file, locate: Locate::File { edition }, place: 0 });
        made.path(file, root.as_bytes(), false).map_err(|what| CliError::Text { what })?;
    }
    // Each workspace member it depends on, once (a dependency written in two tables is one
    // part): `run`'s closure follows these from the program's package (blaze-drive run_scope.rs).
    for (to, dep) in member_deps(member) {
        match listed.get(to).copied().flatten() {
            Some((units, source)) => {
                if !made.parts.iter().any(|part| part.name == units) {
                    made.parts.push(Part { name: units, locate: Locate::Source(source), place: 0 });
                }
            }
            None => {
                let back = members.get(to).map_or("", |to| to.name.as_str());
                let words = std::fmt::format(core::format_args!(
                    "the package `{}` depends on `{back}`, a workspace member that depends back on it: a cycle of dependencies (dev-dependencies aside)",
                    member.name.as_str()
                ));
                made.find(UNREAD, (dep.span.start, dep.span.end), &[words.as_str()]);
            }
        }
    }
    made.parts.sort_unstable_by_key(|part| part.name);
    // cargo's rule (blaze-manifest manifest.rs `InvalidManifest::NoTargets`): only a package with
    // no target of any kind is an error, a build script not counted. A package of benches only
    // or tests only is a package (turso's `perf/query-batch`, `postgres/tests`); a target the
    // layout refused is a target written, its own finding below. The layout is read with test
    // targets (`lay`), so `extras` holds every test, example and bench the manifest has.
    if member.lib.is_none()
        && member.bins.is_empty()
        && member.extras.is_empty()
        && member.refused_targets.is_empty()
    {
        made.find(
            UNREAD,
            (member.span.start, member.span.end),
            &["the package has no target: no library, binary, test, example or bench"],
        );
    }
    // Each test, example or bench target the layout refused is a finding on its table's line
    // (rule 3: left out, never quietly): it is in no unit, and the member's other targets and
    // every other member are read as before. The layout keeps them in manifest-byte order.
    for refused in member.refused_targets.iter() {
        let why = std::fmt::format(core::format_args!("{}", refused.why));
        made.find(
            TARGET_REFUSED,
            (refused.at.start, refused.at.end),
            &[
                refused.kind.table(),
                "\x1f",
                refused.target.as_str(),
                "\x1f",
                member.name.as_str(),
                "\x1f",
                why.as_str(),
            ],
        );
    }
    // What reads the units sees what each crate is given with nothing in the manifest, by the
    // one rule (blaze-unit-graph `implicit`), and from which toolchain: the toolchain's id is in
    // this record's output and in no other key (toolchain.md, section 1).
    let mut out = blaze_ids::Hasher::new(UNITS_OUT_DOMAIN);
    out.update(&parts_out(&made.parts).0).update(&toolchain.0).update(&[0]); // Rust units retain an absent-Blaze tag.
    // A binary, an integration test, an example and a bench are given what a library is.
    let like_lib = member.bins.len() + member.extras.len();
    let kinds = member
        .lib
        .iter()
        .map(|lib| if lib.proc_macro { UnitKind::ProcMacro } else { UnitKind::Lib })
        .chain((0..like_lib).map(|_| UnitKind::Lib));
    for kind in kinds {
        let given = implicit(member.edition, &kind);
        let std = 0; // Rust units keep their original absent-Blaze tag.
        out.update(&[std, u8::from(given.proc_macro)]).update(given.prelude.module().as_bytes());
    }
    made.out = out.finish();
    Ok(made)
}

/// Copies the root or member record for the task from the request's layout.
pub(crate) fn run(laid: &Laid<'_>, task: &Task) -> Result<Did, CliError> {
    let made = if task.name == laid.root.name {
        &laid.root
    } else {
        let Some((_, made)) = laid.members.iter().find(|(name, _)| *name == task.name) else {
            return Err(CliError::Text {
                what: "a units task of a manifest the workspace's layout does not list",
            });
        };
        made
    };
    copy_units(laid, made, task.source)
}

pub(crate) fn copy_units(
    laid: &Laid<'_>,
    made: &Record,
    source: ContentId,
) -> Result<Did, CliError> {
    let mut record = made.clone();
    if made.name == laid.root.name {
        let bytes = WorkspaceUnits::pack(&laid.members, source)?;
        record.payload.extend_from_slice(&bytes);
    }
    Ok(Did::Done(record))
}

impl crate::work::Record {
    /// A finding of `rule` at `at`, its message the pieces in order.
    pub(crate) fn find(&mut self, rule: u16, at: (u32, u32), pieces: &[&str]) {
        let start = self.messages.len();
        for piece in pieces {
            self.messages.extend_from_slice(piece.as_bytes());
        }
        self.findings.push((rule, at.0, at.1, start, self.messages.len()));
    }
}

#[cfg(test)]
mod tests {

    use crate::own_process::TestValue;
    use std::path::Path;
    use tempfile::{TempDir, tempdir_in};

    use super::{
        ActiveManifestGuard, ActivePackagesGuard, CliError, ContentId, Laid, Locate, Name, Part,
        Record, Rows, UNREAD, UnitKind, WorkspaceUnits, active_manifest_path,
        build_dep_package_names, emit_proc_macro_lock_files, lay, lay_with_manifest, lock_path_for,
        manifest_start_dir, parts_out, script_closure_digests, sweep,
    };
    use crate::sweep::FromMeta;

    fn checkout(files: &[(&str, &str)]) -> TempDir {
        let root = tempdir_in(".").expect("checkout");
        for &(path, text) in files {
            write(root.path(), path, text.as_bytes());
        }
        root
    }

    fn write(root: &Path, path: &str, bytes: &[u8]) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(file, bytes).expect("write checkout");
    }

    #[test]
    fn workspace_units_round_trip_preserves_member_cutoffs() {
        let source = ContentId::of("workspace units test", b"layout");
        let mut members = blaze_run::guarded::GuardedVec::new();
        for path in [b"b/Cargo.toml".as_slice(), b"a/Cargo.toml"] {
            let name = Name::manifest(path);
            let mut member = Record::new(name);
            member.parts.push(Part {
                name: Name::file(path),
                locate: Locate::File { edition: 0 },
                place: 10,
            });
            member.find(UNREAD, (4, 8), &["one manifest finding"]);
            member.out = parts_out(&member.parts);
            members.push((name, member));
        }
        let bytes = { WorkspaceUnits::pack(&members, source) }.must("packed units");
        let packed = WorkspaceUnits::open(&bytes).must("whole workspace units");
        assert_eq!(packed.len(), members.len());
        for (name, made) in members.iter() {
            let idx = packed.index(*name).must("member index");
            assert_eq!(packed.out(idx).must("member digest"), made.out);
            let record = packed.member(idx).must("whole member units");
            assert_eq!(record.name, *name);
            assert_eq!(record.source, source);
            assert_eq!(record.out, made.out);
            assert_eq!(record.parts().next(), made.parts.first().copied());
            assert_eq!(record.findings().next().must("finding").message, b"one manifest finding");
        }
        members[0].1.parts[0].locate = Locate::File { edition: 4 };
        members[0].1.out = parts_out(&members[0].1.parts);
        let edited = { WorkspaceUnits::pack(&members, source) }.must("packed edit");
        let edited = WorkspaceUnits::open(&edited).must("whole edited units");
        let unchanged = packed.index(members[1].0).must("unchanged member");
        let changed = packed.index(members[0].0).must("changed member");
        assert_eq!(
            packed.out(unchanged).must("original digest"),
            edited.out(unchanged).must("edited digest")
        );
        assert_ne!(
            packed.out(changed).must("original digest"),
            edited.out(changed).must("edited digest")
        );
    }

    const HELLO: &str = "[package]\nname = \"hello-world\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nserde = \"1\"\n";

    /// An external dependency asks the unit graph to read the lockfile.
    #[test]
    fn an_external_dependency_reads_the_lockfile() {
        let checkout = checkout(&[
            ("Cargo.toml", HELLO),
            ("src/main.rs", "fn main() {}"),
            ("Cargo.lock", "version = 4\n"),
        ]);
        let root = checkout.path();
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root,
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .must("laid");
        let [(_, member)] = laid.members.as_slice() else { panic!("one member") };
        assert!(member.findings.is_empty());
        // An outside dependency is the unit-graph job's to read: nothing is said of it here, but
        // the lock is read (the control of the stale lock left unread above).
        assert!(
            laid.root.findings.iter().all(|finding| finding.0 == crate::fetch::LOCK_UNREAD),
            "{:?}",
            core::str::from_utf8(&laid.root.messages)
        );
        let read: std::vec::Vec<&str> = rows.rows.iter().map(|leaf| rows.path(leaf)).collect();
        assert!(read.contains(&"Cargo.lock"), "{read:?}");
    }

    #[test]
    fn a_rust_edition_package_naming_bstd_keeps_its_line() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[package]\nname = \"hello-world\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nbstd = { package = \"blaze-std\", path = \"../blaze-std\" }\n",
            ),
            ("src/main.rs", "fn main() {}"),
            ("Cargo.lock", "version = 4\n"),
        ]);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .expect("layout");
        let [(_, member)] = laid.members.as_slice() else { panic!("one member") };
        assert!(member.findings.is_empty());
        assert!(laid.root.findings.iter().all(|finding| finding.0 == crate::fetch::LOCK_UNREAD));
        assert!(rows.rows.iter().any(|leaf| rows.path(leaf) == "Cargo.lock"));
    }

    #[test]
    fn script_build_edges_include_legacy_tables_and_resolve_aliases() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace.dependencies]\nhelper = { package = \"real-helper\", version = \"1\" }\n",
            ),
            (
                "app/Cargo.toml",
                "[dependencies]\nruntime = \"1\"\n[build_dependencies]\nhelper.workspace = true\n[target.'cfg(unix)'.build_dependencies]\nnative = { package = \"real-native\", version = \"1\" }\n",
            ),
            (
                "vendor/Cargo.toml",
                "[workspace.dependencies]\nhelper = { package = \"nested-helper\", version = \"1\" }\n",
            ),
            ("vendor/libs/pkg/Cargo.toml", "[build-dependencies]\nhelper.workspace = true\n"),
            (
                "other/Cargo.toml",
                "[package]\nworkspace = \"../vendor\"\n[build-dependencies]\nhelper.workspace = true\n",
            ),
        ]);
        let names = build_dep_package_names(root.path(), "app", blaze_world::PathKind::Member)
            .expect("build dependencies");
        assert!(names.contains("real-helper"));
        assert!(names.contains("real-native"));
        assert!(!names.contains("helper"));
        assert!(!names.contains("runtime"));
        assert!(
            build_dep_package_names(root.path(), "missing", blaze_world::PathKind::Member).is_err()
        );
        for dir in ["vendor/libs/pkg", "other"] {
            let names = build_dep_package_names(root.path(), dir, blaze_world::PathKind::External)
                .expect("nested workspace");
            assert!(names.contains("nested-helper"));
            assert!(!names.contains("real-helper"));
        }
    }

    #[test]
    fn selected_package_bypasses_unrelated_registry_deps_and_unlocked_siblings() {
        let root_toml = "[workspace]\nresolver = \"2\"\nmembers = [\"crates/leaf\", \"crates/core_lib\", \"crates/other\"]\n";
        let leaf_toml = "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncore_lib = { path = \"../core_lib\" }\n";
        let core_toml = "[package]\nname = \"core_lib\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dev-dependencies]\next = \"1.0.0\"\n";
        let other_toml = "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\next = \"1.0.0\"\n";
        let lock = "version = 4\n[[package]]\nname = \"core_lib\"\nversion = \"0.1.0\"\n[[package]]\nname = \"ext\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"0000000000000000000000000000000000000000000000000000000000000000\"\n[[package]]\nname = \"other\"\nversion = \"0.1.0\"\ndependencies = [\"ext\"]\n";
        let root = checkout(&[
            ("Cargo.toml", root_toml),
            ("Cargo.lock", lock),
            ("crates/leaf/Cargo.toml", leaf_toml),
            ("crates/leaf/src/lib.rs", "pub fn f() -> u32 { core_lib::v() }\n"),
            ("crates/core_lib/Cargo.toml", core_toml),
            ("crates/core_lib/src/lib.rs", "pub fn v() -> u32 { 1 }\n"),
            ("crates/other/Cargo.toml", other_toml),
            ("crates/other/src/lib.rs", "pub fn o() {}\n"),
        ]);
        let run_lay = |selected: &[&str]| {
            let mut rows = Rows::new();
            let _guard = ActivePackagesGuard::enter_with_tests(selected, true);
            let locks = crate::fetch::FetchStorage::default();
            let laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("lay");
            (
                laid.parts.is_some(),
                laid.root.findings.iter().any(|finding| finding.0 == crate::fetch::LOCK_UNREAD),
                laid.selected_members.as_ref().map(|v| v.len()),
                rows.rows.iter().any(|leaf| rows.path(leaf) == "Cargo.lock"),
            )
        };
        let (parts, unread, selected, lock_read) = run_lay(&["leaf"]);
        assert!(parts && !unread && !lock_read);
        assert_eq!(selected, Some(2));
        let (parts, unread, selected, lock_read) = run_lay(&["other"]);
        assert!(parts && !unread && lock_read);
        assert_eq!(selected, Some(1));
        let (parts, unread, selected, lock_read) = run_lay(&[]);
        assert!(!parts && unread && lock_read);
        assert_eq!(selected, None);
    }

    #[test]
    fn build_script_unit_graph_key_matches_deps_digest_rule21() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/app\", \"crates/normal-dep\", \"crates/build-dep\", \"crates/dev-dep\"]\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"build-dep\", \"normal-dep\"]\n[[package]]\nname = \"normal-dep\"\nversion = \"0.1.0\"\n[[package]]\nname = \"build-dep\"\nversion = \"0.1.0\"\ndependencies = [\"dev-dep\"]\n[[package]]\nname = \"dev-dep\"\nversion = \"0.1.0\"\n",
            ),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n[dependencies]\nnormal-dep = { path = \"../normal-dep\" }\n[build-dependencies]\nbuild-dep = { path = \"../build-dep\" }\n",
            ),
            ("crates/app/src/lib.rs", ""),
            ("crates/app/build.rs", "fn main() {}\n"),
            (
                "crates/normal-dep/Cargo.toml",
                "[package]\nname = \"normal-dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/normal-dep/src/lib.rs", "pub fn n1() {}\n"),
            (
                "crates/build-dep/Cargo.toml",
                "[package]\nname = \"build-dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dev-dependencies]\ndev-dep = { path = \"../dev-dep\" }\n",
            ),
            ("crates/build-dep/src/lib.rs", "pub fn b1() {}\n"),
            (
                "crates/dev-dep/Cargo.toml",
                "[package]\nname = \"dev-dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/dev-dep/src/lib.rs", "pub fn d1() {}\n"),
        ]);
        let snapshot = || {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("layout");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
            let lock = laid.lock.as_ref().expect("lock").lock;
            let members = laid.parts.as_ref().expect("parts").member_dirs();
            let app_id = lock.named("app").next().expect("app in lock");
            let bdep_id = lock.named("build-dep").next().expect("build-dep in lock");
            let mut bs_deps = Vec::new();
            bs_deps.push(blaze_unit_graph::UnitDep {
                name: String::from("build_dep"),
                unit: blaze_unit_graph::UnitId(1),
            });
            let mut units = Vec::new();
            units.push(blaze_unit_graph::Unit {
                package: app_id,
                name: String::from("app"),
                version: String::from("0.1.0"),
                kind: UnitKind::BuildScript,
                for_host: true,
                feature_side: blaze_unit_graph::HostFeatureSide::Target,
                edition: edition::PackageEdition::DEFAULT,
                crate_name: String::from("build_script_build"),
                root: String::from("build.rs"),
                features: Vec::new(),
                cfg: Vec::new(),
                deps: bs_deps,
                build_script: None,
                links: None,
            });
            units.push(blaze_unit_graph::Unit {
                package: bdep_id,
                name: String::from("build-dep"),
                version: String::from("0.1.0"),
                kind: UnitKind::Lib,
                for_host: true,
                feature_side: blaze_unit_graph::HostFeatureSide::Host,
                edition: edition::PackageEdition::DEFAULT,
                crate_name: String::from("build_dep"),
                root: String::from("src/lib.rs"),
                features: Vec::new(),
                cfg: Vec::new(),
                deps: Vec::new(),
                build_script: None,
                links: None,
            });
            let graph = blaze_unit_graph::UnitGraph {
                units,
                resolver: blaze_unit_graph::Resolver::V2,
                meta: Vec::new(),
                left_out: Vec::new(),
            };
            let files = crate::macro_files::script_files_digest_in_dir(
                root.path(),
                "crates/app",
                "build.rs",
            )
            .expect("script files");
            let deps = blaze_proc_macro::script_unit::script_deps_digest_with(
                &graph,
                None,
                lock,
                blaze_unit_graph::UnitId(0),
                |dep_pkg| {
                    let member =
                        members.iter().find(|p| p.id == dep_pkg).expect("build dependency member");
                    crate::macro_files::package_files_digest_in_dir(
                        root.path(),
                        member.dir.as_str(),
                    )
                },
            )
            .expect("deps");
            let subject =
                crate::script_modules::subject(crate::scripts::RanAs::Native, "app", "0.1.0", &[]);
            let mut hasher =
                blaze_ids::Hasher::new("units test: script module subject + files + deps");
            hasher.update(&subject.0);
            for part in [Some(files.as_str()), deps.as_deref()] {
                let part = part.unwrap_or("");
                hasher.update(&u64::try_from(part.len()).expect("part length").to_le_bytes());
                hasher.update(part.as_bytes());
            }
            (source, hasher.finish())
        };
        let baseline = snapshot();
        write(root.path(), "crates/normal-dep/src/lib.rs", b"pub fn n2() {}\n");
        assert_eq!(baseline, snapshot(), "normal dependency edit cannot change script key");
        write(root.path(), "crates/normal-dep/src/lib.rs", b"pub fn n1() {}\n");
        write(root.path(), "crates/dev-dep/src/lib.rs", b"pub fn d2() {}\n");
        assert_eq!(baseline, snapshot(), "build-dependency's dev dep cannot change script key");
        write(root.path(), "crates/dev-dep/src/lib.rs", b"pub fn d1() {}\n");
        write(root.path(), "crates/build-dep/src/lib.rs", b"pub fn b2() {}\n");
        let build = snapshot();
        assert_ne!(baseline.0, build.0, "build dependency edit changes units source");
        assert_ne!(baseline.1, build.1, "build dependency edit changes script closure");
        write(root.path(), "crates/build-dep/src/lib.rs", b"pub fn b1() {}\n");
        write(root.path(), "crates/app/build.rs", b"fn main() { /* v2 */ }\n");
        let script = snapshot();
        assert_ne!(baseline.0, script.0, "build.rs edit changes units source");
        assert_ne!(baseline.1, script.1, "build.rs edit changes script closure");
    }

    #[test]
    fn patch_and_transitive_path_packages_track_leaves_and_resolve_unit_graph() {
        struct NoRecords;
        impl<'a> blaze_unit_graph::Records<'a> for NoRecords {
            fn record(&mut self, _: &blaze_fetch::SourceId<'_>) -> Option<&'a [u8]> {
                None
            }
        }
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/app\"]\nexclude = [\"vendor/patched\", \"vendor/helper\", \"vendor/unused\"]\n[patch.crates-io]\npatched = { path = \"vendor/patched\" }\nunused = { path = \"vendor/unused\" }\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"patched\"]\n[[package]]\nname = \"patched\"\nversion = \"1.0.0\"\ndependencies = [\"helper\"]\n[[package]]\nname = \"helper\"\nversion = \"0.1.0\"\n",
            ),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\npatched = \"1.0\"\n",
            ),
            ("crates/app/src/lib.rs", "pub fn f() {}\n"),
            (
                "vendor/patched/Cargo.toml",
                "[package]\nname = \"patched\"\nversion = \"1.0.0\"\nedition = \"2021\"\n[dependencies]\nhelper = { path = \"../helper\" }\n",
            ),
            ("vendor/patched/src/lib.rs", "pub fn p() {}\n"),
            (
                "vendor/helper/Cargo.toml",
                "[package]\nname = \"helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/helper/src/lib.rs", "pub fn h() {}\n"),
            (
                "vendor/unused/Cargo.toml",
                "[package]\nname = \"unused\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/unused/src/lib.rs", ""),
        ]);
        let snapshot = || {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let mut laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("lay");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
            let tracked: std::vec::Vec<_> = rows
                .rows
                .iter()
                .filter(|l| !l.absent())
                .map(|l| std::string::String::from(rows.path(l)))
                .collect();
            let roots: std::vec::Vec<_> = laid.path_roots.iter().map(|(p, _)| p.clone()).collect();
            let parts = laid.parts.take().expect("parts");
            let lock = laid.lock.as_ref().expect("lock");
            let desc = || blaze_unit_graph::TargetDesc {
                triple: String::from("aarch64-apple-darwin"),
                cfg: Vec::new(),
            };
            let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), false);
            let dirs: std::vec::Vec<_> = graph
                .member_dirs()
                .iter()
                .map(|d| (std::string::String::from(d.dir.as_str()), d.kind))
                .collect();
            let made = blaze_drive::unit_graph_task::run(
                &graph.inputs(),
                lock.lock,
                NoRecords,
                blaze_fetch::pack::PackView::open_source_put,
                blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
            )
            .expect("graph");
            let blaze_drive::unit_graph_task::Entry::Made(made) = made else {
                panic!("graph needs no fetch")
            };
            let decoded = blaze_unit_graph::record::decode(made.record.as_slice()).expect("decode");
            let units: std::vec::Vec<_> = decoded
                .graph
                .units
                .iter()
                .map(|u| std::string::String::from(u.name.as_str()))
                .collect();
            (source, tracked, roots, dirs, units)
        };
        let (source, tracked, roots, dirs, units) = snapshot();
        for name in ["vendor/patched/Cargo.toml", "vendor/helper/Cargo.toml"] {
            assert!(tracked.iter().any(|p| p == name), "{name} not tracked in {tracked:?}");
        }
        for name in ["vendor/patched/src/lib.rs", "vendor/helper/src/lib.rs"] {
            assert!(roots.iter().any(|p| p == name), "{name} not recorded in {roots:?}");
        }
        for (path, kind) in [
            ("crates/app", blaze_world::PathKind::Member),
            ("vendor/patched", blaze_world::PathKind::External),
            ("vendor/helper", blaze_world::PathKind::External),
        ] {
            assert!(
                dirs.iter().any(|(p, k)| p == path && *k == kind),
                "{path} missing from {dirs:?}"
            );
        }
        assert!(!dirs.iter().any(|(p, _)| p == "vendor/unused"), "{dirs:?}");
        for name in ["app", "patched", "helper"] {
            assert!(units.iter().any(|u| u == name), "{name} not resolved in {units:?}");
        }
        write(root.path(), "vendor/patched/Cargo.toml",
            b"[package]\nname = \"patched\"\nversion = \"1.0.0\"\nedition = \"2021\"\ndescription = \"edited\"\n[dependencies]\nhelper = { path = \"../helper\" }\n");
        assert_ne!(source, snapshot().0, "patched manifest must invalidate units source");
    }

    #[test]
    fn issue_2437_excluded_vendor_patch_and_nested_parent_path_dep_resolve_and_invalidate() {
        struct NoRecords;
        impl<'a> blaze_unit_graph::Records<'a> for NoRecords {
            fn record(&mut self, _: &blaze_fetch::SourceId<'_>) -> Option<&'a [u8]> {
                None
            }
        }
        fn resolved(
            root: &std::path::Path,
            manifest: Option<&str>,
        ) -> (
            ContentId,
            std::vec::Vec<std::string::String>,
            std::vec::Vec<std::string::String>,
            std::vec::Vec<std::string::String>,
        ) {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let mut laid = lay_with_manifest(
                root,
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
                manifest,
            )
            .expect("lay");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let source = sweep::units_source(rows.rows.iter().map(|l| (rows.path(l), l)));
            let reads = rows.rows.iter().map(|l| std::string::String::from(rows.path(l))).collect();
            let roots = laid.path_roots.iter().map(|(p, _)| p.clone()).collect();
            let parts = laid.parts.take().expect("parts");
            let lock = laid.lock.as_ref().expect("lock");
            let desc = || blaze_unit_graph::TargetDesc {
                triple: String::from("aarch64-apple-darwin"),
                cfg: Vec::new(),
            };
            let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), false);
            let made = blaze_drive::unit_graph_task::run(
                &graph.inputs(),
                lock.lock,
                NoRecords,
                blaze_fetch::pack::PackView::open_source_put,
                blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
            )
            .expect("graph");
            let blaze_drive::unit_graph_task::Entry::Made(made) = made else {
                panic!("expected graph")
            };
            let decoded = blaze_unit_graph::record::decode(made.record.as_slice()).expect("decode");
            let units = decoded
                .graph
                .units
                .iter()
                .map(|u| std::string::String::from(u.name.as_str()))
                .collect();
            (source, reads, roots, units)
        }
        let root = checkout(&[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncfg-if = \"1\"\n[workspace]\nmembers = [\".\"]\nexclude = [\"vendor/cfg-if\"]\n[patch.crates-io]\ncfg-if = { path = \"vendor/cfg-if\" }\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"cfg-if\"]\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
            (
                "vendor/cfg-if/Cargo.toml",
                "[package]\nname = \"cfg-if\"\nversion = \"1.0.4\"\nedition = \"2018\"\n",
            ),
            ("vendor/cfg-if/src/lib.rs", ""),
        ]);
        let (before, _, roots, units) = resolved(root.path(), None);
        assert!(roots.contains(&"vendor/cfg-if/src/lib.rs".to_owned()), "{roots:?}");
        assert!(units.contains(&"cfg-if".to_owned()), "{units:?}");
        write(root.path(), "vendor/cfg-if/Cargo.toml",
            b"[package]\nname = \"cfg-if\"\nversion = \"1.0.4\"\nedition = \"2018\"\ndescription = \"edited\"\n");
        assert_ne!(before, resolved(root.path(), None).0, "patch manifest edit invalidates source");

        let nested = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"libs/*\"]\nexclude = [\"workspaces/w\"]\n[workspace.package]\nversion = \"0.2.0\"\nedition = \"2021\"\n",
            ),
            (
                "libs/inner/Cargo.toml",
                "[package]\nname = \"inner\"\nversion.workspace = true\nedition.workspace = true\n",
            ),
            ("libs/inner/src/lib.rs", "pub fn inner() {}\n"),
            (
                "vendor/cfg-if/Cargo.toml",
                "[package]\nname = \"cfg-if\"\nversion = \"1.0.4\"\nedition = \"2018\"\n",
            ),
            ("vendor/cfg-if/src/lib.rs", ""),
            (
                "workspaces/w/Cargo.toml",
                "[workspace]\nmembers = [\"app\"]\nresolver = \"2\"\n[patch.crates-io]\ncfg-if = { path = \"../../vendor/cfg-if\" }\n",
            ),
            (
                "workspaces/w/Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"cfg-if\", \"inner\"]\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n[[package]]\nname = \"inner\"\nversion = \"0.2.0\"\n",
            ),
            (
                "workspaces/w/.cargo/config.toml",
                "[build]\nrustflags = [\"--cfg\", \"nested_ws\"]\n",
            ),
            (
                "workspaces/w/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ninner = { path = \"../../../libs/inner\" }\ncfg-if = \"1\"\n",
            ),
            ("workspaces/w/app/src/lib.rs", "pub fn app() {}\n"),
        ]);
        let (before, reads, roots, units) =
            resolved(nested.path(), Some("workspaces/w/Cargo.toml"));
        for path in ["libs/inner/src/lib.rs", "vendor/cfg-if/src/lib.rs"] {
            assert!(roots.iter().any(|root| root == path), "{path} absent from {roots:?}");
        }
        for path in
            ["workspaces/w/Cargo.lock", "workspaces/w/.cargo/config.toml", "libs/inner/Cargo.toml"]
        {
            assert!(reads.iter().any(|read| read == path), "{path} absent from {reads:?}");
        }
        for name in ["inner", "cfg-if"] {
            assert!(units.iter().any(|unit| unit == name), "{name} absent from {units:?}");
        }
        write(nested.path(), "libs/inner/Cargo.toml",
            b"[package]\nname = \"inner\"\nversion.workspace = true\nedition.workspace = true\ndescription = \"changed\"\n");
        assert_ne!(before, resolved(nested.path(), Some("workspaces/w/Cargo.toml")).0);

        let outside = checkout(&[
            (
                "Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ncfg-if = \"1\"\n[patch.crates-io]\ncfg-if = { path = \"../outside/cfg-if\" }\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"cfg-if\"]\n[[package]]\nname = \"cfg-if\"\nversion = \"1.0.4\"\n",
            ),
            ("src/main.rs", "fn main() {}\n"),
        ]);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let mut laid = lay(
            outside.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .expect("lay outside patch");
        let source = sweep::units_source(rows.rows.iter().map(|l| (rows.path(l), l)));
        let parts = laid.parts.take().expect("parts");
        let lock = laid.lock.as_ref().expect("lock");
        let desc = || blaze_unit_graph::TargetDesc {
            triple: String::from("aarch64-apple-darwin"),
            cfg: Vec::new(),
        };
        let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), false);
        let result = blaze_drive::unit_graph_task::run(
            &graph.inputs(),
            lock.lock,
            NoRecords,
            blaze_fetch::pack::PackView::open_source_put,
            blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
        );
        match result {
            Err(blaze_drive::unit_graph_task::UnitGraphTaskError::Resolve(
                blaze_unit_graph::UnitError::PathOutsideAnchor { package, dep, path },
            )) => assert_eq!(
                (package.as_str(), dep.as_str(), path.as_str()),
                ("[patch.crates-io]", "cfg-if", "../outside/cfg-if")
            ),
            Err(why) => panic!("outside-anchor patch must be refused by anchor rule, got {why}"),
            Ok(_) => panic!("outside-anchor patch was accepted"),
        }
    }

    #[test]
    fn member_proc_macro_lock_dev_dep_closure_gets_macro_files_and_identify_succeeds() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/unibind\", \"crates/unibind-backend\", \"crates/unibind-test-support\", \"crates/unrelated\"]\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"unibind\"\nversion = \"0.1.0\"\ndependencies = [\"unibind-backend\"]\n[[package]]\nname = \"unibind-backend\"\nversion = \"0.1.0\"\ndependencies = [\"unibind-test-support\"]\n[[package]]\nname = \"unibind-test-support\"\nversion = \"0.1.0\"\n[[package]]\nname = \"unrelated\"\nversion = \"0.1.0\"\n",
            ),
            (
                "crates/unibind/Cargo.toml",
                "[package]\nname = \"unibind\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\nproc-macro = true\n[dev-dependencies]\nunibind-backend = { path = \"../unibind-backend\" }\n",
            ),
            ("crates/unibind/src/lib.rs", ""),
            (
                "crates/unibind-backend/Cargo.toml",
                "[package]\nname = \"unibind-backend\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nunibind-test-support = { path = \"../unibind-test-support\" }\n",
            ),
            ("crates/unibind-backend/src/lib.rs", ""),
            (
                "crates/unibind-test-support/Cargo.toml",
                "[package]\nname = \"unibind-test-support\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/unibind-test-support/src/lib.rs", "pub fn s1() {}\n"),
            (
                "crates/unrelated/Cargo.toml",
                "[package]\nname = \"unrelated\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/unrelated/src/lib.rs", ""),
        ]);
        let snapshot = || {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("lay");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let source = sweep::units_source(rows.rows.iter().map(|l| (rows.path(l), l)));
            let macro_dirs: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFiles)
                .filter(|l| !l.absent())
                .map(|l| std::string::String::from(rows.path(l)))
                .collect();
            let lock = laid.lock.as_ref().expect("lock").lock;
            let parts = laid.parts.as_ref().expect("parts");
            let place = crate::macros::Place {
                home_root: None,
                checkout: "",
                members: Some(parts.member_dirs()),
                rows: &rows,
            };
            let locked = blaze_proc_macro::module::LockedPackages::of(lock);
            let pkg_id = lock.named("unibind").next().expect("unibind in lock");
            let unit = blaze_unit_graph::Unit {
                package: pkg_id,
                name: String::from("unibind"),
                version: String::from("0.1.0"),
                kind: UnitKind::ProcMacro,
                for_host: true,
                feature_side: blaze_unit_graph::HostFeatureSide::Host,
                edition: edition::PackageEdition::DEFAULT,
                crate_name: String::from("unibind"),
                root: String::from("src/lib.rs"),
                features: Vec::new(),
                cfg: Vec::new(),
                deps: Vec::new(),
                build_script: None,
                links: None,
            };
            let empty_git = Default::default();
            let empty_graph = blaze_unit_graph::UnitGraph {
                units: Vec::new(),
                resolver: blaze_unit_graph::Resolver::V2,
                meta: Vec::new(),
                left_out: Vec::new(),
            };
            let identity = blaze_world::procs::identify(
                lock,
                &locked,
                &empty_git,
                &empty_graph,
                &unit,
                "test-compiler",
                |id| Ok(place.member_files(id)),
            )
            .expect("identify io")
            .expect("identify across dev-dep lock closure");
            (source, macro_dirs, identity.with_id(blaze_proc_macro::module::module_key))
        };
        let (source, mut dirs, key) = snapshot();
        let len = dirs.len();
        dirs.sort_unstable();
        dirs.dedup();
        assert_eq!(dirs.len(), len, "no duplicate MacroFiles rows: {dirs:?}");
        for dir in ["crates/unibind", "crates/unibind-backend", "crates/unibind-test-support"] {
            assert!(dirs.iter().any(|p| p == dir), "{dir} missing from {dirs:?}");
        }
        assert!(!dirs.iter().any(|p| p == "crates/unrelated"), "{dirs:?}");
        write(root.path(), "crates/unibind-test-support/src/lib.rs", b"pub fn s2() {}\n");
        let (after, _, after_key) = snapshot();
        assert_ne!(source, after, "transitive dev dependency moves units source");
        assert_eq!(
            key, after_key,
            "uncompiled dev dependency leaves graph-scoped module identity intact"
        );
    }

    #[test]
    fn registry_proc_macro_patched_lock_deps_get_macro_files_and_identify_succeeds() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/app\", \"crates/patched-member\"]\nexclude = [\"vendor/sqlx-postgres\", \"vendor/aws-lc-sys\", \"vendor/rasn-derive-impl\", \"vendor/patched-runtime\"]\n[patch.crates-io]\nsqlx-postgres = { path = \"vendor/sqlx-postgres\" }\nrasn-derive-impl = { path = \"vendor/rasn-derive-impl\" }\npatched-member = { path = \"crates/patched-member\" }\npatched-runtime = { path = \"vendor/patched-runtime\" }\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"sqlx-macros\", \"rasn-derive\", \"tokio-rt\"]\n[[package]]\nname = \"tokio-rt\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"3333333333333333333333333333333333333333333333333333333333333333\"\ndependencies = [\"patched-runtime\"]\n[[package]]\nname = \"patched-runtime\"\nversion = \"1.0.0\"\n[[package]]\nname = \"sqlx-macros\"\nversion = \"0.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\ndependencies = [\"sqlx-postgres\", \"patched-member\"]\n[[package]]\nname = \"sqlx-postgres\"\nversion = \"0.9.0\"\ndependencies = [\"aws-lc-sys\"]\n[[package]]\nname = \"aws-lc-sys\"\nversion = \"0.30.0\"\n[[package]]\nname = \"patched-member\"\nversion = \"0.1.0\"\n[[package]]\nname = \"rasn-derive\"\nversion = \"0.29.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"4444444444444444444444444444444444444444444444444444444444444444\"\ndependencies = [\"rasn-derive-impl\"]\n[[package]]\nname = \"rasn-derive-impl\"\nversion = \"0.29.0\"\n",
            ),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nsqlx-macros = \"0.9.0\"\nrasn-derive = \"0.29.0\"\ntokio-rt = \"1.0.0\"\n",
            ),
            ("crates/app/src/lib.rs", ""),
            (
                "crates/patched-member/Cargo.toml",
                "[package]\nname = \"patched-member\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/patched-member/src/lib.rs", ""),
            (
                "vendor/sqlx-postgres/Cargo.toml",
                "[package]\nname = \"sqlx-postgres\"\nversion = \"0.9.0\"\nedition = \"2021\"\n[dependencies]\naws-lc-sys = { path = \"../aws-lc-sys\" }\n",
            ),
            ("vendor/sqlx-postgres/src/lib.rs", ""),
            (
                "vendor/aws-lc-sys/Cargo.toml",
                "[package]\nname = \"aws-lc-sys\"\nversion = \"0.30.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/aws-lc-sys/src/lib.rs", "pub fn v1() {}\n"),
            (
                "vendor/rasn-derive-impl/Cargo.toml",
                "[package]\nname = \"rasn-derive-impl\"\nversion = \"0.29.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/rasn-derive-impl/src/lib.rs", ""),
            (
                "vendor/patched-runtime/Cargo.toml",
                "[package]\nname = \"patched-runtime\"\nversion = \"1.0.0\"\nedition = \"2021\"\n",
            ),
            ("vendor/patched-runtime/src/lib.rs", "pub fn rt_v1() {}\n"),
        ]);
        let snapshot = || {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("lay");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let source = sweep::units_source(rows.rows.iter().map(|l| (rows.path(l), l)));
            let lock = laid.lock.as_ref().expect("lock").lock;
            let parts = laid.parts.as_ref().expect("parts");
            let names = [("sqlx-macros", "0.9.0"), ("rasn-derive", "0.29.0")];
            let digests = emit_proc_macro_lock_files(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                names.into_iter(),
                lock,
                parts.member_dirs(),
                None,
                &mut rows,
            )
            .expect("closure");
            assert_eq!(
                source,
                sweep::units_source(rows.rows.iter().map(|l| (rows.path(l), l))),
                "post-graph macro reads must not move units source"
            );
            let dirs: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFiles)
                .filter(|l| !l.absent())
                .map(|l| std::string::String::from(rows.path(l)))
                .collect();
            let place = crate::macros::Place {
                home_root: None,
                checkout: "",
                members: Some(parts.member_dirs()),
                rows: &rows,
            };
            let locked = blaze_proc_macro::module::LockedPackages::of(lock);
            let empty_git = Default::default();
            let graph = blaze_unit_graph::UnitGraph {
                units: Vec::new(),
                resolver: blaze_unit_graph::Resolver::V2,
                meta: Vec::new(),
                left_out: Vec::new(),
            };
            let identities: std::vec::Vec<_> = names
                .iter()
                .map(|&(name, version)| {
                    let unit = blaze_unit_graph::Unit {
                        package: lock.named(name).next().expect("registry proc macro lock entry"),
                        name: String::from(name),
                        version: String::from(version),
                        kind: UnitKind::ProcMacro,
                        for_host: true,
                        feature_side: blaze_unit_graph::HostFeatureSide::Host,
                        edition: edition::PackageEdition::DEFAULT,
                        crate_name: String::from(name),
                        root: String::from("src/lib.rs"),
                        features: Vec::new(),
                        cfg: Vec::new(),
                        deps: Vec::new(),
                        build_script: None,
                        links: None,
                    };
                    let key = blaze_world::procs::identify(
                        lock,
                        &locked,
                        &empty_git,
                        &graph,
                        &unit,
                        "test-compiler",
                        |id| Ok(place.member_files(id)),
                    )
                    .expect("identify io")
                    .expect("pinned registry proc macro")
                    .with_id(blaze_proc_macro::module::module_key);
                    let subject = crate::macros::subject(&unit);
                    let digest =
                        digests.iter().find(|(s, _)| *s == subject).expect("macro closure").1;
                    (digest, key)
                })
                .collect();
            (source, dirs, identities)
        };
        let (source, mut dirs, keys) = snapshot();
        let count = dirs.len();
        dirs.sort_unstable();
        dirs.dedup();
        assert_eq!(dirs.len(), count, "duplicate post-graph rows: {dirs:?}");
        for name in [
            "vendor/sqlx-postgres",
            "vendor/aws-lc-sys",
            "vendor/rasn-derive-impl",
            "crates/patched-member",
        ] {
            assert!(dirs.iter().any(|p| p == name), "{name} absent from {dirs:?}");
        }
        for name in ["vendor/patched-runtime", "crates/app"] {
            assert!(!dirs.iter().any(|p| p == name), "{name} wrongly swept: {dirs:?}");
        }
        write(root.path(), "vendor/patched-runtime/src/lib.rs", b"pub fn rt_v2() {}\n");
        let runtime = snapshot();
        assert_eq!(source, runtime.0);
        assert_eq!(keys, runtime.2, "runtime-only patch must not move proc macros");
        write(root.path(), "vendor/aws-lc-sys/src/lib.rs", b"pub fn v2() {}\n");
        let (after_source, _, after) = snapshot();
        assert_eq!(source, after_source, "registry macro patch stays out of units source");
        assert_ne!(keys[0], after[0], "sqlx macro closure and key must move");
        assert_eq!(keys[1], after[1], "independent rasn macro closure and key stay");
    }

    #[test]
    fn manifest_path_apps_workspace_resolves_parent_path_deps_and_apps_lockfile() {
        let root = checkout(&[
            ("Cargo.toml", "[workspace]\nmembers = [\"crates/shared\"]\nresolver = \"2\"\n"),
            ("Cargo.lock", "version = 4\n[[package]]\nname = \"shared\"\nversion = \"0.1.0\"\n"),
            (
                "crates/shared/Cargo.toml",
                "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/shared/src/lib.rs", "pub fn answer() -> u32 { 42 }\n"),
            (
                "apps/Cargo.toml",
                "[workspace]\nmembers = [\"demo\"]\nresolver = \"2\"\n[workspace.dependencies]\nshared = { path = \"../crates/shared\" }\n",
            ),
            (
                "apps/Cargo.lock",
                "version = 4\n[[package]]\nname = \"demo\"\nversion = \"0.1.0\"\ndependencies = [\"shared\"]\n[[package]]\nname = \"shared\"\nversion = \"0.1.0\"\n",
            ),
            (
                "apps/demo/Cargo.toml",
                "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nshared.workspace = true\n",
            ),
            ("apps/demo/src/main.rs", "fn main() { let _ = shared::answer(); }\n"),
        ]);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay_with_manifest(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
            Some("apps/Cargo.toml"),
        )
        .expect("apps workspace layout");
        assert!(laid.root.findings.is_empty(), "{:?}", core::str::from_utf8(&laid.root.messages));
        let [(member_name, _)] = laid.members.as_slice() else { panic!("one demo member") };
        assert_eq!(*member_name, Name::manifest(b"apps/demo/Cargo.toml"));
        assert!(laid.path_roots.iter().any(|(path, _)| *path == "crates/shared/src/lib.rs"));
        assert!(laid.lock.is_some());
        let dirs = laid.parts.as_ref().expect("apps lock matches").member_dirs();
        assert!(
            dirs.iter()
                .any(|d| d.dir.as_str() == "apps/demo" && d.kind == blaze_world::PathKind::Member)
        );
        assert!(dirs.iter().any(
            |d| d.dir.as_str() == "crates/shared" && d.kind == blaze_world::PathKind::External
        ));
        let read_paths: std::vec::Vec<_> = rows.rows.iter().map(|leaf| rows.path(leaf)).collect();
        assert!(read_paths.contains(&"apps/Cargo.lock"));
        assert!(!read_paths.contains(&"Cargo.lock"));
        {
            let _guard = ActiveManifestGuard::enter(Some("apps/Cargo.toml"));
            let mut guarded_rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let guarded = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut guarded_rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("guarded layout");
            assert!(guarded.root.findings.is_empty());
            let [(name, _)] = guarded.members.as_slice() else { panic!("guarded demo member") };
            assert_eq!(*name, Name::manifest(b"apps/demo/Cargo.toml"));
        }
        assert_eq!(active_manifest_path(), None);
    }

    #[test]
    fn non_test_package_scope_prunes_dev_and_disabled_opt_build_scripts() {
        struct NoRecords;
        impl<'a> blaze_unit_graph::Records<'a> for NoRecords {
            fn record(&mut self, _: &blaze_fetch::SourceId<'_>) -> Option<&'a [u8]> {
                None
            }
        }
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/app\", \"crates/dep_a\", \"crates/app_dev\", \"crates/broken_dev\", \"crates/opt_dep\", \"crates/other\"]\nresolver = \"2\"\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"app_dev\", \"dep_a\"]\n[[package]]\nname = \"app_dev\"\nversion = \"0.1.0\"\n[[package]]\nname = \"broken_dev\"\nversion = \"0.1.0\"\n[[package]]\nname = \"dep_a\"\nversion = \"0.1.0\"\ndependencies = [\"broken_dev\", \"opt_dep\"]\n[[package]]\nname = \"opt_dep\"\nversion = \"0.1.0\"\n[[package]]\nname = \"other\"\nversion = \"0.1.0\"\ndependencies = [\"dep_a\"]\n",
            ),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[[bin]]\nname = \"app\"\npath = \"src/main.rs\"\n[dependencies]\ndep_a = { path = \"../dep_a\" }\n[dev-dependencies]\napp_dev = { path = \"../app_dev\" }\n",
            ),
            ("crates/app/src/main.rs", "fn main() { let _ = dep_a::v(); }\n"),
            (
                "crates/dep_a/Cargo.toml",
                "[package]\nname = \"dep_a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nopt_dep = { path = \"../opt_dep\", optional = true }\n[dev-dependencies]\nbroken_dev = { path = \"../broken_dev\" }\n",
            ),
            ("crates/dep_a/src/lib.rs", "pub fn v() -> u32 { 1 }\n"),
            (
                "crates/app_dev/Cargo.toml",
                "[package]\nname = \"app_dev\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
            ),
            ("crates/app_dev/build.rs", "fn main() {}\n"),
            ("crates/app_dev/src/lib.rs", "pub fn helper() -> u32 { 2 }\n"),
            (
                "crates/broken_dev/Cargo.toml",
                "[package]\nname = \"broken_dev\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
            ),
            ("crates/broken_dev/build.rs", "fn main() { panic!(\"must never run\"); }\n"),
            ("crates/broken_dev/src/lib.rs", "pub fn broken() {}\n"),
            (
                "crates/opt_dep/Cargo.toml",
                "[package]\nname = \"opt_dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n",
            ),
            ("crates/opt_dep/build.rs", "fn main() { panic!(\"must never run\"); }\n"),
            ("crates/opt_dep/src/lib.rs", "pub fn opt() {}\n"),
            (
                "crates/other/Cargo.toml",
                "[package]\nname = \"other\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ndep_a = { path = \"../dep_a\", features = [\"opt_dep\"] }\n",
            ),
            ("crates/other/src/lib.rs", "pub fn o() -> u32 { dep_a::v() }\n"),
        ]);
        let run_case = |selected: &[&str], tests: bool| {
            let mut rows = Rows::new();
            let _guard = ActivePackagesGuard::enter_with_tests(selected, tests);
            let locks = crate::fetch::FetchStorage::default();
            let mut laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("lay");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            let macro_files: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFile)
                .map(|leaf| std::string::String::from(rows.path(leaf)))
                .collect();
            let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
            let parts = laid.parts.take().expect("parts");
            let lock = laid.lock.as_ref().expect("lock");
            let desc = || blaze_unit_graph::TargetDesc {
                triple: String::from("aarch64-apple-darwin"),
                cfg: Vec::new(),
            };
            let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), tests);
            let made = blaze_drive::unit_graph_task::run(
                &graph.inputs(),
                lock.lock,
                NoRecords,
                blaze_fetch::pack::PackView::open_source_put,
                blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
            )
            .expect("unit graph");
            let blaze_drive::unit_graph_task::Entry::Made(made) = made else {
                panic!("expected graph")
            };
            let decoded = blaze_unit_graph::record::decode(made.record.as_slice()).expect("decode");
            let units: std::vec::Vec<_> = decoded
                .graph
                .units
                .iter()
                .map(|u| std::string::String::from(u.name.as_str()))
                .collect();
            let scripts: std::vec::Vec<_> = decoded
                .graph
                .units
                .iter()
                .filter(|u| matches!(u.kind, blaze_unit_graph::UnitKind::BuildScript))
                .map(|u| std::string::String::from(u.name.as_str()))
                .collect();
            (graph.source, macro_files, units, scripts)
        };
        let (build_key, build_macro_files, build_units, build_scripts) = run_case(&["app"], false);
        assert!(
            !build_macro_files.iter().any(|p| p.contains("app_dev") || p.contains("broken_dev"))
        );
        for forbidden in ["app_dev", "broken_dev", "opt_dep", "other"] {
            assert!(
                !build_units.iter().any(|u| u == forbidden),
                "{forbidden} planned in {build_units:?}"
            );
        }
        assert!(build_scripts.is_empty(), "{build_scripts:?}");
        let (test_key, test_macro_files, test_units, test_scripts) = run_case(&["app"], true);
        assert!(
            test_macro_files.iter().any(|p| p == "crates/app_dev/build.rs"),
            "{test_macro_files:?}"
        );
        assert!(!test_macro_files.iter().any(|p| p.contains("broken_dev")), "{test_macro_files:?}");
        assert!(test_units.iter().any(|u| u == "app_dev"), "{test_units:?}");
        assert_eq!(test_scripts, ["app_dev"]);
        for forbidden in ["broken_dev", "opt_dep", "other"] {
            assert!(
                !test_units.iter().any(|u| u == forbidden),
                "{forbidden} planned in {test_units:?}"
            );
        }
        let (whole_key, _, _, _) = run_case(&[], true);
        assert_ne!(build_key, test_key);
        assert_ne!(test_key, whole_key);
        assert_ne!(build_key, whole_key);
    }

    #[test]
    fn selected_package_prunes_unrelated_macro_files_and_build_script_normal_deps() {
        let files = [
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/leaf\", \"crates/macro-user\", \"crates/mac\", \"crates/mac-dep\", \"crates/script-pkg\", \"crates/build-helper\", \"crates/normal-dep\"]\n",
            ),
            (
                "crates/leaf/Cargo.toml",
                "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/leaf/src/lib.rs", "pub fn leaf() -> u32 { 1 }\n"),
            (
                "crates/macro-user/Cargo.toml",
                "[package]\nname = \"macro-user\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\nmac = { path = \"../mac\" }\n",
            ),
            ("crates/macro-user/src/lib.rs", "pub fn use_mac() {}\n"),
            (
                "crates/mac/Cargo.toml",
                "[package]\nname = \"mac\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[lib]\nproc-macro = true\n[dependencies]\nmac-dep = { path = \"../mac-dep\" }\n",
            ),
            ("crates/mac/src/lib.rs", "pub fn m1() {}\n"),
            (
                "crates/mac-dep/Cargo.toml",
                "[package]\nname = \"mac-dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/mac-dep/src/lib.rs", "pub fn helper() {}\n"),
            (
                "crates/script-pkg/Cargo.toml",
                "[package]\nname = \"script-pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\nbuild = \"build.rs\"\n[dependencies]\nnormal-dep = { path = \"../normal-dep\" }\n[build-dependencies]\nbuild-helper = { path = \"../build-helper\" }\n",
            ),
            ("crates/script-pkg/build.rs", "fn main() {}\n"),
            ("crates/script-pkg/src/lib.rs", "pub fn s() {}\n"),
            (
                "crates/build-helper/Cargo.toml",
                "[package]\nname = \"build-helper\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/build-helper/src/lib.rs", "pub fn bh1() {}\n"),
            (
                "crates/normal-dep/Cargo.toml",
                "[package]\nname = \"normal-dep\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("crates/normal-dep/src/lib.rs", "pub fn nd1() {}\n"),
        ];
        let root = checkout(&files);
        let scoped = |selected: &str| {
            let mut rows = Rows::new();
            let _guard = ActivePackagesGuard::enter(&[selected]);
            let locks = crate::fetch::FetchStorage::default();
            let mut laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("scoped layout");
            let dirs: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFiles)
                .map(|leaf| std::string::String::from(rows.path(leaf)))
                .collect();
            let files: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFile)
                .map(|leaf| std::string::String::from(rows.path(leaf)))
                .collect();
            let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
            let parts = laid.parts.take().expect("parts");
            let lock = laid.lock.as_ref().expect("lock");
            let desc = || blaze_unit_graph::TargetDesc {
                triple: String::from("aarch64-apple-darwin"),
                cfg: Vec::new(),
            };
            let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), true);
            assert_eq!(graph.inputs().ask.roots.len(), 1);
            assert_eq!(lock.lock.package(graph.inputs().ask.roots[0]).name.as_str(), selected);
            (dirs, files, source)
        };
        let (dirs, files, _) = scoped("leaf");
        assert!(dirs.is_empty() && files.is_empty(), "unrelated macro files: {dirs:?}, {files:?}");
        let (dirs, _, first) = scoped("macro-user");
        assert!(dirs.iter().any(|dir| dir == "crates/mac"), "{dirs:?}");
        assert!(dirs.iter().any(|dir| dir == "crates/mac-dep"), "{dirs:?}");
        assert!(!dirs.iter().any(|dir| dir == "crates/build-helper"), "{dirs:?}");
        write(root.path(), "crates/mac/src/lib.rs", b"pub fn m2() {}\n");
        let (_, _, changed) = scoped("macro-user");
        assert_ne!(first, changed, "reachable macro edit must move the source key");

        let closure = || {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let laid = lay(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
            )
            .expect("whole layout");
            let lock = laid.lock.as_ref().expect("lock").lock;
            let dirs = laid.parts.as_ref().expect("parts").member_dirs();
            let subject = ContentId::of("script closure", b"script-pkg");
            let digests = script_closure_digests(
                root.path(),
                &FromMeta { swept_at_ns: 0 },
                core::iter::once((subject, "script-pkg", "0.1.0")),
                lock,
                dirs,
                None,
                &mut rows,
            )
            .expect("closure io")
            .expect("locked");
            let scanned: std::vec::Vec<_> = rows
                .of(sweep::LeafKind::MacroFiles)
                .map(|leaf| std::string::String::from(rows.path(leaf)))
                .collect();
            assert!(scanned.iter().any(|p| p == "crates/build-helper"), "{scanned:?}");
            assert!(!scanned.iter().any(|p| p == "crates/normal-dep"), "{scanned:?}");
            digests[0].1
        };
        let base = closure();
        write(root.path(), "crates/normal-dep/src/lib.rs", b"pub fn nd2_edited() {}\n");
        assert_eq!(base, closure(), "normal dependency must not affect build-script closure");
        write(root.path(), "crates/build-helper/src/lib.rs", b"pub fn bh2_edited() {}\n");
        assert_ne!(base, closure(), "build dependency must affect build-script closure");
    }

    #[test]
    fn sibling_path_deps_transitive_chain_and_security_escape_refusal() {
        struct NoRecords;
        impl<'a> blaze_unit_graph::Records<'a> for NoRecords {
            fn record(&mut self, _: &blaze_fetch::SourceId<'_>) -> Option<&'a [u8]> {
                None
            }
        }
        let files = [
            (
                "verify-worker/Cargo.toml",
                "[package]\nname = \"grim-verify-worker\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ngrim-replay-reader = { path = \"../replay-reader\" }\ngrimrply = { path = \"../reencode/v5/vendor/grimrply\" }\n",
            ),
            (
                "verify-worker/Cargo.lock",
                "version = 4\n[[package]]\nname = \"grim-verify-worker\"\nversion = \"0.1.0\"\ndependencies = [\"grim-replay-reader\", \"grimrply\"]\n[[package]]\nname = \"grim-replay-reader\"\nversion = \"0.1.0\"\ndependencies = [\"grim-v5-storage\"]\n[[package]]\nname = \"grim-v5-storage\"\nversion = \"0.1.0\"\ndependencies = [\"grimrply\"]\n[[package]]\nname = \"grimrply\"\nversion = \"0.1.0\"\n",
            ),
            ("verify-worker/src/main.rs", "fn main() {}\n"),
            (
                "replay-reader/Cargo.toml",
                "[package]\nname = \"grim-replay-reader\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ngrim-v5-storage = { path = \"../reencode/v5\" }\n[workspace]\n",
            ),
            ("replay-reader/src/lib.rs", "pub fn r() {}\n"),
            (
                "reencode/v5/Cargo.toml",
                "[package]\nname = \"grim-v5-storage\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\ngrimrply = { path = \"vendor/grimrply\" }\n[workspace]\n",
            ),
            ("reencode/v5/src/lib.rs", "pub fn v() {}\n"),
            (
                "reencode/v5/vendor/grimrply/Cargo.toml",
                "[package]\nname = \"grimrply\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("reencode/v5/vendor/grimrply/src/lib.rs", "pub fn g() {}\n"),
        ];
        let run_case = |root: &Path| {
            let mut rows = Rows::new();
            let locks = crate::fetch::FetchStorage::default();
            let mut laid = lay_with_manifest(
                root,
                &FromMeta { swept_at_ns: 0 },
                &mut rows,
                blaze_toolchain::ToolchainId([0; 32]),
                &locks,
                Some("verify-worker/Cargo.toml"),
            )
            .expect("lay sibling deps");
            assert!(
                laid.root.findings.is_empty(),
                "{:?}",
                core::str::from_utf8(&laid.root.messages)
            );
            for want in [
                "replay-reader/src/lib.rs",
                "reencode/v5/src/lib.rs",
                "reencode/v5/vendor/grimrply/src/lib.rs",
            ] {
                assert!(laid.path_roots.iter().any(|(path, _)| *path == want), "{want} missing");
            }
            let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
            let parts = laid.parts.take().expect("parts");
            let lock = laid.lock.as_ref().expect("lock");
            let desc = || blaze_unit_graph::TargetDesc {
                triple: String::from("aarch64-unknown-linux-gnu"),
                cfg: Vec::new(),
            };
            let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), false);
            let made = blaze_drive::unit_graph_task::run(
                &graph.inputs(),
                lock.lock,
                NoRecords,
                blaze_fetch::pack::PackView::open_source_put,
                blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
            )
            .expect("resolve path deps");
            let blaze_drive::unit_graph_task::Entry::Made(made) = made else {
                panic!("expected graph")
            };
            let decoded = blaze_unit_graph::record::decode(made.record.as_slice()).expect("decode");
            for name in ["grim-verify-worker", "grim-replay-reader", "grim-v5-storage", "grimrply"]
            {
                assert!(
                    decoded.graph.units.iter().any(|u| u.name.as_str() == name),
                    "{name} missing"
                );
            }
            (source, *blake3::hash(made.record.as_slice()).as_bytes(), made.record.len())
        };
        let first = checkout(&files);
        let second = checkout(&files);
        assert_eq!(
            run_case(first.path()),
            run_case(second.path()),
            "checkout location must not affect graph"
        );
        let evil = checkout(&[
            (
                "evil/Cargo.toml",
                "[package]\nname = \"evil-worker\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\netc = { path = \"../../../../../../etc\" }\n",
            ),
            (
                "evil/Cargo.lock",
                "version = 4\n[[package]]\nname = \"evil-worker\"\nversion = \"0.1.0\"\ndependencies = [\"etc\"]\n[[package]]\nname = \"etc\"\nversion = \"0.1.0\"\n",
            ),
            ("evil/src/main.rs", "fn main() {}\n"),
        ]);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let mut laid = lay_with_manifest(
            evil.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
            Some("evil/Cargo.toml"),
        )
        .expect("lay evil checkout");
        let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
        let parts = laid.parts.take().expect("evil parts");
        let lock = laid.lock.as_ref().expect("evil lock");
        let desc = || blaze_unit_graph::TargetDesc {
            triple: String::from("aarch64-unknown-linux-gnu"),
            cfg: Vec::new(),
        };
        let graph = crate::graph::Graph::new(parts, lock, source, desc(), desc(), false);
        match blaze_drive::unit_graph_task::run(
            &graph.inputs(),
            lock.lock,
            NoRecords,
            blaze_fetch::pack::PackView::open_source_put,
            blaze_drive::unit_graph_task::Unheld { failed: &[], refused: &[] },
        ) {
            Err(blaze_drive::unit_graph_task::UnitGraphTaskError::Resolve(
                blaze_unit_graph::UnitError::PathOutsideAnchor { package, dep, path },
            )) => {
                assert_eq!(package.as_str(), "evil-worker");
                assert_eq!(dep.as_str(), "etc");
                assert_eq!(path.as_str(), "../../../../../../etc");
            }
            Err(e) => panic!("expected path escape refusal, got {e}"),
            Ok(_) => panic!("escaping dependency was accepted"),
        }
    }

    /// A workspace whose members name outside dependencies lays with no finding: reading them
    /// is the unit-graph job's (finding 10, `dependencies-not-read`, is retired).
    #[test]
    fn outside_dependencies_are_no_finding_of_the_layout() {
        let root = tempdir_in(".").expect("checkout");
        let put = |path: &str, text: &str| write(root.path(), path, text.as_bytes());
        put(
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.dependencies]\nserde = \"1\"\n",
        );
        put(
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nserde = \"1\"\ntokio = \"1\"\nzstd = \"1\"\n",
        );
        put(
            "b/Cargo.toml",
            "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\na = { path = \"../a\" }\nserde = \"1\"\nanyhow = \"1\"\nbytes = \"1\"\n",
        );
        put("a/src/lib.rs", "");
        put("b/src/lib.rs", "");
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .must("laid");
        assert!(laid.members.iter().all(|(_, member)| member.findings.is_empty()));
        assert!(laid.root.findings.is_empty(), "{:?}", core::str::from_utf8(&laid.root.messages));
    }

    /// The workspace laid from `files` (path, text).
    fn laid_of(files: &[(&str, &str)], check: impl FnOnce(&Laid<'_>)) {
        let root = checkout(files);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .must("laid");
        check(&laid);
    }

    #[test]
    fn retired_std_gate_does_not_reject_rust_members_or_read_roots() {
        let root = checkout(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"app\"]\n\n[workspace.metadata.blaze]\nstd = \"bstd\"\n",
            ),
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
            ),
            ("app/src/lib.rs", "pub fn works() {}\n"),
        ]);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .expect("layout");
        assert!(laid.root.findings.is_empty());
        assert!(laid.members.iter().all(|(_, made)| made.findings.is_empty()));
        assert!(!rows.rows.iter().any(|row| rows.path(row) == "app/src/lib.rs"));
    }

    /// The `Units` parts of the member whose manifest is at `path`.
    fn member_parts(laid: &Laid<'_>, path: &str) -> std::vec::Vec<Name> {
        let (_, member) = laid
            .members
            .iter()
            .find(|(name, _)| *name == Name::manifest(path.as_bytes()))
            .must("a member at the path");
        member
            .parts
            .iter()
            .filter(|part| part.name.kind == blaze_drive::Kind::Units)
            .map(|part| part.name)
            .collect()
    }

    fn package(name: &str, tail: &str) -> std::string::String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n{tail}")
    }

    /// `run`'s closure (blaze-drive run_scope.rs) follows these parts: `app` depends on `lib_a`
    /// (a normal dependency), `lib_a` on `lib_b` (a build dependency), and `lib_c` is only
    /// `app`'s dev-dependency, which a program does not reach. Each listed member is at the
    /// source the root's units list it by, so the two records name one part one way.
    #[test]
    fn a_members_units_list_the_members_it_depends_on_and_no_dev_dependency() {
        let app = package(
            "app",
            "\n[dependencies]\nlib_a = { path = \"../lib_a\" }\n\n[dev-dependencies]\nlib_c = { path = \"../lib_c\" }\n",
        );
        let lib_a = package("lib_a", "\n[build-dependencies]\nlib_b = { path = \"../lib_b\" }\n");
        let (lib_b, lib_c) = (package("lib_b", ""), package("lib_c", ""));
        let files = [
            ("Cargo.toml", "[workspace]\nmembers = [\"app\", \"lib_a\", \"lib_b\", \"lib_c\"]\n"),
            ("app/Cargo.toml", app.as_str()),
            ("app/src/main.rs", "fn main() {}"),
            ("lib_a/Cargo.toml", lib_a.as_str()),
            ("lib_a/src/lib.rs", ""),
            ("lib_b/Cargo.toml", lib_b.as_str()),
            ("lib_b/src/lib.rs", ""),
            ("lib_c/Cargo.toml", lib_c.as_str()),
            ("lib_c/src/lib.rs", ""),
        ];
        laid_of(&files, |laid| {
            assert_eq!(member_parts(laid, "app/Cargo.toml"), [Name::manifest(b"lib_a/Cargo.toml")]);
            assert_eq!(
                member_parts(laid, "lib_a/Cargo.toml"),
                [Name::manifest(b"lib_b/Cargo.toml")]
            );
            assert_eq!(member_parts(laid, "lib_b/Cargo.toml"), std::vec::Vec::<Name>::new());
            assert_eq!(member_parts(laid, "lib_c/Cargo.toml"), std::vec::Vec::<Name>::new());
            for (_, member) in laid.members.iter() {
                assert!(member.findings.is_empty(), "{:?}", core::str::from_utf8(&member.messages));
                for part in
                    member.parts.iter().filter(|part| part.name.kind == blaze_drive::Kind::Units)
                {
                    let listed = laid
                        .root
                        .parts
                        .iter()
                        .find(|root| root.name == part.name)
                        .must("the root lists every member");
                    assert_eq!(listed.locate, part.locate, "one part, one source");
                }
            }
        });
    }

    /// Control of the order: the same workspace with `lib_b` listed first and `app` last lays to
    /// the same member records (each member made after what it depends on, whatever the order).
    #[test]
    fn the_members_listing_does_not_depend_on_the_members_order() {
        let app = package("app", "\n[dependencies]\nlib_a = { path = \"../lib_a\" }\n");
        let lib_a = package("lib_a", "\n[dependencies]\nlib_b = { path = \"../lib_b\" }\n");
        let lib_b = package("lib_b", "");
        let tree = |members: &'static str| {
            let mut sources = std::vec::Vec::new();
            let files = [
                ("Cargo.toml", members),
                ("app/Cargo.toml", app.as_str()),
                ("app/src/main.rs", "fn main() {}"),
                ("lib_a/Cargo.toml", lib_a.as_str()),
                ("lib_a/src/lib.rs", ""),
                ("lib_b/Cargo.toml", lib_b.as_str()),
                ("lib_b/src/lib.rs", ""),
            ];
            laid_of(&files, |laid| {
                sources = laid.root.parts.iter().cloned().collect::<std::vec::Vec<Part>>();
            });
            sources
        };
        let forward = tree("[workspace]\nmembers = [\"app\", \"lib_a\", \"lib_b\"]\n");
        let backward = tree("[workspace]\nmembers = [\"lib_b\", \"lib_a\", \"app\"]\n");
        assert_eq!(forward, backward);
    }

    /// Two members that depend on each other (not a Rust workspace cargo builds) are a finding on
    /// the dependency line that closes the cycle, never a hang or a part left out in silence.
    #[test]
    fn a_cycle_of_members_is_a_finding_on_its_line() {
        let a = package("a", "\n[dependencies]\nb = { path = \"../b\" }\n");
        let b = package("b", "\n[dependencies]\na = { path = \"../a\" }\n");
        let files = [
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\n"),
            ("a/Cargo.toml", a.as_str()),
            ("a/src/lib.rs", ""),
            ("b/Cargo.toml", b.as_str()),
            ("b/src/lib.rs", ""),
        ];
        laid_of(&files, |laid| {
            let findings: std::vec::Vec<&str> = laid
                .members
                .iter()
                .flat_map(|(_, member)| {
                    member.findings.iter().map(|(_, _, _, at, to)| {
                        core::str::from_utf8(&member.messages[*at..*to]).must("words")
                    })
                })
                .collect();
            assert_eq!(findings.len(), 1, "{findings:?}");
            assert!(findings[0].contains("depends back on it"), "{findings:?}");
        });
    }

    /// What the layout of `files` gives a build script's unit from the cargo config's rustflags
    /// (no `--target`: the twin of a `--target` build is blaze-manifest rustflags_tests.rs), the
    /// units' source, and the config rows the layout read with whether each was there.
    #[expect(
        clippy::type_complexity,
        reason = "the fixture returns flags, the source digest and config reads"
    )]
    fn rustflags_laid(
        files: &[(&str, &str)],
    ) -> Result<
        (std::vec::Vec<std::string::String>, ContentId, std::vec::Vec<(std::string::String, bool)>),
        std::string::String,
    > {
        let root = checkout(files);
        let mut rows = Rows::new();
        let locks = crate::fetch::FetchStorage::default();
        let laid = lay(
            root.path(),
            &FromMeta { swept_at_ns: 0 },
            &mut rows,
            blaze_toolchain::ToolchainId([0; 32]),
            &locks,
        )
        .map_err(|error| {
            let words = format!("{error:?}");
            drop(error);
            words
        })?;
        let unit = blaze_manifest::rustflags::Unit { target_given: false, host_unit: true };
        let atoms = [("unix", None), ("target_vendor", Some("apple"))];
        let chosen = blaze_manifest::rustflags::choose(
            &laid.rustflags,
            blaze_manifest::rustflags::RustflagsEnv::default(),
            "aarch64-apple-darwin",
            &atoms,
            unit,
        )
        .map_err(|error| error.to_string())?;
        let cfg = chosen.cfg.iter().map(|(name, _)| name.as_str().to_owned()).collect();
        let source = sweep::units_source(rows.rows.iter().map(|leaf| (rows.path(leaf), leaf)));
        let config = rows
            .rows
            .iter()
            .filter(|leaf| rows.path(leaf).starts_with(".cargo/"))
            .map(|leaf| (rows.path(leaf).to_owned(), !leaf.absent()))
            .collect();
        Ok((cfg, source, config))
    }

    const MEMBER: [(&str, &str); 2] = [
        ("Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        ("src/lib.rs", ""),
    ];

    /// turso's `.cargo/config.toml` `--cfg=tokio_unstable` reaches the units' cfg (ORACLE); with
    /// no config nothing does (TWIN), and both config names are read absent, so making one lays
    /// the graph again; `--cfg=other` gives `other` (CONTROL, rule 23) and moves the units' source
    /// (the graph's key, rule 21).
    #[test]
    fn a_cargo_config_rustflags_cfg_is_a_read_of_the_layout_and_reaches_the_units_cfg() {
        let with = |flag: &str| {
            let config = format!("[build]\nrustflags = [\"--cfg={flag}\"]\n");
            let mut files = MEMBER.to_vec();
            files.push((".cargo/config.toml", config.leak()));
            rustflags_laid(&files).must("laid")
        };
        let (cfg, tokio, rows) = with("tokio_unstable");
        assert_eq!(cfg, ["tokio_unstable"]);
        assert_eq!(
            rows,
            [(".cargo/config".to_owned(), false), (".cargo/config.toml".to_owned(), true)]
        );
        let (cfg, other, _) = with("other");
        assert_eq!(cfg, ["other"]);
        assert_ne!(tokio, other, "an edited rustflags moves the units' source");
        let (cfg, none, rows) = rustflags_laid(&MEMBER).must("laid");
        assert!(cfg.is_empty(), "{cfg:?}");
        assert_eq!(
            rows,
            [(".cargo/config".to_owned(), false), (".cargo/config.toml".to_owned(), false)]
        );
        assert_ne!(none, tokio);
    }

    /// tempo's `.cargo/config.toml` includes an optional `orb.toml`: absent, it is a row read
    /// absent and nothing else; present, its flags merge under the including file's. A missing
    /// include that is not optional is refused by name.
    #[test]
    fn a_cargo_config_include_is_read_under_the_including_file() {
        let tempo = "include = [{ path = \"orb.toml\", optional = true }]\n\n[alias]\nx = \"run --bin x\"\n";
        let mut files = MEMBER.to_vec();
        files.push((".cargo/config.toml", tempo));
        let (cfg, _, rows) = rustflags_laid(&files).must("tempo's config");
        assert!(cfg.is_empty(), "{cfg:?}");
        assert!(rows.contains(&(".cargo/orb.toml".to_owned(), false)), "{rows:?}");
        files.push((".cargo/orb.toml", "[build]\nrustflags = [\"--cfg=orb\"]\n"));
        let (cfg, _, _) = rustflags_laid(&files).must("with orb.toml");
        assert_eq!(cfg, ["orb"]);
        let mut files = MEMBER.to_vec();
        files.push((".cargo/config.toml", "include = [\"gone.toml\"]\n"));
        let refused = rustflags_laid(&files).expect_err("a missing include");
        assert!(refused.contains("gone.toml"), "{refused}");
    }

    #[test]
    fn manifest_start_dir_normalizes_valid_paths_and_refuses_invalid_ones() {
        for (path, dir) in [
            ("Cargo.toml", ""),
            ("./Cargo.toml", ""),
            ("apps/Cargo.toml", "apps"),
            ("./apps//Cargo.toml", "apps"),
            ("apps/sub/Cargo.toml", "apps/sub"),
        ] {
            assert_eq!(manifest_start_dir(path).expect("manifest path"), dir);
        }
        assert_eq!(lock_path_for(""), "Cargo.lock");
        assert_eq!(lock_path_for("apps"), "apps/Cargo.lock");
        for path in [
            "",
            "/abs/Cargo.toml",
            "../Cargo.toml",
            "apps/../Cargo.toml",
            "apps",
            "apps/Other.toml",
        ] {
            assert!(matches!(manifest_start_dir(path), Err(CliError::Usage(_))), "{path}");
        }
    }
}
