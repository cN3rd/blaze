//! Validate checkout paths and walk a checkout without following symlinks.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::entry::CliError;

const MAX_NAME_LEN: usize = 255;
const MAX_PATH_LEN: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub enum Checkout {
    Here,
    Under(PathBuf),
}

pub fn checkout(raw: Option<&str>) -> io::Result<Checkout> {
    let Some(raw) = raw else { return Ok(Checkout::Here) };
    if raw.is_empty() || raw.starts_with('/') || raw.contains('\\') {
        return Err(invalid_path());
    }
    let canonical = raw
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/");
    if canonical.is_empty() {
        return Ok(Checkout::Here);
    }
    checked_path(&canonical).map(Checkout::Under)
}

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid checkout path")
}

pub fn checked_path(raw: &str) -> io::Result<PathBuf> {
    if raw.is_empty()
        || raw.len() > MAX_PATH_LEN
        || raw.contains('\\')
        || raw.contains('\0')
        || raw
            .split('/')
            .any(|part| part.len() > MAX_NAME_LEN || part.as_bytes().get(1) == Some(&b':'))
        || Path::new(raw).components().any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(invalid_path());
    }
    Ok(PathBuf::from(raw))
}

pub fn file_location(root: &Path, raw: &str) -> Result<(PathBuf, PathBuf), CliError> {
    if raw.len() > MAX_PATH_LEN {
        return Err(CliError::Usage("file path exceeds the path limit"));
    }
    let path = Path::new(raw);
    let leaf = path.file_name().ok_or(CliError::Usage("expected a file path"))?;
    let parent = path.parent().unwrap_or(Path::new(""));
    let dir = if path.is_absolute() { parent.to_path_buf() } else { root.join(parent) };
    if !path.is_absolute() {
        checked_path(raw).map_err(CliError::Path)?;
    } else if parent
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(CliError::Usage("absolute path must be canonical"));
    }
    Ok((dir, PathBuf::from(leaf)))
}

#[derive(Clone, Copy, Debug)]
pub struct WalkLimits {
    pub folders: u64,
    pub entries: u64,
    pub depth: u64,
}

#[derive(Debug)]
pub enum WalkFailure<E> {
    Fs(io::Error),
    Visit(E),
    Absent(PathBuf),
    Limit(&'static str),
}

pub fn walk_confined<E>(
    dir: &Path,
    start: Option<&Path>,
    limits: WalkLimits,
    mut visit: impl FnMut(PathBuf, fs::FileType, u64) -> Result<bool, E>,
) -> Result<(), WalkFailure<E>> {
    let mut folders = limits
        .folders
        .checked_sub(1)
        .ok_or(WalkFailure::Limit("checkout folder limit exceeded"))?;
    let mut remaining = limits.entries;
    let mut pending = vec![(start.map(Path::to_path_buf).unwrap_or_default(), 0)];
    while let Some((folder, depth)) = pending.pop() {
        let listing = dir.join(&folder);
        let meta = fs::symlink_metadata(&listing).map_err(WalkFailure::Fs)?;
        if !meta.is_dir() {
            return Err(WalkFailure::Absent(folder));
        }
        let entries = fs::read_dir(&listing).map_err(WalkFailure::Fs)?;
        let mut children = Vec::new();
        for entry in entries {
            let entry = entry.map_err(WalkFailure::Fs)?;
            let name = entry.file_name();
            let leaf =
                checked_path(name.to_str().ok_or(WalkFailure::Limit("non-UTF-8 checkout entry"))?)
                    .map_err(WalkFailure::Fs)?;
            let path = folder.join(leaf);
            if path.as_os_str().len() > MAX_PATH_LEN {
                return Err(WalkFailure::Limit("checkout path length limit exceeded"));
            }
            remaining = remaining
                .checked_sub(1)
                .ok_or(WalkFailure::Limit("checkout entry limit exceeded"))?;
            let meta = fs::symlink_metadata(entry.path()).map_err(WalkFailure::Fs)?;
            if visit(path.clone(), meta.file_type(), meta.len()).map_err(WalkFailure::Visit)?
                && meta.is_dir()
            {
                if depth >= limits.depth {
                    return Err(WalkFailure::Limit("checkout depth limit exceeded"));
                }
                folders = folders
                    .checked_sub(1)
                    .ok_or(WalkFailure::Limit("checkout folder limit exceeded"))?;
                children.push((path, depth + 1));
            }
        }
        children.reverse();
        pending.extend(children);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Checkout, checked_path, checkout};
    use std::path::PathBuf;

    #[test]
    fn checkout_normalizes_and_refuses_escape() {
        assert_eq!(checkout(None).unwrap(), Checkout::Here);
        assert_eq!(checkout(Some("./")).unwrap(), Checkout::Here);
        assert_eq!(checkout(Some("a//./b/")).unwrap(), Checkout::Under(PathBuf::from("a/b")));
        for path in ["", "/etc", "../x", "a/../b", "C:/src"] {
            assert!(checkout(Some(path)).is_err(), "{path}");
        }
        assert!(checked_path("a/b").is_ok());
    }
}
