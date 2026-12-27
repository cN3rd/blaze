//! The command's own time (rule 17): every phase of one command in order, in nanoseconds on the
//! clock `main` is handed (rule 75), and inside the request each kind of effect summed. Written
//! as two lines of `.blaze/profile.txt`, so why a command took what it took is read, not
//! guessed. What happens after `main` returns (the runtime's teardown, the process exit) is
//! outside any clock this binary holds: the wall time less `in main` is start and exit.

use core::fmt;

use std::time::Instant;

pub(crate) mod byte_rows;

/// The most phases one command marks: `blaze test` and `blaze run` mark ~20 check phases plus
/// SDK resolution and start phases (`body_ids`, `test_prepare`, `test_open_suites`, `test_run`,
/// `program_run`); 64 leaves ample headroom so no phase is ever merged into the last row.
const MOST: usize = 64;

/// Structured `blaze build` (`--jit` or `--aot-experimental`) phase timings and counts persisted into
/// `.blaze/start.txt` by [`Phases`].
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct ExportProfile {
    pub is_jit: bool,
    pub front_ns: u64,
    pub verify_ns: u64,
    pub walk_ns: u64,
    pub lto_ns: u64,
    pub assemble_ns: u64,
    pub link_ns: u64,
    pub io_ns: u64,
    pub launcher_ns: u64,
    pub compiled: usize,
    pub cached: usize,
    pub edge_hits: usize,
    pub unkeyed: usize,
    pub stubs: usize,
    pub lto_times: blaze_ladder::run::make_one::export_lto::ExportLtoTimes,
    pub link_times: blaze_export::ExportLinkTimes,
    pub phase_telemetry: Option<crate::code_pool::PhaseSnapshot>,
}

