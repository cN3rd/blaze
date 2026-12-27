//! Wave-0 speculative parallel source + ZIR outline pre-pass and Kahn forward-wake
//! critical-path scheduler for `Stage::Names` (Rule 100 `pipeline-dont-barrier`: `Max`, never `Sum`).
//!
//! 1. **Wave-0 Parallel All-Crate Pre-Pass (`PreparsedOutlines`, `preparse_world_outlines`):**
//!    Lexing, parsing, and raw ZIR `Outline` extraction have zero crate-dependency edges. At
//!    $t = 0$ of `Stage::Names` on cold/multi-crate builds, all uncached crates' packs are opened
//!    in parallel, their `.rs` files are discovered and sorted LPT heaviest-first, and every
//!    core reads and outlines them concurrently into a lock-free-read [`papaya::HashMap`]
//!    keyed by `(ContentId(text), Edition, Extensions)` (Rule 21 content-addressed, item-relative,
//!    and worker-order invariant). When each crate's `Names` task later wakes, its source texts
//!    and parsed ZIR outlines are already warm in memory.
//! 2. **Kahn Forward-Wake Priority Scheduler (`KahnScheduler`):**
//!    Pure sans-IO core tracking atomic `remaining_deps[node]` and flat CSR `dependents[node]`
//!    with Graham/Hu Critical-Path + LPT source-bytes priority (`critical_height(u) = work(u) +
//!    max_{v in dependents[u]} critical_height(v)`). The exact millisecond a dependency finishes,
//!    its direct dependents decrement `remaining_deps` and wake immediately into the `Heap4`
//!    worklist — zero fixed-wavefront barriers waiting on slow siblings.

use blaze_own::cap::VecInCompat;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::alloc::Global;

use papaya::HashMap as SharedMap;
use blaze_fetch::Mode;
use blaze_own::Alloc;
use std::sync::Arc;
use blaze_own::SharedAlloc;
use std::vec::Vec;
use blaze_scope::resolve::SharedOutline;
use blaze_surface::Edition;
use blaze_zir::Extensions;
use blaze_zir::file_items::Outline;
use std::time::Instant as Clock;
use blaze_mem::{Frame, Tag};
use std::path::Path;

use crate::engine_tasks::Outlined;
use crate::job_texts::SyncPacks;

pub(crate) use blaze_driver::outline_schedule::{
    KahnScheduler, NamesParallelStats, OutlineCacheKey, PreparseStats,
};

/// Bounded ceiling on pre-parsed files cached in one `Names` stage (Rule 18).
pub(crate) const MAX_PREPARSE_FILES: usize = 16_384;

/// Bounded ceiling on total UTF-8 source bytes pre-parsed in one `Names` stage (Rule 18).
const MAX_PREPARSE_SOURCE_BYTES: u64 = 256 << 20;

/// Bounded ceiling on any single file pre-parsed in Wave-0 (Rule 18).
const MAX_SINGLE_PREPARSE_BYTES: u64 = 16 << 20;

struct PreparsedOutlinesInner {
    entries: SharedMap<OutlineCacheKey, SharedOutline, foldhash::fast::FixedState>,
    slots: AtomicUsize,
    preparsed_files: AtomicU64,
    preparsed_bytes: AtomicU64,
    preparse_ns: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
}

/// Stage-scoped, lock-free-read concurrent cache of pre-parsed ZIR [`SharedOutline`]s, shared
/// across all `Names` workers via `Arc` and freed in bulk when `Stage::Names` finishes (Rule 70).
pub(crate) struct PreparsedOutlines(Arc<PreparsedOutlinesInner, SharedAlloc<'static>>);

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PreparsedOutlines>();
};

impl PreparsedOutlines {
    pub(crate) fn new(heap: SharedAlloc<'static>) -> Self {
        Self(Arc::new_in(
            PreparsedOutlinesInner {
                entries: SharedMap::with_hasher(foldhash::fast::FixedState::default()),
                slots: AtomicUsize::new(0),
                preparsed_files: AtomicU64::new(0),
                preparsed_bytes: AtomicU64::new(0),
                preparse_ns: AtomicU64::new(0),
                hits: AtomicU64::new(0),
                misses: AtomicU64::new(0),
            },
            heap,
        ))
    }

