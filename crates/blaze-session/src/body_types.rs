//! What the engine's body and head stages take from the body check's first home (engine_bodies.rs,
//! engine_heads.rs, run_names.rs): the finding numbers of a body's types and borrows ([`TYPES`],
//! [`TYPES_NOT_CHECKED`], [`BORROWS`], [`BORROWS_NOT_CHECKED`], [`BORROWS_ARE_ERRORS`]); a body
//! part's source ([`body_source`]); the crate list and its trees as a command reads them once
//! ([`Kept`]), or each tree at its first read ([`LazyTrees`]); an owner crate's environment
//! ([`owner_env_by`]); the command's names world ([`names_world`]); and which bodies an entry's
//! check covers (covered.rs).
//!
//! Keys (rule 21): the body's part source is its item's text alone ([`body_source`]); what else
//! its check reads is in its read list.

use blaze_drive::{Input, Name};
use blaze_fetch::PackView;
use blaze_ids::ContentId;
use blaze_keyed::proof::{Snapshot, scope};
use blaze_keyed::tracked::{BodyGrain, KeyProof, Tracked};
use blaze_world::PackOrigin;
use blaze_world::crate_list::{CrateList, TreeRow};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock as Once};
use std::vec::Vec;

use crate::CliError;
use crate::store::Store;
use crate::work::Facts;

/// Which bodies an outline entry's check covers: its root, and each fn declared in a body it
/// reaches (front2 every_body.rs's work list); the one home of it.
pub(crate) mod covered;

/// The names and outs a body's heads are filed under (signature.rs): what separates two equal
/// texts in two crates, and the out of an entry whose macro calls wrote heads.
#[cfg(test)]
mod key_tests;

/// The finding number of a body's type error: its arguments are the checker's code and words.
pub(crate) const TYPES: u16 = 17;
/// The finding number of a body whose types were not checked to the end: its one argument says
/// why. It is not an error of the program; it keeps `check` from saying `ok`.
pub(crate) const TYPES_NOT_CHECKED: u16 = 18;
/// The finding number of a body's move or borrow finding (blaze-ladder front2/borrows.rs): its
/// arguments are the code (`E0382`, `E0502`, .., or `outlives`) and the words; its range is
/// item-relative. A NOTE while [`BORROWS_ARE_ERRORS`] is false (print.rs).
pub(crate) const BORROWS: u16 = 19;
/// The finding number of a body whose moves and borrows were not checked to the end (the flow
/// lowering refused a form, a trait fact was unknown, the checker hit its bound): its one
/// argument says why. Always a note, never a pass: with the flip it keeps the borrows stage
/// "NOT checked".
pub(crate) const BORROWS_NOT_CHECKED: u16 = 20;
/// THE FLIP: whether a borrow finding ([`BORROWS`]) is an error of the program, and the
/// borrows stage is counted as run when no body filed [`BORROWS_NOT_CHECKED`].
/// Flipped to `true` under `OneRule` (`blaze-borrow` + `RegionSlots`) after both flow censuses
/// read 0 refused and 0 false findings:
/// - `bstd` (`flow_census`): `clean bodies 4305; borrow-checked whole 4305; refused 0; accepted 4305; findings 0 (in 0 bodies)`
/// - `core` (`flow_census_core`): `clean bodies 2922; borrow-checked whole 2922; refused 0; accepted 2922; findings 0 (in 0 bodies)`
pub(crate) const BORROWS_ARE_ERRORS: bool = true;

/// The domain of a body part's source ([`body_source`]). 6: a body stopped by a failed head now
/// places that head's cell to its owning `Signature` task before recording `Done::reads`
/// (engine_bodies.rs, rule 21); a "5" record could keep an unplaced phantom cell and stay stuck
/// on a stale head failure after the head was repaired. (5: the source is the item's text alone,
/// the file around the bodies gone (D114); 4: a body reads its file's `Owners` and only the
/// crates its owners' checks open, no longer every member.)
const SOURCE_DOMAIN: &str = "blaze-cli body check source 6";

/// The body checker's identity is not typed in here (decision D105): it is the table's
/// `Row::BodyChecker` (blaze_ids::producer), and it moves with the checker's code, never by hand.

/// Tracked read tag for a body item's text digest under [`BodyGrain`].
const BODY_TEXT_FACT_TAG: u16 = 1;

/// Seals a body part's item-grained key proof under [`BodyGrain`] in snapshot `'s`, recording the
/// body item's text digest as its sole tracked read (D114 (d); rule 21).
pub(crate) fn seal_body_source<'s>(snap: Snapshot<'s>, item: ContentId) -> KeyProof<'s, BodyGrain> {
    let domain_subject = ContentId::of(SOURCE_DOMAIN, &item.0);
    let mut tracked = Tracked::<'s, '_, BodyGrain, ContentId>::new(snap, &item, domain_subject);
    let _ = tracked.read(BODY_TEXT_FACT_TAG, item, |&digest| ((), digest));
    tracked.seal(domain_subject)
}

/// A body part's source: its item's text digest `item` alone, sealed through [`Tracked`] under
/// [`BodyGrain`] (zero coarse graph inputs). What else its check reads is in its read list: its
/// file's `Surface` and the `Signature` of each head it used (D114 (d); `around_bodies`, the
/// file's text around its bodies, is gone). The checker's own identity is in the tool
/// (`Row::BodyChecker`, D105).
pub(crate) fn body_source(item: ContentId) -> ContentId {
    scope(|snap| {
        let proof = seal_body_source(snap, item);
        let key = proof.key();
        proof.discard();
        key
    })
}

