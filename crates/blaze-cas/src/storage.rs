//! File operations at the persistent store's IO boundary.
//! The store's state machine stays independent of the OS; tests can run the same
//! operations against [`FaultStorage`] and cut power between publication steps.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use rand_xoshiro::SplitMix64;
use rand_xoshiro::rand_core::{Rng, SeedableRng};

mod driver;
pub use driver::StorageDriver;

/// The metadata needed by store listing and head identity checks.
#[derive(Clone, Copy, Default)]
pub struct FileFacts {
    pub len: u64,
    pub dir: bool,
    pub modified_ns: u64,
    pub changed_ns: u64,
    pub ino: u64,
    pub dev: u64,
}

/// The file operations used to publish and recover persistent store records.
pub trait Storage: Send + Sync {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn len(&self, path: &Path) -> io::Result<u64>;
    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize>;
    fn read_up_to_at(&self, path: &Path, mut at: u64, mut out: &mut [u8]) -> io::Result<usize> {
        let mut total = 0;
        while !out.is_empty() {
            let read = self.read_at(path, at, out)?;
            if read == 0 {
                break;
            }
            at = at
                .checked_add(read as u64)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            total += read;
            out = &mut out[read..];
        }
        Ok(total)
    }
    fn read_exact_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<()> {
        if self.read_up_to_at(path, at, out)? == out.len() {
            Ok(())
        } else {
            Err(io::Error::from(io::ErrorKind::UnexpectedEof))
        }
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn create_dir_all(&self, path: &Path) -> io::Result<()>;
    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()>;
    fn truncate(&self, path: &Path, len: u64) -> io::Result<()>;
    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn sync(&self, path: &Path) -> io::Result<()>;
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>>;
    fn now_ns(&self) -> u64;
    fn supports_direct_mmap(&self) -> bool {
        false
    }
    /// An exclusive lock held until the returned guard is dropped, or contention.
    fn try_lock(&self, path: &Path) -> io::Result<Option<Box<dyn Send>>>;
}

#[derive(Clone, Copy, Default)]
pub struct StdStorage;

impl Storage for StdStorage {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(path)
    }

    fn len(&self, path: &Path) -> io::Result<u64> {
        Ok(fs::metadata(path)?.len())
    }

    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize> {
        let file = File::open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            file.read_at(out, at)
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            file.seek_read(out, at)
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        fs::write(path, bytes)
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        let mut missing = Vec::new();
        let mut parent = path;
        while !parent.exists() {
            missing.push(parent.to_owned());
            parent = parent.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        }
        fs::create_dir_all(path)?;
        for made in missing.iter().rev() {
            if let Some(parent) = made.parent() {
                self.sync_dir(parent)?;
            }
        }
        Ok(())
    }

    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).open(path)?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(bytes)
    }

    fn truncate(&self, path: &Path, len: u64) -> io::Result<()> {
        OpenOptions::new().write(true).create(true).open(path)?.set_len(len)
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
    }

    fn sync(&self, path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(dir)?.map(|entry| entry.map(|entry| entry.path())).collect()
    }

    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let modified_ns = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_nanos() as u64)
            .unwrap_or(0);
        #[cfg(unix)]
        let (changed_ns, ino, dev) = {
            use std::os::unix::fs::MetadataExt;
            (
                meta.ctime_nsec() as u64 + (meta.ctime() as u64).saturating_mul(1_000_000_000),
                meta.ino(),
                meta.dev(),
            )
        };
        #[cfg(not(unix))]
        let (changed_ns, ino, dev) = (0, 0, 0);
        Ok(Some(FileFacts {
            len: meta.len(),
            dir: meta.is_dir(),
            modified_ns,
            changed_ns,
            ino,
            dev,
        }))
    }

    fn now_ns(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0)
    }

    fn supports_direct_mmap(&self) -> bool {
        true
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Box<dyn Send>>> {
        let file = OpenOptions::new().create(true).write(true).open(path)?;
        #[cfg(unix)]
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => {}
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        #[cfg(windows)]
        if let Err(error) = file.try_lock() {
            if error.kind() == io::ErrorKind::WouldBlock {
                return Ok(None);
            }
            return Err(error);
        }
        Ok(Some(Box::new(file)))
    }
}

#[derive(Default)]
struct Image {
    live: Vec<u8>,
    durable: Vec<u8>,
}

