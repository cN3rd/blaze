//! Records by key (drive.md, "The system side", "Store"; "The store under the
//! command"): ONE store a user, blaze-cas's plain store at `<home>/.blaze/`
//! [`plain_place::STORE_DIR`] (`v2/store/f5s3`: its forms name its folder, D160), read and
//! written by every checkout and worktree, records read IN PLACE ([`plain_place`]). A get is
//! a probe of the segments the head names, each mapped at its first probe; the request's first
//! pool task maps the rest ([`Store::map_all`]); a put is copied once into the command's arena;
//! the commit, the seal and a bounded compaction come after the answer is printed
//! ([`plain_place::after_answer`], called by main.rs's outer function).
//!
//! A key missed by the store is asked of a named origin when one is named; what comes back is
//! checked by the read path against the signed head's chain of digests, put, then answered.
//! What is not fetched is a typed miss: one line on stderr says what and why for each kind, and
//! the request computes the record locally. That is not a fallback (remote-read.md, "Not
//! fetched"): the local computation is the record's definition and the origin a cache of it.
//!
//! THE OLD HOME. The stand-in's folders (the home's `.blaze/shared` and `.blaze/own`, a
//! checkout's `.blaze/packs`) are an old form: looked for once (a root records the look),
//! reported by name ([`old_home`]), never read, migrated or deleted; their records are made
//! again (rule 26).

use blaze_own::cap::VecCompat;
use blaze_drive::profile::Profile;
use blaze_drive::record::Stored;
use blaze_drive::{Key, Kind, Name};
use blaze_ladder::code_records::CodeKey;
use blaze_ids::ContentId;

use core::fmt;
use crate::guarded::Scratch;
use core::time::Duration;
use core::sync::atomic::{AtomicU64, Ordering};

use blaze_cas::plain::{ExtentError, ExtentSpec, Lent, Liveness, Settings, Snapshot};
use blaze_core::Driver;
use blaze_own::{Alloc, Arc, Share};
use bstd::Stopped;
use bstd::clock::Clock;
use bstd::cx::Cx;
use bstd::fs::{Dir, Fs, FsError, FsKind, ReadWrite};
use core::alloc::Allocator;
use std::alloc::Global;
use bstd::mem::Bytes;
use bstd::out::Out;
use bstd::path::Path;
use bstd::Deadline;
use bstd::net::{Addr, Net};
use bstd::url::Url;
use bstd::roots::Roots;

use crate::CliError;

/// The command's store on blaze-cas's plain store: `Lent`, `PlainPlace`, the proof.
pub(crate) mod plain_place;
pub use plain_place::{Facts, Held, PlaceError, PlainPlace, StoreAlloc};

/// Selective fast `zstd` (`BZR1`) envelope for large decoded-on-read CAS records.
pub(crate) use blaze_cli_store_ops::record_codec;

/// What keeps a record after its command: one typed root per lifetime class.
pub(crate) mod roots;



/// Cross-worktree singleflight for remote/pack fetches (`fetch.<scope_hex16>.lock`).
pub(crate) use blaze_cli_store_ops::singleflight;


/// Per-install 32-byte `0600` secret under `<BLAZE_HOME>/env-secret` for keying local env-var
/// store digests against offline rainbow-table guessing (issue #1623).
pub(crate) use blaze_cli_store_ops::env_secret;


/// Whether this blaze is a trusted builder's (CI's: blaze-cli's `publish` feature, D136): its
/// store is opened as a trusted writer's, so a record every name of which is public (the
/// toolchain's, [`Sharing`]) is put `PUBLIC`, which `blaze store publish` lays out. A
/// developer's blaze puts every record `LOCAL`, and nothing it makes is ever published.
pub(crate) use blaze_cli_store_ops::TRUSTED_BUILDER;

/// Answer of [`Store::get_committed`]: a committed segment borrow (`'m`), an uncommitted put
/// currently in this command's arena (to be read through a [`SharedSnapshot`] so the arena frees
/// on commit), or absent.
#[derive(Clone, Copy)]
pub enum Committed<'m> {
    Found(Held<'m>),
    InArena,
    Absent,
}

/// The seam the request reads and writes records through. `'m` is the borrow of the command's
/// [`Lent`]: a [`Held<'m>`] outlives every later get and put (blaze-cas plain/lent.rs).
pub trait Store<'m> {
    /// The committed records visible to one request's read-only workers. `None` is a typed
    /// refusal for a test or alternate store that cannot lend the immutable view.
    fn snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        Ok(None)
    }

    /// Lazy on-demand read-only snapshot for CLI/JIT boot paths (maps 0 extra segments upfront on
    /// native OS drivers, mapping individual segments only on Ribbon sidecar hit).
    fn lazy_snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        self.snapshot()
    }

    /// The drive can hand a body inputs still in its put arena. Seal those inputs before
    /// lending the round's read-only view to the workers.
    fn commit_for_body_reads(&mut self) -> Result<SharedSnapshot, CliError> {
        Err(CliError::Text { what: "this store cannot commit the body round's expansion records" })
    }

    /// The record at `key`, in place; `None` when there is none.
    fn get(&mut self, cx: &Cx, key: Key) -> Result<Option<Held<'m>>, CliError>;
    /// Committed-only in-place lookup: borrows a committed segment for `'m` without pinning any
    /// uncommitted arena. Returns [`Committed::InArena`] when `key` is an uncommitted put.
    fn get_committed(&mut self, cx: &Cx, key: Key) -> Result<Committed<'m>, CliError> {
        match self.get(cx, key)? {
            Some(held) => Ok(Committed::Found(held)),
            None => Ok(Committed::Absent),
        }
    }
    /// Non-lending existence check (uncommitted puts or committed segments).
    fn contains(&mut self, cx: &Cx, key: Key) -> Result<bool, CliError> {
        Ok(self.get(cx, key)?.is_some())
    }
    /// Number of commits completed through this store so far (used to drop stale snapshots).
    fn commits(&self) -> u32 {
        0
    }
    /// The record at `key` copied into `into`, for a reader whose bytes must live in its own
    /// frame (a pool job's); `false` when there is none.
    fn get_into(&mut self, cx: &Cx, key: Key, into: &mut Bytes) -> Result<bool, CliError> {
        match self.get(cx, key)? {
            Some(held) => {
                into.try_extend(held.bytes).map_err(|stopped| CliError::Store(StoreFailure::Copy(stopped)))?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
    /// `bytes` at `key`. A key already held with equal bytes is left as it is (rule 25); other
    /// bytes are refused (rule 21).
    fn put(&mut self, cx: &Cx, key: Key, bytes: &[u8]) -> Result<(), CliError>;
    /// Batched local-namespace put with precomputed CRC-32C checksums (`blaze_cas::plain::record_crc`).
    /// Workers compute checksums in parallel; the store probes existing segments and commits in
    /// parallel via `CxPar` when writing to the local namespace.
    fn put_local_batch_with_crc(
        &mut self,
        cx: &Cx,
        items: &[(Key, blaze_keyed::kind::Tag, &[u8], u32)],
    ) -> Result<(), CliError> {
        for &(key, _tag, bytes, _crc) in items {
            self.put(cx, key, bytes)?;
        }
        Ok(())
    }
    /// [`Store::put`] of the concatenation of `parts` (a record's head and payload), never
    /// joined first: the bytes go to the store from where their writer made them.
    fn put_parts(&mut self, cx: &Cx, key: Key, parts: &[&[u8]]) -> Result<(), CliError>;
    /// A record a task made beside its own (an expansion record: `tag`
    /// [`blaze_keyed::kind::ReservedTag::Expansion`]), keyed by its bytes and put beside its owner's record
    /// (right after it on the engine's path, right before it on the machine's: work.rs
    /// `PendingExtras`), whose parts are `owner` (as [`Store::put_parts`] took them): it goes to the
    /// namespace its owner goes to. Equal bytes already held under `key` are
    /// [`blaze_keyed::store::Put::Same`], whichever namespace holds them; other bytes are
    /// refused (rule 21).
    fn put_record(&mut self, cx: &Cx, key: Key, tag: blaze_keyed::kind::Tag, owner: &[&[u8]], bytes: &[u8]) -> Result<blaze_keyed::store::Put, CliError>;
    /// The keys of the records put beside `owner` ([`Store::put_record`]) filed as one index
    /// beside it (blaze-cas `Plain::index_beside`), so a root naming `owner` through an index
    /// keeps them too ([`CommandStore::pin_through`]); a store with no roots keeps nothing.
    fn index_beside(&mut self, cx: &Cx, owner: Key, keys: &[Key]) -> Result<(), CliError>;
    /// Every segment the head names mapped, and every parked one checked: restricted to explicit
    /// maintenance, scrub, GC, and whole-store audit paths (never CLI/JIT boot; Rule 16, Rule 54).
    fn map_all_for_maintenance(&mut self, cx: &Cx) -> Result<(), CliError>;
    /// Once the request has its answer: the store's facts into `profile` (the commit itself
    /// comes after the answer is printed, [`plain_place::after_answer`]).
    fn after_answer(&mut self, cx: &Cx, profile: &mut Profile) -> Result<(), CliError>;
    /// The `CrateScope` subjects of crates whose records hold nothing of a project (the
    /// toolchain's), told by the names step once its world is made: a trusted builder puts
    /// their records in the public namespace.
    fn public_crates(&mut self, subjects: &[ContentId]);
    /// The `CrateScope` subjects of the toolchain's crates (a subset of the public ones), told
    /// by the names step with them: their records are kept under the toolchain's root, for
    /// every checkout on the toolchain (store/roots.rs `keep_toolchain`).
    fn toolchain_crates(&mut self, subjects: &[ContentId]);
    /// A record made of the toolchain alone, read or put this command (a side's library-features
    /// listing, scripts.rs `CommandFeatures`): kept under the toolchain's root with the
    /// toolchain's crates' records, by the answer's save ([`CommandStore::keep_toolchain`]),
    /// renewed with that root. A store with no roots keeps nothing.
    fn keep_with_toolchain(&mut self, key: Key) -> Result<(), CliError>;
    /// What this store's puts cost the process so far (rules 50, 51): the copies of records it
    /// made into the heap and the bytes of them it holds now, counted where it copies.
    fn kept(&self) -> StoreKept;
}

/// A verified, immutable view of the store's committed generation. The mappings are owned by the
/// snapshot and can be read concurrently by body workers without borrowing the mutable command
/// store.
pub(crate) struct StoreSnapshot {
    // Fields drop in declaration order. Retire proofs before releasing their backing.
    pack_checks: [bstd::sync::RwLock<PackChecks>; 32],
    inner: Snapshot<blaze_mem::Kept>,
    expansion_demands: bstd::sync::CachePadded<AtomicU64>,
}

pub(crate) type SharedSnapshot = Arc<StoreSnapshot, blaze_mem::Kept>;

type PackChecks = blaze_hash::Map<
    (usize, usize),
    Arc<crate::front_load::FileItemsCheck, blaze_mem::Kept>,
    blaze_hash::FixedState,
    blaze_mem::Kept,
>;

/// Only get_pack can pair these bytes with their owning mapping's checks.
pub(crate) struct SnapshotPack<'a> {
    key: Key,
    bytes: &'a [u8],
    owner: &'a StoreSnapshot,
}

impl<'a> SnapshotPack<'a> {
    #[expect(unsafe_code, reason = "the snapshot pins each checked payload until drop")]
    pub(crate) fn open(
        &self,
        file: u32,
        digest: ContentId,
        surface: ContentId,
    ) -> Result<(ContentId, blaze_surface::FileItemsView<'a>), blaze_scope::items_record::ItemsRecordError> {
        use blaze_scope::items_record::{ItemsRecordError, OpenRefusal};
        let (found, payload) = crate::front_load::pack_payload(self.bytes, self.key, file, digest)?;
        let range = (payload.as_ptr().addr(), payload.len());
        let shard = &self.owner.pack_checks[(range.0 >> 4) % self.owner.pack_checks.len()];
        let existing = shard.read().get(&range).map(Share::share);
        let check = existing.unwrap_or_else(|| {
            let mut checks = shard.write();
            Share::share(checks.entry(range).or_insert_with(|| {
                Arc::new_in(crate::front_load::FileItemsCheck::default(), CAS_PAR_ALLOC)
            }))
        });
        // SAFETY: the snapshot pins immutable mapped segments (including lazy
        // mappings) and published arena bytes below its watermark until drop.
        // Only this exact address and length in this owner can reach the cell.
        let view = unsafe { check.read(payload) }.map_err(|why| ItemsRecordError::FileItemsRead { file, why })?;
        if view.file() != digest {
            return Err(ItemsRecordError::FileItemsUnavailable {
                file,
                what: "cached pack FileItems view digest disagrees with file text (store.rs)",
                why: OpenRefusal::Found,
            });
        }
        if found != surface {
            return Err(ItemsRecordError::FileItemsSurfaceConflict { file, expected: surface, found });
        }
        Ok((found, view))
    }
}

impl StoreSnapshot {
    fn new(inner: Snapshot<blaze_mem::Kept>) -> Self {
        Self {
            pack_checks: core::array::from_fn(|_| bstd::sync::RwLock::new("snapshot FileItems checks", blaze_hash::Map::new(blaze_hash::MapOpts {
                hasher: blaze_hash::FixedState, alloc: CAS_PAR_ALLOC, capacity: None,
            }))),
            inner,
            expansion_demands: bstd::sync::CachePadded::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn pack_validations(&self) -> usize {
        self.pack_checks.iter().map(|shard| {
            shard.read().iter().map(|(_, check)| check.validations()).sum::<usize>()
        }).sum()
    }

    pub(crate) fn get_pack(&self, key: Key) -> Result<Option<SnapshotPack<'_>>, blaze_cas::plain::SnapshotError> {
        Ok(self.get(key)?.map(|bytes| SnapshotPack { key, bytes, owner: self }))
    }

    pub(crate) fn from_lent(lent: &CommandLent) -> Result<SharedSnapshot, blaze_cas::plain::SnapshotError> {
        let alloc = blaze_mem::Kept(blaze_mem::Tag::Store);
        let inner = lent.snapshot_in(alloc)?;
        Ok(Arc::new_in(StoreSnapshot::new(inner), alloc))
    }

    /// Lazy on-demand snapshot from `lent`: maps 0 extra segments upfront on native OS drivers
    /// (mapping individual segments only on Ribbon sidecar hit; Rule 16, Rule 54).
    pub(crate) fn from_lent_lazy(lent: &CommandLent) -> Result<SharedSnapshot, blaze_cas::plain::SnapshotError> {
        let alloc = blaze_mem::Kept(blaze_mem::Tag::Store);
        let inner = lent.open_lazy_snapshot_in(alloc)?;
        Ok(Arc::new_in(StoreSnapshot::new(inner), alloc))
    }

    pub(crate) fn get_pointed_code(&self, key: CodeKey) -> Result<Option<(CodeKey, &[u8])>, blaze_cas::plain::SnapshotError> {
        self.inner.get_pointed(blaze_keyed::kind::ReservedTag::Code.tag(), &blaze_cas::Key(key.0))
            .map(|found| found.map(|(target, proved)| (CodeKey(target.0), proved.bytes)))
    }

    /// A regular snapshot read. It is not an expansion-text demand and therefore does not enter
    /// the Bodies expansion diagnostic.
    pub(crate) fn get(&self, key: Key) -> Result<Option<&[u8]>, blaze_cas::plain::SnapshotError> {
        self.inner.get(&blaze_cas::Key(key.0))
    }

    /// The lazy expansion loader's record source. Every demand is counted for the Bodies stage's
    /// profile after every worker has joined. The phase owns its distinct-key set.
    pub(crate) fn expansion_get(&self, key: Key) -> Result<Option<&[u8]>, blaze_cas::plain::SnapshotError> {
        self.expansion_demands.fetch_add(1, Ordering::Relaxed);
        self.inner.get(&blaze_cas::Key(key.0))
    }

    pub(crate) fn expansion_demands(&self) -> u64 {
        self.expansion_demands.load(Ordering::Relaxed)
    }

}

/// Task scratch frame for CAS parallel CPU helpers (BLAKE3 subtrees, Bloom bucketing,
/// `TwoValues` probes).
const CAS_PAR_FRAME: usize = 64 << 10;

/// Store-tagged allocator for worker scratch vectors.
const CAS_PAR_ALLOC: blaze_mem::Kept = blaze_mem::Kept(blaze_mem::Tag::Store);
static STORE_BUFFERS: blaze_own::Erased<blaze_mem::Kept> = blaze_own::Erased::new(CAS_PAR_ALLOC);

#[derive(Clone, Copy)]
struct StripeResults;

impl bstd::error::Why for StripeResults {
    fn id(self) -> &'static str {
        "cas-stripe-results: scope drained, callback failures and unstarted work handled from stripe results"
    }
}

/// Scoped CAS executor with disjoint contiguous stripes and caller participation.
///
/// Falls back directly to an inline serial loop with zero scope or worker overhead when
/// `chunks <= 1` or `workers <= 1` (including simulated/single-worker contexts).
pub(crate) struct CxPar<'a> {
    cx: &'a Cx,
    workers: core::num::NonZeroU32,
}

