//! The engine's pool for `blaze engine-check`. Tasks run in order into one buffer; planning
//! helpers remain pure so their ordering rules can be tested independently.
//!
//! The schedules (rule 78: one seam, each tested equal, `tests/engine_pool_tests.rs`):
//!
//! - [`Static`], today's: four equal chunks a worker (`len / (4 * workers)` tasks each), one
//!   claimer a chunk, the pool's stealing balancing the claimers.
//! - [`Guided`]: guided self-scheduling, each chunk a `1 / (4 * workers)` part of the tasks still
//!   unclaimed, down to one task, claimed by one claimer a worker. A long task in an early chunk
//!   no longer holds the tasks queued behind it in its chunk: the others take the rest one small
//!   chunk at a time (the outside review, thoughts.md 2.3: a skewed phase left N-1 workers idle).
//!
//! Which one runs is [`Chosen`]: the one line that switches the command.
//!
//! What each phase cost is in [`Balance`] (rule 16, rule 67): the wall, its floor (the longer of
//! the busy time spread over the workers and the longest task, below which no schedule that does
//! not split a task goes), their ratio, the idle worker time and the tail from the first claimer
//! out of work to the phase's end.
//!

use core::alloc::Allocator;
use core::fmt;
use core::marker::PhantomData;
use core::num::NonZeroU32;
use core::ops::Range;
use core::sync::atomic::{AtomicUsize, Ordering};

use blaze_engine::{Buffer, Pool, Stage, Task};
use blaze_own::planted::{Planted, Plants};
use blaze_own::{SharedAlloc, Vec};
use blaze_int::Int as _;
use std::time::Instant as Clock;

use crate::engine_status::Label;

#[cfg(test)]
#[path = "tests/engine_pool_tests.rs"]
mod tests;

/// The schedule the command runs: the one line that switches it.
pub(crate) type Chosen = Guided;

/// How a phase's tasks are cut into chunks and how many claimers take them (rule 78).
pub(crate) trait Schedule: Copy + Default + Send + Sync + 'static {
    /// What the profile calls it.
    const NAME: &'static str;

    /// The chunks of `len` tasks on `workers` workers and `buffers` buffers: each chunk's first
    /// task, ascending, then `len`, into `starts` (cleared first). A pure function of its
    /// arguments, so a plan is the same on every run of one phase.
    fn plan<A: Allocator>(len: usize, workers: usize, buffers: usize, starts: &mut Vec<usize, A>);

    /// How many claimers take `chunks` chunks: at most `buffers`, one buffer each.
    fn claimers(workers: usize, buffers: usize, chunks: usize) -> usize;
}

/// Today's: `buffers` equal chunks, one claimer each.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Static;

impl Schedule for Static {
    const NAME: &'static str = "static";

    fn plan<A: Allocator>(len: usize, _workers: usize, buffers: usize, starts: &mut Vec<usize, A>) {
        starts.clear();
        let parts = buffers.max(1);
        let per = (len / parts + usize::from(len % parts != 0)).max(1);
        let mut at = 0;
        while at < len {
            starts.push(at);
            at = at.saturating_add(per).min(len);
        }
        starts.push(len);
    }

    fn claimers(_workers: usize, buffers: usize, chunks: usize) -> usize {
        chunks.min(buffers)
    }
}

/// Guided self-scheduling: each chunk `ceil(left / (4 * workers))` of the tasks left, so the
/// first is a static chunk's size and the last `4 * workers` are one task each; one claimer a
/// worker. About `4 * workers * (1 + ln(len / (4 * workers)))` chunks, one cursor add each.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Guided;

impl Schedule for Guided {
    const NAME: &'static str = "guided";

    fn plan<A: Allocator>(len: usize, workers: usize, _buffers: usize, starts: &mut Vec<usize, A>) {
        starts.clear();
        let parts = workers.max(1).saturating_mul(4);
        let mut at = 0;
        while at < len {
            starts.push(at);
            let left = len - at;
            at += left / parts + usize::from(left % parts != 0);
        }
        starts.push(len);
    }

    fn claimers(workers: usize, buffers: usize, chunks: usize) -> usize {
        workers.max(1).min(buffers).min(chunks)
    }
}

/// The chunks of one phase and the cursor its claimers take them from, in order: the sans-IO
/// core of the pool's scheduling (its simulation is `tests/engine_pool_tests.rs`).
pub(crate) struct Claims<'p> {
    starts: &'p [usize],
    next: AtomicUsize,
}

