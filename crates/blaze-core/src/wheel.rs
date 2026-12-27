//! A hierarchical timing wheel (Varghese and Lauck's, laid out as tokio's timer is): the timers
//! of a driver, keyed by a deadline in `u64` ticks (nanoseconds since the driver began).
//!
//! Eleven levels of 64 slots cover every `u64`: a timer sits at the level of the highest 6-bit
//! group in which its deadline differs from the wheel's time, in the slot that group names.
//! Inserting is a shift and a link, cancelling an unlink through its [`Handle`], and advancing
//! walks the occupied slots in deadline order through one bitmap per level, moving a higher
//! slot's timers down once time reaches it (each timer moves at most ten times). Timers of one
//! deadline fire in the order they were inserted.
//!
//! The timers sit in a generational slot map: a slot's list links are the keys of its timers, and
//! a [`Handle`] is one of them, so a handle to a timer that fired or was cancelled is detected
//! as stale when its slot is reused. Room grows as timers are inserted, up to [`MAX_TIMERS`].
//!
//! Cost: 32 bytes of links per timer beside its value, 11 KiB of slot heads,
//! and O(1) insert, cancel and step of an advance.

// #![blaze::sans_io]

use core::time::Duration;

use slotmap::{DefaultKey, Key as _, KeyData, SlotMap};
use std::io;

#[cfg(test)]
mod differential_tests;
#[cfg(test)]
mod reference;

const BITS: u32 = 6;
const SLOTS: usize = 1 << BITS;
/// 11 groups of 6 bits cover 64.
const LEVELS: usize = 11;
/// A timer's `slot` before it is placed.
const UNPLACED: u32 = u32::MAX;
/// The bits of no timer, which the slot map never issues.
const NONE: u64 = u64::MAX;

/// The most timers one wheel holds at once.
pub(crate) const MAX_TIMERS: u32 = 1 << 22;

