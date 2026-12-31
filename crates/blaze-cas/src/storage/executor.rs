//! Synchronous execution of pure CAS instructions on the storage seam.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::instructions::{Completion, Done, Effect, Executor, Tag};
use blaze_core::{
    DirName, FileName, IoError, Mapping, Meta,
    boot::{Boot, NoBoot},
    wait::Deadline,
};

use super::Storage;

pub struct StorageExecutor<S: Storage> {
    storage: S,
    root: PathBuf,
    started: Instant,
    completions: Vec<Completion>,
    locks: BTreeMap<Tag, Box<dyn Send>>,
    fault: Option<super::FaultStorage>,
    submitted: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// The concrete store boundary used by command callers. Its backend can be shared across opens.
pub type StoreIo = StorageExecutor<std::sync::Arc<dyn Storage>>;

impl StoreIo {
    pub fn native(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self::new(&root, std::sync::Arc::new(super::StdStorage::new(&root)))
    }

    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        Ok(Self::native(root))
    }

    pub fn fault(root: impl Into<PathBuf>, storage: super::FaultStorage) -> Self {
        let mut driver = Self::new(root, std::sync::Arc::new(storage.clone()));
        driver.fault = Some(storage);
        driver
    }

    pub fn simulated(seed: u64) -> Self {
        Self::fault("/sim", super::FaultStorage::seeded(seed))
    }

    pub fn clone_shared(&self) -> Self {
        let mut driver = Self::new(&self.root, self.storage.clone());
        driver.fault = self.fault.clone();
        driver.submitted = self.submitted.clone();
        driver
    }