impl<'p> Claims<'p> {
    /// The chunks a [`Schedule::plan`] wrote.
    pub(crate) fn new(starts: &'p [usize]) -> Claims<'p> {
        Claims { starts, next: AtomicUsize::new(0) }
    }

    pub(crate) fn chunks(&self) -> usize {
        self.starts.len().saturating_sub(1)
    }

    /// The next chunk and its tasks, or `None` once all are claimed. Each chunk is claimed once;
    /// one claimer's chunks ascend.
    pub(crate) fn claim(&self) -> Option<(usize, Range<usize>)> {
        // Relaxed: a claim orders nothing; what a claimer wrote is the scope's join's to order.
        // A claimer stops at its first `None`, so the cursor passes the chunks by at most the
        // claimers' count.
        let at = self.next.fetch_add(1, Ordering::Relaxed);
        (at < self.chunks()).then(|| (at, self.starts[at]..self.starts[at + 1]))
    }
}

/// What one claimer made of one chunk: who claimed it, how many of its tasks ran (all, unless a
/// stop came), and how many results of each list it added to its buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) claimer: usize,
    pub(crate) ran: usize,
    pub(crate) done: usize,
    pub(crate) made: usize,
    pub(crate) owed: usize,
}

impl Piece {
    /// A chunk no claimer took (a stop came first): it added nothing.
    pub(crate) const UNCLAIMED: Piece = Piece { claimer: usize::MAX, ran: 0, done: 0, made: 0, owed: 0 };
}

/// The bugs a control plants in [`in_chunk_order`] (`tests/engine_pool_tests.rs`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PoolPlant {
    /// The code as it is.
    #[cfg_attr(not(test), allow(dead_code, reason = "the clean run of tests/engine_pool_tests.rs's control"))]
    None,
    /// The claimers' buffers left as they are, in claimer order: the merge's input then depends
    /// on which claimer ran which chunk.
    Concatenated,
}

impl Plants for PoolPlant {}

/// The claimers' lists (`parts`, each its chunks' items in the order it claimed them) as one
/// list in chunk order, which is task order: left in `parts[0]`, the others emptied. `pieces` is
/// one a chunk, in chunk order, `count` its items in this list. Nothing moves when the claimers'
/// lists are in chunk order already (each claimer's chunks after the one before's).
pub(crate) fn in_chunk_order<T, A: Allocator + Copy, F: Allocator>(
    parts: &mut [&mut Vec<T, A>],
    pieces: &[Piece],
    count: impl Fn(&Piece) -> usize,
    scratch: F,
    plant: impl Planted<PoolPlant>,
) {
    let Some(first) = parts.first() else { return };
    let mut last = 0;
    let in_order = pieces.iter().filter(|piece| piece.claimer != usize::MAX).all(|piece| {
        let after = piece.claimer >= last;
        last = piece.claimer;
        after
    });
    if in_order || plant.has(PoolPlant::Concatenated) {
        return;
    }
    let alloc = *first.allocator();
    let total = parts.iter().map(|part| part.len()).sum();
    // alloc: the phase's results once more, in the buffers' own allocator (the request's), for
    // the merge that reads them next.
    let mut out = Vec::with_capacity_in(total, alloc);
    let mut taken = Vec::with_capacity_in(parts.len(), scratch);
    for part in parts.iter_mut() {
        taken.push(core::mem::replace(&mut **part, Vec::new_in(alloc)).into_iter());
    }
    for piece in pieces.iter().filter(|piece| piece.claimer != usize::MAX) {
        out.extend(taken[piece.claimer].by_ref().take(count(piece)));
    }
    drop(taken);
    *parts[0] = out;
}

/// How well the pool kept its workers busy, summed over the phases it ran (rule 16, rule 67).
/// Every number is of this run and machine: the profile's, never a key's (rule 25).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Balance {
    pub(crate) phases: u64,
    pub(crate) tasks: u64,
    pub(crate) chunks: u64,
    /// The most claimers that ran at once in any phase: the workers, or fewer claimers.
    pub(crate) workers: u64,
    pub(crate) wall_ns: u64,
    pub(crate) busy_ns: u64,
    /// Each phase's floor: the longer of its busy time over its workers and its longest task.
    pub(crate) floor_ns: u64,
    /// Worker time inside the phases' walls not in a task: `workers * wall - busy`.
    pub(crate) idle_ns: u64,
    /// From the first claimer out of work to the phase's end, summed.
    pub(crate) tail_ns: u64,
    pub(crate) longest_ns: u64,
}

