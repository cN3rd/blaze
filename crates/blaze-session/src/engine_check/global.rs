//! Closed dependency heads. The set of heads demanded from a crate is not an input to
//! its unit key. A shared directory selects an immutable, content-bound generation for each unit, so
//! two workspaces asking for different subsets can never put unequal bytes at one key.
//! A reader retains its generation even if another command extends the unit meanwhile.

use blaze_build::compiled_world::{
    CrateApiSummary, CrateShardSplit, DependencyHeads, DependencyHeadsError, GlobalShardKey,
    LocalShardId, MountedItemRef, SealedShardBuf, SealedShardView, ShardError, ShardItem,
    ShardMountSet, ShardVisibility, VisibleShardItem, item_key_from_content_id,
};
use blaze_cas::plain::{ExtentFamily, ExtentLend, ExtentSpec, Lent, Snapshot};

use blaze_drive::{Key, Tool};
use blaze_ids::extent::{ExtentRef, STORE_EXTENT_ALIGNMENT};
use blaze_ids::{ContentId, Hasher};
use blaze_keyed::kind::ReservedTag;
use blaze_ladder::front2::tables::head::{FrozenHead, WANT_BYTES, want_bytes};
use blaze_run::guarded::GuardedVec;
use blaze_scope::public_api::PublicApiSlice;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::CliError;
use crate::engine_seeds::{CrateAt, dependency_key};
use crate::store::{CommandLent, CommandStore, PlaceError, Sharing, Store as _, StoreAlloc};

pub(crate) const GLOBAL_SHARDS_DIR_ROOT: &str = "global-shards.dir.v1";
// CAS roots sort and deduplicate keys. Keep the directory pointer a singleton and
// its opaque children in a companion GC pin. Readers never resolve the GC pin.
// CAS fate_head groups dot-suffix roots for both expiry and budget eviction.
const SHARD_DATA: &str = "global-shards.dir.v1.data";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlobalShardSeed {
    pub(crate) source_content_hash: ContentId,
    pub(crate) target_triple_hash: ContentId,
    pub(crate) cfg_hash: ContentId,
    pub(crate) features_hash: ContentId,
    pub(crate) semantic_producer_id: ContentId,
}

impl GlobalShardSeed {
    fn closed(krate: &CrateAt, names: Key, target: ContentId, tool: Tool) -> Self {
        Self::from_inputs(krate.key.0, names, target, tool)
    }

    pub(crate) fn from_inputs(key: ContentId, names: Key, target: ContentId, tool: Tool) -> Self {
        // CrateAt exposes cfg and features only through the combined unit key.
        // Bind that whole key, the Names generation and the full producer before
        // projecting any field into the narrower GlobalShardKey ABI.
        Self {
            source_content_hash: Hasher::new("blaze closed shard inputs 1")
                .id(&key)
                .id(&names.0)
                .finish(),
            target_triple_hash: target,
            cfg_hash: key,
            features_hash: ContentId::of("blaze closed feature selection 1", &key.0),
            semantic_producer_id: tool.0,
        }
    }

    pub(crate) fn into_key(self) -> GlobalShardKey {
        let selection = Hasher::new("blaze global shard cfg and features 1")
            .id(&self.cfg_hash)
            .id(&self.features_hash)
            .finish();
        GlobalShardKey {
            source_content_hash: Hasher::new("blaze closed shard identity 1")
                .id(&self.source_content_hash)
                .id(&self.target_triple_hash)
                .id(&selection)
                .id(&self.semantic_producer_id)
                .finish(),
            target_triple_hash: self.target_triple_hash.fingerprint().0,
            cfg_hash: selection.fingerprint().0,
            semantic_producer_id: self.semantic_producer_id.fingerprint().0,
        }
    }
}