struct FaultState {
    files: BTreeMap<PathBuf, Image>,
    durable_files: BTreeMap<PathBuf, Vec<u8>>,
    locks: BTreeSet<PathBuf>,
    fail_reads: usize,
    short_reads: usize,
    rot: BTreeSet<PathBuf>,
    rng: SplitMix64,
    now_ns: u64,
}

/// A deterministic in-memory disk. Unsynced names disappear at a cut; each
/// unsynced 512-byte sector can independently keep its old or new contents.
#[derive(Clone)]
pub struct FaultStorage {
    state: Arc<Mutex<FaultState>>,
}

impl FaultStorage {
    pub fn seeded(seed: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(FaultState {
                files: BTreeMap::new(),
                durable_files: BTreeMap::new(),
                locks: BTreeSet::new(),
                fail_reads: 0,
                short_reads: 0,
                rot: BTreeSet::new(),
                rng: SplitMix64::seed_from_u64(seed),
                now_ns: 1_000_000_000,
            })),
        }
    }

    pub fn fail_next_reads(&self, count: usize) {
        self.state.lock().unwrap().fail_reads += count;
    }

    pub fn short_next_reads(&self, count: usize) {
        self.state.lock().unwrap().short_reads += count;
    }

    pub fn rot(&self, path: &Path) {
        self.state.lock().unwrap().rot.insert(path.to_owned());
    }

    pub fn advance_time_ns(&self, delta: u64) {
        let mut state = self.state.lock().unwrap();
        state.now_ns = state.now_ns.saturating_add(delta);
    }

    /// Reboot: keep each unsynced sector according to the seeded disk draw.
    pub fn crash_cut(&self) {
        let mut state = self.state.lock().unwrap();
        let mut recovered = BTreeMap::new();
        for (path, durable) in state.durable_files.clone() {
            let live = state
                .files
                .get(&path)
                .map(|image| image.live.clone())
                .unwrap_or_else(|| durable.clone());
            let mut after = durable.clone();
            for start in (0..live.len().max(durable.len())).step_by(512) {
                if state.rng.next_u64() % 2 == 0 {
                    continue;
                }
                let end = (start + 512).min(live.len());
                if start >= live.len() {
                    after.truncate(start);
                } else {
                    if after.len() < end {
                        after.resize(end, 0);
                    }
                    after[start..end].copy_from_slice(&live[start..end]);
                }
            }
            recovered.insert(path, Image { live: after.clone(), durable: after });
        }
        state.files = recovered;
        state.durable_files =
            state.files.iter().map(|(path, image)| (path.clone(), image.durable.clone())).collect();
        state.rot.clear();
        state.locks.clear();
    }
}

fn missing(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{}: no such file", path.display()))
}

fn read_fault(state: &mut FaultState, path: &Path) -> io::Result<bool> {
    if state.fail_reads > 0 {
        state.fail_reads -= 1;
        return Err(io::Error::new(io::ErrorKind::Other, "injected read failure"));
    }
    if state.rot.contains(path) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "injected unreadable sector"));
    }
    let short = state.short_reads > 0;
    if short {
        state.short_reads -= 1;
    }
    Ok(short)
}

struct FaultLock {
    state: Arc<Mutex<FaultState>>,
    path: PathBuf,
}

impl Drop for FaultLock {
    fn drop(&mut self) {
        self.state.lock().unwrap().locks.remove(&self.path);
    }
}

