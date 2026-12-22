//! Sans-IO [`TermRegistry`] state machine for PUA symbols and entity metadata.

use blaze_own::cap::VecCompat;
use blaze_own::cap::{String, Vec};
use blaze_own::{Alloc, AllocFailure, DropWith, LinearGuard, replace_linear};

use crate::{
    ApiError, EntityId, EntityKind, EntityMeta, MAX_ENTITIES, MAX_SYMBOLS, PUA_END, PUA_START,
    ServerMeta, SymbolRecord, SymbolSource, format_u64_pair, formatted, is_valid_symbol_name, protocol,
};

// Keep the bitmap length derived from the public u32 bounds in const context.
#[cfg(target_pointer_width = "16")]
const PUA_SPAN: usize = {
    let [a, b, c, d] = (PUA_END - PUA_START + 1).to_le_bytes();
    assert!(c == 0 && d == 0, "PUA span exceeds 16-bit usize");
    usize::from_le_bytes([a, b])
};
#[cfg(target_pointer_width = "32")]
const PUA_SPAN: usize = usize::from_le_bytes((PUA_END - PUA_START + 1).to_le_bytes());
#[cfg(target_pointer_width = "64")]
const PUA_SPAN: usize = {
    let [a, b, c, d] = (PUA_END - PUA_START + 1).to_le_bytes();
    usize::from_le_bytes([a, b, c, d, 0, 0, 0, 0])
};
const PUA_BITMAP_WORDS: usize = PUA_SPAN / 64 + if PUA_SPAN % 64 == 0 { 0 } else { 1 };

/// Pure sans-IO registry of custom PUA symbols and entity metadata bindings.
pub struct TermRegistry<'a> {
    revision: u64,
    record_bytes: usize,
    records: LinearGuard<RegistryRecords<'a>, for<'b> fn(RegistryRecords<'b>)>,
}

// The registry can move through a host mutex without an ambient allocator.
struct RegistryRecords<'a> {
    alloc: Alloc<'a>,
    symbols: Vec<SymbolRecord>,
    entities: Vec<EntityMeta>,
}

impl core::fmt::Debug for TermRegistry<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TermRegistry")
            .field("alloc", &self.records.alloc)
            .field("revision", &self.revision)
            .field("symbols", &self.records.symbols)
            .field("entities", &self.records.entities)
            .finish()
    }
}

impl TermRegistry<'_> {
    /// Deep-copy all records with the registry's allocator.
    pub fn try_clone(&self) -> Result<Self, AllocFailure> {
        let mut copy = Self::new_in(self.records.alloc);
        copy.revision = self.revision;
        copy.record_bytes = self.record_bytes;
        { let alloc = self.records.alloc;
            copy.records.symbols.try_reserve_exact(self.records.symbols.len())?;
            copy.records.entities.try_reserve_exact(self.records.entities.len())?;
            for symbol in self.records.symbols.iter() {
                copy.records.symbols.push(symbol.try_clone_in(alloc)?);
            }
            for entity in self.records.entities.iter() {
                copy.records.entities.push(entity.try_clone_in(alloc)?);
            }
        }
        Ok(copy)
    }
}

impl PartialEq for TermRegistry<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision
            && self.symbols() == other.symbols()
            && self.entities() == other.entities()
    }
}

impl Eq for TermRegistry<'_> {}

impl<'a> TermRegistry<'a> {
    /// Create an empty registry backed by `alloc`.
    pub fn new_in(alloc: Alloc<'a>) -> Self {
        Self::from_parts(alloc, 0, Vec::new(), Vec::new())
    }