/// One phase's numbers, for [`Balance::add`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PhaseBalance {
    pub(crate) tasks: u64,
    pub(crate) chunks: u64,
    pub(crate) workers: u64,
    pub(crate) wall_ns: u64,
    pub(crate) busy_ns: u64,
    pub(crate) longest_ns: u64,
    /// When the first claimer found nothing left, from the phase's start.
    pub(crate) first_out_ns: u64,
}

impl Balance {
    pub(crate) fn add(&mut self, phase: PhaseBalance) {
        let workers = phase.workers.max(1);
        self.phases += 1;
        self.tasks = self.tasks.saturating_add(phase.tasks);
        self.chunks = self.chunks.saturating_add(phase.chunks);
        self.workers = self.workers.max(phase.workers);
        self.wall_ns = self.wall_ns.saturating_add(phase.wall_ns);
        self.busy_ns = self.busy_ns.saturating_add(phase.busy_ns);
        let per_worker = phase.busy_ns / workers + u64::from(phase.busy_ns % workers != 0);
        self.floor_ns = self.floor_ns.saturating_add(per_worker.max(phase.longest_ns));
        self.idle_ns = self.idle_ns.saturating_add(workers.saturating_mul(phase.wall_ns).saturating_sub(phase.busy_ns));
        self.tail_ns = self.tail_ns.saturating_add(phase.wall_ns.saturating_sub(phase.first_out_ns));
        self.longest_ns = self.longest_ns.max(phase.longest_ns);
    }

    /// The profile's line: `pool (Outlines, guided): ...`.
    pub(crate) fn line(&self, schedule: &str, into: &mut impl fmt::Write) -> fmt::Result {
        let ms = |ns: u64| ns / 1_000_000;
        let ratio = match self.floor_ns {
            0 => 0,
            floor => self.wall_ns.saturating_mul(100) / floor,
        };
        writeln!(
            into,
            "pool (Outlines, {schedule}): {} phases, {} tasks in {} chunks on at most {} workers · wall {} ms against a floor of {} ms (the longer of the busy time over the workers and the longest task), ratio {}.{:02} · idle worker time {} ms · tail {} ms (the first worker out of work to the phase's end) · longest task {} ms",
            self.phases,
            self.tasks,
            self.chunks,
            self.workers,
            ms(self.wall_ns),
            ms(self.floor_ns),
            ratio / 100,
            ratio % 100,
            ms(self.idle_ns),
            ms(self.tail_ns),
            ms(self.longest_ns),
        )
    }
}

/// The pool: the command's context, how many workers it may use, the first failure, and each
/// task's time of the last phase it ran.
pub(crate) struct Workers<'c, S: Schedule = Chosen> {
    workers: NonZeroU32,
    clock: &'c Clock,
    /// One a task of the last phase: in the request's arena (engine_phase_mem.rs), as the pool
    /// lives to the request's end.
    times: Vec<u64, SharedAlloc<'c>>,
    /// What each task of the last phase used on its worker (D169): beside `times`, by task; a
    /// task whose two snapshots were refused (it moved threads between them) says why.
    used: Vec<Result<blaze_mem::meter::Used, blaze_mem::meter::Unpaired>, SharedAlloc<'c>>,
    /// Every task's use over every phase this pool ran, all on its workers' threads, none on
    /// the command's: what the profile's reconciliation counts beside the command's phases.
    used_all: blaze_mem::meter::Spread,
    board: &'c crate::engine_status::Board<'c>,
    /// The request's arena: the claimers' logs.
    alloc: SharedAlloc<'c>,
    balance: Balance,
    schedule: PhantomData<S>,
}

/// What a [`Workers`] is made from.
pub(crate) struct WorkersOpts<'c> {
    /// What each task is timed by on its worker (engine_times.rs).
    pub(crate) clock: &'c Clock,
    /// At most this many runs at once (`--workers N`, else one per core).
    pub(crate) workers: NonZeroU32,
    /// Where each task says it runs (engine_status.rs): its start is the workers' scheduling
    /// point, refused once a stop is asked. The pool runs the `Outlines` phases alone.
    pub(crate) board: &'c crate::engine_status::Board<'c>,
    /// The request's arena's handle (engine_phase_mem.rs `RequestMem::shared`): the tasks'
    /// times.
    pub(crate) alloc: SharedAlloc<'c>,
}