/// The crate list of the command's `UnitGraph` and its trees, each opened once a command
/// (`Global`, named: the command's own lifetime). `blaze run`'s parent reads its crates' records
/// in place (engine_records.rs `EngineRecords`, run_names.rs).
#[derive(Default)]
pub(crate) struct Kept {
    /// The crate list of the `UnitGraph` input's out and its crate list (graph_payload.rs), opened (checked
    /// whole) once a command; `None` in the list when the world could not be made.
    list: Option<(ContentId, Option<CrateList<'static>>)>,
    /// Lazy on-demand packs of that list's trees and its corrected files ([`Kept::lazy_trees`]),
    /// for the `UnitGraph` out they were prepared under; or why the table could not be made.
    lazy_trees: Option<(ContentId, Result<LazyTreesHeld, &'static str>)>,
    shared_packs: Option<(ContentId, Arc<SyncLazyTrees>)>,
    /// Path and member-file indices used by all Heads waves over the same graph.
    pub(crate) head_outlines: Option<crate::engine_heads::WorkspaceOutlines>,
    /// Lazily computed once for the crate list shared by the Bodies waves.
    scopes: Option<(ContentId, WorkspaceScopeCell)>,
}

pub(crate) type WorkspaceScopeCell = core::cell::OnceCell<
    Result<blaze_world::check_scope::WorkspaceScopes<'static>, std::collections::TryReserveError>,
>;

/// On-demand pack opener and corrected files for a command's crate list.
pub(crate) type LazyTreesHeld = (Arc<SyncLazyTrees>, Arc<[(u32, &'static str, &'static str)]>);

/// The packs could not be held: the heap refused the table's room.
const TREES_REFUSED: &str =
    "the heap refused the room for the crate list's trees (body_types.rs `open_trees`)";

impl Kept {
    pub(crate) fn scopes(&mut self, graph: ContentId) -> &WorkspaceScopeCell {
        let slot = &mut self.scopes;
        let pair = slot.get_or_insert_with(|| (graph, WorkspaceScopeCell::new()));
        if pair.0 != graph {
            *pair = (graph, WorkspaceScopeCell::new());
        }
        &pair.1
    }

    /// The crate list of `graph`, read and opened once a command. `None` means its world
    /// could not be made; the graph record says why.
    pub(crate) fn list(
        &mut self,
        store: &mut dyn Store<'_>,
        graph: &Input,
    ) -> Result<Option<CrateList<'static>>, CliError> {
        if let Some((_, list)) = self.list.filter(|(out, _)| *out == graph.out) {
            return Ok(list);
        }
        let read = crate::work::payload(store, graph)?;
        let sections = read.unit_graph(graph.name)?;
        let mut held = std::vec::Vec::with_capacity(sections.list.len());
        held.extend_from_slice(sections.list);
        let bytes: &'static [u8] = held.leak();
        let list = crate::graph_payload::Sections { graph: &[], list: bytes }.crates().map_err(
            |error| CliError::Input { name: graph.name, why: crate::work::InputWhy::Graph(error) },
        )?;
        self.list = Some((graph.out, list));
        Ok(list)
    }

    /// The on-demand pack opener for `list`'s trees and its corrected files, prepared once a
    /// command without mapping any pack up front; each pack is mapped and verified
    /// at its first read.
    pub(crate) fn lazy_trees(
        &mut self,
        env: &crate::fetch::FetchEnv<'_>,
        graph: ContentId,
        list: CrateList<'static>,
    ) -> Result<LazyTreesHeld, &'static str> {
        if let Some((_, trees)) = self.lazy_trees.as_ref().filter(|(out, _)| *out == graph) {
            return trees.clone();
        }
        let trees = (|| {
            let packs = match self
                .shared_packs
                .as_ref()
                .filter(|(out, packs)| *out == graph && packs.trees_len() == list.trees())
            {
                Some((_, packs)) => packs.clone(),
                None => Arc::new(SyncLazyTrees::new(env.home_root(), &list)?),
            };
            let corrected = corrected_of(&list)?;
            Ok((packs, corrected))
        })();
        self.lazy_trees = Some((graph, trees.clone()));
        trees
    }

    /// Seeds `Kept` with an existing command-scoped [`SyncLazyTrees`] (such as the one
    /// `NamesWorld` created during the `Names` stage) so `Heads` and `Bodies` reuse its
    /// already-mapped/decompressed packs and cached checkout files instead of duplicating work.
    pub(crate) fn share_lazy_trees(
        &mut self,
        graph: ContentId,
        packs: &Arc<SyncLazyTrees>,
        list: &CrateList<'_>,
    ) {
        if packs.trees_len() != list.trees() {
            return;
        }
        if let Some((_, Ok(_))) = self.lazy_trees.as_ref().filter(|(out, _)| *out == graph) {
            return;
        }
        self.shared_packs = Some((graph, packs.clone()));
    }
}

/// Number of hash buckets in [`CheckoutCache`]: power of two, lazily allocated on the first
/// checkout read. Unbounded via per-bucket chains, keeping chains short even on large monorepos.
const CHECKOUT_BUCKETS: usize = 2048;

/// Deterministic hash of a checkout-relative path for [`CheckoutCache`] (rule 25, rule 75).
fn checkout_hash(inner: &str) -> u64 {
    core::hash::BuildHasher::hash_one(&foldhash::fast::FixedState::default(), inner)
}

/// Result of reading one checkout file (`/0/<inner>`) once per [`SyncLazyTrees`] lifetime
/// (rule 74: one `read_all`, one UTF-8 check, and one `FILE_DOMAIN` BLAKE3 digest).
pub(crate) enum CachedCheckout {
    /// Valid UTF-8 text and its precomputed `crate::sweep::FILE_DOMAIN` digest.
    Utf8 { text: String, digest: ContentId },
    /// Readable non-UTF-8 bytes (served to `read_data` / `include_bytes!`, and reported as
    /// `Err` with the exact `Utf8Error` to `source`).
    NonUtf8 { bytes: Vec<u8>, utf8_error: core::str::Utf8Error },
    /// Invalid path, `NotFound`, `IsADirectory`, or `NotADirectory`.
    Absent,
    /// Unreadable due to a filesystem error (permission denied, I/O error, etc.).
    FsError(std::io::Error),
}

impl CachedCheckout {
    fn load(root: &Path, inner: &str) -> CachedCheckout {
        if crate::sweep::split_above(inner).is_none()
            && inner.split('/').any(|part| part == ".." || part == ".")
        {
            return CachedCheckout::Absent;
        }
        let mut raw = std::vec::Vec::new();
        if let Err(error) = crate::sweep::read_checkout_file(root, inner, &mut raw) {
            return match error {
                crate::work::Unread::Text(_) | crate::work::Unread::Changed => {
                    CachedCheckout::Absent
                }
                crate::work::Unread::Fs(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound
                            | std::io::ErrorKind::IsADirectory
                            | std::io::ErrorKind::NotADirectory
                    ) =>
                {
                    CachedCheckout::Absent
                }
                crate::work::Unread::Fs(error) => CachedCheckout::FsError(error),
            };
        };
        match String::from_utf8(raw) {
            Ok(text) => {
                let digest = ContentId::of(crate::sweep::FILE_DOMAIN, text.as_bytes());
                CachedCheckout::Utf8 { text, digest }
            }
            Err(error) => CachedCheckout::NonUtf8 {
                utf8_error: error.utf8_error(),
                bytes: error.into_bytes(),
            },
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            CachedCheckout::Utf8 { text, .. } => Some(text.as_str()),
            CachedCheckout::NonUtf8 { .. }
            | CachedCheckout::Absent
            | CachedCheckout::FsError(_) => None,
        }
    }

    pub(crate) fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            CachedCheckout::Utf8 { text, .. } => Some(text.as_bytes()),
            CachedCheckout::NonUtf8 { bytes, .. } => Some(bytes.as_slice()),
            CachedCheckout::Absent | CachedCheckout::FsError(_) => None,
        }
    }

    pub(crate) fn digest(&self) -> Option<ContentId> {
        match self {
            CachedCheckout::Utf8 { digest, .. } => Some(*digest),
            CachedCheckout::NonUtf8 { .. }
            | CachedCheckout::Absent
            | CachedCheckout::FsError(_) => None,
        }
    }

    pub(crate) fn as_source<'a>(
        &'a self,
        path: &'a str,
    ) -> Result<Option<&'a str>, blaze_scope::resolve::Unread<'a>> {
        match self {
            CachedCheckout::Utf8 { text, .. } => Ok(Some(text.as_str())),
            CachedCheckout::NonUtf8 { utf8_error, .. } => {
                Err(blaze_scope::resolve::Unread { path, why: utf8_error })
            }
            CachedCheckout::Absent => Ok(None),
            CachedCheckout::FsError(why) => Err(blaze_scope::resolve::Unread { path, why }),
        }
    }
}

type CheckoutBucketSlot = Once<std::boxed::Box<CheckoutNode>>;

struct CheckoutNode {
    hash: u64,
    path: String,
    value: Once<CachedCheckout>,
    next: CheckoutBucketSlot,
}

