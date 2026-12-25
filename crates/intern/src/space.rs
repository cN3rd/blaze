//! The reserved region every interner of the process keeps its values and ID columns in
//! (docs/plan/design/memory.md, "tables, interners and columns"): 64 GiB of address space
//! reserved on first use, committed as it fills, never moved, reused or freed, its pages
//! counted under [`Tag::Intern`] and backed by huge pages where the kernel offers them.
//!
//! Space is claimed with [`Region::ensure`] before each bounded cursor update: a shard's bump
//! allocator claims a chunk at a time (2 MiB once warm). The kernel hands out committed
//! pages zeroed and no byte is claimed twice.
//!
//! Cost: an uncontended claim is one CAS, an acquire load of the committed length and, a quarter of
//! growth at a time, a commit system call.
//!
//! One of `intern`'s two unsafe modules (the other is [`crate::typed`]), with a safe API:
//!
//! - `place` is `Box::leak` into the region, without the global allocator.
//! - [`Slots`] reads committed region words as atomic pointers in place: the safe version is
//!   a `Vec` behind a lock, as an ID column grows while others read it.

use core::{
    alloc::Layout,
    marker::PhantomData,
    ptr::NonNull,
    sync::atomic::{AtomicUsize, Ordering},
};
use std::sync::OnceLock;

use blaze_mem::{Region, Tag};

use crate::sync::atomic::AtomicPtr;

/// Address space for every interned value and probe table of the process.
#[cfg(target_pointer_width = "64")]
pub(crate) const RESERVED: usize = 64 << 30;

/// The same on a 32-bit target (wasm32), where a reservation is memory taken whole and the
/// whole address space is 4 GB: a budget of 512 MiB (`64 << 30` would wrap to 0 there).
#[cfg(not(target_pointer_width = "64"))]
pub(crate) const RESERVED: usize = 512 << 20;

/// The infallible interner cannot issue a partial record or reuse an ID. When a
/// required layout or index cannot be represented, preserve the cause and stop.
#[cold]
#[track_caller]
pub(crate) fn capacity_exhausted(cause: impl core::fmt::Display) -> ! {
    panic!("intern: {cause}")
}

/// A record length or column index fits in a word on both 32- and 64-bit hosts.
#[inline]
pub(crate) fn index(value: u32) -> usize {
    usize::try_from(value).unwrap_or_else(|error| capacity_exhausted(error))
}

/// Every claim starts and ends on a 128-byte cache-line pair (Apple Silicon L1 line and x86
/// spatial prefetcher pair), so two shards' chunks or tables never false-share a cache line.
pub(crate) const LINE: usize = 128;

/// Cache-line-isolated bump cursor so writers never invalidate `Space::region`.
#[repr(align(128))]
struct PaddedCursor(AtomicUsize);

impl PaddedCursor {
    /// Reserve a disjoint range. A failed claim must never wrap the cursor back into live data.
    fn try_claim(&self, base: usize, layout: Layout, ensure: impl Fn(usize)) -> Option<usize> {
        // Both alignments are powers of two. Round the absolute address because
        // the requested alignment can exceed the region's base alignment.
        let size = layout.size().max(1).checked_add(LINE - 1)? & !(LINE - 1);
        let align = layout.align().max(LINE);
        let mut start = self.0.load(Ordering::Relaxed);
        loop {
            let address = base.checked_add(start)?.checked_add(align - 1)? & !(align - 1);
            let at = address - base;
            let end = at.checked_add(size)?;
            if end > RESERVED {
                return None;
            }
            // Region permits overlapping commits. A failed commit must not consume
            // the range, and a lost CAS must ensure the new end before retrying.
            ensure(end);
            // Only uniqueness is needed here. The tables publish initialized values separately.
            match self.0.compare_exchange_weak(start, end, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return Some(at),
                Err(actual) => start = actual,
            }
        }
    }
}

struct Space {
    region: Region,
    /// Bytes from the region's base claimed so far.
    cursor: PaddedCursor,
}

