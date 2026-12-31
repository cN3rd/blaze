use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use super::*;

static TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Default)]
pub struct StdStorage {
    root: PathBuf,
}

impl StdStorage {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, path: &Path) -> io::Result<PathBuf> {
        if path.is_absolute() && self.root.as_os_str().is_empty() {
            return Ok(path.to_owned());
        }
        if path.components().any(|part| part == std::path::Component::ParentDir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid storage path: {}", path.display()),
            ));
        }
        if path.is_absolute() {
            if path.starts_with(&self.root) {
                return Ok(path.to_owned());
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("storage path outside root: {}", path.display()),
            ));
        }
        if !self.root.as_os_str().is_empty() && path.starts_with(&self.root) {
            return Ok(path.to_owned());
        }
        if self.root.as_os_str().is_empty() {
            Ok(if path.as_os_str().is_empty() { PathBuf::from(".") } else { path.to_owned() })
        } else {
            Ok(self.root.join(path))
        }
    }

    fn open_sync(&self, path: &Path, create: bool) -> io::Result<File> {
        self.create_parents(path)?;
        match File::open(path) {
            Ok(file) => Ok(file),
            Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                OpenOptions::new().write(true).create(true).truncate(false).open(path)
            }
            Err(error) => Err(error),
        }
    }

    fn create_parents(&self, path: &Path) -> io::Result<()> {
        let dir = parent(path);
        if !dir.is_dir() {
            make_dirs(dir)?;
        }
        Ok(())
    }

    fn replace(&self, path: &Path, bytes: &[u8], synced: bool) -> io::Result<()> {
        self.create_parents(path)?;
        let mut file = None;
        let mut temp = PathBuf::new();
        for _ in 0..128 {
            let n = TEMP.fetch_add(1, Ordering::Relaxed);
            temp = parent(path).join(format!(".blaze-{}-{n}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&temp) {
                Ok(open) => {
                    file = Some(open);
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }

        let mut file = file.ok_or_else(|| {
            io::Error::new(io::ErrorKind::AlreadyExists, "no temporary storage name")
        })?;
        let result = (|| {
            file.write_all(bytes)?;
            if synced {
                file.sync_all()?;
            }
            drop(file);
            fs::rename(&temp, path)?;
            if synced {
                sync_dir(parent(path))?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}

fn facts(meta: &fs::Metadata) -> FileFacts {
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|time| u64::try_from(time.as_nanos()).ok())
        .unwrap_or(0);
    #[cfg(unix)]
    let (changed_ns, ino, dev) = {
        use std::os::unix::fs::MetadataExt;
        (
            (meta.ctime() as u64)
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.ctime_nsec() as u64),
            meta.ino(),
            meta.dev(),
        )
    };
    #[cfg(not(unix))]
    let (changed_ns, ino, dev) = (0, 0, 0);
    FileFacts { len: meta.len(), dir: meta.is_dir(), modified_ns, changed_ns, ino, dev }
}

impl Storage for StdStorage {
    fn read_identity(&self, path: &Path, len: usize) -> io::Result<Option<(FileFacts, Vec<u8>)>> {
        let file = match File::open(self.path(path)?) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let meta = file.metadata()?;
        if meta.is_dir() {
            return Ok(Some((facts(&meta), Vec::new())));
        }
        let mut bytes = vec![0; len];
        let mut got = 0;
        while got < len {
            #[cfg(unix)]
            let n = {
                use std::os::unix::fs::FileExt;
                file.read_at(&mut bytes[got..], got as u64)
            };
            #[cfg(windows)]
            let n = {
                use std::os::windows::fs::FileExt;
                file.seek_read(&mut bytes[got..], got as u64)
            };
            #[cfg(not(any(unix, windows)))]
            let n = {
                use std::io::{Read, Seek};
                let mut file = &file;
                file.seek(io::SeekFrom::Start(got as u64))?;
                file.read(&mut bytes[got..])
            };
            match n {
                Ok(0) => break,
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        bytes.truncate(got);
        Ok(Some((facts(&meta), bytes)))
    }
    fn read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize> {
        let file = File::open(self.path(path)?)?;
        if out.is_empty() {
            return Ok(0);
        }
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
        #[cfg(not(any(unix, windows)))]
        {
            use std::io::{Read, Seek};
            let mut file = file;
            file.seek(io::SeekFrom::Start(at))?;
            file.read(out)
        }
    }

    fn read_all(&self, path: &Path) -> io::Result<Vec<u8>> {
        match fs::read(self.path(path)?) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            other => other,
        }
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.replace(&self.path(path)?, bytes, true)
    }

    fn write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(path)?;
        let file = OpenOptions::new().write(true).open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let mut done = 0;
            while done < bytes.len() {
                match file.write_at(
                    &bytes[done..],
                    at.checked_add(done as u64).ok_or(io::ErrorKind::InvalidInput)?,
                ) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => done += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let mut done = 0;
            while done < bytes.len() {
                match file.seek_write(
                    &bytes[done..],
                    at.checked_add(done as u64).ok_or(io::ErrorKind::InvalidInput)?,
                ) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => done += n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            use std::io::Seek;
            let mut file = file;
            file.seek(io::SeekFrom::Start(at))?;
            file.write_all(bytes)
        }
    }

    fn write_unsynced(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.replace(&self.path(path)?, bytes, false)
    }

    fn append(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let path = self.path(path)?;
        self.create_parents(&path)?;
        OpenOptions::new().create(true).append(true).open(path)?.write_all(bytes)
    }

    fn barrier(&self, path: &Path) -> io::Result<()> {
        let path = self.path(path)?;
        let file = self.open_sync(&path, true)?;
        #[cfg(target_os = "linux")]
        {
            file.sync_data()
        }
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            const F_BARRIERFSYNC: i32 = 85;
            // SAFETY: `file` is open for the duration of this call, and
            // F_BARRIERFSYNC takes no additional pointer argument.
            let result = unsafe { libc::fcntl(file.as_raw_fd(), F_BARRIERFSYNC) };
            if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            file.sync_data()
        }
    }

    fn sync(&self, path: &Path) -> io::Result<()> {
        let path = self.path(path)?;
        self.open_sync(&path, true)?.sync_all()
    }

    fn sync_existing(&self, path: &Path) -> io::Result<()> {
        let path = self.path(path)?;
        self.open_sync(&path, false)?.sync_all()
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        let dir = self.path(dir)?;
        sync_dir(&dir)
    }

    fn truncate(&self, path: &Path, len: u64) -> io::Result<()> {
        let path = self.path(path)?;
        self.create_parents(&path)?;
        OpenOptions::new().write(true).create(true).truncate(false).open(path)?.set_len(len)
    }

    fn truncate_existing(&self, path: &Path, len: u64) -> io::Result<()> {
        OpenOptions::new().write(true).open(self.path(path)?)?.set_len(len)
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (self.path(from)?, self.path(to)?);
        fs::metadata(&from)?;
        self.create_parents(&to)?;
        fs::rename(&from, &to)?;
        sync_dir(parent(&to))?;
        if parent(&from) != parent(&to) {
            sync_dir(parent(&from))?;
        }
        Ok(())
    }

    fn rename_unsynced(&self, from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (self.path(from)?, self.path(to)?);
        fs::metadata(&from)?;
        self.create_parents(&to)?;
        fs::rename(from, to)
    }

    fn remove(&self, path: &Path) -> io::Result<()> {
        match fs::remove_file(self.path(path)?) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let dir = self.path(dir)?;
        let requested = if self.root.as_os_str().is_empty() {
            &dir
        } else {
            dir.strip_prefix(&self.root).unwrap_or(&dir)
        };
        let mut names = fs::read_dir(&dir)?
            .map(|entry| {
                entry.map(|entry| {
                    if self.root.as_os_str().is_empty() {
                        entry.path()
                    } else {
                        requested.join(entry.file_name())
                    }
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        names.sort();
        Ok(names)
    }

    fn stat(&self, path: &Path) -> io::Result<Option<FileFacts>> {
        let meta = match fs::metadata(self.path(path)?) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(Some(facts(&meta)))
    }

    fn lock(&self, path: &Path, mode: LockMode) -> io::Result<LockResult> {
        let path = self.path(path)?;
        self.create_parents(&path)?;
        let file =
            OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
        #[cfg(unix)]
        {
            let operation = match mode {
                LockMode::Shared => rustix::fs::FlockOperation::NonBlockingLockShared,
                LockMode::Exclusive => rustix::fs::FlockOperation::NonBlockingLockExclusive,
            };
            match rustix::fs::flock(&file, operation) {
                Ok(()) => Ok(LockResult::Locked(Lock(Box::new(file)))),
                Err(rustix::io::Errno::WOULDBLOCK) => Ok(LockResult::Contended),
                Err(error) => Err(error.into()),
            }
        }
        #[cfg(windows)]
        {
            let result = match mode {
                LockMode::Shared => file.lock_shared(),
                LockMode::Exclusive => file.lock(),
            };
            match result {
                Ok(()) => Ok(LockResult::Locked(Lock(Box::new(file)))),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(LockResult::Contended),
                Err(e) => Err(e),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = (file, mode);
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    fn map(&self, path: &Path, extent: Extent) -> io::Result<Map> {
        let file = File::open(self.path(path)?)?;
        let (at, len) = range(file.metadata()?.len(), extent)?;
        if len == 0 {
            return Ok(Map { inner: MapInner::Bytes(Vec::new()), start: 0, len });
        }
        let granularity = blaze_core::fs::granularity() as u64;
        let start = at % granularity;
        let mut opts = memmap2::MmapOptions::new();
        opts.offset(at - start).len(len + start as usize);
        // SAFETY: callers must not write or truncate mapped bytes while the map lives.
        let inner = unsafe { opts.map(&file) }?;
        Ok(Map { inner: MapInner::File(inner), start: start as usize, len })
    }

    fn map_write(&self, path: &Path, len: u64) -> io::Result<MapWrite> {
        let size = size(len)?;
        let path = self.path(path)?;
        self.create_parents(&path)?;
        let file =
            OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path)?;
        file.set_len(len)?;
        if size == 0 {
            return Ok(MapWrite(MapWriteInner::Bytes(Vec::new(), None)));
        }
        // SAFETY: callers must not concurrently write or truncate the same file while mapped.
        let map = unsafe { memmap2::MmapOptions::new().len(size).map_mut(&file) }?;
        Ok(MapWrite(MapWriteInner::File(map)))
    }

    fn allocate(&self, path: &Path, len: u64) -> io::Result<()> {
        let path = self.path(path)?;
        self.create_parents(&path)?;
        let file = OpenOptions::new().write(true).create(true).truncate(false).open(path)?;
        if len <= file.metadata()?.len() {
            return Ok(());
        }
        #[cfg(target_os = "linux")]
        {
            rustix::fs::fallocate(&file, rustix::fs::FallocateFlags::empty(), 0, len)?;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            file.set_len(len)
        }
    }

    fn wall_ns(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| u64::try_from(d.as_nanos()).ok())
            .unwrap_or(0)
    }

    fn boot(&self) -> Result<Boot, NoBoot> {
        #[cfg(target_os = "linux")]
        {
            blaze_core::boot::system()
        }
        #[cfg(target_os = "macos")]
        {
            use std::ffi::CStr;
            let mut bytes = [0u8; 64];
            let mut len = bytes.len();
            // SAFETY: the key is NUL-terminated and the live stack buffer has
            // `len` writable bytes; sysctlbyname updates `len` before return.
            let result = unsafe {
                libc::sysctlbyname(
                    c"kern.bootsessionuuid".as_ptr(),
                    bytes.as_mut_ptr().cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if result != 0 {
                return Err(NoBoot {
                    source: "kern.bootsessionuuid",
                    why: io::Error::last_os_error().to_string(),
                });
            }
            let text = bytes.get(..len).unwrap_or_default();
            let text = text.strip_suffix(b"\0").unwrap_or(text);
            let text = text.strip_suffix(b"\n").unwrap_or(text);
            let mut result = [0u8; 16];
            let mut n = 0;
            for (i, b) in text.iter().enumerate() {
                if matches!(i, 8 | 13 | 18 | 23) {
                    if *b != b'-' {
                        break;
                    }
                    continue;
                }
                let Some(value) = (*b as char).to_digit(16) else {
                    break;
                };
                if n >= 32 {
                    break;
                }
                result[n / 2] |= (value as u8) << if n % 2 == 0 { 4 } else { 0 };
                n += 1;
            }
            if n != 32 || text.len() != 36 {
                return Err(NoBoot { source: "kern.bootsessionuuid", why: "invalid UUID".into() });
            }
            Ok(Boot(result))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Err(NoBoot { source: "this target", why: "no boot identity".into() })
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        fs::read(self.path(path)?)
    }

    fn supports_direct_mmap(&self) -> bool {
        true
    }

    fn create_dir_all(&self, path: &Path) -> io::Result<()> {
        make_dirs(&self.path(path)?)
    }
}

fn sync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

fn make_dirs(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        make_dirs(p)?;
    }
    match fs::create_dir(path) {
        Ok(()) => sync_dir(parent(path)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        Err(e) => Err(e),
    }
}
