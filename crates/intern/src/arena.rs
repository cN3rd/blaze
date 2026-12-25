//! The store under every interner: values in append-only arenas sharded by hash.
//!
//! A value is written once into a chunk of its shard's arena and never moves or is freed: the
//! stores are statics, so a pointer to a value is good for the life of the process. Memory is
//! bounded by the database rebuilding what it keeps (docs/plan.md), not by counting references.
//!
//! The caller supplies the hash; the symbol table uses SipHash under a random key
//! ([`crate::table`]). Each shard indexes process-lifetime value pointers in a hashbrown table.
//! A read lock protects that table during candidate collection, then releases before calling
//! equality: an equality check may itself intern into the same shard. The writer compares the
//! table length after taking its lock and retries if a nested insert invalidated its miss.
//! Growth frees superseded index tables; the values stay in the arena and never move.
//!
//! Shards are a power of two targeting four times the core count, chosen once per process.
//! They use a separate cache-line-padded writer lock for the arena and index publication.
//!
//! Chunks grow to 2 MiB, claimed from [`crate::space`]'s region, which is backed by huge pages
//! where the kernel offers them (docs/plan/design/bottom.md section 13, "Layout: columns").
//!
//! The index stores each value's hash beside its pointer, so growth does not rehash the value.
//! The only raw value memory is the never-freed chunks in [`crate::space`]. Values are handed
//! out as `NonNull<u8>`, which only
//! [`crate::typed`] reads.

use core::{alloc::Layout, ptr::NonNull};
use std::sync::OnceLock;

use hashbrown::HashTable;
#[cfg(not(blaze_check))]
use parking_lot::RwLock;
#[cfg(blaze_check)]
use blaze_check::sync::lot::RwLock;
use smallvec::SmallVec;

use self::lock::InsertLock;
use crate::space;

/// Never fewer shards than this, so a small machine still spreads its writers.
const LEAST_SHARD_BITS: u32 = 4;

const CHUNK_ALIGN: usize = 128;
const FIRST_CHUNK: usize = 1024;
/// The largest chunk, one huge page.
const LAST_CHUNK: usize = 2 * 1024 * 1024;

/// `log2` of the shard count, the same for every store of the process.
fn shard_bits() -> u32 {
    static BITS: OnceLock<u32> = OnceLock::new();
    *BITS.get_or_init(|| {
        // Parallelism is a sizing hint only. Bound each padded writer array to 65536
        // shards even if the platform returns an implausible core count.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get().min(1 << 14));
        (cores * 4).next_power_of_two().trailing_zeros().max(LEAST_SHARD_BITS)
    })
}

pub(crate) struct Store {
    tables: Box<[RwLock<HashTable<Stored>>]>,
    writers: Box<[InsertLock]>,
    bits: u32,
}

#[derive(Clone, Copy)]
struct Stored {
    hash: u64,
    value: NonNull<u8>,
}

// SAFETY: only initialized values from the process-lifetime arena enter this table;
// they are never mutated or freed while a table can expose their pointers.
unsafe impl Send for Stored {}
// SAFETY: lookup lends only immutable initialized values from that arena.
unsafe impl Sync for Stored {}

struct State {
    len: usize,
    bump: Bump,
}

#[inline]
#[track_caller]
fn cell<T>(cells: &[T], index: usize) -> &T {
    cells.get(index).unwrap_or_else(|| {
        space::capacity_exhausted(format_args!("arena index {index} outside {} cells", cells.len()))
    })
}

/// A comparison can intern into the same shard. Copy candidate addresses under the table's
/// read lock, then invoke user equality only after releasing that lock.
fn candidates(table: &RwLock<HashTable<Stored>>, hash: u64) -> (usize, SmallVec<[NonNull<u8>; 8]>) {
    let table = table.read();
    let mut found = SmallVec::new();
    let _ = table.find(hash, |entry| {
        crate::table::probes::count();
        if entry.hash == hash {
            found.push(entry.value);
        }
        false
    });
    (table.len(), found)
}

pub(crate) enum Entry<'a> {
    Found(NonNull<u8>),
    Vacant(Vacant<'a>),
}

pub(crate) struct Vacant<'a> {
    table: &'a RwLock<HashTable<Stored>>,
    state: crate::sync::MutexGuard<'a, State>,
    hash: u64,
}

