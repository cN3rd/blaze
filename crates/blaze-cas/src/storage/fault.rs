use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use super::*;
use rand_xoshiro::{
    SplitMix64,
    rand_core::{Rng, SeedableRng},
};

pub const SECTOR: usize = 512;

#[derive(Clone, Debug)]
enum Op {
    At(u64, Vec<u8>),
    Append(Vec<u8>),
    Cut(u64),
}

impl Op {
    fn apply(&self, bytes: &mut Vec<u8>) {
        match self {
            Self::At(at, data) => {
                let Some(start) = usize::try_from(*at).ok() else {
                    return;
                };
                let Some(end) = start.checked_add(data.len()) else {
                    return;
                };
                if end > bytes.len() {
                    bytes.resize(end, 0);
                }
                bytes[start..end].copy_from_slice(data);
            }
            Self::Append(data) => bytes.extend_from_slice(data),
            Self::Cut(len) => {
                if let Ok(len) = size(*len) {
                    bytes.resize(len, 0);
                }
            }
        }
    }

    fn len(&self, old: usize) -> usize {
        match self {
            Self::At(at, data) => usize::try_from(*at)
                .ok()
                .and_then(|at| at.checked_add(data.len()))
                .unwrap_or(old)
                .max(old),
            Self::Append(data) => old.saturating_add(data.len()),
            Self::Cut(len) => size(*len).unwrap_or(old),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Image {
    durable: Vec<u8>,
    ops: Vec<(Op, u64)>,
    barriers: Vec<(usize, u64)>,
    ino: u64,
    modified: u64,
    changed: u64,
}

impl Image {
    fn after(&self, n: usize) -> Vec<u8> {
        let mut bytes = self.durable.clone();
        for (op, _) in self.ops.iter().take(n) {
            op.apply(&mut bytes);
        }
        bytes
    }
    fn len_after(&self, n: usize) -> usize {
        self.ops.iter().take(n).fold(self.durable.len(), |len, (op, _)| op.len(len))
    }
    fn contents(&self) -> Vec<u8> {
        self.after(self.ops.len())
    }
    fn sync(&mut self, n: usize) {
        let n = n.min(self.ops.len());
        for (op, _) in self.ops.drain(..n) {
            op.apply(&mut self.durable);
        }
        self.barriers.retain_mut(|(covers, _)| {
            *covers = covers.saturating_sub(n);
            *covers != 0
        });
    }
    fn durable_only(mut self) -> Self {
        self.ops.clear();
        self.barriers.clear();
        self
    }
    fn push(&mut self, op: Op, epoch: u64, now: u64) {
        self.ops.push((op, epoch));
        self.modified = now;
        self.changed = now;
    }
}

#[derive(Clone)]
enum Named {
    Put { file: PathBuf, was: Option<Image> },
    Gone { file: PathBuf, was: Image },
    Moved { from: PathBuf, to: PathBuf, was: Option<Image> },
}

impl Named {
    fn touches(&self, path: &Path) -> bool {
        match self {
            Self::Put { file, .. } | Self::Gone { file, .. } => file == path,
            Self::Moved { from, to, .. } => from == path || to == path,
        }
    }
    fn shares(&self, other: &Self) -> bool {
        match self {
            Self::Put { file, .. } | Self::Gone { file, .. } => other.touches(file),
            Self::Moved { from, to, .. } => other.touches(from) || other.touches(to),
        }
    }
    fn dir(&self) -> &Path {
        match self {
            Self::Put { file, .. } | Self::Gone { file, .. } => parent(file),
            Self::Moved { to, .. } => parent(to),
        }
    }
}

#[derive(Clone)]
struct FaultState {
    files: BTreeMap<PathBuf, Image>,
    names: Vec<(Named, u64)>,
    locks: BTreeMap<PathBuf, BTreeMap<u64, LockMode>>,
    outside: BTreeMap<PathBuf, LockMode>,
    next_lock: u64,
    next_ino: u64,
    epoch: u64,
    rng: SplitMix64,
    boots: SplitMix64,
    boot: Boot,
    now: u64,
    fail_syncs: Option<PathBuf>,
    fail_reads: Option<(PathBuf, u32)>,
    short_reads: Option<(PathBuf, u32)>,
    next_fail: usize,
    next_short: usize,
    rot: BTreeSet<PathBuf>,
    room: Option<(PathBuf, u64)>,
}

/// Seed-deterministic in-memory disk. Every crash may tear unsynced file data by 512-byte
/// sectors and undo unsynced names; barriers order later file and name changes.
#[derive(Clone)]
pub struct FaultStorage {
    state: Arc<Mutex<FaultState>>,
}

fn below(rng: &mut SplitMix64, n: u64) -> u64 {
    let mut draw = rng.next_u64();
    if n == 0 {
        return 0;
    }
    if draw < n {
        let threshold = n.wrapping_neg() % n;
        while draw < threshold {
            draw = rng.next_u64();
        }
    }
    draw % n
}

fn index(rng: &mut SplitMix64, n: usize) -> usize {
    below(rng, n as u64) as usize
}
fn one_in(rng: &mut SplitMix64, n: u64) -> bool {
    n != 0 && below(rng, n) == 0
}
fn boot(rng: &mut SplitMix64) -> Boot {
    let (high, low) = (rng.next_u64(), rng.next_u64());
    Boot((u128::from(high) | (u128::from(low) << 64)).to_le_bytes())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    fn normal(p: &Path) -> &Path {
        if p.as_os_str().is_empty() || p == Path::new(".") { Path::new(".") } else { p }
    }
    normal(a) == normal(b)
}

impl FaultStorage {
    #[cfg(test)]
    pub(crate) fn fork(&self, seed: u64) -> Self {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner()).clone();
        state.rng = SplitMix64::seed_from_u64(seed);
        Self { state: Arc::new(Mutex::new(state)) }
    }

    pub fn seeded(seed: u64) -> Self {
        let mut boots = SplitMix64::seed_from_u64(seed ^ 0xB007_B007_B007_B007);
        let boot = boot(&mut boots);
        Self {
            state: Arc::new(Mutex::new(FaultState {
                files: BTreeMap::new(),
                names: Vec::new(),
                locks: BTreeMap::new(),
                outside: BTreeMap::new(),
                next_lock: 0,
                next_ino: 0,
                epoch: 0,
                rng: SplitMix64::seed_from_u64(seed),
                boots,
                boot,
                now: (1_700_000_000 + seed % 1_000_000_000) * 1_000_000_000,
                fail_syncs: None,
                fail_reads: None,
                short_reads: None,
                next_fail: 0,
                next_short: 0,
                rot: BTreeSet::new(),
                room: None,
            })),
        }
    }

    pub fn crash(&self) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).crash();
    }
    pub fn crash_cut(&self) {
        self.crash();
    }
    pub fn processes_died(&self) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).locks.clear();
    }
    pub fn fail_syncs(&self, dir: &Path) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).fail_syncs =
            Some(dir.to_owned());
    }
    pub fn repair_syncs(&self) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).fail_syncs = None;
    }
    pub fn fail_reads(&self, dir: &Path, one_in: u32) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).fail_reads =
            Some((dir.to_owned(), one_in.max(1)));
    }
    pub fn short_reads(&self, dir: &Path, one_in: u32) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).short_reads =
            Some((dir.to_owned(), one_in.max(1)));
    }
    pub fn fail_next_reads(&self, count: usize) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).next_fail += count;
    }
    pub fn short_next_reads(&self, count: usize) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).next_short += count;
    }
    pub fn fill(&self, dir: &Path, room: u64) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).room =
            Some((dir.to_owned(), room));
    }
    /// Silently corrupt durable bytes. Unsynced operations on top remain visible.
    pub fn rot(&self, path: &Path, at: u64, bytes: &[u8]) {
        if let (Ok(at), Some(end)) =
            (size(at), usize::try_from(at).ok().and_then(|at| at.checked_add(bytes.len())))
            && isize::try_from(end).is_ok()
            && let Some(file) =
                self.state.lock().unwrap_or_else(|error| error.into_inner()).files.get_mut(path)
        {
            Op::At(at as u64, bytes.to_vec()).apply(&mut file.durable);
        }
    }
    pub fn rot_file(&self, path: &Path) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).rot.insert(path.to_owned());
    }
    pub fn hold_lock(&self, path: &Path, mode: LockMode) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .outside
            .insert(path.to_owned(), mode);
    }
    pub fn release_lock(&self, path: &Path) {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).outside.remove(path);
    }
    pub fn contents(&self, path: &Path) -> Vec<u8> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .files
            .get(path)
            .map(Image::contents)
            .unwrap_or_default()
    }
    pub fn exists(&self, path: &Path) -> bool {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).files.contains_key(path)
    }
    pub fn mkdir(&self, path: &Path) {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let child = path.join(".directory");
        s.made(&child);
    }
    pub fn change(&self, path: &Path, bytes: &[u8]) {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.outside_named(path);
        let (ino, now) = (s.next_ino, s.now);
        s.next_ino += 1;
        s.files.insert(
            path.to_owned(),
            Image { durable: bytes.to_vec(), ino, modified: now, changed: now, ..Image::default() },
        );
    }
    pub fn delete(&self, path: &Path) {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.files.remove(path);
        s.outside_named(path);
        s.locks.remove(path);
    }
    pub fn advance(&self, by: Duration) {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.now = s.now.saturating_add(u64::try_from(by.as_nanos()).unwrap_or(u64::MAX));
    }
    pub fn advance_time_ns(&self, delta: u64) {
        self.advance(Duration::from_nanos(delta));
    }
}