    /// Allocator backing this registry's stored records.
    pub fn allocator(&self) -> Alloc<'a> {
        self.records.alloc
    }

    /// Monotonic revision counter bumped on every mutating operation.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// All currently registered symbols.
    pub fn symbols(&self) -> &[SymbolRecord] {
        self.records.symbols.as_slice()
    }

    /// All currently bound entities.
    pub fn entities(&self) -> &[EntityMeta] {
        self.records.entities.as_slice()
    }

    /// Look up a registered symbol by its slug name.
    pub fn symbol_by_name(&self, name: &str) -> Option<&SymbolRecord> {
        self.records.symbols.iter().find(|s| s.name.as_str() == name)
    }

    /// Look up a registered symbol by its assigned PUA codepoint.
    pub fn symbol_by_codepoint(&self, cp: u32) -> Option<&SymbolRecord> {
        self.records.symbols.iter().find(|s| s.codepoint == cp)
    }

    /// Look up bound metadata for `(kind, id)`.
    pub fn entity(&self, kind: EntityKind, id: &str) -> Option<&EntityMeta> {
        self.records.entities.iter().find(|e| e.id.kind == kind && e.id.id.as_str() == id)
    }

    /// Zero-allocation lookup for a `File` entity identified by `(dev, ino)`.
    pub fn entity_file(&self, dev: u64, ino: u64) -> Option<&EntityMeta> {
        let mut buf = [0u8; 48];
        let key = format_u64_pair(dev, ino, &mut buf)?;
        self.entity(EntityKind::File, key)
    }

    /// Register or update a symbol by slug name, assigning or validating its PUA codepoint.
    /// Supply the allocator of `source`. Errors also belong to that allocator.
    pub fn register_symbol(
        &mut self,
        name: &str,
        requested_cp: Option<u32>,
        width_cells: u8,
        #[blaze::consumes] source: SymbolSource,
        alloc: Alloc<'_>,
    ) -> Result<&SymbolRecord, ApiError> {
        let source = LinearGuard::new(source, |s| s.drop_with(alloc));
        if !is_valid_symbol_name(name) {
            return Err(ApiError::InvalidField {
                field: "name",
                reason: core::convert::identity::<&str>("must be 1..=96 bytes matching [a-zA-Z0-9._:-]").into(),
            });
        }
        validate_symbol_source(&source, alloc)?;

        let width_cells = width_cells.clamp(1, 2);
        let existing = self.records.symbols.iter().enumerate().find(|(_, s)| s.name.as_str() == name);
        let existing_idx = existing.map(|(i, _)| i);

        if existing_idx.is_none() && self.records.symbols.len() >= MAX_SYMBOLS {
            return Err(ApiError::CapacityExceeded { kind: "symbols", max: MAX_SYMBOLS });
        }

        let codepoint = match requested_cp {
            Some(cp) => {
                if !(PUA_START..=PUA_END).contains(&cp) {
                    return Err(ApiError::CodepointOutOfRange { codepoint: cp });
                }
                if let Some((owner_idx, owner)) =
                    self.records.symbols.iter().enumerate().find(|(_, s)| s.codepoint == cp)
                {
                    if Some(owner_idx) != existing_idx {
                        return Err(ApiError::CodepointInUse {
                            codepoint: cp,
                            owner: blaze_own::cap::try_to_owned(owner.name.as_str()).map_err(ApiError::Allocation)?,
                        });
                    }
                }
                cp
            }
            None => match existing {
                Some((_, symbol)) => symbol.codepoint,
                None => self.lowest_unused_codepoint().ok_or_else(|| ApiError::CapacityExceeded {
                    kind: "pua_codepoints",
                    max: PUA_SPAN,
                })?,
            },
        };

        let record_rev = self.next_revision(alloc)?;
        let storage = self.records.alloc;
        let name = { blaze_own::cap::try_to_owned(name) }.map_err(ApiError::Allocation)?;
        let name = LinearGuard::new(name, |s| s.drop_with(storage));
        let source = if alloc.same(storage) {
            LinearGuard::dismiss(source)
        } else {
            ({ source.try_clone_in(storage) }).map_err(ApiError::Allocation)?
        };
        let record = SymbolRecord {
            name: LinearGuard::dismiss(name),
            codepoint,
            width_cells,
            source,
            revision: record_rev,
        };

        let record = LinearGuard::new(record, |r| r.drop_with(storage));
        let old = existing.map_or(0, |(_, s)| protocol::symbol_bytes(s, alloc));
        let bytes = self.record_bytes.checked_sub(old).ok_or_else(|| ApiError::InvalidField {
            field: "symbols", reason: core::convert::identity::<&str>("inconsistent symbol byte count").into(),
        })?.saturating_add(protocol::symbol_bytes(&record, alloc));
        let count = self.symbols().len().saturating_add(usize::from(existing_idx.is_none()));
        validate_snapshot_size(record_rev, bytes, count, self.entities().len(), alloc)?;
        let missing = || ApiError::InvalidField {
            field: "symbols", reason: core::convert::identity::<&str>("missing symbol slot").into(),
        };
        let symbols = &mut self.records.symbols;
        let result = match existing_idx {
            Some(idx) => {
                let slot = symbols.get_mut_at(idx).ok_or_else(missing)?;
                replace_linear(slot, LinearGuard::dismiss(record)).drop_with(storage);
                &*slot
            }
            None => {
                ({ symbols.try_reserve(1) }).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
                symbols.push(LinearGuard::dismiss(record));
                symbols.last().ok_or_else(missing)?
            }
        };
        self.record_bytes = bytes;
        self.revision = record_rev;
        Ok(result)
    }

    /// Remove a registered symbol by name. Returns `true` if it existed.
    pub fn unregister_symbol(&mut self, name: &str) -> bool {
        let Some((idx, record)) = self.records.symbols.iter().enumerate().find(|(_, s)| s.name.as_str() == name) else {
            return false;
        };
        let Some(revision) = self.revision.checked_add(1) else { return false };
        let old = { protocol::symbol_bytes(record, self.records.alloc) };
        let Some(bytes) = self.record_bytes.checked_sub(old) else { return false };
        let removed = self.records.symbols.remove_shift(idx);
        removed.drop_with(self.records.alloc);
        self.record_bytes = bytes;
        self.revision = revision;
        true
    }

    /// Bind or update metadata for an entity identified by `(meta.id.kind, meta.id.id)`.
    /// Supply the allocator of `meta`. Errors also belong to that allocator.
    pub fn bind_entity(
        &mut self,
        #[blaze::consumes] meta: EntityMeta,
        alloc: Alloc<'_>,
    ) -> Result<&EntityMeta, ApiError> {
        let meta = LinearGuard::new(meta, |m| m.drop_with(alloc));
        if meta.id.id.is_empty() {
            return Err(ApiError::InvalidField {
                field: "id",
                reason: core::convert::identity::<&str>("entity id must not be empty").into(),
            });
        }

        let existing = self.records.entities
            .iter()
            .enumerate()
            .find(|(_, e)| e.id.kind == meta.id.kind && e.id.id.as_str() == meta.id.id.as_str());
        let existing_idx = existing.map(|(i, _)| i);

        if existing_idx.is_none() && self.records.entities.len() >= MAX_ENTITIES {
            return Err(ApiError::CapacityExceeded { kind: "entities", max: MAX_ENTITIES });
        }

        let revision = self.next_revision(alloc)?;
        let storage = self.records.alloc;
        let stored = if alloc.same(storage) {
            LinearGuard::dismiss(meta)
        } else {
            ({ meta.try_clone_in(storage) }).map_err(ApiError::Allocation)?
        };
        let mut stored = LinearGuard::new(stored, |m| m.drop_with(storage));
        ({ normalize_attrs(&mut stored.attrs, storage) }).map_err(ApiError::Allocation)?;
        stored.revision = revision;
        let old = existing.map_or(0, |(_, e)| protocol::entity_bytes(e, alloc));
        let bytes = self.record_bytes.checked_sub(old).ok_or_else(|| ApiError::InvalidField {
            field: "entities", reason: core::convert::identity::<&str>("inconsistent entity byte count").into(),
        })?.saturating_add(protocol::entity_bytes(&stored, alloc));
        let count = self.entities().len().saturating_add(usize::from(existing_idx.is_none()));
        validate_snapshot_size(revision, bytes, self.symbols().len(), count, alloc)?;
        let missing = || ApiError::InvalidField {
            field: "entities", reason: core::convert::identity::<&str>("missing entity slot").into(),
        };
        let entities = &mut self.records.entities;
        let result = match existing_idx {
            Some(idx) => {
                let slot = entities.get_mut_at(idx).ok_or_else(missing)?;
                replace_linear(slot, LinearGuard::dismiss(stored)).drop_with(storage);
                &*slot
            }
            None => {
                ({ entities.try_reserve(1) }).map_err(blaze_own::AllocFailure::from).map_err(ApiError::Allocation)?;
                entities.push(LinearGuard::dismiss(stored));
                entities.last().ok_or_else(missing)?
            }
        };
        self.record_bytes = bytes;
        self.revision = revision;
        Ok(result)
    }

    /// Remove a bound entity by `(kind, id)`. Returns `true` if it existed.
    pub fn unbind_entity(&mut self, kind: EntityKind, id: &str) -> bool {
        let Some((idx, record)) = self.records.entities
            .iter()
            .enumerate()
            .find(|(_, e)| e.id.kind == kind && e.id.id.as_str() == id)
        else {
            return false;
        };
        let Some(revision) = self.revision.checked_add(1) else { return false };
        let old = { protocol::entity_bytes(record, self.records.alloc) };
        let Some(bytes) = self.record_bytes.checked_sub(old) else { return false };
        let removed = self.records.entities.remove_shift(idx);
        removed.drop_with(self.records.alloc);
        self.record_bytes = bytes;
        self.revision = revision;
        true
    }

    /// Handle a JSON-RPC request frame. Returns `(json_response, mutated)`. Never panics.
    pub fn apply_json(
        &mut self,
        raw: &[u8],
        meta: ServerMeta<'_>,
        alloc: Alloc<'a>,
    ) -> (String, bool) {
        protocol::apply_json(self, raw, meta, alloc)
    }

    /// Handle an inbound OSC 7770 payload (JSON or compact `;`-separated `k=v` shorthand).
    pub fn apply_osc_7770(
        &mut self,
        payload: &[u8],
        meta: ServerMeta<'_>,
        alloc: Alloc<'a>,
    ) -> crate::OscOutcome {
        protocol::apply_osc_7770(self, payload, meta, alloc)
    }

    /// Encode the full registry state into a deterministic, canonical JSON snapshot.
    pub fn encode_snapshot(&self, alloc: Alloc<'a>) -> String {
        protocol::encode_snapshot(self, alloc)
    }

    /// Decode a canonical JSON snapshot into a validated [`TermRegistry`].
    pub fn decode_snapshot(raw: &[u8], alloc: Alloc<'a>) -> Result<Self, ApiError> {
        protocol::decode_snapshot(raw, alloc)
    }

    fn next_revision(&self, alloc: Alloc<'_>) -> Result<u64, ApiError> {
        self.revision.checked_add(1).ok_or_else(|| ApiError::InvalidField {
            field: "revision",
            reason: core::convert::identity::<&str>("registry revision exhausted").into(),
        })
    }

    /// Internal constructor used by `decode_snapshot` to preserve exact revisions after validation.
    pub(crate) fn from_validated_parts(
        alloc: Alloc<'a>,
        revision: u64,
        #[blaze::consumes] symbols: Vec<SymbolRecord>,
        #[blaze::consumes] entities: Vec<EntityMeta>,
    ) -> Result<Self, ApiError> {
        let mut reg = Self::from_parts(alloc, revision, symbols, entities);
        {
            let mut bytes = 0usize;
            for record in reg.symbols() {
                bytes = bytes.saturating_add(protocol::symbol_bytes(record, alloc));
            }
            for record in reg.entities() {
                bytes = bytes.saturating_add(protocol::entity_bytes(record, alloc));
            }
            validate_snapshot_size(revision, bytes, reg.symbols().len(), reg.entities().len(), alloc)?;
            reg.record_bytes = bytes;
        }
        Ok(reg)
    }

    fn from_parts(
        alloc: Alloc<'a>,
        revision: u64,
        #[blaze::consumes] symbols: Vec<SymbolRecord>,
        #[blaze::consumes] entities: Vec<EntityMeta>,
    ) -> Self {
        fn release(#[blaze::consumes] records: RegistryRecords<'_>) {
            records.symbols.drop_with_alloc_elems(records.alloc);
            records.entities.drop_with_alloc_elems(records.alloc);
        }
        let release: for<'b> fn(RegistryRecords<'b>) = release;
        let records = LinearGuard::new(RegistryRecords { alloc, symbols, entities }, release);
        Self { revision, records, record_bytes: 0 }
    }

    fn lowest_unused_codepoint(&self) -> Option<u32> {
        let mut used = [0u64; PUA_BITMAP_WORDS];
        for sym in self.records.symbols.iter() {
            if let Some(offset) = sym.codepoint.checked_sub(PUA_START) {
                let idx = usize::try_from(offset).ok()?;
                if idx < PUA_SPAN {
                    *used.get_mut(idx / 64)? |= 1u64 << (idx % 64);
                }
            }
        }
        for (word_idx, &word) in used.iter().enumerate() {
            if word != u64::MAX {
                let bit = word.trailing_ones();
                let offset = word_idx.checked_mul(64)?.checked_add(usize::try_from(bit).ok()?)?;
                if offset < PUA_SPAN {
                    return PUA_START.checked_add(u32::try_from(offset).ok()?);
                }
            }
        }
        None
    }
}

