//! Group and slab primitives shared by the allocator-free capability, frame, and
//! unmanaged maps. Allocator-carrying maps use `hashbrown::HashTable` instead.

use core::{
    alloc::{Allocator, Layout},
    mem,
    ptr::{self, NonNull},
};

use blaze_own::AllocFailure;
use blaze_swiss::{At, Ctrl, DEAD, EMPTY, Slots, live_tag, vacant};

/// Slots per group: one control word holds eight tags.
pub(crate) const SLOTS: usize = 8;
type Word = Ctrl<SLOTS>;

/// The values a table of `groups` groups holds before it is made again.
#[inline]
pub(crate) fn limit(groups: usize) -> usize {
    match checked_limit(groups) {
        Some(room) => room,
        None => fail(AllocFailure::CapacityOverflow { what: WHAT, len: groups, additional: 0 }),
    }
}

#[inline]
fn checked_limit(groups: usize) -> Option<usize> {
    groups.checked_mul(SLOTS - 1)
}

pub(crate) const WHAT: &str = "blaze_hash table";

#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn fail(failure: AllocFailure) -> ! {
    panic!("blaze_hash: {failure}")
}

#[inline]
pub(crate) fn groups_needed(count: usize, width: usize) -> usize {
    count / width + usize::from(count % width != 0)
}

pub(crate) fn groups_for(capacity: usize) -> Result<usize, AllocFailure> {
    if capacity == 0 {
        return Ok(0);
    }
    let overflow = AllocFailure::CapacityOverflow { what: WHAT, len: 0, additional: capacity };
    groups_needed(capacity, SLOTS - 1).checked_next_power_of_two()
        .filter(|groups| *groups <= usize::MAX / SLOTS)
        .ok_or(overflow)
}

pub(crate) fn layout_for<T>(
    layout: Result<T, core::alloc::LayoutError>,
    overflow: AllocFailure,
) -> Result<T, AllocFailure> {
    match layout {
        Ok(value) => Ok(value),
        Err(_) => Err(overflow),
    }
}

pub(crate) fn layout<T>(groups: usize) -> Result<(Layout, usize), AllocFailure> {
    let overflow = AllocFailure::CapacityOverflow { what: WHAT, len: groups, additional: 0 };
    let words = layout_for(Layout::array::<u64>(groups), overflow)?;
    let slots = groups.checked_mul(SLOTS).ok_or(overflow)?;
    let slots = layout_for(Layout::array::<T>(slots), overflow)?;
    layout_for(words.extend(slots), overflow)
}

