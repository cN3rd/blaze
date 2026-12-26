//! Fixed, 2 MiB-aligned hugepage slab pool allocated once per worker and reused across tasks.
//!
//! Eliminates per-file `mmap`/`munmap` churn and cross-core TLB shootdowns across Linux, macOS,
//! and Windows using native VM primitives.

use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use super::{BulkError, BulkOp, FixedSlabPoolOpts, SLAB_ALIGN, SlabBacking, SlabPolicy};

use std::alloc::{alloc_zeroed, dealloc, Layout};
use rustix::io::Errno;

/// Monotonic slab identifier distinguishing recycled virtual addresses across `io_uring` buffer
/// registrations (`IORING_REGISTER_BUFFERS`).
static NEXT_SLAB_ID: AtomicU64 = AtomicU64::new(1);

/// A nonempty byte count divisible by a power of two and representable as
/// a slice length. The OS must separately guarantee a live, aligned base.
#[must_use]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AlignedByteLen<const ALIGN: usize>(usize);

impl<const ALIGN: usize> AlignedByteLen<ALIGN> {
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn new(bytes: usize) -> Option<Self> {
        if ALIGN.is_power_of_two() && bytes != 0
            && bytes <= usize::from_ne_bytes(isize::MAX.to_ne_bytes())
            && bytes & ALIGN.wrapping_sub(1) == 0
        {
            Some(Self(bytes))
        } else {
            None
        }
    }

    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn get(self) -> usize {
        self.0
    }

    // #[blaze::noalloc]
    fn rounded(bytes: usize) -> Option<Self> {
        let mask = ALIGN.wrapping_sub(1);
        Self::new(bytes.checked_add(mask)? & !mask)
    }
}

/// Reusable upfront 2 MiB-aligned slab pool partitioned into `slot_count` fixed slots of
/// `slot_bytes` each.
pub struct FixedSlabPool {
    id: u64,
    base: NonNull<u8>,
    slot_bytes: usize,
    slot_count: usize,
    total_len: AlignedByteLen<SLAB_ALIGN>,
    backing: SlabBacking,
}

// SAFETY: the process-wide mapping moves with its sole owner. Writes require
// an exclusive pool borrow, including until any kernel writes have completed.
unsafe impl Send for FixedSlabPool {}