fn generation(identity: ContentId, bytes: &[u8]) -> Key {
    Key(Hasher::new("blaze closed dependency generation 1").id(&identity).update(bytes).finish())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShardSlot {
    Record(Key),
    Extent(Key),
}

impl ShardSlot {
    fn key(self) -> Key {
        match self {
            Self::Record(key) | Self::Extent(key) => key,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Entry {
    identity: ContentId,
    slot: ShardSlot,
    generation: Key,
    toolchain: bool,
}

type Directory = std::vec::Vec<Entry>;
const MAGIC: &[u8; 6] = b"BZGD01";
const ROW: usize = 98;

pub(crate) fn is_directory(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

fn encode(entries: &[Entry]) -> Result<std::vec::Vec<u8>, &'static str> {
    let mut out = std::vec::Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(
        &u32::try_from(entries.len()).map_err(|_| "too many global shards")?.to_le_bytes(),
    );
    for entry in entries {
        out.extend_from_slice(&entry.identity.0);
        out.push(match entry.slot {
            ShardSlot::Record(_) => 0,
            ShardSlot::Extent(_) => 1,
        });
        out.extend_from_slice(&entry.slot.key().0.0);
        out.extend_from_slice(&entry.generation.0.0);
        out.push(u8::from(entry.toolchain));
    }
    Ok(out)
}

fn decode(bytes: &[u8]) -> Result<Directory, &'static str> {
    if bytes.len() < 12 {
        return Err("short global shard directory");
    }
    let (header, body) = bytes.split_at(12);
    if !is_directory(header) || header[6..8] != 1u16.to_le_bytes() {
        return Err("unknown global shard directory format");
    }
    let count =
        u32::from_le_bytes(header[8..].try_into().map_err(|_| "invalid global shard count")?);
    let rows = body.chunks_exact(ROW);
    if !rows.remainder().is_empty() || u32::try_from(rows.len()) != Ok(count) {
        return Err("wrong global shard directory length");
    }
    let mut entries = Directory::new();
    entries.try_reserve_exact(rows.len()).map_err(|_| "cannot allocate global shard directory")?;
    for row in rows {
        let identity =
            ContentId(row[..32].try_into().map_err(|_| "invalid global shard identity")?);
        if matches!(entries.last(), Some(last) if last.identity >= identity) {
            return Err("unordered or duplicate global shard identity");
        }
        let key = pointer(&row[33..65])?;
        let generation = pointer(&row[65..97])?;
        let slot = match row[32] {
            0 if key == generation => ShardSlot::Record(key),
            1 => ShardSlot::Extent(key),
            _ => return Err("invalid global shard slot or record generation"),
        };
        let toolchain = match row[97] {
            0 => false,
            1 => true,
            _ => return Err("invalid global shard toolchain flag"),
        };
        entries.push(Entry { identity, slot, generation, toolchain });
    }
    Ok(entries)
}

fn merge(entries: &mut Directory, updates: impl IntoIterator<Item = Entry>) {
    let mut by_id = std::collections::BTreeMap::new();
    for entry in entries.drain(..).chain(updates) {
        by_id.insert(entry.identity, entry);
    }
    entries.extend(by_id.into_values());
}

fn directory_key(bytes: &[u8]) -> Key {
    Key(ContentId::of("blaze global shard directory 1", bytes))
}

fn pointer(root: &[u8]) -> Result<Key, &'static str> {
    Ok(Key(ContentId(root.try_into().map_err(|_| "expected exactly one global directory key")?)))
}

fn checked_directory(key: Key, bytes: &[u8]) -> Result<Directory, &'static str> {
    if directory_key(bytes) != key {
        return Err("global shard directory digest mismatch");
    }
    decode(bytes)
}

fn invalid(what: &'static str) -> CliError {
    CliError::Text { what }
}

/// The portable shard interface returns static diagnostics shared with the
/// sysroot transport. Count the underlying failure at the translation site.
#[track_caller]
fn shard_refusal<E: core::fmt::Display>(error: E, what: &'static str) -> &'static str {
    drop(error);
    what
}

fn schema(family: ExtentFamily) -> ContentId {
    ContentId::of("blaze closed shard extent schema 1", &[family.tag()])
}

pub(crate) fn is_shard_extent(spec: ExtentSpec) -> bool {
    matches!(spec.family, ExtentFamily::PrivShard | ExtentFamily::ApiShard)
        && spec.schema == schema(spec.family)
}

fn shard_spec(family: ExtentFamily, logical: ContentId, bytes: &[u8]) -> ExtentSpec {
    ExtentSpec {
        family,
        logical,
        schema: schema(family),
        extent: ExtentRef::new(family.kind(), STORE_EXTENT_ALIGNMENT, bytes),
    }
}

fn sealed_shard_extent_spec(identity: ContentId, bytes: &[u8]) -> ExtentSpec {
    shard_spec(ExtentFamily::PrivShard, identity, bytes)
}

fn verify_extent(
    extent: &ExtentLend<'_>,
    family: ExtentFamily,
    logical: ContentId,
    key: Key,
) -> Result<(), &'static str> {
    if extent.spec.family != family
        || !is_shard_extent(extent.spec)
        || extent.spec.logical != logical
        || extent.spec.key().map_err(|error| shard_refusal(error, "invalid shard extent spec"))?.0
            != key.0
        || extent.file_offset % STORE_EXTENT_ALIGNMENT != 0
        || !extent.verify_bytes()
    {
        return Err("global shard extent contract or digest mismatch");
    }
    Ok(())
}

const NAMES_SHARD_ROW_DOMAIN: &str = "blaze Names shard row 1";

fn exports_row() -> ContentId {
    ContentId::of(NAMES_SHARD_ROW_DOMAIN, b"public BZCS")
}

fn generation_row() -> ContentId {
    ContentId::of(NAMES_SHARD_ROW_DOMAIN, b"private generation")
}

fn public_exports(bytes: &[u8]) -> Result<PublicApiSlice<'_>, &'static str> {
    let api =
        PublicApiSlice::read(bytes).map_err(|_| "invalid public BZCS in a Names API shard")?;
    if blaze_scope::crate_scope::is_error_record(bytes) {
        return Err("a failed Names record cannot supply an API shard");
    }
    Ok(api)
}

/// Only the private row depends on the generation key covering the full Names head and payload.
pub(crate) fn split_names_api(
    exports: &[u8],
    generation: Key,
) -> Result<CrateShardSplit, &'static str> {
    let storage = blaze_scope::resolve::ScopeStorage::default();
    let api = public_exports(blaze_scope::resolve::aligned_ref(exports, &storage))?;
    let rows = [
        VisibleShardItem {
            visibility: ShardVisibility::PublicApi,
            item: ShardItem {
                key: item_key_from_content_id(exports_row()),
                content_hash: api.api_digest().fingerprint().0,
                payload: api.as_bytes(),
            },
        },
        VisibleShardItem {
            visibility: ShardVisibility::PrivateImpl,
            item: ShardItem {
                key: item_key_from_content_id(generation_row()),
                content_hash: generation.0.fingerprint().0,
                payload: &generation.0.0,
            },
        },
    ];
    let split = CrateShardSplit::build_in(&rows, &[])
        .map_err(|_| "could not seal the Names API and implementation shards")?;
    if split.summary.api_digest == split.summary.priv_digest {
        return Err("the Names API and implementation shards have the same digest");
    }
    Ok(split)
}

pub(crate) struct MountedUpstreamApi<'f> {
    pub(crate) summary: CrateApiSummary,
    pub(crate) exports: &'f [u8],
}

pub(crate) fn mount_upstream_api<'a, 's>(
    summary: CrateApiSummary,
    fetch: impl FnOnce(ContentId) -> Option<&'a [u8]>,
    storage: &'s blaze_scope::resolve::ScopeStorage<'_>,
) -> Result<MountedUpstreamApi<'s>, CliError> {
    if summary.api_item_count != 1 || summary.priv_item_count != 1 {
        return Err(CliError::Text {
            what: "expected one public and one private row in the Names shard summary",
        });
    }
    let mut mounts = ShardMountSet::new();
    let mount = mounts.mount_upstream_api(&summary, fetch).map_err(|error| CliError::Text {
        what: match error {
            ShardError::MissingShard(_) => "the Names summary references a missing API shard",
            ShardError::AliasedDigests => {
                "the Names summary aliases its API and implementation shards"
            }
            ShardError::DigestMismatch { .. } => {
                "the upstream API shard digest differs from its Names summary"
            }
            ShardError::Frame(_)
            | ShardError::Magic
            | ShardError::Version(_)
            | ShardError::InvalidPartition { .. }
            | ShardError::WrongShard(_)
            | ShardError::Overflow
            | ShardError::HeaderBounds
            | ShardError::PayloadBounds
            | ShardError::UnsortedKeys
            | ShardError::UnsortedImports
            | ShardError::DuplicateImport
            | ShardError::Checksum
            | ShardError::ApiCountMismatch { .. }
            | ShardError::DuplicateItem(_)
            | ShardError::MissingItem(_)
            | ShardError::MissingUpsert(_)
            | ShardError::InvalidDelta
            | ShardError::DuplicateShard(_)
            | ShardError::TooManyMounts => "invalid upstream Names API shard frame",
        },
    })?;
    let item = mounts.item(MountedItemRef { mount, local: LocalShardId(0) }).ok_or_else(|| {
        CliError::Text { what: "missing BZCS row in the upstream Names API shard" }
    })?;
    // The fetched image can be transient and its row offset need not be 16-aligned.
    let api = public_exports(blaze_scope::resolve::aligned(item.payload, storage))
        .map_err(|what| CliError::Text { what })?;
    if item.key != item_key_from_content_id(exports_row())
        || item.content_hash != api.api_digest().fingerprint().0
    {
        return Err(CliError::Text {
            what: "wrong BZCS row key or public digest in the upstream Names API shard",
        });
    }
    Ok(MountedUpstreamApi { summary, exports: api.as_bytes() })
}

