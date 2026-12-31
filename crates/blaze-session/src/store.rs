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

use blaze_drive::profile::Profile;
use blaze_drive::record::Stored;
use blaze_drive::{Key, Kind, Name};
use blaze_ids::ContentId;
use blaze_ladder::code_records::CodeKey;

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

use blaze_cas::plain::{ExtentError, ExtentSpec, Lent, Liveness, Settings, Snapshot};

use core::alloc::Allocator;
use std::sync::Arc;

use crate::CliError;

/// The command's store on blaze-cas's plain store: `Lent`, `PlainPlace`, the proof.
pub(crate) mod plain_place;
pub(crate) use plain_place::{Facts, Held, PlaceError, PlainPlace, StoreAlloc};

/// Selective fast `zstd` (`BZR1`) envelope for large decoded-on-read CAS records.
pub(crate) use blaze_cli_store_ops::record_codec;

/// What keeps a record after its command: one typed root per lifetime class.
pub(crate) mod roots;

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
pub(crate) enum Committed<'m> {
    Found(Held<'m>),
    InArena,
    Absent,
}

/// The seam the request reads and writes records through. `'m` is the borrow of the command's
/// [`Lent`]: a [`Held<'m>`] outlives every later get and put (blaze-cas plain/lent.rs).
pub(crate) trait Store<'m> {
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
    #[cfg(test)]
    fn commit_for_body_reads(&mut self) -> Result<SharedSnapshot, CliError> {
        Err(CliError::Text { what: "this store cannot commit the body round's expansion records" })
    }

    /// The record at `key`, in place; `None` when there is none.
    fn get(&mut self, key: Key) -> Result<Option<Held<'m>>, CliError>;
    /// Committed-only in-place lookup: borrows a committed segment for `'m` without pinning any
    /// uncommitted arena. Returns [`Committed::InArena`] when `key` is an uncommitted put.
    fn get_committed(&mut self, key: Key) -> Result<Committed<'m>, CliError> {
        match self.get(key)? {
            Some(held) => Ok(Committed::Found(held)),
            None => Ok(Committed::Absent),
        }
    }
    /// Non-lending existence check (uncommitted puts or committed segments).
    fn contains(&mut self, key: Key) -> Result<bool, CliError> {
        Ok(self.get(key)?.is_some())
    }
    /// Number of commits completed through this store so far (used to drop stale snapshots).
    fn commits(&self) -> u32 {
        0
    }
    /// The record at `key` copied into `into`, for a reader whose bytes must live in its own
    /// frame (a pool job's); `false` when there is none.
    fn get_into(&mut self, key: Key, into: &mut std::vec::Vec<u8>) -> Result<bool, CliError> {
        match self.get(key)? {
            Some(held) => {
                into.extend_from_slice(held.bytes);
                Ok(true)
            }
            None => Ok(false),
        }
    }
    /// `bytes` at `key`. A key already held with equal bytes is left as it is (rule 25); other
    /// bytes are refused (rule 21).
    fn put(&mut self, key: Key, bytes: &[u8]) -> Result<(), CliError>;
    /// Batched local-namespace put with precomputed CRC-32C checksums (`blaze_cas::plain::record_crc`).
    /// Workers compute checksums in parallel; the store probes existing segments and commits in
    /// parallel via `CxPar` when writing to the local namespace.
    fn put_local_batch_with_crc(
        &mut self,
        items: &[(Key, blaze_keyed::kind::Tag, &[u8], u32)],
    ) -> Result<(), CliError> {
        for &(key, _tag, bytes, _crc) in items {
            self.put(key, bytes)?;
        }
        Ok(())
    }
    /// [`Store::put`] of the concatenation of `parts` (a record's head and payload), never
    /// joined first: the bytes go to the store from where their writer made them.
    fn put_parts(&mut self, key: Key, parts: &[&[u8]]) -> Result<(), CliError>;
    /// A record a task made beside its own (an expansion record: `tag`
    /// [`blaze_keyed::kind::ReservedTag::Expansion`]), keyed by its bytes and put beside its owner's record
    /// (right after it on the engine's path, right before it on the machine's: work.rs
    /// `PendingExtras`), whose parts are `owner` (as [`Store::put_parts`] took them): it goes to the
    /// namespace its owner goes to. Equal bytes already held under `key` are
    /// [`blaze_keyed::store::Put::Same`], whichever namespace holds them; other bytes are
    /// refused (rule 21).
    fn put_record(
        &mut self,
        key: Key,
        tag: blaze_keyed::kind::Tag,
        owner: &[&[u8]],
        bytes: &[u8],
    ) -> Result<blaze_keyed::store::Put, CliError>;
    /// The keys of the records put beside `owner` ([`Store::put_record`]) filed as one index
    /// beside it (blaze-cas `Plain::index_beside`), so a root naming `owner` through an index
    /// keeps them too ([`CommandStore::pin_through`]); a store with no roots keeps nothing.
    fn index_beside(&mut self, owner: Key, keys: &[Key]) -> Result<(), CliError>;
    /// Every segment the head names mapped, and every parked one checked: restricted to explicit
    /// maintenance, scrub, GC, and whole-store audit paths (never CLI/JIT boot; Rule 16, Rule 54).
    fn map_all_for_maintenance(&mut self) -> Result<(), CliError>;
    /// Once the request has its answer: the store's facts into `profile` (the commit itself
    /// comes after the answer is printed, [`plain_place::after_answer`]).
    fn after_answer(&mut self, profile: &mut Profile) -> Result<(), CliError>;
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
    pack_checks: [parking_lot::RwLock<PackChecks>; 32],
    inner: Snapshot<std::alloc::Global>,
    expansion_demands: crossbeam_utils::CachePadded<AtomicU64>,
}

pub(crate) type SharedSnapshot = Arc<StoreSnapshot>;

type PackChecks = hashbrown::HashMap<
    (usize, usize),
    Arc<crate::front_load::FileItemsCheck>,
    foldhash::fast::FixedState,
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
    ) -> Result<
        (ContentId, blaze_surface::FileItemsView<'a>),
        blaze_scope::items_record::ItemsRecordError,
    > {
        use blaze_scope::items_record::{ItemsRecordError, OpenRefusal};
        let (found, payload) = crate::front_load::pack_payload(self.bytes, self.key, file, digest)?;
        let range = (payload.as_ptr().addr(), payload.len());
        let shard = &self.owner.pack_checks[(range.0 >> 4) % self.owner.pack_checks.len()];
        let existing = shard.read().get(&range).map(Clone::clone);
        let check = existing.unwrap_or_else(|| {
            let mut checks = shard.write();
            Clone::clone(checks.entry(range).or_insert_with(|| {
                Arc::new_in(crate::front_load::FileItemsCheck::default(), CAS_PAR_ALLOC)
            }))
        });
        // SAFETY: the snapshot pins immutable mapped segments (including lazy
        // mappings) and published arena bytes below its watermark until drop.
        // Only this exact address and length in this owner can reach the cell.
        let view = unsafe { check.read(payload) }
            .map_err(|why| ItemsRecordError::FileItemsRead { file, why })?;
        if view.file() != digest {
            return Err(ItemsRecordError::FileItemsUnavailable {
                file,
                what: "cached pack FileItems view digest disagrees with file text (store.rs)",
                why: OpenRefusal::Found,
            });
        }
        if found != surface {
            return Err(ItemsRecordError::FileItemsSurfaceConflict {
                file,
                expected: surface,
                found,
            });
        }
        Ok((found, view))
    }
}

