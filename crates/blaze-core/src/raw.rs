//! The raw calls blaze-core makes outside its drivers' own modules, each behind a safe function
//! that safe code cannot misuse: one system call (or one view of bytes) per function, its
//! arguments borrowed for exactly as long as the call reads or writes them, its result checked.
//! The drivers (`uring`, `kqueue`, `iocp`, `threads`, `net`, `watch`, `fanotify`, `fsevents`,
//! `process::spawn`) and `fs::mapped` keep their own unsafe; everything else in the crate is
//! safe Rust (`#![deny(unsafe_code)]` at the root).
//!
//! [`Aligned::bytes`] is a safe zero-copy view over aligned byte blocks. Each raw
//! syscall helper has no safe std equivalent that makes one system call (`File::set_times` opens
//! the file first, `std::process::Child` reaps without the `rusage`, std has no `poll`, `waitid`
//! or `clonefile`).

/// Sixteen bytes on a sixteen-byte boundary: an image's records need their buffer that aligned
/// (`blaze_format::ALIGN`), as a mapped file's page is.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Block([u8; 16]);

#[cfg(unix)]
pub(crate) use rustix::event::PollFlags as PollEvents;

/// A poll entry can contain a negative (disabled) descriptor; rustix's borrowed-fd poll
/// entries cannot represent those, so keep the kernel's value-only poll ABI here.
#[cfg(unix)]
#[derive(Clone, Copy)]
#[repr(C)]
pub(crate) struct PollFd {
    fd: libc::c_int,
    events: libc::c_short,
    revents: libc::c_short,
}

#[cfg(unix)]
impl PollFd {
    pub(crate) const fn new(fd: libc::c_int, events: PollEvents) -> Self {
        Self { fd, events: events.bits() as libc::c_short, revents: 0 }
    }

    pub(crate) fn found(&self) -> PollEvents {
        PollEvents::from_bits_retain(self.revents as _)
    }
}

const _: () = assert!(size_of::<Block>() == 16 && align_of::<Block>() == 16);

/// Bytes copied into blocks of sixteen-byte alignment: a [`crate::Mapping`] made from bytes.
/// Its fields are private, so `len` is at most the blocks' bytes whatever safe code does.
pub(crate) struct Aligned {
    blocks: Box<[Block]>,
    len: usize,
}

impl Aligned {
    /// `bytes` copied, starting on a sixteen-byte boundary.
    pub(crate) fn copy(bytes: &[u8]) -> Aligned {
        // alloc: the copy, once per mapping made from bytes
        let mut blocks =
            vec![Block([0; 16]); crate::chunks_for(bytes.len(), 16)].into_boxed_slice();
        // SAFETY: Block is exactly sixteen bytes of u8 without padding; the owned array is writable.
        let raw = unsafe {
            core::slice::from_raw_parts_mut(
                blocks.as_mut_ptr().cast::<u8>(),
                blocks.len() * size_of::<Block>(),
            )
        };
        for (dst, src) in raw.iter_mut().zip(bytes) {
            *dst = *src;
        }
        Aligned { blocks, len: bytes.len() }
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: Block contains only initialized bytes and has no padding.
        let bytes = unsafe {
            core::slice::from_raw_parts(
                self.blocks.as_ptr().cast::<u8>(),
                self.blocks.len() * size_of::<Block>(),
            )
        };
        bytes.get(..self.len).unwrap_or(bytes)
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) use unix::wait4;
#[cfg(target_os = "macos")]
pub(crate) use unix::{
    FrameworkImage, attrs_bulk, chmod_no_follow, fclonefileat, footprint, no_cache, touch,
    wait_exited,
};
#[cfg(unix)]
#[cfg(all(test, unix))] pub(crate) use unix::INTERRUPTS_MOST;
#[cfg(target_os = "macos")]
pub(crate) use unix::has_exited;
#[cfg(all(test, unix))] pub(crate) use unix::nofile;
#[cfg(all(test, unix))] pub(crate) use unix::open_dir;
#[cfg(all(test, unix))] pub(crate) use unix::poll;
#[cfg(all(test, unix))] pub(crate) use unix::preadv;
#[cfg(all(test, unix))] pub(crate) use unix::read;
#[cfg(all(test, unix))] pub(crate) use unix::stat_at;
#[cfg(all(test, unix))] pub(crate) use unix::timespec;
#[cfg(all(test, unix))] pub(crate) use unix::utimens;
#[cfg(all(test, unix))] pub(crate) use unix::write;
pub(crate) use unix::{
    euid, kill, pipe, retry_intr, retry_io, set_nonblocking,
};
#[cfg(target_os = "linux")]
#[cfg(all(test, target_os = "linux"))] pub(crate) use unix::eventfd;
#[cfg(all(test, target_os = "linux"))] pub(crate) use unix::ficlone;
#[cfg(target_os = "linux")]
pub(crate) use unix::uname;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))] pub(crate) use unix::idle_io;
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))] pub(crate) use unix::statfs;
pub(crate) use unix::{own_footprint};