fn space() -> &'static Space {
    static SPACE: OnceLock<Space> = OnceLock::new();
    SPACE.get_or_init(|| Space {
        region: Region::reserve_huge(RESERVED, Tag::Intern)
            .unwrap_or_else(|error| capacity_exhausted(error)),
        cursor: PaddedCursor(AtomicUsize::new(0)),
    })
}

/// `layout.size()` fresh bytes (at least one) aligned to `layout.align()`, all zero, never freed,
/// as their offset from the region's base. Stops on exhaustion or a kernel commit error.
#[track_caller]
pub(crate) fn claim_offset(layout: Layout) -> usize {
    let space = space();
    let base = space.region.base().as_ptr().addr();
    let ensure = |end| {
        if let Err(error) = space.region.ensure(end) {
            capacity_exhausted(error);
        }
    };
    let Some(at) = space.cursor.try_claim(base, layout, ensure) else {
        capacity_exhausted(format_args!("{layout:?} exceeds remaining space in {RESERVED} bytes"));
    };
    at
}

/// The address `offset` bytes into the region: of a claim, or inside one.
#[inline]
pub(crate) fn at(offset: usize) -> NonNull<u8> {
    space().region.at(offset)
}

/// [`claim_offset`]'s bytes, as their address.
#[track_caller]
pub(crate) fn claim(layout: Layout) -> NonNull<u8> {
    at(claim_offset(layout))
}

/// `value` moved into fresh claimed space, never dropped or freed: `Box::leak` without the
/// global allocator.
#[cfg(not(blaze_check))]
pub(crate) fn place<T>(value: T) -> &'static T {
    let at = claim(Layout::new::<T>()).cast::<T>();
    // SAFETY: `at` is committed, aligned for `T`, room for one, claimed by this call alone and
    // never freed, so nothing else reads or writes it; it holds no value to drop.
    unsafe { at.write(value) };
    // SAFETY: `at` was initialized just above and is never written, moved or freed again, so a
    // shared reference to it is good for `'static`. Without the write it would read zeroes as a
    // `T`.
    unsafe { at.as_ref() }
}

/// A column of atomic pointers indexed from 0, every slot null until set, over a region reserved
/// for every `u32` index (32 GiB of address space, committed as slots are set, counted under
/// [`Tag::Intern`], on huge pages past its first 2 MiB): what [`crate::typed::Records`] maps a
/// made ID to its record with.
#[cfg(not(blaze_check))]
pub(crate) struct Slots<T> {
    slots: Region,
    _of: PhantomData<fn() -> T>,
}

#[cfg(not(blaze_check))]
const SLOT: usize = size_of::<AtomicPtr<()>>();

/// The slots a column reserves: one for every `u32` index.
#[cfg(all(not(blaze_check), target_pointer_width = "64"))]
const SLOTS: usize = (1usize << u32::BITS) - 1;

/// On a 32-bit target, where every `u32` index would be 16 GiB taken whole: 2^22 (16 MiB) a
/// column, a budget; an index past it stops [`Slots::ensure`] before byte offset arithmetic.
#[cfg(all(not(blaze_check), not(target_pointer_width = "64")))]
const SLOTS: usize = 1 << 22;

#[cfg(not(blaze_check))]
impl<T> Slots<T> {
    pub(crate) fn new() -> Slots<T> {
        Slots {
            slots: Region::reserve_huge(SLOTS * SLOT, Tag::Intern)
                .unwrap_or_else(|error| capacity_exhausted(error)),
            _of: PhantomData,
        }
    }

    /// Slot `index`, `None` when it was never committed (so never set).
    #[inline]
    pub(crate) fn get(&self, index: usize) -> Option<&AtomicPtr<T>> {
        if index >= SLOTS || index >= self.slots.committed() / SLOT {
            return None;
        }
        Some(self.word(index))
    }