#[derive(Clone)]
pub(crate) struct Globals {
    target: ContentId,
    tool: Tool,

    triple: std::sync::Arc<str>,
    std_cache: Option<std::sync::Arc<StdCache>>,
    units: Arc<BTreeMap<Key, Unit>>,
}

struct StdCache {
    paths: crate::std_image::StdPaths,
    image: Option<crate::std_image::StdImage>,
}

#[derive(Clone)]
struct Unit {
    identity: GlobalShardKey,
    toolchain: bool,
    mounted: Option<Arc<Mounted>>,
}

// Snapshot::get probes the snapshot's segments. Keep the successful projection
// with its owner so looking up a row never needs to probe those segments again.
#[expect(
    unsafe_code,
    reason = "the snapshot pins its immutable mapped bytes for the lifetime of Stored"
)]
mod pinned {
    use super::{
        Arc, CliError, Entry, ExtentFamily, Key, PlaceError, ShardSlot, Snapshot, invalid,
        verify_extent,
    };

    enum Projection {
        Extent(*const [u8]),
        Record(Key),
    }

    pub(super) struct Stored {
        _owner: Arc<Snapshot<std::alloc::Global>>,
        bytes: *const [u8],
    }

    pub(super) fn open(
        mut snap: Snapshot<std::alloc::Global>,
        hits: &[Entry],
    ) -> Result<std::vec::Vec<Stored>, CliError> {
        let mut projections = std::vec::Vec::with_capacity(hits.len());
        for entry in hits {
            let projection = match entry.slot {
                ShardSlot::Extent(key) => {
                    let extent = snap
                        .get_extent(blaze_cas::Key(key.0))
                        .map_err(|error| {
                            invalid(super::shard_refusal(error, "cannot read global shard extent"))
                        })?
                        .ok_or_else(|| invalid("missing global shard extent"))?;
                    verify_extent(&extent, ExtentFamily::PrivShard, entry.identity, key)
                        .map_err(invalid)?;
                    Projection::Extent(core::ptr::from_ref(extent.bytes))
                }
                ShardSlot::Record(key) => Projection::Record(key),
            };
            projections.push(projection);
        }
        let owner = Arc::new(snap);
        projections
            .into_iter()
            .map(|projection| {
                let bytes: *const [u8] = match projection {
                    Projection::Extent(bytes) => bytes,
                    Projection::Record(key) => owner
                        .get(&blaze_cas::Key(key.0))
                        .map_err(PlaceError::Snapshot)?
                        .ok_or_else(|| invalid("missing global shard record"))?,
                };
                Ok(Stored { _owner: owner.clone(), bytes })
            })
            .collect()
    }

    impl Stored {
        pub(super) fn bytes(&self) -> &[u8] {
            // SAFETY: open alone constructs Stored. Both get_extent paths use
            // Listed::lend_extent, slicing Mapping::bytes from a mapped segment
            // or its initialized lazy OnceLock. Mapping owns Arc<Held>: moving
            // Snapshot moves handles only. Both Held::File's mmap and
            // Held::Copied's aligned heap allocation live outside Snapshot.
            // Later &mut Snapshot borrows can update location metadata but
            // never retag, mutate or replace either allocation behind the Arc.
            // Record projections come from get after the snapshot is shared and
            // may also reference its pinned arena. Each pointer preserves the
            // original slice length and provenance, is paired with that very
            // snapshot, and is reborrowed only while its owning Arc lives.
            unsafe { &*self.bytes }
        }
    }

    // SAFETY: Snapshot<Shared> is Send + Sync and the projection only lends
    // shared byte slices. Neither the owner nor the pointer can be replaced.
    unsafe impl Send for Stored where Arc<Snapshot<std::alloc::Global>>: Send + Sync {}
    // SAFETY: concurrent readers borrow the same immutable snapshot bytes.
    unsafe impl Sync for Stored where Arc<Snapshot<std::alloc::Global>>: Send + Sync {}
}

enum Backing {
    Stored(pinned::Stored),
    Mapped(blaze_core::Mapping, core::ops::Range<usize>, ExtentSpec),
    Fresh(SealedShardBuf, ExtentSpec),
}

impl Backing {
    fn bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Stored(stored) => Some(stored.bytes()),
            Self::Fresh(buf, _) => Some(buf.as_bytes()),
            Self::Mapped(mapping, range, _) => mapping.bytes().get(range.clone()),
        }
    }

    fn admission(&self) -> Option<ExtentSpec> {
        match self {
            Self::Stored(_) => None,
            Self::Fresh(_, spec) | Self::Mapped(_, _, spec) => Some(*spec),
        }
    }
}

struct Mounted {
    // Answer and GC pins use the physical address. The portable generation
    // authenticates the inner sealed image independently of CAS placement.
    key: Key,
    generation: Key,
    backing: Backing,
    // Offsets, not references into our own fields. Cloning a worker view only shares the
    // immutable mapping and the already validated dense ranges.
    rows: std::vec::Vec<(Key, core::ops::Range<usize>)>,
}

impl Mounted {
    fn bytes(&self) -> Result<&[u8], CliError> {
        self.backing.bytes().ok_or_else(|| invalid("invalid mounted dependency shard range"))
    }

    fn get(&self, key: Key) -> Option<&[u8]> {
        let Ok(at) =
            self.rows.binary_search_by_key(&item_key_from_content_id(key.0), |(record, _)| {
                item_key_from_content_id(record.0)
            })
        else {
            return None;
        };
        let (record, range) = self.rows.get(at)?;
        if *record != key {
            return None;
        }
        // Both ranges were checked in open against this immutable backing.
        self.backing.bytes()?.get(range.clone())
    }

    fn open(
        key: Key,
        physical: Key,
        backing: Backing,
        names: Key,
        tool: Tool,
        unit: &Unit,
    ) -> Result<Arc<Self>, CliError> {
        let bytes = backing.bytes().ok_or_else(|| invalid("invalid dependency shard range"))?;
        if !matches!(&backing, Backing::Fresh(..))
            && generation(unit.identity.store_id(), bytes) != key
        {
            return Err(invalid(
                "the global shard does not match its closed dependency generation",
            ));
        }
        let mut rows = std::vec::Vec::new();
        check_heads(bytes, Some((names, tool)), Some(&mut rows)).map_err(invalid)?;
        Ok(Arc::new(Self { key: physical, generation: key, backing, rows }))
    }
}