impl<'a> CxPar<'a> {
    /// Creates a [`CxPar`] sized to `cx.workers()`.
    pub(crate) fn new(cx: &'a Cx) -> CxPar<'a> {
        let workers = core::num::NonZeroU32::new(cx.workers()).unwrap_or(core::num::NonZeroU32::MIN);
        CxPar { cx, workers }
    }

    /// Creates a [`CxPar`] capped to `min(workers, cx.workers().max(1))`.
    pub(crate) fn with_workers(cx: &'a Cx, workers: core::num::NonZeroU32) -> CxPar<'a> {
        let capped = workers.get().min(cx.workers().max(1));
        let workers = core::num::NonZeroU32::new(capped).unwrap_or(core::num::NonZeroU32::MIN);
        CxPar { cx, workers }
    }
}

impl blaze_cas::plain::Par for CxPar<'_> {
    #[inline]
    fn workers(&self) -> usize {
        usize::try_from(self.workers.get()).unwrap_or(1)
    }

    fn map_range<R: Send, A: Allocator + Copy>(
        &self,
        count: usize,
        grain: usize,
        alloc: A,
        f: impl Fn(usize, usize) -> R + Sync,
    ) -> blaze_own::Vec<R, A> {
        if count == 0 {
            return blaze_own::Vec::new_in(alloc);
        }
        let step = grain.max(1);
        let chunks = 1 + (count - 1) / step;
        let w = self.workers();
        if chunks <= 1 || w <= 1 {
            let mut out = blaze_own::Vec::with_capacity_in(chunks, alloc);
            let mut lo = 0usize;
            while lo < count {
                let hi = lo.saturating_add(step).min(count);
                out.push(f(lo, hi));
                lo = hi;
            }
            return out;
        }

        let erased = blaze_own::Erased::new(alloc);
        let mut slots = blaze_run::guarded::GuardedVec::with_capacity_in(chunks, erased.handle());
        for _ in 0..chunks {
            slots.push(None);
        }
        self.for_each_mut_chunks(slots.as_mut_slice(), 1, |idx, slot| {
            if let [value] = slot {
                let lo = idx * step;
                *value = Some(f(lo, lo.saturating_add(step).min(count)));
            }
        });
        let mut out = blaze_own::Vec::with_capacity_in(chunks, alloc);
        for (idx, slot) in slots.into_iter().enumerate() {
            out.push(slot.unwrap_or_else(|| {
                let lo = idx * step;
                f(lo, lo.saturating_add(step).min(count))
            }));
        }
        out
    }

    fn for_each_mut_chunks<T: Send>(
        &self,
        items: &mut [T],
        grain: usize,
        f: impl Fn(usize, &mut [T]) + Sync,
    ) {
        if items.is_empty() {
            return;
        }
        let step = grain.max(1);
        let chunks = 1 + (items.len() - 1) / step;
        let workers = self.workers().min(chunks);
        let run = |offset: usize, slice: &mut [T]| {
            for (i, chunk) in slice.chunks_mut(step).enumerate() {
                f(offset + i * step, chunk);
            }
        };
        if workers <= 1 {
            return run(0, items);
        }

        // Par is infallible. Keep the result with the borrowed stripe, not in
        // the task handle: cancellation can lose a join result but must never
        // cause us to replay mutations or publish unfinished work.
        let mut stripes = blaze_run::guarded::GuardedVec::with_capacity_in(workers, STORE_BUFFERS.handle());
        let mut rest = items;
        let mut offset = 0;
        for worker in 0..workers {
            let n = chunks / workers + usize::from(worker < chunks % workers);
            let len = n.saturating_mul(step).min(rest.len());
            let (mine, tail) = rest.split_at_mut(len);
            stripes.push((offset, mine, None::<std::thread::Result<()>>));
            offset += len;
            rest = tail;
        }
        {
            let scope = self.cx.scope();
            scope.narrow_workers(self.workers, bstd::task::Class::Foreground);
            let mut handles = {  blaze_own::cap::Vec::with_capacity(workers - 1) };
            let mut stripes = stripes.as_mut_slice().iter_mut();
            let first = stripes.next();
            let run_ref = &run;
            // The handle drain is LIFO. Spawn from the end to join in stripe order.
            for (at, mine, result) in stripes.rev() {
                let handle = scope.may_overlap("cas: par chunks", CAS_PAR_FRAME, move |_cx: &Cx| -> Result<(), core::convert::Infallible> {
                    *result = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_ref(*at, mine))));
                    Ok(())
                });
                {  handles.push(handle); }
            }
            if let Some((at, mine, result)) = first {
                *result = Some(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(*at, mine))));
            }
            handles.into_iter().rev().for_each(|handle| {
                if let Err(error) = handle.join(self.cx) {
                    bstd::error::ignored(error, StripeResults);
                }
            });
            if let Err(error) = scope.join(self.cx) {
                bstd::error::ignored(error, StripeResults);
            }
        }
        for (offset, mine, result) in stripes {
            match result {
                Some(Ok(())) => {}
                Some(Err(payload)) => std::panic::resume_unwind(payload),
                None => run(offset, mine),
            }
        }
    }
}

/// The bytes of records a [`Store`] copied into this process's heap, and holds now (a gauge):
/// read at each phase's merge by engine_store.rs `Ledger`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct StoreKept {
    /// Puts copied into the heap, ever.
    pub copies: u64,
    pub copy_bytes: u64,
    /// Bytes of those copies alive now (outside a mapping).
    pub held_bytes: u64,
    /// Shared arenas pinned past commit because a lending `get` set `shared_lent`.
    pub kept_arenas: usize,
}

/// blaze's folder in the user's home, made by the first file made in it.
pub(crate) const HOME_FOLDER: &str = blaze_paths::ROOT;

/// The stand-in's folders under blaze's folder in the home: an old home when either is there.
pub(crate) const OLD_HOME: [&str; 2] = ["shared", "own"];
/// The stand-in's forms under a checkout: its packs folder and its `last` pointer file (the
/// last answer and leaf table are now a root of the one store, drive.md).
/// Named from clean.rs's one list of a checkout's entries, so `blaze clean` removes them.
pub(crate) const OLD_CHECKOUT: [&str; 2] = [crate::clean::CheckoutEntry::Packs.path(), crate::clean::CheckoutEntry::At.path()];
/// The roots that say the old forms were looked for: the home's once, each checkout's once
/// (its name ends in the digest of the checkout's path, drive.md).
const OLD_HOME_LOOKED: &str = "blaze.old-home-looked";
const OLD_CHECKOUT_LOOKED: &str = "blaze.old-packs-looked.";

/// Whether compaction runs after the answer (past zero: it does): the first slice folded into
/// the answer's commit, which restores blaze-cas's tier invariant for the namespace it merges
/// however far behind it is (`plain::core::Tiers`, the tiered merge), then one more slice a
/// namespace still behind while blaze-cas `Plain::cleanup_goes_on` holds (its work budget,
/// [`plain_place::after_answer`]).
pub(crate) const AFTER_ANSWER_SLICES: u32 = 1;

/// Why the command's store stopped it, by name (rule 19).
#[derive(Debug)]
pub enum StoreFailure {
    /// The environment names no home: the store is under it, and there is no other.
    NoHome,
    /// The home could not be opened, bstd saying why (and naming it).
    Home(bstd::fs::HomeError),
    /// The plain store refused.
    Place(PlaceError),
    /// Admission failed before the directory could reference this local extent.
    Extent { logical: ContentId, why: ExtentError },
    /// A record could not be copied into a reader's frame.
    Copy(Stopped),
    /// Looking for an old form's folder failed.
    Look { folder: &'static str, error: FsError },
    /// The store root holds more than `most` stores of other forms (D160, store/forms.rs
    /// `OTHER_FORMS_MOST`): refused by the count, never cut.
    OtherForms { most: usize },
    /// A put of other bytes under a key the store holds (rule 21): the store's refusal, and
    /// the two records opened, so the refusal names the record and where they differ.
    TwoValues { key: Key, lent: blaze_cas::plain::LentError, clash: Clash },
    /// A class root of store/roots.rs could not be set (the toolchain's, from the engine's answer).
    Root(roots::RootError),
    /// The committed snapshot refused a read (never read as absent, rule 3): `reading` says what
    /// record, `of` the crate it belongs to, `key` where it is, `why` the snapshot's own error.
    SnapshotRead { reading: &'static str, of: &'static str, key: Key, why: blaze_cas::plain::SnapshotError },
    /// The per-install `<BLAZE_HOME>/env-secret` file could not be loaded or created (issue #1623).
    EnvSecret(env_secret::EnvSecretError),
}

/// A drive record's form, as [`record::open`](blaze_drive::record::open) reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    /// A whole record (at a task key with no reads, or at a value key).
    Whole,
    /// A shape: the read names of the records under one task key.
    Shape,
    /// Bytes that are no drive record (another writer's under a drive key).
    NotARecord,
}

impl Form {
    fn word(self) -> &'static str {
        match self {
            Form::Whole => "whole record",
            Form::Shape => "shape",
            Form::NotARecord => "bytes that are no drive record",
        }
    }
}

/// Two records under one drive key, opened (rule 19): the record's name, each side's form, the
/// first field they differ in, and the first names that differ when the field is a list of
/// reads (a shape's read names, a whole record's reads or parts), or the first differing byte
/// of the payload. `label` is the crate or file the name is of, filled by the command where it
/// knows the crate list.
#[derive(Debug)]
pub struct Clash {
    pub name: Option<Name>,
    pub held: Form,
    pub put: Form,
    /// The first field that differs: `form`, `name`, `source`, `out`, `split`, `reads`,
    /// `cells`, `parts`, `paths`, `findings` or `payload`; `none` when the records are equal
    /// (the store refused on its tag or namespace).
    pub field: &'static str,
    /// The first differing entry of a list field, held then put (`None` past a side's end).
    pub names: Option<(Option<Name>, Option<Name>)>,
    /// The first differing payload byte.
    pub payload_at: Option<usize>,
    /// When the read lists differ: the names only the held record read and only the put one
    /// did, so a read list that is not a function of the key's inputs shows which reads moved.
    pub apart: Option<blaze_own::Box<Apart, Global>>,
    /// The file a whole record's own path entry names.
    pub path: Option<blaze_own::String<Global>>,
    pub label: Option<blaze_own::String<Global>>,
}