/// Command-scoped, thread-safe, lock-free-on-read cache of checkout files (`/0/<inner>`).
/// Allocated lazily and freed iteratively when [`SyncLazyTrees`] drops.
struct CheckoutCache {
    // Store the last bucket separately so even an empty prefix has a valid slot.
    buckets: Once<(Vec<CheckoutBucketSlot>, CheckoutBucketSlot)>,
}

impl CheckoutCache {
    fn new() -> CheckoutCache {
        CheckoutCache { buckets: Once::new() }
    }

    fn bucket_index(hash: u64) -> usize {
        const CHECKOUT_BUCKET_MASK: u64 = 2047;
        const _: () = assert!((CHECKOUT_BUCKETS - 1) == 2047);
        usize::try_from(hash & CHECKOUT_BUCKET_MASK).unwrap_or(0)
    }

    fn get_node(&self, inner: &str) -> Option<&CheckoutNode> {
        let (table, last) = self.buckets.get()?;
        let hash = checkout_hash(inner);
        let mut slot = table.get(Self::bucket_index(hash)).unwrap_or(last);
        while let Some(node) = slot.get() {
            if node.hash == hash && node.path.as_str() == inner {
                return Some(node);
            }
            slot = &node.next;
        }
        None
    }

    fn get_digest(&self, inner: &str) -> Option<ContentId> {
        self.get_node(inner)?.value.get()?.digest()
    }

    fn cached_path(&self, inner: &str) -> Option<&str> {
        self.get_node(inner).map(|node| node.path.as_str())
    }

    fn get_or_load(&self, root: &Path, inner: &str) -> (&str, &CachedCheckout) {
        let (table, last) = self.buckets.get_or_init(|| {
            let mut v = Vec::with_capacity(CHECKOUT_BUCKETS - 1);
            v.resize_with(CHECKOUT_BUCKETS - 1, Once::new);
            (v, Once::new())
        });
        let hash = checkout_hash(inner);
        let mut slot = table.get(Self::bucket_index(hash)).unwrap_or(last);
        loop {
            let node = match slot.get() {
                Some(node) => node,
                None => slot.get_or_init(|| {
                    Box::new(CheckoutNode {
                        hash,
                        path: inner.to_owned(),
                        value: Once::new(),
                        next: Once::new(),
                    })
                }),
            };
            if node.hash == hash && node.path.as_str() == inner {
                let entry = node.value.get_or_init(|| CachedCheckout::load(root, inner));
                return (node.path.as_str(), entry);
            }
            slot = &node.next;
        }
    }
}

impl Drop for CheckoutCache {
    fn drop(&mut self) {
        let buckets = core::mem::take(&mut self.buckets);
        let Some((mut table, last)) = buckets.into_inner() else {
            return;
        };
        for bucket in table.drain(..).chain(core::iter::once(last)) {
            let mut cur = bucket.into_inner();
            while let Some(node) = cur {
                let CheckoutNode { next, .. } = *node;
                cur = next.into_inner();
            }
        }
    }
}

/// One pack entry materialized once on demand across all workers and stretches (rule 74:
/// decompress and check UTF-8 at most once per unique file in a pack).
enum CachedPackEntry {
    BorrowedStr,
    BorrowedBytes,
    OwnedStr(String),
    OwnedBytes(Vec<u8>),
    Failed,
}

impl CachedPackEntry {
    fn of(entry: blaze_fetch::pack::FileEntry<'_>) -> CachedPackEntry {
        match entry.read_in() {
            Ok(blaze_fetch::pack::FileBytes::Borrowed(bytes))
                if core::str::from_utf8(bytes).is_ok() =>
            {
                CachedPackEntry::BorrowedStr
            }
            Ok(blaze_fetch::pack::FileBytes::Borrowed(_)) => CachedPackEntry::BorrowedBytes,
            Ok(blaze_fetch::pack::FileBytes::Owned(bytes)) => match String::from_utf8(bytes) {
                Ok(text) => CachedPackEntry::OwnedStr(text),
                Err(error) => CachedPackEntry::OwnedBytes(error.into_bytes()),
            },
            Err(_) => CachedPackEntry::Failed,
        }
    }
}

self_cell::self_cell! {
    pub(crate) struct MappedTree {
        owner: blaze_core::Mapping,
        #[covariant]
        dependent: PackView,
    }
}

impl MappedTree {
    pub(crate) fn view(&self) -> PackView<'_> {
        *self.borrow_dependent()
    }
}

/// One opened pack and its per-entry lazy cache of decompressed file bytes/UTF-8 text.
struct CachedPack {
    pack: MappedTree,
    entries: Vec<Once<CachedPackEntry>>,
}

enum PackFile<'a> {
    Text(&'a str),
    Binary(&'a [u8]),
    Failed,
}

impl<'a> PackFile<'a> {
    fn as_str(&self) -> Option<&'a str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    fn as_bytes(&self) -> Option<&'a [u8]> {
        match self {
            Self::Text(text) => Some(text.as_bytes()),
            Self::Binary(bytes) => Some(bytes),
            Self::Failed => None,
        }
    }
}

impl CachedPack {
    fn new(pack: MappedTree) -> CachedPack {
        let len = pack.view().len();
        let mut entries = Vec::with_capacity(len);
        entries.resize_with(len, Once::new);
        CachedPack { pack, entries }
    }

    fn get_or_load(&self, path: &str) -> Result<Option<PackFile<'_>>, blaze_fetch::PackRefused> {
        let view = self.pack.view();
        let Some(at) = view.find_index(path) else {
            if let Some(sub) = view.submodule_covering(path) {
                let commit = sub.submodule_commit().unwrap_or([0u8; 20]);
                return Err(blaze_fetch::PackRefused::Submodule {
                    path: blaze_fetch::unpack::Cut::of(path.as_bytes()),
                    submodule: blaze_fetch::unpack::Cut::of(sub.path.as_bytes()),
                    commit,
                });
            }
            return Ok(None);
        };
        let entry = view.entry(at);
        if entry.mode == blaze_fetch::Mode::Submodule {
            let commit = entry.submodule_commit().unwrap_or([0u8; 20]);
            return Err(blaze_fetch::PackRefused::Submodule {
                path: blaze_fetch::unpack::Cut::of(path.as_bytes()),
                submodule: blaze_fetch::unpack::Cut::of(entry.path.as_bytes()),
                commit,
            });
        }
        let Some(slot) = self.entries.get(at) else {
            return Ok(None);
        };
        let file = match slot.get_or_init(|| CachedPackEntry::of(entry)) {
            CachedPackEntry::BorrowedStr => {
                // SAFETY: This slot is initialized only from the same immutable mapped row.
                // BorrowedStr means read_in returned its stored bytes and they passed UTF-8 validation.
                #[allow(unsafe_code)]
                let text = unsafe { core::str::from_utf8_unchecked(entry.stored) };
                PackFile::Text(text)
            }
            CachedPackEntry::BorrowedBytes => PackFile::Binary(entry.stored),
            CachedPackEntry::OwnedStr(text) => PackFile::Text(text),
            CachedPackEntry::OwnedBytes(bytes) => PackFile::Binary(bytes),
            CachedPackEntry::Failed => PackFile::Failed,
        };
        Ok(Some(file))
    }
}