// The portable sysroot directory has no request-specific producer. Even there,
// validate the full frame, canonical wants, one Names key and every payload
// before publication. With a request, also bind each row to its record key.
fn check_heads<'a>(
    bytes: &'a [u8],
    expected: Option<(Key, Tool)>,
    mut index: Option<&mut std::vec::Vec<(Key, core::ops::Range<usize>)>>,
) -> Result<SealedShardView<'a, DependencyHeads>, &'static str> {
    SealedShardView::from_bytes_with(bytes, |row| {
        let raw = row.head();
        let head = FrozenHead::read(raw).map_err(|_| "invalid frozen dependency head")?;
        if raw.get(8..8 + WANT_BYTES) != Some(want_bytes(head.want()).as_slice()) {
            return Err("noncanonical frozen dependency head");
        }
        if let Some((requested, tool)) = expected {
            let record = dependency_key(requested, head.want(), tool);
            if row.names_key() != requested.0.0 || row.key() != item_key_from_content_id(record.0) {
                return Err("a dependency head belongs to a different Names record or producer");
            }
            if let Some(rows) = index.as_mut() {
                rows.try_reserve(1).map_err(|_| "cannot index dependency shard")?;
                rows.push((record, row.payload_range()));
            }
        }
        Ok(())
    })
    .map_err(|error| head_error(error, |source| source))
}

fn head_error<E>(
    error: DependencyHeadsError<E>,
    decode: impl FnOnce(E) -> &'static str,
) -> &'static str {
    match error {
        DependencyHeadsError::Shard(error) => {
            shard_refusal(error, "invalid sealed dependency shard")
        }
        DependencyHeadsError::Empty => "empty dependency shard",
        DependencyHeadsError::Imports => "unexpected imports in closed dependency shard",
        DependencyHeadsError::Truncated(_) => "short dependency shard row",
        DependencyHeadsError::Magic(_) => "wrong frozen dependency head magic",
        DependencyHeadsError::Digest(_) => "wrong frozen dependency payload digest",
        DependencyHeadsError::Names(_) => "inconsistent Names key in dependency shard",
        DependencyHeadsError::Decode { source, .. } => decode(source),
    }
}

fn payload_hash(bytes: &[u8]) -> u128 {
    ContentId::of("blaze frozen dependency payload", bytes).fingerprint().0
}

impl Globals {
    pub(crate) fn new(target: &str, tool: Tool) -> Self {
        Self {
            target: ContentId::of(blaze_ids::TARGET_TRIPLE_DOMAIN, target.as_bytes()),
            tool,
            triple: target.into(),
            std_cache: None,
            units: Arc::new(BTreeMap::new()),
        }
    }

    pub(crate) fn probe<S: Sharing>(
        &mut self,
        store: &mut CommandStore<'_, '_, S>,
        crates: &[CrateAt],
    ) -> Result<(), CliError> {
        self.probe_with(crates, |name| store.named(name), || store.lazy_snapshot_in())
    }

