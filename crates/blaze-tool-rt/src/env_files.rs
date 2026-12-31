//! Atomic sibling-tool file replacements.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

pub const REPLACEMENT_LOCK_FILE: &str = ".blaze-write.lock";

fn replacement_lock(path: &Path) -> io::Result<File> {
    if path.file_name().is_none_or(|name| name == REPLACEMENT_LOCK_FILE) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "cannot replace lock file"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    let lock =
        OpenOptions::new().write(true).create(true).open(parent.join(REPLACEMENT_LOCK_FILE))?;
    lock.lock()?;
    Ok(lock)
}

/// Write and sync a sibling before replacing the destination under a stable lock inode.
pub fn replace_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let _lock = replacement_lock(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing parent"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::replace_synced;

    #[test]
    fn replacement_keeps_file_when_lock_is_targeted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blaze.lock");
        replace_synced(&path, b"before").unwrap();
        assert!(replace_synced(&dir.path().join(".blaze-write.lock"), b"bad").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"before");
        replace_synced(&path, b"after").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"after");
    }
}