impl Store {
    pub(crate) fn new() -> Store {
        let bits = shard_bits();
        let shards = 1usize << bits;
        Store {
            tables: (0..shards).map(|_| RwLock::new(HashTable::new())).collect(),
            writers: (0..shards)
                .map(|_| InsertLock::new(State { len: 0, bump: Bump::new() }))
                .collect(),
            bits,
        }
    }

    #[inline]
    fn shard(&self, hash: u64) -> usize {
        let mixed = hash.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        usize::try_from(mixed >> (u64::BITS - self.bits))
            .unwrap_or_else(|error| space::capacity_exhausted(error))
    }

    #[inline]
    pub(crate) fn find(
        &self,
        hash: u64,
        mut matches: impl FnMut(NonNull<u8>) -> bool,
    ) -> Option<NonNull<u8>> {
        let (_, found) = candidates(cell(&self.tables, self.shard(hash)), hash);
        found.into_iter().find(|&value| matches(value))
    }

    pub(crate) fn entry(
        &self,
        hash: u64,
        mut matches: impl FnMut(NonNull<u8>) -> bool,
    ) -> Entry<'_> {
        let shard = self.shard(hash);
        let table = cell(&self.tables, shard);
        loop {
            let (generation, found) = candidates(table, hash);
            if let Some(value) = found.into_iter().find(|&value| matches(value)) {
                return Entry::Found(value);
            }
            let state = cell(&self.writers, shard).lock();
            if table.read().len() == generation {
                return Entry::Vacant(Vacant { table, state, hash });
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.writers.iter().map(|writer| writer.lock().len).sum()
    }

    #[cfg(all(test, not(blaze_check)))]
    fn shards(&self) -> usize {
        self.tables.len()
    }
}

impl Vacant<'_> {
    pub(crate) fn insert(self, layout: Layout, write: impl FnOnce(NonNull<u8>)) -> NonNull<u8> {
        let mut vacant = self;
        {
            let mut table = vacant.table.write();
            table.reserve(1, |entry| entry.hash);
        }
        let at = vacant.state.bump.alloc(layout);
        write(at);
        vacant.table.write().insert_unique(vacant.hash, Stored { hash: vacant.hash, value: at }, |entry| entry.hash);
        vacant.state.len += 1;
        at
    }
}

mod lock {
    use super::State;
    use crate::sync::{Mutex, MutexGuard};

    #[repr(align(128))]
    pub(super) struct InsertLock(Mutex<State>);

    impl InsertLock {
        pub(super) fn new(state: State) -> InsertLock {
            InsertLock(Mutex::new(state))
        }

        pub(super) fn lock(&self) -> MutexGuard<'_, State> {
            self.0.lock()
        }

        #[cfg(all(test, not(blaze_check)))]
        pub(super) fn is_unlocked(&self) -> bool {
            self.0.try_lock().is_some()
        }
    }
}

/// A bump allocator over chunks that are never freed or reused. It keeps offsets into
/// [`crate::space`]'s region, whose base is page-aligned, so an offset is aligned exactly when its
/// address is, and the address comes from the region with its provenance: no raw pointer is
/// held, so the allocator is `Send` and safe.
struct Bump {
    /// The next free byte of the current chunk, from the region's base; 0 before the first.
    cursor: usize,
    /// The bytes left in the current chunk from `cursor`.
    left: usize,
    /// The size of the next chunk.
    next: usize,
}

impl Bump {
    fn new() -> Bump {
        Bump { cursor: 0, left: 0, next: FIRST_CHUNK }
    }

    /// `layout.size()` bytes (at least one, so every value has its own address) aligned to
    /// `layout.align()`, uninitialized, never freed.
    fn alloc(&mut self, layout: Layout) -> NonNull<u8> {
        let size = layout.size().max(1);
        let align = layout.align();
        if align > CHUNK_ALIGN || size > LAST_CHUNK / 4 {
            // claim itself reserves at least one byte for zero-sized values.
            return space::claim(layout);
        }
        // Only the low bits of the cursor determine padding. Both padding and
        // size are bounded by LAST_CHUNK, and the claimed chunk bounds cursor.
        let mut pad = (align - (self.cursor & (align - 1))) & (align - 1);
        if pad + size > self.left {
            self.refill(size, space::claim_offset);
            pad = 0;
        }
        let at = self.cursor + pad;
        self.cursor = at + size;
        self.left -= pad + size;
        space::at(at)
    }