    /// Slot `index`, committed first. SLOTS * SLOT fits on each target.
    pub(crate) fn ensure(&self, index: usize) -> &AtomicPtr<T> {
        if index >= SLOTS {
            capacity_exhausted(format_args!("slot {index} exceeds column capacity {SLOTS}"));
        }
        if let Err(error) = self.slots.ensure((index + 1) * SLOT) {
            capacity_exhausted(error);
        }
        self.word(index)
    }

    /// Slot `index`, which the caller saw committed.
    fn word(&self, index: usize) -> &AtomicPtr<T> {
        let at = self.slots.at(index * SLOT).cast::<AtomicPtr<T>>();
        // SAFETY: the slot is committed (`get` checks the committed length, `ensure` commits it
        // or stops), so inside the reservation, and aligned (a page-aligned base plus a multiple
        // of the atomic pointer's size); pages start zeroed and stay committed while the region
        // lives, and zero bytes are a null `AtomicPtr` (the representation of a null pointer). The reference lives as long as
        // `self`. An uncommitted slot would fault.
        unsafe { at.as_ref() }
    }
}

/// The model checker's atomics are not plain words, so a model build keeps the column in levels
/// of doubling size, each made on first use: level `k` holds indices `2^k - 1 .. 2^(k+1) - 1`.
#[cfg(blaze_check)]
pub(crate) struct Slots<T> {
    levels: [crate::sync::OnceLock<Box<[AtomicPtr<T>]>>; 32],
}

#[cfg(blaze_check)]
impl<T> Slots<T> {
    pub(crate) fn new() -> Slots<T> {
        Slots { levels: core::array::from_fn(|_| crate::sync::OnceLock::new()) }
    }

    fn level(index: usize) -> Option<(usize, usize)> {
        let one_based = index.checked_add(1)?;
        let level = self::index(one_based.ilog2());
        Some((level, one_based - (1 << level)))
    }

    pub(crate) fn get(&self, index: usize) -> Option<&AtomicPtr<T>> {
        let (level, at) = Self::level(index)?;
        self.levels.get(level)?.get()?.get(at)
    }

    pub(crate) fn ensure(&self, index: usize) -> &AtomicPtr<T> {
        let Some((level, at)) = Self::level(index) else {
            capacity_exhausted("symbol index overflow");
        };
        let Some(cell) = self.levels.get(level) else {
            capacity_exhausted("symbol column level overflow");
        };
        let count = 1usize << level;
        if let Err(error) = Layout::array::<AtomicPtr<T>>(count) {
            capacity_exhausted(error);
        }
        // alloc: the model checker's build only, once a doubling of the column
        let slots = cell.get_or_init(|| {
            (0..count).map(|_| AtomicPtr::new(core::ptr::null_mut())).collect()
        });
        slots.get(at).unwrap_or_else(|| capacity_exhausted("symbol column offset overflow"))
    }
}

#[cfg(all(test, not(blaze_check)))]
mod tests {
    use super::*;