/// How many names of each side [`Apart`] keeps.
pub const APART_NAMES: usize = 16;

/// The read names only one side of a [`Clash`] holds: up to [`APART_NAMES`] a side, in name
/// order, and how many more.
#[derive(Debug)]
pub struct Apart {
    held: blaze_own::FixedVec<Name, APART_NAMES>,
    put: blaze_own::FixedVec<Name, APART_NAMES>,
    pub more_held: usize,
    pub more_put: usize,
}

impl Apart {
    /// `held` and `put`, each sorted by name (a record's reads are): one merge.
    fn of(held: impl Iterator<Item = Name>, put: impl Iterator<Item = Name>) -> blaze_own::Box<Apart, Global> {
        let mut apart = Apart { held: blaze_own::FixedVec::new(), put: blaze_own::FixedVec::new(), more_held: 0, more_put: 0 };
        let keep = |list: &mut blaze_own::FixedVec<Name, APART_NAMES>, more: &mut usize, name: Name| {
            if list.try_push(name).is_err() {
                *more += 1;
            }
        };
        let (mut held, mut put) = (held.peekable(), put.peekable());
        loop {
            match (held.peek().copied(), put.peek().copied()) {
                (None, None) => return blaze_own::Box::new_in(apart, Global),
                (Some(h), Some(p)) if h == p => {
                    held.next();
                    put.next();
                }
                (Some(h), Some(p)) if h < p => {
                    held.next();
                    keep(&mut apart.held, &mut apart.more_held, h);
                }
                (Some(h), None) => {
                    held.next();
                    keep(&mut apart.held, &mut apart.more_held, h);
                }
                (_, Some(p)) => {
                    put.next();
                    keep(&mut apart.put, &mut apart.more_put, p);
                }
            }
        }
    }
}

impl fmt::Display for Apart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = |f: &mut fmt::Formatter<'_>, what: &str, names: &[Name], more: usize| -> fmt::Result {
            write!(f, "; read only by the {what} record ({}):", names.len() + more)?;
            if names.is_empty() {
                f.write_str(" none")?;
            }
            for name in names.iter() {
                // A name prints as its kind and its subject's first bytes (key.rs `Display`).
                write!(f, " {name}")?;
            }
            if more > 0 {
                write!(f, " and {more} more")?;
            }
            Ok(())
        };
        side(f, "held", &self.held, self.more_held)?;
        side(f, "put", &self.put, self.more_put)
    }
}

/// The first place two lists differ: their entries there (`None` past a side's end).
fn first_apart<T: PartialEq>(mut a: impl Iterator<Item = T>, mut b: impl Iterator<Item = T>) -> Option<(Option<T>, Option<T>)> {
    loop {
        match (a.next(), b.next()) {
            (None, None) => return None,
            (x, y) if x == y => {}
            (x, y) => return Some((x, y)),
        }
    }
}

impl Clash {
    /// The records `held` (what the key holds; `None` when the store lends nothing there) and
    /// `put` (the refused bytes), opened and compared field by field.
    pub fn of(held: Option<&[u8]>, put: &[u8]) -> Clash {
        use blaze_drive::WireError;
        use blaze_drive::record::{Stored, open};
        fn form(stored: &Result<Stored<'_>, WireError>) -> Form {
            match stored {
                Ok(Stored::Whole(_)) => Form::Whole,
                Ok(Stored::Shape(_)) => Form::Shape,
                Err(_) => Form::NotARecord,
            }
        }
        fn name_of(stored: &Result<Stored<'_>, WireError>) -> Option<Name> {
            match stored {
                Ok(Stored::Whole(view)) => Some(view.name),
                Ok(Stored::Shape(view)) => Some(view.name),
                Err(_) => None,
            }
        }
        let held = held.map(open);
        let new = open(put);
        let mut clash = Clash {
            name: name_of(&new).or_else(|| held.as_ref().and_then(name_of)),
            held: held.as_ref().map_or(Form::NotARecord, form),
            put: form(&new),
            field: "form",
            names: None,
            payload_at: None,
            apart: None,
            path: None,
            label: None,
        };
        if let Ok(Stored::Whole(view)) = &new {
            if let Some(own) = view.paths().find(|path| path.name == view.name) {
                let mut path = blaze_own::String::new_in(Global);
                path.push_str(core::str::from_utf8(own.path).unwrap_or("a path not UTF-8"));
                clash.path = Some(path);
            }
        }
        match (held, new) {
            (Some(Ok(Stored::Whole(a))), Ok(Stored::Whole(b))) => {
                clash.field = if a.name != b.name {
                    "name"
                } else if a.source != b.source {
                    "source"
                } else if a.out != b.out {
                    "out"
                } else if a.split != b.split {
                    "split"
                } else if let Some((x, y)) = first_apart(a.reads(), b.reads()) {
                    clash.names = Some((x.map(|(name, _)| name), y.map(|(name, _)| name)));
                    clash.apart = Some(Apart::of(a.reads().map(|(name, _)| name), b.reads().map(|(name, _)| name)));
                    "reads"
                } else if let Some((x, y)) = first_apart(a.cells(), b.cells()) {
                    clash.names = Some((x.map(|read| read.name), y.map(|read| read.name)));
                    "cells"
                } else if let Some((x, y)) = first_apart(a.parts(), b.parts()) {
                    clash.names = Some((x.map(|part| part.name), y.map(|part| part.name)));
                    "parts"
                } else if let Some((x, y)) = first_apart(a.paths(), b.paths()) {
                    clash.names = Some((x.map(|path| path.name), y.map(|path| path.name)));
                    "paths"
                } else if first_apart(a.findings(), b.findings()).is_some() {
                    "findings"
                } else if let Some(at) = blaze_cas::plain::first_difference(a.payload, b.payload) {
                    clash.payload_at = Some(at);
                    "payload"
                } else {
                    "none"
                };
            }
            (Some(Ok(Stored::Shape(a))), Ok(Stored::Shape(b))) => {
                clash.field = if a.name != b.name {
                    "name"
                } else if let Some(apart) = first_apart(a.names(), b.names()) {
                    clash.names = Some(apart);
                    clash.apart = Some(Apart::of(a.names(), b.names()));
                    "reads"
                } else if let Some((x, y)) = first_apart(a.cells(), b.cells()) {
                    clash.names = Some((x.map(|(name, _)| name), y.map(|(name, _)| name)));
                    "cells"
                } else {
                    "none"
                };
            }
            (None | Some(Err(_)), _) | (Some(Ok(_)), Err(_))
            | (Some(Ok(Stored::Whole(_))), Ok(Stored::Shape(_)))
            | (Some(Ok(Stored::Shape(_))), Ok(Stored::Whole(_))) => {}
        }
        clash
    }
}

impl fmt::Display for Clash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_subject(f)?;
        f.write_str(": ")?;
        self.write_detail(f)
    }
}

impl Clash {
    /// The record's name as the drive prints it, the crate it is of and its own file.
    fn write_subject(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name {
            Some(name) => write!(f, "{name}")?,
            None => f.write_str("a record of no drive name")?,
        }
        if let Some(label) = &self.label {
            write!(f, " ({label})")?;
        }
        if let Some(path) = &self.path {
            write!(f, " ({path})")?;
        }
        Ok(())
    }

    /// Each side's form, the first field they differ in, and where.
    fn write_detail(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "held {}, put {}", self.held.word(), self.put.word())?;
        match self.field {
            "none" => f.write_str(", equal fields")?,
            field => write!(f, ", first differing in {field}")?,
        }
        if let Some((held, put)) = self.names {
            let side = |f: &mut fmt::Formatter<'_>, name: Option<Name>| match name {
                Some(name) => write!(f, "{name}"),
                None => f.write_str("(none)"),
            };
            f.write_str(" (held ")?;
            side(f, held)?;
            f.write_str(", put ")?;
            side(f, put)?;
            f.write_str(")")?;
        }
        if let Some(at) = self.payload_at {
            write!(f, " at payload byte {at}")?;
        }
        if let Some(apart) = &self.apart {
            write!(f, "{apart}")?;
        }
        Ok(())
    }
}

impl fmt::Display for StoreFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreFailure::NoHome => write!(
                f,
                "BLAZE_HOME and HOME are not set: blaze's one store is under $BLAZE_HOME/{0} or $HOME/.blaze/{0} (rule: store.rs)",
                plain_place::STORE_DIR
            ),
            StoreFailure::OtherForms { most } => write!(
                f,
                "the home's .blaze/{} holds more than {most} stores of other forms; blaze lists at most {most} (rule 18): remove them with `blaze clean`",
                plain_place::STORE_ROOT
            ),
            StoreFailure::Home(error) => write!(f, "the home: {error}"),
            StoreFailure::Place(error) => write!(f, "{error}"),
            StoreFailure::Extent { logical, why } => write!(f, "admitting local extent {logical:?}: {why}"),
            StoreFailure::Copy(stopped) => write!(f, "a record read from the store: {stopped}"),
            StoreFailure::Look { folder, error } => write!(f, "looking for the old store folder {folder}: {error}"),
            StoreFailure::Root(error) => write!(f, "{error}"),
            StoreFailure::SnapshotRead { reading, of, key, why } => {
                write!(f, "`{of}`: its {reading} (record {key}) does not read from the store's snapshot: {why}")
            }
            StoreFailure::EnvSecret(error) => write!(f, "{error}"),
            StoreFailure::TwoValues { key, lent, clash } => {
                write!(f, "the store under the home's .blaze/{}: two values under one key {key}: the record of ", plain_place::STORE_DIR)?;
                clash.write_subject(f)?;
                // Whether `blaze clean --store` lets the user go on: only when the held value is
                // a committed one (an earlier command's); two values made by this one command
                // come back after a clean.
                use blaze_keyed::store::Holder;
                let committed = match lent {
                    blaze_cas::plain::LentError::TwoValues { two, .. } => {
                        let held = match two.held {
                            Holder::ThisProcess => "put earlier by this command",
                            Holder::Committed => "committed",
                        };
                        match two.len {
                            Some(len) => write!(f, " made now ({len} bytes)")?,
                            None => f.write_str(" asked now")?,
                        }
                        write!(f, " differs from the one the store holds ({} bytes, {held})", two.held_len)?;
                        match two.differs_at {
                            Some(at) => write!(f, ", first at byte {at}")?,
                            None => f.write_str(", with equal bytes under another kind or namespace")?,
                        }
                        two.held == Holder::Committed
                    }
                    other => {
                        write!(f, " was refused: {other}")?;
                        true
                    }
                };
                f.write_str(" (")?;
                clash.write_detail(f)?;
                f.write_str(") (rule 21: its key misses an input of its value). This is a bug in blaze: please report this line.")?;
                match committed {
                    true => f.write_str(" To go on: `blaze clean --store`, then run the command again."),
                    false => f.write_str(" Both values were made by this command, so `blaze clean --store` does not get past it."),
                }
            }
        }
    }
}

impl From<PlaceError> for CliError {
    fn from(error: PlaceError) -> CliError {
        CliError::Store(StoreFailure::Place(error))
    }
}

pub use blaze_tool_rt::home::HomeRoot;




impl From<blaze_tool_rt::cli_util::EnvReadError> for CliError {
    fn from(error: blaze_tool_rt::cli_util::EnvReadError) -> Self {
        use blaze_tool_rt::cli_util::EnvReadError;
        match error {
            EnvReadError::Name(error) => Self::EnvName(error),
            EnvReadError::NotAllowed(error) => Self::EnvNotAllowed(error),
        }
    }
}

/// blaze's folder in the home, passed in from the command's start (rule 75) and reached
/// through the effect layer as a second tree ([`Fs::home`]), wherever it is.
pub struct Home {
    dir: Dir<ReadWrite>,
    bg_gc: crate::gc::BgGc,
    simulated: bool,
    host_store_root: Option<std::path::PathBuf>,
    session_lease: core::cell::RefCell<Option<crate::gc::SessionLease>>,
}

impl Home {
    /// Opens blaze's `.blaze` home directory: honors `$BLAZE_HOME` directly when set and non-empty
    /// ([`HomeRoot::BlazeHome`]), otherwise falls back to `<HOME>/.blaze` ([`HomeRoot::UserHome`]).
    /// No home is a typed refusal ([`StoreFailure::NoHome`]): the one store lives under it.
    pub fn of(cx: &Cx, fs: &Fs, root: Option<HomeRoot<'_>>) -> Result<Home, CliError> {
        let Some(root) = root else { return Err(CliError::Store(StoreFailure::NoHome)) };
        match root.open_private(cx, fs) {
            Ok(dir) => Ok(Home {
                dir,
                bg_gc: crate::gc::BgGc::None,
                simulated: cx.is_simulated(),
                host_store_root: (!cx.is_simulated()).then(|| {
                    let base = root.format_subpath(blaze_paths::home::names::STORE, cx.frame());
                    std::path::PathBuf::from(base.as_str())
                }),
                session_lease: core::cell::RefCell::new(None),
            }),
            Err(error) => Err(CliError::Store(StoreFailure::Home(error))),
        }
    }