    pub(crate) fn probe_lent(
        &mut self,
        lent: &CommandLent,
        crates: &[CrateAt],
    ) -> Result<(), CliError> {
        self.probe_with(
            crates,
            |name| directory_root(lent, name).map_err(invalid),
            || {
                let alloc = ::std::alloc::Global;
                Ok(lent.open_lazy_snapshot_in(alloc).map_err(PlaceError::Snapshot)?)
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn probe_empty(&mut self, crates: &[CrateAt]) {
        self.probe_with(crates, |_| Ok(None), || unreachable!("no named roots"))
            .expect("empty roots");
    }

    fn probe_with<'m>(
        &mut self,
        crates: &[CrateAt],
        named: impl Fn(&str) -> Result<Option<&'m [u8]>, CliError>,
        open: impl FnOnce() -> Result<Snapshot<std::alloc::Global>, CliError>,
    ) -> Result<(), CliError> {
        let mut pending = BTreeMap::new();
        for krate in crates.iter().filter(|one| one.closed) {
            if krate.member {
                return Err(invalid("a workspace member cannot supply a closed global shard"));
            }
            let Some(names) = krate.names_at else { continue };
            let identity = GlobalShardSeed::closed(krate, names, self.target, self.tool).into_key();
            if let Some(old) = self.units.get(&names).or_else(|| pending.get(&names)) {
                if old.identity != identity || old.toolchain != krate.toolchain {
                    return Err(invalid("conflicting closed units for one Names generation"));
                }
                continue;
            }
            pending.insert(names, Unit { identity, toolchain: krate.toolchain, mounted: None });
        }
        if pending.is_empty() {
            return Ok(());
        }
        if let Some(root) = named(GLOBAL_SHARDS_DIR_ROOT)? {
            let key = pointer(root).map_err(invalid)?;
            let snap = open()?;
            let bytes = snap
                .get(&blaze_cas::Key(key.0))
                .map_err(PlaceError::Snapshot)?
                .ok_or_else(|| invalid("missing global shard directory"))?;
            let directory = checked_directory(key, bytes).map_err(invalid)?;
            let mut hits = std::vec::Vec::new();
            let mut matched = std::vec::Vec::new();
            for (names, unit) in pending.iter() {
                let id = unit.identity.store_id();
                if let Ok(at) = directory.binary_search_by_key(&id, |entry| entry.identity) {
                    let entry = *directory
                        .get(at)
                        .ok_or_else(|| invalid("invalid global shard directory index"))?;
                    if entry.toolchain != unit.toolchain {
                        return Err(invalid("wrong global shard toolchain classification"));
                    }
                    matched.push(*names);
                    hits.push(entry);
                }
            }
            let stored = pinned::open(snap, &hits)?;
            for ((names, entry), stored) in matched.into_iter().zip(hits).zip(stored) {
                let unit = pending
                    .get_mut(&names)
                    .ok_or_else(|| invalid("missing matched pending unit"))?;
                let mounted = Mounted::open(
                    entry.generation,
                    entry.slot.key(),
                    Backing::Stored(stored),
                    names,
                    self.tool,
                    unit,
                )?;
                unit.mounted = Some(mounted);
            }
        }
        // The directory can contain newer, demand-extended generations.
        // Consult the local std image only for absent slots.
        if pending.values().any(|unit| unit.toolchain && unit.mounted.is_none()) {
            // Simulated stores inject paths and never consult the developer's home.
            if self.std_cache.is_none() && !cfg!(test) {
                let paths = crate::std_image::StdPaths::discover(&self.triple, self.tool.0)
                    .map_err(|why| self.sysroot_error(why))?;
                self.open_std(paths)?;
            }
            if let Some(image) = self.std_cache.as_ref().and_then(|cache| cache.image.as_ref()) {
                for (names, unit) in pending.iter_mut() {
                    if !unit.toolchain || unit.mounted.is_some() {
                        continue;
                    }
                    let id = unit.identity.store_id();
                    let Some((generation, range)) = image.index.lookup(id) else { continue };
                    let bytes = image
                        .mapping
                        .bytes()
                        .get(range.clone())
                        .ok_or_else(|| invalid("invalid sysroot shard range"))?;
                    let spec = sealed_shard_extent_spec(id, bytes);
                    let backing = Backing::Mapped(image.mapping.clone(), range, spec);
                    self.mount_external(*names, unit, generation, backing)?;
                }
            }
        }
        Arc::make_mut(&mut self.units).extend(pending);
        Ok(())
    }

    fn sysroot_error(&self, why: crate::std_image::StdImageError) -> CliError {
        CliError::StdImage(std::boxed::Box::new(why))
    }

    fn open_std(&mut self, paths: crate::std_image::StdPaths) -> Result<(), CliError> {
        let image = paths.load().map_err(|why| self.sysroot_error(why))?;
        self.std_cache = Some(std::sync::Arc::new(StdCache { paths, image }));
        Ok(())
    }

    fn mount_external(
        &self,
        names: Key,
        unit: &mut Unit,
        generation: ContentId,
        backing: Backing,
    ) -> Result<(), CliError> {
        let spec = backing.admission().ok_or_else(|| invalid("missing external extent"))?;
        if spec.logical != unit.identity.store_id() || unit.mounted.is_some() {
            return Err(invalid("unexpected closed dependency extent identity"));
        }
        let physical = Key(spec
            .key()
            .map_err(|error| invalid(shard_refusal(error, "invalid external shard extent spec")))?
            .0);
        let mounted = Mounted::open(Key(generation), physical, backing, names, self.tool, unit)?;
        unit.mounted = Some(mounted);
        Ok(())
    }

    pub(crate) fn get(&self, names: Key, key: Key) -> Option<&[u8]> {
        self.units.get(&names)?.mounted.as_ref()?.get(key)
    }

    /// Merge new demands with the previous generation. Identical repeated publications
    /// (e.g. successive waves using one HeadsOnce) do not reseal a crate.
    pub(crate) fn seal(&mut self, pending: &[(Key, Key, &[u8])]) -> Result<(), CliError> {
        let mut batches = BTreeMap::new();
        for &(key, names, raw) in pending {
            if let Some(old) = self.get(names, key) {
                if old.get(32..) != Some(raw) {
                    return Err(CliError::Text {
                        what: "two dependency heads with the same key have unequal bytes",
                    });
                }
                continue;
            }
            let len = raw
                .len()
                .checked_add(32)
                .ok_or_else(|| invalid("dependency payload length overflow"))?;
            let mut payload = GuardedVec::new();
            payload.try_reserve(len).map_err(|_| invalid("cannot allocate dependency payload"))?;
            payload.extend_from_slice(&names.0.0);
            payload.extend_from_slice(raw);
            batches.entry(names).or_insert_with(|| GuardedVec::new()).push((key, payload));
        }
        for (names, batch) in batches {
            let unit =
                Arc::make_mut(&mut self.units).get_mut(&names).ok_or_else(|| CliError::Text {
                    what: "a dependency head was frozen before probing its closed crate",
                })?;
            let mut items = GuardedVec::new();
            if let Some(previous) = &unit.mounted {
                let bytes = previous.bytes()?;
                for (key, range) in previous.rows.iter() {
                    let payload = bytes
                        .get(range.clone())
                        .ok_or_else(|| invalid("invalid dependency head range"))?;
                    items.push(ShardItem {
                        key: item_key_from_content_id(key.0),
                        content_hash: payload_hash(payload),
                        payload,
                    });
                }
            }
            for (key, payload) in batch.iter() {
                items.push(ShardItem {
                    key: item_key_from_content_id(key.0),
                    content_hash: payload_hash(payload),
                    payload,
                });
            }
            items.sort_unstable_by_key(|item| item.key);
            let buf = SealedShardBuf::new(&items, &[]).map_err(|error| {
                super::EngineCheckError::Shard {
                    what: "could not seal the closed dependency's head shard",
                    error,
                }
            })?;
            drop(items);
            let identity = unit.identity.store_id();
            let key = generation(identity, buf.as_bytes());
            let spec = sealed_shard_extent_spec(identity, buf.as_bytes());
            let physical = Key(spec
                .key()
                .map_err(|error| invalid(shard_refusal(error, "invalid sealed shard extent spec")))?
                .0);
            let mounted =
                Mounted::open(key, physical, Backing::Fresh(buf, spec), names, self.tool, unit)?;
            // The wire directory holds only fingerprints. Check each newly supplied
            // full key against the identity reconstructed from the frozen payload.
            if batch.iter().any(|(record, _)| mounted.get(*record).is_none()) {
                return Err(CliError::Text {
                    what: "a sealed dependency head has the wrong full record key",
                });
            }
            unit.mounted = Some(mounted);
        }
        Ok(())
    }

    /// A generation key can list many dependency heads. Count its rows without
    /// reading the payloads again or charging them as worker lookups.
    pub(crate) fn listed(&self) -> usize {
        self.units
            .values()
            .filter_map(|unit| unit.mounted.as_ref())
            .map(|mounted| mounted.rows.len())
            .sum()
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = Key> + '_ {
        self.units.values().filter_map(|unit| unit.mounted.as_ref().map(|mounted| mounted.key))
    }

    pub(crate) fn commit<S: Sharing>(
        &self,
        store: &mut CommandStore<'_, '_, S>,
    ) -> Result<u32, CliError> {
        let mut updates = std::vec::Vec::new();
        let mut mounted_any = false;
        let mut updates_std = false;
        for unit in self.units.values() {
            let Some(mounted) = &unit.mounted else { continue };
            mounted_any = true;
            if let Some(spec) = mounted.backing.admission() {
                let physical = store.admit_extent(spec, mounted.bytes()?)?;
                if physical != mounted.key {
                    return Err(invalid("admitted global shard has the wrong extent key"));
                }
                updates_std |= unit.toolchain && matches!(&mounted.backing, Backing::Fresh(..));
                updates.push(Entry {
                    identity: spec.logical,
                    generation: mounted.generation,
                    slot: ShardSlot::Extent(physical),
                    toolchain: unit.toolchain,
                });
            }
            if unit.toolchain {
                store.keep_with_toolchain(mounted.key)?;
            }
        }
        if updates.is_empty() {
            if mounted_any
                && (!store.renew_one(SHARD_DATA)? || !store.renew_one(GLOBAL_SHARDS_DIR_ROOT)?)
            {
                return Err(invalid("global shard directory expired before answer commit"));
            }
            return Ok(0);
        }
        let count =
            u32::try_from(updates.len()).map_err(|_| invalid("too many fresh global shards"))?;
        let mut entries = match store.named(GLOBAL_SHARDS_DIR_ROOT)? {
            None => Directory::new(),
            Some(root) => {
                let key = pointer(root).map_err(invalid)?;
                let record = store
                    .get(key)?
                    .ok_or_else(|| invalid("missing global shard directory at commit"))?;
                checked_directory(key, record.bytes).map_err(invalid)?
            }
        };
        merge(&mut entries, updates);
        let bytes = encode(&entries).map_err(invalid)?;
        let key = directory_key(&bytes);
        store.put_local(key, &bytes)?;
        let keys: std::vec::Vec<_> = entries.iter().map(|entry| entry.slot.key()).collect();
        store.pin(SHARD_DATA, &keys)?;
        store.pin(GLOBAL_SHARDS_DIR_ROOT, &[key])?;
        if updates_std {
            if let Some(cache) = &self.std_cache {
                if cache.image.is_none() {
                    self.persist_std(&cache.paths)?;
                }
            } else if !cfg!(test) {
                // A local directory hit can still need additional heads.
                let paths = crate::std_image::StdPaths::discover(&self.triple, self.tool.0)
                    .map_err(|why| self.sysroot_error(why))?;
                self.persist_std(&paths)?;
            }
        }
        Ok(count)
    }

    fn persist_std(&self, paths: &crate::std_image::StdPaths) -> Result<(), CliError> {
        let mut rows = std::vec::Vec::new();
        for unit in self.units.values().filter(|unit| unit.toolchain) {
            let Some(mounted) = unit.mounted.as_ref() else { continue };
            rows.push((unit.identity.store_id(), mounted.generation.0, mounted.bytes()?));
        }
        rows.sort_unstable_by_key(|row| row.0);
        paths.persist(&rows).map_err(|why| self.sysroot_error(why))
    }
}

fn directory_root<'a>(
    lent: &'a Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
    name: &str,
) -> Result<Option<&'a [u8]>, &'static str> {
    match lent
        .get_root(name)
        .map_err(|error| shard_refusal(error, "cannot read global shard root"))?
    {
        Some(root) if root.tag == ReservedTag::Root.tag() => Ok(Some(root.bytes)),
        Some(_) => Err("wrong global shard root record tag"),
        None if lent.root_named(name).is_some() => Err("missing global shard root record"),
        None => Ok(None),
    }
}

#[cfg(test)]
fn read_directory(
    lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
) -> Result<Directory, &'static str> {
    let Some(root) = directory_root(lent, GLOBAL_SHARDS_DIR_ROOT)? else {
        return Ok(Directory::new());
    };
    let key = pointer(root)?;
    checked_directory(key, record(lent, key)?)
}

