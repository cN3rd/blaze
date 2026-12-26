//! Read-only mapped view of an immutable file.
use std::{ffi::CString, os::fd::{AsFd, BorrowedFd}, ptr::NonNull, ops::Deref};
use rustix::{fs::{self, CWD, Mode, OFlags}, mm::{self, MapFlags, ProtFlags}};
use super::{BulkError, BulkOp, BulkStats};

pub struct SealedRoMap { base: NonNull<u8>, len: usize }
// SAFETY: callers guarantee stable immutable backing, and the mapping is read-only.
unsafe impl Send for SealedRoMap {}
// SAFETY: the mapping is read-only and callers guarantee stable backing.
unsafe impl Sync for SealedRoMap {}

impl SealedRoMap {
    /// # Safety
    /// The file must remain immutable and at least as large as the mapping until it is dropped.
    pub unsafe fn open_path(path: &[u8], stats: &mut BulkStats) -> Result<Self, BulkError> {
        let name = CString::new(path).map_err(|_| BulkError::InvalidPath { index: 0 })?;
        if path.is_empty() { return Err(BulkError::InvalidPath { index: 0 }); }
        // SAFETY: caller upholds the immutable file contract.
        unsafe { Self::open_at(CWD, name.as_c_str(), stats) }
    }

    /// # Safety
    /// The file must remain immutable and at least as large as the mapping until it is dropped.
    pub unsafe fn open_at(dir: BorrowedFd<'_>, path: &std::ffi::CStr, stats: &mut BulkStats) -> Result<Self, BulkError> {
        let fd = fs::openat(dir, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .map_err(|errno| BulkError::Os { op: BulkOp::Open, errno })?;
        let size = fs::fstat(&fd).map_err(|errno| BulkError::Os { op: BulkOp::Stat, errno })?.st_size;
        let len = usize::try_from(size).ok().filter(|len| *len <= isize::MAX as usize)
            .ok_or(BulkError::InvalidArg { op: BulkOp::RoMap, what: "mapping exceeds isize::MAX" })?;
        // SAFETY: caller upholds the immutable backing file contract.
        unsafe { Self::from_fd(fd.as_fd(), len, stats) }
    }

    /// # Safety
    /// The mapped bytes must remain immutable and within the file until this map is dropped.
    pub unsafe fn from_fd(fd: BorrowedFd<'_>, len: usize, stats: &mut BulkStats) -> Result<Self, BulkError> {
        if len == 0 { return Ok(Self { base: NonNull::dangling(), len }); }
        if len > isize::MAX as usize { return Err(BulkError::InvalidArg { op: BulkOp::RoMap, what: "mapping exceeds isize::MAX" }); }
        let size = fs::fstat(fd).map_err(|errno| BulkError::Os { op: BulkOp::Stat, errno })?.st_size;
        if u64::try_from(len).unwrap_or(u64::MAX) > u64::try_from(size).unwrap_or(0) {
            return Err(BulkError::InvalidArg { op: BulkOp::RoMap, what: "mapping length exceeds file size" });
        }
        // SAFETY: fresh private read-only mapping; caller ensures backing remains immutable.
        let raw = unsafe { mm::mmap(std::ptr::null_mut(), len, ProtFlags::READ, MapFlags::PRIVATE, fd, 0) }
            .map_err(|errno| BulkError::Os { op: BulkOp::RoMap, errno })?;
        let base = NonNull::new(raw.cast::<u8>()).expect("mmap returned a non-null mapping");
        stats.mmap_ro_maps = stats.mmap_ro_maps.saturating_add(1);
        Ok(Self { base, len })
    }
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: mapping is owned by self and caller guarantees immutable file backing.
        unsafe { std::slice::from_raw_parts(self.base.as_ptr(), self.len) }
    }
    pub const fn len(&self) -> usize { self.len }
    pub const fn is_empty(&self) -> bool { self.len == 0 }
}
impl AsRef<[u8]> for SealedRoMap { fn as_ref(&self) -> &[u8] { self.as_slice() } }
impl Deref for SealedRoMap { type Target = [u8]; fn deref(&self) -> &[u8] { self.as_slice() } }
impl Drop for SealedRoMap {
    fn drop(&mut self) {
        if self.len != 0 {
            // SAFETY: exclusively owned live mapping, no references outlive Drop.
            let _ = unsafe { mm::munmap(self.base.as_ptr().cast(), self.len) };
        }
    }
}
