//! Temporary test directories, cleaned up by `tempfile` on drop.

use std::path::{Path, PathBuf};
#[cfg(test)]
use std::{env, io};

/// [`base_in`] and [`platform`]: the temporary directory from values its caller read.
mod given;

pub use given::base_in;
#[cfg(unix)]
pub use given::platform;

/// The system's temporary directory: `TMPDIR` where it is set and not empty, else the
/// platform's ([`platform`]: `/tmp` on Linux, the user's under `/var/folders` on macOS). Only
/// [`TempDir`] and what makes a temporary file next to it read it.
///
/// Ambient (rule 75): reads this process's environment from nowhere. The capability form is
/// [`base_in`] of the `TMPDIR` its caller read from its `Env`. Deleted by batch P5-temp once
/// its callers have moved.
#[cfg(test)]
pub(crate) fn base() -> PathBuf {
    #[cfg(unix)]
    {
        base_in(env::var_os("TMPDIR").as_deref().map(Path::new), &platform())
    }
    #[cfg(not(unix))]
    {
        env::temp_dir()
    }
}

/// A new directory under [`base`], removed with all it holds when this drops.
#[derive(Debug)]
#[cfg(test)]
pub(crate) struct TempDir {
    inner: tempfile::TempDir,
}

#[cfg(test)]
impl TempDir {
    /// Exclusively create an empty directory; the prefix must be a filename fragment.
    pub(crate) fn new(prefix: &str) -> io::Result<TempDir> {
        TempDir::new_in(&base(), prefix, false)
    }

    /// A new directory under [`base`] for a Unix socket. Its whole path must fit in
    /// the socket address (104 bytes on macOS, 108 on Linux), leaving room for the
    /// separator, socket filename and terminating NUL.
    #[cfg(test)]
    pub(crate) fn for_socket(prefix: &str) -> io::Result<TempDir> {
        TempDir::new_in(&base(), prefix, true)
    }

    fn new_in(base: &Path, prefix: &str, compact: bool) -> io::Result<TempDir> {
        if prefix.contains(['/', '\\', '\0'])
            || prefix.contains("..")
            || (cfg!(windows) && prefix.contains(':'))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid temporary directory prefix",
            ));
        }
        if !base.is_dir() {
            std::fs::create_dir_all(base).map_err(|e| named(base, "could not be made", e))?;
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(prefix);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let inner = builder.tempdir_in(base)?;
        #[cfg(unix)]
        if compact && inner.path().as_os_str().len() >= 96 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket directory path too long",
            ));
        }
        #[cfg(not(unix))]
        let _ = compact;
        Ok(TempDir { inner })
    }

    /// A new directory as [`TempDir::new`] makes it, for a test: a failure to make it fails
    /// the test, naming the directory.
    pub(crate) fn for_test(prefix: &str) -> TempDir {
        match TempDir::new(prefix) {
            Ok(dir) => dir,
            Err(e) => std::panic::resume_unwind(Box::new(format!("a test's directory: {e}"))),
        }
    }

    pub(crate) fn path(&self) -> &Path {
        self.inner.path()
    }
}

#[cfg(test)]
impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

#[cfg(test)]
impl AsRef<std::ffi::OsStr> for TempDir {
    fn as_ref(&self) -> &std::ffi::OsStr {
        self.path().as_os_str()
    }
}

/// The guard reads as the directory's path (`&*dir`, `dir.display()`), so it is passed where a
/// `&Path` is wanted and lives to the end of what made it.
#[cfg(test)]
impl core::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        self.path()
    }
}

#[cfg(test)]
#[cfg(test)]
fn named(path: &Path, what: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{} {what}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::{TempDir, io};
    use crate::ok;
    #[cfg(unix)]
    use crate::some;

    #[test]
    fn a_new_directory_does_not_reuse_an_existing_one() {
        let root = TempDir::for_test("temp-collision-");
        let base = root.join("nested/base");
        let first = ok(TempDir::new_in(&base, "dir-", false));
        let marker = first.join("marker");
        ok(std::fs::write(&marker, b"keep"));
        let sibling = ok(TempDir::new_in(&base, "dir-", false));
        assert_ne!(first.path(), sibling.path());
        assert_eq!(sibling.path().parent(), Some(base.as_path()));
        drop(sibling);
        assert_eq!(ok(std::fs::read(marker)), b"keep");
    }

    #[test]
    fn invalid_prefixes_are_rejected_before_creating_the_base() {
        let root = TempDir::for_test("temp-prefix-");
        let base = root.join("missing");
        for prefix in ["a/b", "a\\b", "a..b", "a\0b"] {
            assert_eq!(
                TempDir::new_in(&base, prefix, false).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        assert!(!base.exists());
    }

    #[cfg(unix)]
    #[test]
    fn socket_names_are_compact_and_leave_room_for_a_filename() {
        let dir = ok(TempDir::for_socket("sock-"));
        let name = some(some(dir.file_name()).to_str());
        assert!(name.starts_with("sock-"));
        let err = TempDir::for_socket(&"x".repeat(96)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_is_private_at_creation() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::for_test("temp-private-");
        assert_eq!(ok(dir.path().metadata()).permissions().mode() & 0o077, 0);
    }

    /// Invariant: a `TempDir` is a new empty directory of its own, and is gone, with what
    /// it held, once dropped.
    #[test]
    fn a_dir_is_fresh_and_gone_once_dropped() {
        let first = TempDir::for_test("blaze-core-temp-");
        let second = TempDir::for_test("blaze-core-temp-");
        assert_ne!(first.path(), second.path());
        assert!(first.path().is_dir());
        assert_eq!(ok(std::fs::read_dir(first.path())).count(), 0);
        ok(std::fs::create_dir_all(first.join("a/b")));
        ok(std::fs::write(first.join("a/b/c"), b"x"));
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists(), "{} outlived its TempDir", path.display());
        assert!(second.path().is_dir());
    }
}
