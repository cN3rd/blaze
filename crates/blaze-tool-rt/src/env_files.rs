//! Local version cache reads and atomic sibling-tool file replacements.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use crate::cli_util::env_var;
use crate::entry::CliError;
use crate::home::HomeRoot;

pub const REPO_LOCK_FILE: &str = "blaze.lock";
pub const GLOBAL_LOCK_FILE: &str = "env.lock";
pub const LATEST_STABLE_FILE: &str = "latest-stable.json";
pub const MAX_ENV_FILE_BYTES: usize = 16 * 1024 * 1024;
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

pub fn read_opt_env(name: &str) -> Option<String> {
    env_var(name).ok().flatten().filter(|value| !value.is_empty())
}

pub fn open_blaze_home_dir() -> Option<std::path::PathBuf> {
    let blaze = crate::cli_util::blaze_home().ok()?;
    let user = crate::cli_util::user_home().ok()?;
    HomeRoot::resolve(blaze.as_deref(), user.as_deref())?.open_dir().ok()
}

/// Only absence is optional; changes and oversized files fail explicitly.
pub fn read_opt_file<E>(dir: &Path, rel_name: &str) -> Result<Option<String>, CliError<E>> {
    if rel_name.is_empty()
        || Path::new(rel_name).is_absolute()
        || Path::new(rel_name)
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(CliError::Usage("invalid relative filename"));
    }
    let path = dir.join(rel_name);
    let before = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(CliError::Fs(error)),
    };
    if !before.is_file() {
        return Err(CliError::UsageText(crate::cli_util::format_usage_text(&format_args!(
            "{rel_name} must be a regular file"
        ))));
    }
    if before.len() > MAX_ENV_FILE_BYTES as u64 {
        return Err(CliError::UsageText(crate::cli_util::format_usage_text(&format_args!(
            "{rel_name} exceeds {MAX_ENV_FILE_BYTES} bytes"
        ))));
    }
    let mut bytes = Vec::new();
    File::open(&path)?.take(MAX_ENV_FILE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    let after = fs::symlink_metadata(&path)?;
    if bytes.len() as u64 != before.len()
        || after.len() != before.len()
        || after.modified().ok() != before.modified().ok()
    {
        return Err(CliError::Usage("file changed while reading"));
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| CliError::Usage("invalid UTF-8 in environment file"))
}

#[cfg(test)]
mod tests {
    use super::{MAX_ENV_FILE_BYTES, read_opt_file, replace_synced};
    use core::convert::Infallible;

    #[test]
    fn oversized_env_file_is_rejected_before_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = std::fs::File::create(dir.path().join("blaze.lock")).unwrap();
        file.set_len(MAX_ENV_FILE_BYTES as u64 + 1).unwrap();
        assert!(read_opt_file::<Infallible>(dir.path(), "blaze.lock").is_err());
    }

    #[test]
    fn replacement_keeps_file_when_lock_is_targeted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blaze.lock");
        replace_synced(&path, b"before").unwrap();
        assert!(replace_synced(&dir.path().join(".blaze-write.lock"), b"bad").is_err());
        assert_eq!(
            read_opt_file::<Infallible>(dir.path(), "blaze.lock").unwrap().as_deref(),
            Some("before")
        );
        replace_synced(&path, b"after").unwrap();
        assert_eq!(
            read_opt_file::<Infallible>(dir.path(), "blaze.lock").unwrap().as_deref(),
            Some("after")
        );
    }
}