impl<'c> Workers<'c, Chosen> {
    /// The command's pool, on the [`Chosen`] schedule.
    pub(crate) fn new(opts: WorkersOpts<'c>) -> Workers<'c, Chosen> {
        Workers::scheduled(opts, Chosen::default())
    }
}

impl<'c, S: Schedule> Workers<'c, S> {
    /// A pool on the schedule `S` (its value says which; it holds nothing).
    pub(crate) fn scheduled(opts: WorkersOpts<'c>, _schedule: S) -> Workers<'c, S> {
        Workers {
            workers: opts.workers,
            clock: opts.clock,
            times: Vec::new_in(opts.alloc),
            used: Vec::new_in(opts.alloc),
            used_all: blaze_mem::meter::Spread::NONE,
            board: opts.board,
            alloc: opts.alloc,
            balance: Balance::default(),
            schedule: PhantomData,
        }
    }

    /// Each task's time on its worker in the last [`Pool::run`], in the order of its tasks.
    pub(crate) fn times(&self) -> &[u64] {
        &self.times
    }

    /// What each task used on its worker in the last [`Pool::run`], in the order of its tasks
    /// (D169): beside [`Workers::times`].
    pub(crate) fn used(&self) -> &[Result<blaze_mem::meter::Used, blaze_mem::meter::Unpaired>] {
        &self.used
    }

    /// Every task's use over every [`Pool::run`] so far: its sum, each counter's most, how many.
    pub(crate) fn used_all(&self) -> blaze_mem::meter::Spread {
        self.used_all
    }

    /// The profile's pool line, for the phases so far.
    pub(crate) fn balance_line(&self, into: &mut impl fmt::Write) -> fmt::Result {
        self.balance.line(S::NAME, into)
    }

    /// How many buffers a phase is cut into: four runs a worker, so a long run is balanced by
    /// the others being stolen.
    pub(crate) fn runs(&self) -> usize {
        usize::try_from(self.workers.get()).unwrap_or(usize::MAX).saturating_mul(4)
    }

    /// The first failure of any phase's scope or run, taken: a caller that drives its own phases
    /// asks after each.
    pub(crate) fn failed(&mut self) -> Result<(), crate::CliError> {
        Ok(())
    }
}

impl<'a, S: Schedule> Pool<'a> for Workers<'_, S> {
    type Cx = ();

    fn run(&mut self, tasks: &[Task], buffers: &mut [Buffer<'a>], work: &(dyn Fn(&(), &Task, &mut Buffer<'a>) + Sync)) {
        self.times.clear();
        self.used.clear();
        if tasks.is_empty() || buffers.is_empty() {
            return;
        }
        let workers = usize::try_from(self.workers.get()).unwrap_or(usize::MAX);
        let mut starts = Vec::new_in(self.alloc);
        S::plan(tasks.len(), workers, buffers.len(), &mut starts);
        let chunks = starts.len().saturating_sub(1);
        self.times.resize(tasks.len(), 0);
        self.used.resize(tasks.len(), Ok(blaze_mem::meter::Used::ZERO));
        let began = Clock::now();
        let mut phase = PhaseBalance { tasks: tasks.len().widen_to::<u64>(), chunks: chunks.widen_to::<u64>(), workers: 1, ..PhaseBalance::default() };
        for (at, task) in tasks.iter().enumerate() {
            let Some(running) = self.board.start(Stage::Outlines, || Label::debug(&task.planned.name), 0, self.board.now(self.clock)) else { break };
            let metered = blaze_mem::meter::Meter::now();
            let task_began = Clock::now();
            work(&(), task, &mut buffers[0]);
            let time = crate::engine_times::ns(task_began.elapsed());
            self.times[at] = time;
            self.used[at] = metered.used();
            phase.busy_ns = phase.busy_ns.saturating_add(time);
            phase.longest_ns = phase.longest_ns.max(time);
            running.end(self.board.now(self.clock));
        }
        phase.wall_ns = crate::engine_times::ns(began.elapsed());
        phase.first_out_ns = phase.wall_ns;
        self.balance.add(phase);
        // A task not run (a stop) left `Used::ZERO`: counted as nothing used, its time 0 too.
        // A refused pair is counted as refused beside the stretches, never as a zero one.
        for used in self.used.iter() {
            self.used_all.take_since(used);
        }
    }
}
