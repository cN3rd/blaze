//! Linux calls needed specifically while entering a confinement policy.

use core::ffi::CStr;
use std::os::fd::BorrowedFd;
pub use std::os::fd::OwnedFd;

pub use rustix::io::Errno;
pub use libc::sock_filter as SockFilter;
pub type Fd = i32;
pub const CWD: Fd = libc::AT_FDCWD;

#[derive(Clone, Copy)]
pub struct Path<'a>(&'a CStr);

impl<'a> Path<'a> {
    pub const fn new(path: &'a CStr) -> Self {
        Self(path)
    }

    pub fn from_bytes_with_nul(bytes: &'a [u8]) -> Option<Self> {
        CStr::from_bytes_with_nul(bytes).ok().map(Self)
    }

    pub fn bytes(self) -> &'a [u8] {
        self.0.to_bytes()
    }

    pub fn as_cstr(self) -> &'a CStr {
        self.0
    }
}

fn with_fd<T>(raw: Fd, call: impl FnOnce(BorrowedFd<'_>) -> T) -> T {
    let fd = if raw == CWD {
        rustix::fs::CWD
    } else {
        // SAFETY: all callers borrow a descriptor held open for the duration of this call.
        unsafe { BorrowedFd::borrow_raw(raw) }
    };
    call(fd)
}

#[derive(Clone, Copy)]
pub struct OpenFlags(i32);

impl OpenFlags {
    pub const READ: Self = Self(libc::O_RDONLY);
    pub const WRITE: Self = Self(libc::O_WRONLY);
    pub const CREATE: Self = Self(libc::O_CREAT);
    pub const DIRECTORY: Self = Self(libc::O_DIRECTORY);
    pub const PATH: Self = Self(libc::O_PATH);
    pub const CLOSE_ON_EXEC: Self = Self(libc::O_CLOEXEC);

    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

pub fn openat(dir: Fd, path: Path<'_>, flags: OpenFlags, mode: u32) -> Result<OwnedFd, Errno> {
    with_fd(dir, |fd| {
        rustix::fs::openat(
            fd,
            path.as_cstr(),
            rustix::fs::OFlags::from_bits_retain(flags.0.cast_unsigned()),
            rustix::fs::Mode::from_bits_truncate(mode),
        )
    })
}

pub fn mkdirat(dir: Fd, path: Path<'_>, mode: u32) -> Result<(), Errno> {
    with_fd(dir, |fd| {
        rustix::fs::mkdirat(fd, path.as_cstr(), rustix::fs::Mode::from_bits_truncate(mode))
    })
}

pub fn write(fd: Fd, data: &[u8]) -> Result<usize, Errno> {
    with_fd(fd, |fd| rustix::io::write(fd, data))
}

pub fn readlinkat<'a>(dir: Fd, path: Path<'_>, into: &'a mut [u8]) -> Result<&'a [u8], Errno> {
    let count = with_fd(dir, |fd| rustix::fs::readlinkat_raw(fd, path.as_cstr(), &mut *into))?;
    into.get(..count).ok_or(Errno::OVERFLOW)
}

pub fn symlinkat(target: Path<'_>, dir: Fd, path: Path<'_>) -> Result<(), Errno> {
    with_fd(dir, |fd| rustix::fs::symlinkat(target.as_cstr(), fd, path.as_cstr()))
}

pub fn remove_dir_at(dir: Fd, path: Path<'_>) -> Result<(), Errno> {
    with_fd(dir, |fd| rustix::fs::unlinkat(fd, path.as_cstr(), rustix::fs::AtFlags::REMOVEDIR))
}

#[derive(Clone, Copy)]
pub struct AtFlags;
impl AtFlags {
    pub const NO_FOLLOW: Self = Self;
}

#[derive(Clone, Copy)]
pub struct StatxMask;
impl StatxMask {
    pub const TYPE: Self = Self;
}

pub struct FileKind {
    pub mode: u16,
}

pub fn statx(dir: Fd, path: Path<'_>, _flags: AtFlags, _mask: StatxMask) -> Result<FileKind, Errno> {
    with_fd(dir, |fd| {
        rustix::fs::statx(
            fd,
            path.as_cstr(),
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            rustix::fs::StatxFlags::TYPE,
        )
        .map(|st| FileKind { mode: st.stx_mode })
    })
}

#[derive(Clone, Copy)]
pub enum EntryKind {
    Unknown,
    Dir,
    Regular,
    Link,
    Other,
}

#[derive(Clone, Copy)]
pub struct AccessFs(u64);

impl AccessFs {
    pub const EXECUTE: Self = Self(1 << 0);
    pub const WRITE_FILE: Self = Self(1 << 1);
    pub const READ_FILE: Self = Self(1 << 2);
    pub const READ_DIR: Self = Self(1 << 3);
    pub const MAKE_CHAR: Self = Self(1 << 6);
    pub const MAKE_BLOCK: Self = Self(1 << 11);
    pub const REFER: Self = Self(1 << 13);
    pub const TRUNCATE: Self = Self(1 << 14);
    pub const IOCTL_DEV: Self = Self(1 << 15);
    pub const ALL_ABI1: Self = Self((1 << 13) - 1);

    pub const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy)]
pub struct AccessNet(u64);
impl AccessNet {
    pub const BIND_TCP: Self = Self(1 << 0);
    pub const CONNECT_TCP: Self = Self(1 << 1);

    pub const fn bits(self) -> u64 {
        self.0
    }

    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C)]