#[cfg(test)]
fn publish(
    lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
    entries: &[Entry],
) -> Result<(), &'static str> {
    let bytes = encode(entries)?;
    let key = blaze_cas::Key(directory_key(&bytes).0);
    lent.put(&key, blaze_cas::plain::Namespace::LOCAL, ReservedTag::Drive.tag(), &bytes)
        .map_err(|error| shard_refusal(error, "cannot store global directory"))?;
    let keys: std::vec::Vec<_> =
        entries.iter().map(|entry| blaze_cas::Key(entry.slot.key().0)).collect();
    lent.root_for(SHARD_DATA, &keys, blaze_cas::plain::ROOT_LIFE_NS)
        .map_err(|error| shard_refusal(error, "cannot pin global shard data"))?;
    lent.root_for(GLOBAL_SHARDS_DIR_ROOT, &[key], blaze_cas::plain::ROOT_LIFE_NS)
        .map_err(|error| shard_refusal(error, "cannot pin global shard directory"))?;
    Ok(())
}

// Validate the portable frame before publishing any root. The request-specific
// signature producer and expected Names key are checked again by Mounted::open.
#[cfg(test)]
fn record(
    lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>,
    key: Key,
) -> Result<&[u8], &'static str> {
    let found = lent
        .get(&blaze_cas::Key(key.0))
        .map_err(|error| shard_refusal(error, "cannot read toolchain shard"))?
        .ok_or("missing toolchain shard")?;
    if found.tag != ReservedTag::Drive.tag() {
        return Err("wrong toolchain shard record tag");
    }
    Ok(found.bytes)
}

// Names sidecars are optional. When present, authenticate the BZNAS001 binding
// used by engine_names before importing its public image into an API extent.
// The borrowed fetch path has already committed a complete record directory.
// Each admission may commit independently. Publish the replacement directory
// only after all extents are durable and the API projections have been checked.
#[cfg(test)]
#[track_caller]
fn expect_refusal<T>(result: Result<T, CliError>, expected: &str) {
    match result {
        Err(CliError::Text { what }) => assert_eq!(what, expected),
        Err(error) => panic!("unexpected shard failure: {error}"),
        Ok(_) => panic!("expected shard refusal: {expected}"),
    }
}

#[cfg(test)]
#[test]
fn names_shard_mount_survives_a_private_edit_and_rejects_corruption() {
    use blaze_scope::resolve::{CrateInput, SourceTexts};
    use blaze_unit_graph::{Implicit, Prelude, StdIs};

    struct File(&'static str);
    impl<'a> SourceTexts<'a> for File {
        fn read(&self, _: usize, path: &str) -> Option<&'a str> {
            (path == "/lib.rs").then_some(self.0)
        }
    }

    let storage = blaze_scope::resolve::ScopeStorage::default();
    let prepares = blaze_scope::prepares::Prepares::new();
    let input = CrateInput {
        key: blaze_ids::id::CrateItemKey(ContentId::of("Names shard test", b"demo")),
        name: "demo",
        root: "/lib.rs",
        shown_from: "/",
        edition: blaze_surface::Edition::E2021,
        implicit: Implicit {
            std: StdIs::Rust,
            prelude: Prelude::Rust(edition::Edition::Edition2021),
            proc_macro: false,
        },
        features: &[],
        deps: &[],
        cfg: &[],
        script: None,
    };
    let split = |text: &'static str| {
        let scope = blaze_scope::crate_scope::resolve_crate(
            &input,
            &[],
            blaze_scope::graph::Sysroot::default(),
            &File(text),
            0,
            &blaze_scope::task::Serial,
            &prepares,
            &storage,
        )
        .expect("resolve demo");
        let generation = Key(ContentId::of("Names shard test generation", text.as_bytes()));
        split_names_api(&scope.record, generation).expect("split demo")
    };
    let first = split("#![no_core]\npub struct Api; fn helper() -> u32 { 1 }");
    let edited = split("#![no_core]\npub struct Api; fn helper() -> u32 { 2 }");
    assert!(!first.summary.api_changed(&edited.summary));
    assert!(first.summary.priv_changed(&edited.summary));
    assert_eq!(first.api.as_bytes(), edited.api.as_bytes());
    let payload = first.api.view().item(0).expect("public row").payload;
    let offset = first
        .api
        .as_bytes()
        .iter()
        .position(|byte| core::ptr::eq(byte, payload.as_ptr()))
        .expect("the first API row borrows its payload from the shard");
    let mounted = {
        // Force an unaligned BZCS row and drop the fetched image before using the mount.
        let bytes = first.api.as_bytes();
        let mut image = GuardedVec::<u8>::with_capacity(bytes.len() + 1);
        if image.as_ptr().wrapping_add(offset).align_offset(16) == 0 {
            image.push(0);
        }
        let start = image.len();
        image.extend_from_slice(bytes);
        assert_ne!(image[start + offset..].as_ptr().align_offset(16), 0);
        mount_upstream_api(
            edited.summary,
            |id| {
                assert_eq!(id, edited.summary.api_digest);
                Some(&image[start..])
            },
            &storage,
        )
        .expect("mount unchanged API")
    };
    assert_eq!(mounted.exports.as_ptr().align_offset(16), 0);
    assert_eq!(mounted.exports, payload);
    expect_refusal(
        mount_upstream_api(edited.summary, |_| None, &storage),
        "the Names summary references a missing API shard",
    );
    expect_refusal(
        mount_upstream_api(edited.summary, |_| Some(edited.priv_impl.as_bytes()), &storage),
        "invalid upstream Names API shard frame",
    );
    let changed = split("#![no_core]\npub struct NewApi;");
    assert!(first.summary.api_changed(&changed.summary));
    expect_refusal(
        mount_upstream_api(changed.summary, |_| Some(first.api.as_bytes()), &storage),
        "the upstream API shard digest differs from its Names summary",
    );
}