/// Thread-safe, on-demand pack opener, per-entry decompressed pack file cache, and command-scoped
/// checkout file cache: each tree `k` (1-based) is mapped and verified once, each compressed pack
/// file is decompressed and UTF-8 checked at most once, and each checkout file (`/0/<inner>`) is
/// read from disk, UTF-8 checked, and BLAKE3-hashed (`FILE_DOMAIN`) at most once across all
/// workers, jobs, and stretches.
pub(crate) struct SyncLazyTrees {
    home_root: Option<PackRoot>,
    slots: Vec<(TreeRow, Once<Result<CachedPack, &'static str>>)>,
    refused: std::sync::OnceLock<&'static str>,
    checkout: CheckoutCache,
}

enum PackRoot {
    BlazeHome(String),
    UserHome(String),
}

impl PackRoot {
    fn borrow(&self) -> crate::store::HomeRoot<'_> {
        match self {
            Self::BlazeHome(path) => crate::store::HomeRoot::BlazeHome(path),
            Self::UserHome(path) => crate::store::HomeRoot::UserHome(path),
        }
    }
}

impl SyncLazyTrees {
    pub(crate) fn new(
        home_root: Option<crate::store::HomeRoot<'_>>,
        list: &CrateList<'_>,
    ) -> Result<Self, &'static str> {
        let mut slots = Vec::new();
        if slots.try_reserve_exact(list.trees()).is_err() {
            return Err(TREES_REFUSED);
        }
        for k in 1..=list.trees() {
            slots.push((list.tree(k).expect("validated tree row"), Once::new()));
        }
        let home_root = home_root.map(|root| match root {
            crate::store::HomeRoot::BlazeHome(path) => PackRoot::BlazeHome(path.to_owned()),
            crate::store::HomeRoot::UserHome(path) => PackRoot::UserHome(path.to_owned()),
        });
        Ok(SyncLazyTrees {
            home_root,
            slots,
            refused: std::sync::OnceLock::new(),
            checkout: CheckoutCache::new(),
        })
    }

    pub(crate) fn trees_len(&self) -> usize {
        self.slots.len()
    }

    fn open_cached(&self, dirs: Option<&SyncPackDirs>, k: usize) -> Option<(&CachedPack, bool)> {
        let &(row, ref slot) = self.slots.get(k.checked_sub(1)?)?;
        let mut newly_opened = false;
        let got = slot.get_or_init(|| {
            newly_opened = true;
            let from = PackHome { home_root: self.home_root.as_ref().map(PackRoot::borrow) };
            let opened = match dirs {
                Some(shared) => open_row_shared(from, row, k, shared).map_err(|r| r.0),
                None => {
                    let mut local = PackDirs::default();
                    open_row(from, row, k, &mut local)
                }
            };
            opened.map(CachedPack::new)
        });
        match got {
            Ok(pack) => Some((pack, newly_opened)),
            Err(why) => {
                self.refused.get_or_init(|| *why);
                None
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn open_tree_with(
        &self,
        dirs: Option<&SyncPackDirs>,
        k: usize,
    ) -> Option<(PackView<'_>, bool)> {
        let (pack, newly_opened) = self.open_cached(dirs, k)?;
        Some((pack.pack.view(), newly_opened))
    }

    pub(crate) fn mapped_tree(&self, k: usize) -> Option<&MappedTree> {
        let (pack, _) = self.open_cached(None, k)?;
        Some(&pack.pack)
    }

    pub(crate) fn tree(&self, k: usize) -> Option<PackView<'_>> {
        self.mapped_tree(k).map(MappedTree::view)
    }

    fn record_pack_refusal(&self, why: &blaze_fetch::PackRefused) {
        // Only the winning worker allocates the diagnostic kept for the program's lifetime.
        self.refused.get_or_init(|| {
            let msg = why.to_string();
            Box::leak(msg.into_boxed_str())
        });
    }

    /// Reads file `path` of pack `k` as UTF-8 text, decompressing and verifying UTF-8 at most
    /// once across all workers and stretches (zero bytes allocated in `scratch`).
    pub(crate) fn read_str(&self, k: usize, path: &str) -> Option<&str> {
        let (pack, _) = self.open_cached(None, k)?;
        match pack.get_or_load(path) {
            Ok(Some(entry)) => entry.as_str(),
            Ok(None) => None,
            Err(why) => {
                self.record_pack_refusal(&why);
                None
            }
        }
    }

    /// Reads file `path` of pack `k` as raw bytes, decompressing at most once across all workers
    /// and stretches (zero bytes allocated in `scratch`).
    pub(crate) fn read_slice(&self, k: usize, path: &str) -> Option<&[u8]> {
        let (pack, _) = self.open_cached(None, k)?;
        match pack.get_or_load(path) {
            Ok(Some(entry)) => entry.as_bytes(),
            Ok(None) => None,
            Err(why) => {
                self.record_pack_refusal(&why);
                None
            }
        }
    }

    /// Reads checkout file `inner` (`/0/<inner>`) from `root` at most once per `SyncLazyTrees`
    /// lifetime (rule 74): one `read_all`, one UTF-8 check, and one `FILE_DOMAIN` BLAKE3 digest.
    /// Returns `(cached_path, entry)` borrowed from `&self` (zero bytes in any stretch `Frame`).
    pub(crate) fn read_checkout(&self, root: &Path, inner: &str) -> (&str, &CachedCheckout) {
        self.checkout.get_or_load(root, inner)
    }

    /// Returns the precomputed `crate::sweep::FILE_DOMAIN` digest for an already-cached UTF-8
    /// checkout file `inner`, with zero locks, zero allocation, and zero BLAKE3 recomputation.
    pub(crate) fn checkout_digest(&self, inner: &str) -> Option<ContentId> {
        self.checkout.get_digest(inner)
    }

    /// Returns the cached path slice for an already-cached checkout file `inner`, avoiding
    /// re-copying the path into a job's stretch `Frame`.
    pub(crate) fn cached_checkout_path(&self, inner: &str) -> Option<&str> {
        self.checkout.cached_path(inner)
    }

    pub(crate) fn refused(&self) -> Option<&'static str> {
        self.refused.get().copied()
    }

    #[cfg(test)]
    pub(crate) fn opened(&self) -> usize {
        self.slots.iter().filter(|(_, slot)| slot.get().is_some()).count()
    }
}

/// `list`'s corrected files (D58): read from the list, nothing opened.
fn corrected_of(
    list: &CrateList<'static>,
) -> Result<Arc<[(u32, &'static str, &'static str)]>, &'static str> {
    let mut corrected = Vec::new();
    for (tree, path, text) in list.corrected() {
        if corrected.try_reserve(1).is_err() {
            return Err(TREES_REFUSED);
        }
        corrected.push((tree, path, text));
    }
    Ok(corrected.into())
}

/// The home under which the crate list's shelf and source packs are opened.
#[derive(Clone, Copy)]
pub(crate) struct PackHome<'e> {
    pub(crate) home_root: Option<crate::store::HomeRoot<'e>>,
}

impl<'e> PackHome<'e> {
    pub(crate) fn of(env: &'e crate::fetch::FetchEnv<'_>) -> PackHome<'e> {
        PackHome { home_root: env.home_root() }
    }
}

/// The two folders packs are opened from, each opened at the first pack asked of it.
#[derive(Default)]
pub(crate) struct PackDirs {
    shelf: Option<PathBuf>,
    sources: Option<PathBuf>,
}

