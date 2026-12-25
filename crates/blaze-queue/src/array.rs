//! The bounded ring: `cap` slots, each with a stamp that says whose turn the slot is.
//!
//! The head and the tail are each an index into the ring and a lap, packed in one word (the
//! index in the low bits, below `one_lap`, the smallest power of two above `cap`). A slot
//! whose stamp equals the tail is free for that push; one whose stamp is the head plus one
//! holds the value that pop takes. A push stores `tail + 1` in its slot's stamp once the value
//! is written; a pop stores `head + one_lap`, the slot's turn on the next lap.
//!
//! A slot keeps its turn less its own index (wrapping), so slot `i`'s first turn, `i`, is kept
//! as 0 and a new ring is all zero bytes: it is allocated zeroed (`calloc`, fresh pages for a
//! large ring), and no page of it is touched until a value passes through it. A ring of 4,096
//! slots made at start and never used costs the address space, not 4,096 stamp writes and the
//! faults under them. [`Slot::turn`] and [`Slot::set_turn`] are the only reads and writes.

use alloc::{alloc::Global, boxed::Box};
use core::alloc::{Allocator, Layout};
use core::{
    cell::UnsafeCell,
    fmt,
    mem::MaybeUninit,
    ptr::NonNull,
};

use blaze_own::planted::{NoPlant, Planted};
use blaze_spin::SpinWait;

use crate::{
    QueuePlant, Snapshots,
    sync::{
        self,
        atomic::{self, AtomicUsize, Ordering},
    },
};

struct Slot<T> {
    /// The turn (the tail of the push that may write it, or that plus one once written) less
    /// the slot's index, wrapping: zero is slot `i`'s first turn, `i` (the module's doc).
    stamp: AtomicUsize,
    value: UnsafeCell<MaybeUninit<T>>,
}

impl<T> Slot<T> {
    /// The turn of this slot, the one at `index`.
    #[inline(always)]
    fn turn(&self, index: usize, order: Ordering) -> usize {
        self.stamp.load(order).wrapping_add(index)
    }

    /// Sets the turn of this slot, the one at `index`.
    #[inline(always)]
    fn set_turn(&self, index: usize, turn: usize, order: Ordering) {
        self.stamp.store(turn.wrapping_sub(index), order);
    }
}

// Keep independently written head and tail on separate pairs of cache lines.
#[repr(align(128))]
struct Cursor {
    index: AtomicUsize,
    snapshots: Snapshots,
}

impl Cursor {
    fn new() -> Self {
        Self { index: AtomicUsize::new(0), snapshots: Snapshots::new() }
    }
}

/// A bounded queue of `T` that any number of threads push to and pop from.
pub struct ArrayQueue<T> {
    head: Cursor,
    tail: Cursor,
    buffer: Box<[Slot<T>]>,
    cap: usize,
    one_lap: usize,
}

// SAFETY: a successful cursor CAS selects one writer or reader. Release/acquire
// stamps transfer exclusive payload access between them, so only T: Send is
// needed. The owning box is only freed after exclusive access to the queue.
unsafe impl<T: Send> Sync for ArrayQueue<T> {}

/// A capacity determined by input can be invalid or too large for the heap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingError {
    CapacityOverflow { capacity: usize },
    AllocationFailed { capacity: usize },
}

impl<T> ArrayQueue<T> {
    /// A ring of `cap` slots from the global heap.
    ///
    /// # Panics
    ///
    /// When `cap` is 0, or the heap refuses the ring.
    pub fn new(cap: usize) -> ArrayQueue<T> {
        match ArrayQueue::try_new(cap) {
            Ok(queue) => queue,
            Err(failure) => panic!("blaze_queue: {failure:?}"),
        }
    }