    /// Convenience for [`Home::of`] directly from the command's `Env` capability (`$BLAZE_HOME`
    /// first, falling back to `$HOME/.blaze`).
    pub fn of_env(cx: &Cx, fs: &Fs, env: Option<&bstd::env::Env>) -> Result<Home, CliError> {
        Self::of(cx, fs, HomeRoot::from_env(env)?)
    }

    pub fn dir(&self) -> &Dir<ReadWrite> {
        &self.dir
    }

    /// Loads or creates the per-install 32-byte `0600` secret under `<BLAZE_HOME>/env-secret`
    /// (issue #1623).
    pub fn load_env_secret(&self, cx: &Cx, rng: &mut bstd::rng::Rng, frame: &bstd::mem::Frame) -> Result<env_secret::EnvSecret, CliError> {
        env_secret::load_or_create(cx, &self.dir, rng, frame).map_err(|err| CliError::Store(StoreFailure::EnvSecret(err)))
    }

    pub(crate) fn host_store_root(&self) -> Option<&std::path::Path> {
        self.host_store_root.as_deref()
    }

    /// Acquires a live-process session lease under `<HOME>/.blaze/store/locks/` so concurrent
    /// background GC never unlinks store segments or recently written records while this process
    /// is warming up or reading them.
    pub(crate) fn acquire_session_lease(
        &self,
        cx: &Cx,
        pid: u32,
        nonce: u64,
        opened_ns: u64,
        alloc: StoreAlloc,
    ) -> Result<(), CliError> {
        let lease = crate::gc::acquire_session_lease(
            cx,
            &self.dir,
            self.host_store_root().and_then(|p| p.to_str()),
            pid,
            nonce,
            opened_ns,
            alloc,
        )?;
        let mut slot = self.session_lease.borrow_mut();
        if let Some(mut old) = slot.replace(lease) {
            old.release(cx, &self.dir);
        }
        Ok(())
    }

    /// Releases this process's session lease file cleanly through `bstd::fs` (called right before
    /// spawning detached background GC at command exit).
    pub(crate) fn release_session_lease(&self, cx: &Cx) {
        if let Some(mut lease) = self.session_lease.borrow_mut().take() {
            lease.release(cx, &self.dir);
        }
    }

    fn configure_store(&self, lent: &Lent<bstd::io::LentDriver, StoreAlloc>, settings: &Settings) {
        lent.set_commit_durability(default_local_durability(settings));
        if !self.simulated {
            lent.set_staged_owner_check(&blaze_cas::plain::OsPidCheck);
        }
    }

    /// The command's store, opened lazily on the world's driver lent to [`plain_place::STORE_DIR`]
    /// (one driver a process, drive.md): nothing is mapped until a get probes.
    pub fn open_store(&self, settings: &Settings, facts: Facts, alloc: StoreAlloc) -> Result<Lent<bstd::io::LentDriver, StoreAlloc>, CliError> {
        let driver = self.dir.lend(&Path::new(plain_place::STORE_DIR)?);
        let dir = driver.dir().share();
        let lent = plain_place::open_par_at(
            driver,
            self.host_store_root(),
            plain_place::config(dir, settings, facts, alloc),
            alloc,
            &blaze_cas::plain::Serial,
        )?;
        self.configure_store(&lent, settings);
        Ok(lent)
    }

    /// Parallel twin of [`Home::open_store`]: verifies large earlier-boot segments through [`CxPar`].
    pub fn open_store_par(&self, cx: &Cx, settings: &Settings, facts: Facts, alloc: StoreAlloc) -> Result<Lent<bstd::io::LentDriver, StoreAlloc>, CliError> {
        let driver = self.dir.lend(&Path::new(plain_place::STORE_DIR)?);
        let dir = driver.dir().share();
        let par = CxPar::new(cx);
        let lent = plain_place::open_par_at(
            driver,
            self.host_store_root(),
            plain_place::config(dir, settings, facts, alloc),
            alloc,
            &par,
        )?;
        self.configure_store(&lent, settings);
        Ok(lent)
    }

    /// Opens the store with an explicit [`Liveness`] policy (used by `blaze gc` to sweep
    /// unreachable records with [`Liveness::Reached`]).
    pub(crate) fn open_store_with_liveness(&self, settings: &Settings, facts: Facts, liveness: Liveness, alloc: StoreAlloc) -> Result<Lent<bstd::io::LentDriver, StoreAlloc>, CliError> {
        let driver = self.dir.lend(&Path::new(plain_place::STORE_DIR)?);
        let dir = driver.dir().share();
        let mut cfg = plain_place::config(dir, settings, facts, alloc);
        cfg.liveness = liveness;
        let lent = plain_place::open_par_at(driver, self.host_store_root(), cfg, alloc, &blaze_cas::plain::Serial)?;
        self.configure_store(&lent, settings);
        Ok(lent)
    }
}

/// Default commit durability for a local rebuildable CLI store:
/// - `settings.durable == false` keeps [`blaze_cas::plain::CommitDurability::Unsynced`] (zero
///   foreground barriers/syncs; background GC seals segments asynchronously and post-crash opens
///   verify unsealed segments whole on first read).
/// - `settings.durable == true` defaults to [`blaze_cas::plain::CommitDurability::Barrier`]
///   (`F_BARRIERFSYNC` on macOS, `fdatasync` on Linux: ordered crash-consistent commits with zero
///   `F_FULLFSYNC`, proven across power cuts in `blaze-cas` DST
///   `barrier_ordered_commits_cut_full_syncs_and_survive_power_cuts_at_every_step`). Callers
///   requiring `F_FULLFSYNC` can explicitly opt in via `lent.set_commit_durability(Full)`.
const fn default_local_durability(settings: &Settings) -> blaze_cas::plain::CommitDurability {
    if settings.durable {
        blaze_cas::plain::CommitDurability::Barrier
    } else {
        blaze_cas::plain::CommitDurability::Unsynced
    }
}

/// The old forms' folders, each reported by name once (one line a folder), never read, migrated
/// or deleted. Looked for once in the home's life and once in each checkout's: the look is
/// recorded as a root, committed with this command's records after the answer.
pub fn old_home<D: Driver>(cx: &Cx, home: &Home, root: &Dir<ReadWrite>, checkout: &str, lent: &Lent<D, StoreAlloc>, err: &Out) -> Result<u32, CliError> {
    let mut checkout_root = std::string::String::with_capacity(OLD_CHECKOUT_LOOKED.len() + 16);
    checkout_root.push_str(OLD_CHECKOUT_LOOKED);
    let look = ContentId::of("blaze-cli old packs look", checkout.as_bytes());
    let mut digits = [0u8; 16];
    let digits = blaze_hex::encode_into(&look.0[..8], &mut digits)
        .map_err(|_| CliError::Text { what: "old checkout root id exceeds its hex buffer" })?;
    checkout_root.push_str(digits);
    let mut found = 0u32;
    let mut items: std::vec::Vec<std::string::String, Global> = std::vec::Vec::new_in(Global);
    if !lent.has_root(OLD_HOME_LOOKED) {
        for folder in OLD_HOME {
            if home.dir.stat(cx, &Path::new(folder)?).map_err(|error| CliError::Store(StoreFailure::Look { folder, error }))?.is_some() {
                items.push(std::format!("~/.blaze/{folder}"));
                found += 1;
            }
        }
        lent.root(OLD_HOME_LOOKED, &[]).map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
    }
    if !lent.has_root(&checkout_root) {
        for old in OLD_CHECKOUT {
            if root.stat(cx, &Path::new(old)?).map_err(|error| CliError::Store(StoreFailure::Look { folder: old, error }))?.is_some() {
                items.push(std::string::String::from(old));
                found += 1;
            }
        }
        lent.root(&checkout_root, &[]).map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
    }
    if !items.is_empty() {
        let noun = if items.len() == 1 { "folder" } else { "folders" };
        let frame = cx.frame();
        let headline = blaze_own::text::format(frame, core::format_args!("{} old store {noun} unused by this blaze", items.len()));
        let rows: std::vec::Vec<(&str, &str), Global> = items.iter().map(|p| (p.as_str(), "unused")).collect();
        let rendered = blaze_report::ui::Theme::PLAIN.notice_group(
            "note",
            blaze_report::palette::Token::Warning,
            &headline,
            &rows,
            Some("delete when no older blaze needs them; records are rebuilt in the active store"),
        );
        for line in rendered.lines() {
            err.line(cx, format_args!("{line}"))?;
        }
    }
    Ok(found)
}

/// Where records go (drive.md): the one seam where the choice is made (rule 78). The
/// command's is [`ToolchainCrates`].
pub trait Sharing {
    /// The crates whose records hold nothing of a project, by their `CrateScope` subjects.
    fn add_public(&mut self, subjects: &[ContentId]);
    /// Whether the record about to be put, the concatenation of `parts` (one slice, or a whole
    /// record's head and payload), holds only public names: it goes to the public namespace
    /// when this machine is a trusted builder, else to `LOCAL`.
    fn all_names_public(&self, parts: &[&[u8]]) -> bool;
}

/// A drive record's names are all public when its name and every name it reads are on a
/// POSITIVE LIST BY SUBJECT (main's ruling, D115): `add_public` takes `CrateScope` subjects and
/// `Script` subjects; the cli adds a script's subject only when its crate is public (the
/// toolchain's, a checksummed registry archive's: bottom.md section 10, namespaces) AND it is placed on
/// the wasm path, so a native script, and every record reading it, stays LOCAL (forgetting one
/// makes it local: the safe direction). Sharing never reads how a script ran. A `Fetch` record
/// stands for the home's sources folder (fetch.rs `SOURCES`): this machine's, never public
/// (D78). Anything not a drive record (a certificate, a root, a page) is not public.
pub struct ToolchainCrates {
    /// Sorted, without repeats.
    subjects: std::vec::Vec<ContentId, Global>,
}

impl ToolchainCrates {
    pub fn new() -> ToolchainCrates {
        ToolchainCrates { subjects: std::vec::Vec::new_in(Global) }
    }
}

impl Sharing for ToolchainCrates {
    fn add_public(&mut self, subjects: &[ContentId]) {
        self.subjects.extend_from_slice(subjects);
        self.subjects.sort_unstable();
        self.subjects.dedup();
    }

    fn all_names_public(&self, parts: &[&[u8]]) -> bool {
        let public = |name: Name| matches!(name.kind, Kind::CrateScope | Kind::Script | Kind::ImplBucket | Kind::Signature) && self.subjects.binary_search(&name.subject).is_ok();
        // One record whole, or a whole record's head and payload (engine_store.rs `put_all`);
        // anything else is not a drive record.
        let opened = match parts {
            [bytes] => blaze_drive::record::open(bytes),
            [head, payload] => blaze_drive::record::open_parts(head, payload),
            [] | [_, _, _, ..] => return false,
        };
        match opened {
            // A cell read names its record as a whole read does, so both must be public.
            Ok(Stored::Whole(view)) => public(view.name) && view.reads().all(|(name, _)| public(name)) && view.cells().all(|read| public(read.name)),
            Ok(Stored::Shape(view)) => public(view.name) && view.names().all(public) && view.cells().all(|(name, _)| public(name)),
            // Not a drive record (a certificate, a root, a page): this machine's.
            Err(_) => false,
        }
    }
}

/// The command's store: the plain store's handle, where records go, and a named origin.
pub struct CommandStore<'m, 'r, D: Driver, S: Sharing = ToolchainCrates> {
    place: PlainPlace<'m, D>,
    sharing: S,
    /// The toolchain's crates by their `CrateScope` subjects, sorted ([`Store::toolchain_crates`]):
    /// their records go under the toolchain's root ([`CommandStore::keep_toolchain`]).
    toolchain: Scratch<ContentId>,
    /// The records of the toolchain alone this command read or put ([`Store::keep_with_toolchain`]),
    /// in the store's allocator: named by the toolchain's root at the answer's save.
    toolchain_records: Scratch<Key>,
    mapped_all: bool,
    /// The open's time, for the profile and `--stats`.
    open_ns: u64,
    _command: core::marker::PhantomData<&'r ()>,
}

impl<'m, 'r, D: Driver> CommandStore<'m, 'r, D, ToolchainCrates> {
    /// The handle over `lent`, opened in `open_ns`. Past
    /// the bound blaze-cas's tiered merge keeps after a cleanup (`Lent::named_most`: 49 a
    /// namespace) segments named, one line says compaction is behind (a crashed command's
    /// commits, or a trusted writer's namespaces waiting for their slices).
    #[expect(clippy::too_many_arguments, reason = "the store's edge: each argument one handle or fact of it")]
    pub fn new(cx: &Cx, lent: &'m Lent<D, StoreAlloc>, public_writer: bool, open_ns: u64, clock: Clock, err: &'r Out, alloc: Alloc<'r>) -> Result<CommandStore<'m, 'r, D>, CliError> {
        let (_, named) = lent.mapped_of_named();
        let most = lent.named_most();
        if named > most {
            err.line(cx, format_args!("blaze: the store under the home's .blaze/{} names {named} segments, past {most}: its compaction is behind", plain_place::STORE_DIR))?;
        }
        // A trusted builder's blaze writes the public class `PUBLIC` whoever calls ([`TRUSTED_BUILDER`]).
        let store_alloc = *lent.alloc();
        Ok(CommandStore {
            place: PlainPlace::new(lent, public_writer || TRUSTED_BUILDER),
            sharing: ToolchainCrates::new(),
            toolchain: { let alloc = store_alloc; Scratch::new(alloc) },
            toolchain_records: { let alloc = store_alloc; Scratch::new(alloc) },
            mapped_all: false,
            open_ns,
            _command: core::marker::PhantomData,
        })
    }
}

