//! Per-installation key for local environment-variable digests.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;

use blaze_ids::Hasher;

pub const ENV_SECRET_LEN: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EnvSecret([u8; ENV_SECRET_LEN]);

impl fmt::Debug for EnvSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EnvSecret(<redacted>)")
    }
}

impl EnvSecret {
    pub const fn from_bytes(bytes: [u8; ENV_SECRET_LEN]) -> Self {
        Self(bytes)
    }
    pub const fn as_bytes(&self) -> &[u8; ENV_SECRET_LEN] {
        &self.0
    }
    pub fn hash_env_opt(&self, domain: &'static str, value: Option<&[u8]>) -> [u8; 32] {
        let mut h = Hasher::new_keyed(&self.0, domain);
        h.opt_part(value);
        h.finish().0
    }
}

#[derive(Debug)]
pub enum EnvSecretError {
    Io(io::Error),
    NotAFile,
    BadLength { got: usize },
    OpenMode { mode: u32 },
}

impl fmt::Display for EnvSecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "BLAZE_HOME/env-secret: {error}"),
            Self::NotAFile => f.write_str("BLAZE_HOME/env-secret is not a regular file"),
            Self::BadLength { got } => {
                write!(f, "BLAZE_HOME/env-secret has {got} bytes, expected 32")
            }
            Self::OpenMode { mode } => {
                write!(f, "BLAZE_HOME/env-secret has permissions {mode:04o}, expected owner-only")
            }
        }
    }
}
impl std::error::Error for EnvSecretError {}
impl From<io::Error> for EnvSecretError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn read_existing(path: &Path) -> Result<Option<EnvSecret>, EnvSecretError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if !meta.file_type().is_file() {
        return Err(EnvSecretError::NotAFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = meta.mode() & 0o7777;
        if mode & 0o077 != 0 {
            return Err(EnvSecretError::OpenMode { mode });
        }
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?.take(ENV_SECRET_LEN as u64 + 1).read_to_end(&mut bytes)?;
    let data: [u8; ENV_SECRET_LEN] = bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| EnvSecretError::BadLength { got: bytes.len() })?;
    Ok(Some(EnvSecret(data)))
}

/// The lock is a stable sibling: a second creator observes the first one's published key.
pub fn load_or_create(home: &Path) -> Result<EnvSecret, EnvSecretError> {
    let path = home.join(blaze_paths::home::names::ENV_SECRET);
    if let Some(secret) = read_existing(&path)? {
        return Ok(secret);
    }
    let lock = OpenOptions::new().write(true).create(true).open(home.join("env-secret.lock"))?;
    lock.lock()?;
    if let Some(secret) = read_existing(&path)? {
        return Ok(secret);
    }
    let mut secret = [0u8; ENV_SECRET_LEN];
    for chunk in secret.chunks_exact_mut(8) {
        chunk.copy_from_slice(&std::random::random::<u64>(..).to_le_bytes());
    }
    let mut temp = tempfile::NamedTempFile::new_in(home)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    temp.write_all(&secret)?;
    temp.as_file().sync_all()?;
    temp.persist(&path).map_err(|error| EnvSecretError::Io(error.error))?;
    fs::File::open(home)?.sync_all()?;
    Ok(EnvSecret(secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persists_private_key_and_rejects_corruption() {
        let home = tempfile::tempdir().unwrap();
        let first = load_or_create(home.path()).unwrap();
        assert_eq!(load_or_create(home.path()).unwrap(), first);
        assert_eq!(fs::read(home.path().join("env-secret")).unwrap().len(), ENV_SECRET_LEN);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = home.path().join("env-secret");
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
            assert!(matches!(load_or_create(home.path()), Err(EnvSecretError::OpenMode { .. })));
        }
    }

    #[test]
    fn rejects_short_key() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("env-secret");
        fs::write(&path, [1; 16]).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(matches!(load_or_create(home.path()), Err(EnvSecretError::BadLength { got: 16 })));
    }
}