    /// A ring of `cap` slots, returning any layout overflow or allocation refusal.
    ///
    /// # Panics
    ///
    /// When `cap` is 0.
    pub fn try_new(cap: usize) -> Result<ArrayQueue<T>, RingError> {
        assert!(cap > 0, "an ArrayQueue of no slots");
        // A valid layout of nonzero-sized slots bounds cap by isize::MAX, so both
        // the increment and rounding up to a power of two fit in usize.
        let buffer = Self::slots(cap)?;
        let one_lap = (cap + 1).next_power_of_two();
        Ok(ArrayQueue {
            head: Cursor::new(),
            tail: Cursor::new(),
            buffer,
            cap,
            one_lap,
        })
    }

    /// `cap` slots each at its first turn: zeroed allocation avoids touching unused pages.
    fn slots(cap: usize) -> Result<Box<[Slot<T>]>, RingError> {
        let Ok(layout) = Layout::array::<Slot<T>>(cap) else {
            return Err(RingError::CapacityOverflow { capacity: cap });
        };
        // A slot holds an `AtomicUsize`, so the layout has a size (`cap > 0`).
        let Ok(block) = Global.allocate_zeroed(layout) else {
            return Err(RingError::AllocationFailed { capacity: cap });
        };
        let first: NonNull<Slot<T>> = block.cast();
        // Under the model checker the atomics are not plain bytes: each is made in place.
        #[cfg(blaze_check)]
        for at in 0..cap {
            // SAFETY: the fresh array is aligned for Slot<T> even for over-aligned
            // ZSTs. Each index below cap is initialized once before publication.
            unsafe {
                first.add(at).write(Slot {
                    stamp: AtomicUsize::new(0),
                    value: UnsafeCell::new(MaybeUninit::uninit()),
                });
            }
        }
        // SAFETY: the block is from the global allocator for `Layout::array::<Slot<T>>(cap)`, which is the
        // layout of the slice of `cap` slots; each slot is valid: outside the model a slot of
        // zero bytes is one (its stamp an `AtomicUsize`, any bits one, 0 being slot `i`'s
        // first turn less `i`; its value a `MaybeUninit`, any bytes), and under it each was
        // written above. Nothing else owns the block.
        Ok(unsafe { Box::from_raw(core::ptr::slice_from_raw_parts_mut(first.as_ptr(), cap)) })
    }

    /// Pushes `value`, or hands it back when the ring is full.
    pub fn push(&self, value: T) -> Result<(), T> {
        self.push_with(value, NoPlant)
    }

