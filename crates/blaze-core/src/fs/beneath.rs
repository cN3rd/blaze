//! Kernel-enforced capability confinement (`openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`
//! where the kernel has it and allows it, else an `openat` + `O_NOFOLLOW` component walk: one
//! [`BeneathRoute`] chosen once per process, never switched on a failure) and zero-memset uninitialized
//! `pread` directly into a caller's `std::vec::Vec<u8, A>`.

use core::{alloc::Allocator, mem::MaybeUninit};
use std::{fs::File, io, path::Path};

#[cfg(unix)]
#[cfg(unix)]
use rustix::{
    fs::{self as sys_io, Mode, OFlags},
    io::Errno,
};
#[cfg(unix)]
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};

use crate::{FileName, threads::inline::LentRead};

#[cfg(unix)]
use crate::raw::INTERRUPTS_MOST;

/// A cached kernel directory descriptor (`O_RDONLY | O_DIRECTORY | O_CLOEXEC`) for a driver's
/// root directory. Kept once per [`crate::threads::inline::Inline`] so confined opens start
/// directly at `root_fd` instead of walking the absolute path prefix from `/` on every call.
pub(crate) struct RootDir {
    #[cfg(unix)]
    fd: Option<OwnedFd>,
}

impl RootDir {
    /// Opens `root` as a directory descriptor if it exists; `None` if it cannot be opened yet
    /// (for example a root created lazily later), in which case callers open `root` on demand.
    pub(crate) fn open(root: &Path) -> RootDir {
        #[cfg(unix)]
        {
            RootDir { fd: open_dir_fd(root).ok() }
        }
        #[cfg(not(unix))]
        {
            let _ = root;
            RootDir {}
        }
    }

    #[cfg(unix)]
    pub(crate) fn as_fd(&self) -> Option<BorrowedFd<'_>> {
        self.fd.as_ref().map(|f| f.as_fd())
    }
}

#[cfg(unix)]
fn open_dir_fd(path: &Path) -> io::Result<OwnedFd> {
    super::with_c_path(path, |cpath| {
        let flags = rustix::fs::OFlags::RDONLY
            | rustix::fs::OFlags::DIRECTORY
            | rustix::fs::OFlags::CLOEXEC;
        let mut interrupted = 0;
        loop {
            match rustix::fs::open(cpath, flags, rustix::fs::Mode::empty()) {
                Ok(fd) => return Ok(fd),
                Err(rustix::io::Errno::INTR) if interrupted < INTERRUPTS_MOST => {
                    interrupted += 1;
                }
                Err(errno) => return Err(errno.into()),
            }
        }
    })
}

/// How an open beneath a driver's root ([`open_beneath_readonly`], [`open_beneath_dir`]) keeps
/// to the root on this system: chosen once per process ([`beneath_route`]) from a stated fact,
/// said once under a span, and never switched on a failure (rules 3 and 78). The chosen
/// route's failure is the error, naming the file ([`BeneathRefused`]).
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BeneathRoute {
    /// `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` (Linux 5.6): the kernel resolves the
    /// whole path in one call.
    #[cfg(target_os = "linux")]
    Openat2,
    /// `openat(O_NOFOLLOW)` a component at a time from the root's descriptor, because of `why`.
    Walk { why: WalkWhy },
}

/// Why [`BeneathRoute::Walk`] is the route here: the fact it was chosen from.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WalkWhy {
    /// Not Linux: the system has no `openat2` (macOS).
    #[cfg(not(target_os = "linux"))]
    NotLinux,
    /// The kernel lacks `openat2`: its probe answered `ENOSYS` (a kernel before 5.6).
    #[cfg(target_os = "linux")]
    KernelLacksOpenat2,
    /// `openat2` is denied in this process: its probe answered `EPERM` or `EACCES` (a seccomp
    /// filter or a sysctl), whether or not the kernel has it. A different fact from
    /// [`WalkWhy::KernelLacksOpenat2`], said apart.
    #[cfg(target_os = "linux")]
    Openat2Denied,
}