impl StoreSnapshot {
    fn new(inner: Snapshot<std::alloc::Global>) -> Self {
        Self {
            pack_checks: core::array::from_fn(|_| {
                parking_lot::RwLock::new(hashbrown::HashMap::with_hasher_in(
                    foldhash::fast::FixedState::default(),
                    CAS_PAR_ALLOC,
                ))
            }),
            inner,
            expansion_demands: crossbeam_utils::CachePadded::new(AtomicU64::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn pack_validations(&self) -> usize {
        self.pack_checks
            .iter()
            .map(|shard| shard.read().iter().map(|(_, check)| check.validations()).sum::<usize>())
            .sum()
    }

    pub(crate) fn get_pack(
        &self,
        key: Key,
    ) -> Result<Option<SnapshotPack<'_>>, blaze_cas::plain::SnapshotError> {
        Ok(self.get(key)?.map(|bytes| SnapshotPack { key, bytes, owner: self }))
    }

    pub(crate) fn from_lent(
        lent: &CommandLent,
    ) -> Result<SharedSnapshot, blaze_cas::plain::SnapshotError> {
        let alloc = std::alloc::Global;
        let inner = lent.snapshot_in(alloc)?;
        Ok(Arc::new(StoreSnapshot::new(inner)))
    }

    /// Lazy on-demand snapshot from `lent`: maps 0 extra segments upfront on native OS drivers
    /// (mapping individual segments only on Ribbon sidecar hit; Rule 16, Rule 54).
    pub(crate) fn from_lent_lazy(
        lent: &CommandLent,
    ) -> Result<SharedSnapshot, blaze_cas::plain::SnapshotError> {
        let alloc = std::alloc::Global;
        let inner = lent.open_lazy_snapshot_in(alloc)?;
        Ok(Arc::new(StoreSnapshot::new(inner)))
    }

    pub(crate) fn get_pointed_code(
        &self,
        key: CodeKey,
    ) -> Result<Option<(CodeKey, &[u8])>, blaze_cas::plain::SnapshotError> {
        self.inner
            .get_pointed(blaze_keyed::kind::ReservedTag::Code.tag(), &blaze_cas::Key(key.0))
            .map(|found| found.map(|(target, proved)| (CodeKey(target.0), proved.bytes)))
    }

    /// A regular snapshot read. It is not an expansion-text demand and therefore does not enter
    /// the Bodies expansion diagnostic.
    pub(crate) fn get(&self, key: Key) -> Result<Option<&[u8]>, blaze_cas::plain::SnapshotError> {
        self.inner.get(&blaze_cas::Key(key.0))
    }

    /// The lazy expansion loader's record source. Every demand is counted for the Bodies stage's
    /// profile after every worker has joined. The phase owns its distinct-key set.
    pub(crate) fn expansion_get(
        &self,
        key: Key,
    ) -> Result<Option<&[u8]>, blaze_cas::plain::SnapshotError> {
        self.expansion_demands.fetch_add(1, Ordering::Relaxed);
        self.inner.get(&blaze_cas::Key(key.0))
    }

    pub(crate) fn expansion_demands(&self) -> u64 {
        self.expansion_demands.load(Ordering::Relaxed)
    }
}

/// Store-tagged allocator for worker scratch vectors.
const CAS_PAR_ALLOC: std::alloc::Global = std::alloc::Global;

/// Scoped CAS executor with disjoint contiguous stripes and caller participation.
///
/// Falls back to an inline serial loop when `chunks <= 1` or `workers <= 1`.
pub(crate) struct CxPar {
    workers: core::num::NonZeroU32,
}

impl CxPar {
    pub(crate) fn new() -> CxPar {
        CxPar {
            workers: std::thread::available_parallelism()
                .unwrap_or(core::num::NonZeroUsize::MIN)
                .get()
                .try_into()
                .ok()
                .and_then(core::num::NonZeroU32::new)
                .unwrap_or(core::num::NonZeroU32::MIN),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_workers(workers: core::num::NonZeroU32) -> CxPar {
        let capped = workers.get().min(Self::new().workers.get());
        CxPar { workers: core::num::NonZeroU32::new(capped).unwrap_or(core::num::NonZeroU32::MIN) }
    }
}

impl blaze_cas::plain::Par for CxPar {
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
    ) -> std::vec::Vec<R, A> {
        if count == 0 {
            return std::vec::Vec::new_in(alloc);
        }
        let step = grain.max(1);
        let chunks = 1 + (count - 1) / step;
        let w = self.workers();
        if chunks <= 1 || w <= 1 {
            let mut out = std::vec::Vec::with_capacity_in(chunks, alloc);
            let mut lo = 0usize;
            while lo < count {
                let hi = lo.saturating_add(step).min(count);
                out.push(f(lo, hi));
                lo = hi;
            }
            return out;
        }

        let mut slots = blaze_run::guarded::GuardedVec::with_capacity(chunks);
        for _ in 0..chunks {
            slots.push(None);
        }
        self.for_each_mut_chunks(slots.as_mut_slice(), 1, |idx, slot| {
            if let [value] = slot {
                let lo = idx * step;
                *value = Some(f(lo, lo.saturating_add(step).min(count)));
            }
        });
        let mut out = std::vec::Vec::with_capacity_in(chunks, alloc);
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

        std::thread::scope(|scope| {
            let mut handles = std::vec::Vec::with_capacity(workers - 1);
            let mut rest = items;
            let mut offset = 0;
            for worker in 0..workers {
                let n = chunks / workers + usize::from(worker < chunks % workers);
                let len = n.saturating_mul(step).min(rest.len());
                let (mine, tail) = rest.split_at_mut(len);
                if worker == workers - 1 {
                    run(offset, mine);
                } else {
                    let run_ref = &run;
                    handles.push(scope.spawn(move || run_ref(offset, mine)));
                }
                offset += len;
                rest = tail;
            }
            for handle in handles {
                handle.join().unwrap();
            }
        });
    }
}

/// The bytes of records a [`Store`] copied into this process's heap, and holds now (a gauge):
/// read at each phase's merge by engine_store.rs `Ledger`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct StoreKept {
    /// Puts copied into the heap, ever.
    pub(crate) copies: u64,
    pub(crate) copy_bytes: u64,
    /// Bytes of those copies alive now (outside a mapping).
    pub(crate) held_bytes: u64,
    /// Shared arenas pinned past commit because a lending `get` set `shared_lent`.
    pub(crate) kept_arenas: usize,
}

#[cfg(test)]
/// blaze's folder in the user's home, made by the first file made in it.
pub(crate) const HOME_FOLDER: &str = blaze_paths::ROOT;

/// The stand-in's folders under blaze's folder in the home: an old home when either is there.
pub(crate) const OLD_HOME: [&str; 2] = ["shared", "own"];
/// The stand-in's forms under a checkout: its packs folder and its `last` pointer file (the
/// last answer and leaf table are now a root of the one store, drive.md).
/// Named from clean.rs's one list of a checkout's entries, so `blaze clean` removes them.
pub(crate) const OLD_CHECKOUT: [&str; 2] =
    [crate::clean::CheckoutEntry::Packs.path(), crate::clean::CheckoutEntry::At.path()];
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
    /// The home could not be opened; the OS error names why.
    Home(std::io::Error),
    /// The plain store refused.
    Place(PlaceError),
    /// Admission failed before the directory could reference this local extent.
    Extent { logical: ContentId, why: ExtentError },
    /// Looking for an old form's folder failed.
    Look { folder: &'static str, error: std::io::Error },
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
    SnapshotRead {
        reading: &'static str,
        of: &'static str,
        key: Key,
        why: blaze_cas::plain::SnapshotError,
    },
    /// The per-install `<BLAZE_HOME>/env-secret` file could not be loaded or created (issue #1623).
    EnvSecret(env_secret::EnvSecretError),
}

/// A drive record's form, as [`record::open`](blaze_drive::record::open) reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Form {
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
    pub(crate) name: Option<Name>,
    pub(crate) held: Form,
    pub(crate) put: Form,
    /// The first field that differs: `form`, `name`, `source`, `out`, `split`, `reads`,
    /// `cells`, `parts`, `paths`, `findings` or `payload`; `none` when the records are equal
    /// (the store refused on its tag or namespace).
    pub(crate) field: &'static str,
    /// The first differing entry of a list field, held then put (`None` past a side's end).
    pub(crate) names: Option<(Option<Name>, Option<Name>)>,
    /// The first differing payload byte.
    pub(crate) payload_at: Option<usize>,
    /// When the read lists differ: the names only the held record read and only the put one
    /// did, so a read list that is not a function of the key's inputs shows which reads moved.
    pub(crate) apart: Option<std::boxed::Box<Apart>>,
    /// The file a whole record's own path entry names.
    pub(crate) path: Option<String>,
    pub(crate) label: Option<String>,
}

/// How many names of each side [`Apart`] keeps.
pub(crate) const APART_NAMES: usize = 16;

/// The read names only one side of a [`Clash`] holds: up to [`APART_NAMES`] a side, in name
/// order, and how many more.
#[derive(Debug)]
pub(crate) struct Apart {
    held: arrayvec::ArrayVec<Name, APART_NAMES>,
    put: arrayvec::ArrayVec<Name, APART_NAMES>,
    pub(crate) more_held: usize,
    pub(crate) more_put: usize,
}

impl Apart {
    /// `held` and `put`, each sorted by name (a record's reads are): one merge.
    fn of(
        held: impl Iterator<Item = Name>,
        put: impl Iterator<Item = Name>,
    ) -> std::boxed::Box<Apart> {
        let mut apart = Apart {
            held: arrayvec::ArrayVec::new(),
            put: arrayvec::ArrayVec::new(),
            more_held: 0,
            more_put: 0,
        };
        let keep =
            |list: &mut arrayvec::ArrayVec<Name, APART_NAMES>, more: &mut usize, name: Name| {
                if list.try_push(name).is_err() {
                    *more += 1;
                }
            };
        let (mut held, mut put) = (held.peekable(), put.peekable());
        loop {
            match (held.peek().copied(), put.peek().copied()) {
                (None, None) => return std::boxed::Box::new(apart),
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
        let side =
            |f: &mut fmt::Formatter<'_>, what: &str, names: &[Name], more: usize| -> fmt::Result {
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
fn first_apart<T: PartialEq>(
    mut a: impl Iterator<Item = T>,
    mut b: impl Iterator<Item = T>,
) -> Option<(Option<T>, Option<T>)> {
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
    pub(crate) fn of(held: Option<&[u8]>, put: &[u8]) -> Clash {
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
                let mut path = String::new();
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
                    clash.apart = Some(Apart::of(
                        a.reads().map(|(name, _)| name),
                        b.reads().map(|(name, _)| name),
                    ));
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
            (None | Some(Err(_)), _)
            | (Some(Ok(_)), Err(_))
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
            StoreFailure::Extent { logical, why } => {
                write!(f, "admitting local extent {logical:?}: {why}")
            }
            StoreFailure::Look { folder, error } => {
                write!(f, "looking for the old store folder {folder}: {error}")
            }
            StoreFailure::Root(error) => write!(f, "{error}"),
            StoreFailure::SnapshotRead { reading, of, key, why } => {
                write!(
                    f,
                    "`{of}`: its {reading} (record {key}) does not read from the store's snapshot: {why}"
                )
            }
            StoreFailure::EnvSecret(error) => write!(f, "{error}"),
            StoreFailure::TwoValues { key, lent, clash } => {
                write!(
                    f,
                    "the store under the home's .blaze/{}: two values under one key {key}: the record of ",
                    plain_place::STORE_DIR
                )?;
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
                        write!(
                            f,
                            " differs from the one the store holds ({} bytes, {held})",
                            two.held_len
                        )?;
                        match two.differs_at {
                            Some(at) => write!(f, ", first at byte {at}")?,
                            None => {
                                f.write_str(", with equal bytes under another kind or namespace")?
                            }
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

pub(crate) use blaze_tool_rt::home::HomeRoot;

impl From<blaze_tool_rt::cli_util::EnvReadError> for CliError {
    fn from(error: blaze_tool_rt::cli_util::EnvReadError) -> Self {
        Self::Env(error)
    }
}

/// blaze's folder in the home, passed in from the command's start (rule 75) and reached
/// through the effect layer as a second tree ([`Fs::home`]), wherever it is.
pub(crate) struct Home {
    dir: std::path::PathBuf,
    store_root: std::path::PathBuf,
    bg_gc: crate::gc::BgGc,
    session_lease: core::cell::RefCell<Option<crate::gc::SessionLease>>,
}

impl Home {
    /// Opens blaze's `.blaze` home directory: honors `$BLAZE_HOME` directly when set and non-empty
    /// ([`HomeRoot::BlazeHome`]), otherwise falls back to `<HOME>/.blaze` ([`HomeRoot::UserHome`]).
    /// No home is a typed refusal ([`StoreFailure::NoHome`]): the one store lives under it.
    pub(crate) fn of(root: Option<HomeRoot<'_>>) -> Result<Home, CliError> {
        let Some(root) = root else { return Err(CliError::Store(StoreFailure::NoHome)) };
        match root.open_private() {
            Ok(dir) => Ok(Home {
                store_root: dir.join(plain_place::STORE_DIR),
                dir,
                bg_gc: crate::gc::BgGc::None,
                session_lease: core::cell::RefCell::new(None),
            }),
            Err(error) => Err(CliError::Store(StoreFailure::Home(error))),
        }
    }

    /// Convenience for [`Home::of`] directly from the command's `Env` capability (`$BLAZE_HOME`
    /// first, falling back to `$HOME/.blaze`).
    pub(crate) fn of_env() -> Result<Home, CliError> {
        let blaze = crate::blaze_home()?;
        let user = crate::user_home()?;
        Self::of(HomeRoot::resolve(blaze.as_deref(), user.as_deref()))
    }

    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// Loads or creates the per-install 32-byte `0600` secret under `<BLAZE_HOME>/env-secret`
    /// (issue #1623).
    pub(crate) fn load_env_secret(&self) -> Result<env_secret::EnvSecret, CliError> {
        env_secret::load_or_create(&self.dir)
            .map_err(|err| CliError::Store(StoreFailure::EnvSecret(err)))
    }

    /// Acquires a live-process session lease under `<HOME>/.blaze/store/locks/` so concurrent
    /// background GC never unlinks store segments or recently written records while this process
    /// is warming up or reading them.
    pub(crate) fn acquire_session_lease(
        &self,
        pid: u32,
        nonce: u64,
        opened_ns: u64,
    ) -> Result<(), CliError> {
        let lease = crate::gc::acquire_session_lease(&self.dir, pid, nonce, opened_ns)?;
        let mut slot = self.session_lease.borrow_mut();
        if let Some(mut old) = slot.replace(lease) {
            old.release();
        }
        Ok(())
    }

    /// Releases this process's session lease file cleanly (called right before
    /// spawning detached background GC at command exit).
    pub(crate) fn release_session_lease(&self) {
        if let Some(mut lease) = self.session_lease.borrow_mut().take() {
            lease.release();
        }
    }

    fn configure_store(
        &self,
        lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
        settings: &Settings,
    ) {
        lent.set_commit_durability(default_local_durability(settings));
        lent.set_staged_owner_check(&blaze_cas::plain::OsPidCheck);
    }

    /// The command's store, opened lazily on the world's driver lent to [`plain_place::STORE_DIR`]
    /// (one driver a process, drive.md): nothing is mapped until a get probes.
    pub(crate) fn open_store(
        &self,
        settings: &Settings,
        facts: Facts,
        alloc: StoreAlloc,
    ) -> Result<Lent<blaze_cas::storage::StoreIo, StoreAlloc>, CliError> {
        let driver = blaze_cas::storage::StoreIo::native(&self.dir);
        let dir = blaze_core::FileName::new(plain_place::STORE_DIR)
            .ok_or(CliError::Text { what: "invalid store directory" })?;
        let lent = plain_place::open_par_at(
            driver,
            Some(&self.store_root),
            plain_place::config(dir, settings, facts, alloc),
            alloc,
            &blaze_cas::plain::Serial,
        )?;
        self.configure_store(&lent, settings);
        Ok(lent)
    }

    /// Parallel twin of [`Home::open_store`]: verifies large earlier-boot segments through [`CxPar`].
    pub(crate) fn open_store_par(
        &self,
        settings: &Settings,
        facts: Facts,
        alloc: StoreAlloc,
    ) -> Result<Lent<blaze_cas::storage::StoreIo, StoreAlloc>, CliError> {
        let driver = blaze_cas::storage::StoreIo::native(&self.dir);
        let dir = blaze_core::FileName::new(plain_place::STORE_DIR)
            .ok_or(CliError::Text { what: "invalid store directory" })?;
        let par = CxPar::new();
        let lent = plain_place::open_par_at(
            driver,
            Some(&self.store_root),
            plain_place::config(dir, settings, facts, alloc),
            alloc,
            &par,
        )?;
        self.configure_store(&lent, settings);
        Ok(lent)
    }

    /// Opens the store with an explicit [`Liveness`] policy (used by `blaze gc` to sweep
    /// unreachable records with [`Liveness::Reached`]).
    pub(crate) fn open_store_with_liveness(
        &self,
        settings: &Settings,
        facts: Facts,
        liveness: Liveness,
        alloc: StoreAlloc,
    ) -> Result<Lent<blaze_cas::storage::StoreIo, StoreAlloc>, CliError> {
        let driver = blaze_cas::storage::StoreIo::native(&self.dir);
        let dir = blaze_core::FileName::new(plain_place::STORE_DIR)
            .ok_or(CliError::Text { what: "invalid store directory" })?;
        let mut cfg = plain_place::config(dir, settings, facts, alloc);
        cfg.liveness = liveness;
        let lent = plain_place::open_par_at(
            driver,
            Some(&self.store_root),
            cfg,
            alloc,
            &blaze_cas::plain::Serial,
        )?;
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
pub(crate) fn old_home(
    home: &Home,
    root: &std::path::Path,
    checkout: &str,
    lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
    err: &mut dyn std::io::Write,
) -> Result<u32, CliError> {
    let mut checkout_root = std::string::String::with_capacity(OLD_CHECKOUT_LOOKED.len() + 16);
    checkout_root.push_str(OLD_CHECKOUT_LOOKED);
    let look = ContentId::of("blaze-cli old packs look", checkout.as_bytes());
    let mut digits = [0u8; 16];
    let digits = const_hex::encode_to_str(&look.0[..8], &mut digits)
        .map_err(|_| CliError::Text { what: "old checkout root id exceeds its hex buffer" })?;
    checkout_root.push_str(digits);
    let mut found = 0u32;
    let mut items: std::vec::Vec<std::string::String> = std::vec::Vec::new();
    if !lent.has_root(OLD_HOME_LOOKED) {
        for folder in OLD_HOME {
            match std::fs::symlink_metadata(home.dir.join(folder)) {
                Ok(_) => {
                    items.push(std::format!("~/.blaze/{folder}"));
                    found += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(CliError::Store(StoreFailure::Look { folder, error })),
            }
        }
        lent.root(OLD_HOME_LOOKED, &[])
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
    }
    if !lent.has_root(&checkout_root) {
        for old in OLD_CHECKOUT {
            match std::fs::symlink_metadata(root.join(old)) {
                Ok(_) => {
                    items.push(std::string::String::from(old));
                    found += 1;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(CliError::Store(StoreFailure::Look { folder: old, error }));
                }
            }
        }
        lent.root(&checkout_root, &[])
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
    }
    if !items.is_empty() {
        let noun = if items.len() == 1 { "folder" } else { "folders" };
        let headline = std::format!("{} old store {noun} unused by this blaze", items.len());
        let rows: std::vec::Vec<(&str, &str)> =
            items.iter().map(|p| (p.as_str(), "unused")).collect();
        let rendered = blaze_report::ui::Theme::PLAIN.notice_group(
            "note",
            blaze_report::palette::Token::Warning,
            &headline,
            &rows,
            Some("delete when no older blaze needs them; records are rebuilt in the active store"),
        );
        for line in rendered.lines() {
            writeln!(err, "{line}").map_err(CliError::Out)?;
        }
    }
    Ok(found)
}

/// Where records go (drive.md): the one seam where the choice is made (rule 78). The
/// command's is [`ToolchainCrates`].
pub(crate) trait Sharing {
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
pub(crate) struct ToolchainCrates {
    /// Sorted, without repeats.
    subjects: std::vec::Vec<ContentId>,
}

impl ToolchainCrates {
    pub(crate) fn new() -> ToolchainCrates {
        ToolchainCrates { subjects: std::vec::Vec::new() }
    }
}

impl Sharing for ToolchainCrates {
    fn add_public(&mut self, subjects: &[ContentId]) {
        self.subjects.extend_from_slice(subjects);
        self.subjects.sort_unstable();
        self.subjects.dedup();
    }

    fn all_names_public(&self, parts: &[&[u8]]) -> bool {
        let public = |name: Name| {
            matches!(
                name.kind,
                Kind::CrateScope | Kind::Script | Kind::ImplBucket | Kind::Signature
            ) && self.subjects.binary_search(&name.subject).is_ok()
        };
        // One record whole, or a whole record's head and payload (engine_store.rs `put_all`);
        // anything else is not a drive record.
        let opened = match parts {
            [bytes] => blaze_drive::record::open(bytes),
            [head, payload] => blaze_drive::record::open_parts(head, payload),
            [] | [_, _, _, ..] => return false,
        };
        match opened {
            // A cell read names its record as a whole read does, so both must be public.
            Ok(Stored::Whole(view)) => {
                public(view.name)
                    && view.reads().all(|(name, _)| public(name))
                    && view.cells().all(|read| public(read.name))
            }
            Ok(Stored::Shape(view)) => {
                public(view.name)
                    && view.names().all(public)
                    && view.cells().all(|(name, _)| public(name))
            }
            // Not a drive record (a certificate, a root, a page): this machine's.
            Err(_) => false,
        }
    }
}

/// The command's store: the plain store's handle, where records go, and a named origin.
pub(crate) struct CommandStore<'m, 'r, S: Sharing = ToolchainCrates> {
    place: PlainPlace<'m>,
    sharing: S,
    /// The toolchain's crates by their `CrateScope` subjects, sorted ([`Store::toolchain_crates`]):
    /// their records go under the toolchain's root ([`CommandStore::keep_toolchain`]).
    toolchain: Vec<ContentId>,
    /// The records of the toolchain alone this command read or put ([`Store::keep_with_toolchain`]),
    /// in the store's allocator: named by the toolchain's root at the answer's save.
    toolchain_records: Vec<Key>,
    mapped_all: bool,
    /// The open's time, for the profile and `--stats`.
    open_ns: u64,
    _command: core::marker::PhantomData<&'r ()>,
}

impl<'m, 'r> CommandStore<'m, 'r, ToolchainCrates> {
    /// The handle over `lent`, opened in `open_ns`. Past
    /// the bound blaze-cas's tiered merge keeps after a cleanup (`Lent::named_most`: 49 a
    /// namespace) segments named, one line says compaction is behind (a crashed command's
    /// commits, or a trusted writer's namespaces waiting for their slices).
    #[expect(
        clippy::too_many_arguments,
        reason = "the store's edge: each argument one handle or fact of it"
    )]
    pub(crate) fn new(
        lent: &'m Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
        public_writer: bool,
        open_ns: u64,
    ) -> Result<CommandStore<'m, 'r>, CliError> {
        let (_, named) = lent.mapped_of_named();
        let most = lent.named_most();
        if named > most {
            use std::io::Write;
            writeln!(std::io::stderr().lock(), "blaze: the store under the home's .blaze/{} names {named} segments, past {most}: its compaction is behind", plain_place::STORE_DIR).map_err(CliError::Out)?;
        }
        // A trusted builder's blaze writes the public class `PUBLIC` whoever calls ([`TRUSTED_BUILDER`]).
        let _unused = *lent.alloc();
        Ok(CommandStore {
            place: PlainPlace::new(lent, public_writer || TRUSTED_BUILDER),
            sharing: ToolchainCrates::new(),
            toolchain: { Vec::new() },
            toolchain_records: { Vec::new() },
            mapped_all: false,
            open_ns,
            _command: core::marker::PhantomData,
        })
    }
}

/// The command's store: the plain store on the world's lent driver.
pub(crate) type CommandLent = Lent<blaze_cas::storage::StoreIo, StoreAlloc>;

/// The one store as the command's function holds it, from before the request to after the
/// answer is printed.
pub(crate) struct Opened {
    pub(crate) home: Home,
    pub(crate) lent: CommandLent,
    /// Per-install 32-byte `0600` secret loaded once from `<BLAZE_HOME>/env-secret` (issue #1623).
    pub(crate) env_secret: env_secret::EnvSecret,
    /// The open's nanoseconds (the profile's `store open` line).
    pub(crate) open_ns: u64,
}

/// The one store a user, opened as a command opens it (drive.md, "The store under the
/// command"): the home from `HOME` (none: the typed refusal), the boot fact (none: one line,
/// and every segment of an earlier command is checked once), the nonce from the granted `Rng`;
/// the open maps nothing; the store lives in `heap`, the process's heap `main` was handed. Then
/// the old forms are reported once ([`old_home`]).
#[expect(
    clippy::too_many_arguments,
    reason = "the store's edge: each argument one handle or fact of it"
)]
pub(crate) fn open_for_command(
    home_root: Option<HomeRoot<'_>>,
    max_store_bytes: Option<u64>,
    checkout_root: &std::path::Path,
    checkout: &str,
    err: &mut dyn std::io::Write,
) -> Result<Opened, CliError> {
    let began = std::time::Instant::now();
    let mut home = Home::of(home_root)?;
    let env_secret = home.load_env_secret()?;
    home.bg_gc = crate::gc::BgGc::detached(home_root, max_store_bytes);
    let boot = boot_or_said(err)?;
    let nonce = nonce().map_err(CliError::Fs)?;
    // A trusted builder's store may name the public namespace ([`TRUSTED_BUILDER`]); a
    // developer's only its own. Budget defaults to 32 GiB unless overridden via env.
    let settings =
        Settings { max_store_bytes, trusted_writer: TRUSTED_BUILDER, ..Settings::default() };
    // Publish a live-process session lease BEFORE opening the store so any concurrent background
    // GC sees our open timestamp and never unlinks segments or freshly written records mid-run.
    let opened_ns = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64;
    home.acquire_session_lease(std::process::id(), nonce, opened_ns)?;
    let lent = home.open_store_par(&settings, Facts { boot, nonce }, std::alloc::Global)?;
    lent.set_pid(std::process::id());
    lent.set_session_pinned(true);
    let open_ns = began.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
    old_home(&home, checkout_root, checkout, &lent, err)?;
    // Stores of other forms beside this blaze's (D160): said once, never read.
    plain_place::forms::note_once(&home.dir, &lent, err)?;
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
pub(crate) fn boot_or_said(said: &mut dyn std::io::Write) -> Result<Option<u64>, CliError> {
    match blaze_core::boot::system() {
        Ok(boot) => Ok(Some(boot_fact(&boot))),
        Err(why) => {
            writeln!(
                said,
                "blaze: no boot fact ({why}): each segment an earlier command wrote is checked once"
            )
            .map_err(CliError::Out)?;
            Ok(None)
        }
    }
}

/// How [`after_answer_printed_with`] disposes of the closed store once commits and lease release
/// are complete.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StoreTeardown {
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
pub(crate) enum CertificateRenewals {
    Check { names: std::vec::Vec<String>, toolchain: blaze_toolchain::ToolchainId },
    PinnedJit { cert: ContentId },
}

pub(crate) struct StoreExit {
    pub(crate) stats: bool,
    pub(crate) teardown: StoreTeardown,
    pub(crate) renewals: Option<CertificateRenewals>,
}

/// Closing queues any owed lease release before testing for work. A store handed
/// to Standing keeps its lease until a real commit, then needs it rearmed.
pub(crate) enum AnswerDisposition {
    Close { inline_gc: bool },
    Reuse,
}

pub(crate) fn commit_answer(
    lent: &CommandLent,
    renewals: Option<CertificateRenewals>,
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
            for (name, life) in
                answer.chain(core::iter::once((toolchain.as_str(), roots::TOOLCHAIN_LIFE_NS)))
            {
                match lent.renew_root(name, life) {
                    Renewed::Extended(_) => publish = true,
                    // Fresh carries an EnsureFresh dependency on any later
                    // flip. Missing includes expired and explicitly unset roots.
                    Renewed::Fresh(_) | Renewed::Missing => {}
                }
            }
        }
        Some(CertificateRenewals::PinnedJit { cert }) => {
            publish |= crate::engine_check::renew_jit_cert_roots(lent, cert).extended;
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
            put: roots::PutLine {
                before_answer: lent.put_tally(),
                after_answer: blaze_cas::plain::PutTally::default(),
            },
        };
        return Ok(plain_place::AfterAnswer { cleanup, ..plain_place::AfterAnswer::default() });
    }

    let slices = if matches!(disposition, AnswerDisposition::Close { inline_gc: true })
        && lent.needs_housekeeping(lent.wall_ns())
    {
        AFTER_ANSWER_SLICES
    } else {
        0
    };
    let after = plain_place::after_answer(lent, slices)?;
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
pub(crate) fn after_answer_printed(
    lent: CommandLent,
    home: &Home,
    stats: bool,
    err: &mut dyn std::io::Write,
) -> Result<roots::CleanupLine, CliError> {
    after_answer_printed_with(
        lent,
        home,
        StoreExit { stats, teardown: StoreTeardown::Drop, renewals: None },
        err,
    )
}

/// [`after_answer_printed`] with an explicit [`StoreTeardown`] policy.
pub(crate) fn after_answer_printed_with(
    lent: CommandLent,
    home: &Home,
    StoreExit { stats, teardown, renewals }: StoreExit,
    err: &mut dyn std::io::Write,
) -> Result<roots::CleanupLine, CliError> {
    let answered = std::time::Instant::now();
    let bg_detached = home.bg_gc.is_detached();
    let forget_for_exit = !cfg!(test) && teardown == StoreTeardown::ForgetForExit;
    let after =
        commit_answer(&lent, renewals, AnswerDisposition::Close { inline_gc: !bg_detached })?;
    let commit_ns = answered.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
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
    home.release_session_lease();
    if spawn_bg {
        let _ = home.bg_gc.spawn(home.dir(), err);
    } else if !bg_detached {
        #[cfg(target_os = "macos")]
        let _sweep_qos = match plain_place::AFTER_ANSWER_QOS {
            plain_place::AfterAnswerQos::Scoped => Some(
                crate::qos::Lowered::at_most(crate::qos::AFTER_ANSWER).map_err(PlaceError::Qos)?,
            ),
            plain_place::AfterAnswerQos::AsCalled => None,
        };
        let now_ns = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        crate::clean::sweep_other_forms(&home.dir, now_ns, err)?;
    }
    if stats {
        writeln!(
            err,
            "blaze: store after the answer: commit {} segments, sealed {}, slices {}, {:.3} ms; answer's last byte to exit {:.3} ms",
            after.segments_written,
            after.sealed,
            after.compaction_slices,
            crate::metric(commit_ns) / 1e6,
            crate::metric(answered.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64) / 1e6,
        ).map_err(CliError::Out)?;
        // The cleanup the commit named (store/roots.rs `CleanupLine`), whole.
        writeln!(err, "{}", after.cleanup).map_err(CliError::Out)?;
    }
    Ok(after.cleanup)
}

/// An unpredictable segment nonce, distinct across independent processes.
pub(crate) fn nonce() -> Result<u64, std::io::Error> {
    use rand::TryRng;
    rand::rngs::SysRng.try_next_u64().map_err(std::io::Error::other)
}

#[cfg(test)]
mod nonce_tests {
    #[test]
    fn a_nonce_is_replayed_by_its_seed_and_differs_between_opens() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..64 {
            assert!(
                seen.insert(super::nonce().expect("OS nonce")),
                "two independent opens received the same nonce"
            );
        }
    }
}

impl<'m, 'r, S: Sharing> CommandStore<'m, 'r, S> {
    /// Publish this request's head independently of any older equal record, so a phase flip
    /// can adopt a concurrent GC manifest while Bodies still reads the head by its overlay key.
    pub(crate) fn put_head_parts(&mut self, key: Key, parts: &[&[u8]]) -> Result<(), CliError> {
        self.stage_drive_parts(key, parts, true)
    }

    fn stage_drive_parts(
        &mut self,
        key: Key,
        parts: &[&[u8]],
        refresh: bool,
    ) -> Result<(), CliError> {
        let public = self.place.is_public_writer() && self.sharing.all_names_public(parts);
        let par = CxPar::new();
        match self.place.stage_drive_parts(key, public, parts, &par, refresh) {
            Ok(()) => Ok(()),
            Err(PlaceError::Lent(lent @ blaze_cas::plain::LentError::TwoValues { .. })) => {
                let held = self.place.get(key)?;
                // A refusal alone joins the parts, to name the first differing byte.
                let _unused = *self.place.lent().alloc();
                let mut bytes = Vec::new();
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
    pub(crate) fn named(&self, name: &str) -> Result<Option<&'m [u8]>, CliError> {
        Ok(self.place.root(name)?.map(|held| held.bytes))
    }

    /// A phase boundary (`PlainPlace::checkpoint`): due puts are written to command-private
    /// mapped segments, freeing arena chunks no get lent from. `COMMIT_BYTES` (32 MiB) and
    /// `CHECKPOINT_AGE_NS` bound staging under `InArena`; `AfterCommit` stages every boundary.
    /// The staged segments and remaining payloads are published by the commit after the answer.
    #[cfg(test)]
    pub(crate) fn commit_puts(&mut self) -> Result<(), CliError> {
        self.place.checkpoint()?;
        Ok(())
    }

    /// Parallel phase checkpoint with the same command-private staging as [`Self::commit_puts`].
    pub(crate) fn commit_puts_par(&mut self) -> Result<(), CliError> {
        let par = CxPar::new();
        self.place.checkpoint_par(&par)?;
        Ok(())
    }

    #[cfg(test)]
    /// Stages due puts at a stage boundary in command-private mapped segments, using the
    /// 32 MiB stage watermark or checkpoint age; publication follows the answer.
    pub(crate) fn flush_puts(&mut self) -> Result<(), CliError> {
        self.place.flush_puts()?;
        Ok(())
    }

    /// Parallel stage-boundary staging with the same policy as [`Self::flush_puts`].
    pub(crate) fn flush_puts_par(&mut self) -> Result<(), CliError> {
        let par = CxPar::new();
        self.place.flush_puts_par(&par)?;
        Ok(())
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
    pub(crate) fn snapshot_in(&self) -> Result<Snapshot<StoreAlloc>, CliError> {
        Ok(self.place.snapshot_in()?)
    }

    /// Lazy on-demand `Send + Sync` snapshot for CLI/JIT startup paths (`open_pinned_standing`,
    /// `check_for_start`): maps 0 extra segments upfront on native OS drivers.
    pub(crate) fn lazy_snapshot_in(&self) -> Result<Snapshot<StoreAlloc>, CliError> {
        Ok(self.place.lazy_snapshot_in()?)
    }

    /// Keeps `keys` under the root `name` from the commit after the answer on: the engine's
    /// stored answer, its sealed pointer first, then the answer's root and pages
    /// (engine_answer.rs; the order simulated in blaze-engine pages_sim.rs).
    pub(crate) fn pin(&mut self, name: &str, keys: &[Key]) -> Result<(), CliError> {
        self.place.pin(name, keys)?;
        Ok(())
    }

    /// The toolchain's records this command's answer names, `records` (std's names records and
    /// the like: their `CrateScope` subjects were told public by the names step,
    /// [`Store::public_crates`]) and those filed beside them, kept under the toolchain's root
    /// for every checkout on `toolchain` (store/roots.rs `keep_toolchain`), renewed by every
    /// command that answers with them.
    pub(crate) fn keep_toolchain(
        &mut self,
        toolchain: blaze_toolchain::ToolchainId,
        records: &[Key],
    ) -> Result<(), CliError> {
        let _unused = *self.place.lent().alloc();
        let mut made = { Vec::with_capacity(records.len() + self.toolchain_records.len()) };
        made.extend(records.iter().map(|key| blaze_cas::Key(key.0)));
        // The records of the toolchain alone this command read or put (`keep_with_toolchain`):
        // sorted and once each, so an equal set is an equal index (rule 25).
        let mut alone = { Vec::with_capacity(self.toolchain_records.len()) };
        alone.extend(self.toolchain_records.as_slice().iter().map(|key| blaze_cas::Key(key.0)));
        alone.as_mut_slice().sort_unstable();
        alone.dedup();
        made.extend_from_slice(alone.as_slice());
        let mut beside = Vec::new();
        for record in records {
            if let Some(index) = self.place.beside(*record)? {
                beside.push(index);
            }
        }
        roots::keep_toolchain(self.place.lent(), toolchain, made.as_slice(), beside.as_slice())
            .map_err(|why| CliError::Store(StoreFailure::Root(why)))?;
        Ok(())
    }

    /// A certified answer's roots renewed: each of `answer` (the answer's root and its
    /// `.pages`, the dependency heads') for blaze-cas `ROOT_LIFE_NS`, and the toolchain's
    /// root for its own life, naming what they named (plain_place.rs `renew`): the request
    /// read through them and wrote nothing, and a root a command reaches is renewed.
    pub(crate) fn renew(
        &mut self,
        answer: &[&str],
        toolchain: blaze_toolchain::ToolchainId,
    ) -> Result<(), CliError> {
        for name in answer {
            self.place.renew(name, blaze_cas::plain::ROOT_LIFE_NS)?;
        }
        self.place
            .renew(roots::RootName::toolchain(toolchain).as_str(), roots::TOOLCHAIN_LIFE_NS)?;
        Ok(())
    }

    /// Renews a single named root for `ROOT_LIFE_NS`, returning `true` if the root was live.
    pub(crate) fn renew_one(&mut self, name: &str) -> Result<bool, CliError> {
        Ok(self.place.renew(name, blaze_cas::plain::ROOT_LIFE_NS)?)
    }

    /// Extents have their own payload flip. Drain previously staged segments
    /// under the command lease first, leaving all root edits pending.
    pub(crate) fn admit_extent(&mut self, spec: ExtentSpec, bytes: &[u8]) -> Result<Key, CliError> {
        let lent = self.place.lent();
        if lent.staged_segments_len() != 0 {
            lent.flush_payloads_par(&CxPar::new()).map_err(PlaceError::Lent)?;
        }
        let admitted = lent
            .admit_extent(blaze_cas::plain::Namespace::LOCAL, spec, bytes)
            .map_err(|why| CliError::Store(StoreFailure::Extent { logical: spec.logical, why }))?;
        Ok(Key(admitted.key().0))
    }

    /// Puts a record that is always `LOCAL` (answer pages, producer header shards, printed lines,
    /// sealed pointers, bases), skipping [`Sharing::all_names_public`] drive-record parsing.
    pub(crate) fn put_local(&mut self, key: Key, bytes: &[u8]) -> Result<(), CliError> {
        let par = CxPar::new();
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
    pub(crate) fn is_toolchain(&self, name: Name) -> bool {
        matches!(name.kind, Kind::CrateScope | Kind::ImplBucket | Kind::Signature)
            && self.toolchain.as_slice().binary_search(&name.subject).is_ok()
    }
}

impl<'m, S: Sharing> Store<'m> for CommandStore<'m, '_, S> {
    #[cfg(test)]
    fn commit_for_body_reads(&mut self) -> Result<SharedSnapshot, CliError> {
        self.commit_puts()?;
        self.snapshot()?.ok_or_else(|| CliError::Text {
            what: "the committed body round has no store snapshot",
        })
    }

    fn snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        let inner = self.place.snapshot_in()?;
        Ok(Some(Arc::new(StoreSnapshot::new(inner))))
    }

    fn lazy_snapshot(&self) -> Result<Option<SharedSnapshot>, CliError> {
        let inner = self.place.lazy_snapshot_in()?;
        Ok(Some(Arc::new(StoreSnapshot::new(inner))))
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
        ({ self.toolchain_records.try_reserve(1) }).map_err(|_| {
            CliError::EngineCheck(crate::engine_check::EngineCheckError::Grow {
                what: "the store's records of the toolchain alone",
                had,
            })
        })?;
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

    fn get(&mut self, key: Key) -> Result<Option<Held<'m>>, CliError> {
        Ok(self.place.get(key)?)
    }

    fn get_committed(&mut self, key: Key) -> Result<Committed<'m>, CliError> {
        Ok(self.place.get_committed(key)?)
    }

    fn contains(&mut self, key: Key) -> Result<bool, CliError> {
        Ok(self.place.contains(key)?)
    }

    fn commits(&self) -> u32 {
        self.place.commits()
    }

    fn get_into(&mut self, key: Key, into: &mut std::vec::Vec<u8>) -> Result<bool, CliError> {
        let Some(()) = self.place.with_bytes(key, |bytes| into.extend_from_slice(bytes))? else {
            return Ok(false);
        };
        Ok(true)
    }

    fn put(&mut self, key: Key, bytes: &[u8]) -> Result<(), CliError> {
        self.put_parts(key, &[bytes])
    }

    fn put_local_batch_with_crc(
        &mut self,
        items: &[(Key, blaze_keyed::kind::Tag, &[u8], u32)],
    ) -> Result<(), CliError> {
        if items.is_empty() {
            return Ok(());
        }
        if self.place.is_public_writer() {
            for &(key, _tag, bytes, _crc) in items {
                self.put(key, bytes)?;
            }
            return Ok(());
        }
        let par = CxPar::new();
        let _unused = *self.place.lent().alloc();
        let mut batch = { Vec::with_capacity(items.len()) };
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

    fn put_parts(&mut self, key: Key, parts: &[&[u8]]) -> Result<(), CliError> {
        self.stage_drive_parts(key, parts, false)
    }

    fn put_record(
        &mut self,
        key: Key,
        tag: blaze_keyed::kind::Tag,
        owner: &[&[u8]],
        bytes: &[u8],
    ) -> Result<blaze_keyed::store::Put, CliError> {
        let public = self.place.is_public_writer() && self.sharing.all_names_public(owner);
        let par = CxPar::new();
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

    fn index_beside(&mut self, owner: Key, keys: &[Key]) -> Result<(), CliError> {
        self.place.index_beside(owner, keys)?;
        Ok(())
    }

    fn map_all_for_maintenance(&mut self) -> Result<(), CliError> {
        if !self.mapped_all {
            let par = CxPar::new();
            self.place.map_all_par_for_maintenance(&par)?;
            self.mapped_all = true;
        }
        Ok(())
    }

    fn after_answer(&mut self, profile: &mut Profile) -> Result<(), CliError> {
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

/// The old home's report and the no-home refusal, on a native temporary home.
#[cfg(test)]
#[path = "store/old_home_tests.rs"]
mod old_home_tests;

/// A natively run build script's record and its reader stay `LOCAL` (D115; the scripts lane's).
#[cfg(test)]
#[path = "store/sharing_tests.rs"]
mod sharing_tests;

/// A snapshot taken after a phase's commit, read from eight threads, byte-equal to `Store::get`.
#[cfg(test)]
#[path = "store/snapshot_tests.rs"]
mod snapshot_tests;

#[cfg(test)]
mod native_store_tests {
    use super::{CommandStore, ContentId, CxPar, Facts, Home, HomeRoot, Key, Settings, Store};
    use blaze_cas::plain::{Par as _, Serial};

    #[test]
    fn parallel_chunks_match_serial_and_preserve_order() {
        let alloc = std::alloc::Global;
        let one = CxPar::with_workers(core::num::NonZeroU32::MIN);
        let many = CxPar::with_workers(core::num::NonZeroU32::new(4).unwrap());
        let want = Serial.map_range(137, 9, alloc, |lo, hi| (lo, hi));
        assert_eq!(one.map_range(137, 9, alloc, |lo, hi| (lo, hi)).as_slice(), want.as_slice());
        assert_eq!(many.map_range(137, 9, alloc, |lo, hi| (lo, hi)).as_slice(), want.as_slice());
        assert!(many.map_range(0, 8, alloc, |lo, hi| (lo, hi)).is_empty());
        let mut expected = [0usize; 137];
        let mut got = expected;
        let fill = |start: usize, chunk: &mut [usize]| {
            for (i, slot) in chunk.iter_mut().enumerate() {
                *slot = (start + i) * 17 + 3;
            }
        };
        Serial.for_each_mut_chunks(&mut expected, 11, fill);
        many.for_each_mut_chunks(&mut got, 11, fill);
        assert_eq!(got, expected);
    }

    #[test]
    fn snapshot_counts_expansion_demands_without_counting_regular_reads() {
        let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("temporary home");
        let home =
            Home::of(Some(HomeRoot::UserHome(temp.path().to_str().expect("UTF-8 temp path"))))
                .expect("home");
        let lent = home
            .open_store_par(
                &Settings::default(),
                Facts { boot: Some(1), nonce: 91 },
                std::alloc::Global,
            )
            .expect("store");
        let key = Key(ContentId::of("snapshot demand key", b"v1"));
        let mut store = CommandStore::new(&lent, false, 0).expect("command store");
        store.put(key, b"payload").expect("put");
        store.commit_puts().expect("checkpoint");
        let snap = store.snapshot().expect("snapshot").expect("some snapshot");
        assert_eq!(snap.get(key).expect("regular read"), Some(&b"payload"[..]));
        assert_eq!(snap.expansion_demands(), 0);
        assert_eq!(snap.expansion_get(key).expect("expansion read"), Some(&b"payload"[..]));
        assert_eq!(snap.expansion_demands(), 1);
    }
}

#[cfg(test)]
#[path = "store/after_answer_commit_tests.rs"]
mod after_answer_commit_tests;

#[cfg(test)]
#[path = "store/reach_tests.rs"]
mod reach_tests;