#[cfg(unix)]
pub(crate) mod unix {
    use super::PollFd;
    use core::ffi::c_int;
    use libc::{pid_t, uid_t};
    use rustix::{fs, io as sys_io};
    use std::{
        ffi::CStr,
        io,
        os::fd::{AsRawFd as _, BorrowedFd, OwnedFd},
    };

    /// Preserve the filesystem driver's bound on consecutive interruptions.
    pub(crate) const INTERRUPTS_MOST: u32 = 64;

    fn retry<T, E>(
        mut call: impl FnMut() -> Result<T, E>,
        interrupted: impl Fn(&E) -> bool,
    ) -> Result<T, E> {
        for _ in 0..INTERRUPTS_MOST {
            match call() {
                Err(error) if interrupted(&error) => {}
                done => return done,
            }
        }
        call()
    }

    /// For restartable calls only. Never replay close, a partial transfer or a timed wait.
    pub(crate) fn retry_intr<T>(
        call: impl FnMut() -> Result<T, rustix::io::Errno>,
    ) -> Result<T, rustix::io::Errno> {
        retry(call, |error| *error == rustix::io::Errno::INTR)
    }

    /// As in `retry_intr`, for calls returning std I/O errors.
    pub(crate) fn retry_io<T>(call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
        retry(call, |error| error.kind() == io::ErrorKind::Interrupted)
    }

    /// One dlopen reference. Keep it with the resolved symbols, including during setup.
    #[cfg(target_os = "macos")]
    pub(crate) struct FrameworkImage(*mut core::ffi::c_void);

    #[cfg(target_os = "macos")]
    impl FrameworkImage {
        pub(crate) fn open(path: &'static CStr) -> Option<Self> {
            // SAFETY: the path is NUL-terminated and the loader flags are valid.
            let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if handle.is_null() { None } else { Some(Self(handle)) }
        }