impl FixedSlabPool {
    /// Allocates a fresh 2 MiB-aligned slab pool once with `opts`.
    // #[blaze::noalloc]
    pub fn try_new(opts: FixedSlabPoolOpts) -> Result<Self, BulkError> {
        if opts.slot_bytes == 0 || opts.slot_count == 0 {
            return Err(BulkError::InvalidArg {
                op: BulkOp::SlabAlloc,
                what: "slot_bytes and slot_count must be non-zero",
            });
        }
        let raw_bytes = opts.slot_bytes.checked_mul(opts.slot_count).ok_or(BulkError::InvalidArg {
            op: BulkOp::SlabAlloc,
            what: "slab pool byte length overflows usize",
        })?;
        let total_len = AlignedByteLen::<SLAB_ALIGN>::rounded(raw_bytes).ok_or(BulkError::InvalidArg {
            op: BulkOp::SlabAlloc,
            what: "aligned slab pool length exceeds isize::MAX",
        })?;

        // Only uniqueness is needed. Reusing an ID could select stale registered pages
        // if the OS also recycles this pool's virtual address.
        let Ok(id) = NEXT_SLAB_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)) else {
            // Only u64::MAX can cause checked_add(1) to refuse the update.
            return Err(BulkError::InvalidArg {
                op: BulkOp::SlabAlloc,
                what: "slab identity space exhausted",
            });
        };

        #[cfg(target_os = "linux")]
        if matches!(opts.policy, SlabPolicy::StrictHugetlb | SlabPolicy::HugePagePreferred) {
            // SAFETY: anonymous mapping with a nonzero, page-aligned size; Drop unmaps it.
            let ptr = unsafe {
                libc::mmap(core::ptr::null_mut(), total_len.get(), libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_HUGETLB | libc::MAP_HUGE_2MB,
                    -1, 0)
            };
            if ptr != libc::MAP_FAILED {
                return Ok(Self {
                    id, base: NonNull::new(ptr.cast()).expect("mmap returned a valid pointer"),
                    slot_bytes: opts.slot_bytes, slot_count: opts.slot_count,
                    total_len, backing: SlabBacking::Hugetlb2M,
                });
            }
            if opts.policy == SlabPolicy::StrictHugetlb {
                return Err(BulkError::Os {
                    op: BulkOp::SlabAlloc,
                    errno: Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOMEM)),
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        if opts.policy == SlabPolicy::StrictHugetlb {
            return Err(BulkError::UnsupportedTarget { op: BulkOp::SlabAlloc });
        }
        let layout = Layout::from_size_align(total_len.get(), SLAB_ALIGN)
            .map_err(|_| BulkError::InvalidArg { op: BulkOp::SlabAlloc, what: "invalid slab layout" })?;
        // SAFETY: layout has nonzero size and valid alignment; Drop releases the same layout.
        let base = NonNull::new(unsafe { alloc_zeroed(layout) })
            .ok_or(BulkError::Os { op: BulkOp::SlabAlloc, errno: Errno::NOMEM })?;
        #[cfg(target_os = "linux")]
        let backing = if opts.policy != SlabPolicy::StandardAligned &&
            // SAFETY: the aligned allocation is live and page-aligned; advice does not affect ownership.
            unsafe { libc::madvise(base.as_ptr().cast(), total_len.get(), libc::MADV_HUGEPAGE) } == 0
        {
            SlabBacking::TransparentHugePage2M
        } else {
            SlabBacking::AlignedAnon2M
        };
        #[cfg(not(target_os = "linux"))]
        let backing = SlabBacking::AlignedAnon2M;
        Ok(Self {
            id, base, slot_bytes: opts.slot_bytes, slot_count: opts.slot_count,
            total_len, backing,
        })
    }

    /// Monotonic identity of this pool allocation (distinguishes recycled virtual addresses).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Logical byte capacity of each slot.
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn slot_bytes(&self) -> usize {
        self.slot_bytes
    }

    /// Number of fixed slots in this pool.
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn slot_count(&self) -> usize {
        self.slot_count
    }

    /// Total mapped VM byte length (always a multiple of [`SLAB_ALIGN`]).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn total_bytes(&self) -> usize {
        self.total_len.get()
    }

    /// OS VM backing selected when this pool was created.
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn backing(&self) -> SlabBacking {
        self.backing
    }

    /// Base pointer of slot 0 (guaranteed 2 MiB aligned).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn as_ptr(&self) -> *const u8 {
        self.base.as_ptr()
    }

    /// Returns `true` when the slab base pointer is aligned to [`SLAB_ALIGN`] (2 MiB).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn is_2mib_aligned(&self) -> bool {
        (self.base.as_ptr().addr() & (SLAB_ALIGN - 1)) == 0
    }

    /// Borrows slot `slot_index` as an immutable byte slice.
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn slot_slice(&self, slot_index: usize) -> Result<&[u8], BulkError> {
        if slot_index >= self.slot_count {
            return Err(BulkError::SlotOutOfRange {
                slot: slot_index,
                slot_count: self.slot_count,
            });
        }
        let offset = slot_index.wrapping_mul(self.slot_bytes);
        // SAFETY: `slot_index < self.slot_count` and `slot_count * slot_bytes <= total_len <= isize::MAX`.
        // The anonymous VM mapping is zero-initialized by the OS and exclusively owned by `self`.
        Ok(unsafe { core::slice::from_raw_parts(self.base.as_ptr().add(offset), self.slot_bytes) })
    }

    /// Borrows slot `slot_index` as a mutable byte slice.
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn slot_slice_mut(&mut self, slot_index: usize) -> Result<&mut [u8], BulkError> {
        if slot_index >= self.slot_count {
            return Err(BulkError::SlotOutOfRange {
                slot: slot_index,
                slot_count: self.slot_count,
            });
        }
        let offset = slot_index.wrapping_mul(self.slot_bytes);
        // SAFETY: `slot_index < self.slot_count`, `slot_count * slot_bytes <= total_len <= isize::MAX`,
        // and `&mut self` gives exclusive access to these initially zero-filled bytes.
        Ok(unsafe {
            core::slice::from_raw_parts_mut(self.base.as_ptr().add(offset), self.slot_bytes)
        })
    }

    /// Copies `data` into slot `slot_index` starting at `offset`.
    // #[blaze::noalloc]
    pub fn write_slot(
        &mut self,
        slot_index: usize,
        offset: usize,
        data: &[u8],
    ) -> Result<(), BulkError> {
        let slot = self.slot_slice_mut(slot_index)?;
        let end = offset.checked_add(data.len()).ok_or(BulkError::InvalidArg {
            op: BulkOp::WriteFixed,
            what: "slot write offset overflows usize",
        })?;
        let Some(dst) = slot.get_mut(offset..end) else {
            return Err(BulkError::BufferTooSmall { needed: end, capacity: slot.len() });
        };
        dst.copy_from_slice(data);
        Ok(())
    }

    /// Fills `out` with `[base_addr, slot_bytes]` iovec pairs for `IORING_REGISTER_BUFFERS`,
    /// returning the number of slots written (`min(self.slot_count, out.len())`).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn as_iovecs(&self, out: &mut [[usize; 2]]) -> usize {
        let count = self.slot_count.min(out.len());
        let base_addr = self.base.as_ptr().expose_provenance();
        let mut idx = 0usize;
        while idx < count {
            if let Some(entry) = out.get_mut(idx) {
                *entry = [base_addr.wrapping_add(idx.wrapping_mul(self.slot_bytes)), self.slot_bytes];
            }
            idx = idx.wrapping_add(1);
        }
        count
    }

}

impl Drop for FixedSlabPool {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        if self.backing == SlabBacking::Hugetlb2M {
            // SAFETY: this is the original mapped address and length, and no borrows survive Drop.
            unsafe { libc::munmap(self.base.as_ptr().cast(), self.total_len.get()); }
            return;
        }
        let layout = Layout::from_size_align(self.total_len.get(), SLAB_ALIGN).expect("validated slab layout");
        // SAFETY: `base` was allocated with this layout; no borrows survive Drop.
        unsafe { dealloc(self.base.as_ptr(), layout) }
    }
}