// Each live record reserves one future deletion. Removing a record always
// frees more space than the possible extra decimal digit of the revision.
fn validate_snapshot_size(
    revision: u64,
    bytes: usize,
    symbols: usize,
    entities: usize,
    alloc: Alloc<'_>,
) -> Result<(), ApiError> {
    let live = symbols.checked_add(entities).and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| ApiError::InvalidField {
            field: "revision",
            reason: core::convert::identity::<&str>("live record count exceeds revision range").into(),
        })?;
    if revision.checked_add(live).is_none() {
        return Err(ApiError::InvalidField {
            field: "revision",
            reason: core::convert::identity::<&str>("insufficient revisions to remove all records").into(),
        });
    }
    let commas = symbols.saturating_sub(1).saturating_add(entities.saturating_sub(1));
    let len = bytes.saturating_add(commas).saturating_add(protocol::snapshot_envelope(revision, alloc));
    if len > crate::MAX_MESSAGE_BYTES {
        return Err(ApiError::TooLarge { len, max: crate::MAX_MESSAGE_BYTES });
    }
    Ok(())
}

/// Sort references. Visit equal keys newest first so the last value wins.
fn normalize_attrs(attrs: &mut Vec<(String, String)>, alloc: Alloc<'_>) -> Result<(), AllocFailure> {
    if attrs.iter().zip(attrs.iter().skip(1)).all(|(a, b)| a.0 < b.0) {
        return Ok(());
    }
    // Reserve before moving pairs, then drop the references before their backing buffer.
    let output = LinearGuard::new(<Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(attrs.len())?, |v| v.drop_with_alloc_elems(alloc));
    let order = <Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(attrs.len())?;
    let mut input = LinearGuard::new(replace_linear(attrs, LinearGuard::dismiss(output)), |v| {
        v.drop_with_alloc_elems(alloc)
    });
    let mut order = LinearGuard::new(order, |v| v.drop_with(alloc));
    for entry in input.iter_mut().enumerate() {
        order.push(entry);
    }
    order.sort_unstable_by(|(i, a), (j, b)| a.0.cmp(&b.0).then_with(|| j.cmp(i)));
    for (_, pair) in order.iter_mut() {
        if attrs.last().map_or(true, |last| last.0 != pair.0) {
            attrs.push(replace_linear(*pair, (String::new(), String::new())));
        }
    }
    Ok(())
}