    /// [`ArrayQueue::push`] with a plant (`NoPlant` outside the model tests).
    pub(crate) fn push_with(&self, value: T, plant: impl Planted<QueuePlant>) -> Result<(), T> {
        loop {
            let mut pin = self.tail.snapshots.pin();
            let tail = self.tail.index.load(Ordering::Relaxed);
            let index = tail & (self.one_lap - 1);
            let lap = tail & !(self.one_lap - 1);
            let next =
                if index + 1 < self.cap { tail + 1 } else { lap.wrapping_add(self.one_lap) };
            let Some(slot) = self.buffer.get(index) else { return Err(value) };
            let stamp = slot.turn(index, Ordering::Acquire);
            if tail == stamp {
                // Drain stale stamp observations before repeating a tail value.
                if next == 0 && !pin.try_close() {
                    continue;
                }
                match self.tail.index.compare_exchange_weak(
                    tail,
                    next,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        let at = slot.value.get();
                        sync::wrote(at);
                        // SAFETY: the CAS won this turn. Acquire observed the initial
                        // stamp or the previous pop's release. Only this push writes
                        // through the cell before publishing the initialized value.
                        unsafe { at.write(MaybeUninit::new(value)) };
                        let publish = if plant.has(QueuePlant::RelaxedPublish) {
                            Ordering::Relaxed
                        } else {
                            Ordering::Release
                        };
                        slot.set_turn(index, tail + 1, publish);
                        return Ok(());
                    }
                    Err(_) => continue,
                }
            } else if stamp.wrapping_add(self.one_lap) == tail + 1 {
                // The slot holds last lap's value: full, unless a pop has moved the head.
                atomic::fence(Ordering::SeqCst);
                let head = self.head.index.load(Ordering::Relaxed);
                if head.wrapping_add(self.one_lap) == tail {
                    if self.tail.index.load(Ordering::SeqCst) == tail {
                        return Err(value);
                    }
                    continue;
                }
                // A pop has taken the head and not yet freed the slot: wait for a change
                // before looking again, as a retry at once would spin with no back-off.
                drop(pin);
                SpinWait::until("a slot of an ArrayQueue a pop is freeing", || {
                    slot.turn(index, Ordering::Acquire) != stamp
                        || self.tail.index.load(Ordering::Relaxed) != tail
                        || self.head.index.load(Ordering::Relaxed) != head
                });
            } else {
                // Another push or pop is mid-way through the slot.
                drop(pin);
                SpinWait::until("a slot of an ArrayQueue another thread is writing", || {
                    slot.turn(index, Ordering::Acquire) != stamp
                        || self.tail.index.load(Ordering::Relaxed) != tail
                });
            }
        }
    }

    /// Pops the oldest value, or `None` when the ring is empty.
    pub fn pop(&self) -> Option<T> {
        loop {
            let mut pin = self.head.snapshots.pin();
            let head = self.head.index.load(Ordering::Relaxed);
            let index = head & (self.one_lap - 1);
            let lap = head & !(self.one_lap - 1);
            let slot = self.buffer.get(index)?;
            let stamp = slot.turn(index, Ordering::Acquire);
            if head + 1 == stamp {
                let next =
                    if index + 1 < self.cap { head + 1 } else { lap.wrapping_add(self.one_lap) };
                // Drain stale stamp observations before repeating a head value.
                if next == 0 && !pin.try_close() {
                    continue;
                }
                match self.head.index.compare_exchange_weak(
                    head,
                    next,
                    Ordering::SeqCst,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => {
                        let at = slot.value.get();
                        sync::read(at);
                        // SAFETY: the head is this pop's, and the stamp (read with acquire
                        // after the push's release) says the slot holds a written value no
                        // other pop takes.
                        let value = unsafe { at.read().assume_init() };
                        slot.set_turn(index, head.wrapping_add(self.one_lap), Ordering::Release);
                        return Some(value);
                    }
                    Err(_) => continue,
                }
            } else if stamp == head {
                // The slot waits for this lap's push: empty, unless a push has moved the tail.
                atomic::fence(Ordering::SeqCst);
                let tail = self.tail.index.load(Ordering::Relaxed);
                if tail == head {
                    if self.head.index.load(Ordering::SeqCst) == head {
                        return None;
                    }
                    continue;
                }
                // A push has taken the tail and not yet filled the slot: wait for a change
                // before looking again, as a retry at once would spin with no back-off.
                drop(pin);
                SpinWait::until("a slot of an ArrayQueue a push is filling", || {
                    slot.turn(index, Ordering::Acquire) != stamp
                        || self.head.index.load(Ordering::Relaxed) != head
                        || self.tail.index.load(Ordering::Relaxed) != tail
                });
            } else {
                drop(pin);
                SpinWait::until("a slot of an ArrayQueue another thread is writing", || {
                    slot.turn(index, Ordering::Acquire) != stamp
                        || self.head.index.load(Ordering::Relaxed) != head
                });
            }
        }
    }

    #[inline]
    #[blaze::max_complexity(O(1))]
    pub fn capacity(&self) -> usize {
        self.cap
    }

    #[inline]
    #[blaze::max_complexity(O(1))]
    pub fn is_empty(&self) -> bool {
        let _pin = self.head.snapshots.pin();
        let head = self.head.index.load(Ordering::SeqCst);
        let tail = self.tail.index.load(Ordering::SeqCst);
        // A pop between the reads proves the ring was nonempty, even if the tail wrapped.
        tail == head && self.head.index.load(Ordering::SeqCst) == head
    }

    #[inline]
    #[blaze::max_complexity(O(1))]
    pub fn is_full(&self) -> bool {
        let _pin = self.tail.snapshots.pin();
        let tail = self.tail.index.load(Ordering::SeqCst);
        let head = self.head.index.load(Ordering::SeqCst);
        head.wrapping_add(self.one_lap) == tail && self.tail.index.load(Ordering::SeqCst) == tail
    }

    /// The values in the ring at one moment: a tail read twice the same around a head.
    pub fn len(&self) -> usize {
        let mut spin = SpinWait::new();
        loop {
            let pin = self.tail.snapshots.pin();
            let tail = self.tail.index.load(Ordering::SeqCst);
            let head = self.head.index.load(Ordering::SeqCst);
            if self.tail.index.load(Ordering::SeqCst) == tail {
                let first = head & (self.one_lap - 1);
                let last = tail & (self.one_lap - 1);
                return if first < last {
                    last - first
                } else if first > last {
                    self.cap - first + last
                } else if tail == head {
                    0
                } else {
                    self.cap
                };
            }
            // The tail moved between the two looks: back off before the next.
            drop(pin);
            spin.relax();
        }
    }
}

