//! One fixed address per I/O column. Only the committed prefix grows, even while
//! the kernel holds pointers into earlier entries: a heap vector would move on growth
//! and leave the kernel reading freed memory.

use core::{
    alloc::Layout,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    ptr::NonNull,
};
use std::io;

/// A vector whose elements live at the base of its own reserved region and never move.
pub(crate) struct RegionVec<T> {
    base: NonNull<T>,
    mapped_bytes: usize,
    committed_bytes: usize,
    // The OS rounds reservations up. Those extra bytes are never capacity.
    max_len: usize,
    len: usize,
    _owns: PhantomData<T>,
}

// SAFETY: the vector owns its elements exactly as a `Vec<T>` does.
unsafe impl<T: Send> Send for RegionVec<T> {}
// SAFETY: shared access hands out only `&T`.
unsafe impl<T: Sync> Sync for RegionVec<T> {}

impl<T> RegionVec<T> {
    pub(crate) fn for_array(max_len: usize) -> io::Result<Self> {
        // Zero-sized elements would bypass the byte limit.
        assert!(
            core::mem::size_of::<T>() != 0,
            "a region column of a zero-sized type holds nothing"
        );
        assert!(
            core::mem::align_of::<T>() <= rustix::param::page_size(),
            "a region column is page-aligned"
        );
        let layout = Layout::array::<T>(max_len).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "I/O column length overflows")
        })?;
        let page = rustix::param::page_size();
        let mapped_bytes =
            layout.size().max(1).checked_add(page - 1).map(|n| n / page * page).ok_or_else(
                || io::Error::new(io::ErrorKind::InvalidInput, "I/O column mapping overflows"),
            )?;
        // SAFETY: anonymous private mapping reserves a stable address; PROT_NONE commits no pages.
        let ptr = unsafe {
            libc::mmap(
                core::ptr::null_mut(),
                mapped_bytes,
                libc::PROT_NONE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            base: NonNull::new(ptr.cast()).expect("mmap returned a null address"),
            mapped_bytes,
            committed_bytes: 0,
            max_len,
            len: 0,
            _owns: PhantomData,
        })
    }

    fn base(&self) -> NonNull<T> {
        self.base
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    /// Commits room for `additional` more elements in place.
    pub(crate) fn reserve(&mut self, additional: usize) -> io::Result<()> {
        let overflow =
            || io::Error::new(io::ErrorKind::OutOfMemory, "I/O column capacity exceeded");
        let want = self.len.checked_add(additional).ok_or_else(overflow)?;
        if want > self.max_len {
            return Err(overflow());
        }
        let layout = Layout::array::<T>(want).map_err(|_| overflow())?;
        let page = rustix::param::page_size();
        let committed = layout.size().checked_add(page - 1).ok_or_else(overflow)? / page * page;
        if committed <= self.committed_bytes {
            return Ok(());
        }
        // SAFETY: only pages inside the reserved mapping are made readable/writable in place.
        if unsafe {
            libc::mprotect(self.base.as_ptr().cast(), committed, libc::PROT_READ | libc::PROT_WRITE)
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        self.committed_bytes = committed;
        Ok(())
    }

    pub(crate) fn push(&mut self, value: T) -> io::Result<()> {
        self.reserve(1)?;
        // SAFETY: `reserve` committed the slot at `len`, inside the region.
        unsafe { self.base().as_ptr().add(self.len).write(value) };
        self.len += 1;
        Ok(())
    }

    /// Infallible like the slab insertion that already assigned this slot.
    #[track_caller]
    pub(crate) fn push_or_fail(&mut self, value: T) {
        if let Err(why) = self.push(value) {
            panic!("{why:?}");
        }
    }

    pub(crate) fn truncate(&mut self, len: usize) {
        while self.len > len {
            self.len -= 1;
            // SAFETY: the element at the old last index was initialized and is now outside `len`.
            unsafe { self.base().as_ptr().add(self.len).drop_in_place() };
        }
    }

    pub(crate) fn clear(&mut self) {
        self.truncate(0);
    }
}

impl<T: Copy> RegionVec<T> {
    pub(crate) fn extend_from_slice(&mut self, items: &[T]) -> io::Result<()> {
        self.reserve(items.len())?;
        // SAFETY: `reserve` committed `items.len()` slots past `len`; the source is a
        // separate borrow, so the ranges do not overlap.
        unsafe {
            self.base().as_ptr().add(self.len).copy_from_nonoverlapping(items.as_ptr(), items.len())
        };
        self.len += items.len();
        Ok(())
    }
}

impl<T> Deref for RegionVec<T> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` elements are initialized and committed.
        unsafe { core::slice::from_raw_parts(self.base().as_ptr(), self.len) }
    }
}

impl<T> DerefMut for RegionVec<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as in `deref`, borrowed uniquely.
        unsafe { core::slice::from_raw_parts_mut(self.base().as_ptr(), self.len) }
    }
}

impl<T> Drop for RegionVec<T> {
    fn drop(&mut self) {
        self.clear();
        // SAFETY: the mapping is exclusively owned and no initialized elements remain.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.mapped_bytes) };
    }
}