    fn refill(&mut self, size: usize, claim: impl FnOnce(Layout) -> usize) {
        // The small-allocation bound in alloc leaves room to round up.
        let rounded = (size + (CHUNK_ALIGN - 1)) & !(CHUNK_ALIGN - 1);
        let bytes = self.next.max(rounded);
        let layout = Layout::from_size_align(bytes, CHUNK_ALIGN)
            .unwrap_or_else(|error| space::capacity_exhausted(error));
        // A failed claim keeps both the old tail and the next request size.
        self.cursor = claim(layout);
        self.left = bytes;
        self.next = self.next.saturating_mul(2).min(LAST_CHUNK);
    }
}

/// Under the model checker (`RUSTFLAGS="--cfg blaze_check" blaze test -p intern --release
/// model_`): racing inserts and read-locked finds, on an empty store and across a table growth,
/// against a set: an insert is new exactly when the value was not there, a find sees what was
/// inserted before it, and each value has one address and is read whole.
#[cfg(all(test, blaze_check))]
#[expect(
    unsafe_code,
    reason = "the model's values are `u64`s written and read through the store's raw pointers"
)]
mod model {
    use std::sync::Arc;

    use blaze_check::{
        linear::{History, Spec},
        thread,
    };

    use super::*;

    /// One hash for every value: one shard, one home group and one tag, so every probe
    /// compares values and seven values fill the first table to half.
    const HASH: u64 = 7;

    fn read(at: NonNull<u8>) -> u64 {
        // SAFETY: Every value of the model's stores is a `u64`, written before it was published.
        unsafe { *at.cast::<u64>().as_ref() }
    }

    /// `value`'s address, and whether this call inserted it.
    fn intern(store: &Store, value: u64) -> (usize, bool) {
        let (at, new) = match store.entry(HASH, |at| read(at) == value) {
            Entry::Found(at) => (at, false),
            Entry::Vacant(vacant) => {
                let at = vacant.insert(Layout::new::<u64>(), |to| {
                    // SAFETY: `insert` provides exclusive, aligned space for one u64.
                    unsafe { to.cast::<u64>().write(value) }
                });
                (at, true)
            }
        };
        assert_eq!(read(at), value, "an interned value is read whole");
        (at.as_ptr().addr(), new)
    }

    fn find(store: &Store, value: u64) -> Option<usize> {
        let at = store.find(HASH, |at| read(at) == value)?;
        assert_eq!(read(at), value, "a found value is read whole");
        Some(at.as_ptr().addr())
    }

    #[derive(Debug, Clone, Copy)]
    enum Op {
        Intern(u64),
        Find(u64),
    }

    /// The sequential store: bit `v` is set when value `v` is in it.
    #[derive(Clone, PartialEq, Eq, Hash, Default)]
    struct Set(u16);

    impl Spec for Set {
        type Op = Op;
        /// `Intern`: whether it inserted. `Find`: whether it found.
        type Ret = bool;

        fn apply(&mut self, op: &Op) -> bool {
            match *op {
                Op::Intern(value) => {
                    let new = self.0 & (1 << value) == 0;
                    self.0 |= 1 << value;
                    new
                }
                Op::Find(value) => self.0 & (1 << value) != 0,
            }
        }
    }

    /// Runs `op` as one operation of `history`: the address it interned or found.
    fn run(history: &History<Set>, store: &Store, op: Op) -> Option<usize> {
        let mut at = None;
        history.record(op, |&op| match op {
            Op::Intern(value) => {
                let (addr, new) = intern(store, value);
                at = Some(addr);
                new
            }
            Op::Find(value) => {
                at = find(store, value);
                at.is_some()
            }
        });
        at
    }

    /// First inserts into an empty store: one of the two threads makes and publishes the shard's
    /// first table, and a find racing with it sees nothing or the whole value.
    #[test]
    fn model_first_inserts_publish_a_table() {
        blaze_check::model(|| {
            let store = Arc::new(Store::new());
            let history = Arc::new(History::<Set>::new());
            let other = {
                let (store, history) = (Arc::clone(&store), Arc::clone(&history));
                thread::spawn(move || {
                    let one = run(&history, &store, Op::Intern(1));
                    let two = run(&history, &store, Op::Find(2));
                    (one, two)
                })
            };
            let two = run(&history, &store, Op::Intern(2));
            let one = run(&history, &store, Op::Find(1));
            let (one_at, two_found) = other.join().unwrap();
            history.check(Set::default());
            assert_ne!(one_at, two, "two values, two addresses");
            if one.is_some() {
                assert_eq!(one, one_at, "1 found where it was interned");
            }
            if two_found.is_some() {
                assert_eq!(two_found, two, "2 found where it was interned");
            }
            assert_eq!(store.len(), 2);
        });
    }

