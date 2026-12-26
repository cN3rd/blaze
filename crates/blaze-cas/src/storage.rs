//! File operations at the persistent store's IO boundary.
//! The store's state machine stays independent of the OS; tests can run the same
//! operations against [`FaultStorage`] and cut power between publication steps.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use blaze_int::splitmix::SplitMixExt;
use rand_xoshiro::SplitMix64;

/// The file operations used to publish and recover persistent store records.
pub trait Storage: Send + Sync {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    fn len(&self, path: &Path) -> io::Result<u64>;
    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize>;
    fn read_exact_at(&self, path: &Path, mut at: u64, mut out: &mut [u8]) -> io::Result<()> {
        while !out.is_empty() {
            let read = self.read_at(path, at, out)?;
            if read == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            at = at
                .checked_add(read as u64)
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
            out = &mut out[read..];
        }
        Ok(())
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()>;
    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;
    fn sync(&self, path: &Path) -> io::Result<()>;
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn remove(&self, path: &Path) -> io::Result<()>;
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>;
    /// An exclusive lock held until the returned guard is dropped.
    fn lock(&self, path: &Path) -> io::Result<Box<dyn Send>>;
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

    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new().write(true).open(path)?;
        file.seek(SeekFrom::Start(at))?;
        file.write_all(bytes)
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

    fn lock(&self, path: &Path) -> io::Result<Box<dyn Send>> {
        let file = OpenOptions::new().create(true).write(true).open(path)?;
        #[cfg(unix)]
        rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive)?;
        #[cfg(windows)]
        file.lock()?;
        Ok(Box::new(file))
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
                rng: SplitMix64::new(seed),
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
                if state.rng.below(2) == 0 {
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

    fn lock(&self, path: &Path) -> io::Result<Box<dyn Send>> {
        let mut state = self.state.lock().unwrap();
        if !state.locks.insert(path.to_owned()) {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "lock already held"));
        }
        Ok(Box::new(FaultLock { state: self.state.clone(), path: path.to_owned() }))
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
}