#[cfg(unix)]
impl BeneathRoute {
    /// The route and why, as its span and its errors say it.
    const fn name(self) -> &'static str {
        match self {
            #[cfg(target_os = "linux")]
            BeneathRoute::Openat2 => "openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)",
            #[cfg(not(target_os = "linux"))]
            BeneathRoute::Walk { why: WalkWhy::NotLinux } => {
                "openat(O_NOFOLLOW) a component at a time (no openat2 on this system)"
            }
            #[cfg(target_os = "linux")]
            BeneathRoute::Walk { why: WalkWhy::KernelLacksOpenat2 } => {
                "openat(O_NOFOLLOW) a component at a time (the kernel lacks openat2: ENOSYS)"
            }
            #[cfg(target_os = "linux")]
            BeneathRoute::Walk { why: WalkWhy::Openat2Denied } => {
                "openat(O_NOFOLLOW) a component at a time (openat2 is denied here: EPERM/EACCES, a seccomp filter or a sysctl)"
            }
        }
    }
}

#[cfg(unix)]
impl core::fmt::Display for BeneathRoute {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.name())
    }
}

/// What the system says of `openat2`: the one input of [`choose_route`].
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Openat2Fact {
    /// Not Linux.
    #[cfg(not(target_os = "linux"))]
    NotThisOs,
    /// Present and allowed (`KernelFacts`' probe: `EINVAL` for a too-short `how`).
    #[cfg(target_os = "linux")]
    Present,
    /// `ENOSYS`.
    #[cfg(target_os = "linux")]
    Absent,
    /// `EPERM` or `EACCES`.
    #[cfg(target_os = "linux")]
    Denied,
}

/// The route a system with `openat2` as `fact` says takes: `openat2` where it is there and
/// allowed, else the walk with the reason kept apart (absent is not denied).
#[cfg(unix)]
const fn choose_route(fact: Openat2Fact) -> BeneathRoute {
    match fact {
        #[cfg(not(target_os = "linux"))]
        Openat2Fact::NotThisOs => BeneathRoute::Walk { why: WalkWhy::NotLinux },
        #[cfg(target_os = "linux")]
        Openat2Fact::Present => BeneathRoute::Openat2,
        #[cfg(target_os = "linux")]
        Openat2Fact::Absent => BeneathRoute::Walk { why: WalkWhy::KernelLacksOpenat2 },
        #[cfg(target_os = "linux")]
        Openat2Fact::Denied => BeneathRoute::Walk { why: WalkWhy::Openat2Denied },
    }
}

/// Why probing the system's openat2 support failed.
#[cfg(target_os = "linux")]
type FactsError = rustix::io::Errno;
#[cfg(all(unix, not(target_os = "linux")))]
type FactsError = core::convert::Infallible;

/// The system's `openat2` fact, probed by opening the working directory.
#[cfg(unix)]
fn openat2_fact() -> Result<Openat2Fact, FactsError> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{ResolveFlags, openat2};
        match openat2(
            sys_io::CWD,
            c".",
            OFlags::PATH,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
        ) {
            Ok(_) => Ok(Openat2Fact::Present),
            Err(Errno::NOSYS) => Ok(Openat2Fact::Absent),
            Err(Errno::PERM | Errno::ACCESS) => Ok(Openat2Fact::Denied),
            Err(other) => Err(other),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Openat2Fact::NotThisOs)
    }
}

/// The route of this process, decided once.
#[cfg(unix)]
static ROUTE: std::sync::OnceLock<Result<BeneathRoute, FactsError>> = std::sync::OnceLock::new();

/// This process's [`BeneathRoute`]: decided the first time from [`openat2_fact`] and said once
/// under a span naming the route and why; the facts' probe failing is the error, every time.
#[cfg(unix)]
pub(crate) fn beneath_route() -> io::Result<BeneathRoute> {
    let decided = *ROUTE.get_or_init(|| openat2_fact().map(choose_route));
    // alloc: an error path.
    let route = decided.map_err(io::Error::other)?;
    Ok(route)
}

/// An open beneath the driver's root that its route refused: the route, the file, and the
/// kernel's answer (whose kind the `io::Error` carrying it keeps).
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct BeneathRefused {
    pub(crate) route: BeneathRoute,
    pub(crate) rel: FileName,
    pub(crate) error: io::Error,
}

