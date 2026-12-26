//! Bulk file/slab I/O and sans-IO [`SimBulkIo`].
//!
//! Native Unix bulk reads and writes use positioned I/O; [`FixedSlabPool`] keeps
//! reusable aligned storage, and [`SealedRoMap`] maps immutable files read-only.

pub mod sim;
#[cfg(test)]
mod tests;

use rustix::io::Errno;
#[allow(unsafe_code)]
mod core;
#[allow(unsafe_code)]
#[allow(unreachable_pub)]
mod slab;
#[allow(unsafe_code)]
mod ro_map;
#[allow(unsafe_code)]
mod native;
pub use self::core::*;
pub use self::slab::FixedSlabPool;
pub use self::ro_map::SealedRoMap;
pub use self::native::{NativeBulkReader, NativeSliceWriter, read_output_slice_at, read_host_file_chunked};

pub use self::sim::{
    SimBulkFaults, SimBulkIo, SimBulkPlant, SimBulkReader, SimRoMap, SimSliceWriter,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use blaze_own::Share as _;

/// Platform-native [`BulkReader`] pinned to a live [`crate::fs::Dir`] root descriptor so the
/// underlying directory fd can never close while this reader exists.
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))
))]
pub struct AnchoredBulkReader {
    // Field order: drop the reader/ring before releasing the Arc holding the root directory fd.
    reader: NativeBulkReader<'static>,
    _pin: blaze_own::Arc<crate::rt::NativeRootDir, blaze_own::SharedAlloc<'static>>,
}

#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))
))]
impl BulkReader for AnchoredBulkReader {
    fn read_batch_into_slab(
        &mut self,
        requests: &[BatchReadReq<'_>],
        pool: &mut FixedSlabPool,
        outcomes: &mut [Result<BatchReadOutcome, BulkError>],
    ) -> Result<usize, BulkError> {
        self.reader.read_batch_into_slab(requests, pool, outcomes)
    }

    fn read_file_into_slot(
        &mut self,
        path: &[u8],
        slot_index: usize,
        max_bytes: usize,
        pool: &mut FixedSlabPool,
    ) -> Result<BatchReadOutcome, BulkError> {
        self.reader.read_file_into_slot(path, slot_index, max_bytes, pool)
    }

    fn stats(&self) -> BulkStats {
        self.reader.stats()
    }
}

/// Pinned native OS directory anchor derived from a live [`crate::fs::Dir`], keeping the
/// underlying root directory descriptor alive while bulk operations execute against it.
pub struct NativeDirAnchor<'a> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pin: blaze_own::Arc<crate::rt::NativeRootDir, blaze_own::SharedAlloc<'static>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fd: std::os::fd::OwnedFd,
    prefix: Option<&'a str>,
}

impl<'a> NativeDirAnchor<'a> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) fn new(
        pin: blaze_own::Arc<crate::rt::NativeRootDir, blaze_own::SharedAlloc<'static>>,
        fd: std::os::fd::BorrowedFd<'_>,
        prefix: Option<&'a str>,
    ) -> Option<Self> {
        let fd = rustix::io::fcntl_dupfd_cloexec(fd, 0).ok()?;
        Some(Self { pin, fd, prefix })
    }

    /// Relative subdirectory prefix beneath the pinned root directory, if any.
    #[inline]
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn prefix(&self) -> Option<&'a str> {
        self.prefix
    }

    /// Opens a platform-native [`AnchoredBulkReader`] pinned to this directory descriptor.
    #[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub fn open_reader(&self) -> Result<AnchoredBulkReader, BulkError> {
        let reader = NativeBulkReader::new_at(std::os::fd::AsFd::as_fd(&self.fd))?;
        Ok(AnchoredBulkReader { reader, _pin: self.pin.share() })
    }

    /// Opens a platform-native [`AnchoredBulkReader`] pinned to this directory descriptor.
    #[cfg(target_os = "macos")]
    pub fn open_reader(&self) -> Result<AnchoredBulkReader, BulkError> {
        Ok(AnchoredBulkReader {
            reader: NativeBulkReader::new_at(std::os::fd::AsFd::as_fd(&self.fd))?,
            _pin: self.pin.share(),
        })
    }

    /// Opens a long-lived read-only [`SealedRoMap`] over a sealed immutable file beneath this
    /// pinned directory descriptor.
    ///
    /// # Safety
    /// The caller must guarantee the target file is immutable/sealed (never modified or truncated
    /// for the lifetime of the returned [`SealedRoMap`]).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[expect(
        unsafe_code,
        reason = "forwards SealedRoMap::open_at immutability contract to callers owning sealed files"
    )]
    pub unsafe fn open_ro_map(
        &self,
        rel_path: &[u8],
        stats: &mut BulkStats,
    ) -> Result<SealedRoMap, BulkError> {
        let mut buf = [0u8; 4096];
        if rel_path.len() >= buf.len() {
            return Err(BulkError::InvalidPath { index: 0 });
        }
        buf[..rel_path.len()].copy_from_slice(rel_path);
        let sys_path = ::core::ffi::CStr::from_bytes_with_nul(&buf[..=rel_path.len()])
            .map_err(|_| BulkError::InvalidPath { index: 0 })?;
        // SAFETY: caller upholds `open_ro_map`'s immutable backing-file contract.
        unsafe { SealedRoMap::open_at(std::os::fd::AsFd::as_fd(&self.fd), sys_path, stats) }
    }
}