impl FaultState {
    fn named(&mut self, named: Named) {
        self.names.push((named, self.epoch));
    }
    fn outside_named(&mut self, path: &Path) {
        self.names.retain(|(named, _)| !named.touches(path));
    }
    fn made(&mut self, path: &Path) {
        if !self.files.contains_key(path) {
            self.named(Named::Put { file: path.to_owned(), was: None });
            let (ino, now) = (self.next_ino, self.now);
            self.next_ino += 1;
            self.files.insert(
                path.to_owned(),
                Image { ino, modified: now, changed: now, ..Image::default() },
            );
        }
    }
    fn sync_names(&mut self, dir: &Path) {
        let mut synced: Vec<bool> =
            self.names.iter().map(|(named, _)| same_dir(named.dir(), dir)).collect();
        for i in (0..self.names.len()).rev() {
            if synced[i] {
                for j in 0..i {
                    if self.names[j].0.shares(&self.names[i].0) {
                        synced[j] = true;
                    }
                }
            }
        }
        let mut flags = synced.into_iter();
        self.names.retain(|_| !flags.next().unwrap_or(false));
    }
    fn flush(&mut self) {
        for file in self.files.values_mut() {
            if let Some(covered) = file.barriers.iter().map(|(covers, _)| *covers).max() {
                file.sync(covered);
            }
        }
    }
    fn sync_fault(&self, path: &Path) -> bool {
        self.fail_syncs.as_ref().is_some_and(|dir| path.starts_with(dir))
    }
    fn read_fault(&mut self, path: &Path) -> io::Result<bool> {
        if self.next_fail > 0 {
            self.next_fail -= 1;
            return Err(io::Error::other("injected read failure"));
        }
        if let Some((dir, n)) = &self.fail_reads
            && path.starts_with(dir)
            && one_in(&mut self.rng, u64::from(*n))
        {
            return Err(io::Error::other("injected read failure"));
        }
        if self.rot.contains(path) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "injected unreadable sector"));
        }
        if self.next_short > 0 {
            self.next_short -= 1;
            return Ok(true);
        }
        if let Some((dir, n)) = &self.short_reads {
            return Ok(path.starts_with(dir) && one_in(&mut self.rng, u64::from(*n)));
        }
        Ok(false)
    }
    fn room(&mut self, path: &Path, len: usize) -> Option<usize> {
        if let Some((dir, room)) = &mut self.room
            && path.starts_with(dir)
            && len as u64 > *room
        {
            let fits = *room as usize;
            *room = 0;
            return Some(fits);
        }
        if let Some((dir, room)) = &mut self.room
            && path.starts_with(dir)
        {
            *room -= len as u64;
        }
        None
    }
    fn crash(&mut self) {
        self.fail_syncs = None;
        self.fail_reads = None;
        self.short_reads = None;
        self.next_fail = 0;
        self.next_short = 0;
        self.room = None;
        self.rot.clear();
        self.locks.clear();
        self.outside.clear();
        let mut drawn = Vec::new();
        for (name, file) in &self.files {
            let all = file.ops.len();
            let kept = index(&mut self.rng, all + 1);
            let upto = if kept < all { kept + index(&mut self.rng, all - kept + 1) } else { kept };
            drawn.push((name.clone(), kept, upto));
        }
        let mut undone = Vec::new();
        for (named, _) in &self.names {
            let forced = self
                .names
                .iter()
                .zip(&undone)
                .any(|((earlier, _), undo)| *undo && earlier.shares(named));
            undone.push(forced || one_in(&mut self.rng, 3));
        }
        let newest = self
            .names
            .iter()
            .zip(&undone)
            .filter(|(_, undo)| !**undo)
            .map(|((_, epoch), _)| *epoch)
            .max();
        let rounds: usize = self.files.values().map(|file| file.barriers.len()).sum();
        for _ in 0..=rounds {
            let mut newest = newest;
            for (name, kept, upto) in &drawn {
                let file = &self.files[name];
                let reach = (*upto).max(*kept).min(file.ops.len());
                if let Some(epoch) = file.ops.iter().take(reach).map(|(_, epoch)| *epoch).max() {
                    newest = Some(newest.map_or(epoch, |old| old.max(epoch)));
                }
            }
            let Some(newest) = newest else {
                break;
            };
            let mut forced = false;
            for (name, kept, upto) in &mut drawn {
                let file = &self.files[name];
                let covered = file
                    .barriers
                    .iter()
                    .filter(|(_, epoch)| *epoch < newest)
                    .map(|(covers, _)| *covers)
                    .max()
                    .unwrap_or(0);
                if covered > *kept {
                    *kept = covered;
                    *upto = (*upto).max(covered);
                    forced = true;
                }
            }
            if !forced {
                break;
            }
        }
        for (name, kept, upto) in drawn {
            let Some(file) = self.files.get_mut(&name) else {
                continue;
            };
            if upto > kept {
                let new = file.after(upto);
                let old = file.len_after(kept);
                let (low, high) = (old.min(new.len()), old.max(new.len()));
                let len = match below(&mut self.rng, 3) {
                    0 => high,
                    1 => low,
                    _ => low + index(&mut self.rng, high - low + 1),
                };
                file.sync(kept);
                let count = len.div_ceil(SECTOR);
                let mut landed = Vec::new();
                if one_in(&mut self.rng, 3) {
                    landed.resize(count, true);
                } else {
                    landed.extend((0..count).map(|_| one_in(&mut self.rng, 2)));
                }
                let mut mixed = Vec::with_capacity(len);
                for (sector, start) in (0..len).step_by(SECTOR).enumerate() {
                    let source = if landed[sector] { &new } else { &file.durable };
                    let end = (start + SECTOR).min(len);
                    mixed.extend((start..end).map(|i| source.get(i).copied().unwrap_or(0)));
                }
                file.durable = mixed;
            } else {
                file.sync(kept);
            }
            file.ops.clear();
            file.barriers.clear();
        }
        let mut names = std::mem::take(&mut self.names);
        while let Some((named, _)) = names.pop() {
            if !undone.get(names.len()).copied().unwrap_or(false) {
                continue;
            }
            match named {
                Named::Put { file, was } => {
                    self.files.remove(&file);
                    if let Some(was) = was {
                        self.files.insert(file, was.durable_only());
                    }
                }
                Named::Gone { file, was } => {
                    self.files.insert(file, was.durable_only());
                }
                Named::Moved { from, to, was } => {
                    if let Some(moved) = self.files.remove(&to) {
                        self.files.insert(from, moved);
                    }
                    if let Some(was) = was {
                        self.files.insert(to, was.durable_only());
                    }
                }
            }
        }
        self.boot = boot(&mut self.boots);
    }
}