impl Storage for FaultStorage {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut state = self.state.lock().unwrap();
        let short = read_fault(&mut state, path)?;
        let bytes = &state.files.get(path).ok_or_else(|| missing(path))?.live;
        Ok(bytes[..if short { bytes.len().saturating_sub(1) } else { bytes.len() }].to_vec())
    }

    fn len(&self, path: &Path) -> io::Result<u64> {
        Ok(self.state.lock().unwrap().files.get(path).ok_or_else(|| missing(path))?.live.len()
            as u64)
    }

    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize> {
        let mut state = self.state.lock().unwrap();
        let short = read_fault(&mut state, path)?;
        let bytes = &state.files.get(path).ok_or_else(|| missing(path))?.live;
        let at = usize::try_from(at)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        let end = at.saturating_add(out.len()).min(bytes.len());
        let got = end.saturating_sub(at);
        let got = if short { got.saturating_sub(1) } else { got };
        if got > 0 {
            out[..got].copy_from_slice(&bytes[at..at + got]);
        }
        Ok(got)
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.state.lock().unwrap().files.entry(path.to_owned()).or_default().live = bytes.to_vec();
        Ok(())
    }

    fn create_dir_all(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }

    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()> {
        let at = usize::try_from(at)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
        let end = at
            .checked_add(bytes.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "length overflow"))?;
        let mut state = self.state.lock().unwrap();
        let image = state.files.get_mut(path).ok_or_else(|| missing(path))?;
        image.live.resize(image.live.len().max(end), 0);
        image.live[at..end].copy_from_slice(bytes);
        Ok(())
    }

    fn truncate(&self, path: &Path, len: u64) -> io::Result<()> {
        let len = usize::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let mut state = self.state.lock().unwrap();
        state.files.entry(path.to_owned()).or_default().live.resize(len, 0);
        Ok(())
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.state
            .lock()
            .unwrap()
            .files
            .entry(path.to_owned())
            .or_default()
            .live
            .extend_from_slice(bytes);
        Ok(())
    }

    fn sync(&self, path: &Path) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let image = state.files.get_mut(path).ok_or_else(|| missing(path))?;
        image.durable = image.live.clone();
        let durable = image.durable.clone();
        if state.durable_files.contains_key(path) {
            state.durable_files.insert(path.to_owned(), durable);
        }
        Ok(())
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.durable_files.retain(|name, _| name.parent() != Some(dir));
        let names: Vec<_> = state
            .files
            .iter()
            .filter(|(name, _)| name.parent() == Some(dir))
            .map(|(name, image)| (name.clone(), image.durable.clone()))
            .collect();
        state.durable_files.extend(names);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        let image = state.files.remove(from).ok_or_else(|| missing(from))?;
        state.files.insert(to.to_owned(), image);
        Ok(())
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        self.state.lock().unwrap().files.remove(path).ok_or_else(|| missing(path))?;
        Ok(())
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        Ok(self
            .state
            .lock()
            .unwrap()
            .files
            .keys()
            .filter(|name| name.parent() == Some(dir))
            .cloned()
            .collect())
    }

    fn facts(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        let state = self.state.lock().unwrap();
        if let Some(image) = state.files.get(path) {
            return Ok(Some(FileFacts {
                len: image.live.len() as u64,
                modified_ns: state.now_ns,
                ino: 1,
                ..FileFacts::default()
            }));
        }
        if state.files.keys().any(|name| name.starts_with(path)) {
            return Ok(Some(FileFacts { dir: true, ..FileFacts::default() }));
        }
        Ok(None)
    }

    fn now_ns(&self) -> u64 {
        self.state.lock().unwrap().now_ns
    }

    fn try_lock(&self, path: &Path) -> io::Result<Option<Box<dyn Send>>> {
        let mut state = self.state.lock().unwrap();
        if !state.locks.insert(path.to_owned()) {
            return Ok(None);
        }
        Ok(Some(Box::new(FaultLock { state: self.state.clone(), path: path.to_owned() })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_keep_synced_names_and_bytes() {
        let disk = FaultStorage::seeded(7);
        let path = Path::new("store/head");
        disk.write(path, b"previous").unwrap();
        disk.sync(path).unwrap();
        disk.sync_dir(Path::new("store")).unwrap();
        disk.write_at(path, 0, b"changed!").unwrap();
        disk.write(Path::new("store/unsynced"), b"lost").unwrap();
        disk.crash_cut();
        assert!(!disk.read(path).unwrap().is_empty());
        assert_eq!(
            disk.read(Path::new("store/unsynced")).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn short_reads_and_rot_are_observable() {
        let disk = FaultStorage::seeded(8);
        let path = Path::new("store/segment");
        disk.write(path, b"abcdef").unwrap();
        disk.short_next_reads(1);
        let mut out = [0; 6];
        assert_eq!(disk.read_at(path, 0, &mut out).unwrap(), 5);
        disk.rot(path);
        assert_eq!(disk.read(path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        disk.fail_next_reads(1);
        assert_eq!(disk.read(path).unwrap_err().kind(), io::ErrorKind::Other);
    }

    #[test]
    fn a_short_positioned_read_is_completed_before_decoding() {
        let disk = FaultStorage::seeded(9);
        let path = Path::new("store/statement");
        disk.write(path, b"complete").unwrap();
        disk.short_next_reads(1);
        let mut bytes = [0u8; 9];
        assert_eq!(disk.read_up_to_at(path, 0, &mut bytes).unwrap(), 8);
        assert_eq!(&bytes[..8], b"complete");
        assert_eq!(
            disk.read_exact_at(path, 0, &mut bytes).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
