//! Linux block-device queries and the two io_uring entry syscalls used by DirectIo.

use std::os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd};
use rustix::{fs::{self, AtFlags, StatxFlags}, io::Errno};

pub const RWF_DSYNC: u32 = 0x02;
pub const RWF_ATOMIC: u32 = 0x40;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct SqOffsets {
    pub head: u32, pub tail: u32, pub ring_mask: u32, pub ring_entries: u32,
    pub flags: u32, pub dropped: u32, pub array: u32, pub resv1: u32, pub user_addr: u64,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct CqOffsets {
    pub head: u32, pub tail: u32, pub ring_mask: u32, pub ring_entries: u32,
    pub overflow: u32, pub cqes: u32, pub flags: u32, pub resv1: u32, pub user_addr: u64,
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct UringParams {
    pub sq_entries: u32, pub cq_entries: u32, pub flags: u32,
    pub sq_thread_cpu: u32, pub sq_thread_idle: u32, pub features: u32,
    pub wq_fd: u32, pub resv: [u32; 3], pub sq_off: SqOffsets, pub cq_off: CqOffsets,
}
const _: () = assert!(std::mem::size_of::<UringParams>() == 120);

bitflags::bitflags! {
    pub struct SetupFlags: u32 {
        const SUBMIT_ALL = 1 << 7;
        const SINGLE_ISSUER = 1 << 12;
        const DEFER_TASKRUN = 1 << 13;
    }
}
bitflags::bitflags! {
    pub struct EnterFlags: u32 {
        const GET_EVENTS = 1;
    }
}

fn last_errno() -> Errno {
    Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

pub fn io_uring_setup(entries: u32, params: &mut UringParams) -> Result<OwnedFd, Errno> {
    // SAFETY: the kernel reads and writes the live ABI-sized params record synchronously.
    let fd = unsafe { libc::syscall(libc::SYS_io_uring_setup, entries, params) };
    if fd < 0 { Err(last_errno()) } else {
        // SAFETY: the successful syscall returned a newly owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
    }
}

/// # Safety
/// Every submitted SQE and its buffers must remain live through its CQE.
pub unsafe fn io_uring_enter(
    fd: BorrowedFd<'_>, submit: u32, complete: u32, flags: EnterFlags, _wait: Option<()>,
) -> Result<u32, Errno> {
    // SAFETY: caller upholds all in-flight SQE contracts; no signal mask is supplied.
    let result = unsafe {
        libc::syscall(libc::SYS_io_uring_enter, fd.as_raw_fd(), submit, complete,
            flags.bits(), std::ptr::null::<libc::c_void>(), 0usize)
    };
    if result < 0 { Err(last_errno()) } else { Ok(result as u32) }
}

fn ioctl<T>(fd: BorrowedFd<'_>, request: libc::c_ulong, output: &mut T) -> Result<(), Errno> {
    // SAFETY: each caller provides the kernel-defined request and a live output of its ABI type.
    if unsafe { libc::ioctl(fd.as_raw_fd(), request, output) } < 0 { Err(last_errno()) } else { Ok(()) }
}

pub fn block_logical(fd: BorrowedFd<'_>) -> Result<u32, Errno> {
    let mut value = 0i32;
    ioctl(fd, 0x1268, &mut value)?;
    u32::try_from(value).map_err(|_| Errno::OVERFLOW)
}
pub fn block_physical(fd: BorrowedFd<'_>) -> Result<u32, Errno> {
    let mut value = 0u32;
    ioctl(fd, 0x127b, &mut value)?;
    Ok(value)
}
pub fn block_size(fd: BorrowedFd<'_>) -> Result<u64, Errno> {
    let mut value = 0u64;
    ioctl(fd, 0x8008_1272, &mut value)?;
    Ok(value)
}
pub fn atomic_write_bounds(fd: BorrowedFd<'_>) -> Result<Option<(u32, u32)>, Errno> {
    let mask = StatxFlags::from_bits_retain(libc::STATX_WRITE_ATOMIC);
    let st = fs::statx(fd, c"", AtFlags::EMPTY_PATH, mask)?;
    Ok((st.stx_mask & libc::STATX_WRITE_ATOMIC != 0 && st.stx_atomic_write_unit_max != 0)
        .then_some((st.stx_atomic_write_unit_min, st.stx_atomic_write_unit_max)))
}
pub fn block_numbers(fd: BorrowedFd<'_>) -> Result<(u32, u32), Errno> {
    let st = fs::statx(fd, c"", AtFlags::EMPTY_PATH, StatxFlags::TYPE)?;
    Ok((st.stx_rdev_major, st.stx_rdev_minor))
}

#[derive(Clone, Copy)]
pub enum QueueFact { Requests, WriteCache }
pub fn sysfs_queue(numbers: (u32, u32), fact: QueueFact, into: &mut [u8]) -> Result<usize, Errno> {
    let name = match fact { QueueFact::Requests => "nr_requests", QueueFact::WriteCache => "write_cache" };
    let path = std::format!("/sys/dev/block/{}:{}/queue/{name}", numbers.0, numbers.1);
    let fd = fs::open(path.as_str(), fs::OFlags::RDONLY | fs::OFlags::CLOEXEC, fs::Mode::empty())?;
    let n = rustix::io::read(&fd, &mut *into)?;
    Ok(into[..n].iter().position(|&byte| byte == b'\n').unwrap_or(n))
}