    #[inline]
    pub(crate) fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// Lock-free lookup of a pre-parsed outline, copying its immutable columns into `alloc`.
    #[cfg(test)]
    pub(crate) fn get_into<'a>(
        &self,
        text: &str,
        edition: Edition,
        defaults: Extensions,
        alloc: Alloc<'a>,
    ) -> Option<Outline> {
        let key = OutlineCacheKey::of(text, edition, defaults);
        let pin = self.0.entries.pin();
        if let Some(cached) = pin.get(&key) {
            self.0.hits.fetch_add(1, Ordering::Relaxed);
            Some(cached.copy_into(alloc))
        } else {
            self.0.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// Lock-free lookup by precomputed [`OutlineCacheKey`], copying into `alloc`.
    pub(crate) fn get_key_into<'a>(&self, key: &OutlineCacheKey, alloc: Alloc<'a>) -> Option<Outline> {
        let pin = self.0.entries.pin();
        if let Some(cached) = pin.get(key) {
            self.0.hits.fetch_add(1, Ordering::Relaxed);
            Some(cached.copy_into(alloc))
        } else {
            self.0.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// Inserts a parsed [`SharedOutline`] under `key` if absent and under [`MAX_PREPARSE_FILES`].
    /// Returns `true` only when this call inserted a fresh entry (preventing double-counting on
    /// concurrent races over identical content).
    pub(crate) fn insert_key(&self, key: OutlineCacheKey, outline: SharedOutline) -> bool {
        let pin = self.0.entries.pin();
        if pin.contains_key(&key) {
            return false;
        }
        let mut count = self.0.slots.load(Ordering::Acquire);
        loop {
            if count >= MAX_PREPARSE_FILES {
                return false;
            }
            match self.0.slots.compare_exchange_weak(count, count + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(updated) => count = updated,
            }
        }
        match pin.try_insert(key, outline) {
            Ok(_) => true,
            Err(_) => {
                self.0.slots.fetch_sub(1, Ordering::AcqRel);
                false
            }
        }
    }

    /// True if `key` is already cached.
    pub(crate) fn contains_key(&self, key: &OutlineCacheKey) -> bool {
        self.0.entries.pin().contains_key(key)
    }

    /// Snapshot of pre-pass and hit/miss counters.
    pub(crate) fn stats(&self) -> PreparseStats {
        PreparseStats {
            preparsed_files: self.0.preparsed_files.load(Ordering::Relaxed),
            preparsed_bytes: self.0.preparsed_bytes.load(Ordering::Relaxed),
            preparse_ns: self.0.preparse_ns.load(Ordering::Relaxed),
            hits: self.0.hits.load(Ordering::Relaxed),
            misses: self.0.misses.load(Ordering::Relaxed),
        }
    }

    fn record_preparse(&self, files: u64, bytes: u64, elapsed_ns: u64) {
        self.0.preparsed_files.fetch_add(files, Ordering::Relaxed);
        self.0.preparsed_bytes.fetch_add(bytes, Ordering::Relaxed);
        self.0.preparse_ns.fetch_add(elapsed_ns, Ordering::Relaxed);
    }
}

/// Splits a world source path (`/<tree>/<inner>`) into `(tree_index, inner_path)`.
#[inline]
fn split_tree_path(path: &str) -> Option<(usize, &str)> {
    let rest = path.strip_prefix('/')?;
    let (tree_str, inner) = rest.split_once('/')?;
    let tree = tree_str.parse::<usize>().ok()?;
    Some((tree, inner))
}

/// Parent directory prefix of `inner` (including trailing `'/'`, or `""` for root-level files).
#[inline]
fn dir_prefix(inner: &str) -> &str {
    match inner.rfind('/') {
        Some(slash) => &inner[..=slash],
        None => "",
    }
}

#[derive(Clone, Copy)]
struct CrateTarget<'a> {
    crate_idx: usize,
    tree: usize,
    root_inner: &'a str,
    root_dir: &'a str,
    edition: Edition,
    defaults: Extensions,
}

struct PreparseWorkItem {
    tree: usize,
    path: blaze_own::String<SharedAlloc<'static>>,
    raw_len: u64,
    edition: Edition,
    defaults: Extensions,
}

#[expect(clippy::too_many_arguments, reason = "pack discovery worker helper")]
fn discover_one_tree(
    tree: usize,
    packs: SyncPacks<'_>,
    pack_targets_slice: &[CrateTarget<'_>],
    scratch: &Frame,
    heap: SharedAlloc<'static>,
    local_work: &mut Vec<PreparseWorkItem, Global>,
    local_bytes: &mut Vec<(usize, u64), Global>,
) {
    let view = match packs {
        SyncPacks::Open(views) => views.get(tree.checked_sub(1).unwrap_or(usize::MAX)).copied(),
        SyncPacks::SyncLazy(lazy) => lazy.tree(scratch, tree),
    };
    let Some(view) = view else { return };
    let lo = pack_targets_slice.partition_point(|t| t.tree < tree);
    let Some(tail) = pack_targets_slice.get(lo..) else { return };
    let Some(targets) = tail.get(..tail.partition_point(|t| t.tree == tree)) else { return };
    for entry in view.entries() {
        if entry.mode == Mode::Submodule || !edition::is_source_path(entry.path) || entry.raw_len > MAX_SINGLE_PREPARSE_BYTES {
            continue;
        }
        for target in targets {
            if entry.path == target.root_inner
                || (!target.root_dir.is_empty() && entry.path.starts_with(target.root_dir))
                || (target.root_dir.is_empty() && !entry.path.contains('/'))
            {
                local_bytes.push((target.crate_idx, entry.raw_len));
                local_work.push(PreparseWorkItem {
                    tree,
                    path: blaze_own::String::from_str_in(entry.path, heap),
                    raw_len: entry.raw_len,
                    edition: target.edition,
                    defaults: target.defaults,
                });
            }
        }
    }
}

#[expect(clippy::too_many_arguments, reason = "wave-0 outline worker helper")]
fn parse_one_work_item(
    item: &PreparseWorkItem,
    packs: SyncPacks<'_>,
    corrected: &[(u32, &str, &str)],
    root: &Path,
    scratch: &Frame,
    cache: &PreparsedOutlines,
    heap: SharedAlloc<'static>,
    parsed_files: &AtomicU64,
    parsed_bytes: &AtomicU64,
) {
    let inner = item.path.as_str();
    let corrected_text = corrected
        .iter()
        .find(|(t, p, _)| usize::try_from(*t).ok() == Some(item.tree) && *p == inner)
        .map(|(_, _, text)| *text);
    let text_opt: Option<&str> = if let Some(text) = corrected_text {
        Some(text)
    } else if item.tree == 0 {
        match packs {
            SyncPacks::SyncLazy(lazy) => lazy.read_checkout(root, inner).1.as_str(),
            SyncPacks::Open(_) => {
                if crate::sweep::split_above(inner).is_none()
                    && inner.split('/').any(|part| part == ".." || part == ".")
                {
                    None
                } else {
                    let mut bytes = std::vec::Vec::new();
                    if crate::sweep::read_checkout_file(root, inner, &mut bytes).is_ok() {
                        core::str::from_utf8(scratch.alloc_slice_copy(&bytes)).ok()
                    } else {
                        None
                    }
                }
            }
        }
    } else {
        match packs {
            SyncPacks::SyncLazy(lazy) => lazy.read_str(scratch, item.tree, inner),
            SyncPacks::Open(views) => views
                .get(item.tree.checked_sub(1).unwrap_or(usize::MAX))
                .and_then(|view| view.read_str_slice(inner, scratch).ok().flatten()),
        }
    };
    let Some(text) = text_opt else { return };
    let text_len = u64::try_from(text.len()).unwrap_or(u64::MAX);
    if text_len > MAX_SINGLE_PREPARSE_BYTES {
        return;
    }
    // Atomically reserve against the actual parsed-byte ceiling (Rule 18).
    let reserved = parsed_bytes
        .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            let next = cur.checked_add(text_len)?;
            (next <= MAX_PREPARSE_SOURCE_BYTES).then_some(next)
        })
        .is_ok();
    if !reserved {
        return;
    }
    let key = OutlineCacheKey::of(text, item.edition, item.defaults);
    if cache.contains_key(&key) {
        parsed_bytes.fetch_sub(text_len, Ordering::AcqRel);
        return;
    }
    let outlined = SharedOutline::parse_with_defaults(text, item.edition, item.defaults, heap);
    if cache.insert_key(key, outlined) {
        parsed_files.fetch_add(1, Ordering::Relaxed);
    } else {
        parsed_bytes.fetch_sub(text_len, Ordering::AcqRel);
    }
}