    /// Seven values fill the first table to half, so whichever of 7 and 8 goes in first grows
    /// it, while the other thread finds a value from before the growth and races the insert.
    #[test]
    fn model_inserts_race_across_growth() {
        blaze_check::model(|| {
            let store = Arc::new(Store::new());
            let before: Vec<usize> = (0..7).map(|value| intern(&store, value).0).collect();
            let history = Arc::new(History::<Set>::new());
            let other = {
                let (store, history) = (Arc::clone(&store), Arc::clone(&history));
                thread::spawn(move || {
                    [Op::Intern(7), Op::Intern(8)].map(|op| run(&history, &store, op))
                })
            };
            let zero = run(&history, &store, Op::Find(0));
            let eight = run(&history, &store, Op::Intern(8));
            let seven = run(&history, &store, Op::Find(7));
            let [seven_at, eight_at] = other.join().unwrap();
            history.check(Set(0x7f));
            assert_eq!(
                zero,
                Some(before[0]),
                "a value from before the growth is found where it was"
            );
            assert_eq!(eight, eight_at, "8 interned once");
            if seven.is_some() {
                assert_eq!(seven, seven_at, "7 found where it was interned");
            }
            let mut all: Vec<usize> =
                before.iter().copied().chain(seven_at).chain(eight_at).collect();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), 9, "nine values, nine addresses");
            assert_eq!(store.len(), 9);
            for (value, &at) in before.iter().enumerate() {
                let value = u64::try_from(value).unwrap();
                assert_eq!(find(&store, value), Some(at), "kept across the growth");
            }
        });
    }
}

#[cfg(all(test, not(blaze_check)))]
#[expect(
    unsafe_code,
    reason = "the tests' values are `u64`s written and read through the store's raw pointers"
)]
mod tests {
    use blaze_int::splitmix::SplitMixExt;
    use std::collections::HashMap;

    use rand_xoshiro::SplitMix64;

    use super::*;

    fn read(at: NonNull<u8>) -> u64 {
        // SAFETY: Every published slot in these stores holds an aligned, immutable u64.
        unsafe { *at.cast::<u64>().as_ref() }
    }

    fn intern(store: &Store, hash: u64, value: u64) -> NonNull<u8> {
        match store.entry(hash, |at| read(at) == value) {
            Entry::Found(at) => at,
            Entry::Vacant(vacant) => vacant.insert(Layout::new::<u64>(), |to| {
                // SAFETY: `insert` provides exclusive, aligned space for one u64.
                unsafe { to.cast::<u64>().write(value) }
            }),
        }
    }

    #[test]
    fn reentrant_comparison_invalidates_a_miss() {
        let store = Store::new();
        intern(&store, 7, 1);
        let mut nested = None;
        let found = store.entry(7, |at| {
            assert!(store.writers[store.shard(7)].is_unlocked());
            if nested.is_none() {
                nested = Some(intern(&store, 7, 2));
            }
            read(at) == 2
        });
        match found {
            Entry::Found(at) => assert_eq!(Some(at), nested),
            Entry::Vacant(_) => panic!("nested insert missed"),
        }
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn shards_scale_with_cores() {
        let store = Store::new();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get().min(1 << 14));
        assert!(store.shards().is_power_of_two());
        assert!(store.shards() >= cores * 4);
        assert!(store.shards() >= 1 << LEAST_SHARD_BITS);
        assert!(store.shards() < (cores * 8).max(2 << LEAST_SHARD_BITS));
        assert_eq!(store.writers.len(), store.shards());
        assert_eq!(align_of::<InsertLock>(), 128);
    }

    /// Values of one hash all land in one shard, one home group and one tag, and probe past
    /// each other: the table grows many times and every value is still found where it was
    /// written.
    #[test]
    fn colliding_hashes_grow_one_shard() {
        let store = Store::new();
        let first: Vec<_> = (0..5_000).map(|n| intern(&store, 7, n)).collect();
        assert_eq!(store.len(), 5_000);
        for (n, &at) in first.iter().enumerate() {
            let n = u64::try_from(n).unwrap();
            assert_eq!(intern(&store, 7, n), at);
            assert_eq!(read(at), n);
        }
        assert_eq!(store.len(), 5_000);
    }