    #[test]
    fn rejected_claims_leave_the_last_line_available() {
        let cursor = PaddedCursor(AtomicUsize::new(RESERVED - LINE));
        let base = 4096;
        for layout in [
            Layout::from_size_align(0, 4096).unwrap(),
            Layout::from_size_align(usize::try_from(isize::MAX).unwrap(), 1).unwrap(),
        ] {
            assert_eq!(cursor.try_claim(base, layout, |_| panic!("invalid claim")), None);
        }
        assert_eq!(cursor.try_claim(base, Layout::new::<()>(), |_| {}), Some(RESERVED - LINE));
        assert_eq!(cursor.try_claim(base, Layout::new::<u8>(), |_| {}), None);
        assert_eq!(cursor.0.load(Ordering::Relaxed), RESERVED);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn failed_commit_preserves_the_claim_and_retries_cover_the_new_end() {
        let cursor = PaddedCursor(AtomicUsize::new(0));
        let layout = Layout::new::<u8>();
        let failed = std::panic::catch_unwind(|| {
            cursor.try_claim(4096, layout, |_| panic!("commit failed"))
        });
        assert!(failed.is_err());
        assert_eq!(cursor.0.load(Ordering::Relaxed), 0);

        // Another shard wins the first range while this shard is committing it.
        let committed = core::cell::Cell::new(0);
        let at = cursor.try_claim(4096, layout, |end| {
            if committed.replace(end) == 0 {
                assert_eq!(cursor.try_claim(4096, layout, |_| {}), Some(0));
            }
        });
        assert_eq!(at, Some(LINE));
        assert_eq!(committed.get(), 2 * LINE);
    }

    #[test]
    fn large_indices_cannot_alias_committed_slots() {
        let slots = Slots::<u64>::new();
        let _ = slots.ensure(0);
        let alias = usize::MAX / SLOT + 1;
        for index in [SLOTS, alias, usize::MAX] {
            assert!(slots.get(index).is_none());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = slots.ensure(index);
            }));
            assert!(result.is_err());
        }
    }

    /// Claims from many threads at once never overlap, keep their alignment and read as zero.
    #[test]
    fn claims_are_disjoint_aligned_and_zero() {
        let taken: Vec<(usize, usize)> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8usize)
                .map(|worker| {
                    scope.spawn(move || {
                        (0..2_000usize)
                            .map(|n| {
                                let size = (n * 37 + worker) % 5_000;
                                let align = 1 << ((n + worker) % 13);
                                let at = claim(Layout::from_size_align(size, align).unwrap());
                                assert_eq!(at.as_ptr().addr() % align.max(LINE), 0);
                                // SAFETY: This claim owns size.max(1) initialized zero bytes
                                // exclusively, even for a zero-sized layout.
                                let bytes = unsafe {
                                    core::slice::from_raw_parts_mut(at.as_ptr(), size.max(1))
                                };
                                assert!(bytes.iter().all(|&byte| byte == 0), "fresh space is zero");
                                bytes.fill(0xa5);
                                (at.as_ptr().addr(), size.max(1))
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers.into_iter().flat_map(|it| it.join().unwrap()).collect()
        });
        let mut taken = taken;
        taken.sort_unstable();
        for pair in taken.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:?}");
        }
    }

    /// A claim's offset and address agree, and an offset inside it is the address inside it.
    #[test]
    fn offsets_are_addresses() {
        let offset = claim_offset(Layout::from_size_align(300, 8).unwrap());
        let base = at(offset).as_ptr().addr();
        assert_eq!(at(offset + 17).as_ptr().addr(), base + 17);
        assert_eq!(base % LINE, 0);
    }

    #[test]
    fn placed_value_reads_back() {
        let placed = place([7u64, 8, 9]);
        assert_eq!(*placed, [7, 8, 9]);
    }

    /// Slots read null until set, far apart and committed lazily.
    #[test]
    fn slots_commit_as_set() {
        let slots = Slots::<u64>::new();
        if let Some(slot) = slots.get(0) {
            assert!(slot.load(Ordering::Relaxed).is_null());
        }
        let value = place(5u64);
        let far = 1 << 20;
        slots.ensure(far).store(NonNull::from(value).as_ptr(), Ordering::Release);
        assert_eq!(
            slots.get(far).unwrap().load(Ordering::Acquire),
            NonNull::from(value).as_ptr()
        );
        assert!(slots.get(far - 1).unwrap().load(Ordering::Acquire).is_null());
        assert!(slots.get(far * 64).is_none());
    }

    /// A warm claim allocates nothing from the global allocator.
    #[test]
    fn claims_allocate_nothing() {
        let _ = claim(Layout::new::<u64>());
        blaze_alloc_count::assert_at_most(0, "claiming interner space", || {
            for n in 1..10_000 {
                let _ = claim(Layout::from_size_align(n % 3_000, 8).unwrap());
            }
            place([7u64; 4]);
        });
    }
}