/// Output of the Wave-0 all-crate pre-pass: per-crate discovered source byte weights
/// (feeding Graham/Hu Critical-Path + LPT priority scheduling) plus pre-pass telemetry.
pub(crate) struct PreparseOutcome {
    /// Total discovered `.rs` source bytes per crate index (`0..crates.len()`).
    pub(crate) crate_source_bytes: Vec<u64, Global>,
    pub(crate) stats: PreparseStats,
}

/// Wave-0 speculative source + ZIR outline pre-pass across all `target_crates` at $t = 0$.
///
/// Opens source packs, enumerates `.rs` files per crate, sums per-crate LPT source bytes,
/// sorts files LPT heaviest-first, and parses ZIR [`SharedOutline`]s into `cache`
/// (content-keyed by `(ContentId, Edition, Extensions)`).
#[expect(clippy::too_many_arguments, reason = "Wave-0 pre-pass handles, each explicitly named")]
pub(crate) fn preparse_world_outlines(
    crates: &[blaze_world::Crate<'_>],
    target_crates: &[usize],
    packs: SyncPacks<'_>,
    corrected: &[(u32, &str, &str)],
    root: &Path,
    outlined: &[Outlined<'_>],
    _workers: core::num::NonZeroU32,
    _clock: &Clock,
    cache: &PreparsedOutlines,
    heap: SharedAlloc<'static>,
) -> Result<PreparseOutcome, crate::CliError> {
    let mut crate_source_bytes = Vec::from_elem_in(0u64, crates.len(), Global);
    if target_crates.is_empty() || crates.is_empty() {
        return Ok(PreparseOutcome { crate_source_bytes, stats: cache.stats() });
    }
    let started = Clock::now();

    // 1. Collect crate targets and group pack trees for parallel pack open + entry discovery.
    let mut pack_targets: Vec<CrateTarget<'_>, Global> = Vec::with_capacity_in(target_crates.len(), Global);
    let mut checkout_targets: Vec<CrateTarget<'_>, Global> = Vec::new_in(Global);
    let mut unique_trees: Vec<usize, Global> = Vec::new_in(Global);
    for &at in target_crates {
        let Some(krate) = crates.get(at) else { continue };
        let Some((tree, root_inner)) = split_tree_path(krate.input.root) else { continue };
        let target = CrateTarget {
            crate_idx: at,
            tree,
            root_inner,
            root_dir: dir_prefix(root_inner),
            edition: krate.input.edition,
            defaults: edition::Extensions::NONE,
        };
        if tree == 0 {
            checkout_targets.push(target);
        } else {
            pack_targets.push(target);
            unique_trees.push(tree);
        }
    }
    unique_trees.sort_unstable();
    unique_trees.dedup();
    pack_targets.sort_unstable_by_key(|t| (t.tree, t.crate_idx));

    // 2. Phase 0a: Open packs and discover `.rs` entries.
    let mut work: Vec<PreparseWorkItem, Global> = Vec::new_in(Global);
    if !unique_trees.is_empty() {
        let mut local_bytes = Vec::new_in(Global);
        let mut scratch = Frame::new(Tag::Nameres)
            .map_err(|_| crate::CliError::Text { what: "names preparse frame could not be reserved" })?;
        for &tree in unique_trees.iter() {
            discover_one_tree(tree, packs, &pack_targets, &scratch, heap, &mut work, &mut local_bytes);
            let _ = scratch.reset();
        }
        for (crate_idx, bytes) in local_bytes {
            if let Some(slot) = crate_source_bytes.get_mut(crate_idx) {
                *slot = slot.saturating_add(bytes);
            }
        }
    }

    // Also include checkout crate roots + outlined member `.rs` files in Wave-0.
    for target in checkout_targets.iter() {
        work.push(PreparseWorkItem {
            tree: 0,
            path: blaze_own::String::from_str_in(target.root_inner, heap),
            raw_len: 4096,
            edition: target.edition,
            defaults: target.defaults,
        });
        if let Some(slot) = crate_source_bytes.get_mut(target.crate_idx) {
            *slot = slot.saturating_add(4096);
        }
        if !target.root_dir.is_empty() {
            for one in outlined {
                if crate::data_include::is_data(one.edition) {
                    continue;
                }
                let Ok(path_str) = core::str::from_utf8(one.path.as_slice()) else { continue };
                if edition::is_source_path(path_str) && path_str.starts_with(target.root_dir) {
                    let est = one
                        .made
                        .as_ref()
                        .ok()
                        .and_then(|rec| rec.payload_bytes().ok())
                        .map_or(2048, |b| u64::try_from(b.len()).unwrap_or(u64::MAX));
                    if let Some(slot) = crate_source_bytes.get_mut(target.crate_idx) {
                        *slot = slot.saturating_add(est);
                    }
                    work.push(PreparseWorkItem {
                        tree: 0,
                        path: blaze_own::String::from_str_in(path_str, heap),
                        raw_len: est,
                        edition: target.edition,
                        defaults: target.defaults,
                    });
                }
            }
        }
    }

    // Deduplicate identical `(tree, path, edition, defaults)` entries, then sort LPT heaviest-first
    // so giant files start on the very first worker slot (Rule 100).
    work.sort_unstable_by(|a, b| {
        a.tree
            .cmp(&b.tree)
            .then_with(|| a.path.as_str().cmp(b.path.as_str()))
            .then_with(|| a.edition.cmp(&b.edition))
            .then_with(|| a.defaults.cmp(&b.defaults))
    });
    work.dedup_by(|a, b| {
        a.tree == b.tree
            && a.path.as_str() == b.path.as_str()
            && a.edition == b.edition
            && a.defaults == b.defaults
    });
    work.sort_unstable_by(|a, b| {
        b.raw_len
            .cmp(&a.raw_len)
            .then_with(|| a.tree.cmp(&b.tree))
            .then_with(|| a.path.as_str().cmp(b.path.as_str()))
    });

    // Enforce bounded file and source-byte ceilings (Rule 18).
    let mut capped_len = 0usize;
    let mut acc_bytes = 0u64;
    for item in work.iter() {
        if capped_len >= MAX_PREPARSE_FILES || acc_bytes.saturating_add(item.raw_len) > MAX_PREPARSE_SOURCE_BYTES {
            break;
        }
        acc_bytes = acc_bytes.saturating_add(item.raw_len);
        capped_len = capped_len.saturating_add(1);
    }
    work.truncate(capped_len);

    // 3. Phase 0b: read and ZIR outline bounded source files.
    let parsed_files = AtomicU64::new(0);
    let parsed_bytes = AtomicU64::new(0);
    if !work.is_empty() {
        let mut scratch = Frame::new(Tag::Nameres)
            .map_err(|_| crate::CliError::Text { what: "names preparse frame could not be reserved" })?;
        for item in work.iter() {
            parse_one_work_item(item, packs, corrected, root, &scratch, cache, heap, &parsed_files, &parsed_bytes);
            let _ = scratch.reset();
        }
    }

    let elapsed_ns = crate::engine_times::ns(started.elapsed());
    cache.record_preparse(
        parsed_files.load(Ordering::Relaxed),
        parsed_bytes.load(Ordering::Relaxed),
        elapsed_ns,
    );
    Ok(PreparseOutcome { crate_source_bytes, stats: cache.stats() })
}

/// Computes exact bottom-up Graham/Hu Critical-Path + LPT weights (`critical_height[u] = work[u] +
/// max_{v in dependents[u]} critical_height[v]`) over a precomputed [`super::NamesDag`] using
/// actual discovered per-crate source bytes from Wave-0.
pub(crate) fn reweight_critical_heights<'mem>(
    dag: &super::NamesDag,
    crate_source_bytes: &[u64],
    alloc: Alloc<'mem>,
) -> Vec<u64, Alloc<'mem>> {
    blaze_driver::outline_schedule::reweight_critical_heights(
        dag.len(), dag.topo(), |node| dag.dependents_of(node), crate_source_bytes, alloc,
    )
}