pub(crate) fn validate_symbol_source(
    source: &SymbolSource,
    alloc: Alloc<'_>,
) -> Result<(), ApiError> {
    match source {
        SymbolSource::Svg { markup, .. } => {
            if markup.as_str().trim().is_empty() {
                return Err(ApiError::InvalidField {
                    field: "svg",
                    reason: core::convert::identity::<&str>("svg markup must not be empty").into(),
                });
            }
            Ok(())
        }
        SymbolSource::FontGlyph { font_data_b64, codepoint, .. } => {
            if char::from_u32(*codepoint).is_none() {
                return Err(ApiError::InvalidField {
                    field: "glyph_codepoint",
                    reason: formatted(format_args!("0x{codepoint:X} is not a valid Unicode scalar value"), alloc),
                });
            }
            if let Some(b64) = font_data_b64 {
                validate_standard_base64(b64.as_str(), "font_data_b64", alloc)?;
            }
            Ok(())
        }
        SymbolSource::Png { data_b64 } => {
            validate_standard_base64(data_b64.as_str(), "data_b64", alloc)
        }
        SymbolSource::Text { text } => {
            if text.is_empty() {
                return Err(ApiError::InvalidField {
                    field: "text",
                    reason: core::convert::identity::<&str>("text symbol must not be empty").into(),
                });
            }
            Ok(())
        }
    }
}