/// A tick count for `duration`: nanoseconds, the last tick for one past what `u64` holds
/// (some 584 years).
pub(crate) fn ticks(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Names a timer in the wheel until it fires or is cancelled; a stale one names nothing, even
/// after its slot is reused.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Handle(u64);

/// A timer in the wheel: its deadline, its place and the links of its slot's list, in
/// insertion order.
pub(crate) struct Timer<T> {
    deadline: u64,
    prev: u64,
    next: u64,
    /// `level * SLOTS + slot`.
    slot: u32,
    value: T,
}

type Id = DefaultKey;

fn id_from_bits(bits: u64) -> Id {
    Id::from(KeyData::from_ffi(bits))
}

fn id_bits(id: Id) -> u64 {
    id.data().as_ffi()
}

#[derive(Clone, Copy)]
struct List {
    head: u64,
    tail: u64,
}

const EMPTY: List = List { head: NONE, tail: NONE };

pub(crate) struct Wheel<T> {
    /// Every timer due at or before this has fired.
    now: u64,
    /// Bit `slot` of level `level`: that slot's list is not empty.
    occupied: [u64; LEVELS],
    slots: Box<[List; LEVELS * SLOTS]>,
    /// Absent only after an initial allocation failure, until an insertion retries it.
    timers: Option<SlotMap<Id, Option<Timer<T>>>>,
    live: usize,
    /// The most timers it holds.
    max: u32,
    /// The soonest deadline, while known; recomputed after the timer that had it leaves.
    soonest: Option<u64>,
    last_error: Option<io::Error>,
}

impl<T> Default for Wheel<T> {
    fn default() -> Wheel<T> {
        Wheel::new()
    }
}

impl<T> Wheel<T> {
    /// A wheel of at most [`MAX_TIMERS`] timers.
    #[track_caller]
    pub(crate) fn new() -> Wheel<T> {
        match Self::try_new(MAX_TIMERS) {
            Ok(wheel) => wheel,
            Err(error) => Self::empty(MAX_TIMERS, Err(error)),
        }
    }

    /// A wheel of at most `max` timers, allocating storage as timers are added.
    pub(crate) fn try_new(max: u32) -> Result<Wheel<T>, io::Error> {
        let timers = SlotMap::new();
        Ok(Self::empty(max, Ok(timers)))
    }

    fn empty(max: u32, reservation: Result<SlotMap<Id, Option<Timer<T>>>, io::Error>) -> Self {
        let (timers, last_error) = match reservation {
            Ok(slab) => (Some(slab), None),
            Err(error) => (None, Some(error)),
        };
        Wheel {
            now: 0,
            occupied: [0; LEVELS],
            slots: Box::new([EMPTY; LEVELS * SLOTS]), // alloc: once per wheel, at setup
            timers,
            live: 0,
            max,
            soonest: None,
            last_error,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.live
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The number of slots reserved for timers, including free slots.
    pub(crate) fn slots(&self) -> usize {
        self.timers.as_ref().map_or(0, SlotMap::capacity)
    }

    /// The wheel's time: what the last [`Wheel::advance`] went to.
    pub(crate) fn now(&self) -> u64 {
        self.now
    }

    /// `value` due at `deadline`; one already passed is due at the next advance. On failure
    /// the value is dropped and the returned handle names no timer, even after slot reuse.
    /// Use [`Wheel::take_error`] for the last failure or [`Wheel::try_insert`] for each result.
    #[track_caller]
    pub(crate) fn insert(&mut self, deadline: u64, value: T) -> Handle {
        match self.try_insert(deadline, value) {
            Ok(handle) => handle,
            Err(error) => {
                self.last_error = Some(error);
                Handle(NONE)
            }
        }
    }

    /// Take the most recent reservation, insertion or cascade failure, if any.
    pub(crate) fn take_error(&mut self) -> Option<io::Error> {
        self.last_error.take()
    }

    /// As [`Wheel::insert`], or the error naming the subsystem when the wheel is full.
    pub(crate) fn try_insert(&mut self, deadline: u64, value: T) -> Result<Handle, io::Error> {
        let deadline = deadline.max(self.now);
        if self.live >= self.max as usize {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                format!("a timer wheel's timer count exceeds {}", self.max),
            ));
        }
        let timers = match self.timers {
            Some(ref mut timers) => timers,
            None => self.timers.insert(SlotMap::new()),
        };
        timers.try_reserve(1).map_err(io::Error::other)?;
        let id =
            timers.insert(Some(Timer { deadline, prev: NONE, next: NONE, slot: UNPLACED, value }));
        self.live += 1;
        if let Err(error) = self.place(id) {
            drop(self.take_timer(id));
            return Err(error);
        }
        self.soonest = match (self.len(), self.soonest) {
            (1, _) => Some(deadline),
            (_, Some(soonest)) => Some(soonest.min(deadline)),
            (_, None) => None,
        };
        Ok(Handle(id_bits(id)))
    }

    /// The timer's deadline, while it is in the wheel.
    pub(crate) fn deadline(&self, handle: Handle) -> Option<u64> {
        self.timers.as_ref()?.get(id_from_bits(handle.0))?.as_ref().map(|timer| timer.deadline)
    }

    pub(crate) fn get_mut(&mut self, handle: Handle) -> Option<&mut T> {
        self.timers
            .as_mut()?
            .get_mut(id_from_bits(handle.0))?
            .as_mut()
            .map(|timer| &mut timer.value)
    }

    /// The timer taken out before it fires; `None` once it has fired or been cancelled.
    pub(crate) fn cancel(&mut self, handle: Handle) -> Option<T> {
        let id = id_from_bits(handle.0);
        let deadline = self.timers.as_ref()?.get(id)?.as_ref()?.deadline;
        self.unlink(id)?;
        if self.soonest == Some(deadline) {
            self.soonest = None;
        }
        self.take_timer(id).map(|timer| timer.value)
    }

    fn take_timer(&mut self, id: Id) -> Option<Timer<T>> {
        let timers = self.timers.as_mut()?;
        let timer = if id_bits(id) >> 32 == u64::from(u32::MAX) {
            timers.get_mut(id)?.take()
        } else {
            timers.remove(id)?
        }?;
        self.live -= 1;
        Some(timer)
    }

    /// The soonest deadline of a timer in the wheel.
    pub(crate) fn next_deadline(&mut self) -> Option<u64> {
        if self.is_empty() {
            return None;
        }
        if let Some(soonest) = self.soonest {
            return Some(soonest);
        }
        let (level, slot, start) = self.first()?;
        let soonest = match level {
            // A slot of level 0 is one tick.
            0 => start,
            _ => {
                let mut soonest = u64::MAX;
                let mut at = self.slots.get(level * SLOTS + slot)?.head;
                while at != NONE {
                    let timer = self.timers.as_ref()?.get(id_from_bits(at))?.as_ref()?;
                    soonest = soonest.min(timer.deadline);
                    at = timer.next;
                }
                soonest
            }
        };
        self.soonest = Some(soonest);
        Some(soonest)
    }

    /// Time moved on to `to`: each timer due by then handed to `fire` with its deadline, in
    /// deadline order and, for one deadline, in the order they were inserted. A `to` behind the
    /// wheel's time fires nothing.
    pub(crate) fn advance(&mut self, to: u64, mut fire: impl FnMut(u64, T)) {
        while let Some((level, slot, start)) = self.first() {
            if start > to {
                break;
            }
            self.now = start;
            if level == 0 {
                // Remove just the timer being delivered. If fire unwinds, every
                // other timer at this tick must still be reachable and cancellable.
                loop {
                    let Some(&List { head, .. }) = self.slots.get(slot) else { return };
                    if head == NONE {
                        break;
                    }
                    let Some(value) = self.cancel(Handle(head)) else { return };
                    fire(start, value);
                }
                continue;
            }
            // Every level below is empty, so each goes to the tail of an empty
            // list in the order it was inserted.
            let index = level * SLOTS + slot;
            loop {
                let Some(list) = self.slots.get(index) else { return };
                if list.head == NONE {
                    break;
                }
                let id = id_from_bits(list.head);
                if self.unlink(id).is_none() {
                    return;
                }
                if let Err(error) = self.place(id) {
                    self.last_error = Some(error);
                    return;
                }
            }
        }
        self.now = self.now.max(to);
    }

    /// Every timer taken out, in deadline order, the wheel's time left as it is.
    pub(crate) fn drain(&mut self, mut each: impl FnMut(u64, T)) {
        let now = self.now;
        self.advance(u64::MAX, &mut each);
        self.now = now;
    }

    /// The occupied slot of the lowest level and its first tick. Lower levels are
    /// due first, then the lowest occupied bit in that level.
    fn first(&self) -> Option<(usize, usize, u64)> {
        let (level, bits) = (0u32..).zip(&self.occupied).find(|(_, bits)| **bits != 0)?;
        let slot = bits.trailing_zeros();
        let shift = BITS * level;
        let above = u64::MAX.checked_shl(shift + BITS).unwrap_or(0);
        let start = (self.now & above) | (u64::from(slot) << shift);
        Some(((level as usize), (slot as usize), start))
    }

    /// Links `id` at the tail of the slot its deadline names from the wheel's time.
    fn place(&mut self, id: Id) -> Result<(), io::Error> {
        let bits = id_bits(id);
        let bad_link = |link| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("timer wheel link {link} outside live timers"),
            )
        };
        let timers = self.timers.as_mut().ok_or_else(|| bad_link(bits))?;
        let deadline =
            timers.get(id).and_then(Option::as_ref).ok_or_else(|| bad_link(bits))?.deadline;
        let mask = (1u8 << BITS) - 1;
        let differ = (self.now ^ deadline) | u64::from(mask);
        let level = (63 - differ.leading_zeros()) / BITS;
        // A level is one six-bit group, entirely in the low byte after shifting.
        let [low, ..] = (deadline >> (BITS * level)).to_le_bytes();
        let slot = u32::from(low & mask);
        let at = (level << BITS) | slot;
        let bad_slot = || {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("timer wheel slot {at} outside range"),
            )
        };
        let list = self.slots.get_mut((at as usize)).ok_or_else(bad_slot)?;
        let occupied = self.occupied.get_mut((level as usize)).ok_or_else(bad_slot)?;
        let tail = list.tail;
        let timer = timers.get_mut(id).and_then(Option::as_mut).ok_or_else(|| bad_link(bits))?;
        timer.prev = tail;
        timer.next = NONE;
        timer.slot = at;
        if tail == NONE {
            list.head = bits;
        } else {
            timers
                .get_mut(id_from_bits(tail))
                .and_then(Option::as_mut)
                .ok_or_else(|| bad_link(tail))?
                .next = bits;
        }
        list.tail = bits;
        *occupied |= 1 << slot;
        Ok(())
    }

    fn unlink(&mut self, id: Id) -> Option<()> {
        let timers = self.timers.as_mut()?;
        let timer = timers.get(id)?.as_ref()?;
        let (prev, next, slot) = (timer.prev, timer.next, (timer.slot as usize));
        let list = self.slots.get_mut(slot)?;
        let occupied = self.occupied.get_mut(slot / SLOTS)?;
        if prev == NONE {
            list.head = next;
        } else {
            timers.get_mut(id_from_bits(prev))?.as_mut()?.next = next;
        }
        if next == NONE {
            list.tail = prev;
        } else {
            timers.get_mut(id_from_bits(next))?.as_mut()?.prev = prev;
        }
        if list.head == NONE {
            *occupied &= !(1 << (slot % SLOTS));
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Handle, Wheel, reference};
    use crate::sim::Rng;
    use rand_xoshiro::rand_core::Rng as _;

    /// The reference model: every timer with its deadline and insertion number, fired by sorting.
    #[derive(Default)]
    struct Model {
        now: u64,
        timers: Vec<(u64, u64, u32)>,
    }

    impl Model {
        fn advance(&mut self, to: u64) -> Vec<(u64, u32)> {
            self.now = self.now.max(to);
            let mut due: Vec<_> = self.timers.iter().copied().filter(|it| it.0 <= to).collect();
            self.timers.retain(|it| it.0 > to);
            due.sort_unstable();
            due.into_iter().map(|(deadline, _, value)| (deadline, value)).collect()
        }
    }

    fn deadline(rng: &mut Rng, now: u64) -> u64 {
        match crate::sim::random::below(rng, 8) {
            0 => now,
            1 => now.saturating_sub(crate::sim::random::below(rng, 100)),
            2 => u64::MAX - crate::sim::random::below(rng, 3),
            3 => now.saturating_add(crate::sim::random::below(rng, 4)),
            4 => now.saturating_add(crate::sim::random::below(rng, 1 << 12)),
            5 => now.saturating_add(crate::sim::random::below(rng, 1 << 30)),
            6 => now.saturating_add(rng.next_u64() >> crate::sim::random::below(rng, 64)),
            _ => now.saturating_add(1 << (6 * crate::sim::random::below(rng, 11))),
        }
    }

    /// Against the model and the `Vec`-backed wheel it replaced, on every seed: inserts
    /// (passed, now, near, far, at the end of time, on level boundaries, many on one deadline),
    /// cancels of live and stale handles, the soonest deadline, and advances small, large and
    /// backwards. All three fire the same timers in the same order.
    #[test]
    fn fires_as_sorting_by_deadline_then_insertion_does() {
        for seed in 0..400 {
            let mut rng = <Rng as rand_xoshiro::rand_core::SeedableRng>::seed_from_u64(seed);
            let mut wheel = Wheel::new();
            let mut old = reference::Wheel::new();
            let mut model = Model::default();
            let mut handles: Vec<(Handle, reference::Handle, u32)> = Vec::new();
            let mut inserted = 0u32;
            for _ in 0..600 {
                match crate::sim::random::below(&mut rng, 10) {
                    0..=4 => {
                        let at = deadline(&mut rng, model.now);
                        let value = inserted;
                        let handle = wheel.insert(at, value);
                        let old_handle = old.insert(at, value);
                        assert_eq!(wheel.deadline(handle), Some(at.max(model.now)), "seed {seed}");
                        assert_eq!(wheel.deadline(handle), old.deadline(old_handle), "seed {seed}");
                        model.timers.push((at.max(model.now), u64::from(inserted), value));
                        handles.push((handle, old_handle, value));
                        inserted += 1;
                    }
                    5 | 6 if !handles.is_empty() => {
                        let len = crate::ok(u64::try_from(handles.len()));
                        let pick =
                            crate::ok(usize::try_from(crate::sim::random::below(&mut rng, len)));
                        let (handle, old_handle, value) = handles.swap_remove(pick);
                        let live = model.timers.iter().position(|it| it.2 == value);
                        assert_eq!(wheel.cancel(handle), live.map(|_| value), "seed {seed}");
                        assert_eq!(old.cancel(old_handle), live.map(|_| value), "seed {seed}");
                        if let Some(at) = live {
                            model.timers.remove(at);
                        }
                        assert_eq!(wheel.cancel(handle), None, "seed {seed}: cancelled twice");
                        assert_eq!(wheel.deadline(handle), None, "seed {seed}: stale");
                    }
                    7 => {
                        let soonest = model.timers.iter().map(|it| it.0).min();
                        assert_eq!(wheel.next_deadline(), soonest, "seed {seed}");
                        assert_eq!(old.next_deadline(), soonest, "seed {seed}");
                    }
                    _ => {
                        let to = match crate::sim::random::below(&mut rng, 5) {
                            0 => model.now.saturating_sub(crate::sim::random::below(&mut rng, 10)),
                            1 => wheel.next_deadline().unwrap_or(model.now),
                            2 => u64::MAX,
                            _ => deadline(&mut rng, model.now),
                        };
                        let mut fired = Vec::new();
                        wheel.advance(to, |at, value| fired.push((at, value)));
                        let mut old_fired = Vec::new();
                        old.advance(to, |at, value| old_fired.push((at, value)));
                        assert_eq!(fired, model.advance(to), "seed {seed}");
                        assert_eq!(fired, old_fired, "seed {seed}");
                        assert_eq!(wheel.now(), model.now, "seed {seed}");
                        assert_eq!(old.now(), model.now, "seed {seed}");
                    }
                }
                assert_eq!(wheel.len(), model.timers.len(), "seed {seed}");
                assert_eq!(old.len(), model.timers.len(), "seed {seed}");
            }
            let mut rest = Vec::new();
            wheel.drain(|at, value| rest.push((at, value)));
            assert_eq!(rest, model.advance(u64::MAX), "seed {seed}");
            assert!(wheel.is_empty());
        }
    }

    #[test]
    fn one_deadline_fires_in_insertion_order_across_levels() {
        let mut wheel = Wheel::new();
        let due = (1 << 40) + 5;
        for value in 0..41u32 {
            wheel.insert(due, value);
            // Closer each time, so the same deadline is placed from every level as the
            // earlier ones are moved down.
            wheel.advance(due - (1 << (40 - value)), |_, _| panic!("not due"));
        }
        let mut fired = Vec::new();
        wheel.advance(due, |at, value| fired.push((at, value)));
        assert_eq!(fired, (0..41).map(|it| (due, it)).collect::<Vec<_>>());
    }

    #[test]
    fn a_stale_handle_names_nothing_after_its_entry_is_reused() {
        let mut wheel = Wheel::new();
        let first = wheel.insert(10, "a");
        wheel.advance(10, |_, _| {});
        let second = wheel.insert(20, "b");
        assert_ne!(first, second, "the reused slot has a new generation");
        assert_eq!((wheel.cancel(first), wheel.deadline(first)), (None, None));
        assert_eq!(wheel.get_mut(first), None);
        assert_eq!(wheel.get_mut(second).copied(), Some("b"));
        assert_eq!(wheel.cancel(second), Some("b"));
    }

    #[test]
    fn a_full_wheel_is_an_error_naming_io() {
        let mut wheel = crate::ok(Wheel::try_new(2));
        crate::ok(wheel.try_insert(1, ()));
        crate::ok(wheel.try_insert(2, ()));
        let error = wheel.try_insert(3, ()).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::OutOfMemory, "{error}");
        assert_eq!(wheel.len(), 2);
    }

    /// Once the slab has grown to the working set, arming, cancelling and firing timers make
    /// no call to the global allocator.
    #[test]
    fn a_warm_arm_and_fire_allocates_nothing() {
        let mut wheel = Wheel::new();
        for at in 0..64u64 {
            wheel.insert(at, at);
        }
        wheel.advance(64, |_, _| {});
        let mut fired = 0u64;
        for round in 0..10_000u64 {
            let now = wheel.now();
            let far = wheel.insert(now + 3 + (round << 20), round);
            let near = wheel.insert(now + 2, round);
            assert_eq!(wheel.cancel(far), Some(round));
            wheel.advance(now + 2, |_, value| {
                assert_eq!(value, round);
                fired += 1;
            });
            assert_eq!(wheel.deadline(near), None);
        }
        assert_eq!(fired, 10_000);
    }
}