        pub(crate) fn handle(&self) -> *mut core::ffi::c_void {
            self.0
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for FrameworkImage {
        fn drop(&mut self) {
            // SAFETY: this object owns exactly one successful dlopen reference.
            unsafe { libc::dlclose(self.0) };
        }
    }

    /// `n` of a call that returns -1 and sets `errno` on failure.
    #[cfg(target_os = "macos")]
    fn checked(n: c_int) -> io::Result<c_int> {
        match n {
            -1 => Err(io::Error::last_os_error()),
            n => Ok(n),
        }
    }

    /// The user the process runs as, for what it trusts as its own.
    pub(crate) fn euid() -> uid_t {
        rustix::process::geteuid().as_raw()
    }

    /// `SIGKILL` to `pid`. Memory-safe for any pid; the caller names a child it has not reaped,
    /// so that the pid is no one else's.
    pub(crate) fn kill(pid: pid_t) {
        // SAFETY: kill reads only the pid and signal; failure is intentionally ignored.
        let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    /// Linux waits for a child on its wait ring (`blaze_core::wait::reap`).
    #[cfg(not(target_os = "linux"))]
    /// One `wait4` of `pid`, blocking until it exits: its status and what it used. `EINTR` is
    /// the caller's to retry.
    pub(crate) fn wait4(pid: pid_t) -> io::Result<(c_int, libc::rusage)> {
        let mut status = 0;
        // SAFETY: all-zero bytes are valid for the C rusage record.
        let mut rusage = unsafe { core::mem::zeroed() };
        // SAFETY: `status` and `rusage` are live locals the call writes and does not keep; a
        // pid that is not a child fails with `ECHILD`, touching neither.
        let reaped = unsafe { libc::wait4(pid, &mut status, 0, &mut rusage) };
        match reaped == pid {
            true => Ok((status, rusage)),
            false => Err(io::Error::last_os_error()),
        }
    }

    /// Linux waits for a child on its wait ring (`blaze_core::wait::exited`).
    #[cfg(target_os = "macos")]
    /// One `waitid(WEXITED | WNOWAIT)` of `pid`: returns once it has exited, leaving it
    /// unreaped. `EINTR` is the caller's to retry.
    pub(crate) fn wait_exited(pid: pid_t) -> io::Result<()> {
        wait_id(pid, libc::WEXITED | libc::WNOWAIT).map(drop)
    }

    /// One `waitid(WEXITED | WNOHANG | WNOWAIT)` of `pid`: whether it has exited, leaving it
    /// unreaped either way. `ECHILD` (no child `pid`: reaped already) is the caller's to read.
    #[cfg(target_os = "macos")]
    pub(crate) fn has_exited(pid: pid_t) -> io::Result<bool> {
        retry_io(|| wait_id(pid, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT))
            .map(|child| child != 0)
    }

    fn wait_id(pid: pid_t, options: c_int) -> io::Result<pid_t> {
        // SAFETY: a zeroed siginfo_t is valid, and waitid writes into this live local only.
        let mut info: libc::siginfo_t = unsafe { core::mem::zeroed() };
        // SAFETY: pid, flags and the pointer have the waitid ABI.
        if unsafe { libc::waitid(libc::P_PID, pid as _, &mut info, options) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: libc provides an accessor for the pid in a SIGCHLD siginfo_t.
        Ok(unsafe { info.si_pid() })
    }

    /// `O_NONBLOCK` added to `fd`'s status flags.
    pub(crate) fn set_nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
        let flags = retry_intr(|| fs::fcntl_getfl(fd)).map_err(io::Error::from)?;
        retry_intr(|| fs::fcntl_setfl(fd, flags | fs::OFlags::NONBLOCK)).map_err(io::Error::from)
    }

    /// Waits for one of `fds` to be ready, up to `ms` milliseconds from now (negative: no
    /// limit; 0: a look that does not wait): how many are ready, 0 when the time ran out.
    /// Memory-safe for any descriptor numbers (a closed one reports `POLLNVAL`). A wait goes
    /// through `crate::wait::readable` on a deadline made here, so an interrupted wait goes on
    /// for what is left of `ms`, never anew; a caller that waits again in a loop holds its own
    /// `Deadline` and calls `wait::readable` itself.
    pub(crate) fn poll(fds: &mut [PollFd], ms: c_int) -> io::Result<usize> {
        use crate::wait::{self, Clock as _, Deadline, Monotonic, Waited};
        if ms == 0 {
            return ready_now(fds);
        }
        let clock = Monotonic::new();
        let deadline = u64::try_from(ms)
            .ok()
            .map(|ms| Deadline::after(clock.now(), core::time::Duration::from_millis(ms)));
        match wait::readable("the descriptors of a blaze-core poll", fds, deadline, &clock) {
            Ok(Waited::Ready(ready)) => Ok(ready),
            Ok(Waited::Deadline) => Ok(0),
            Err(error) => Err(io::Error::other(error)),
        }
    }

    /// Which of `fds` are ready now: one `poll` with a timeout of 0, which never blocks.
    fn ready_now(fds: &mut [PollFd]) -> io::Result<usize> {
        libc::nfds_t::try_from(fds.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        poll_once(fds, 0)
    }

    pub(crate) fn poll_once(fds: &mut [PollFd], ms: c_int) -> io::Result<usize> {
        let count = libc::nfds_t::try_from(fds.len())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: PollFd has the exact C pollfd layout; the slice remains live for the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr().cast(), count, ms) };
        if ready < 0 { Err(io::Error::last_os_error()) } else { Ok(ready as usize) }
    }

    #[cfg(test)]
    pub(crate) fn session_id(pid: pid_t) -> io::Result<pid_t> {
        // SAFETY: getsid reads only the supplied process ID.
        let sid = unsafe { libc::getsid(pid) };
        if sid == -1 { Err(io::Error::last_os_error()) } else { Ok(sid) }
    }

    #[cfg(test)]
    pub(crate) fn fd_exists(fd: c_int) -> bool {
        // SAFETY: F_GETFD reads this integer descriptor without changing its flags.
        (unsafe { libc::fcntl(fd, libc::F_GETFD) }) != -1
    }

    /// One `read` of `fd` into `into`: how many bytes, 0 at its end.
    pub(crate) fn read(fd: BorrowedFd<'_>, into: &mut [u8]) -> io::Result<usize> {
        retry_intr(|| sys_io::read(fd, &mut *into)).map_err(io::Error::from)
    }

    /// One `preadv` of `fd` at `at` into `into`, in order: how many bytes, fewer at the file's
    /// end. A run of adjacent ranges of one file is one call.
    pub(crate) fn preadv(
        fd: BorrowedFd<'_>,
        into: &mut [io::IoSliceMut<'_>],
        at: u64,
    ) -> io::Result<usize> {
        core::ffi::c_int::try_from(into.len()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a preadv of more buffers than an int counts",
            )
        })?;
        libc::off_t::try_from(at).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "a preadv at an offset past off_t")
        })?;
        retry_intr(|| sys_io::preadv(fd, &mut *into, at)).map_err(io::Error::from)
    }

    /// The process's soft limit of open descriptors (`RLIMIT_NOFILE`), `u64::MAX` where it
    /// has none.
    pub(crate) fn nofile() -> io::Result<u64> {
        // SAFETY: getrlimit writes to a live rlimit and retains no pointer.
        let mut limit: libc::rlimit = unsafe { core::mem::zeroed() };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(match limit.rlim_cur == libc::RLIM_INFINITY {
            true => u64::MAX,
            false => limit.rlim_cur,
        })
    }

    /// One `write` of `bytes` to `fd`: how many it took.
    pub(crate) fn write(fd: BorrowedFd<'_>, bytes: &[u8]) -> io::Result<usize> {
        // Stop pipes and eventfds can have a single writer and no later wake.
        // Retry until a byte was accepted or the error is definitive.
        loop {
            match sys_io::write(fd, bytes) {
                Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(io::Error::from(error)),
                Ok(written) => return Ok(written),
            }
        }
    }

    /// The `timespec` of `seconds` and `nanos` (below 10^9).
    pub(crate) fn timespec(seconds: libc::time_t, nanos: u32) -> rustix::time::Timespec {
        // Keep out-of-range values invalid and away from UTIME_NOW and UTIME_OMIT.
        rustix::time::Timespec { tv_sec: seconds, tv_nsec: i64::from(nanos.min(1_000_000_000)) }
    }

    /// The access and modification times of `path` (relative to the working directory, a link
    /// followed) set to `times`, in that order: one `utimensat`.
    pub(crate) fn utimens(path: &CStr, times: &[rustix::time::Timespec; 2]) -> io::Result<()> {
        fs::utimensat(
            fs::CWD,
            path,
            &fs::Timestamps { last_access: times[0], last_modification: times[1] },
            fs::AtFlags::empty(),
        )
        .map_err(io::Error::from)
    }

    /// The directory at `path` opened read-only, close-on-exec, as a descriptor of its own.
    pub(crate) fn open_dir(path: &CStr) -> io::Result<OwnedFd> {
        let flags = fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::CLOEXEC;
        retry_intr(|| fs::open(path, flags, fs::Mode::empty()))
            .map(Into::into)
            .map_err(io::Error::from)
    }

    /// The `stat` of `name` relative to the directory `dir`, not followed through a symlink.
    #[inline]
    pub(crate) fn stat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<fs::Stat> {
        retry_intr(|| fs::statat(dir, name, fs::AtFlags::SYMLINK_NOFOLLOW)).map_err(io::Error::from)
    }

    /// `target`, a new empty file, made to share `source`'s blocks: `FICLONE`.
    #[cfg(target_os = "linux")]
    pub(crate) fn ficlone(target: BorrowedFd<'_>, source: BorrowedFd<'_>) -> io::Result<()> {
        // SAFETY: FICLONE reads only the source descriptor number and duplicates its blocks.
        let status =
            unsafe { libc::ioctl(target.as_raw_fd(), libc::FICLONE as _, source.as_raw_fd()) };
        if status == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// The `statfs` of the file system that holds `path`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn statfs(path: &CStr) -> io::Result<libc::statfs> {
        // SAFETY: the path is NUL-terminated and the call writes only into this live record.
        let mut stat = unsafe { core::mem::zeroed() };
        checked_statfs(path, &mut stat)?;
        Ok(stat)
    }

    fn checked_statfs(path: &CStr, stat: &mut libc::statfs) -> io::Result<()> {
        // SAFETY: the C path and output struct remain live during the call.
        let result = unsafe { libc::statfs(path.as_ptr(), stat) };
        if result == -1 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// `to` made a clone of the open file `from` (`fclonefileat`, no flags).
    #[cfg(target_os = "macos")]
    pub(crate) fn fclonefileat(from: BorrowedFd<'_>, to: &CStr) -> io::Result<()> {
        // SAFETY: both the borrowed descriptor and NUL-terminated path remain live.
        checked(unsafe { libc::fclonefileat(from.as_raw_fd(), libc::AT_FDCWD, to.as_ptr(), 0) })
            .map(drop)
    }

    /// `path`'s permission bits set to `mode`, a symbolic link not followed (`fchmodat` with
    /// `AT_SYMLINK_NOFOLLOW`, which sets a link's own bits). macOS only: glibc makes this call
    /// `fchmodat2`, which some seccomp filters refuse.
    #[cfg(target_os = "macos")]
    pub(crate) fn chmod_no_follow(path: &CStr, mode: u32) -> io::Result<()> {
        let mode = libc::mode_t::try_from(mode)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        // SAFETY: a NUL-terminated path borrowed across the call.
        checked(unsafe {
            libc::fchmodat(libc::AT_FDCWD, path.as_ptr(), mode, libc::AT_SYMLINK_NOFOLLOW)
        })
        .map(drop)
    }

    /// The access and modification times of `path` set to now, a symbolic link not followed
    /// (`utimensat` with no times).
    #[cfg(target_os = "macos")]
    pub(crate) fn touch(path: &CStr) -> io::Result<()> {
        // SAFETY: a NUL-terminated path borrowed across the call; a null `times` means now.
        checked(unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                path.as_ptr(),
                core::ptr::null(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        })
        .map(drop)
    }

    /// One `getattrlistbulk` of the open directory `dir` (rule macos-private-apis;
    /// docs/macos.md, "File operations"): the next entries of it packed into `into`, each with
    /// the attributes `common` names, a directory's data length and a file's, as many as fit;
    /// how many, 0 once none is left. `getattrlistbulk(2)`, in libSystem from macOS 10.10: it
    /// wins over `readdir` and an `fstatat` per name by being one system call for a buffer of
    /// entries where those are one per name. blaze-sys resolves the libSystem symbol on its
    /// first call. The test below checks the symbol at run time.
    #[cfg(target_os = "macos")]
    pub(crate) fn attrs_bulk(
        dir: BorrowedFd<'_>,
        common: u32,
        into: &mut [u8],
    ) -> io::Result<usize> {
        let mut list = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: common,
            volattr: 0,
            dirattr: libc::ATTR_DIR_DATALENGTH,
            fileattr: libc::ATTR_FILE_DATALENGTH,
            forkattr: 0,
        };
        // SAFETY: `dir` is borrowed open, `list` a live `attrlist` the call reads, and `into`
        // room for `into.len()` bytes the call writes and does not keep. No option is set:
        // an entry holds only the attributes its returned set names.
        let count = retry_io(|| {
            checked(unsafe {
                libc::getattrlistbulk(
                    dir.as_raw_fd(),
                    (&raw mut list).cast(),
                    into.as_mut_ptr().cast(),
                    into.len(),
                    0,
                )
            })
        })?;
        usize::try_from(count).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
    }

    /// `F_NOCACHE` on `fd`: its reads and writes stay out of the unified buffer cache.
    #[cfg(target_os = "macos")]
    pub(crate) fn no_cache(fd: BorrowedFd<'_>) -> io::Result<()> {
        // SAFETY: F_NOCACHE reads the integer argument only.
        checked(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_NOCACHE, 1) }).map(drop)
    }

    /// `f` run with the calling thread's disk IO at idle priority, which is put back after: a
    /// read of [`crate::Priority::Idle`]. Linux: `ioprio_set` of the thread to
    /// `IOPRIO_CLASS_IDLE` (`who` 0 is the calling thread).
    #[cfg(target_os = "linux")]
    pub(crate) fn idle_io<R>(f: impl FnOnce() -> io::Result<R>) -> io::Result<R> {
        // SAFETY: the ioprio syscalls operate on the calling thread (`who == 0`).
        let was = unsafe { libc::syscall(libc::SYS_ioprio_get, 1, 0) };
        if was == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: IOPRIO_CLASS_IDLE is class 3, shifted by 13 in the kernel ABI.
        if unsafe { libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let result = f();
        // Back to what it was; as before, a refusal of the restore is not looked at.
        // SAFETY: restore the exact integer priority read above for this thread.
        _ = unsafe { libc::syscall(libc::SYS_ioprio_set, 1, 0, was) };
        result
    }

    /// `f` run with the calling thread's disk IO throttled, its policy put back after: a read of
    /// [`crate::Priority::Idle`]. macOS: `setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD,
    /// IOPOL_THROTTLE)` (`<sys/resource.h>`, public), what the store's prefetch threads read with.
    #[cfg(target_os = "macos")]
    pub(crate) fn idle_io<R>(f: impl FnOnce() -> io::Result<R>) -> io::Result<R> {
        unsafe extern "C" {
            fn getiopolicy_np(policy_type: c_int, scope: c_int) -> c_int;
            fn setiopolicy_np(policy_type: c_int, scope: c_int, policy: c_int) -> c_int;
        }
        const IOPOL_TYPE_DISK: c_int = 0;
        const IOPOL_SCOPE_THREAD: c_int = 1;
        const IOPOL_THROTTLE: c_int = 3;
        // SAFETY: setiopolicy_np/getiopolicy_np read integer policy parameters only.
        let was = unsafe { getiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD) };
        if was == -1 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, IOPOL_THROTTLE) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let result = f();
        // SAFETY: restore this thread's original disk policy.
        let _ = unsafe { setiopolicy_np(IOPOL_TYPE_DISK, IOPOL_SCOPE_THREAD, was) };
        result
    }

    /// A new eventfd, count 0, close-on-exec and nonblocking.
    #[cfg(target_os = "linux")]
    pub(crate) fn eventfd() -> io::Result<OwnedFd> {
        rustix::event::eventfd(
            0,
            rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
        )
        .map(Into::into)
        .map_err(io::Error::from)
    }

    /// A pipe, its read end first, both ends close-on-exec: on Linux at once (`pipe2`), on the
    /// other Unixes, which have no `pipe2` everywhere, by `FD_CLOEXEC` straight after (a spawn
    /// of another thread's in between could inherit them; blaze's spawns close what they are
    /// not given).
    pub(crate) fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        #[cfg(target_os = "linux")]
        let ends = retry_intr(|| rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC));
        #[cfg(not(target_os = "linux"))]
        let ends = retry_intr(rustix::pipe::pipe);
        let (read, write) = ends.map_err(io::Error::from)?;
        #[cfg(not(target_os = "linux"))]
        for fd in [&read, &write] {
            // SAFETY: fd is an owned pipe endpoint, still live during both calls.
            let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
            if flags == -1 {
                return Err(io::Error::last_os_error());
            }
            let set =
                unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, flags | libc::FD_CLOEXEC) };
            if set == -1 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((read.into(), write.into()))
    }

    /// The running kernel's `uname`.
    #[cfg(target_os = "linux")]
    pub(crate) fn uname() -> io::Result<rustix::system::Uname> {
        Ok(rustix::system::uname())
    }

    /// `pid`'s physical footprint now and the most it has been: `proc_pid_rusage`'s
    /// `RUSAGE_INFO_V4`.
    #[cfg(target_os = "macos")]
    pub(crate) fn footprint(pid: libc::pid_t) -> io::Result<(u64, u64)> {
        const RUSAGE_INFO_V4: c_int = 4;
        #[repr(C)]
        struct RusageInfoV4 {
            uuid: [u8; 16],
            words: [u64; 35],
        }
        let mut info = RusageInfoV4 { uuid: [0; 16], words: [0; 35] };
        // SAFETY: info is writable for the full RUSAGE_INFO_V4 structure.
        let read = unsafe { libc::proc_pid_rusage(pid, RUSAGE_INFO_V4, (&raw mut info).cast()) };
        checked(read)?;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let now = info.words.get(7).ok_or_else(invalid)?;
        let most = info.words.get(28).ok_or_else(invalid)?;
        Ok((*now, *most))
    }

    /// This process's physical footprint now and at most ([`footprint`] of itself).
    #[cfg(target_os = "macos")]
    pub(crate) fn own_footprint() -> io::Result<(u64, u64)> {
        footprint(rustix::process::getpid().as_raw_pid())
    }

    /// This process's resident set now (`/proc/self/statm`'s second field, in pages, read into
    /// a buffer on the stack) and the most it has been (`getrusage`'s `ru_maxrss`, in KiB on
    /// Linux).
    #[cfg(target_os = "linux")]
    pub(crate) fn own_footprint() -> io::Result<(u64, u64)> {
        use std::io::Read as _;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let mut bytes = [0u8; 256];
        let mut file = std::fs::File::open("/proc/self/statm")?;
        let read = retry_io(|| file.read(&mut bytes))?;
        let text = core::str::from_utf8(bytes.get(..read).ok_or_else(invalid)?)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let pages: u64 = text
            .split_ascii_whitespace()
            .nth(1)
            .ok_or_else(invalid)?
            .parse::<u64>()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let page = crate::wide_len(rustix::param::page_size());
        // SAFETY: getrusage fills this live C record and retains no pointer.
        let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } == -1 {
            return Err(io::Error::last_os_error());
        }
        let most = u64::try_from(usage.ru_maxrss).unwrap_or(0).saturating_mul(1024);
        let now = pages.saturating_mul(page);
        Ok((now, most.max(now)))
    }
}