/// Zero-allocation canonical base64 validation using `blaze_base64::STANDARD`.
pub(crate) fn validate_standard_base64(
    input: &str,
    field: &'static str,
    alloc: Alloc<'_>,
) -> Result<(), ApiError> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(ApiError::InvalidBase64 {
            field,
            reason: formatted(format_args!("length {} is not a multiple of 4", bytes.len()), alloc),
        });
    }

    let [prefix @ .., a, b, c, d] = bytes else {
        return Err(ApiError::InvalidBase64 {
            field,
            reason: core::convert::identity::<&str>("base64 payload must not be empty").into(),
        });
    };
    let tail = [*a, *b, *c, *d];
    let mut scratch = [0u8; 48];
    let mut offset = 0usize;
    for chunk in prefix.chunks(64) {
        if let Err(err) = blaze_base64::STANDARD_NO_PAD.decode_into(chunk, &mut scratch)
        {
            return Err(ApiError::InvalidBase64 {
                field,
                reason: formatted(format_args!("{err} (chunk offset {offset})"), alloc),
            });
        }
        offset = offset.saturating_add(chunk.len());
    }

    let mut tail_scratch = [0u8; 3];
    if let Err(err) = blaze_base64::STANDARD.decode_into(&tail, &mut tail_scratch) {
        return Err(ApiError::InvalidBase64 {
            field,
            reason: formatted(format_args!("{err} (at tail offset {offset})"), alloc),
        });
    }
    Ok(())
}