#[cfg(unix)]
impl core::fmt::Display for BeneathRefused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "opening {} beneath the driver's root by {}: {}",
            self.rel, self.route, self.error
        )
    }
}

#[cfg(unix)]
impl core::error::Error for BeneathRefused {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        Some(&self.error)
    }
}

/// `error` of `route` opening `rel`, as an `io::Error` of the same kind naming them.
#[cfg(unix)]
fn refused(route: BeneathRoute, rel: &FileName, error: io::Error) -> io::Error {
    let kind = error.kind();
    // alloc: an error path.
    io::Error::new(kind, BeneathRefused { route, rel: rel.clone(), error })
}

/// Opens `rel` beneath `root` strictly without following any symbolic link in any intermediate
/// directory or at the final leaf, by this process's [`BeneathRoute`]
/// (`openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, or `O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`
/// component-by-component via `openat`).
#[cfg(unix)]
pub(crate) fn open_beneath_readonly(
    root_dir: &RootDir,
    root: &Path,
    rel: &FileName,
) -> io::Result<File> {
    open_beneath(root_dir, root, rel, Leaf::File).map(File::from)
}

#[cfg(unix)]
fn open_beneath(
    root_dir: &RootDir,
    root: &Path,
    rel: &FileName,
    leaf: Leaf,
) -> io::Result<OwnedFd> {
    let route = beneath_route()?;
    let owned_root;
    let base_fd: BorrowedFd<'_> = match root_dir.as_fd() {
        Some(fd) => fd,
        None => {
            owned_root = open_dir_fd(root)?;
            owned_root.as_fd()
        }
    };
    let opened = match route {
        #[cfg(target_os = "linux")]
        BeneathRoute::Openat2 => {
            let kind = match leaf {
                Leaf::File => OFlags::NONBLOCK,
                Leaf::Directory => OFlags::DIRECTORY,
            };
            openat2_beneath(base_fd, rel, OFlags::RDONLY | kind)
        }
        BeneathRoute::Walk { .. } => walk_beneath(base_fd, rel, leaf),
    };
    opened.map_err(|error| refused(route, rel, error))
}

/// [`BeneathRoute::Openat2`]: `rel` opened beneath `base_fd` with `flags`, close-on-exec, in
/// one `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`. Every answer but `EINTR` is the
/// error, `ENOSYS` and `EPERM` too: the route was chosen from the facts before the call.
#[cfg(target_os = "linux")]
fn openat2_beneath(base_fd: BorrowedFd<'_>, rel: &FileName, flags: OFlags) -> io::Result<OwnedFd> {
    use rustix::fs::ResolveFlags;
    super::with_c_path(Path::new(rel.as_str()), |cpath| {
        let mut interrupted = 0;
        loop {
            let opened = sys_io::openat2(
                base_fd,
                cpath,
                flags | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS,
            );
            match opened {
                Ok(fd) => return Ok(fd),
                Err(Errno::INTR) if interrupted < INTERRUPTS_MOST => {
                    interrupted += 1;
                }
                Err(errno) => return Err(errno.into()),
            }
        }
    })
}

/// Only the final component may be a non-directory. Neither choice can
/// relax close-on-exec or link confinement, even for a reopened cursor.
#[cfg(unix)]
#[derive(Clone, Copy)]
enum Leaf {
    File,
    Directory,
}

#[cfg(unix)]
fn walk_beneath(base: BorrowedFd<'_>, rel: &FileName, leaf: Leaf) -> io::Result<OwnedFd> {
    let mut parts = rel.as_str().split('/').peekable();
    let mut current: Option<OwnedFd> = None;
    while let Some(part) = parts.next() {
        if part.is_empty() || part == "." || part == ".." {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid relative path component",
            ));
        }
        let dir = match &current {
            Some(fd) => fd.as_fd(),
            None => base,
        };
        let kind = if parts.peek().is_none() { leaf } else { Leaf::Directory };
        current = Some(openat_one(dir, part, kind)?);
    }
    current.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty relative path"))
}