pub struct Phases {
    began: Instant,
    last: Instant,
    /// From the process's start (its exec) to the driver's: the loader, the runtime's
    /// initialisers, and Rust std's start; `None` where the system
    /// would not say when the process began.
    before_runtime: Option<u64>,
    /// From the driver's start to `main`'s first line.
    before_main: u64,
    /// What the process used from its start to `main`'s first line (`proc_pid_rusage` and
    /// `getrusage` of the whole process, read at [`Phases::new`]): the CPU, instructions and
    /// page faults of the kernel's exec, dyld, and Rust std's start, all
    /// threads. It says which of `before_runtime` and `before_main` was work (user or system
    /// time), page-ins (major faults: read from disk; minor: mapped from the page cache, each
    /// also validated against the code signature on its first map), or a wait (wall less CPU).
    before_main_used: blaze_mem::meter::System,
    rows: [(&'static str, u64); MOST],
    len: usize,
    /// Inside the request: the machine's steps and each kind of effect performed, summed.
    pub request: Effects,
    /// The memory layer's system calls since the process began, when the frame's first chunk
    /// was taken ([`Phases::first_chunk`]).
    first_chunk: Option<Syscalls>,
    /// The same, when `main` began.
    at_main: Syscalls,
    /// The most each frame held over the request, once it answered.
    pub frames: Option<crate::work::HighWater>,
    /// How many names worlds the request made (names.rs `world`: 0 or 1): an edit's check reads
    /// the crate list in place and makes none (D114 rule 1, graph_payload.rs).
    pub worlds: u32,
    /// The records the request made, by kind, and the `CrateScope` records' sections: where
    /// the bytes written are (work.rs `answer_batch`).
    pub records: byte_rows::Records,
    /// `blaze run`'s closing count of code records (run_parent.rs `Tally`), on every run that
    /// started its program: the proof a repeat made nothing (its error-stream line is quiet then).
    pub(crate) code_records: Option<crate::run_parent::RunTally>,
    pub(crate) test_stats: Option<crate::jit_test_runner::TestExecutionStats>,
    /// `blaze run`'s parent's reads for its names records (run_names.rs `NamesRead`): the crates'
    /// records read in place, the bytes copied (0), the trees opened at their first read.
    pub(crate) run_names: Option<crate::run_names::NamesRead>,
    /// `blaze build` (`--jit` or `--aot-experimental`) phase timings and counts, written to `.blaze/start.txt`.
    pub(crate) export: Option<ExportProfile>,
    /// Bounded top-10 slowest and largest compiled functions from `blaze build` or `blaze run`,
    /// written to `.blaze/start.txt` and `--stats`.
    pub(crate) top_compile: Option<crate::compile_stats::CompileTopStats>,
    /// The cleanup line's part known before the commit after the answer (store/roots.rs
    /// `CleanupLine::before_commit`), for a profile written before that commit (main.rs).
    pub(crate) cleanup: Option<crate::store::roots::BeforeCommit>,
    /// Which stored answer the check started from, why its own was not, and the recoveries
    /// after a record of it went missing (engine_check.rs `BaseLine`).
    pub(crate) base: Option<crate::engine_check::BaseLine>,
    /// Cumulative source reuse across the targets of one build or check.
    pub(crate) multi_target: Option<crate::multi_target::MultiTargetStats>,
    /// The command's own frame, by what took its bytes ([`Phases::mark_in`], [`Phases::took`]).
    held: Held,
    /// What each phase used on this thread (D169), beside `rows`: the meter's difference of
    /// the snapshots at its two marks, or why the two are not a pair (the marks were on two
    /// threads, or the tests' meter switch was thrown between them: `blaze_mem::meter::Unpaired`).
    used: [Result<blaze_mem::meter::Used, blaze_mem::meter::Unpaired>; MOST],
    /// The meter at the last mark (at `Phases::new` before the first).
    meter: blaze_mem::meter::Meter,
    /// The command's own worker cell's waits at the last [`Phases::mark_cx`] (`ZERO` before
    /// the first: the cell is the command's, so the first phase marked this way takes every
    /// wait since the command began), and at the start of the last row once it began.
    /// Stretches on other threads, by what ran them ([`Phases::worked_used`]): the tasks'
    /// spread, counted beside the phases in the reconciliation.
    beside: [(&'static str, blaze_mem::meter::Spread); MOST_BESIDE],
    beside_len: usize,
}

/// The most kinds of other threads' stretches [`Phases::worked_used`] names; past it a kind
/// is added to the last row.
const MOST_BESIDE: usize = 8;

/// A share under this of the process's total is printed `UNACCOUNTED` (D169).
const ACCOUNTED_PERCENT: u64 = 95;

/// The most kinds [`Held`] names; past it a kind is added to the last row.
const MOST_KINDS: usize = 40;

/// The command frame's bytes by lifetime's evidence (rule 17): how many each phase took, and
/// inside the request how many each kind of effect and each kind of task took, with the times
/// it came and the main thread's nanoseconds in it. A frame only grows, so each number is the
/// frame's `used` at one boundary less its `used` at the one before: every byte is in one row.
#[derive(Clone, Copy)]
struct Held {
    /// The frame's `used` at the last phase marked, and at the last kind charged.
    phase_at: usize,
    kind_at: usize,
    /// When the last kind was charged.
    kind_since: Option<Instant>,
    phases: [u64; MOST],
    /// A kind's name, the bytes it took, the times it came, its nanoseconds.
    kinds: [(&'static str, u64, u64, u64); MOST_KINDS],
    len: usize,
    /// The frame's `used` and reserve when last seen.
    seen: (usize, usize),
}

type Syscalls = [(blaze_mem::syscalls::Kind, blaze_mem::syscalls::Calls); blaze_mem::syscalls::KINDS.len()];

/// One `memory` line: each kind of call made so far, as calls and nanoseconds.
fn memory_line(f: &mut fmt::Formatter<'_>, label: &str, calls: &Syscalls) -> fmt::Result {
    write!(f, "memory       {label}:")?;
    for (kind, c) in calls.iter().filter(|(_, c)| c.calls > 0) {
        write!(f, " {} {}x {} ns (most {})", kind.name(), c.calls, c.ns, c.max_ns)?;
    }
    writeln!(f)
}

/// Nanoseconds spent performing each kind of effect, and the machine's own steps.
#[derive(Clone, Copy, Default)]
pub struct Effects {
    pub steps: u64,
    pub gets: u64,
    pub puts: u64,
    pub runs: u64,
    pub publish: u64,
    pub prints: u64,
    /// `prints` by part (main.rs `draw`): what the drawing does with each finding is named,
    /// not guessed (rule 17).
    pub print_parts: PrintParts,
    pub write_last: u64,
}

/// The parts of the drawing, in the order it does them (ns).
#[derive(Clone, Copy, Default)]
pub struct PrintParts {
    /// Each finding's words and file said, then each placed in its file with its id
    /// (print.rs `list`, fix.rs `lengths`).
    pub listing: u64,
    /// The findings sorted by cause: the waited grouped by root, the counted kept.
    pub grouping: u64,
    /// The note lines: failures, causes, items and tasks not checked.
    pub notes: u64,
    /// The code's findings drawn, each file read again.
    pub findings: u64,
    /// The failures drawn last, with the count under each.
    pub roots: u64,
}

impl Phases {
    pub fn began(&self) -> Instant {
        self.began
    }

    pub fn new() -> Phases {
        let now = Instant::now();
        Phases {
            began: now,
            last: now,
            before_runtime: None,
            before_main: 0,
            before_main_used: blaze_mem::meter::Process::now().system,
            rows: [("", 0); MOST],
            len: 0,
            request: Effects::default(),
            first_chunk: None,
            at_main: blaze_mem::syscalls::snapshot(),
            frames: None,
            worlds: 0,
            records: byte_rows::Records::new(),
            code_records: None,
            test_stats: None,
            run_names: None,
            export: None,
            top_compile: None,
            cleanup: None,
            base: None,
            multi_target: None,
            held: Held { phase_at: 0, kind_at: 0, kind_since: None, phases: [0; MOST], kinds: [("", 0, 0, 0); MOST_KINDS], len: 0, seen: (0, 0) },
            used: [Ok(blaze_mem::meter::Used::ZERO); MOST],
            meter: blaze_mem::meter::Meter::now(),
            beside: [("", blaze_mem::meter::Spread::NONE); MOST_BESIDE],
            beside_len: 0,
        }
    }

    /// Resets the phase ledger for the next request in a resident daemon.
    pub fn reset(&mut self) {
        let now = Instant::now();
        self.began = now;
        self.last = now;
        self.before_runtime = None;
        self.before_main = 0;
        self.before_main_used = blaze_mem::meter::Process::now().system;
        self.len = 0;
        self.request = Effects::default();
        self.first_chunk = None;
        self.at_main = blaze_mem::syscalls::snapshot();
        self.frames = None;
        self.worlds = 0;
        self.records = byte_rows::Records::new();
        self.code_records = None;
        self.test_stats = None;
        self.run_names = None;
        self.export = None;
        self.top_compile = None;
        self.cleanup = None;
        self.base = None;
        self.multi_target = None;
        self.held = Held { phase_at: 0, kind_at: 0, kind_since: None, phases: [0; MOST], kinds: [("", 0, 0, 0); MOST_KINDS], len: 0, seen: (0, 0) };
        self.meter = blaze_mem::meter::Meter::now();
        self.beside = [("", blaze_mem::meter::Spread::NONE); MOST_BESIDE];
        self.beside_len = 0;
    }

    /// Stretches of `kind` that ran on threads other than this one (a pool's tasks on its
    /// workers), their spread: counted beside the phases when the profile reconciles against
    /// the process. A stretch on this thread is inside a phase already and is never given here.
    pub fn worked_used(&mut self, kind: &'static str, spread: &blaze_mem::meter::Spread) {
        let at = match self.beside[..self.beside_len].iter().position(|row| row.0 == kind) {
            Some(at) => at,
            None if self.beside_len < MOST_BESIDE => {
                if let Some(slot) = self.beside.get_mut(self.beside_len) {
                    *slot = (kind, blaze_mem::meter::Spread::NONE);
                }
                self.beside_len += 1;
                self.beside_len - 1
            }
            None => MOST_BESIDE - 1,
        };
        self.beside[at].1.join(spread);
    }

    /// [`Phases::mark`], and the bytes of the command's `frame` taken since the last phase
    /// marked so are the phase's.
    pub fn mark_in(&mut self, name: &'static str, frame: &blaze_mem::Frame) {
        let row = self.len.min(MOST - 1);
        self.mark(name);
        let used = frame.used();
        self.held.phases[row] += (used.saturating_sub(self.held.phase_at) as u64);
        self.held.phase_at = used;
        self.held.seen = (used, frame.reserved());
    }

    /// The bytes of the command's `frame` taken since the last call, and the main thread's time
    /// since it, are `kind`'s: an effect performed, a task run here, the machine's step. Called
    /// at every boundary inside the request, so the kinds' rows sum to the request's.
    pub fn took(&mut self, kind: &'static str, frame: &blaze_mem::Frame) {
        let now = Instant::now();
        let ns = self.held.kind_since.map_or(0, |since| nanos(now.duration_since(since)));
        self.held.kind_since = Some(now);
        let used = frame.used();
        let bytes = (used.saturating_sub(self.held.kind_at) as u64);
        self.held.kind_at = used;
        self.held.seen = (used, frame.reserved());
        self.charge(kind, bytes, ns);
    }

    /// A pooled task of `kind` took `ns` on its worker: a row beside the main thread's, with no
    /// bytes of the command's frame (a pooled task works in its own).
    pub fn worked(&mut self, kind: &'static str, ns: u64) {
        self.charge(kind, 0, ns);
    }

    /// The times `kind` was charged ([`Phases::took`], [`Phases::worked`]): 0 for one never seen.
    pub fn times(&self, kind: &'static str) -> u64 {
        self.held.kinds[..self.held.len].iter().find(|row| row.0 == kind).map_or(0, |row| row.2)
    }

    fn charge(&mut self, kind: &'static str, bytes: u64, ns: u64) {
        let at = match self.held.kinds[..self.held.len].iter().position(|row| row.0 == kind) {
            Some(at) => at,
            None if self.held.len < MOST_KINDS => {
                self.held.kinds[self.held.len].0 = kind;
                self.held.len += 1;
                self.held.len - 1
            }
            None => MOST_KINDS - 1,
        };
        let row = &mut self.held.kinds[at];
        row.1 += bytes;
        row.2 += 1;
        row.3 += ns;
    }

    /// The frame's first chunk is taken: marks it as a phase and keeps the memory layer's calls
    /// so far.
    pub fn first_chunk(&mut self) {
        self.mark("frame's first chunk");
        self.first_chunk = Some(blaze_mem::syscalls::snapshot());
    }

    pub fn now(&self) -> Instant {
        Instant::now()
    }

    /// Nanoseconds since `from`.
    pub fn since(&self, from: Instant) -> u64 {
        nanos(from.elapsed())
    }

    /// The phase `name` ended now: it took the time since the last mark. Past [`MOST`] the
    /// phase is added to the last row (named by a bound, never dropped).
    pub fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        let ns = nanos(now.duration_since(self.last));
        self.last = now;
        // The meter after the clock: the clock's read is the phase's, the meter's own read the
        // next one's (its cost, stated in blaze-meter's docs, is in some phase either way).
        let meter = blaze_mem::meter::Meter::now();
        let used = meter.since(&self.meter);
        self.meter = meter;
        match self.len < MOST {
            true => {
                self.rows[self.len] = (name, ns);
                self.used[self.len] = used;
                self.len += 1;
            }
            false => {
                self.rows[MOST - 1].1 += ns;
                self.used[MOST - 1] = match (self.used[MOST - 1], used) {
                    (Ok(have), Ok(new)) => Ok(have.plus(&new)),
                    (Err(why), _) | (_, Err(why)) => Err(why),
                };
            }
        }
    }

    /// Every phase's use summed, and every other thread's stretch given: what the meter
    /// accounts of the process.
    /// A phase whose pair was refused is not in it: the reconciliation then says what it misses.
    fn accounted(&self) -> blaze_mem::meter::Used {
        let mut sum = match self.used[..self.len].iter().flatten().next() {
            Some(first) => first.zero_like(),
            None => blaze_mem::meter::Used::ZERO,
        };
        for used in self.used[..self.len].iter().flatten() {
            sum = sum.plus(used);
        }
        for (_, spread) in &self.beside[..self.beside_len] {
            if spread.n > 0 {
                sum = sum.plus(&spread.sum);
            }
        }
        sum
    }

    /// Nanoseconds since `main` began.
    pub fn in_main(&self) -> u64 {
        self.since(self.began)
    }



    /// Prints `blaze run` / `blaze jit-exec` runtime JIT statistics and bounded top-10 compiled
    /// function tables to `err` when `--stats` is active.
    pub(crate) fn write_run_stats(&self, err: &mut dyn std::io::Write) -> Result<(), crate::CliError> {
        if let Some(stats) = self.test_stats {
            writeln!(err, "{stats}").map_err(crate::CliError::Out)?;
        }
        if let Some(tally) = self.code_records {
            writeln!(
                err,
                    "run jit: need_rpcs={} placed={} found={} made={} unkeyed={} make={}ms verify={}ms serve={}ms {}",
                    tally.codes.need_rpcs,
                    tally.start.placed,
                    tally.codes.found,
                    tally.codes.made,
                    tally.codes.unkeyed,
                    tally.codes.make_ns / 1_000_000,
                    tally.codes.verify_ns / 1_000_000,
                    tally.codes.need_serve_ns / 1_000_000,
                    run_cache_stats(&tally),
            ).map_err(crate::CliError::Out)?;
            writeln!(err, "blaze: {}", tally.lowerings).map_err(crate::CliError::Out)?;
        }
        if let Some(top) = self.top_compile.as_ref().filter(|top| !top.is_empty()) {
            let mut tables = blaze_own::cap::String::new();
            crate::compile_stats::format_top_fn_tables(&mut tables, top)
                .map_err(|_| crate::CliError::Text { what: "formatting the top functions by compile time" })?;
            for line in tables.as_str().lines() {
                writeln!(err, "{line}").map_err(crate::CliError::Out)?;
            }
        }
        Ok(())
    }

    pub(crate) fn write_multi_target_stats(&self, err: &mut dyn std::io::Write) -> Result<(), crate::CliError> {
        if let Some(stats) = self.multi_target.filter(|stats| stats.multi_target_count > 1) {
            writeln!(err, "{stats}").map_err(crate::CliError::Out)?;
        }
        Ok(())
    }
}

/// Keep the cache fields identical in stderr and the machine-readable profile.
fn run_cache_stats(tally: &crate::run_parent::RunTally) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        write!(
            f,
            "opt_hits={} opt_promoted={} opt_preloaded={} opt_cas_replayed={} opt_compiled={} \
             opt_rejected_target={} opt_rejected_dependency={} opt_malformed={} \
             boot_image_hit={} boot_image={} boot_miss={} boot_omitted={} boot_first_omission={} boot_publish={} quotient_hits={}",
            tally.opt_hits,
            tally.opt_promoted,
            tally.opt_preloaded,
            tally.opt_cas_replayed,
            tally.opt_compiled,
            tally.opt_rejected_target,
            tally.opt_rejected_dependency,
            tally.opt_malformed,
            tally.boot_image_hit,
            tally.boot_image.as_str(),
            tally.boot_miss.map_or("none", |reason| reason.as_str()),
            tally.boot_omitted,
            tally.boot_first_omission.map_or("none", |reason| reason.as_str()),
            tally.boot_publish.as_str(),
            tally.codes.quotient_hits,
        )?;
        if tally.codes.wave_resumed_jobs != 0 {
            write!(f, " wave_resumed_jobs={}", tally.codes.wave_resumed_jobs)?;
        }
        Ok(())
    })
}

fn nanos(d: core::time::Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

pub(crate) struct SwarmStats;

impl fmt::Display for SwarmStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cc = crate::native_cc_cache::snapshot_telemetry();
        for (name, count) in [
            ("native_cc_cache_hits", cc.hits),
            ("native_cc_cache_misses", cc.misses),
            ("native_cc_cache_bypasses", cc.bypasses),
        ] {
            if count != 0 {
                write!(f, " {name}={count}")?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for Phases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(stats) = crate::multi_target::active_stats().or(self.multi_target) {
            writeln!(f, "{stats}")?;
        }
        match self.before_runtime {
            Some(ns) => write!(f, "phases       process start to runtime start {ns} · runtime start to main {}", self.before_main)?,
            None => write!(f, "phases       process start unknown · runtime start to main {}", self.before_main)?,
        }
        for (name, ns) in &self.rows[..self.len] {
            write!(f, " · {name} {ns}")?;
        }
        writeln!(
            f,
            " · in main {} (ns; the profile's own write and exit are after this line){}",
            self.in_main(),
            SwarmStats
        )?;
        // Where the time before `main` went, as the process's own counters say (all threads,
        // from its start): CPU against the wall above is work; the rest a wait or a page-in.
        let used = self.before_main_used;
        write!(f, "before main  ")?;
        for (name, reading) in [
            ("user ns", used.user_ns),
            ("system ns", used.system_ns),
            ("instructions", used.instructions),
            ("minor faults", used.minor_faults),
            ("major faults", used.major_faults),
        ] {
            match reading {
                blaze_mem::meter::Reading::Got(n) => write!(f, "{name} {n} · ")?,
                blaze_mem::meter::Reading::Unavailable(why) => write!(f, "{name} unread ({why:?}) · ")?,
            }
        }
        writeln!(f, "(the process's own counters from its start to main's first line)")?;
        // D169: what each phase used, one line a phase, only its counters that are not zero.
        for ((name, _), used) in self.rows[..self.len].iter().zip(self.used.iter()) {
            match used {
                Ok(used) => writeln!(f, "phase used   {name}: {used}")?,
                Err(why) => writeln!(f, "phase used   {name}: not metered: {why}")?,
            }
        }
        for (kind, spread) in &self.beside[..self.beside_len] {
            writeln!(f, "beside       {kind}, {} stretches on other threads: {}", spread.n, spread.sum)?;
            if let Some(why) = spread.first_unpaired {
                writeln!(f, "             {} stretches not metered, the first: {why}", spread.unpaired)?;
            }
            writeln!(f, "             the mean one: {}", spread.mean())?;
            writeln!(f, "             each counter's most: {}", spread.most)?;
        }
        let accounted = self.accounted();
        let tag_snap = blaze_mem::tag::snapshot();
        reconciled(f, &accounted, &blaze_mem::meter::Process::now(), &tag_snap)?;
        floors(f, &accounted, &self.used[..self.len])?;
        writeln!(f, "names        worlds made {}", self.worlds)?;
        let r = self.request;
        writeln!(
            f,
            "request      steps {} gets {} puts {} runs {} publish {} prints {} write last {} (ns)",
            r.steps, r.gets, r.puts, r.runs, r.publish, r.prints, r.write_last
        )?;
        let p = r.print_parts;
        writeln!(f, "prints       listing {} grouping {} notes {} findings {} roots {} (ns)", p.listing, p.grouping, p.notes, p.findings, p.roots)?;
        if let Some(h) = self.frames {
            writeln!(
                f,
                "frames       most held (bytes): request {} · a task's scratch {} · a batch's records {} · a crate scope {} · a file's body job {}",
                h.request, h.scratch, h.batch, h.scope, h.bodies
            )?;
            write!(f, "{}", h.tasks)?;
            write!(f, "{}", h.scope_bytes)?;
        }
        write!(f, "{}", self.records)?;
        if let Some(stats) = self.test_stats {
            writeln!(f, "{stats}")?;
        }
        if let Some(tally) = self.code_records {
            writeln!(f, "run          {}", tally.codes)?;
            writeln!(f, "run          {}", tally.start)?;
            writeln!(
                f,
                "run jit      need_rpcs={} placed={} found={} made={} make_ms={} verify_ms={} serve_ms={} {}",
                tally.codes.need_rpcs,
                tally.start.placed,
                tally.codes.found,
                tally.codes.made,
                tally.codes.make_ns / 1_000_000,
                tally.codes.verify_ns / 1_000_000,
                tally.codes.need_serve_ns / 1_000_000,
                run_cache_stats(&tally),
            )?;
            writeln!(
                f,
                "run phases   pre_front_ms={} jit_loop_ms={} post_boot_image_ms={}",
                tally.pre_front_ms,
                tally.jit_loop_ms,
                tally.post_boot_image_ms,
            )?;
            writeln!(f, "run          {}", tally.lowerings)?;
            if let Some(walk) = tally.walk {
                writeln!(f, "run walk     {walk}")?;
            }
            if let Some(files) = tally.telemetry {
                writeln!(f, "run          {files}")?;
            }
        }
        if let Some(read) = self.run_names {
            writeln!(f, "run          {read}")?;
        }
        if let Some(exp) = self.export {
            if exp.is_jit {
                writeln!(
                    f,
                    "build phases mode=jit front={}ms launcher={}ms io={}ms",
                    exp.front_ns / 1_000_000,
                    exp.launcher_ns / 1_000_000,
                    exp.io_ns / 1_000_000,
                )?;
            } else {
                writeln!(
                    f,
                    "build phases mode=aot front={}ms walk={}ms (verify={}ms) lto={}ms assemble={}ms link={}ms io={}ms (compiled={} cached={} edge_hits={} unkeyed={} stubs={})",
                    exp.front_ns / 1_000_000,
                    exp.walk_ns / 1_000_000,
                    exp.verify_ns / 1_000_000,
                    exp.lto_ns / 1_000_000,
                    exp.assemble_ns / 1_000_000,
                    exp.link_ns / 1_000_000,
                    exp.io_ns / 1_000_000,
                    exp.compiled,
                    exp.cached,
                    exp.edge_hits,
                    exp.unkeyed,
                    exp.stubs,
                )?;
                let lt = exp.lto_times;
                let lir_total = lt.lir_hits.saturating_add(lt.lir_misses);
                let emit_total = lt.emit_hits.saturating_add(lt.emit_misses);
                let direct_total = lt.direct_isel_hits.saturating_add(lt.direct_isel_unsupported);
                writeln!(
                    f,
                    "lto phases   bfs={}ms pgo={}ms inline={}ms prep={}ms emit={}ms (lir_hit={}/{lir_total} emit_hit={}/{emit_total} lto_thin_cache_hits={} lto_thin_recompiled={} hot_opt={} mid_opt={} cold_fast={} direct_isel={}/{direct_total} lir_dedup={})",
                    lt.bfs_ns / 1_000_000,
                    lt.pgo_ns / 1_000_000,
                    lt.inline_ns / 1_000_000,
                    lt.prep_ns / 1_000_000,
                    lt.emit_ns / 1_000_000,
                    lt.lir_hits,
                    lt.emit_hits,
                    lt.lto_thin_cache_hits,
                    lt.lto_thin_recompiled,
                    lt.hot_pgo_opt_bodies,
                    lt.mid_opt_bodies,
                    lt.cold_fast_bodies,
                    lt.direct_isel_hits,
                    lt.pre_emit_lir_dedup_folded,
                )?;
                let lk = exp.link_times;
                writeln!(
                    f,
                    "link phases  assemble={}ms eh_room={}ms order={}ms fold={}ms reloc={}ms fixups={}ms eh={}ms write={}ms uuid={}ms sign={}ms io={}ms aot_io_backend={} aot_parallel_mmap_atoms={} aot_in_place_patched_atoms={} aot_full_relink_count={}",
                    exp.assemble_ns / 1_000_000,
                    lk.eh_room_ns / 1_000_000,
                    lk.order_ns / 1_000_000,
                    lk.fold_ns / 1_000_000,
                    lk.reloc_ns / 1_000_000,
                    lk.fixups_ns / 1_000_000,
                    lk.eh_sections_ns / 1_000_000,
                    lk.write_ns / 1_000_000,
                    lk.uuid_ns / 1_000_000,
                    lk.sign_ns / 1_000_000,
                    exp.io_ns / 1_000_000,
                    lk.aot_io_backend.name(),
                    lk.aot_parallel_mmap_atoms,
                    lk.aot_in_place_patched_atoms,
                    lk.aot_full_relink_count,
                )?;
            }
            if let Some(snap) = exp.phase_telemetry.filter(|snap| snap.has_activity()) {
                crate::code_pool::format_profile_phase_line(&snap, "phase ticks  ", f)?;
                writeln!(f)?;
            }
        }
        if let Some(top) = self.top_compile.as_ref().filter(|top| !top.is_empty()) {
            crate::compile_stats::format_top_fn_tables(f, top)?;
        }
        if let Some(cleanup) = self.cleanup {
            writeln!(f, "{cleanup}")?;
        }
        if let Some(base) = &self.base {
            writeln!(f, "{base}")?;
        }
        let held = &self.held;
        write!(f, "frame        the command's frame: {} of {} bytes used · by phase (bytes):", held.seen.0, held.seen.1)?;
        for ((name, _), bytes) in self.rows[..self.len].iter().zip(held.phases.iter()).filter(|(_, bytes)| **bytes > 0) {
            write!(f, " · {name} {bytes}")?;
        }
        writeln!(f)?;
        write!(f, "frame        inside the request, by what took them (bytes, times, main thread ns):")?;
        for (kind, bytes, times, ns) in held.kinds[..held.len].iter() {
            write!(f, " · {kind} {bytes} {times}x {ns}")?;
        }
        writeln!(f)?;
        memory_line(f, "by main", &self.at_main)?;
        if let Some(calls) = &self.first_chunk {
            memory_line(f, "by the first chunk", calls)?;
        }
        memory_line(f, "by the profile", &blaze_mem::syscalls::snapshot())?;
        let bulk = crate::source_io::workspace_bulk_stats();
        if (bulk.fixed_reads | bulk.fixed_writes | bulk.mmap_ro_maps | bulk.short_io_retries) != 0 {
            writeln!(
                f,
                "bulk_io      fixed_reads={} fixed_writes={} mmap_ro_maps={} short_io_retries={}",
                bulk.fixed_reads, bulk.fixed_writes, bulk.mmap_ro_maps, bulk.short_io_retries,
            )?;
        }
        held_line(f, &tag_snap)
    }
}

/// The reconciliation (D169): each counter the process keeps in all, against what the phases
/// and the stretches beside them accounted; a share under [`ACCOUNTED_PERCENT`] is a line of
/// its own, `UNACCOUNTED <counter>: <amount>`. The process's heap is blaze-mem's churn, folded
/// a batch at a time per thread (counted.rs), so it may trail the meter's by a batch a thread.
fn reconciled(
    f: &mut fmt::Formatter<'_>,
    accounted: &blaze_mem::meter::Used,
    process: &blaze_mem::meter::Process,
    s: &blaze_mem::tag::Snapshot,
) -> fmt::Result {
    use blaze_mem::meter::{Bytes, Count, Large, Ns, Reading};
    let heap = blaze_mem::Tag::ALL.iter().fold(s.heap_outside_allocated, |sum, tag| sum.saturating_add(s.get(*tag).heap_allocated));
    let a = accounted.system;
    let p = process.system;
    #[derive(Clone, Copy)]
    enum Unit {
        Count,
        Bytes,
        Ns,
    }
    let rows: [(&str, Reading, Reading, Unit); 6] = [
        ("instr", a.instructions, p.instructions, Unit::Count),
        ("cycles", a.cycles, p.cycles, Unit::Count),
        ("user", a.user_ns, p.user_ns, Unit::Ns),
        ("sys", a.system_ns, p.system_ns, Unit::Ns),
        ("faults", a.faults(), p.faults(), Unit::Count),
        ("heap bytes", Reading::Got(accounted.count(Count::HeapBytes)), Reading::Got(heap), Unit::Bytes),
    ];
    let amount = |f: &mut fmt::Formatter<'_>, unit: Unit, n: u64| match unit {
        Unit::Count => write!(f, "{}", Large(n)),
        Unit::Bytes => write!(f, "{}", Bytes(n)),
        Unit::Ns => write!(f, "{}", Ns(n)),
    };
    write!(f, "meter        accounted of the process's totals:")?;
    let mut short: [Option<(&str, u64, Unit)>; 6] = [None; 6];
    for (at, (name, got, all, unit)) in rows.iter().enumerate() {
        match (got, all) {
            (Reading::Got(got), Reading::Got(all)) => {
                write!(f, " · {name} ")?;
                amount(f, *unit, *got)?;
                write!(f, " of ")?;
                amount(f, *unit, *all)?;
                let percent = if *all == 0 { 100 } else { got.saturating_mul(100) / all };
                write!(f, " ({percent}%)")?;
                if percent < ACCOUNTED_PERCENT {
                    short[at] = Some((name, all.saturating_sub(*got), *unit));
                }
            }
            (Reading::Unavailable(why), _) | (_, Reading::Unavailable(why)) => write!(f, " · {name} unavailable ({})", why.says())?,
        }
    }
    match process.most_resident {
        Reading::Got(bytes) => writeln!(f, " · most resident {}", Bytes(bytes))?,
        Reading::Unavailable(why) => writeln!(f, " · most resident unavailable ({})", why.says())?,
    }
    for (name, missing, unit) in short.iter().flatten() {
        write!(f, "UNACCOUNTED {name}: ")?;
        amount(f, *unit, *missing)?;
        writeln!(f)?;
    }
    Ok(())
}

/// D168's floors, each with its floor: store asks answered again (asks less keys that reached
/// the store, floor 0); heads listed (no counter yet: said so, never 0); heap bytes kept past
/// the phases on this thread (allocated less freed over every metered phase, floor 0; signed,
/// as the thread may free what other threads allocated: `-` then, never a saturated 0).
fn floors(f: &mut fmt::Formatter<'_>, accounted: &blaze_mem::meter::Used, phases: &[Result<blaze_mem::meter::Used, blaze_mem::meter::Unpaired>]) -> fmt::Result {
    use blaze_mem::meter::{Bytes, Count, Grouped};
    let repeat = accounted.count(Count::StoreGets).saturating_sub(accounted.count(Count::StoreKeys));
    let kept: i128 = phases.iter().flatten().map(blaze_mem::meter::Used::heap_kept).sum();
    let sign = if kept < 0 { "-" } else { "" };
    writeln!(
        f,
        "floors       repeat store asks {} (floor 0) · heads listed: not metered · heap kept past the phases on the command's thread {sign}{} (floor 0)",
        Grouped(repeat),
        Bytes(u64::try_from(kept.unsigned_abs()).unwrap_or(u64::MAX))
    )
}

/// The `memory held` line: where the command's peak footprint can sit, each number blaze-mem's
/// own counter (rule 17: a peak the task frames do not explain is named by its holder). The
/// regions' committed bytes at most and now, what of them is purged (out of the footprint), each
/// tag's most held in regions and in the global heap, the global heap outside any tag now, and
/// what the global allocator says it committed. High waters are each their own counter's, not
/// one instant's: a tag whose high water nears the command's peak footprint holds it.
fn held_line(f: &mut fmt::Formatter<'_>, s: &blaze_mem::tag::Snapshot) -> fmt::Result {
    write!(
        f,
        "memory       held (bytes): regions committed most {} now {} purged {} · global heap outside tags most {} now {} (allocated {} freed {}) · global allocator committed {}",
        s.committed_high_water,
        s.committed,
        s.purged,
        blaze_mem::tag::heap_outside_high_water(),
        s.heap_outside,
        s.heap_outside_allocated,
        s.heap_outside_freed,
        s.heap_committed.map_or(-1, i128::from),
    )?;
    write!(f, " · by tag (most in regions, most in the heap):")?;
    for tag in blaze_mem::Tag::ALL {
        let c = s.get(tag);
        if c.high_water > 0 || c.heap_high_water > 0 {
            write!(f, " · {tag} {} {}", c.high_water, c.heap_high_water)?;
        }
    }
    writeln!(f)
}

#[cfg(test)]
mod tests {
    use super::Phases;
    use crate::boot_image::{BootImageMissReason, BootImageOutcome, BootImagePublishOutcome};
    use crate::run_parent::{Built, ListHeld, RunTally, StartTally, Tally};
    use blaze_ladder::run::make_one::LoweringCounts;

    #[test]
    fn run_stats_and_profile_print_lowerings_and_cache_outcomes() {
        let mut phases = Phases::new();
        let start = StartTally { placed: 5, answered: 7, data: 0, positioned: 0, resolved: 2, built: Built::Head, held: ListHeld::None };
        let lowerings = LoweringCounts { bodies_lowered: 7, lower_again: 2, forks: 1, typing: None };
        let mut codes = Tally::default();
        codes.found = 5;
        codes.made = 2;
        codes.need_rpcs = 4;
        codes.quotient_hits = 11;
        codes.make_ns = 12_000_000;
        codes.verify_ns = 3_000_000;
        codes.need_serve_ns = 15_000_000;
        phases.code_records = Some(RunTally {
            codes,
            start,
            lowerings,
            walk: None,
            telemetry: None,
            boot_image_hit: true,
            boot_image: BootImageOutcome::Reused,
            boot_miss: None,
            boot_omitted: 1,
            boot_first_omission: Some(BootImageMissReason::MissingVtable),
            boot_publish: BootImagePublishOutcome::Unchanged,
            opt_hits: 3,
            opt_promoted: 0,
            opt_preloaded: 3,
            opt_cas_replayed: 0,
            opt_compiled: 0,
            opt_rejected_target: 0,
            opt_rejected_dependency: 0,
            opt_malformed: 0,
            pre_front_ms: 4,
            jit_loop_ms: 15,
            post_boot_image_ms: 2,
        });
        phases.export = Some(super::ExportProfile {
            is_jit: false,
            front_ns: 10_000_000,
            verify_ns: 20_000_000,
            walk_ns: 50_000_000,
            lto_ns: 30_000_000,
            assemble_ns: 5_000_000,
            link_ns: 15_000_000,
            io_ns: 2_000_000,
            launcher_ns: 0,
            compiled: 12,
            cached: 100,
            edge_hits: 80,
            unkeyed: 1,
            stubs: 0,
            link_times: blaze_export::ExportLinkTimes {
                aot_io_backend: blaze_export::BulkIoBackend::LinuxPwriteFallback,
                aot_parallel_mmap_atoms: 12,
                aot_in_place_patched_atoms: 0,
                aot_full_relink_count: 1,
                ..blaze_export::ExportLinkTimes::default()
            },
            ..super::ExportProfile::default()
        });
        let mut top = crate::compile_stats::CompileTopStats::new_in(blaze_own::testing::heap().shared());
        top.record_key(&crate::compile_stats::FnCompileKey {
            name: "demo::hot_fn",
            lower_ns: 4_000_000,
            lower_breakdown: crate::compile_stats::zero_lower_breakdown(),
            build_ns: 6_000_000,
            emit_ns: 2_000_000,
            insts: 400,
            blocks: 12,
            frame_estimate: 4096,
            entry_bytes: 1024,
        });
        phases.top_compile = Some(top);

        let profile = std::format!("{phases}");
        assert!(profile.lines().any(|line| line == "run          bodies lowered 7, lower_again calls 2, forks 1"), "{profile}");
        let reused = "opt_hits=3 opt_promoted=0 opt_preloaded=3 opt_cas_replayed=0 opt_compiled=0 \
                      opt_rejected_target=0 opt_rejected_dependency=0 opt_malformed=0 \
                      boot_image_hit=true boot_image=reused boot_miss=none boot_omitted=1 boot_first_omission=missing_vtable boot_publish=unchanged quotient_hits=11";
        let profile_line = std::format!("run jit      need_rpcs=4 placed=5 found=5 made=2 make_ms=12 verify_ms=3 serve_ms=15 {reused}");
        assert!(profile.lines().any(|line| line == profile_line.as_str()), "{profile}");
        assert!(profile.contains("build phases mode=aot front=10ms walk=50ms (verify=20ms) lto=30ms assemble=5ms link=15ms io=2ms"), "{profile}");
        assert!(profile.contains("lto phases   bfs=0ms"), "{profile}");
        assert!(profile.contains("link phases  assemble=5ms"), "{profile}");
        assert!(profile.contains("aot_io_backend=linux-pwrite-fallback aot_parallel_mmap_atoms=12 aot_in_place_patched_atoms=0 aot_full_relink_count=1"), "{profile}");
        assert!(profile.contains("demo::hot_fn"), "{profile}");

        let mut output = std::vec::Vec::new();
        phases.write_run_stats(&mut output).unwrap();
        let stderr = std::string::String::from_utf8(output).expect("UTF-8 stats");
        let stats_line = std::format!("run jit: need_rpcs=4 placed=5 found=5 made=2 unkeyed=0 make=12ms verify=3ms serve=15ms {reused}");
        assert!(stderr.lines().any(|line| line == stats_line.as_str()), "{stderr}");
        assert!(stderr.contains("blaze: bodies lowered 7, lower_again calls 2, forks 1\n"), "{stderr}");
        assert!(stderr.contains("demo::hot_fn"), "{stderr}");

        let tally = phases.code_records.as_mut().expect("run tally");
        tally.boot_image_hit = false;
        tally.boot_image = BootImageOutcome::Rebuilt;
        tally.boot_miss = Some(BootImageMissReason::MissingManifest);
        tally.boot_omitted = 0;
        tally.boot_first_omission = None;
        tally.boot_publish = BootImagePublishOutcome::Published;
        tally.opt_preloaded = 2;
        tally.opt_promoted = 3;
        tally.opt_cas_replayed = 1;
        tally.opt_compiled = 2;
        tally.opt_rejected_target = 4;
        tally.opt_rejected_dependency = 5;
        tally.opt_malformed = 6;
        tally.codes.quotient_hits = 0;
        tally.codes.wave_resumed_jobs = 8;
        assert_eq!(
            std::format!("{}", super::run_cache_stats(tally)),
            "opt_hits=3 opt_promoted=3 opt_preloaded=2 opt_cas_replayed=1 opt_compiled=2 \
             opt_rejected_target=4 opt_rejected_dependency=5 opt_malformed=6 \
             boot_image_hit=false boot_image=rebuilt boot_miss=missing_manifest boot_omitted=0 boot_first_omission=none boot_publish=published quotient_hits=0 wave_resumed_jobs=8",
        );
    }

    #[test]
    fn reset_clears_beside_slots() {
        let mut p = Phases::new();
        let mut spread = blaze_mem::meter::Spread::NONE;
        spread.n = 1;
        p.worked_used("bodies", &spread);
        assert_eq!(p.beside_len, 1);
        assert_eq!(p.beside[0].1.n, 1);
        p.reset();
        assert_eq!(p.beside_len, 0);
        assert_eq!(p.beside[0].1.n, 0);
        p.worked_used("bodies", &spread);
        assert_eq!(p.beside_len, 1);
        assert_eq!(p.beside[0].1.n, 1);
    }

    #[test]
    fn start_phases_past_twenty_four_are_recorded_individually() {
        let mut phases = Phases::new();
        for _ in 0..23 {
            phases.mark("check_phase");
        }
        phases.mark("test_open_suites");
        phases.mark("test_run");
        phases.mark("program_run");
        assert_eq!(phases.len, 26);
        assert_eq!(phases.rows[23].0, "test_open_suites");
        assert_eq!(phases.rows[24].0, "test_run");
        assert_eq!(phases.rows[25].0, "program_run");
        let profile = std::format!("{phases}");
        assert!(profile.contains("phase used   test_open_suites:"), "{profile}");
        assert!(profile.contains("phase used   test_run:"), "{profile}");
        assert!(profile.contains("phase used   program_run:"), "{profile}");
    }

    #[test]
    fn in_main_tracks_elapsed_time() {
        let phases = Phases::new();
        let before = phases.in_main();
        std::thread::sleep(core::time::Duration::from_millis(5));
        let after = phases.in_main();
        assert!(after >= before.saturating_add(5_000_000), "expected >= 5ms elapsed, got {before} -> {after}");
    }
}