/// The command's store: the plain store on the world's lent driver.
pub type CommandLent = Lent<bstd::io::LentDriver, StoreAlloc>;

/// The one store as the command's function holds it, from before the request to after the
/// answer is printed.
pub struct Opened {
    pub home: Home,
    pub lent: CommandLent,
    /// Per-install 32-byte `0600` secret loaded once from `<BLAZE_HOME>/env-secret` (issue #1623).
    pub env_secret: env_secret::EnvSecret,
    /// The open's nanoseconds (the profile's `store open` line).
    pub open_ns: u64,
}

/// The one store a user, opened as a command opens it (drive.md, "The store under the
/// command"): the home from `HOME` (none: the typed refusal), the boot fact (none: one line,
/// and every segment of an earlier command is checked once), the nonce from the granted `Rng`;
/// the open maps nothing; the store lives in `heap`, the process's heap `main` was handed. Then
/// the old forms are reported once ([`old_home`]).
#[expect(clippy::too_many_arguments, reason = "the store's edge: each argument one handle or fact of it")]
pub fn open_for_command(
    cx: &Cx,
    fs: &bstd::fs::Fs,
    host: &bstd::host::Host,
    rng: &mut bstd::rng::Rng,
    home_root: Option<HomeRoot<'_>>,
    max_store_bytes: Option<u64>,
    checkout_root: &Dir<ReadWrite>,
    checkout: &str,
    clock: &Clock,
    err: &Out,
    heap: &'static blaze_own::Heap,
) -> Result<Opened, CliError> {
    let mut home = Home::of(cx, fs, home_root)?;
    let env_secret = home.load_env_secret(cx, rng, cx.frame())?;
    home.bg_gc = crate::gc::BgGc::detached(cx, host, home_root, max_store_bytes, heap.alloc());
    let boot = boot_or_said(cx, host, err)?;
    let nonce = nonce(rng);
    let ns = |clock: &Clock| u64::try_from(clock.now().since_start().as_nanos()).unwrap_or(u64::MAX);
    let began = ns(clock);
    // A trusted builder's store may name the public namespace ([`TRUSTED_BUILDER`]); a
    // developer's only its own. Budget defaults to 32 GiB unless overridden via env.
    let settings = Settings { max_store_bytes, trusted_writer: TRUSTED_BUILDER, ..Settings::default() };
    // Publish a live-process session lease BEFORE opening the store so any concurrent background
    // GC sees our open timestamp and never unlinks segments or freshly written records mid-run.
    let session_pinned = if !cx.is_simulated() && host.pid() > 0 {
        home.acquire_session_lease(cx, host.pid(), nonce, clock.wall().as_ns(), heap.alloc())?;
        true
    } else {
        false
    };
    let lent = home.open_store_par(cx, &settings, Facts { boot, nonce }, heap.alloc())?;
    if !cx.is_simulated() {
        lent.set_pid(host.pid());
    }
    if session_pinned {
        lent.set_session_pinned(true);
    }
    let open_ns = ns(clock).saturating_sub(began);
    old_home(cx, &home, checkout_root, checkout, &lent, err)?;
    // Stores of other forms beside this blaze's (D160): said once, never read.
    plain_place::forms::note_once(cx, &home.dir, &lent, err)?;
    Ok(Opened { home, lent, env_secret, open_ns })
}

/// The store's boot fact ([`Facts::boot`]) of the machine's boot: its first 8 bytes. A power
/// cut is a new boot, so a segment written before it is checked once after it (a torn,
/// unsynced segment is then lost by name, never trusted): a test that opens a store after a
/// simulated crash takes its boot from here too, never a constant.
pub(crate) fn boot_fact(boot: &blaze_core::Boot) -> u64 {
    let mut first = [0u8; 8];
    first.copy_from_slice(&boot.0[..8]);
    u64::from_le_bytes(first)
}

/// The machine's boot fact for a store open ([`Facts::boot`]), the one reader of it (rule 30):
/// `None` when the host gives none, said on `said` with its cause (each segment an earlier
/// command wrote is then checked once), never dropped unsaid.
pub(crate) fn boot_or_said(cx: &Cx, host: &bstd::host::Host, said: &Out) -> Result<Option<u64>, CliError> {
    match host.boot() {
        Ok(boot) => Ok(Some(boot_fact(&boot))),
        Err(why) => {
            said.line(cx, format_args!("blaze: no boot fact ({why}): each segment an earlier command wrote is checked once"))?;
            Ok(None)
        }
    }
}

/// How [`after_answer_printed_with`] disposes of the closed store once commits and lease release
/// are complete.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StoreTeardown {
    /// Normal `Drop`: unmap read-only segments and free store tables. Always used in tests,
    /// simulated worlds, multi-check commands (`--fix`), and whenever background GC is spawned.
    Drop,
    /// On a one-shot native CLI process about to exit (after all commits/unlocks and when no
    /// background GC is pending), skip tearing down read-only segment mappings and store tables
    /// via `core::mem::forget` so the kernel reclaims them in one shot at process exit.
    ForgetForExit,
}

/// Only the final certificate renewals can be proven to require no publication.
/// Keep the names until remote completion, checkpoints and all puts have finished.
pub(crate) enum CertificateRenewals<'f> {
    Check {
        names: blaze_own::Vec<blaze_own::String<&'f bstd::mem::Frame>, &'f bstd::mem::Frame>,
        toolchain: blaze_toolchain::ToolchainId,
    },
    PinnedJit { cert: ContentId, frame: &'f bstd::mem::Frame },
}

pub(crate) struct StoreExit<'f> {
    pub stats: bool,
    pub teardown: StoreTeardown,
    pub renewals: Option<CertificateRenewals<'f>>,
}

/// Closing queues any owed lease release before testing for work. A store handed
/// to Standing keeps its lease until a real commit, then needs it rearmed.
pub(crate) enum AnswerDisposition {
    Close { inline_gc: bool },
    Reuse,
}

pub(crate) fn commit_answer(
    cx: &Cx,
    lent: &CommandLent,
    renewals: Option<CertificateRenewals<'_>>,
    disposition: AnswerDisposition,
) -> Result<plain_place::AfterAnswer, CliError> {
    use blaze_cas::plain::Renewed;

    if matches!(disposition, AnswerDisposition::Close { .. }) {
        lent.release_lease();
    }
    // CAS owns every dirty bit, including zero-byte writes, staged segments,
    // root edits, access counts, leases, stamps, loss marks and folded slices.
    // Sample it BEFORE renew_root records EnsureFresh dependencies. Those must
    // accompany any flip (concurrent eviction), but Fresh itself edits no TTL.
    // No other mutation may intervene between this test and the commit.
    let mut publish = lent.needs_commit();
    match renewals {
        Some(CertificateRenewals::Check { names, toolchain }) => {
            let toolchain = roots::RootName::toolchain(toolchain);
            let answer = names.iter().map(|name| (name.as_str(), blaze_cas::plain::ROOT_LIFE_NS));
            for (name, life) in answer.chain(core::iter::once((toolchain.as_str(), roots::TOOLCHAIN_LIFE_NS))) {
                match lent.renew_root(name, life) {
                    Renewed::Extended(_) => publish = true,
                    // Fresh carries an EnsureFresh dependency on any later
                    // flip. Missing includes expired and explicitly unset roots.
                    Renewed::Fresh(_) | Renewed::Missing => {}
                }
            }
        }
        Some(CertificateRenewals::PinnedJit { cert, frame }) => {
            publish |= crate::engine_check::renew_jit_cert_roots(lent, cert, frame).extended;
        }
        None => {}
    }
    if !publish {
        let named = lent.named();
        let cleanup = roots::CleanupLine {
            roots: named.roots,
            keys: named.keys,
            indexed: named.indexed,
            swept_bytes: 0,
            slices: 0,
            carried: lent.carried(),
            leases: u32::try_from(lent.leases_len()).unwrap_or(u32::MAX),
            put: roots::PutLine { before_answer: lent.put_tally(), after_answer: blaze_cas::plain::PutTally::default() },
        };
        return Ok(plain_place::AfterAnswer { cleanup, ..plain_place::AfterAnswer::default() });
    }

    let slices = if matches!(disposition, AnswerDisposition::Close { inline_gc: true }) && lent.needs_housekeeping(lent.wall_ns()) {
        AFTER_ANSWER_SLICES
    } else {
        0
    };
    let after = plain_place::after_answer(cx, lent, slices)?;
    if matches!(disposition, AnswerDisposition::Reuse) {
        lent.rearm_lease();
    }
    Ok(after)
}

/// After the answer is printed, once every handle over `lent` is gone: the ONE commit of this
/// command's records and roots ([`plain_place::after_answer`]), and with `stats` its line on
/// `err`: the commit's time, and the time from the answer's last byte to the store's last
/// effect (the process exits right after). Answers the cleanup line, whole (its slice and what
/// the commit carried too): a caller that writes its profile after the commit (the engine's
/// `check`, engine_check.rs) puts it there; one that wrote its profile before put
/// [`roots::CleanupLine::before_commit`] there instead. After the commit, the sweep of stores of
/// other forms under `home` (D160, clean.rs `sweep_other_forms`): one unused past forms.rs
/// `EXPIRY_DAYS` is removed and said; this blaze's own folder never is.
pub fn after_answer_printed(cx: &Cx, lent: CommandLent, home: &Home, stats: bool, clock: &Clock, err: &Out) -> Result<roots::CleanupLine, CliError> {
    after_answer_printed_with(cx, lent, home, StoreExit { stats, teardown: StoreTeardown::Drop, renewals: None }, clock, err)
}

/// [`after_answer_printed`] with an explicit [`StoreTeardown`] policy.
pub(crate) fn after_answer_printed_with(
    cx: &Cx,
    lent: CommandLent,
    home: &Home,
    StoreExit { stats, teardown, renewals }: StoreExit<'_>,
    clock: &Clock,
    err: &Out,
) -> Result<roots::CleanupLine, CliError> {
    let ns = |clock: &Clock| u64::try_from(clock.now().since_start().as_nanos()).unwrap_or(u64::MAX);
    let answered = ns(clock);
    let bg_detached = home.bg_gc.is_detached();
    let forget_for_exit = !cfg!(test) && !cx.is_simulated() && teardown == StoreTeardown::ForgetForExit;
    let after = commit_answer(cx, &lent, renewals, AnswerDisposition::Close { inline_gc: !bg_detached })?;
    let commit_ns = ns(clock).saturating_sub(answered);
    // Keep scheduled maintenance independent of publication. An earlier command
    // may have left urgent work, even when this command made no changes.
    let spawn_bg = if bg_detached {
        let now_ns = lent.wall_ns();
        let driven = lent.into_store();
        let due = driven.needs_bg_gc(now_ns);
        if !due && forget_for_exit {
            core::mem::forget(driven);
        } else {
            drop(driven);
        }
        due
    } else {
        if forget_for_exit {
            core::mem::forget(lent);
        } else {
            drop(lent);
        }
        false
    };
    // Release our own process's session lease now that `lent` has committed and closed, before
    // spawning detached background GC (other live `blaze` processes keep their own leases active).
    home.release_session_lease(cx);
    if spawn_bg {
        let cx = cx.span("store after answer: spawn detached background gc");
        let _ = home.bg_gc.spawn(&cx, home.dir(), err);
    } else if !bg_detached {
        let cx = cx.span("store after answer: sweep of other forms' stores (a listing of the store root)");
        #[cfg(target_os = "macos")]
        let _sweep_qos = match plain_place::AFTER_ANSWER_QOS {
            plain_place::AfterAnswerQos::Scoped => {
                Some(blaze_core::threads::qos::Lowered::at_most(blaze_core::threads::qos::AFTER_ANSWER).map_err(PlaceError::Qos)?)
            }
            plain_place::AfterAnswerQos::AsCalled => None,
        };
        crate::clean::sweep_other_forms(&cx, &home.dir, clock.wall().as_ns(), err, crate::clean::SweepPlant::None)?;
    }
    if stats {
        err.line(
            cx,
            format_args!(
                "blaze: store after the answer: commit {} segments, sealed {}, slices {}, {:.3} ms; answer's last byte to exit {:.3} ms",
                after.segments_written,
                after.sealed,
                after.compaction_slices,
                crate::metric(commit_ns) / 1e6,
                crate::metric(ns(clock).saturating_sub(answered)) / 1e6,
            ),
        )?;
        // The cleanup the commit named (store/roots.rs `CleanupLine`), whole.
        err.line(cx, format_args!("{}", after.cleanup))?;
    }
    Ok(after.cleanup)
}

/// A planted bug of the nonce's test (`store/nonce_tests.rs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NoncePlant {
    None,
    /// Every open takes one constant: two processes would name a segment alike.
    Constant,
}

/// The store's nonce ([`Facts::nonce`]): the next draw of the granted generator (bstd `Rng`,
/// seeded once from the system's secure source on a real driver, from the world's generator in
/// the simulation; main's ruling 21:3x: no second randomness grant). Taken where the store is
/// opened, from a generator handed in (rule 75).
pub fn nonce(rng: &mut bstd::rng::Rng) -> u64 {
    draw_nonce(rng, NoncePlant::None)
}

pub(crate) fn draw_nonce(rng: &mut bstd::rng::Rng, plant: NoncePlant) -> u64 {
    match plant {
        NoncePlant::None => rng.next_u64(),
        NoncePlant::Constant => 0x6e6f_6e63_6521,
    }
}