#[cfg(unix)]
fn openat_one(dir: BorrowedFd<'_>, component: &str, kind: Leaf) -> io::Result<OwnedFd> {
    let flags = OFlags::RDONLY
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC
        | match kind {
            Leaf::File => OFlags::NONBLOCK,
            Leaf::Directory => OFlags::DIRECTORY,
        };
    super::with_c_path(Path::new(component), |cpath| {
        let mut interrupted = 0;
        loop {
            match sys_io::openat(dir, cpath, flags, Mode::empty()) {
                Ok(fd) => return Ok(fd),
                Err(Errno::INTR) if interrupted < INTERRUPTS_MOST => {
                    interrupted += 1;
                }
                Err(errno) => return Err(errno.into()),
            }
        }
    })
}

// A joined path can follow a reparse point. Confined operations require
// handle-relative traversal, including for directory enumeration and removal.
#[cfg(not(unix))]
fn confinement_unavailable() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "handle-relative filesystem confinement unavailable on this platform",
    )
}

#[cfg(not(unix))]
pub(crate) fn open_beneath_readonly(
    _root_dir: &RootDir,
    _root: &Path,
    _rel: &FileName,
) -> io::Result<File> {
    Err(confinement_unavailable())
}

/// Positional read directly into an uninitialized slice (zero `memset(0)` on Unix via `pread`).
#[cfg(unix)]
pub(crate) fn read_at_uninit(
    file: &File,
    into: &mut [MaybeUninit<u8>],
    at: u64,
) -> io::Result<usize> {
    if into.is_empty() {
        return Ok(0);
    }
    let count = into.len().min(usize::try_from(i32::MAX).unwrap_or(usize::MAX));
    libc::off_t::try_from(at)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "offset exceeds off_t"))?;
    let mut interrupted = 0;
    loop {
        let dst = into.get_mut(..count).ok_or_else(|| io::Error::other("short pread buffer"))?;
        match rustix::io::pread(file, dst, at).map(|(read, _)| read.len()) {
            Ok(n) if n <= count => return Ok(n),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "pread exceeded destination",
                ));
            }
            Err(Errno::INTR) if interrupted < INTERRUPTS_MOST => {
                interrupted += 1;
            }
            Err(errno) => return Err(errno.into()),
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn read_at_uninit(
    file: &File,
    into: &mut [MaybeUninit<u8>],
    at: u64,
) -> io::Result<usize> {
    for b in into.iter_mut() {
        b.write(0);
    }
    // SAFETY: every byte was initialized above and the slice keeps the exclusive borrow.
    #[expect(unsafe_code, reason = "all elements were initialized to 0 immediately above")]
    let slice =
        unsafe { core::slice::from_raw_parts_mut(into.as_mut_ptr().cast::<u8>(), into.len()) };
    super::read_at(file, slice, at)
}

/// Reads an already-opened regular `file` directly into `into`'s uninitialized spare capacity:
/// `fstat` for length, `try_reserve(len + 1)` (NO zero-fill!), `pread` directly into spare
/// capacity, and `set_len` once EOF confirms the full `stated` bytes. On `NoRoom`, `Moved`, or `Err`,
/// `into.len()` stays untouched.
pub(crate) fn read_open_into_vec<A: Allocator>(
    file: &File,
    into: &mut std::vec::Vec<u8, A>,
) -> io::Result<LentRead> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let stated = meta.len();
    let Some(asked) = super::whole_read_len(stated) else {
        return Ok(LentRead::NoRoom { len: stated });
    };
    if into.try_reserve(asked).is_err() {
        return Ok(LentRead::NoRoom { len: stated });
    }
    let start = into.len();
    let outcome = super::read_stated(stated, into.spare_capacity_mut(), |dst, at| {
        read_at_uninit(file, dst, at)
    })?;
    if matches!(outcome, LentRead::Read { .. }) {
        // SAFETY: try_reserve guaranteed start + asked fits. Read proves pread
        // initialized exactly the first asked - 1 spare bytes before EOF.
        #[expect(unsafe_code, reason = "publish only the initialized payload, excluding the probe")]
        unsafe {
            into.set_len(start + (asked - 1));
        }
    }
    Ok(outcome)
}

/// [`crate::Effect::ReadAll`] straight into `into`'s uninitialized spare capacity (zero
/// `memset(0)`, zero intermediate `Vec`, zero copy). A missing file reads as 0 bytes.
pub(crate) fn read_whole_into_vec<A: Allocator>(
    path: &Path,
    into: &mut std::vec::Vec<u8, A>,
) -> io::Result<LentRead> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(LentRead::Read { len: 0 });
        }
        Err(error) => return Err(error),
    };
    read_open_into_vec(&file, into)
}