#[cfg(test)]
fn fixture_crate(id: &[u8], toolchain: bool) -> CrateAt {
    let key = blaze_ids::id::CrateItemKey(ContentId::of("global shard test crate", id));
    CrateAt {
        prefix: key.0.0[..8].try_into().expect("crate prefix"),
        key,
        names_at: Some(Key(ContentId::of("global shard test names", id))),
        member: false,
        closed: true,
        toolchain,
    }
}

#[cfg(test)]
fn fixture_globals() -> Globals {
    Globals::new("aarch64-apple-darwin", Tool(ContentId([43; 32])))
}

#[cfg(test)]
fn fixture_head() -> std::vec::Vec<u8> {
    use blaze_ladder::front2::tables::head::VERSION;
    // A Head want with an empty BZFZ entry directory.
    let mut bytes = std::vec![0; 12 + WANT_BYTES];
    bytes[..4].copy_from_slice(b"BZFZ");
    bytes[4..8].copy_from_slice(&VERSION.to_le_bytes());
    bytes[8] = 1;
    bytes
}

#[cfg(test)]
fn fixture_seal(crates: &[CrateAt]) -> Globals {
    let mut globals = fixture_globals();
    globals.probe_empty(crates);
    let raw = fixture_head();
    let want = FrozenHead::read(&raw).expect("test frozen head").want();
    for krate in crates.iter().filter(|krate| krate.closed) {
        let names = krate.names_at.expect("Names");
        let key = dependency_key(names, want, globals.tool);
        globals.seal(&[(key, names, &raw)]).expect("seal fixture");
    }
    globals
}

#[cfg(test)]
fn fixture_store(dir: &tempfile::TempDir) -> CommandLent {
    use crate::store::{Facts, Home, HomeRoot};
    let home = Home::of(Some(HomeRoot::BlazeHome(dir.path().to_str().expect("utf-8 test path"))))
        .expect("home");
    home.open_store(
        &blaze_cas::plain::Settings::default(),
        Facts { boot: Some(1), nonce: 101 },
        std::alloc::Global,
    )
    .expect("test store")
}

#[cfg(test)]
#[test]
fn rule_21_each_input_and_both_full_keys_change_the_address() {
    let krate = fixture_crate(b"std", true);
    let names = krate.names_at.expect("Names");
    let globals = fixture_globals();
    let seed = GlobalShardSeed::closed(&krate, names, globals.target, globals.tool);
    let mut keys = std::collections::BTreeSet::new();
    let high_bit = |mut digest: ContentId| {
        digest.0[31] ^= 0x80;
        digest
    };
    assert_eq!(
        seed.into_key().target_triple_hash,
        blaze_build::compiled_world::target_triple_hash("aarch64-apple-darwin")
    );
    for variant in [
        seed,
        GlobalShardSeed { source_content_hash: ContentId([1; 32]), ..seed },
        GlobalShardSeed::closed(&krate, names, high_bit(globals.target), globals.tool),
        GlobalShardSeed { cfg_hash: high_bit(seed.cfg_hash), ..seed },
        GlobalShardSeed { features_hash: high_bit(seed.features_hash), ..seed },
        GlobalShardSeed::closed(&krate, names, globals.target, Tool(high_bit(globals.tool.0))),
    ] {
        assert!(keys.insert(variant.into_key().store_id()));
    }
    let mut other = krate;
    other.key.0.0[31] ^= 1;
    let mut changed = names;
    changed.0.0[31] ^= 1;
    for (unit, at) in [(other, names), (krate, changed)] {
        assert!(keys.insert(
            GlobalShardSeed::closed(&unit, at, globals.target, globals.tool).into_key().store_id()
        ));
    }
}