/// Thread-safe, command-scoped cache of the two pack folder paths (`shelf` and `sources`),
/// each resolved at most once from the home.
#[derive(Default)]
pub(crate) struct SyncPackDirs {
    shelf: Once<PathBuf>,
    sources: Once<PathBuf>,
}

impl SyncPackDirs {
    #[cfg(test)]
    pub(crate) fn opened_count(&self) -> usize {
        usize::from(self.shelf.get().is_some()) + usize::from(self.sources.get().is_some())
    }
}

fn pack_text(words: &str) -> &'static str {
    Box::leak(words.to_owned().into_boxed_str())
}

/// Typed refusal from opening or verifying a single pack file.
#[derive(Clone, Copy, Debug)]
struct PackRefusal(&'static str);

fn map_pack_in_dir(
    dir: &Path,
    row: TreeRow,
    hex: &str,
    at: &str,
) -> Result<MappedTree, PackRefusal> {
    let kept = |words: &str| PackRefusal(pack_text(words));
    let mapping = blaze_core::Mapping::map_file(&dir.join(hex)).map_err(|e| {
        kept(std::fmt::format(core::format_args!("{at} could not be mapped: {e}")).as_str())
    })?;
    MappedTree::try_new(mapping, |mapping| {
        let bytes = mapping.bytes();
        if let PackOrigin::Shelf { digest } = row.origin {
            if bytes.get(bytes.len().saturating_sub(32)..) != Some(&digest[..]) {
                return Err(kept(&format!(
                    "{at}: the shelf's file is not the pack of its name (its footer is another digest)"
                )));
            }
        }
        let view =
            PackView::open_verified(bytes).map_err(|e| kept(&format!("{at} is no pack: {e}")))?;
        if view.tree().0 != row.files {
            return Err(kept(&format!(
                "{at} holds other files than the ones the crate list's world read (its listing's BLAKE3 differs)"
            )));
        }
        Ok(view)
    })
}

fn open_home_pack_dir(from: PackHome<'_>, rel: &str, at: &str) -> Result<PathBuf, PackRefusal> {
    let kept = |words: &str| PackRefusal(pack_text(words));
    let Some(home_root) = from.home_root else {
        return Err(kept(
            std::fmt::format(core::format_args!(
                "{at}: BLAZE_HOME and HOME are not set, and the pack is beneath them"
            ))
            .as_str(),
        ));
    };
    let opened = home_root
        .open_subpath(rel)
        .map_err(|e| kept(std::fmt::format(core::format_args!("{at}: {e}")).as_str()))?;
    Ok(opened)
}

fn open_row_shared(
    from: PackHome<'_>,
    row: TreeRow,
    k: usize,
    dirs: &SyncPackDirs,
) -> Result<MappedTree, PackRefusal> {
    let (rel, name, slot) = match row.origin {
        PackOrigin::Shelf { digest } => (blaze_paths::home::names::TOOLCHAIN, digest, &dirs.shelf),
        PackOrigin::Source { key } => (blaze_paths::home::names::SOURCES, key.0, &dirs.sources),
    };
    let mut digits = [0; 64];
    let hex = const_hex::encode_to_str(&name, &mut digits).expect("exact hex output buffer");
    let at = std::fmt::format(core::format_args!(
        "tree {k} of the crate list, `<blaze_home>/{rel}/{hex}`"
    ));
    let dir_owned;
    let dir = match slot.get() {
        Some(dir) => dir,
        None => {
            let opened = open_home_pack_dir(from, rel, at.as_str())?;
            // If another thread raced and is still in `WRITING`, `slot.set` returns `Err(mine)`
            // while `slot.get()` is briefly `None`; borrow `dir_owned` for this call so it never
            // fails spuriously, then drop it cleanly on return.
            match slot.set(opened) {
                Ok(()) => match slot.get() {
                    Some(dir) => dir,
                    None => {
                        let kept = |words: &str| PackRefusal(pack_text(words));
                        return Err(kept(
                            std::fmt::format(core::format_args!("{at}: its folder was not opened"))
                                .as_str(),
                        ));
                    }
                },
                Err(mine) => {
                    dir_owned = mine;
                    slot.get().unwrap_or(&dir_owned)
                }
            }
        }
    };
    map_pack_in_dir(dir, row, hex, at.as_str())
}

/// Tree `k`'s pack as its row `row` names it, opened and checked as [`open_trees`] says: THE
/// ONE OPENER of a pack, for a list of any lifetime (native_runner_c.rs lays a fetched
/// package's files from it). Its folder is opened in `dirs` the first time a pack of it is
/// asked.
pub(crate) fn open_row(
    from: PackHome<'_>,
    row: TreeRow,
    k: usize,
    dirs: &mut PackDirs,
) -> Result<MappedTree, &'static str> {
    let kept = |words: &str| pack_text(words);
    let (rel, name, dir) = match row.origin {
        PackOrigin::Shelf { digest } => {
            (blaze_paths::home::names::TOOLCHAIN, digest, &mut dirs.shelf)
        }
        PackOrigin::Source { key } => (blaze_paths::home::names::SOURCES, key.0, &mut dirs.sources),
    };
    let mut digits = [0; 64];
    let hex = const_hex::encode_to_str(&name, &mut digits).expect("exact hex output buffer");
    let at = std::fmt::format(core::format_args!(
        "tree {k} of the crate list, `<blaze_home>/{rel}/{hex}`"
    ));
    if dir.is_none() {
        *dir = Some(open_home_pack_dir(from, rel, at.as_str()).map_err(|r| r.0)?);
    }
    let Some(dir) = dir.as_ref() else {
        return Err(kept(
            std::fmt::format(core::format_args!("{at}: its folder was not opened")).as_str(),
        ));
    };
    map_pack_in_dir(dir, row, hex, at.as_str()).map_err(|r| r.0)
}

/// Command-wide lazy pack view with per-session open/refusal accounting ([`TreesSeen`]).
/// Shares one [`SyncLazyTrees`] mapping cache and one directory cache across suites and workers.
#[derive(Clone, Copy)]
pub(crate) struct SharedTrees<'n> {
    packs: &'n SyncLazyTrees,
    dirs: &'n SyncPackDirs,
    seen: &'n TreesSeen,
}