impl<'m, 'r, D: Driver, S: Sharing> CommandStore<'m, 'r, D, S> {
    /// Publish this request's head independently of any older equal record, so a phase flip
    /// can adopt a concurrent GC manifest while Bodies still reads the head by its overlay key.
    pub(crate) fn put_head_parts(&mut self, cx: &Cx, key: Key, parts: &[&[u8]]) -> Result<(), CliError> {
        self.stage_drive_parts(cx, key, parts, true)
    }

    fn stage_drive_parts(&mut self, cx: &Cx, key: Key, parts: &[&[u8]], refresh: bool) -> Result<(), CliError> {
        let public = self.place.is_public_writer() && self.sharing.all_names_public(parts);
        let par = CxPar::new(cx);
        match self.place.stage_drive_parts(key, public, parts, &par, refresh) {
            Ok(()) => Ok(()),
            Err(PlaceError::Lent(lent @ blaze_cas::plain::LentError::TwoValues { .. })) => {
                let held = self.place.get(key)?;
                // A refusal alone joins the parts, to name the first differing byte.
                let alloc = *self.place.lent().alloc();
                let mut bytes = { Scratch::new(alloc) };
                for part in parts {
                    bytes.extend_from_slice(part);
                }
                let clash = Clash::of(held.map(|held| held.bytes), bytes.as_slice());
                Err(CliError::Store(StoreFailure::TwoValues { key, lent, clash }))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// The keys the root `name` names, in place (32 bytes each, in order): `None` when there
    /// is no root of that name (engine_answer.rs reads the engine's stored answer by it).
    pub fn named(&self, name: &str) -> Result<Option<&'m [u8]>, CliError> {
        Ok(self.place.root(name)?.map(|held| held.bytes))
    }

    /// A phase boundary (`PlainPlace::checkpoint`): due puts are written to command-private
    /// mapped segments, freeing arena chunks no get lent from. `COMMIT_BYTES` (32 MiB) and
    /// `CHECKPOINT_AGE_NS` bound staging under `InArena`; `AfterCommit` stages every boundary.
    /// The staged segments and remaining payloads are published by the commit after the answer.
    pub fn commit_puts(&mut self) -> Result<(), CliError> {
        self.place.checkpoint()?;
        Ok(())
    }

    /// Parallel phase checkpoint with the same command-private staging as [`Self::commit_puts`].
    pub fn commit_puts_par(&mut self, cx: &Cx) -> Result<(), CliError> {
        let par = CxPar::new(cx);
        self.place.checkpoint_par(&par)?;
        Ok(())
    }

    /// Stages due puts at a stage boundary in command-private mapped segments, using the
    /// 32 MiB stage watermark or checkpoint age; publication follows the answer.
    pub fn flush_puts(&mut self) -> Result<(), CliError> {
        self.place.flush_puts()?;
        Ok(())
    }

    /// Parallel stage-boundary staging with the same policy as [`Self::flush_puts`].
    pub fn flush_puts_par(&mut self, cx: &Cx) -> Result<(), CliError> {
        let par = CxPar::new(cx);
        self.place.flush_puts_par(&par)?;
        Ok(())
    }

    /// Number of arenas pinned past commit on this command's `Lent`.
    #[cfg(test)]
    pub fn kept_arenas(&self) -> usize {
        self.place.kept_arenas()
    }

    /// Whether `Store::map_all` was invoked on this command store.
    #[cfg(test)]
    pub(crate) fn did_map_all(&self) -> bool {
        self.mapped_all
    }

    /// A `Send + Sync` read-only snapshot of this command's local records (blaze-cas
    /// plain/snapshot.rs), its list of segments in `alloc`: the engine's phase loop takes one
    /// after [`CommandStore::commit_puts_par`], hands `&Snapshot` to the stage's pool workers (who
    /// read records by key with it, in place, with no lock), and drops it at the stage's end.
    /// Includes command-private staged segments, which remain unpublished until after the
    /// answer. A snapshot never fetches records from an origin.
    pub fn snapshot_in<B: Allocator>(&self, alloc: B) -> Result<Snapshot<B>, CliError> {
        Ok(self.place.snapshot_in(alloc)?)
    }

    /// Lazy on-demand `Send + Sync` snapshot for CLI/JIT startup paths (`open_pinned_standing`,
    /// `check_for_start`): maps 0 extra segments upfront on native OS drivers.
    pub fn lazy_snapshot_in<B: Allocator>(&self, alloc: B) -> Result<Snapshot<B>, CliError> {
        Ok(self.place.lazy_snapshot_in(alloc)?)
    }

    /// Keeps `keys` under the root `name` from the commit after the answer on: the engine's
    /// stored answer, its sealed pointer first, then the answer's root and pages
    /// (engine_answer.rs; the order simulated in blaze-engine pages_sim.rs).
    pub fn pin(&mut self, name: &str, keys: &[Key]) -> Result<(), CliError> {
        self.place.pin(name, keys)?;
        Ok(())
    }

    /// The toolchain's records this command's answer names, `records` (std's names records and
    /// the like: their `CrateScope` subjects were told public by the names step,
    /// [`Store::public_crates`]) and those filed beside them, kept under the toolchain's root
    /// for every checkout on `toolchain` (store/roots.rs `keep_toolchain`), renewed by every
    /// command that answers with them.
    pub fn keep_toolchain(&mut self, toolchain: blaze_toolchain::ToolchainId, records: &[Key]) -> Result<(), CliError> {
        let alloc = *self.place.lent().alloc();
        let mut made = { Scratch::with_capacity(records.len() + self.toolchain_records.len(), alloc) };
        made.extend(records.iter().map(|key| blaze_cas::Key(key.0)));
        // The records of the toolchain alone this command read or put (`keep_with_toolchain`):
        // sorted and once each, so an equal set is an equal index (rule 25).
        let mut alone = { Scratch::with_capacity(self.toolchain_records.len(), alloc) };
        alone.extend(self.toolchain_records.as_slice().iter().map(|key| blaze_cas::Key(key.0)));
        alone.as_mut_slice().sort_unstable();
        alone.dedup();
        made.extend_from_slice(alone.as_slice());
        let mut beside = { Scratch::new(alloc) };
        for record in records {
            if let Some(index) = self.place.beside(*record)? {
                beside.push(index);
            }
        }
        roots::keep_toolchain(self.place.lent(), toolchain, made.as_slice(), beside.as_slice()).map_err(|why| CliError::Store(StoreFailure::Root(why)))?;
        Ok(())
    }

    /// A certified answer's roots renewed: each of `answer` (the answer's root and its
    /// `.pages`, the dependency heads') for blaze-cas `ROOT_LIFE_NS`, and the toolchain's
    /// root for its own life, naming what they named (plain_place.rs `renew`): the request
    /// read through them and wrote nothing, and a root a command reaches is renewed.
    pub fn renew(&mut self, answer: &[&str], toolchain: blaze_toolchain::ToolchainId) -> Result<(), CliError> {
        for name in answer {
            self.place.renew(name, blaze_cas::plain::ROOT_LIFE_NS)?;
        }
        self.place.renew(roots::RootName::toolchain(toolchain).as_str(), roots::TOOLCHAIN_LIFE_NS)?;
        Ok(())
    }

    /// Renews a single named root for `ROOT_LIFE_NS`, returning `true` if the root was live.
    pub fn renew_one(&mut self, name: &str) -> Result<bool, CliError> {
        Ok(self.place.renew(name, blaze_cas::plain::ROOT_LIFE_NS)?)
    }

    /// Extents have their own payload flip. Drain previously staged segments
    /// under the command lease first, leaving all root edits pending.
    pub(crate) fn admit_extent(&mut self, cx: &Cx, spec: ExtentSpec, bytes: &[u8]) -> Result<Key, CliError> {
        let lent = self.place.lent();
        if lent.staged_segments_len() != 0 {
            lent.flush_payloads_par(&CxPar::new(cx)).map_err(PlaceError::Lent)?;
        }
        let admitted = lent.admit_extent(blaze_cas::plain::Namespace::LOCAL, spec, bytes)
            .map_err(|why| CliError::Store(StoreFailure::Extent { logical: spec.logical, why }))?;
        Ok(Key(admitted.key().0))
    }

    /// Puts a record that is always `LOCAL` (answer pages, producer header shards, printed lines,
    /// sealed pointers, bases), skipping [`Sharing::all_names_public`] drive-record parsing.
    pub fn put_local(&mut self, cx: &Cx, key: Key, bytes: &[u8]) -> Result<(), CliError> {
        let par = CxPar::new(cx);
        match self.place.put_parts_par(key, false, &[bytes], &par) {
            Ok(()) => Ok(()),
            Err(PlaceError::Lent(lent @ blaze_cas::plain::LentError::TwoValues { .. })) => {
                let held = self.place.get(key)?;
                let clash = Clash::of(held.map(|held| held.bytes), bytes);
                Err(CliError::Store(StoreFailure::TwoValues { key, lent, clash }))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Whether `name` is a toolchain crate's record ([`Store::toolchain_crates`]): a
    /// `CrateScope`, `ImplBucket`, or closed `Signature` name of one of its subjects.
    pub fn is_toolchain(&self, name: Name) -> bool {
        matches!(name.kind, Kind::CrateScope | Kind::ImplBucket | Kind::Signature) && self.toolchain.as_slice().binary_search(&name.subject).is_ok()
    }
}

impl<'m, D: Driver, S: Sharing> Store<'m> for CommandStore<'m, '_, D, S> {
    fn commit_for_body_reads(&mut self) -> Result<SharedSnapshot, CliError> {
        self.commit_puts()?;
        self.snapshot()?.ok_or_else(|| CliError::Text { what: "the committed body round has no store snapshot" })
    }

    fn snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        let alloc = blaze_mem::Kept(blaze_mem::Tag::Store);
        let inner = self.place.snapshot_in(alloc)?;
        Ok(Some(Arc::new_in(StoreSnapshot::new(inner), alloc)))
    }

    fn lazy_snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        let alloc = blaze_mem::Kept(blaze_mem::Tag::Store);
        let inner = self.place.lazy_snapshot_in(alloc)?;
        Ok(Some(Arc::new_in(StoreSnapshot::new(inner), alloc)))
    }

    fn public_crates(&mut self, subjects: &[ContentId]) {
        self.sharing.add_public(subjects);
    }

    fn toolchain_crates(&mut self, subjects: &[ContentId]) {
        self.toolchain.extend_from_slice(subjects);
        self.toolchain.as_mut_slice().sort_unstable();
        self.toolchain.dedup();
    }

    fn keep_with_toolchain(&mut self, key: Key) -> Result<(), CliError> {
        // keep_toolchain sorts and deduplicates the batch once at publication.
        let had = self.toolchain_records.len();
        ({ self.toolchain_records.try_reserve(1) }).map_err(|_| CliError::EngineCheck(crate::engine_check::EngineCheckError::Grow { what: "the store's records of the toolchain alone", had }))?;
        self.toolchain_records.push(key);
        Ok(())
    }

    fn kept(&self) -> StoreKept {
        let lent = self.place.counts().lent;
        // A commit frees each arena chunk no get lent from (blaze-cas plain/lent.rs).
        StoreKept {
            copies: lent.copied,
            copy_bytes: lent.arena_bytes,
            held_bytes: lent.held_bytes,
            kept_arenas: self.place.kept_arenas(),
        }
    }

    fn get(&mut self, _cx: &Cx, key: Key) -> Result<Option<Held<'m>>, CliError> {
        Ok(self.place.get(key)?)
    }

    fn get_committed(&mut self, _cx: &Cx, key: Key) -> Result<Committed<'m>, CliError> {
        Ok(self.place.get_committed(key)?)
    }

    fn contains(&mut self, _cx: &Cx, key: Key) -> Result<bool, CliError> {
        Ok(self.place.contains(key)?)
    }

    fn commits(&self) -> u32 {
        self.place.commits()
    }

    fn get_into(&mut self, _cx: &Cx, key: Key, into: &mut Bytes) -> Result<bool, CliError> {
        let Some(copied) = self.place.with_bytes(key, |bytes| into.try_extend(bytes))? else {
            return Ok(false);
        };
        copied.map_err(|stopped| CliError::Store(StoreFailure::Copy(stopped)))?;
        Ok(true)
    }

    fn put(&mut self, cx: &Cx, key: Key, bytes: &[u8]) -> Result<(), CliError> {
        self.put_parts(cx, key, &[bytes])
    }

    fn put_local_batch_with_crc(
        &mut self,
        cx: &Cx,
        items: &[(Key, blaze_keyed::kind::Tag, &[u8], u32)],
    ) -> Result<(), CliError> {
        if items.is_empty() {
            return Ok(());
        }
        if self.place.is_public_writer() {
            for &(key, _tag, bytes, _crc) in items {
                self.put(cx, key, bytes)?;
            }
            return Ok(());
        }
        let par = CxPar::new(cx);
        let alloc = *self.place.lent().alloc();
        let mut batch = { Scratch::with_capacity(items.len(), alloc) };
        for &(key, tag, bytes, crc) in items {
            batch.push((blaze_cas::Key(key.0), tag, bytes, crc));
        }
        match PlainPlace::put_local_batch_with_crc_par(self.place.lent(), batch.as_slice(), &par) {
            Ok(_) => Ok(()),
            Err((idx, PlaceError::Lent(lent @ blaze_cas::plain::LentError::TwoValues { .. }))) => {
                let Some(&(key, _tag, bytes, _crc)) = items.get(idx) else {
                    return Err(PlaceError::Lent(lent).into());
                };
                let held = self.place.get(key)?;
                let clash = Clash::of(held.map(|held| held.bytes), bytes);
                Err(CliError::Store(StoreFailure::TwoValues { key, lent, clash }))
            }
            Err((_idx, error)) => Err(error.into()),
        }
    }

    fn put_parts(&mut self, cx: &Cx, key: Key, parts: &[&[u8]]) -> Result<(), CliError> {
        self.stage_drive_parts(cx, key, parts, false)
    }

    fn put_record(&mut self, cx: &Cx, key: Key, tag: blaze_keyed::kind::Tag, owner: &[&[u8]], bytes: &[u8]) -> Result<blaze_keyed::store::Put, CliError> {
        let public = self.place.is_public_writer() && self.sharing.all_names_public(owner);
        let par = CxPar::new(cx);
        match self.place.put_record_par(key, public, tag, bytes, &par) {
            Ok(put) => Ok(put),
            Err(PlaceError::Lent(lent @ blaze_cas::plain::LentError::TwoValues { .. })) => {
                let held = self.place.get(key)?;
                let clash = Clash::of(held.map(|held| held.bytes), bytes);
                Err(CliError::Store(StoreFailure::TwoValues { key, lent, clash }))
            }
            Err(error) => Err(error.into()),
        }
    }

    fn index_beside(&mut self, _cx: &Cx, owner: Key, keys: &[Key]) -> Result<(), CliError> {
        self.place.index_beside(owner, keys)?;
        Ok(())
    }

    fn map_all_for_maintenance(&mut self, cx: &Cx) -> Result<(), CliError> {
        if !self.mapped_all {
            let par = CxPar::new(cx);
            self.place.map_all_par_for_maintenance(&par)?;
            self.mapped_all = true;
        }
        Ok(())
    }

    fn after_answer(&mut self, cx: &Cx, profile: &mut Profile) -> Result<(), CliError> {
        // Facts of the run, not news: the profile's rows (and `--stats`), never plain stderr.
        let counts = self.place.counts();
        profile.store_open_ns = self.open_ns;
        profile.store_named = counts.named;
        profile.store_mapped = counts.mapped;
        profile.store_probe_gets = counts.probes.gets;
        profile.store_probes = counts.probes.probes;
        profile.store_probes_most = counts.probes.most;
        Ok(())
    }
}


/// The old home's report and the no-home refusal, on bstd's simulated world.
#[cfg(test)]
#[path = "store/old_home_tests.rs"]
mod old_home_tests;

/// The nonce: equal under one simulation seed, different under two, and different for two opens
/// of one process (control: a constant).
#[cfg(test)]
#[path = "store/nonce_tests.rs"]
mod nonce_tests;

/// A natively run build script's record and its reader stay `LOCAL` (D115; the scripts lane's).
#[cfg(test)]
#[path = "store/sharing_tests.rs"]
mod sharing_tests;

/// A snapshot taken after a phase's commit, read from eight threads, byte-equal to `Store::get`.
#[cfg(test)]
#[path = "store/snapshot_tests.rs"]
mod snapshot_tests;


/// Every record a later command reads is reached from a root, under a reach sweep: two
/// checkouts' programs over one store, one checkout let expire (store/roots.rs).
#[cfg(test)]
#[path = "store/reach_tests.rs"]
mod reach_tests;

#[cfg(test)]
mod after_answer_commit_tests {
    use super::{
        AnswerDisposition, AtomicU64, CertificateRenewals, CliError, CommandStore, ContentId,
        CxPar, Duration, Facts, Home, HomeRoot, Key, Path, PlainPlace, Settings,
        Store, StoreFailure, after_answer_printed, boot_fact, commit_answer, default_local_durability,
        plain_place, roots,
    };
    use bstd::io::{Io, Limits, SimWorld};
    use bstd::mem::TASK_FRAME;
    use bstd::test::BUDGET;