impl<T> Drop for ArrayQueue<T> {
    fn drop(&mut self) {
        // Under `&mut self`, if `T` needs no drop (and not under the model checker which tracks
        // slot reads), skip the O(N) drop loop and 3 `SeqCst` loads in `self.len()` completely.
        #[cfg(not(blaze_check))]
        if !core::mem::needs_drop::<T>() {
            return;
        }
        let head = self.head.index.load(Ordering::Relaxed);
        let first = head & (self.one_lap - 1);
        let live = self.len();
        // The head advances only to the next slot or back to zero at cap.
        // Thus first < cap == buffer.len(), including on counter rollover.
        let (before, after) = self.buffer.split_at_mut(first);
        let mut remaining = after.iter_mut().chain(before.iter_mut()).take(live);
        crate::drain_on_unwind(|| {
            for slot in remaining.by_ref() {
                let value = slot.value.get_mut();
                sync::read(value);
                // SAFETY: The ring is exclusive and each live slot occurs once. The iterator
                // advances before drop, so a panic cannot revisit this slot.
                unsafe { value.assume_init_drop() };
            }
        });
    }
}

impl<T> fmt::Debug for ArrayQueue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArrayQueue").field("len", &self.len()).field("cap", &self.cap).finish()
    }
}

/// The values of an [`ArrayQueue`] taken by value, in order.
pub struct IntoIter<T>(ArrayQueue<T>);

impl<T> IntoIterator for ArrayQueue<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;

    fn into_iter(self) -> IntoIter<T> {
        IntoIter(self)
    }
}

impl<T> Iterator for IntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        self.0.pop()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.0.len();
        (len, Some(len))
    }
}

impl<T> ExactSizeIterator for IntoIter<T> {}

impl<T> fmt::Debug for IntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("IntoIter").field(&self.0).finish()
    }
}

#[cfg(all(test, not(blaze_check)))]
#[test]
fn ring_reuses_slots_across_counter_rollover() -> Result<(), RingError> {
    let queue = ArrayQueue::try_new(3)?;
    let lap = 0usize.wrapping_sub(queue.one_lap);
    queue.head.index.store(lap, Ordering::Relaxed);
    queue.tail.index.store(lap, Ordering::Relaxed);
    for (i, slot) in queue.buffer.iter().enumerate() {
        slot.set_turn(i, lap + i, Ordering::Relaxed);
    }
    for i in 0..3 {
        assert_eq!(queue.push(i), Ok(()));
    }
    assert!(queue.is_full());
    assert_eq!(queue.push(3), Err(3));
    assert_eq!(queue.pop(), Some(0));
    assert_eq!(queue.push(3), Ok(()));
    assert_eq!(queue.len(), 3);
    for i in 1..=3 {
        assert_eq!(queue.pop(), Some(i));
    }
    assert!(queue.is_empty());
    Ok(())
}