impl<'n> SharedTrees<'n> {
    pub(crate) fn new(
        packs: &'n SyncLazyTrees,
        dirs: &'n SyncPackDirs,
        seen: &'n TreesSeen,
    ) -> SharedTrees<'n> {
        seen.trees.set(u32::try_from(packs.trees_len()).unwrap_or(u32::MAX));
        SharedTrees { packs, dirs, seen }
    }

    fn open_cached(&self, k: usize) -> Option<&'n CachedPack> {
        match self.packs.open_cached(Some(self.dirs), k) {
            Some((pack, newly_opened)) => {
                if newly_opened {
                    self.seen.opened.set(self.seen.opened.get() + 1);
                }
                Some(pack)
            }
            None => {
                if let Some(why) =
                    self.packs.refused().filter(|_| self.seen.refused.get().is_none())
                {
                    self.seen.refused.set(Some(why));
                }
                None
            }
        }
    }

    pub(crate) fn tree(&self, k: usize) -> Option<PackView<'n>> {
        self.mapped_tree(k).map(MappedTree::view)
    }

    pub(crate) fn mapped_tree(&self, k: usize) -> Option<&'n MappedTree> {
        self.open_cached(k).map(|pack| &pack.pack)
    }

    /// Reads file `path` of immutable pack `k` as UTF-8 text from the command-wide cache
    /// (zero bytes allocated in `scratch`, zero repeat Zstd decode across workers/suites).
    pub(crate) fn read_str(&self, k: usize, path: &str) -> Option<&'n str> {
        let pack = self.open_cached(k)?;
        match pack.get_or_load(path) {
            Ok(Some(entry)) => entry.as_str(),
            Ok(None) => None,
            Err(why) => {
                self.packs.record_pack_refusal(&why);
                None
            }
        }
    }

    /// Reads file `path` of immutable pack `k` as raw bytes from the command-wide cache
    /// (zero bytes allocated in `scratch`, zero repeat Zstd decode across workers/suites).
    pub(crate) fn read_slice(&self, k: usize, path: &str) -> Option<&'n [u8]> {
        let pack = self.open_cached(k)?;
        match pack.get_or_load(path) {
            Ok(Some(entry)) => entry.as_bytes(),
            Ok(None) => None,
            Err(why) => {
                self.packs.record_pack_refusal(&why);
                None
            }
        }
    }

    pub(crate) fn refused(&self) -> Option<&'static str> {
        self.seen.refused().or_else(|| self.packs.refused())
    }
}

/// What opens tree `k` of a crate list at its first read ([`LazyTrees`]).
pub(crate) trait OpenTree {
    fn open(&self, k: usize) -> Result<MappedTree, &'static str>;
}

/// A slot of [`LazyTrees`]: empty until its tree's first read, then the pack or why not.
type TreeSlot = core::cell::OnceCell<Result<MappedTree, &'static str>>;

/// A crate list's trees, each opened at the first read of a text from it and at most once
/// (`blaze run`'s parent, run_names.rs `open`): a run after an edit of one body maps the packs of
/// the crates its walk reads, not of the whole closure. Handed out by tree index as the opened
/// slice is. READS (the doc of [`Kept::trees`]): the read is DECLARED UP FRONT, never at the
/// open: the packs are the list's, so a reader's `(UnitGraph, out)` read is the read of every
/// pack it may open, whichever it opens. A tree that could not be opened is kept as its refusal:
/// [`TreesSeen::refused`] names it and the run stops on it.
pub(crate) struct LazyTrees<'n> {
    opener: &'n dyn OpenTree,
    /// One a tree of the list: its cap is the list's tree count, made at the start.
    slots: Vec<TreeSlot>,
    /// What was opened and refused, kept by the caller past the names records' life.
    seen: &'n TreesSeen,
}

/// What a [`LazyTrees`] opened, of how many, and the first tree it could not open: the run's
/// closing line (run_names.rs `NamesRead`) and its stop.
#[derive(Default, Debug)]
pub(crate) struct TreesSeen {
    opened: core::cell::Cell<u32>,
    trees: core::cell::Cell<u32>,
    refused: core::cell::Cell<Option<&'static str>>,
}

impl TreesSeen {
    /// (trees opened, trees of the list).
    pub(crate) fn opened(&self) -> (u32, u32) {
        (self.opened.get(), self.trees.get())
    }

    /// The first tree a read asked that could not be opened, by its words.
    pub(crate) fn refused(&self) -> Option<&'static str> {
        self.refused.get()
    }
}

impl<'n> LazyTrees<'n> {
    #[cfg(test)]
    pub(crate) fn new(
        opener: &'n dyn OpenTree,
        trees: usize,
        seen: &'n TreesSeen,
    ) -> LazyTrees<'n> {
        let mut slots = Vec::with_capacity(trees);
        slots.resize_with(trees, TreeSlot::new);
        seen.trees.set(u32::try_from(trees).unwrap_or(u32::MAX));
        LazyTrees { opener, slots, seen }
    }

    /// Tree `k`'s pack (1-based), opened at its first ask; `None` for no such tree, or one that
    /// could not be opened (its refusal kept, the first one in [`TreesSeen::refused`]).
    pub(crate) fn tree(&self, k: usize) -> Option<PackView<'_>> {
        let slot = self.slots.get(k.checked_sub(1)?)?;
        let got = slot.get_or_init(|| {
            self.seen.opened.set(self.seen.opened.get() + 1);
            self.opener.open(k)
        });
        match got {
            Ok(pack) => Some(pack.view()),
            Err(why) => {
                if self.seen.refused.get().is_none() {
                    self.seen.refused.set(Some(*why));
                }
                None
            }
        }
    }
}

/// The `Script` part's name of the crate at list row `at`, when it has a build script whose run
/// is a task; refused by name when the row names a kind of no task.
pub(crate) fn owner_script(list: &CrateList<'_>, at: usize) -> Result<Option<Name>, &'static str> {
    match list.script(at) {
        None => Ok(None),
        Some(bytes) => crate::native_image::script_name(bytes)
            .map(Some)
            .ok_or("a crate list row names a build-script run of no kind (crate_list.rs `script`)"),
    }
}

/// The environment of the owner crate at list row `at`: `CrateEnv::of` of the list's facts of
/// it (the ones the world made the crate's item-level environment from) and, when it has a
/// build script, the outputs record of its run (found by `handed`: the engine's Scripts stage,
/// engine_bodies.rs), whose `OUT_DIR` files are read from the home's file area as the names task
/// reads them. Made in `jobs`. Refused by name: a script record that is not an outputs record, a
/// version that is not SemVer.
pub(crate) fn owner_env_by(
    store: &mut dyn Store<'_>,
    handed: &dyn Fn(Name) -> Option<Input>,
    list: &CrateList<'static>,
    at: usize,
    home_root: Option<crate::store::HomeRoot<'_>>,
) -> Result<Result<(OwnerEnv, Option<(Name, ContentId)>), &'static str>, CliError> {
    let script = match owner_script(list, at) {
        Ok(script) => script,
        Err(refused) => return Ok(Err(refused)),
    };
    let mut read = None;
    let script = match script {
        None => None,
        Some(script) => {
            let Some(handed) = handed(script) else {
                return Ok(Err(
                    "a body's owner's build-script run, asked for, is not among its inputs",
                ));
            };
            let payload = crate::work::crate_payload(
                store,
                &handed,
                blaze_world::crate_list::CrateGraph::name(list, at),
            )?;
            read = Some((handed.name, handed.out));
            let bytes = payload.payload();
            let outputs = match script_outputs(bytes) {
                Ok(outputs) => outputs,
                Err(why) => return Ok(Err(why)),
            };
            Some((bytes.to_vec(), crate::scripts::file_area(home_root, &outputs)))
        }
    };
    let env = OwnerEnv { facts: list.env_facts(at), script };
    if let Err(why) = env.open() {
        return Ok(Err(why));
    }
    Ok(Ok((env, read)))
}

fn script_outputs(
    bytes: &[u8],
) -> Result<blaze_build_script::outputs::OutputsRef<'_>, &'static str> {
    let (_, record) = crate::scripts::payload_parts(bytes).ok_or(
        "a crate's build-script record is not a `Script` payload (scripts.rs `payload_parts`)",
    )?;
    blaze_build_script::outputs::OutputsRef::open(record)
        .map_err(|_| "a crate's build-script record is not an outputs record (blaze-build-script `OutputsRef::open`)")
}