    #[test]
    fn certificate_skips_only_clean_replays() {
        let io = Io::simulated(SimWorld::new(84, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let heap = blaze_own::testing::heap();
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");
        let open = |nonce| home.open_store(&Settings::default(), Facts { boot: Some(1), nonce }, heap.alloc()).expect("open");
        let close = AnswerDisposition::Close { inline_gc: false };
        let seed = open(84);
        let key = blaze_cas::Key(ContentId::of("certificate renewal test", b"payload"));
        seed.put(&key, blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"payload").expect("put");
        seed.root_for("fresh", &[key], blaze_cas::plain::ROOT_LIFE_NS).expect("fresh root");
        seed.root_for("short", &[key], blaze_cas::plain::ROOT_LIFE_NS / 2).expect("short root");
        seed.root_for("expired", &[key], 1).expect("expiring root");
        seed.root_for("jit.0000000000000000.reach.00", &[key], blaze_cas::plain::ROOT_LIFE_NS / 2).expect("short JIT shard");
        commit_answer(&cx, &seed, None, close).expect("seed");
        let initial = seed.generation();
        drop(seed);
        io.with_sim(|sim| sim.advance(Duration::from_millis(1))).expect("advance past expiry");

        let frame = cx.frame();
        let certificate = |extra: &str| {
            let mut names = blaze_own::Vec::new_in(frame);
            names.push(blaze_own::String::from_str_in("fresh", frame));
            names.push(blaze_own::String::from_str_in("expired", frame));
            names.push(blaze_own::String::from_str_in(extra, frame));
            Some(CertificateRenewals::Check { names, toolchain: blaze_toolchain::ToolchainId([84; 32]) })
        };
        let warm = open(85);
        assert!(warm.root_named("expired").is_none());
        assert!(warm.root_named("fresh").is_some());
        let before = warm.put_tally();
        let answer = commit_answer(&cx, &warm, certificate("missing"), AnswerDisposition::Close { inline_gc: false }).expect("clean");
        assert_eq!(warm.put_tally(), before, "no commit or disk work for fresh or missing roots");
        assert_eq!(answer.cleanup.put.after_answer, blaze_cas::plain::PutTally::default());
        assert_eq!(warm.generation(), initial);
        drop(warm);

        let extend = open(86);
        commit_answer(&cx, &extend, certificate("short"), AnswerDisposition::Reuse).expect("extend TTL");
        assert!(extend.generation() > initial, "a TTL extension alone must publish");
        drop(extend);
        let remove = open(87);
        assert!(remove.root_named("expired").is_none(), "an expired root must never be revived");
        let remaining = remove.roots_expiring().iter().find(|(name, _, _)| name.as_str() == "short")
            .expect("renewed root").2.saturating_sub(remove.wall_ns());
        assert!(remaining >= blaze_cas::plain::ROOT_LIFE_NS - blaze_cas::plain::TOUCH_NS, "the extension must survive reopen");
        remove.unroot("short");
        commit_answer(&cx, &remove, certificate("short"), AnswerDisposition::Close { inline_gc: false }).expect("unset");
        drop(remove);
        let check = open(88);
        assert!(check.root_named("short").is_none(), "a pending unset must survive a Missing renewal");
        assert!(check.root_named("fresh").is_some());

        let empty = blaze_cas::Key(ContentId::of("certificate zero-byte put", b""));
        check.put(&empty, blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"").expect("empty put");
        assert_eq!(check.uncommitted_bytes(), 0);
        commit_answer(&cx, &check, certificate("missing"), AnswerDisposition::Close { inline_gc: false }).expect("commit empty put");
        drop(check);
        let reopened = open(89);
        assert!(reopened.get(&empty).expect("read empty record").expect("committed empty record").bytes.is_empty());
        let jit = || Some(CertificateRenewals::PinnedJit { cert: ContentId([0; 32]), frame });
        let extended = commit_answer(&cx, &reopened, jit(), AnswerDisposition::Close { inline_gc: false }).expect("renew JIT shard");
        assert_eq!(extended.cleanup.put.after_answer.commits, 1);
        drop(reopened);
        let pinned = open(90);
        assert!(pinned.root_named("jit.0000000000000000.reach.00").is_some());
        let replay = commit_answer(&cx, &pinned, jit(), AnswerDisposition::Close { inline_gc: false }).expect("fresh JIT shard");
        assert_eq!(replay.cleanup.put.after_answer, blaze_cas::plain::PutTally::default());
    }

    /// Foreground zero-slice `after_answer_printed` commits in 1 flip with 0 seal barriers,
    /// and `gc::gc_lock_is_free` detects an active GC lock so `BgGc::spawn` skips redundant spawns.
    #[test]
    fn after_answer_zero_slice_commits_without_seal_barrier_and_gc_lock_check_skips_active_gc() {
        let io = Io::simulated(SimWorld::new(83, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let clock = io.need_clock().expect("clock");
        let err = io.need_err().expect("err");
        let heap = blaze_own::testing::heap();
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");

        // 1. Put a record and run `after_answer_printed`: housekeeping is not due, so `slices == 0`
        //    -> commits in 1 flip with 0 barriers/seals!
        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 83 }, heap.alloc()).expect("open");
        let k = Key(ContentId::of("after answer zero slice key", b"v1"));
        lent.put(&blaze_cas::Key(k.0), blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"hello")
            .expect("put");
        let cleanup = after_answer_printed(&cx, lent, &home, false, &clock, &err).expect("after answer printed");
        assert_eq!(cleanup.put.after_answer.commits, 1, "one foreground commit");
        assert_eq!(cleanup.put.after_answer.disk.barriers, 0, "zero foreground seal barriers on slices == 0");
        assert_eq!(cleanup.put.after_answer.disk.syncs, 0, "zero foreground syncs on slices == 0");
        assert_eq!(cleanup.slices, 0, "zero inline compaction slices");

        // Reopen in the same boot: committed record is readable immediately.
        let lent2 = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 84 }, heap.alloc()).expect("reopen");
        let held = lent2.get(&blaze_cas::Key(k.0)).expect("get").expect("committed record readable");
        assert_eq!(held.bytes, b"hello");
        // No uncommitted puts -> `after_answer_printed` is a 0-commit, 0-barrier no-op even though
        // the previous segment is unsealed!
        let noop = after_answer_printed(&cx, lent2, &home, false, &clock, &err).expect("noop after answer");
        assert_eq!(noop.put.after_answer.commits, 0, "no-op command does not commit or seal");
        assert_eq!(noop.put.after_answer.disk.barriers, 0, "no-op command does 0 barriers");
        assert_eq!(noop.put.after_answer.disk.syncs, 0, "no-op command does 0 segment syncs");

        // 2. `gc_lock_is_free` returns true when unlocked, false while `gc.lock` is held, and true
        //    again after release — ensuring `BgGc::spawn` never spawns duplicate GC processes.
        assert!(crate::gc::gc_lock_is_free(&cx, home.dir()).expect("probe free gc.lock"), "gc.lock starts free");
        let held_lock = crate::gc::try_acquire_gc_lock(&cx, home.dir()).expect("acquire").expect("lock acquired");
        assert!(!crate::gc::gc_lock_is_free(&cx, home.dir()).expect("probe contended gc.lock"), "gc_lock_is_free returns false while GC holds gc.lock");
        drop(held_lock);
        assert!(crate::gc::gc_lock_is_free(&cx, home.dir()).expect("probe released gc.lock"), "gc.lock free again after drop");
    }

    #[test]
    fn dirty_answer_and_reused_store_renewal_survive_power_loss() {
        let io = Io::simulated(SimWorld::new(90, Limits::USUAL));
        let heap = blaze_own::testing::heap();
        let key = blaze_cas::Key(ContentId::of("durable answer", b"payload"));
        {
            let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
            let fs = io.need_fs().expect("fs");
            let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");
            let boot = Some(boot_fact(&io.boot().expect("boot")));
            let lent = home.open_store(&Settings::default(), Facts { boot, nonce: 90 }, heap.alloc()).expect("open");
            lent.set_commit_durability(blaze_cas::plain::CommitDurability::Full);
            lent.put(&key, blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"payload").expect("put");
            lent.root_for("answer", &[key], blaze_cas::plain::ROOT_LIFE_NS / 2).expect("root");
            commit_answer(&cx, &lent, None, AnswerDisposition::Close { inline_gc: false }).expect("publish answer");
            drop(lent);

            let lent = home.open_store(&Settings::default(), Facts { boot, nonce: 91 }, heap.alloc()).expect("reopen");
            lent.set_commit_durability(blaze_cas::plain::CommitDurability::Full);
            let mut names = blaze_own::Vec::new_in(cx.frame());
            names.push(blaze_own::String::from_str_in("answer", cx.frame()));
            let renewals = CertificateRenewals::Check { names, toolchain: blaze_toolchain::ToolchainId([90; 32]) };
            commit_answer(&cx, &lent, Some(renewals), AnswerDisposition::Reuse).expect("publish renewal");
        }
        assert!(io.crash());
        let cx = io.cx(BUDGET, TASK_FRAME).expect("reboot cx");
        let fs = io.need_fs().expect("fs");
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("reboot home");
        let boot = Some(boot_fact(&io.boot().expect("new boot")));
        let lent = home.open_store(&Settings::default(), Facts { boot, nonce: 92 }, heap.alloc()).expect("reboot open");
        assert_eq!(lent.get(&key).expect("get").expect("committed payload").bytes, b"payload");
        let remaining = lent.roots_expiring().iter().find(|(name, _, _)| name.as_str() == "answer")
            .expect("renewed root").2.saturating_sub(lent.wall_ns());
        assert!(remaining >= blaze_cas::plain::ROOT_LIFE_NS - blaze_cas::plain::TOUCH_NS);
    }