pub struct RulesetAttr {
    pub handled_access_fs: u64,
    pub handled_access_net: u64,
    pub scoped: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(C, packed)]
pub struct PathBeneath {
    pub allowed_access: u64,
    pub parent_fd: i32,
}

pub fn landlock_abi() -> Result<u32, Errno> {
    // SAFETY: a null ruleset probe carries no memory.
    let result = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) };
    let value = raw::check(result.cast_unsigned() as usize)?;
    u32::try_from(value).map_err(|_| Errno::OVERFLOW)
}

pub fn landlock_create_ruleset(attr: &RulesetAttr) -> Result<OwnedFd, Errno> {
    // SAFETY: the kernel reads the complete repr(C) ruleset while this call runs.
    let result = unsafe {
        libc::syscall(libc::SYS_landlock_create_ruleset, attr, core::mem::size_of::<RulesetAttr>(), 0)
    };
    fs::owned(result.cast_unsigned() as usize)
}

pub fn landlock_add_rule_path(ruleset: Fd, rule: &PathBeneath) -> Result<(), Errno> {
    // SAFETY: the packed rule is live and copied by the kernel during the call.
    let result = unsafe { libc::syscall(libc::SYS_landlock_add_rule, ruleset, 1, rule, 0) };
    raw::check(result.cast_unsigned() as usize).map(|_| ())
}

pub fn landlock_restrict_self(ruleset: Fd) -> Result<(), Errno> {
    // SAFETY: this syscall reads only integers and changes this thread's irreversible policy.
    let result = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset, 0) };
    raw::check(result.cast_unsigned() as usize).map(|_| ())
}

pub fn retry_intr<T>(mut call: impl FnMut() -> Result<T, Errno>) -> Result<T, Errno> {
    for _ in 0..1024 {
        match call() {
            Err(Errno::INTR) => {}
            other => return other,
        }
    }
    Err(Errno::INTR)
}

pub mod fs {
    use super::{Errno, OwnedFd};
    use std::os::fd::FromRawFd as _;

    pub const fn arg(fd: i32) -> usize {
        (fd as isize) as usize
    }

    pub fn owned(result: usize) -> Result<OwnedFd, Errno> {
        let raw = i32::try_from(super::raw::check(result)?).map_err(|_| Errno::OVERFLOW)?;
        // SAFETY: a successful fd-producing syscall returned sole ownership of this descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(raw) })
    }
}

pub mod nr {
    pub const IOCTL: usize = libc::SYS_ioctl as usize;
    pub const MOUNT_SETATTR: usize = libc::SYS_mount_setattr as usize;
    pub const CAPSET: usize = libc::SYS_capset as usize;
}

pub mod raw {
    use super::Errno;

    pub fn check(result: usize) -> Result<usize, Errno> {
        if result == usize::MAX {
            // SAFETY: libc writes errno in this calling thread when syscall returns -1.
            Err(Errno::from_raw_os_error(unsafe { *libc::__errno_location() }))
        } else {
            Ok(result)
        }
    }

    pub unsafe fn syscall2(number: usize, a: usize, b: usize) -> usize {
        // SAFETY: the caller verifies the exact syscall's arguments and pointer lifetimes.
        unsafe { libc::syscall(number as libc::c_long, a, b).cast_unsigned() as usize }
    }

    pub unsafe fn syscall3(number: usize, a: usize, b: usize, c: usize) -> usize {
        // SAFETY: the caller verifies the exact syscall's arguments and pointer lifetimes.
        unsafe { libc::syscall(number as libc::c_long, a, b, c).cast_unsigned() as usize }
    }

    pub unsafe fn syscall5(number: usize, a: usize, b: usize, c: usize, d: usize, e: usize) -> usize {
        // SAFETY: the caller verifies the exact syscall's arguments and pointer lifetimes.
        unsafe { libc::syscall(number as libc::c_long, a, b, c, d, e).cast_unsigned() as usize }
    }
}

pub fn prctl(request: Prctl) -> Result<(), Errno> {
    match request {
        Prctl::NoNewPrivs => rustix::thread::set_no_new_privs(true),
    }
}

pub enum Prctl {
    NoNewPrivs,
}

pub struct SeccompFlags;
impl SeccompFlags {
    pub const NONE: Self = Self;
}

