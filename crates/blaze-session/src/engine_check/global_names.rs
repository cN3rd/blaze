//! A closed scope can be reused before its ordinary record key is known. The
//! global key covers its inputs. Package its expansion records as well so that
//! a different checkout never depends on the original answer's reach indexes.

use blaze_build::compiled_world::{
    SealedShardBuf, SealedShardView, ShardImportEntry, ShardItem, ShardMountSet,
    item_key_from_content_id,
};
use blaze_drive::{Key, Name, record::Stored};
use blaze_engine::Task;
use blaze_ids::ContentId;
use blaze_run::guarded::GuardedVec;
use blaze_scope::expansion_records::Directory;

use crate::{CliError, names::Resolved, store::Store};

fn item(id: ContentId, payload: &[u8]) -> ShardItem<'_> {
    let content_hash = blaze_ids::Hasher::new("blaze global scope payload")
        .id(&id)
        .update(payload)
        .finish()
        .fingerprint()
        .0;
    ShardItem { key: item_key_from_content_id(id), content_hash, payload }
}

fn scope(
    bytes: &[u8],
    name: Name,
    source: ContentId,
) -> Result<(ContentId, &[u8], Directory<'_>), CliError> {
    let Ok(Stored::Whole(record)) = blaze_drive::record::open(bytes) else {
        return Err(CliError::Text { what: "invalid drive record in global Names shard" });
    };
    if record.name != name || record.source != source {
        return Err(CliError::Text { what: "global Names shard belongs to another crate" });
    }
    if record.out == crate::work::failed_out() {
        return Err(CliError::Text { what: "global Names shard contains a failed resolution" });
    }
    let parts = crate::names::sections::sections(record.payload)
        .map_err(|_| CliError::Text { what: "invalid sections in global Names shard" })?;
    let directory = Directory::open(parts.expansions).map_err(|_| CliError::Text {
        what: "invalid expansion directory in global Names shard",
    })?;
    Ok((record.out, record.payload, directory))
}

fn children(directory: &Directory<'_>) -> Result<GuardedVec<ContentId>, CliError> {
    let mut keys = GuardedVec::with_capacity(directory.len());
    for at in 0..directory.len() {
        let child = directory
            .entry_at(at)
            .map_err(|_| CliError::Text { what: "invalid global Names expansion entry" })?;
        keys.push(child.record);
    }
    keys.sort_unstable();
    keys.dedup();
    if u32::try_from(keys.len()) != Ok(directory.records()) {
        return Err(CliError::Text { what: "inconsistent global Names expansion directory" });
    }
    Ok(keys)
}

pub(crate) fn probe(
    store: &mut dyn Store<'_>,
    key: Key,
    task: &Task,
) -> Result<Option<Resolved>, CliError> {
    let Some(held) = store.get(key)? else { return Ok(None) };
    let view = SealedShardView::from_bytes(held.bytes)
        .map_err(|_| CliError::Text { what: "cannot open sealed global Names shard" })?;
    let mut mounts = ShardMountSet::new();
    mounts
        .mount(key.0, view)
        .map_err(|_| CliError::Text { what: "cannot mount global Names shard" })?;
    let read = |id: ContentId| {
        let import = ShardImportEntry {
            source_shard: key.0.0,
            item_key: item_key_from_content_id(id).0,
            local_slot: 0,
            kind: 0,
            flags: 0,
        };
        let reference = mounts
            .resolve(&import)
            .map_err(|_| CliError::Text { what: "missing global Names export" })?;
        let found = mounts
            .item(reference)
            .ok_or_else(|| CliError::Text { what: "invalid global Names local index" })?;
        if found.content_hash != item(id, found.payload).content_hash {
            return Err(CliError::Text { what: "wrong payload under a global Names export key" });
        }
        Ok(found.payload)
    };
    let (out, payload, directory) = scope(read(key.0)?, task.planned.name, task.planned.source)?;
    let mut extras = crate::work::Extras::none();
    extras.calls = u32::try_from(directory.len())
        .map_err(|_| CliError::Text { what: "too many global Names expansions" })?;
    for child in children(&directory)? {
        let bytes = read(child)?;
        // These bytes will be published independently under the directory's full key.
        if blaze_scope::expansion_records::record_key(bytes) != child {
            return Err(CliError::Text {
                what: "wrong expansion record key in global Names shard",
            });
        }
        extras.records.push((child, (bytes).to_vec()));
    }
    Ok(Some(crate::names::resolved_from_host_sysroot(
        std::boxed::Box::<[_]>::from(payload),
        out,
        extras,
    )))
}

/// A fresh global scope is mounted before its dependents are released. The
/// coordinator retains the sealed buffer until the answer commit.
pub(crate) struct Fresh {
    pub(crate) key: Key,
    pub(crate) buffer: SealedShardBuf,
}

impl Fresh {
    pub(crate) fn seal(
        key: Key,
        head: &[u8],
        payload: &[u8],
        extras: &crate::work::Extras,
    ) -> Result<Self, CliError> {
        let len = head
            .len()
            .checked_add(payload.len())
            .filter(|&n| isize::try_from(n).is_ok())
            .ok_or_else(|| CliError::Text {
                what: "global Names record exceeds the address space",
            })?;
        let mut record = GuardedVec::with_capacity(len);
        record.extend_from_slice(head);
        record.extend_from_slice(payload);
        let count = extras
            .records
            .len()
            .checked_add(1)
            .ok_or_else(|| CliError::Text { what: "global Names record count overflow" })?;
        let mut rows = GuardedVec::with_capacity(count);
        rows.push(item(key.0, &record));
        for (id, bytes) in extras.records.iter() {
            rows.push(item(*id, bytes));
        }
        // Extras already have unique full keys. Refuse collisions of their
        // shortened item keys even if the payloads happen to be identical.
        rows.sort_unstable_by_key(|row| row.key);
        let buffer = SealedShardBuf::new(&rows, &[])
            .map_err(|_| CliError::Text { what: "cannot seal global Names and expansions" })?;
        Ok(Self { key, buffer })
    }

    pub(crate) fn mount(&self) -> Result<&[u8], CliError> {
        let mut mounts = ShardMountSet::new();
        mounts
            .mount(self.key.0, self.buffer.view())
            .map_err(|_| CliError::Text { what: "cannot mount newly sealed global Names shard" })?;
        let import = ShardImportEntry {
            source_shard: self.key.0.0,
            item_key: item_key_from_content_id(self.key.0).0,
            local_slot: 0,
            kind: 0,
            flags: 0,
        };
        let reference = mounts
            .resolve(&import)
            .map_err(|_| CliError::Text { what: "missing newly sealed global Names scope" })?;
        mounts
            .item(reference)
            .map(|row| row.payload)
            .ok_or_else(|| CliError::Text { what: "invalid newly sealed global Names index" })
    }
}