fn crate_env(
    facts: blaze_scope::crate_env::EnvFacts<'_>,
) -> Result<blaze_scope::crate_env::CrateEnv<'_>, &'static str> {
    blaze_scope::crate_env::CrateEnv::of(facts)
        .map_err(|_| "a crate's package version is not MAJOR.MINOR.PATCH (the cargo book, \"The `version` field\")")
}

/// THE ONE CONSTRUCTION of the environment of the crate at list row `at` a body's macro calls
/// read (rule 30): `blaze check`'s body owner ([`owner_env_by`]) and every crate of a run whose
/// body is lowered by need (run_names.rs `RunEnvs`) are made here, so a body sees one
/// environment whichever path lowers it. `CrateEnv::of` of the list's facts of the crate (the
/// ones the world made its item-level environment from) and, when it has a build script,
/// `script`: the payload of its run's `Script` record, whose `rustc-env` pairs and `OUT_DIR`
/// files join (the files read from the home's file area as the names task reads them). Made in
/// `jobs`. Refused by name: a script record that is not an outputs record, a version that is
/// not SemVer.
pub(crate) fn row_env<'j>(
    list: &CrateList<'static>,
    at: usize,
    script: Option<&'j [u8]>,
    home_root: Option<crate::store::HomeRoot<'_>>,
    storage: &'j EnvStorage<'j>,
) -> Result<&'j blaze_scope::crate_env::CrateEnv<'j>, &'static str> {
    let mut facts: blaze_scope::crate_env::EnvFacts<'j> = list.env_facts(at);
    if let Some(bytes) = script {
        let outputs = script_outputs(bytes)?;
        let area = storage.files.push_get(Box::new(crate::scripts::file_area(home_root, &outputs)));
        facts.script = Some(outputs.with_area(area));
    }
    let env = crate_env(facts)?;
    Ok(storage.envs.push_get(Box::new(env)))
}

#[derive(Default)]
pub(crate) struct EnvStorage<'j> {
    envs: elsa::FrozenVec<Box<blaze_scope::crate_env::CrateEnv<'j>>>,
    files: elsa::FrozenVec<Box<blaze_world::StoredFiles>>,
}

/// A member's environment inputs, kept through its setup jobs and body stretches.
pub(crate) struct OwnerEnv {
    facts: blaze_scope::crate_env::EnvFacts<'static>,
    script: Option<(Vec<u8>, blaze_world::StoredFiles)>,
}

impl OwnerEnv {
    pub(crate) fn open(&self) -> Result<blaze_scope::crate_env::CrateEnv<'_>, &'static str> {
        let mut facts = self.facts;
        if let Some((bytes, area)) = &self.script {
            facts.script = Some(script_outputs(bytes)?.with_area(area));
        }
        crate_env(facts)
    }
}

/// The command's names world (`facts.names`) over the unit graph `graph`, made once a command
/// when none is made yet: for a reader that needs the world itself (run_names.rs). Inner `Err`:
/// the world could not be made (the `CrateScope` tasks say why).
pub(crate) fn names_world<'f>(
    root: &Path,
    store: &mut dyn Store<'_>,
    facts: &mut Facts<'f, impl crate::sweep::Stamps>,
    graph: &blaze_drive::Input,
) -> Result<Result<(), &'static str>, CliError> {
    if facts.names.is_some() {
        return Ok(Ok(()));
    }
    if facts.laid.is_none() {
        facts.laid = Some(crate::units::lay(
            root,
            &facts.stamps,
            &mut facts.rows,
            facts.fetch_env.toolchain,
            facts.fetch_env.locks,
        )?);
    }
    let lock =
        facts.laid.as_ref().and_then(|laid| laid.lock.as_ref()).map(|lockfile| lockfile.lock);
    let members = crate::names::member_dirs(facts.laid.as_ref());
    let read = crate::work::payload(store, graph)?;
    let sections = read.unit_graph(graph.name)?;
    let made = crate::names::world(root, sections.graph, lock, members, &facts.fetch_env);
    match made {
        Ok(made) => {
            crate::names::tell_public(store, &made);
            facts.names = Some(made);
            Ok(Ok(()))
        }
        Err(_) => Ok(Err(
            "the crates' inputs could not be made (names.rs `world`): the `CrateScope` tasks say why",
        )),
    }
}

#[cfg(test)]
mod shared_pack_tests {
    use super::{
        CachedPack, CheckoutCache, ContentId, MappedTree, PackView, SharedTrees, SyncLazyTrees,
        SyncPackDirs, TreesSeen, body_source, scope, seal_body_source,
    };
    use blaze_fetch::Mode;
    use blaze_fetch::pack::{Builder, Kind as PackKind, Limits as PackLimits};

    #[test]
    fn suites_share_lazy_mapping_after_crate_list_bytes_are_dropped() {
        use blaze_world::crate_list::{CrateList, HEADER_LEN, TREE, VERSION};

        let dir = tempfile::tempdir().expect("fixture");
        let limits = PackLimits { most_files: 8, most_bytes: 1 << 16, most_path: 128 };
        let mut builder = Builder::new(PackKind::Crate, [0x42; 32], limits, 0).expect("builder");
        builder.file("src/lib.rs", Mode::File, b"pub fn ok() {}\n").expect("file");
        let pack_bytes = builder.finish().expect("pack bytes");
        let verified = PackView::open_verified(&pack_bytes).expect("valid pack");
        let key = ContentId::of("shared_pack_dirs test", &pack_bytes);
        let hex_bytes = crate::fetch::key_hex(&key);
        let hex = core::str::from_utf8(&hex_bytes).expect("hex");

        let home = dir.path().join("h");
        let home = crate::store::HomeRoot::BlazeHome(home.to_str().expect("home path"));
        let sources_dir =
            home.format_subpath(blaze_paths::home::names::SOURCES).expect("sources path");
        std::fs::create_dir_all(&sources_dir).expect("sources directory");
        std::fs::write(sources_dir.join(hex), &pack_bytes).expect("publish pack");

        let cache = {
            let mut bytes = vec![0; HEADER_LEN + TREE];
            bytes[..4].copy_from_slice(b"BZCL");
            bytes[4..6].copy_from_slice(&VERSION.to_le_bytes());
            bytes[20..40].fill(0xff); // No sysroot rows.
            bytes[40..44].copy_from_slice(&1u32.to_le_bytes());
            let row = &mut bytes[HEADER_LEN..];
            row[..2].copy_from_slice(&[2, 1]); // Sources store, crates.io pack.
            row[4..36].copy_from_slice(&key.0);
            row[36..68].copy_from_slice(&verified.tree().0);
            let list = CrateList::open(&bytes).expect("crate list");
            SyncLazyTrees::new(Some(home), &list).expect("lazy tree cache")
        };
        let dirs = SyncPackDirs::default();
        assert_eq!(dirs.opened_count(), 0);
        assert_eq!(cache.opened(), 0);
        let first = TreesSeen::default();
        let trees = SharedTrees::new(&cache, &dirs, &first);
        let text = trees.read_str(1, "src/lib.rs").expect("first read");
        assert_eq!(text, "pub fn ok() {}\n");
        assert_eq!(first.opened(), (1, 1));

        for _ in 0..64 {
            let seen = TreesSeen::default();
            let trees = SharedTrees::new(&cache, &dirs, &seen);
            let same = trees.read_str(1, "src/lib.rs").expect("later suite");
            assert!(core::ptr::eq(text, same));
            assert_eq!(seen.opened(), (0, 1));
        }
        assert_eq!(dirs.opened_count(), 1);
    }