    #[test]
    fn default_local_durability_uses_unsynced_when_off_and_barrier_when_durable() {
        use blaze_cas::plain::CommitDurability;

        let unsynced = Settings::default();
        let durable = Settings { durable: true, ..Settings::default() };
        assert_eq!(default_local_durability(&unsynced), CommitDurability::Unsynced);
        assert_eq!(default_local_durability(&durable), CommitDurability::Barrier);

        let io = Io::simulated(SimWorld::new(85, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let clock = io.need_clock().expect("clock");
        let err = io.need_err().expect("err");
        let heap = blaze_own::testing::heap();
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");

        let lent = home.open_store(&durable, Facts { boot: Some(1), nonce: 85 }, heap.alloc()).expect("open durable");
        let k = Key(ContentId::of("barrier default durability key", b"v1"));
        lent.put(&blaze_cas::Key(k.0), blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"barrier-payload")
            .expect("put");
        let cleanup = after_answer_printed(&cx, lent, &home, false, &clock, &err).expect("commit");
        assert_eq!(cleanup.put.after_answer.commits, 1);
        assert!(
            cleanup.put.after_answer.disk.barriers >= 2,
            "durable local store commits with ordered barriers (segment + manifest log), got {}",
            cleanup.put.after_answer.disk.barriers
        );
        assert_eq!(cleanup.put.after_answer.disk.syncs, 0, "Barrier mode avoids F_FULLFSYNC");

        let reopened = home.open_store(&durable, Facts { boot: Some(1), nonce: 86 }, heap.alloc()).expect("reopen");
        let held = reopened.get(&blaze_cas::Key(k.0)).expect("get").expect("record readable");
        assert_eq!(held.bytes, b"barrier-payload");
    }

    #[test]
    fn forms_note_once_uses_has_root_and_single_small_commit_does_not_trigger_bg_gc() {
        let io = Io::simulated(SimWorld::new(87, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let clock = io.need_clock().expect("clock");
        let err = io.need_err().expect("err");
        let heap = blaze_own::testing::heap();
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");

        let lent = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 87 }, heap.alloc()).expect("open");
        assert!(!lent.has_root(plain_place::forms::OTHER_FORMS_LOOKED));
        let noted = plain_place::forms::note_once(&cx, &home.dir, &lent, &err).expect("first note_once");
        assert_eq!(noted, 0);
        after_answer_printed(&cx, lent, &home, false, &clock, &err).expect("commit note_once");

        let lent2 = home.open_store(&Settings::default(), Facts { boot: Some(1), nonce: 88 }, heap.alloc()).expect("reopen");
        assert!(lent2.has_root(plain_place::forms::OTHER_FORMS_LOOKED), "note_once must persist OTHER_FORMS_LOOKED root");
        let noted2 = plain_place::forms::note_once(&cx, &home.dir, &lent2, &err).expect("second note_once");
        assert_eq!(noted2, 0);
        let now_ns = lent2.wall_ns();
        let driven = lent2.into_store();
        assert!(driven.needs_housekeeping(now_ns), "1 unsealed segment keeps needs_housekeeping true");
        assert!(!driven.needs_bg_gc(now_ns), "1 small unsealed segment must not trigger detached bg GC spawn");
    }

    #[test]
    fn cx_par_map_range_and_for_each_mut_chunks_match_serial_and_preserve_order() {
        use blaze_cas::plain::{Par, Serial};

        let io = Io::simulated(SimWorld::new(89, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let alloc = blaze_mem::Kept(blaze_mem::Tag::Store);

        // Exercise both the inline serial fast path (`workers == 1`) and the work-stealing
        // `scope.may_overlap` + `CachePadded<AtomicUsize>` cursor path (`workers == 4`).
        let par_one = CxPar::new(&cx);
        let par_many = CxPar { cx: &cx, workers: core::num::NonZeroU32::new(4).expect("non-zero") };

        let want = Serial.map_range(137, 9, alloc, |lo, hi| (lo, hi, lo.wrapping_mul(31).wrapping_add(hi)));
        let got_one = par_one.map_range(137, 9, alloc, |lo, hi| (lo, hi, lo.wrapping_mul(31).wrapping_add(hi)));
        let got_many = par_many.map_range(137, 9, alloc, |lo, hi| (lo, hi, lo.wrapping_mul(31).wrapping_add(hi)));
        assert_eq!(got_one.as_slice(), want.as_slice());
        assert_eq!(got_many.as_slice(), want.as_slice());

        // Empty and single-chunk edge cases.
        assert!(par_many.map_range(0, 8, alloc, |lo, hi| (lo, hi)).is_empty());
        assert_eq!(par_many.map_range(5, 16, alloc, |lo, hi| (lo, hi)).as_slice(), &[(0, 5)]);

        let mut serial_buf = [0usize; 137];
        let mut one_buf = serial_buf;
        let mut many_buf = serial_buf;
        let fill = |start: usize, chunk: &mut [usize]| {
            for (i, slot) in chunk.iter_mut().enumerate() {
                *slot = start.saturating_add(i).wrapping_mul(17).wrapping_add(3);
            }
        };
        Serial.for_each_mut_chunks(&mut serial_buf, 11, fill);
        par_one.for_each_mut_chunks(&mut one_buf, 11, fill);
        par_many.for_each_mut_chunks(&mut many_buf, 11, fill);
        assert_eq!(one_buf, serial_buf);
        assert_eq!(many_buf, serial_buf);
    }

    #[test]
    fn store_snapshot_expansion_demands_is_cache_padded() {
        assert!(
            core::mem::align_of::<bstd::sync::CachePadded<AtomicU64>>() >= 64,
            "StoreSnapshot::expansion_demands must be cache-line padded",
        );
        let io = Io::simulated(SimWorld::new(91, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let clock = io.need_clock().expect("clock");
        let err = io.need_err().expect("err");
        let heap = blaze_own::testing::heap();
        let home = Home::of(&cx, &fs, Some(HomeRoot::UserHome("/h"))).expect("home");
        let lent = home.open_store_par(&cx, &Settings::default(), Facts { boot: Some(1), nonce: 91 }, heap.alloc()).expect("open_store_par");
        let k = Key(ContentId::of("cx_par snapshot demand key", b"v1"));
        lent.put(&blaze_cas::Key(k.0), blaze_keyed::kind::Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"payload")
            .expect("put");
        let par = CxPar { cx: &cx, workers: core::num::NonZeroU32::new(4).expect("non-zero") };
        lent.commit_par(&par).expect("commit_par");
        let store = CommandStore::new(&cx, &lent, false, 0, clock, &err, heap.alloc()).expect("command store");
        let snap = store.snapshot().expect("snapshot").expect("some snapshot");
        assert_eq!(snap.expansion_demands(), 0);
        let got = snap.expansion_get(k).expect("expansion_get").expect("present");
        assert_eq!(got, b"payload");
        assert_eq!(snap.expansion_demands(), 1);
    }


    #[test]
    fn blaze_home_overrides_user_home_and_falls_back_when_unset_or_empty() {
        let io = Io::simulated(SimWorld::new(97, Limits::USUAL));
        let cx = io.cx(BUDGET, TASK_FRAME).expect("root cx");
        let fs = io.need_fs().expect("fs");
        let clock = io.need_clock().expect("clock");
        let err = io.need_err().expect("err");
        let heap = blaze_own::testing::heap();

        // 1. Non-empty `BLAZE_HOME` overrides `$HOME/.blaze` and uses `$BLAZE_HOME` directly.
        let vars_override = bstd::env::Vars::from_pairs_in(
            &[("HOME", "/user-home"), ("BLAZE_HOME", "/isolated/custom-blaze/")],
            heap.shared(),
        );
        let env_override = bstd::env::Env::from_vars(vars_override);
        let resolved = HomeRoot::from_env(Some(&env_override)).expect("resolve env");
        assert!(resolved == Some(HomeRoot::BlazeHome("/isolated/custom-blaze/")));
        let blaze_home = Home::of_env(&cx, &fs, Some(&env_override)).expect("open BLAZE_HOME");
        let lent = blaze_home
            .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 9701 }, heap.alloc())
            .expect("open store under BLAZE_HOME");
        let k = Key(ContentId::of("blaze_home override key", b"v1"));
        lent.put(
            &blaze_cas::Key(k.0),
            blaze_keyed::kind::Namespace::LOCAL,
            blaze_keyed::kind::ReservedTag::Drive.tag(),
            b"from-blaze-home",
        )
        .expect("put");
        after_answer_printed(&cx, lent, &blaze_home, false, &clock, &err).expect("commit");

        // Store lives directly at `<BLAZE_HOME>/<STORE_DIR>` (NOT `<BLAZE_HOME>/.blaze/...`),
        // and `$HOME/.blaze` was never created.
        let direct_head = blaze_own::text::format(cx.frame(), core::format_args!("isolated/custom-blaze/{}/head", plain_place::STORE_DIR));
        let nested_head = blaze_own::text::format(cx.frame(), core::format_args!("isolated/custom-blaze/.blaze/{}/head", plain_place::STORE_DIR));
        let fallback_head = blaze_own::text::format(cx.frame(), core::format_args!("user-home/.blaze/{}/head", plain_place::STORE_DIR));
        assert!(
            fs.root().stat(&cx, &Path::new(direct_head.as_str()).expect("direct path")).expect("stat").is_some(),
            "store head must be written directly under BLAZE_HOME ({})", direct_head.as_str()
        );
        assert!(
            fs.root().stat(&cx, &Path::new(nested_head.as_str()).expect("nested path")).expect("stat").is_none(),
            "BLAZE_HOME must NOT nest an extra `.blaze/` directory"
        );
        assert!(
            fs.root().stat(&cx, &Path::new(fallback_head.as_str()).expect("fallback path")).expect("stat").is_none(),
            "$HOME/.blaze must remain untouched when BLAZE_HOME is set"
        );

        // Top-level absolute `BLAZE_HOME` (`/top-blaze`) opens cleanly with parent `/`.
        let top_home = Home::of(&cx, &fs, Some(HomeRoot::BlazeHome("/top-blaze"))).expect("top-level BLAZE_HOME");
        let top_lent = top_home
            .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 9702 }, heap.alloc())
            .expect("open top store");
        top_lent
            .put(
                &blaze_cas::Key(k.0),
                blaze_keyed::kind::Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                b"top-blaze",
            )
            .expect("put top");
        after_answer_printed(&cx, top_lent, &top_home, false, &clock, &err).expect("commit top");
        let top_head = blaze_own::text::format(cx.frame(), core::format_args!("top-blaze/{}/head", plain_place::STORE_DIR));
        assert!(
            fs.root().stat(&cx, &Path::new(top_head.as_str()).expect("top path")).expect("stat").is_some(),
            "top-level BLAZE_HOME store head must exist at {}", top_head.as_str()
        );

        // 2. Empty `BLAZE_HOME=""` or unset `BLAZE_HOME` falls back cleanly to `$HOME/.blaze`.
        for pairs in [
            &[("HOME", "/user-home"), ("BLAZE_HOME", "")][..],
            &[("HOME", "/user-home")][..],
        ] {
            let vars = bstd::env::Vars::from_pairs_in(pairs, heap.shared());
            let env = bstd::env::Env::from_vars(vars);
            assert!(HomeRoot::from_env(Some(&env)).expect("resolve") == Some(HomeRoot::UserHome("/user-home")));
        }
        let vars_empty_bh = bstd::env::Vars::from_pairs_in(
            &[("HOME", "/user-home"), ("BLAZE_HOME", "")],
            heap.shared(),
        );
        let env_empty_bh = bstd::env::Env::from_vars(vars_empty_bh);
        let fallback_home = Home::of_env(&cx, &fs, Some(&env_empty_bh)).expect("open fallback $HOME/.blaze");
        let fb_lent = fallback_home
            .open_store(&Settings::default(), Facts { boot: Some(1), nonce: 9703 }, heap.alloc())
            .expect("open fallback store");
        fb_lent
            .put(
                &blaze_cas::Key(k.0),
                blaze_keyed::kind::Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                b"from-user-home",
            )
            .expect("put fallback");
        after_answer_printed(&cx, fb_lent, &fallback_home, false, &clock, &err).expect("commit fallback");
        assert!(
            fs.root().stat(&cx, &Path::new(fallback_head.as_str()).expect("fallback path")).expect("stat").is_some(),
            "fallback store head must be written under $HOME/.blaze ({})", fallback_head.as_str()
        );

        // 3. Invalid `BLAZE_HOME` (relative, root `/`, dotted) is refused loudly (rule 3).
        for (bad, expected) in [
            ("relative/blaze", bstd::fs::HomeWhy::NotAbsolute),
            ("/", bstd::fs::HomeWhy::Dotted),
            ("/tmp/..", bstd::fs::HomeWhy::Dotted),
        ] {
            match Home::of(&cx, &fs, Some(HomeRoot::BlazeHome(bad))) {
                Err(CliError::Store(StoreFailure::Home(error))) => {
                    let bstd::fs::HomeError { home, why } = error;
                    assert_eq!(home.as_str(), bad);
                    assert_eq!(why, expected);
                }
                Err(error) => Err::<(), _>(error).expect("unexpected BLAZE_HOME error"),
                Ok(_) => panic!("invalid BLAZE_HOME `{bad}` must be refused"),
            }
        }

        // 4. Both unset returns `StoreFailure::NoHome`.
        let vars_none = bstd::env::Vars::from_pairs_in(&[], heap.shared());
        let env_none = bstd::env::Env::from_vars(vars_none);
        match Home::of_env(&cx, &fs, Some(&env_none)) {
            Err(CliError::Store(StoreFailure::NoHome)) => {}
            Err(error) => Err::<(), _>(error).expect("unexpected error with both home variables unset"),
            Ok(_) => panic!("missing home variables must be refused"),
        }
    }

}