fn full(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::StorageFull,
        format!("{}: no space left on device", path.display()),
    )
}

struct FaultLock {
    state: Arc<Mutex<FaultState>>,
    id: u64,
}
impl Drop for FaultLock {
    fn drop(&mut self) {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(holders) = s.locks.values_mut().find(|holders| holders.contains_key(&self.id)) {
            holders.remove(&self.id);
        }
        s.locks.retain(|_, holders| !holders.is_empty());
    }
}

impl Storage for FaultStorage {
    fn read_identity(&self, path: &Path, len: usize) -> io::Result<Option<(FileFacts, Vec<u8>)>> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let short = s.read_fault(path)?;
        let Some(file) = s.files.get(path) else {
            if path == Path::new("")
                || path == Path::new(".")
                || path == Path::new("/")
                || s.files.keys().any(|name| name.starts_with(path))
            {
                return Ok(Some((
                    FileFacts { dir: true, ino: 1, dev: 1, ..FileFacts::default() },
                    Vec::new(),
                )));
            }
            return Ok(None);
        };
        let facts = FileFacts {
            len: file.len_after(file.ops.len()) as u64,
            dir: false,
            modified_ns: file.modified,
            changed_ns: file.changed,
            ino: file.ino + 1,
            dev: 1,
        };
        let mut bytes = file.contents();
        bytes.truncate(len);
        if short && !bytes.is_empty() {
            bytes.pop();
        }
        Ok(Some((facts, bytes)))
    }
    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let short = s.read_fault(path)?;
        let bytes = s.files.get(path).ok_or_else(|| missing(path))?.contents();
        let at = usize::try_from(at).unwrap_or(usize::MAX).min(bytes.len());
        let mut got = out.len().min(bytes.len() - at);
        if short && got > 1 {
            got = if s.next_short == 0 && s.short_reads.is_none() {
                got - 1
            } else {
                1 + index(&mut s.rng, got - 1)
            };
        }
        out[..got].copy_from_slice(&bytes[at..at + got]);
        Ok(got)
    }
    fn read_all(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let short = s.read_fault(path)?;
        let mut bytes = s.files.get(path).map(Image::contents).unwrap_or_default();
        if short && !bytes.is_empty() {
            bytes.truncate(bytes.len() - 1);
        }
        Ok(bytes)
    }
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let short = s.read_fault(path)?;
        let mut bytes = s.files.get(path).ok_or_else(|| missing(path))?.contents();
        if short && !bytes.is_empty() {
            bytes.truncate(bytes.len() - 1);
        }
        Ok(bytes)
    }
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.room(path, bytes.len()).is_some() {
            return Err(full(path));
        }
        let (ino, now) = (s.next_ino, s.now);
        s.next_ino += 1;
        s.files.insert(
            path.to_owned(),
            Image { durable: bytes.to_vec(), ino, modified: now, changed: now, ..Image::default() },
        );
        s.sync_names(parent(path));
        s.flush();
        s.locks.remove(path);
        Ok(())
    }
    fn write_unsynced(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.room(path, bytes.len()).is_some() {
            return Err(full(path));
        }
        let was = s.files.remove(path);
        let (ino, now, epoch) = (s.next_ino, s.now, s.epoch);
        s.next_ino += 1;
        let mut new = Image { ino, modified: now, changed: now, ..Image::default() };
        new.push(Op::At(0, bytes.to_vec()), epoch, now);
        s.named(Named::Put { file: path.to_owned(), was });
        s.files.insert(path.to_owned(), new);
        s.locks.remove(path);
        Ok(())
    }
    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()> {
        let end = size(at)?.checked_add(bytes.len()).ok_or(io::ErrorKind::InvalidInput)?;
        size(end as u64)?;
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if !s.files.contains_key(path) {
            return Err(missing(path));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        if let Some(fits) = s.room(path, bytes.len()) {
            if fits > 0 {
                let now = s.now;
                let epoch = s.epoch;
                if let Some(file) = s.files.get_mut(path) {
                    file.push(Op::At(at, bytes[..fits].to_vec()), epoch, now);
                }
            }
            return Err(full(path));
        }
        let now = s.now;
        let epoch = s.epoch;
        if let Some(file) = s.files.get_mut(path) {
            file.push(Op::At(at, bytes.to_vec()), epoch, now);
        }
        Ok(())
    }
    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let fits = s.room(path, bytes.len());
        s.made(path);
        let n = fits.unwrap_or(bytes.len());
        let now = s.now;
        let epoch = s.epoch;
        if let Some(file) = s.files.get_mut(path) {
            file.push(Op::Append(bytes[..n].to_vec()), epoch, now);
        }
        if fits.is_some() { Err(full(path)) } else { Ok(()) }
    }
    fn barrier(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.sync_fault(path) {
            return Err(io::Error::other("injected sync failure"));
        }
        s.made(path);
        let now = s.epoch;
        let Some(file) = s.files.get_mut(path) else {
            return Err(missing(path));
        };
        let covers = file.ops.len();
        if covers != 0 {
            file.barriers.push((covers, now));
        }
        s.epoch += 1;
        Ok(())
    }
    fn sync(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.sync_fault(path) {
            return Err(io::Error::other("injected sync failure"));
        }
        s.made(path);
        let Some(file) = s.files.get_mut(path) else {
            return Err(missing(path));
        };
        file.sync(file.ops.len());
        s.flush();
        Ok(())
    }
    fn sync_existing(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.sync_fault(path) {
            return Err(io::Error::other("injected sync failure"));
        }
        let Some(file) = s.files.get_mut(path) else {
            return Err(missing(path));
        };
        file.sync(file.ops.len());
        s.flush();
        Ok(())
    }
    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.sync_names(dir);
        s.flush();
        Ok(())
    }
    fn truncate(&self, path: &Path, len: u64) -> io::Result<()> {
        size(len)?;
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.made(path);
        let now = s.now;
        let epoch = s.epoch;
        if let Some(file) = s.files.get_mut(path) {
            file.push(Op::Cut(len), epoch, now);
        }
        Ok(())
    }
    fn truncate_existing(&self, path: &Path, len: u64) -> io::Result<()> {
        size(len)?;
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let now = s.now;
        let epoch = s.epoch;
        let Some(file) = s.files.get_mut(path) else {
            return Err(missing(path));
        };
        file.push(Op::Cut(len), epoch, now);
        Ok(())
    }
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if from == to {
            if s.files.contains_key(from) {
                return Ok(());
            }
            return Err(missing(from));
        }
        let mut file = s.files.remove(from).ok_or_else(|| missing(from))?;
        s.flush();
        if let Some(covered) = file.barriers.iter().map(|(covers, _)| *covers).max() {
            file.sync(covered);
        }
        let was = s.files.insert(to.to_owned(), file);
        s.named(Named::Moved { from: from.to_owned(), to: to.to_owned(), was });
        s.sync_names(parent(to));
        if !same_dir(parent(from), parent(to)) {
            s.sync_names(parent(from));
        }
        s.locks.remove(to);
        if let Some(locks) = s.locks.remove(from) {
            s.locks.insert(to.to_owned(), locks);
        }
        Ok(())
    }
    fn rename_unsynced(&self, from: &Path, to: &Path) -> io::Result<()> {
        if from == to {
            return if self.exists(from) { Ok(()) } else { Err(missing(from)) };
        }
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let file = s.files.remove(from).ok_or_else(|| missing(from))?;
        let was = s.files.insert(to.to_owned(), file);
        s.named(Named::Moved { from: from.to_owned(), to: to.to_owned(), was });
        s.locks.remove(to);
        if let Some(locks) = s.locks.remove(from) {
            s.locks.insert(to.to_owned(), locks);
        }
        Ok(())
    }
    fn remove(&self, path: &Path) -> io::Result<()> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(was) = s.files.remove(path) {
            s.named(Named::Gone { file: path.to_owned(), was });
            s.locks.remove(path);
        }
        Ok(())
    }
    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if s.files.contains_key(dir) {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("{}: not a directory", dir.display()),
            ));
        }
        let mut names = BTreeSet::new();
        for path in s.files.keys() {
            if let Ok(rest) = path.strip_prefix(dir)
                && let Some(first) = rest.components().next()
            {
                names.insert(dir.join(first.as_os_str()));
            }
        }
        if names.is_empty()
            && dir != Path::new("")
            && dir != Path::new(".")
            && dir != Path::new("/")
            && !s.files.keys().any(|p| p.starts_with(dir))
        {
            return Err(missing(dir));
        }
        Ok(names.into_iter().collect())
    }
    fn stat(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        let s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(file) = s.files.get(path) {
            return Ok(Some(FileFacts {
                len: file.len_after(file.ops.len()) as u64,
                dir: false,
                modified_ns: file.modified,
                changed_ns: file.changed,
                ino: file.ino + 1,
                dev: 1,
            }));
        }
        if path == Path::new("")
            || path == Path::new(".")
            || path == Path::new("/")
            || s.files.keys().any(|name| name.starts_with(path))
        {
            return Ok(Some(FileFacts { dir: true, ino: 1, dev: 1, ..FileFacts::default() }));
        }
        Ok(None)
    }
    fn lock(&self, path: &Path, mode: LockMode) -> io::Result<LockResult> {
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.made(path);
        let outside = s.outside.get(path).copied();
        let holders = s.locks.entry(path.to_owned()).or_default();
        let free = match mode {
            LockMode::Shared => {
                holders.values().all(|m| *m == LockMode::Shared)
                    && outside != Some(LockMode::Exclusive)
            }
            LockMode::Exclusive => holders.is_empty() && outside.is_none(),
        };
        if !free {
            return Ok(LockResult::Contended);
        }
        let id = s.next_lock;
        s.next_lock += 1;
        if let Some(holders) = s.locks.get_mut(path) {
            holders.insert(id, mode);
        }
        Ok(LockResult::Locked(Lock(Box::new(FaultLock { state: self.state.clone(), id }))))
    }
    fn map(&self, path: &Path, extent: Extent) -> io::Result<Map> {
        let s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let bytes = s.files.get(path).map(Image::contents).unwrap_or_default();
        let (at, len) = range(bytes.len() as u64, extent)?;
        Ok(Map { inner: MapInner::Bytes(bytes), start: at as usize, len })
    }
    fn map_write(&self, path: &Path, len: u64) -> io::Result<MapWrite> {
        let len = size(len)?;
        self.truncate(path, 0)?;
        self.truncate(path, len as u64)?;
        let disk = self.clone();
        let path = path.to_owned();
        Ok(MapWrite(MapWriteInner::Bytes(
            vec![0; len],
            Some(Box::new(move |bytes| {
                let mut s = disk.state.lock().unwrap_or_else(|error| error.into_inner());
                let now = s.now;
                let epoch = s.epoch;
                if let Some(file) = s.files.get_mut(&path) {
                    file.push(Op::At(0, bytes), epoch, now);
                }
            })),
        )))
    }
    fn allocate(&self, path: &Path, len: u64) -> io::Result<()> {
        let len = size(len)?;
        let mut s = self.state.lock().unwrap_or_else(|error| error.into_inner());
        s.made(path);
        let now = s.now;
        let epoch = s.epoch;
        let Some(file) = s.files.get_mut(path) else {
            return Err(missing(path));
        };
        if file.len_after(file.ops.len()) < len {
            file.push(Op::Cut(len as u64), epoch, now);
        }
        Ok(())
    }
    fn wall_ns(&self) -> u64 {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).now
    }
    fn boot(&self) -> Result<Boot, NoBoot> {
        Ok(self.state.lock().unwrap_or_else(|error| error.into_inner()).boot)
    }
    fn create_dir_all(&self, _path: &Path) -> io::Result<()> {
        Ok(())
    }
}