    #[test]
    fn cached_pack_fails_closed_on_submodule_paths() {
        let limits = PackLimits { most_files: 8, most_bytes: 1 << 16, most_path: 128 };
        let sub_oid = [0x33u8; 20];
        let mut builder = Builder::new(PackKind::Git, [0x42; 32], limits, 0).expect("builder");
        builder.file("src/lib.rs", Mode::File, b"pub fn ok() {}\n").expect("file");
        builder.file("v8", Mode::Submodule, &sub_oid).expect("submodule");
        let pack_bytes = builder.finish().expect("pack bytes");
        let pack = MappedTree::try_new(blaze_core::Mapping::copy(&pack_bytes), |mapping| {
            PackView::open(mapping.bytes())
        })
        .expect("valid pack");
        let cached = CachedPack::new(pack);

        let ok = cached.get_or_load("src/lib.rs").expect("normal file").expect("present");
        assert_eq!(ok.as_str(), Some("pub fn ok() {}\n"));
        assert!(cached.get_or_load("v8_extra/foo.rs").expect("non-submodule miss").is_none());

        for bad in ["v8", "v8/src/lib.rs"] {
            let Err(err) = cached.get_or_load(bad) else {
                panic!("submodule path `{bad}` must fail closed");
            };
            assert_eq!(
                err,
                blaze_fetch::PackRefused::Submodule {
                    path: blaze_fetch::unpack::Cut::of(bad.as_bytes()),
                    submodule: blaze_fetch::unpack::Cut::of(b"v8"),
                    commit: sub_oid,
                }
            );
        }
    }

    #[test]
    fn cached_pack_keeps_raw_files_in_place_and_reuses_decoded_text() {
        let limits = PackLimits { most_files: 8, most_bytes: 1 << 16, most_path: 128 };
        let mut builder = Builder::new(PackKind::Crate, [0x42; 32], limits, 0).expect("builder");
        let compressed = "pub fn f() {}\n".repeat(512);
        builder.file("a", Mode::File, compressed.as_bytes()).expect("compressed file");
        builder.file("b", Mode::File, b"\xff").expect("binary file");
        builder.file("c", Mode::File, b"text").expect("raw text");
        let bytes = builder.finish().expect("pack bytes");
        let mapping = blaze_core::Mapping::copy(&bytes);
        let pack = MappedTree::try_new(mapping.clone(), |mapping| PackView::open(mapping.bytes()))
            .expect("valid pack");
        drop(mapping);
        let cached = CachedPack::new(pack);
        let view = cached.pack.view();
        let load = |path| cached.get_or_load(path).expect("read").expect("present");

        assert_ne!(view.entry(0).codec, blaze_fetch::pack::Codec::Raw);
        let text = load("a").as_str().expect("text");
        assert_eq!(text, compressed);
        assert!(core::ptr::eq(text, load("a").as_str().expect("text")));
        assert_eq!(load("b").as_str(), None);
        assert!(core::ptr::eq(view.entry(1).stored, load("b").as_bytes().expect("bytes")));
        let raw = load("c").as_str().expect("text");
        assert_eq!(raw, "text");
        assert!(core::ptr::eq(view.entry(2).stored, raw.as_bytes()));
    }

    #[test]
    fn checkout_cache_reads_once_caches_digest_and_catches_stale_on_fresh_cache() {
        let dir =
            tempfile::Builder::new().prefix("checkout-cache-").tempdir_in(".").expect("fixture");
        let root = dir.path().join("ws");
        std::fs::create_dir_all(root.join("src")).expect("source folder");
        let lib_path = root.join("src/lib.rs");
        let bin_path = root.join("src/data.bin");
        let first_text: &[u8] = b"pub fn one() -> u32 { 1 }\n";
        let second_text: &[u8] = b"pub fn one() -> u32 { 2 }\n";
        let raw_bin: &[u8] = &[0xff, 0xfe, 0x00, 0x41];
        std::fs::write(&lib_path, first_text).expect("publish lib.rs");
        std::fs::write(&bin_path, raw_bin).expect("publish data.bin");

        let cache = CheckoutCache::new();
        assert_eq!(cache.get_digest("src/lib.rs"), None);
        let (path, entry) = cache.get_or_load(&root, "src/lib.rs");
        assert_eq!(path, "src/lib.rs");
        assert_eq!(entry.as_str(), Some("pub fn one() -> u32 { 1 }\n"));
        assert_eq!(entry.as_bytes(), Some(first_text));
        let expected_first = ContentId::of(crate::sweep::FILE_DOMAIN, first_text);
        assert_eq!(entry.digest(), Some(expected_first));
        assert_eq!(cache.get_digest("src/lib.rs"), Some(expected_first));
        assert_eq!(cache.cached_path("src/lib.rs"), Some("src/lib.rs"));

        // Mutate file on disk: same command's cache must serve the first snapshot without re-reading.
        std::fs::write(&lib_path, second_text).expect("republish lib.rs");
        let (_, again) = cache.get_or_load(&root, "src/lib.rs");
        assert_eq!(again.as_str(), Some("pub fn one() -> u32 { 1 }\n"));
        assert_eq!(cache.get_digest("src/lib.rs"), Some(expected_first));

        // Non-UTF-8 binary file: readable as bytes, None as str/digest, Unknown(Utf8Error) as source.
        let (bpath, bentry) = cache.get_or_load(&root, "src/data.bin");
        assert_eq!(bpath, "src/data.bin");
        assert_eq!(bentry.as_str(), None);
        assert_eq!(bentry.as_bytes(), Some(raw_bin));
        assert_eq!(bentry.digest(), None);
        assert!(bentry.as_source(bpath).is_err());

        // Absent and dot-segment paths map to Absent.
        let (_, missing) = cache.get_or_load(&root, "src/missing.rs");
        assert!(matches!(missing.as_source("src/missing.rs"), Ok(None)));
        assert_eq!(missing.as_bytes(), None);
        let (_, dotdot) = cache.get_or_load(&root, "../escape.rs");
        assert!(matches!(dotdot.as_source("../escape.rs"), Ok(None)));

        // Drop cleans up without panic; a fresh cache for a new command observes the mutated file.
        drop(cache);
        let fresh = CheckoutCache::new();
        let (_, fresh_entry) = fresh.get_or_load(&root, "src/lib.rs");
        let expected_second = ContentId::of(crate::sweep::FILE_DOMAIN, second_text);
        assert_eq!(fresh_entry.as_str(), Some("pub fn one() -> u32 { 2 }\n"));
        assert_eq!(fresh_entry.digest(), Some(expected_second));
        assert_eq!(fresh.get_digest("src/lib.rs"), Some(expected_second));
    }

    #[test]
    fn body_source_seals_item_grain_proof_deterministically() {
        let a = ContentId::of("body test", b"fn a() {}");
        let b = ContentId::of("body test", b"fn b() {}");
        assert_eq!(body_source(a), body_source(a));
        assert_ne!(body_source(a), body_source(b));
        scope(|snap| {
            let proof = seal_body_source(snap, a);
            assert_eq!(proof.read_count(), 1);
            assert_eq!(proof.key(), body_source(a));
            proof.discard();
        });
    }
}
