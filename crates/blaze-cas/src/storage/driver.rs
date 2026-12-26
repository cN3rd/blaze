//! Temporary bridge from the store's existing effect machine to its file seam.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use blaze_core::{
    Completion, DirName, Done, Driver, Effect, Extent, FileName, IoError, Mapping, Meta, Tag,
    boot::{Boot, NoBoot},
    wait::Deadline,
};

use super::Storage;

static REPLACEMENT: AtomicU64 = AtomicU64::new(0);

pub struct StorageDriver<S: Storage> {
    storage: S,
    root: PathBuf,
    started: Instant,
    completions: Vec<Completion>,
    locks: BTreeMap<Tag, Box<dyn Send>>,
}

impl<S: Storage> StorageDriver<S> {
    pub fn new(root: impl Into<PathBuf>, storage: S) -> Self {
        Self {
            storage,
            root: root.into(),
            started: Instant::now(),
            completions: Vec::new(),
            locks: BTreeMap::new(),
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
        let number = REPLACEMENT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".blaze-{}-{number}.tmp", std::process::id()));
        self.storage.write(&temp, bytes)?;
        if durable {
            self.storage.sync(&temp)?;
        }
        if let Err(error) = self.storage.rename(&temp, path) {
            let _ = self.storage.remove(&temp);
            return Err(error);
        }
        if durable {
            self.storage.sync_dir(
                path.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
            )?;
        }
        Ok(())
    }

    fn listed(&self, dir: &DirName, result: &mut Vec<(FileName, Meta)>) -> io::Result<()> {
        let at = self.dir(dir);
        for path in self.storage.list(&at)? {
            let rel = path
                .strip_prefix(&self.root)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            let name = FileName::new(&rel.to_string_lossy())
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
            let facts = self
                .storage
                .facts(&path)?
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
                let bytes = self.storage.read(&self.file(&file))?;
                let bytes = match extent {
                    Extent::Whole => bytes.as_slice(),
                    Extent::Range { at, len } => {
                        let at = usize::try_from(at)
                            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
                        let len = usize::try_from(len)
                            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
                        bytes
                            .get(
                                at..at
                                    .checked_add(len)
                                    .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
                            )
                            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?
                    }
                };
                Ok(Done::Mapped(Mapping::copy(bytes)))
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
                self.storage.sync(&self.file(&file))?;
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
                if let Some(parent) = from.parent() {
                    self.storage.sync_dir(parent)?;
                }
                if to.parent() != from.parent() {
                    self.storage.sync_dir(
                        to.parent().ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?,
                    )?;
                }
                Ok(Done::Renamed)
            }
            Effect::RenameUnsynced { from, to, .. } => {
                self.storage.rename(&self.file(&from), &self.file(&to))?;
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

impl<S: Storage> Driver for StorageDriver<S> {
    fn submit(&mut self, effects: &mut Vec<Effect>) {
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
        Err(NoBoot { source: "storage", why: "no boot identity".into() })
    }

    fn direct_mmap_root(&self) -> Option<String> {
        self.storage.supports_direct_mmap().then(|| self.root.to_string_lossy().into_owned())
    }
}
