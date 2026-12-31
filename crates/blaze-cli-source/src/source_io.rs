//! Bounded workspace source and installed-binary reads.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const MAX_HOST_BINARY: u64 = 512 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadFileError {
    InvalidPath,
    Os(rustix::io::Errno),
}

impl std::fmt::Display for ReadFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPath => f.write_str("invalid host binary path"),
            Self::Os(error) => write!(f, "{error}"),
        }
    }
}

fn host_io(error: io::Error) -> ReadFileError {
    ReadFileError::Os(rustix::io::Errno::from_raw_os_error(error.raw_os_error().unwrap_or(5)))
}

/// The bulk reader was retired; no fixed-slot I/O is performed by this loader.
#[derive(Clone, Copy, Debug, Default)]
pub struct BulkStats {
    pub fixed_reads: u64,
    pub fixed_writes: u64,
    pub mmap_ro_maps: u64,
    pub short_io_retries: u64,
}

pub fn workspace_bulk_stats() -> BulkStats {
    BulkStats::default()
}

pub struct WorkspaceSourceLoader {
    root: PathBuf,
}

fn checked(root: &Path, rel: &Path) -> io::Result<PathBuf> {
    if rel.as_os_str().is_empty()
        || rel.components().any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path must be relative to its workspace root",
        ));
    }
    Ok(root.join(rel))
}

impl WorkspaceSourceLoader {
    pub fn open(root: &Path) -> Self {
        Self { root: root.to_owned() }
    }

    pub fn root_name(&self) -> &Path {
        &self.root
    }

    pub fn read_source_bytes(
        &mut self,
        path: &Path,
        len: u64,
        into: &mut Vec<u8>,
    ) -> io::Result<usize> {
        let file = fs::File::open(checked(&self.root, path)?)?;
        if file.metadata()?.len() != len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "source changed since listing"));
        }
        let size = usize::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "source is too large"))?;
        let mut read = Vec::new();
        file.take(len + 1).read_to_end(&mut read)?;
        if read.len() != size {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "source changed while reading"));
        }
        into.extend_from_slice(&read);
        Ok(size)
    }

    pub fn read_batch_utf8_lenient(
        &mut self,
        rel_paths: &[&str],
        max_file_bytes: usize,
        max_total_bytes: usize,
        total_bytes: &mut usize,
        read_buf: &mut Vec<u8>,
        mut on_file: impl FnMut(usize, &str),
    ) {
        for (index, raw) in rel_paths.iter().enumerate() {
            if *total_bytes >= max_total_bytes {
                break;
            }
            let Ok(path) = checked(&self.root, Path::new(raw)) else { continue };
            let Ok(meta) = fs::metadata(&path) else { continue };
            let Ok(len) = usize::try_from(meta.len()) else { continue };
            if !meta.is_file() || len > max_file_bytes || len > max_total_bytes - *total_bytes {
                continue;
            }
            read_buf.clear();
            if fs::File::open(path)
                .and_then(|file| file.take(meta.len() + 1).read_to_end(read_buf))
                .ok()
                != Some(len)
            {
                continue;
            }
            let Ok(text) = std::str::from_utf8(read_buf) else { continue };
            *total_bytes += len;
            on_file(index, text);
        }
    }
}

pub fn read_host_file_bytes(path: &str) -> Result<Vec<u8>, ReadFileError> {
    if path.is_empty() || path.as_bytes().contains(&0) {
        return Err(ReadFileError::InvalidPath);
    }
    let file = fs::File::open(path).map_err(host_io)?;
    if file.metadata().map_err(host_io)?.len() > MAX_HOST_BINARY {
        return Err(ReadFileError::Os(rustix::io::Errno::FBIG));
    }
    let mut bytes = Vec::new();
    file.take(MAX_HOST_BINARY + 1).read_to_end(&mut bytes).map_err(host_io)?;
    if bytes.len() as u64 > MAX_HOST_BINARY {
        return Err(ReadFileError::Os(rustix::io::Errno::FBIG));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_skips_invalid_paths_and_limits_total() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("one.rs"), "first").unwrap();
        fs::write(dir.path().join("two.rs"), "second").unwrap();
        let mut loader = WorkspaceSourceLoader::open(dir.path());
        let mut total = 0;
        let mut buffer = Vec::new();
        let mut found = Vec::new();
        loader.read_batch_utf8_lenient(
            &["../outside", "one.rs", "two.rs"],
            10,
            10,
            &mut total,
            &mut buffer,
            |i, text| found.push((i, text.to_owned())),
        );
        assert_eq!(found, [(1, "first".to_owned())]);
        assert_eq!(total, 5);
    }
}
