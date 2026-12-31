//! The io_uring ABI needed by the wait ring. libc and rustix do not expose these newer
//! registered-wait-region operations.

use rustix::io::Errno;
use std::{
    io,
    mem::size_of,
    os::fd::{AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub(super) struct Timespec {
    pub(crate) sec: i64,
    pub(crate) nsec: i64,
}

impl Timespec {
    pub(super) const ZERO: Self = Self { sec: 0, nsec: 0 };

    pub(super) fn from_duration(value: Duration) -> Self {
        Self {
            sec: i64::try_from(value.as_secs()).unwrap_or(i64::MAX),
            nsec: i64::from(value.subsec_nanos()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(super) struct SqOffsets {
    pub(crate) head: u32,
    pub(crate) tail: u32,
    pub(crate) ring_mask: u32,
    pub(crate) ring_entries: u32,
    pub(crate) flags: u32,
    pub(crate) dropped: u32,
    pub(crate) array: u32,
    pub(crate) resv1: u32,
    pub(crate) user_addr: u64,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(super) struct CqOffsets {
    pub(crate) head: u32,
    pub(crate) tail: u32,
    pub(crate) ring_mask: u32,
    pub(crate) ring_entries: u32,
    pub(crate) overflow: u32,
    pub(crate) cqes: u32,
    pub(crate) flags: u32,
    pub(crate) resv1: u32,
    pub(crate) user_addr: u64,
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub(super) struct UringParams {
    pub(crate) sq_entries: u32,
    pub(crate) cq_entries: u32,
    pub(crate) flags: u32,
    pub(crate) sq_thread_cpu: u32,
    pub(crate) sq_thread_idle: u32,
    pub(crate) features: u32,
    pub(crate) wq_fd: u32,
    pub(crate) resv: [u32; 3],
    pub(crate) sq_off: SqOffsets,
    pub(crate) cq_off: CqOffsets,
}

#[derive(Clone, Copy)]
pub(super) struct SetupFlags(u32);

impl SetupFlags {
    pub(super) const SUBMIT_ALL: Self = Self(1 << 7);
    pub(super) const R_DISABLED: Self = Self(1 << 6);
    pub(super) const SINGLE_ISSUER: Self = Self(1 << 12);
    pub(super) const DEFER_TASKRUN: Self = Self(1 << 13);
    pub(super) const fn bits(self) -> u32 {
        self.0
    }
}

impl core::ops::BitOr for SetupFlags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy)]
pub(super) struct EnterFlags(u32);

impl EnterFlags {
    pub(super) const NONE: Self = Self(0);
    pub(super) const GET_EVENTS: Self = Self(1 << 0);
    pub(super) const ABS_TIMER: Self = Self(1 << 5);
    pub(super) const fn bits(self) -> u32 {
        self.0
    }
}

impl core::ops::BitOr for EnterFlags {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct SigSet(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EnterWait {
    pub(crate) left: Option<Timespec>,
    pub(crate) mask: Option<SigSet>,
}

#[repr(C)]
struct GeteventsArg {
    sigmask: u64,
    sigmask_sz: u32,
    pad: u32,
    ts: u64,
}

pub(super) const ETIME: Errno = Errno::from_raw_os_error(libc::ETIME);
pub(super) const MEM_REGION_TYPE_USER: u32 = 1;
pub(super) const MEM_REGION_REG_WAIT_ARG: u64 = 1;
pub(super) const REG_WAIT_TS: u32 = 1;

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct RegionDesc {
    pub(crate) user_addr: u64,
    pub(crate) size: u64,
    pub(crate) flags: u32,
    pub(crate) id: u32,
    pub(crate) mmap_offset: u64,
    pub(crate) resv: [u64; 4],
}

#[derive(Clone, Copy, Default)]
#[repr(C)]
pub(super) struct MemRegionReg {
    pub(crate) region_uptr: u64,
    pub(crate) flags: u64,
    pub(crate) resv: [u64; 2],
}

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct RegWait {
    pub(crate) ts: Timespec,
    pub(crate) min_wait_usec: u32,
    pub(crate) flags: u32,
    pub(crate) sigmask: u64,
    pub(crate) sigmask_sz: u32,
    pub(crate) pad: [u32; 3],
    pub(crate) pad2: [u64; 2],
}

impl RegWait {
    pub(super) const ZERO: Self = Self {
        ts: Timespec::ZERO,
        min_wait_usec: 0,
        flags: 0,
        sigmask: 0,
        sigmask_sz: 0,
        pad: [0; 3],
        pad2: [0; 2],
    };
}

const _: () = {
    assert!(size_of::<UringParams>() == 120);
    assert!(size_of::<Timespec>() == 16);
    assert!(size_of::<RegWait>() == 64);
    assert!(size_of::<RegionDesc>() == 64);
    assert!(size_of::<MemRegionReg>() == 32);
    assert!(size_of::<GeteventsArg>() == 24);
};

fn last_errno() -> Errno {
    Errno::from_raw_os_error(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

pub(super) fn io_uring_setup(entries: u32, params: &mut UringParams) -> Result<OwnedFd, Errno> {
    if params.flags & ((1 << 14) | (1 << 15)) != 0 {
        return Err(Errno::INVAL);
    }
    // SAFETY: the kernel writes into the live ABI record and retains no pointer.
    let fd = unsafe { libc::syscall(libc::SYS_io_uring_setup, entries, params) };
    if fd == -1 {
        Err(last_errno())
    } else {
        // SAFETY: successful setup returned a fresh owned descriptor.
        Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
    }
}

pub(super) enum Register<'a> {
    MemRegion(&'a MemRegionReg),
    EnableRings,
}

pub(super) unsafe fn io_uring_register(
    ring: BorrowedFd<'_>,
    request: Register<'_>,
) -> Result<(), Errno> {
    let (opcode, ptr, count) = match request {
        Register::MemRegion(reg) => (34, core::ptr::from_ref(reg).cast::<u8>(), 1),
        Register::EnableRings => (12, core::ptr::null(), 0),
    };
    // SAFETY: the caller keeps nested registered memory live until closing the ring.
    let status =
        unsafe { libc::syscall(libc::SYS_io_uring_register, ring.as_raw_fd(), opcode, ptr, count) };
    if status == -1 { Err(last_errno()) } else { Ok(()) }
}

pub(super) unsafe fn io_uring_enter(
    ring: BorrowedFd<'_>,
    submit: u32,
    min_complete: u32,
    flags: EnterFlags,
    wait: Option<&EnterWait>,
) -> Result<u32, Errno> {
    let argument;
    let (flags, ptr, len) = match wait {
        None => (flags.bits(), core::ptr::null::<u8>(), 0),
        Some(wait) => {
            argument = GeteventsArg {
                sigmask: wait.mask.as_ref().map_or(0, |it| core::ptr::from_ref(it) as u64),
                sigmask_sz: if wait.mask.is_some() { size_of::<SigSet>() as u32 } else { 0 },
                pad: 0,
                ts: wait.left.as_ref().map_or(0, |it| core::ptr::from_ref(it) as u64),
            };
            (
                flags.bits() | (1 << 3),
                core::ptr::from_ref(&argument).cast(),
                size_of::<GeteventsArg>(),
            )
        }
    };
    // SAFETY: submissions and the inline wait argument remain live through this call.
    let status = unsafe {
        libc::syscall(
            libc::SYS_io_uring_enter,
            ring.as_raw_fd(),
            submit,
            min_complete,
            flags,
            ptr,
            len,
        )
    };
    if status == -1 { Err(last_errno()) } else { Ok(status as u32) }
}

pub(super) unsafe fn io_uring_enter_reg_wait(
    ring: BorrowedFd<'_>,
    submit: u32,
    min_complete: u32,
    flags: EnterFlags,
    offset: usize,
) -> Result<u32, Errno> {
    // SAFETY: offset names a registered, live RegWait in this ring's mapped region.
    let status = unsafe {
        libc::syscall(
            libc::SYS_io_uring_enter,
            ring.as_raw_fd(),
            submit,
            min_complete,
            flags.bits() | (1 << 3) | (1 << 6),
            offset,
            size_of::<RegWait>(),
        )
    };
    if status == -1 { Err(last_errno()) } else { Ok(status as u32) }
}

pub(super) fn wait4_now(pid: i32) -> Result<Option<(i32, libc::rusage)>, Errno> {
    let mut status = 0;
    // SAFETY: all-zero bytes are valid for this C usage record.
    let mut usage: libc::rusage = unsafe { core::mem::zeroed() };
    // SAFETY: wait4 writes only into the two live records.
    match unsafe { libc::wait4(pid, &mut status, libc::WNOHANG, &mut usage) } {
        0 => Ok(None),
        found if found == pid => Ok(Some((status, usage))),
        _ => Err(last_errno()),
    }
}

#[cfg(test)]
pub(super) fn probe_setup_null() -> Errno {
    // SAFETY: NULL parameters force a refusal before any ring can be created.
    let result = unsafe { libc::syscall(libc::SYS_io_uring_setup, 8, core::ptr::null::<u8>()) };
    if result == -1 {
        last_errno()
    } else {
        // SAFETY: the unexpected success returned a new descriptor to close.
        unsafe { libc::close(result as i32) };
        Errno::from_raw_os_error(0)
    }
}