#[cfg(test)]
#[test]
fn rule_21_batch_extents_survive_workspace_changes_and_reject_swapped_slots() {
    let workspace = |root: &[u8]| {
        let mut member = fixture_crate(root, false);
        member.member = true;
        member.closed = false;
        [member, fixture_crate(b"std", true), fixture_crate(b"registry/serde-1", false)]
    };
    let first = workspace(b"/Users/alice/alpha");
    let second = workspace(b"/build/bob/other");
    let fresh = fixture_seal(&first);
    let dir = tempfile::TempDir::new_in(std::env::current_dir().expect("working directory"))
        .expect("isolated store");
    let lent = fixture_store(&dir);
    let mut command = CommandStore::new(&lent, false, 0).expect("command store");
    let staged = Key(ContentId::of("global shard test", b"previous phase"));
    command.put_local(staged, b"previous phase").expect("put");
    lent.stage_payloads_par(&blaze_cas::plain::Serial).expect("stage");
    assert_ne!(lent.staged_segments_len(), 0);
    command.pin("prior", &[staged]).expect("pending root");
    assert_eq!(fresh.commit(&mut command).expect("commit fresh shards"), 2);
    assert!(lent.has_pending_roots());
    assert!(lent.root_named("prior").is_none());
    assert!(lent.root_named(GLOBAL_SHARDS_DIR_ROOT).is_none());
    for key in fresh.keys() {
        let extent = lent
            .get_extent(blaze_cas::Key(key.0))
            .expect("read before root commit")
            .expect("admitted");
        assert!(extent.verify_bytes());
    }
    lent.commit().expect("commit");
    assert_eq!(
        lent.get_root("prior").expect("prior root").expect("prior pin").bytes,
        &staged.0.0[..]
    );
    let mut entries = read_directory(&lent).expect("fresh directory");
    assert_eq!(entries.len(), 2);
    let keys: std::collections::BTreeSet<_> = fresh.keys().collect();
    let mut probe = fixture_globals();
    let mut snap = lent.open_lazy_snapshot_in(std::alloc::Global).expect("snapshot");
    let mut pointers = std::collections::BTreeMap::new();
    for entry in &entries {
        assert!(matches!(entry.slot, ShardSlot::Extent(key) if keys.contains(&key)));
        let extent =
            snap.get_extent(blaze_cas::Key(entry.slot.key().0)).expect("extent").expect("present");
        assert_eq!(extent.file_offset % STORE_EXTENT_ALIGNMENT, 0);
        assert_eq!(generation(entry.identity, extent.bytes), entry.generation);
        assert!(extent.verify_bytes());
        pointers.insert(entry.slot.key(), extent.bytes.as_ptr());
    }
    let lookups = core::cell::Cell::new(0);
    probe
        .probe_with(
            &second,
            |root| {
                lookups.set(lookups.get() + 1);
                assert_eq!(root, GLOBAL_SHARDS_DIR_ROOT);
                Ok(Some(lent.get_root(root).expect("root").expect("present").bytes))
            },
            || Ok(snap),
        )
        .expect("one snapshot");
    assert_eq!(lookups.get(), 1);
    assert_eq!(probe.listed(), 2);
    for unit in probe.units.values() {
        let mounted = unit.mounted.as_ref().expect("extent hit");
        assert_eq!(mounted.bytes().expect("extent bytes").as_ptr(), pointers[&mounted.key]);
    }
    let mut other = fixture_globals();
    other.probe_lent(&lent, &second).expect("second checkout");
    assert_eq!(other.keys().count(), 2);
    assert_eq!(other.listed(), 2);
    for (a, b) in first[1..].iter().zip(&second[1..]) {
        let names = a.names_at.expect("Names");
        assert_eq!(
            GlobalShardSeed::closed(a, names, fresh.target, fresh.tool),
            GlobalShardSeed::closed(b, b.names_at.expect("Names"), other.target, other.tool)
        );
        assert_eq!(
            fresh.units.get(&names).expect("first").identity,
            other.units.get(&names).expect("second").identity
        );
        let raw = fixture_head();
        let key = dependency_key(names, FrozenHead::read(&raw).expect("head").want(), other.tool);
        assert_eq!(other.get(names, key), fresh.get(names, key));
    }
    // A subsequent command adds a registry extent through the production
    // commit path. Both existing extent addresses must survive unchanged.
    let extra = fixture_crate(b"registry/new-1", false);
    drop(command);
    let mut command = CommandStore::new(&lent, false, 0).expect("command store");
    let added = fixture_seal(&[extra]);
    assert_eq!(added.commit(&mut command).expect("commit registry"), 1);
    lent.commit().expect("publish registry");
    let merged = read_directory(&lent).expect("read merged directory");
    assert_eq!(merged.len(), 3);
    assert!(merged.iter().all(|entry| matches!(entry.slot, ShardSlot::Extent(_))));
    for entry in &entries {
        let at = merged
            .binary_search_by_key(&entry.identity, |row| row.identity)
            .expect("retained identity");
        assert_eq!(merged[at], *entry);
    }
    let mut mixed = fixture_globals();
    mixed.probe(&mut command, &[second[1], second[2], extra]).expect("mixed probe");
    assert_eq!(mixed.listed(), 3);
    assert_eq!(mixed.commit(&mut command).expect("renew mixed directory"), 0);
    drop(command);
    let canonical = encode(&entries).expect("directory");
    for offset in [0, 6, 8, 12 + 32, 12 + 97] {
        let mut bad = canonical.clone();
        bad[offset] = 255;
        assert!(decode(&bad).is_err());
    }
    assert!(decode(&canonical[..canonical.len() - 1]).is_err());
    assert!(decode(&encode(&[entries[1], entries[0]]).expect("unordered")).is_err());
    assert!(decode(&encode(&[entries[0], entries[0]]).expect("duplicate")).is_err());
    let at = entries.iter().position(|entry| entry.toolchain).expect("std");
    entries[at].slot = entries[(at + 1) % entries.len()].slot;
    publish(&lent, &entries).expect("plant swapped extent");
    lent.commit().expect("commit planted directory");
    let mut rejected = fixture_globals();
    expect_refusal(
        rejected.probe_lent(&lent, &second),
        "global shard extent contract or digest mismatch",
    );
    assert_eq!(rejected.listed(), 0);
}

#[cfg(test)]
#[test]
fn portable_std_maps_once_and_only_mounts_verified_generations() {
    use crate::std_image::StdPaths;
    let dir = tempfile::TempDir::new_in(std::env::current_dir().expect("working directory"))
        .expect("isolated std home");
    let std_unit = fixture_crate(b"std", true);
    let other = fixture_crate(b"registry", false);
    let mut source = fixture_seal(&[std_unit, other]);
    let paths = StdPaths::new(Some(dir.path()), &source.triple, source.tool.0).unwrap();
    source.open_std(paths).unwrap();
    assert!(source.std_cache.as_ref().unwrap().image.is_none());
    let lent = fixture_store(&dir);
    let mut store = CommandStore::new(&lent, false, 0).unwrap();
    assert_eq!(source.commit(&mut store).unwrap(), 2);
    let paths = StdPaths::new(Some(dir.path()), &source.triple, source.tool.0).unwrap();
    // A second writer with a different demand set must preserve the first image.
    fixture_seal(&[fixture_crate(b"core", true)]).persist_std(&paths).unwrap();
    let mut reader = fixture_globals();
    reader.open_std(paths).unwrap();
    let cache = reader.std_cache.clone().unwrap();
    let image = cache.image.as_ref().unwrap();
    let names = std_unit.names_at.unwrap();
    let id = source.units.get(&names).unwrap().identity.store_id();
    let (generation, range) = image.index.lookup(id).unwrap();
    let expected = &image.mapping.bytes()[range.clone()];
    reader.probe_empty(&[std_unit, other]);
    assert_eq!(reader.listed(), 1);
    let get =
        |globals: &Globals| globals.units.get(&names).unwrap().mounted.as_ref().unwrap().clone();
    let mounted = get(&reader);
    assert!(core::ptr::eq(mounted.bytes().expect("mapped bytes"), expected));
    reader.probe_empty(&[std_unit]);
    assert!(core::ptr::eq(&*mounted, &*get(&reader)));
    let mut bad = generation;
    bad.0[31] ^= 1;
    let mut unit = Unit {
        identity: source.units.get(&names).unwrap().identity,
        toolchain: true,
        mounted: None,
    };
    let backing = || {
        Backing::Mapped(
            image.mapping.clone(),
            range.clone(),
            sealed_shard_extent_spec(id, expected),
        )
    };
    expect_refusal(
        reader.mount_external(names, &mut unit, bad, backing()),
        "the global shard does not match its closed dependency generation",
    );
    assert!(unit.mounted.is_none());
    drop(mounted);
    drop(reader);
    drop(cache);
}