    /// Hashes that share a home group and differ in tag, and ones that share a tag and differ
    /// in the rest: each value is found under its own hash, and a value never inserted is not.
    #[test]
    fn tags_and_groups_tell_values_apart() {
        let store = Store::new();
        let hashes: Vec<u64> = (0..2_000u64)
            .map(|n| if n % 2 == 0 { (n << 57) | 3 } else { (5 << 57) | (n << 8) })
            .collect();
        let at: Vec<_> = hashes.iter().map(|&hash| intern(&store, hash, hash)).collect();
        for (&hash, &at) in hashes.iter().zip(&at) {
            assert_eq!(store.find(hash, |it| read(it) == hash), Some(at));
            let other = hash ^ (1 << 56);
            assert_eq!(store.find(other, |it| read(it) == other), None);
        }
    }

    /// The table against a `HashMap` model, over seeded hashes drawn from few enough values
    /// that many collide in tag, group and shard: the same values are found, each at the
    /// address of its first insert, and the counts agree.
    #[test]
    fn table_agrees_with_a_model() {
        for seed in 0..4 {
            let store = Store::new();
            let mut model: HashMap<u64, NonNull<u8>> = HashMap::new();
            let mut rng = SplitMix64::new(seed);
            for _ in 0..30_000 {
                let value = rng.below(9_000);
                // Few distinct hashes for many values, and some hashes that differ only in the
                // tag or only in the home group.
                let hash = match value % 3 {
                    0 => value % 97,
                    1 => (value % 61) << 57 | 5,
                    _ => value.wrapping_mul(0xff51_afd7_ed55_8ccd),
                };
                let at = intern(&store, hash, value);
                assert_eq!(read(at), value);
                assert_eq!(*model.entry(value).or_insert(at), at, "seed {seed}");
            }
            assert_eq!(store.len(), model.len());
        }
    }

    /// Many threads interning overlapping seeded values get one address per value.
    #[test]
    fn racing_writers_agree() {
        let store = Store::new();
        let found: Vec<Vec<(u64, usize)>> = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..16)
                .map(|seed| {
                    let store = &store;
                    scope.spawn(move || {
                        let mut rng = SplitMix64::new(seed);
                        (0..20_000)
                            .map(|_| {
                                let value = rng.below(5_000);
                                let at = intern(store, value % 211, value);
                                assert_eq!(read(at), value);
                                (value, at.as_ptr().addr())
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers.into_iter().map(|it| it.join().unwrap()).collect()
        });
        let mut one: HashMap<u64, usize> = HashMap::new();
        for (value, addr) in found.into_iter().flatten() {
            assert_eq!(*one.entry(value).or_insert(addr), addr);
        }
        assert_eq!(store.len(), one.len());
    }

    #[test]
    fn found_without_lock_after_insert() {
        let store = Store::new();
        let at = intern(&store, 42, 1);
        assert_eq!(store.find(42, |it| read(it) == 1), Some(at));
        assert_eq!(store.find(42, |it| read(it) == 2), None);
        assert_eq!(store.find(43, |_| true), None);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn failed_refill_keeps_tail_and_growth_size() {
        let mut bump = Bump::new();
        let _ = bump.alloc(Layout::new::<u8>());
        let before = (bump.cursor, bump.left, bump.next);
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            bump.refill(FIRST_CHUNK, |_| panic!("chunk unavailable"));
        }));
        assert!(failed.is_err());
        assert_eq!((bump.cursor, bump.left, bump.next), before);
    }

    #[test]
    fn bump_aligns_and_never_overlaps() {
        let mut bump = Bump::new();
        let mut taken: Vec<(usize, usize)> = Vec::new();
        for i in 0..40_000usize {
            let align = 1 << (i % 8);
            let size = (i * 7) % 300;
            let at = bump.alloc(Layout::from_size_align(size, align).unwrap());
            assert_eq!(at.as_ptr().addr() % align, 0);
            taken.push((at.as_ptr().addr(), size.max(1)));
        }
        let large = bump.alloc(Layout::from_size_align(1 << 20, 8).unwrap());
        taken.push((large.as_ptr().addr(), 1 << 20));
        let over_aligned = bump.alloc(Layout::from_size_align(8, 4096).unwrap());
        assert_eq!(over_aligned.as_ptr().addr() % 4096, 0);
        taken.push((over_aligned.as_ptr().addr(), 8));
        taken.sort_unstable();
        for pair in taken.windows(2) {
            assert!(pair[0].0 + pair[0].1 <= pair[1].0, "{pair:?}");
        }
        assert_eq!(bump.next, LAST_CHUNK, "the test reached huge chunks");
    }
}
