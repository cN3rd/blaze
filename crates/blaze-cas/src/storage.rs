//! Synchronous file operations at the persistent store's IO boundary.
//! Paths are relative to the backend's root. A read mapping must not overlap an in-place
//! write or truncation; replace published files by renaming another file over them.

use std::{
    io,
    path::{Path, PathBuf},
};

pub use blaze_core::{Boot, Extent, LockMode, NoBoot};

#[cfg(test)]
mod every_cut;
mod executor;
pub mod fault;
#[allow(unsafe_code)]
pub mod standard;
pub use executor::StorageExecutor;
pub use executor::StoreIo;
#[cfg(test)]
pub use executor::{FaultIo, Faults};
pub use fault::{FaultStorage, SECTOR};
pub use standard::StdStorage;

/// The metadata needed by store listing and head identity checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub len: u64,
    pub dir: bool,
    pub modified_ns: u64,
    pub changed_ns: u64,
    pub ino: u64,
    pub dev: u64,
}

/// A held lock; dropping it also unlocks it.
pub struct Lock(Box<dyn Send + Sync>);

#[derive(Debug, PartialEq, Eq)]
pub enum LockResult {
    Locked(Lock),
    Contended,
}

impl std::fmt::Debug for Lock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lock")
    }
}

impl PartialEq for Lock {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(&*self.0, &*other.0)
    }
}
impl Eq for Lock {}

/// Shared, read-only bytes; the file's length at map time bounds the slice.
pub struct Map {
    inner: MapInner,
    start: usize,
    len: usize,
}

enum MapInner {
    File(memmap2::Mmap),
    Bytes(Vec<u8>),
}

impl Map {
    pub fn bytes(&self) -> &[u8] {
        match &self.inner {
            MapInner::File(map) => &map[self.start..self.start + self.len],
            MapInner::Bytes(bytes) => &bytes[self.start..self.start + self.len],
        }
    }
}

impl AsRef<[u8]> for Map {
    fn as_ref(&self) -> &[u8] {
        self.bytes()
    }
}

/// One writer of a new, zero-initialized file; dropping it publishes its writes to the
/// page cache, not to stable storage. Call `sync` or `barrier` as appropriate.
pub struct MapWrite(MapWriteInner);

impl std::fmt::Debug for MapWrite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MapWrite")
    }
}

enum MapWriteInner {
    File(memmap2::MmapMut),
    Bytes(Vec<u8>, Option<Box<dyn FnOnce(Vec<u8>) + Send + Sync>>),
}

impl MapWrite {
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        match &mut self.0 {
            MapWriteInner::File(map) => map,
            MapWriteInner::Bytes(bytes, _) => bytes,
        }
    }
}

impl AsRef<[u8]> for MapWrite {
    fn as_ref(&self) -> &[u8] {
        match &self.0 {
            MapWriteInner::File(map) => map,
            MapWriteInner::Bytes(bytes, _) => bytes,
        }
    }
}

impl AsMut<[u8]> for MapWrite {
    fn as_mut(&mut self) -> &mut [u8] {
        self.bytes_mut()
    }
}

impl Drop for MapWrite {
    fn drop(&mut self) {
        if let MapWriteInner::Bytes(bytes, back) = &mut self.0
            && let Some(back) = back.take()
        {
            back(std::mem::take(bytes));
        }
    }
}