/// Kernel-confined read (whole file when `range` is `None`, or positional `[at..at+len]` when
/// `Some((at, len))`): opens `rel` strictly beneath `root_dir` via `openat`/`O_NOFOLLOW` (Linux:
/// `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`) and reads straight into `into`'s
/// uninitialized spare capacity (zero `memset(0)`, zero intermediate copy).
pub(crate) fn read_confined_into_vec<A: Allocator>(
    root_dir: &RootDir,
    root: &Path,
    rel: &FileName,
    range: Option<(u64, usize)>,
    into: &mut std::vec::Vec<u8, A>,
) -> io::Result<LentRead> {
    let file = match open_beneath_readonly(root_dir, root, rel) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(LentRead::NotFound),
        Err(error) => return Err(error),
    };
    let Some((at, len)) = range else {
        return read_open_into_vec(&file, into);
    };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    if len == 0 {
        return Ok(LentRead::Read { len: 0 });
    }
    if into.try_reserve(len).is_err() {
        return Ok(LentRead::NoRoom { len: crate::wide_len(len) });
    }
    let start = into.len();
    let Some(spare) = into.spare_capacity_mut().get_mut(..len) else {
        return Ok(LentRead::NoRoom { len: crate::wide_len(len) });
    };
    let filled = super::read_spare_at(&file, spare, at)?;
    // SAFETY: each read initialized its returned prefix of the remaining reserved bytes.
    #[expect(
        unsafe_code,
        reason = "pread initialized exactly `filled` bytes at `start..start + filled` within reserved capacity"
    )]
    unsafe {
        into.set_len(start + filled);
    }
    Ok(LentRead::Read { len: crate::wide_len(filled) })
}

/// Opens directory `rel` strictly beneath `root_dir` without following any symbolic link in any
/// component, by this process's [`BeneathRoute`] (`openat2(O_DIRECTORY | RESOLVE_BENEATH |
/// RESOLVE_NO_SYMLINKS)`, or component-by-component `openat(O_DIRECTORY | O_NOFOLLOW)`).
#[cfg(unix)]
fn open_beneath_dir(root_dir: &RootDir, root: &Path, rel: &FileName) -> io::Result<OwnedFd> {
    open_beneath(root_dir, root, rel, Leaf::Directory)
}

/// Walks every non-`.` / non-`..` entry of an open directory descriptor via `getdents64` on Linux.
#[cfg(target_os = "linux")]
fn for_each_entry(
    dir_fd: OwnedFd,
    mut visit: impl FnMut(BorrowedFd<'_>, &core::ffi::CStr) -> io::Result<()>,
) -> io::Result<()> {
    let borrowed = dir_fd.as_fd();
    let mut buf = [MaybeUninit::uninit(); 16 << 10];
    let mut entries = sys_io::RawDir::new(borrowed, &mut buf);
    let mut interrupted = 0;
    loop {
        let entry = match entries.next() {
            Some(Ok(entry)) => {
                interrupted = 0;
                entry
            }
            None => return Ok(()),
            Some(Err(Errno::INTR)) if interrupted < INTERRUPTS_MOST => {
                interrupted += 1;
                continue;
            }
            Some(Err(errno)) => return Err(errno.into()),
        };
        let name = entry.file_name();
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            visit(borrowed, name)?;
        }
    }
}