    pub fn submitted(&self) -> usize {
        self.submitted.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn disk(&self) -> &super::FaultStorage {
        self.fault.as_ref().expect("fault storage")
    }
    pub fn crash(&mut self) {
        self.completions.clear();
        self.locks.clear();
        self.disk().crash();
    }
    pub fn processes_died(&mut self) {
        self.disk().processes_died();
    }
    pub fn advance(&mut self, by: Duration) {
        self.disk().advance(by);
    }
    pub fn contents(&self, file: &FileName) -> Vec<u8> {
        self.disk().contents(&self.file(file))
    }
    pub fn exists(&self, file: &FileName) -> bool {
        self.disk().exists(&self.file(file))
    }
    pub fn change(&mut self, file: &FileName, bytes: &[u8]) {
        self.disk().change(&self.file(file), bytes);
    }
    pub fn delete(&mut self, file: &FileName) {
        self.disk().delete(&self.file(file));
    }
    pub fn rot(&mut self, file: &FileName, at: u64, bytes: &[u8]) {
        self.disk().rot(&self.file(file), at, bytes);
    }
    pub fn fail_syncs(&mut self, dir: FileName) {
        self.disk().fail_syncs(&self.file(&dir));
    }
    pub fn repair_syncs(&mut self) {
        self.disk().repair_syncs();
    }
    pub fn fill(&mut self, dir: FileName, room: u64) {
        self.disk().fill(&self.file(&dir), room);
    }
    pub fn hold_lock(&mut self, file: &FileName, mode: blaze_core::LockMode) {
        self.disk().hold_lock(&self.file(file), mode);
    }
    pub fn release_lock(&mut self, file: &FileName) {
        self.disk().release_lock(&self.file(file));
    }
    pub fn wall_ns(&self) -> u64 {
        self.storage.wall_ns()
    }
    pub fn boot(&self) -> Result<Boot, NoBoot> {
        self.storage.boot()
    }
    pub fn in_flight(&self) -> usize {
        self.completions.len()
    }
    pub fn now(&self) -> Duration {
        self.started.elapsed()
    }
}

impl<S: Storage> StorageExecutor<S> {
    pub fn new(root: impl Into<PathBuf>, storage: S) -> Self {
        Self {
            storage,
            root: root.into(),
            started: Instant::now(),
            completions: Vec::new(),
            locks: BTreeMap::new(),
            fault: None,
            submitted: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn file(&self, file: &FileName) -> PathBuf {
        self.root.join(file.as_str())
    }

    fn dir(&self, dir: &DirName) -> PathBuf {
        dir.name().map_or_else(|| self.root.clone(), |file| self.file(file))
    }

    fn parent(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            self.storage.create_dir_all(parent)?;
        }
        Ok(())
    }

    fn replace(&self, path: &Path, bytes: &[u8], durable: bool) -> io::Result<()> {
        self.parent(path)?;
        if durable {
            self.storage.write(path, bytes)
        } else {
            self.storage.write_unsynced(path, bytes)
        }
    }

    fn listed(&self, dir: &DirName, result: &mut Vec<(FileName, Meta)>) -> io::Result<()> {
        let at = self.dir(dir);
        for path in self.storage.list(&at)? {
            let full = if path.is_absolute() || path.starts_with(&self.root) {
                path
            } else {
                self.root.join(path)
            };
            let rel = full
                .strip_prefix(&self.root)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            let name = FileName::new(&rel.to_string_lossy())
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
            let facts = self
                .storage
                .facts(&full)?
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            result.push((
                name.clone(),
                Meta {
                    len: facts.len,
                    dir: facts.dir,
                    modified_ns: facts.modified_ns,
                    changed_ns: facts.changed_ns,
                    ino: facts.ino,
                    dev: facts.dev,
                },
            ));
            if facts.dir {
                self.listed(&DirName::Named(name), result)?;
            }
        }
        Ok(())
    }

    fn run(&mut self, effect: Effect) -> io::Result<Done> {
        match effect {
            Effect::ReadAll { file, .. } => match self.storage.read(&self.file(&file)) {
                Ok(bytes) => Ok(Done::Read(bytes)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Done::Read(Vec::new())),
                Err(error) => Err(error),
            },
            Effect::Read { file, at, len, .. } => {
                let path = self.file(&file);
                let mut bytes = vec![0u8; len];
                let got = self.storage.read_up_to_at(&path, at, &mut bytes)?;
                bytes.truncate(got);
                Ok(Done::Read(bytes))
            }
            Effect::Map { file, extent, .. } => {
                Ok(Done::Mapped(Mapping::owned(self.storage.map(&self.file(&file), extent)?)))
            }
            Effect::MapWrite { file, len, .. } => Ok(Done::MappedWrite(
                blaze_core::MappingWrite::owned(self.storage.map_write(&self.file(&file), len)?),
            )),
            Effect::Allocate { file, len, .. } => {
                self.storage.allocate(&self.file(&file), len)?;
                Ok(Done::Allocated)
            }
            Effect::TruncateExisting { file, len, .. } => {
                self.storage.truncate_existing(&self.file(&file), len)?;
                Ok(Done::Truncated)
            }
            Effect::SyncExisting { file, .. } => {
                self.storage.sync_existing(&self.file(&file))?;
                Ok(Done::Synced)
            }
            Effect::Truncate { file, len, .. } => {
                let path = self.file(&file);
                self.parent(&path)?;
                self.storage.truncate(&path, len)?;
                Ok(Done::Truncated)
            }
            Effect::Write { file, bytes, .. } => {
                let path = self.file(&file);
                self.replace(&path, &bytes, true)?;
                Ok(Done::Written)
            }
            Effect::WriteUnsynced { file, bytes, .. } => {
                let path = self.file(&file);
                self.replace(&path, &bytes, false)?;
                Ok(Done::Written)
            }
            Effect::WriteAt { file, at, bytes, .. } => {
                self.storage.write_at(&self.file(&file), at, &bytes)?;
                Ok(Done::Written)
            }
            Effect::Append { file, bytes, .. } => {
                let path = self.file(&file);
                self.parent(&path)?;
                self.storage.append(&path, &bytes)?;
                Ok(Done::Appended)
            }
            Effect::Sync { file, .. } => {
                self.storage.sync(&self.file(&file))?;
                Ok(Done::Synced)
            }
            Effect::Barrier { file, .. } => {
                self.storage.barrier(&self.file(&file))?;
                Ok(Done::Ordered)
            }
            Effect::SyncDir { dir, .. } => {
                self.storage.sync_dir(&self.dir(&dir))?;
                Ok(Done::Synced)
            }
            Effect::Rename { from, to, .. } => {
                let from = self.file(&from);
                let to = self.file(&to);
                self.parent(&to)?;
                self.storage.rename(&from, &to)?;
                Ok(Done::Renamed)
            }
            Effect::RenameUnsynced { from, to, .. } => {
                self.storage.rename_unsynced(&self.file(&from), &self.file(&to))?;
                Ok(Done::Renamed)
            }
            Effect::Remove { file, .. } => {
                if let Err(error) = self.storage.remove(&self.file(&file)) {
                    if error.kind() != io::ErrorKind::NotFound {
                        return Err(error);
                    }
                }
                Ok(Done::Removed)
            }
            Effect::List { dir, .. } => {
                let mut result = Vec::new();
                self.listed(&dir, &mut result)?;
                result.sort_unstable_by(|a, b| a.0.cmp(&b.0));
                Ok(Done::Listed(result))
            }
            Effect::Stat { file, .. } => {
                Ok(Done::Stat(self.storage.facts(&self.file(&file))?.map(|facts| Meta {
                    len: facts.len,
                    dir: facts.dir,
                    modified_ns: facts.modified_ns,
                    changed_ns: facts.changed_ns,
                    ino: facts.ino,
                    dev: facts.dev,
                })))
            }
            Effect::Lock { file, tag, .. } => {
                if self.locks.contains_key(&tag) {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                let path = self.file(&file);
                self.parent(&path)?;
                match self.storage.try_lock(&path)? {
                    Some(guard) => {
                        self.locks.insert(tag, guard);
                        Ok(Done::Locked)
                    }
                    None => Ok(Done::Contended),
                }
            }
            Effect::Unlock { lock, .. } => {
                self.locks.remove(&lock).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
                Ok(Done::Unlocked)
            }
            Effect::Timer { after, .. } => {
                // The CAS retry timer has no filesystem operation. The driver compatibility
                // layer still needs to keep its own clock and completion for that effect.
                std::thread::sleep(after);
                Ok(Done::Fired)
            }
            _ => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "effect is not a store file operation",
            )),
        }
    }
}

impl<S: Storage> Executor for StorageExecutor<S> {
    fn execute(&mut self, effect: Effect) -> Completion {
        let tag = effect.tag();
        self.submitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let done =
            self.run(effect).unwrap_or_else(|error| Done::Failed(IoError(error.to_string())));
        Completion { tag, done }
    }
    fn submit(&mut self, effects: &mut Vec<Effect>) {
        self.submitted.fetch_add(effects.len(), std::sync::atomic::Ordering::Relaxed);
        for effect in effects.drain(..) {
            let tag = effect.tag();
            let done =
                self.run(effect).unwrap_or_else(|error| Done::Failed(IoError(error.to_string())));
            self.completions.push(Completion { tag, done });
        }
    }

