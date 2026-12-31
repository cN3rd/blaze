//! Durable publication of an immutable CAS record. The file is synced before its name is
//! changed; the destination directory is synced before success is reported.

use std::{io, path::Path};

use crate::{Key, storage::Storage};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CasPublished {
    pub key: Key,
    pub bytes: u64,
}

/// Publishes a record from a private temporary path. The names must differ. For nested paths
/// the destination's parent is made and synced by `Storage::write`.
pub fn publish(
    storage: &impl Storage,
    dir: &Path,
    tmp: &Path,
    final_name: &Path,
    key: Key,
    bytes: &[u8],
) -> io::Result<CasPublished> {
    if tmp == final_name || tmp.as_os_str().is_empty() || final_name.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "temporary and published file names must differ",
        ));
    }
    if tmp.components().count() != 1 || final_name.components().count() != 1 {
        storage.write(&dir.join(final_name), bytes)?;
    } else {
        let tmp = dir.join(tmp);
        let final_name = dir.join(final_name);
        storage.write_unsynced(&tmp, bytes)?;
        storage.sync_existing(&tmp)?;
        storage.rename_unsynced(&tmp, &final_name)?;
        storage.sync_dir(dir)?;
    }
    Ok(CasPublished { key, bytes: bytes.len() as u64 })
}

#[cfg(test)]
mod tests {
    use super::publish;
    use crate::{
        Key,
        storage::{FaultStorage, Storage},
    };
    use std::path::Path;

    #[test]
    fn cas_publish_keeps_the_destination_on_failure_and_syncs_before_rename() {
        let disk = FaultStorage::seeded(17);
        let dir = Path::new("cas");
        let tmp = Path::new("temp");
        let final_name = Path::new("record");
        let key = Key(blaze_ids::ContentId([1; 32]));
        disk.write(&dir.join(final_name), b"old").unwrap();
        assert!(publish(&disk, dir, final_name, final_name, key, b"new").is_err());
        assert_eq!(disk.contents(&dir.join(final_name)), b"old");
        disk.fail_syncs(dir);
        assert!(publish(&disk, dir, tmp, final_name, key, b"new").is_err());
        assert_eq!(disk.contents(&dir.join(final_name)), b"old");
        disk.repair_syncs();
        assert_eq!(publish(&disk, dir, tmp, final_name, key, b"new").unwrap().bytes, 3);
        disk.crash();
        assert_eq!(disk.contents(&dir.join(final_name)), b"new");
        assert!(!disk.exists(&dir.join(tmp)));
    }

    #[test]
    fn cas_publish_nested_paths_sync_their_parents() {
        let disk = FaultStorage::seeded(19);
        let dir = Path::new("cas");
        let target = Path::new("a/b/record");
        let key = Key(blaze_ids::ContentId([2; 32]));
        publish(&disk, dir, Path::new("tmp"), target, key, b"nested").unwrap();
        disk.crash();
        assert_eq!(disk.contents(&dir.join(target)), b"nested");
    }
}