/// The synchronous operations used by the store. Durability is explicit: a file sync never
/// makes its name durable; a directory sync does. A barrier orders bytes before later writes
/// and names, without itself making them durable. `write` and `rename` wait for publication.
pub trait Storage: Send + Sync {
    /// One positioned read; 0 means EOF, and the implementation may return a short read.
    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize>;
    /// All bytes; a missing file returns an empty vector.
    fn read_all(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()>;
    fn write_unsynced(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn barrier(&self, path: &Path) -> io::Result<()>;
    /// Sync the file's bytes, making a missing file (not its name) if necessary.
    fn sync(&self, path: &Path) -> io::Result<()>;
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
    fn truncate(&self, path: &Path, len: u64) -> io::Result<()>;
    fn truncate_existing(&self, path: &Path, len: u64) -> io::Result<()>;
    fn sync_existing(&self, path: &Path) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn rename_unsynced(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    fn stat(&self, path: &Path) -> io::Result<Option<FileFacts>>;
    /// Read bytes and inode from one open file; a concurrent replacement must not mix them.
    fn read_identity(&self, path: &Path, len: usize) -> io::Result<Option<(FileFacts, Vec<u8>)>> {
        let Some(facts) = self.stat(path)? else {
            return Ok(None);
        };
        let mut bytes = vec![0; len];
        let got = self.read_up_to_at(path, 0, &mut bytes)?;
        bytes.truncate(got);
        Ok(Some((facts, bytes)))
    }

    fn lock(&self, path: &Path, mode: LockMode) -> io::Result<LockResult>;
    fn unlock(&self, lock: Lock) -> io::Result<()> {
        drop(lock);
        Ok(())
    }
    fn map(&self, path: &Path, extent: Extent) -> io::Result<Map>;
    fn map_write(&self, path: &Path, len: u64) -> io::Result<MapWrite>;
    fn allocate(&self, path: &Path, len: u64) -> io::Result<()>;
    fn wall_ns(&self) -> u64;
    fn boot(&self) -> Result<Boot, NoBoot>;

    fn read_up_to_at(&self, path: &Path, mut at: u64, mut out: &mut [u8]) -> io::Result<usize> {
        let mut total = 0;
        while !out.is_empty() {
            let read = self.read_at(path, at, out)?;
            if read == 0 {
                break;
            }
            if read > out.len() {
                return Err(io::Error::other("read exceeded its buffer"));
            }
            at = at.checked_add(read as u64).ok_or(io::ErrorKind::InvalidInput)?;
            total += read;
            out = &mut out[read..];
        }
        Ok(total)
    }
    fn read_exact_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<()> {
        if self.read_up_to_at(path, at, out)? == out.len() {
            Ok(())
        } else {
            Err(io::ErrorKind::UnexpectedEof.into())
        }
    }

    // The existing local-source/driver callers use these names until stage 3.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.read_all(path)
    }
    fn len(&self, path: &Path) -> io::Result<u64> {
        self.stat(path)?.map(|facts| facts.len).ok_or_else(|| missing(path))
    }
    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        self.stat(path)
    }
    fn now_ns(&self) -> u64 {
        self.wall_ns()
    }
    fn supports_direct_mmap(&self) -> bool {
        false
    }
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn try_lock(&self, path: &Path) -> io::Result<Option<Box<dyn Send>>> {
        match self.lock(path, LockMode::Exclusive)? {
            LockResult::Locked(lock) => Ok(Some(Box::new(lock))),
            LockResult::Contended => Ok(None),
        }
    }
}

impl Storage for std::sync::Arc<dyn Storage> {
    fn read_at(&self, p: &Path, at: u64, out: &mut [u8]) -> io::Result<usize> {
        (**self).read_at(p, at, out)
    }
    fn read_all(&self, p: &Path) -> io::Result<Vec<u8>> {
        (**self).read_all(p)
    }
    fn write(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        (**self).write(p, b)
    }
    fn write_at(&self, p: &Path, at: u64, b: &[u8]) -> io::Result<()> {
        (**self).write_at(p, at, b)
    }
    fn write_unsynced(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        (**self).write_unsynced(p, b)
    }
    fn append(&self, p: &Path, b: &[u8]) -> io::Result<()> {
        (**self).append(p, b)
    }
    fn barrier(&self, p: &Path) -> io::Result<()> {
        (**self).barrier(p)
    }
    fn sync(&self, p: &Path) -> io::Result<()> {
        (**self).sync(p)
    }
    fn sync_dir(&self, p: &Path) -> io::Result<()> {
        (**self).sync_dir(p)
    }
    fn truncate(&self, p: &Path, n: u64) -> io::Result<()> {
        (**self).truncate(p, n)
    }
    fn truncate_existing(&self, p: &Path, n: u64) -> io::Result<()> {
        (**self).truncate_existing(p, n)
    }
    fn sync_existing(&self, p: &Path) -> io::Result<()> {
        (**self).sync_existing(p)
    }
    fn rename(&self, a: &Path, b: &Path) -> io::Result<()> {
        (**self).rename(a, b)
    }
    fn rename_unsynced(&self, a: &Path, b: &Path) -> io::Result<()> {
        (**self).rename_unsynced(a, b)
    }
    fn remove(&self, p: &Path) -> io::Result<()> {
        (**self).remove(p)
    }
    fn list(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        (**self).list(p)
    }
    fn stat(&self, p: &Path) -> io::Result<Option<FileFacts>> {
        (**self).stat(p)
    }
    fn read_identity(&self, p: &Path, n: usize) -> io::Result<Option<(FileFacts, Vec<u8>)>> {
        (**self).read_identity(p, n)
    }
    fn lock(&self, p: &Path, m: LockMode) -> io::Result<LockResult> {
        (**self).lock(p, m)
    }
    fn unlock(&self, lock: Lock) -> io::Result<()> {
        (**self).unlock(lock)
    }
    fn map(&self, p: &Path, e: Extent) -> io::Result<Map> {
        (**self).map(p, e)
    }
    fn map_write(&self, p: &Path, n: u64) -> io::Result<MapWrite> {
        (**self).map_write(p, n)
    }
    fn allocate(&self, p: &Path, n: u64) -> io::Result<()> {
        (**self).allocate(p, n)
    }
    fn wall_ns(&self) -> u64 {
        (**self).wall_ns()
    }
    fn boot(&self) -> Result<Boot, NoBoot> {
        (**self).boot()
    }
    fn supports_direct_mmap(&self) -> bool {
        (**self).supports_direct_mmap()
    }
    fn create_dir_all(&self, p: &Path) -> io::Result<()> {
        (**self).create_dir_all(p)
    }
}

fn missing(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{}: no such file", path.display()))
}

fn size(len: u64) -> io::Result<usize> {
    usize::try_from(len)
        .ok()
        .filter(|&len| isize::try_from(len).is_ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "size exceeds memory"))
}

fn range(file: u64, extent: Extent) -> io::Result<(u64, usize)> {
    match extent {
        Extent::Whole => Ok((0, size(file)?)),
        Extent::Range { at, len } => {
            let end = at.checked_add(len).ok_or(io::ErrorKind::InvalidInput)?;
            if end > file {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok((at, size(len)?))
        }
    }
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}

#[cfg(test)]
mod tests;