/// Walks every non-`.` / non-`..` entry of an open directory descriptor via `fdopendir` +
/// `readdir` on macOS.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "fdopendir takes ownership of a valid directory fd; readdir borrows its entries"
)]
fn for_each_entry(
    dir_fd: OwnedFd,
    mut visit: impl FnMut(BorrowedFd<'_>, &core::ffi::CStr) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::fd::{AsRawFd as _, IntoRawFd as _};
    // SAFETY: fdopendir takes ownership only on success; on failure dir_fd closes normally.
    let dir = unsafe { libc::fdopendir(dir_fd.as_raw_fd()) };
    if dir.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = dir_fd.into_raw_fd();
    struct Dir(*mut libc::DIR);
    impl Drop for Dir {
        fn drop(&mut self) {
            // SAFETY: the DIR* is owned and closed once.
            unsafe {
                libc::closedir(self.0);
            }
        }
    }
    let guard = Dir(dir);
    // SAFETY: guard keeps the stream and its fd alive through the iteration.
    let fd = unsafe { libc::dirfd(guard.0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: guard owns this descriptor until the function returns.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    loop {
        // SAFETY: libc::__error points to this thread's errno; readdir borrows the live DIR*.
        unsafe {
            *libc::__error() = 0;
        }
        let ent = unsafe { libc::readdir(guard.0) };
        if ent.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return if error.raw_os_error() == Some(0) { Ok(()) } else { Err(error) };
        }
        // SAFETY: d_name is a NUL-terminated field in the live dirent, until the next readdir.
        let name = unsafe { core::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            visit(borrowed, name)?;
        }
    }
}

/// Kernel-confined directory listing: opens `rel` strictly beneath `root_dir` without following
/// any symbolic link (`openat2(O_DIRECTORY | RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)` on Linux,
/// component `openat(O_DIRECTORY | O_NOFOLLOW)` on Unix) and reads entries straight from that
/// descriptor (`getattrlistbulk` on macOS, `getdents64` + `fstatat(AT_SYMLINK_NOFOLLOW)` on Linux)
/// with zero TOCTOU.
#[cfg(unix)]
pub(crate) fn entries_confined(
    root_dir: &RootDir,
    root: &Path,
    rel: &FileName,
    name: &crate::DirName,
) -> io::Result<crate::Listing> {
    let dir_fd = open_beneath_dir(root_dir, root, rel)?;
    const CONFINED_LISTING_MOST: usize = 65_536;
    let mut found = crate::ListingBuilder::new(name.clone());
    let mut seen: usize = 0;
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        super::bulk::each_fd(dir_fd.as_fd(), Path::new(rel.as_str()), |leaf, stamp, _| {
            if seen >= CONFINED_LISTING_MOST {
                return Err(io::Error::other("confined directory listing exceeds entry limit"));
            }
            seen += 1;
            found.push(leaf.as_bytes(), stamp)?;
            Ok(())
        })?;
        // `dir_fd` drops cleanly here.
    }
    #[cfg(not(target_os = "macos"))]
    {
        for_each_entry(dir_fd, |borrowed, cname| {
            if seen >= CONFINED_LISTING_MOST {
                return Err(io::Error::other("confined directory listing exceeds entry limit"));
            }
            seen += 1;
            let stamp = super::stamp_at(borrowed, cname);
            found.push(cname.to_bytes(), stamp)?;
            Ok(())
        })?;
    }
    Ok(found.finish()?)
}

/// Streams directory entries over `rel` (or `root_dir` when `rel` is `None`) in O(1) memory without
/// materializing a bounded [`crate::Listing`], unlinking any regular-file `<key>.part-<tag>`
/// scratch entry for which `should_remove(name, tag)` returns `true`. Returns `Ok(0)` when the
/// directory does not exist yet.
#[cfg(unix)]
pub(crate) fn sweep_parts_confined(
    root_dir: &RootDir,
    root: &Path,
    rel: Option<&FileName>,
    mut should_remove: impl FnMut(&str, u64) -> bool,
) -> io::Result<u32> {
    let opened = match rel {
        Some(rel) => open_beneath_dir(root_dir, root, rel),
        // Reopen the pinned directory with its own cursor. A duplicate would
        // share an offset, and resolving the original path can change roots.
        None => match root_dir.as_fd() {
            Some(fd) => openat_one(fd, ".", Leaf::Directory),
            None => open_dir_fd(root),
        },
    };
    let dir_fd = match opened {
        Ok(fd) => fd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    let mut removed = 0u32;
    for_each_entry(dir_fd, |borrowed, cname| {
        let Ok(name) = cname.to_str() else {
            return Ok(());
        };
        let Some(tag) = name.rsplit_once(".part-").and_then(|(_, tag)| tag.parse::<u64>().ok())
        else {
            return Ok(());
        };
        if !should_remove(name, tag) {
            return Ok(());
        }
        let st = match sys_io::statat(borrowed, cname, sys_io::AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) => return Ok(()),
            Err(errno) => return Err(errno.into()),
        };
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return Ok(());
        }
        match sys_io::unlinkat(borrowed, cname, sys_io::AtFlags::empty()) {
            Ok(()) => removed = removed.saturating_add(1),
            Err(Errno::NOENT) => {}
            Err(errno) => return Err(errno.into()),
        }
        Ok(())
    })?;
    Ok(removed)
}