/// # Safety
/// If `groups` is nonzero, `ctrl` must be a live allocation from `allocate::<T, A>`
/// in `alloc`, with no initialized values left to drop.
pub(crate) unsafe fn deallocate<T, A: Allocator>(ctrl: NonNull<u64>, groups: usize, alloc: &A) {
    if groups != 0 {
        let (layout, _) = match layout::<T>(groups) {
            Ok(parts) => parts,
            Err(failure) => fail(failure),
        };
        // SAFETY: the caller supplies the original live block and allocator.
        unsafe { alloc.deallocate(ctrl.cast(), layout) };
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Parts<T> {
    pub(crate) ctrl: NonNull<u64>,
    pub(crate) slots: NonNull<T>,
    pub(crate) groups: usize,
}

#[inline]
pub(crate) fn removal(word: Word) -> (u8, bool) {
    if word.empty().any() { (EMPTY, true) } else { (DEAD, false) }
}

#[inline]
pub(crate) fn growth_plan(
    items: usize,
    growth_left: usize,
    groups: usize,
    additional: usize,
) -> Result<Option<usize>, AllocFailure> {
    if additional <= growth_left {
        return Ok(None);
    }
    let overflow = AllocFailure::CapacityOverflow { what: WHAT, len: items, additional };
    let wanted = items.checked_add(additional).ok_or(overflow)?;
    let full = checked_limit(groups).ok_or(overflow)?;
    if wanted <= full / 2 {
        return Ok(Some(full));
    }
    Ok(Some(wanted.max(full.checked_add(1).ok_or(overflow)?)))
}

/// # Safety
/// `table` is exclusively held and `at` identifies an empty in-bounds slot
/// whose control word is current.
#[inline]
pub(crate) unsafe fn fill<T>(table: Parts<T>, at: At<SLOTS>, hash: u64, value: T) {
    // SAFETY: the caller guarantees this aligned slot is empty and in bounds.
    unsafe { table.slots.as_ptr().add(at.index()).write(value) };
    // SAFETY: the caller guarantees this control word is current and exclusive.
    unsafe { *table.ctrl.as_ptr().add(at.group) = at.tagged(live_tag(hash)).0 };
}

/// # Safety
/// `from` owns `items` live values; `to` is a disjoint, empty allocation
/// with enough room. On unwind the caller keeps `from` and discards `to`.
pub(crate) unsafe fn rehash<T>(
    from: Parts<T>,
    items: usize,
    to: Parts<T>,
    mut hash_of: impl FnMut(&T) -> u64,
) -> usize {
    let mut live = Live::over(from.ctrl, from.groups, items);
    let mut moved = 0;
    while let Some(index) = live.next_in(from.ctrl, from.groups) {
        let value = from.slots.as_ptr().wrapping_add(index);
        // SAFETY: the live walk selected an initialized source slot.
        let hash = hash_of(unsafe { &*value });
        let at = vacant(hash, to.groups, |group| {
            // SAFETY: vacant only visits in-bounds, initialized control words.
            Ctrl::<SLOTS>(unsafe { *to.ctrl.as_ptr().add(group) })
        });
        // SAFETY: the destination is empty, aligned, in bounds, and disjoint.
        unsafe { ptr::copy_nonoverlapping(value, to.slots.as_ptr().add(at.index()), 1) };
        // SAFETY: vacant returned this exclusive in-bounds control word.
        unsafe { *to.ctrl.as_ptr().add(at.group) = at.tagged(live_tag(hash)).0 };
        moved += 1;
    }
    moved
}

/// Resume a destructive walk on unwind. Advance before each user destructor.
#[inline]
pub(crate) fn finish_on_unwind<C>(cursor: C, drain: impl Fn(&mut C)) {
    let mut remaining = crate::DropGuard::new(cursor, |mut rest| drain(&mut rest));
    drain(&mut *remaining);
    let _ = crate::DropGuard::dismiss(remaining);
}

/// Allocate `groups` control words followed by slots, all controls empty.
pub(crate) fn allocate<T, A: Allocator>(
    alloc: &A,
    groups: usize,
) -> Result<(NonNull<u64>, NonNull<T>), AllocFailure> {
    let (layout, offset) = layout::<T>(groups)?;
    let block = alloc.allocate(layout).map_err(|core::alloc::AllocError|
        AllocFailure::Refused { what: WHAT, layout })?;
    let ctrl: NonNull<u64> = block.cast();
    // SAFETY: the block holds `groups` aligned control words.
    unsafe { ctrl.as_ptr().write_bytes(0, groups) };
    // SAFETY: Layout::extend aligned the offset for T within the allocated block.
    let slots = unsafe {
        NonNull::new_unchecked(block.cast::<u8>().as_ptr().add(offset).cast::<T>())
    };
    Ok((ctrl, slots))
}

/// A walk of a table's live slots, by index.
#[derive(Clone)]
pub(crate) struct Live {
    group: usize,
    slots: Slots,
    left: usize,
}

impl Live {
    #[inline]
    pub(crate) fn over(ctrl: NonNull<u64>, groups: usize, items: usize) -> Live {
        let slots = if groups == 0 {
            Ctrl::<SLOTS>(0).live()
        } else {
            // SAFETY: the caller supplies `groups` initialized control words.
            Ctrl::<SLOTS>(unsafe { *ctrl.as_ptr() }).live()
        };
        Live { group: 0, slots, left: items }
    }

    #[inline]
    pub(crate) fn left(&self) -> usize {
        self.left
    }

    #[inline]
    pub(crate) fn next_in(&mut self, ctrl: NonNull<u64>, groups: usize) -> Option<usize> {
        loop {
            if self.left == 0 {
                return None;
            }
            if let Some(slot) = self.slots.next() {
                self.left -= 1;
                return Some(self.group * SLOTS + slot);
            }
            self.group += 1;
            assert!(self.group < groups, "a table walk past its last group");
            // SAFETY: `left > 0` guarantees a live group ahead and thus this bound.
            self.slots = Ctrl::<SLOTS>(unsafe { *ctrl.as_ptr().add(self.group) }).live();
        }
    }

    /// # Safety
    /// This walk exclusively owns the remaining initialized slots of `parts`.
    #[inline]
    pub(crate) unsafe fn drop_remaining<T>(self, parts: Parts<T>) {
        if mem::needs_drop::<T>() {
            finish_on_unwind(self, |live| {
                while let Some(index) = live.next_in(parts.ctrl, parts.groups) {
                    // SAFETY: next_in advanced past this initialized slot before drop.
                    unsafe { parts.slots.as_ptr().add(index).drop_in_place() };
                }
            });
        }
    }
}
