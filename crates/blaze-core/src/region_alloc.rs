//! One fixed address per I/O column. Only the committed prefix grows, even while
//! the kernel holds pointers into earlier entries: a heap vector would move on growth
//! and leave the kernel reading freed memory.

use core::{alloc::Layout, marker::PhantomData, ops::{Deref, DerefMut}, ptr::NonNull};

use blaze_mem::{MemError, Region, Tag as MemTag};
use blaze_own::AllocFailure;

/// A vector whose elements live at the base of its own reserved region and never move.
pub(crate) struct RegionVec<T> {
    region: Region,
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
    pub(crate) fn for_array(max_len: usize, tag: MemTag) -> Result<Self, MemError> {
        // Zero-sized elements would bypass the byte limit.
        assert!(core::mem::size_of::<T>() != 0, "a region column of a zero-sized type holds nothing");
        assert!(core::mem::align_of::<T>() <= blaze_mem::page_size(), "a region column is page-aligned");
        let layout = Layout::array::<T>(max_len).map_err(|_| MemError::TooLarge {
            tag,
            what: "I/O column length",
            wanted: max_len,
        })?;
        Ok(Self { region: Region::reserve(layout.size(), tag)?, max_len, len: 0, _owns: PhantomData })
    }

    fn base(&self) -> NonNull<T> {
        self.region.base().cast()
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn as_ptr(&self) -> *const T {
        self.base().as_ptr()
    }

    /// Commits room for `additional` more elements in place.
    pub(crate) fn reserve(&mut self, additional: usize) -> Result<(), AllocFailure> {
        let what = core::any::type_name::<T>();
        let overflow = AllocFailure::CapacityOverflow { what, len: self.len, additional };
        let want = self.len.checked_add(additional).ok_or(overflow)?;
        if want > self.max_len {
            return Err(overflow);
        }
        let layout = Layout::array::<T>(want).map_err(|_| overflow)?;
        self.region.ensure(layout.size()).map_err(|_| AllocFailure::Refused { what, layout })
    }

    pub(crate) fn push(&mut self, value: T) -> Result<(), AllocFailure> {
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
    pub(crate) fn extend_from_slice(&mut self, items: &[T]) -> Result<(), AllocFailure> {
        self.reserve(items.len())?;
        // SAFETY: `reserve` committed `items.len()` slots past `len`; the source is a
        // separate borrow, so the ranges do not overlap.
        unsafe { self.base().as_ptr().add(self.len).copy_from_nonoverlapping(items.as_ptr(), items.len()) };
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
        // Region unmaps the reservation when it drops after this.
        self.clear();
    }
}