#[cfg(not(unix))]
pub(crate) fn entries_confined(
    _root_dir: &RootDir,
    _root: &Path,
    _rel: &FileName,
    _name: &crate::DirName,
) -> io::Result<crate::Listing> {
    Err(confinement_unavailable())
}

#[cfg(not(unix))]
pub(crate) fn sweep_parts_confined(
    _root_dir: &RootDir,
    _root: &Path,
    _rel: Option<&FileName>,
    _should_remove: impl FnMut(&str, u64) -> bool,
) -> io::Result<u32> {
    Err(confinement_unavailable())
}

#[cfg(all(test, windows))]
#[test]
fn confined_operations_refuse_unprotected_path_lookup() {
    use crate::{ok, some};

    let root = crate::temp::TempDir::for_test("blaze-beneath-refusal-");
    let pinned = RootDir::open(root.path());
    let rel = some(FileName::new("sub"));
    let name = crate::DirName::Named(rel.clone());
    ok(std::fs::create_dir(root.join("sub")));
    let scratch = root.join("sub/key.part-7");
    ok(std::fs::write(&scratch, b"keep"));
    let file = some(FileName::new("sub/key.part-7"));
    let read = open_beneath_readonly(&pinned, root.path(), &file);
    let list = entries_confined(&pinned, root.path(), &rel, &name);
    let sweep = sweep_parts_confined(&pinned, root.path(), Some(&rel), |_, _| true);
    assert!(matches!(read, Err(e) if e.kind() == io::ErrorKind::Unsupported));
    assert!(matches!(list, Err(e) if e.kind() == io::ErrorKind::Unsupported));
    assert!(matches!(sweep, Err(e) if e.kind() == io::ErrorKind::Unsupported));
    assert!(ok(scratch.try_exists()));
}

#[cfg(all(test, unix))]
mod tests {
    use std::io;

    use super::{BeneathRoute, Openat2Fact, WalkWhy, beneath_route, choose_route, refused};
    use crate::FileName;
    use crate::{ok, some};