    fn poll(&mut self, out: &mut Vec<Completion>, _until: Deadline) -> usize {
        let count = self.completions.len();
        out.append(&mut self.completions);
        count
    }

    fn in_flight(&self) -> usize {
        self.completions.len()
    }

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn wall_ns(&self) -> u64 {
        self.storage.now_ns()
    }

    fn boot(&self) -> Result<Boot, NoBoot> {
        self.storage.boot()
    }

    fn direct_mmap_root(&self) -> Option<String> {
        self.storage.supports_direct_mmap().then(|| self.root.to_string_lossy().into_owned())
    }

    fn storage_backed(&self) -> bool {
        true
    }

    fn storage_head(
        &self,
        file: &FileName,
        len: usize,
    ) -> Option<io::Result<Option<(Meta, Vec<u8>)>>> {
        self.submitted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(self.storage.read_identity(&self.file(file), len).map(|read| {
            read.map(|(f, bytes)| {
                (
                    Meta {
                        len: f.len,
                        dir: f.dir,
                        modified_ns: f.modified_ns,
                        changed_ns: f.changed_ns,
                        ino: f.ino,
                        dev: f.dev,
                    },
                    bytes,
                )
            })
        }))
    }
}

#[cfg(test)]
pub struct FaultIo {
    inner: StorageExecutor<super::FaultStorage>,
    disk: super::FaultStorage,
    root: PathBuf,
    initial_ns: u64,
    written: u64,
    fail: u32,
    rng: rand_xoshiro::SplitMix64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Faults {
    pub fail_one_in: u32,
}

#[cfg(test)]
impl FaultIo {
    pub fn new(seed: u64, faults: Faults) -> Self {
        use rand_xoshiro::rand_core::SeedableRng;
        let disk = super::FaultStorage::seeded(seed);
        let initial_ns = disk.wall_ns();
        Self {
            inner: StorageExecutor::new("/sim", disk.clone()),
            disk,
            root: "/sim".into(),
            initial_ns,
            written: 0,
            fail: faults.fail_one_in,
            rng: rand_xoshiro::SplitMix64::seed_from_u64(seed),
        }
    }
    fn path(&self, file: &FileName) -> PathBuf {
        self.root.join(file.as_str())
    }
    pub fn crash(&mut self) {
        self.inner.completions.clear();
        self.inner.locks.clear();
        self.disk.crash();
    }
    pub fn processes_died(&mut self) {
        self.disk.processes_died();
    }
    pub fn advance(&mut self, by: Duration) {
        self.disk.advance(by);
    }
    pub fn wall_ns(&self) -> u64 {
        self.disk.wall_ns()
    }
    pub fn contents(&self, file: &FileName) -> Vec<u8> {
        self.disk.contents(&self.path(file))
    }
    pub fn exists(&self, file: &FileName) -> bool {
        self.disk.exists(&self.path(file))
    }
    pub fn stamp(&mut self, file: &FileName) -> Option<super::FileFacts> {
        self.disk.stat(&self.path(file)).ok().flatten()
    }
    pub fn change(&mut self, file: &FileName, bytes: &[u8]) {
        self.disk.change(&self.path(file), bytes);
    }
    pub fn delete(&mut self, file: &FileName) {
        self.disk.delete(&self.path(file));
    }
    pub fn rot(&mut self, file: &FileName, at: u64, bytes: &[u8]) {
        self.disk.rot(&self.path(file), at, bytes);
    }
    pub fn fail_syncs(&mut self, dir: FileName) {
        self.disk.fail_syncs(&self.path(&dir));
    }
    pub fn repair_syncs(&mut self) {
        self.disk.repair_syncs();
    }
    pub fn fill(&mut self, dir: FileName, room: u64) {
        self.disk.fill(&self.path(&dir), room);
    }
    pub fn hold_lock(&mut self, file: &FileName, mode: blaze_core::LockMode) {
        self.disk.hold_lock(&self.path(file), mode);
    }
    pub fn release_lock(&mut self, file: &FileName) {
        self.disk.release_lock(&self.path(file));
    }
    pub fn heal(&mut self) {
        self.fail = 0;
        self.disk.repair_syncs();
    }
    pub fn bytes_written(&self) -> u64 {
        self.written
    }
    pub fn mkdir(&mut self, dir: &FileName) {
        self.disk.mkdir(&self.path(dir));
    }
}

#[cfg(test)]
impl Executor for FaultIo {
    fn submit(&mut self, effects: &mut Vec<Effect>) {
        use rand_xoshiro::rand_core::Rng;
        let mut remaining = Vec::new();
        for effect in effects.drain(..) {
            self.disk.advance(Duration::from_micros(1));
            if !matches!(effect, Effect::Timer { .. } | Effect::Unlock { .. })
                && self.fail != 0
                && self.rng.next_u64() % u64::from(self.fail) == 0
            {
                self.inner.completions.push(Completion {
                    tag: effect.tag(),
                    done: Done::Failed(IoError("injected fault".into())),
                });
                continue;
            }
            if let Effect::Timer { after, tag } = effect {
                self.disk.advance(after);
                self.inner.completions.push(Completion { tag, done: Done::Fired });
                continue;
            }
            match &effect {
                Effect::Append { bytes, .. }
                | Effect::Write { bytes, .. }
                | Effect::WriteUnsynced { bytes, .. }
                | Effect::WriteAt { bytes, .. } => self.written += bytes.len() as u64,
                _ => {}
            }
            remaining.push(effect);
        }
        self.inner.submit(&mut remaining);
    }
    fn poll(&mut self, out: &mut Vec<Completion>, until: Deadline) -> usize {
        self.inner.poll(out, until)
    }
    fn in_flight(&self) -> usize {
        self.inner.in_flight()
    }
    fn now(&self) -> Duration {
        Duration::from_nanos(self.disk.wall_ns().saturating_sub(self.initial_ns))
    }
    fn wall_ns(&self) -> u64 {
        self.inner.wall_ns()
    }
    fn boot(&self) -> Result<Boot, NoBoot> {
        self.inner.boot()
    }
    fn storage_backed(&self) -> bool {
        true
    }
    fn storage_head(
        &self,
        file: &FileName,
        len: usize,
    ) -> Option<io::Result<Option<(Meta, Vec<u8>)>>> {
        self.inner.storage_head(file, len)
    }
}