/// Helper to validate and construct a `File` entity id for RPC operations.
pub(crate) fn resolve_entity_id(
    kind: EntityKind,
    id: Option<&str>,
    dev: Option<u64>,
    ino: Option<u64>,
    alloc: Alloc<'_>,
) -> Result<EntityId, ApiError> {
    if dev.is_some() || ino.is_some() {
        if let (EntityKind::File, Some(d), Some(i)) = (kind, dev, ino) {
            let mut buf = [0; 48];
            let expected = format_u64_pair(d, i, &mut buf).ok_or_else(|| ApiError::InvalidField {
                field: "id", reason: core::convert::identity::<&str>("cannot format dev:ino").into(),
            })?;
            if id.map_or(false, |raw| raw != expected) {
                return Err(ApiError::InvalidField {
                    field: "id",
                    reason: core::convert::identity::<&str>("provided id does not match dev:ino").into(),
                });
            }
            return Ok(EntityId { kind, id: blaze_own::cap::try_to_owned(expected).map_err(ApiError::Allocation)? });
        }
        return Err(ApiError::InvalidField {
            field: "dev",
            reason: core::convert::identity::<&str>("dev and ino must occur together on file entities").into(),
        });
    }
    let raw = id.filter(|s| !s.is_empty()).ok_or_else(|| ApiError::InvalidField {
        field: "id",
        reason: core::convert::identity::<&str>("missing or empty id").into(),
    })?;
    Ok(EntityId { kind, id: blaze_own::cap::try_to_owned(raw).map_err(ApiError::Allocation)? })
}