#[cfg(test)]
mod tests {
    use blaze_sim::Config;

    use super::Aligned;

    /// The aligned view against the safe reference, the bytes themselves.
    #[test]
    fn aligned_bytes_are_the_bytes_copied() {
        blaze_sim::check(Config::DEFAULT, |tape| {
            let bytes: Vec<u8> = tape.bytes(0..=299, "bytes");
            let aligned = Aligned::copy(&bytes);
            assert_eq!(aligned.bytes(), &bytes[..]);
            assert_eq!(aligned.bytes().as_ptr().align_offset(16), 0);
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_reads_back_what_was_written_and_polls_ready() {
        use std::os::fd::AsFd as _;
        let (reader, writer) = crate::ok(std::io::pipe());
        assert_eq!(crate::ok(super::write(writer.as_fd(), b"blaze")), 5);
        let mut fds =
            [super::PollFd::new(std::os::fd::AsRawFd::as_raw_fd(&reader), super::PollEvents::IN)];
        assert_eq!(crate::ok(super::poll(&mut fds, 0)), 1);
        let mut into = [0; 16];
        assert_eq!(crate::ok(super::read(reader.as_fd(), &mut into)), 5);
        assert_eq!(&into[..5], b"blaze");
        drop(writer);
        assert_eq!(crate::ok(super::read(reader.as_fd(), &mut into)), 0);
    }

    /// `getattrlistbulk`, which `Effect::Entries` lists a directory with on macOS, resolves
    /// at run time (rule macos-private-apis): a system that drops it fails here, naming it.
    #[cfg(target_os = "macos")]
    #[test]
    fn getattrlistbulk_is_in_libsystem() {
        // SAFETY: RTLD_DEFAULT is the documented handle for a lookup in every loaded image.
        let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"getattrlistbulk".as_ptr()) };
        assert!(
            !found.is_null(),
            "getattrlistbulk is gone from this macOS (it is there from 10.10): \
             Effect::Entries needs it, and there is no other listing"
        );
    }

    /// One call fills the buffer with the root's first entries, and says how many.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_bulk_call_packs_entries_of_the_root() {
        use std::os::fd::AsFd as _;
        let dir = crate::ok(super::open_dir(c"/"));
        let mut into = vec![0_u8; 8 << 10];
        let common = libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_NAME;
        let count = crate::ok(super::attrs_bulk(dir.as_fd(), common, &mut into));
        assert!(count > 0, "the root lists nothing");
        let first = crate::ok(usize::try_from(u32::from_ne_bytes(crate::ok(into[..4].try_into()))));
        assert!((24..=into.len()).contains(&first), "the first entry is {first} bytes");
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_name_stats_as_not_found() {
        use std::os::fd::AsFd as _;
        let dir = crate::ok(super::open_dir(c"/"));
        assert!(super::stat_at(dir.as_fd(), c"tmp").is_ok());
        let missing = super::stat_at(dir.as_fd(), c"blaze-no-such-name-at-the-root").unwrap_err();
        assert_eq!(missing.raw_os_error(), Some(rustix::io::Errno::NOENT.raw_os_error()));
    }
}