    /// The route is decided from the stated fact of `openat2`, never from a failed open:
    /// `openat2` where it is present and allowed, the walk where it is absent (`ENOSYS`) or
    /// denied (`EPERM`/`EACCES`), each said with its own reason; and the process's route is
    /// decided once. Fails with `choose_route` folding denied into absent (the old
    /// `ENOSYS | EPERM` match) or taking `openat2` for either.
    #[test]
    fn the_beneath_route_is_decided_from_the_openat2_fact() {
        #[cfg(target_os = "linux")]
        {
            assert_eq!(choose_route(Openat2Fact::Present), BeneathRoute::Openat2);
            let absent = choose_route(Openat2Fact::Absent);
            let denied = choose_route(Openat2Fact::Denied);
            assert_eq!(absent, BeneathRoute::Walk { why: WalkWhy::KernelLacksOpenat2 });
            assert_eq!(denied, BeneathRoute::Walk { why: WalkWhy::Openat2Denied });
            assert_ne!(absent.name(), denied.name());
            assert!(absent.name().contains("ENOSYS"), "{absent}");
            assert!(denied.name().contains("EPERM"), "{denied}");
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!(
            choose_route(Openat2Fact::NotThisOs),
            BeneathRoute::Walk { why: WalkWhy::NotLinux }
        );
        let first = ok(beneath_route());
        assert_eq!(ok(beneath_route()), first);
    }

    /// The chosen route's refusal is the error, naming the file and the route and keeping the
    /// kernel's kind (a `NotFound` stays one: the readers make it `LentRead::NotFound`).
    #[test]
    fn a_refused_open_names_the_file_and_the_route() {
        let rel = some(FileName::new("dir/missing"));
        let route = ok(beneath_route());
        let error = refused(route, &rel, io::Error::from(io::ErrorKind::NotFound));
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let said = error.to_string();
        assert!(said.contains("dir/missing"), "{said}");
        assert!(said.contains(route.name()), "{said}");
    }

    #[test]
    fn root_sweeps_keep_the_pinned_directory_and_start_at_the_first_entry() {
        let parent = crate::temp::TempDir::for_test("blaze-beneath-sweep-");
        let root = parent.join("root");
        let moved = parent.join("moved");
        ok(std::fs::create_dir(&root));
        let pinned = super::RootDir::open(&root);
        ok(std::fs::rename(&root, &moved));
        ok(std::fs::create_dir(&root));
        let scratch = "key.part-7";
        ok(std::fs::write(root.join(scratch), b"replacement"));
        for _ in 0..2 {
            ok(std::fs::write(moved.join(scratch), b"original"));
            let removed = ok(super::sweep_parts_confined(&pinned, &root, None, |_, tag| tag == 7));
            assert_eq!(removed, 1);
            assert!(!ok(moved.join(scratch).try_exists()));
            assert!(ok(root.join(scratch).try_exists()));
        }
    }

    /// `entries_confined` (using `getattrlistbulk` on macOS, `getdents64` + `fstatat` on Linux)
    /// matches `lstat` field-for-field across regular files, subdirectories, and symlinks,
    /// skips `.` and `..`, and returns entries sorted by name.
    #[test]
    fn entries_confined_matches_lstat_for_files_dirs_and_symlinks() {
        use crate::{DirName, Stamp};
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let root = crate::temp::TempDir::for_test("blaze-beneath-entries-");
        let sub = root.join("sub");
        ok(std::fs::create_dir_all(&sub));
        ok(std::fs::write(sub.join("alpha.txt"), b"hello world"));
        ok(std::fs::write(sub.join("empty"), b""));
        ok(std::fs::write(sub.join("exec.sh"), b"#!/bin/sh\n"));
        ok(std::fs::set_permissions(sub.join("exec.sh"), std::fs::Permissions::from_mode(0o755)));
        ok(std::fs::create_dir(sub.join("nested")));
        ok(std::fs::write(sub.join("nested/inner"), b"x"));
        ok(std::os::unix::fs::symlink("alpha.txt", sub.join("link")));
        ok(std::os::unix::fs::symlink("does-not-exist", sub.join("dangling")));

        let root_dir = super::RootDir::open(root.path());
        let rel = some(FileName::new("sub"));
        let dir_name = DirName::Named(rel.clone());
        let listing = ok(super::entries_confined(&root_dir, root.path(), &rel, &dir_name));

        let ns = crate::fs::stamp_ns;
        let mut expected: Vec<(FileName, Stamp)> = ok(std::fs::read_dir(&sub))
            .map(|e| {
                let e = ok(e);
                let meta = ok(std::fs::symlink_metadata(e.path()));
                let file = some(FileName::new(&format!("sub/{}", some(e.file_name().to_str()))));
                let stamp = Stamp {
                    ino: meta.ino(),
                    size: meta.size(),
                    mtime_ns: ns(meta.mtime(), meta.mtime_nsec()),
                    ctime_ns: ns(meta.ctime(), meta.ctime_nsec()),
                    dev: meta.dev(),
                    mode: meta.mode(),
                };
                (file, stamp)
            })
            .collect();
        expected.sort_unstable_by(|a, b| a.0.cmp(&b.0));

        assert_eq!(listing.len(), expected.len());
        for (i, (want_file, want_stamp)) in expected.iter().enumerate() {
            assert_eq!(listing.file(i), *want_file);
            assert_eq!(listing.stamp(i), *want_stamp, "stamp mismatch for {want_file}");
        }
        assert!(listing.find(".").is_none());
        assert!(listing.find("..").is_none());
        assert!(listing.stamp(some(listing.find("alpha.txt"))).is_file());
        assert!(listing.stamp(some(listing.find("nested"))).is_dir());
        assert!(listing.stamp(some(listing.find("link"))).is_link());
        assert!(listing.stamp(some(listing.find("dangling"))).is_link());
    }
}