pub fn seccomp_filter(filter: &[SockFilter], _flags: SeccompFlags) -> Result<(), Errno> {
    let len = u16::try_from(filter.len()).map_err(|_| Errno::INVAL)?;
    if len == 0 || len > 4096 {
        return Err(Errno::INVAL);
    }
    #[repr(C)]
    struct Program {
        len: u16,
        pad: [u8; 6],
        filter: *const SockFilter,
    }
    const _: () = assert!(core::mem::size_of::<Program>() == 16);
    const _: () = assert!(core::mem::offset_of!(Program, filter) == 8);
    let program = Program { len, pad: [0; 6], filter: filter.as_ptr() };
    // SAFETY: BPF program points to a live, fully initialized filter copied by the kernel.
    let result = unsafe { libc::syscall(libc::SYS_seccomp, 1, 0, &program) };
    raw::check(result.cast_unsigned() as usize).map(|_| ())
}

#[derive(Clone, Copy)]
pub enum Family {
    V4,
}
#[derive(Clone, Copy)]
pub enum SockKind {
    Datagram,
}
pub struct SockFlags;
impl SockFlags {
    pub const CLOSE_ON_EXEC: Self = Self;
}

pub fn socket(_family: Family, _kind: SockKind, _flags: SockFlags) -> Result<OwnedFd, Errno> {
    rustix::net::socket_with(
        rustix::net::AddressFamily::INET,
        rustix::net::SocketType::DGRAM,
        rustix::net::SocketFlags::CLOEXEC,
        None,
    )
}

pub mod host {
    pub fn geteuid() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    pub fn getegid() -> u32 {
        rustix::process::getegid().as_raw()
    }
}

pub mod task {
    use super::{Errno, Path};

    #[derive(Clone, Copy)]
    pub struct MountFlags(u64);
    impl MountFlags {
        pub const RECURSIVE: Self = Self(libc::MS_REC);
        pub const PRIVATE: Self = Self(libc::MS_PRIVATE);
        pub const NO_SUID: Self = Self(libc::MS_NOSUID);
        pub const NO_DEV: Self = Self(libc::MS_NODEV);
        pub const BIND: Self = Self(libc::MS_BIND);

        pub const fn with(self, other: Self) -> Self {
            Self(self.0 | other.0)
        }
    }

    pub struct Namespaces(i32);
    impl Namespaces {
        pub const USER: Self = Self(libc::CLONE_NEWUSER);
        pub const NET: Self = Self(libc::CLONE_NEWNET);
        pub const IPC: Self = Self(libc::CLONE_NEWIPC);
        pub const NS: Self = Self(libc::CLONE_NEWNS);

        pub const fn with(self, other: Self) -> Self {
            Self(self.0 | other.0)
        }
    }

    pub fn unshare(flags: Namespaces) -> Result<(), Errno> {
        let flags = rustix::thread::UnshareFlags::from_bits_retain(flags.0 as u32);
        // SAFETY: this is called only in the isolated single-threaded test child before any
        // borrowed process state is accessed across a namespace boundary.
        unsafe { rustix::thread::unshare_unsafe(flags) }
    }

    pub fn mount(
        source: Option<Path<'_>>,
        target: Path<'_>,
        fstype: Option<Path<'_>>,
        flags: MountFlags,
        data: Option<&core::ffi::CStr>,
    ) -> Result<(), Errno> {
        // The kernel copies a full page of mount options; initialize the entire page first.
        const PAGE: usize = if cfg!(target_arch = "aarch64") { 65_536 } else { 4_096 };
        let mut options = [0u8; PAGE];
        let data = match data {
            None => core::ptr::null(),
            Some(data) => {
                let bytes = data.to_bytes();
                if bytes.len() >= 4_096 {
                    return Err(Errno::TOOBIG);
                }
                options.get_mut(..bytes.len()).ok_or(Errno::TOOBIG)?.copy_from_slice(bytes);
                options.as_ptr().cast()
            }
        };
        // SAFETY: all names are live CStrs; options is a fully initialized page read
        // synchronously and never retained by the kernel.
        let result = unsafe {
            libc::mount(
                source.map_or(core::ptr::null(), |path| path.as_cstr().as_ptr()),
                target.as_cstr().as_ptr(),
                fstype.map_or(core::ptr::null(), |path| path.as_cstr().as_ptr()),
                flags.0 as libc::c_ulong,
                data,
            )
        };
        if result == -1 {
            // SAFETY: libc::mount set errno on the current thread.
            Err(Errno::from_raw_os_error(unsafe { *libc::__errno_location() }))
        } else {
            Ok(())
        }
    }

    pub struct UnmountFlags;
    impl UnmountFlags {
        pub const DETACH: Self = Self;
    }

    pub fn umount2(path: Path<'_>, _flags: UnmountFlags) -> Result<(), Errno> {
        rustix::mount::unmount(path.as_cstr(), rustix::mount::UnmountFlags::DETACH)
    }

    pub fn chdir(path: Path<'_>) -> Result<(), Errno> {
        rustix::process::chdir(path.as_cstr())
    }

    pub fn pivot_root(new: Path<'_>, old: Path<'_>) -> Result<(), Errno> {
        rustix::process::pivot_root(new.as_cstr(), old.as_cstr())
    }
}
