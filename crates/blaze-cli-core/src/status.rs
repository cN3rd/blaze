//! Product-domain status events shared by command drivers and the CLI.

/// Execution tier for a JIT compilation worker.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum JitTier {
    Jit,
    Opt,
}

use core::fmt;

fn copy_prefix(dst: &mut [u8], src: &str, limit: usize) -> usize {
    let mut end = src.len().min(dst.len()).min(limit);
    while !src.is_char_boundary(end) {
        end -= 1;
    }
    let (Some(target), Some(prefix)) = (dst.get_mut(..end), src.get(..end)) else { return 0 };
    target.copy_from_slice(prefix.as_bytes());
    end
}

fn stored_str(bytes: &[u8], len: usize) -> &str {
    bytes.get(..len).and_then(|s| core::str::from_utf8(s).ok()).unwrap_or("")
}

/// The command whose build this is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Command {
    Build,
    Check,
    Run,
    Test,
    /// `doc`, `bench`, any other command that builds: shown as a build.
    Other,
}

impl Command {
    pub const fn word(self) -> &'static str {
        match self {
            Command::Build | Command::Other => "build",
            Command::Check => "check",
            Command::Run => "run",
            Command::Test => "test",
        }
    }
}

/// Maximum build phases shown in the pipeline bar.
pub const MAX_PHASES: usize = 10;
/// Maximum crates (active + blocked frontier) kept in a [`DashboardSnapshot`].
pub const MAX_CRATES: usize = 24;
/// Maximum active worker lanes kept in a [`DashboardSnapshot`].
pub const MAX_WORKERS: usize = 64;
/// Maximum slowest items shown in the bottom strip.
pub const MAX_SLOWEST: usize = 8;
/// Maximum UTF-8 bytes for a phase name.
pub const PHASE_NAME_BYTES: usize = 24;
/// Maximum UTF-8 bytes for a crate name.
pub const CRATE_NAME_BYTES: usize = 48;
/// Maximum UTF-8 bytes for a wait-reason target (`build.rs(...)` / `dep(...)`).
pub const WAIT_DETAIL_BYTES: usize = 48;
/// Maximum UTF-8 bytes for a worker task label.
pub const WORKER_LABEL_BYTES: usize = 96;
/// Maximum UTF-8 bytes for a slowest-item label.
pub const SLOW_LABEL_BYTES: usize = 64;
/// Maximum UTF-8 bytes for an optional live viewer URL.
pub const URL_BYTES: usize = 96;
/// Maximum UTF-8 bytes for an optional top root-cause hint.
pub const ROOT_CAUSE_BYTES: usize = 96;

/// Stack-allocated UTF-8 string of at most `N` bytes (`N <= 255`), zero-padded so derived
/// `PartialEq`/`Eq` is exact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FixedStr<const N: usize> {
    bytes: [u8; N],
    len: u8,
}

impl<const N: usize> FixedStr<N> {
    /// Empty string constant.
    pub const EMPTY: Self = Self { bytes: [0; N], len: 0 };

    /// Copies the longest valid UTF-8 prefix of `src` that fits in `N` bytes (capped at 255).
    pub fn new(src: &str) -> Self {
        let mut out = Self::EMPTY;
        let len = copy_prefix(&mut out.bytes, src, usize::from(u8::MAX));
        out.len = u8::try_from(len).unwrap_or(0);
        out
    }

    /// Borrowed UTF-8 slice.
    pub fn as_str(&self) -> &str {
        stored_str(&self.bytes, usize::from(self.len))
    }

    pub(super) fn nonempty(&self) -> Option<&str> {
        (!self.is_empty()).then(|| self.as_str())
    }

    /// Whether zero bytes are stored.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<const N: usize> fmt::Display for FixedStr<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lifecycle state of one build phase in the pipeline bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PhaseState {
    Done,
    Active,
    Blocked,
    Pending,
}

/// Progress of one pipeline phase (`fetch`, `build.rs`, `names`, `bodies`, `codegen`, `link`...).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PhaseProgress {
    pub name: FixedStr<PHASE_NAME_BYTES>,
    pub state: PhaseState,
    pub done: u32,
    pub total: u32,
    pub elapsed_ms: u64,
}

impl PhaseProgress {
    pub const EMPTY: Self = Self {
        name: FixedStr::EMPTY,
        state: PhaseState::Pending,
        done: 0,
        total: 0,
        elapsed_ms: 0,
    };

    pub fn new(name: &str, state: PhaseState, done: u32, total: u32, elapsed_ms: u64) -> Self {
        Self { name: FixedStr::new(name), state, done, total, elapsed_ms }
    }
}

impl Default for PhaseProgress {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Why a frontier crate is waiting rather than actively compiling.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WaitReason {
    /// Actively executing; not blocked.
    #[default]
    None,
    /// Blocked on an external `build.rs` script (`← build.rs(<name>)`).
    BuildScript(FixedStr<WAIT_DETAIL_BYTES>),
    /// Blocked on an upstream crate dependency (`← dep(<name>)`).
    Dep(FixedStr<WAIT_DETAIL_BYTES>),
    /// Blocked on a proc-macro crate (`← proc-mac(<name>)`).
    ProcMacro(FixedStr<WAIT_DETAIL_BYTES>),
    /// Blocked on fetching source (`← fetch(<name>)`).
    Fetch(FixedStr<WAIT_DETAIL_BYTES>),
}

impl WaitReason {
    pub fn build_script(detail: &str) -> Self {
        Self::BuildScript(FixedStr::new(detail))
    }

    pub fn dep(detail: &str) -> Self {
        Self::Dep(FixedStr::new(detail))
    }

    pub fn proc_macro(detail: &str) -> Self {
        Self::ProcMacro(FixedStr::new(detail))
    }

    pub fn fetch(detail: &str) -> Self {
        Self::Fetch(FixedStr::new(detail))
    }

    pub const fn is_blocked(&self) -> bool {
        !matches!(self, WaitReason::None)
    }
}

/// Progress or frontier wait state of one crate in the left pane.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CrateProgress {
    pub name: FixedStr<CRATE_NAME_BYTES>,
    pub done: u32,
    pub total: u32,
    pub elapsed_ms: u64,
    pub active_workers: u16,
    pub wait: WaitReason,
}

impl CrateProgress {
    pub const EMPTY: Self = Self {
        name: FixedStr::EMPTY,
        done: 0,
        total: 0,
        elapsed_ms: 0,
        active_workers: 0,
        wait: WaitReason::None,
    };

    pub fn active(name: &str, done: u32, total: u32, elapsed_ms: u64, active_workers: u16) -> Self {
        Self {
            name: FixedStr::new(name),
            done,
            total,
            elapsed_ms,
            active_workers,
            wait: WaitReason::None,
        }
    }

    pub fn blocked(name: &str, elapsed_ms: u64, wait: WaitReason) -> Self {
        Self { name: FixedStr::new(name), done: 0, total: 0, elapsed_ms, active_workers: 0, wait }
    }
}

impl Default for CrateProgress {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// One active worker lane shown in the right pane (or top stacked section in medium mode).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WorkerLane {
    pub kind: WorkKind,
    pub crate_name: FixedStr<CRATE_NAME_BYTES>,
    pub label: FixedStr<WORKER_LABEL_BYTES>,
    pub elapsed_ms: u64,
}

impl WorkerLane {
    pub const EMPTY: Self = Self {
        kind: WorkKind::Blaze,
        crate_name: FixedStr::EMPTY,
        label: FixedStr::EMPTY,
        elapsed_ms: 0,
    };

    pub fn new(kind: WorkKind, crate_name: &str, label: &str, elapsed_ms: u64) -> Self {
        Self {
            kind,
            crate_name: FixedStr::new(crate_name),
            label: FixedStr::new(label),
            elapsed_ms,
        }
    }
}

impl Default for WorkerLane {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// One slowest completed or running item shown in the bottom strip.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SlowItem {
    pub kind: WorkKind,
    pub label: FixedStr<SLOW_LABEL_BYTES>,
    pub elapsed_ms: u64,
}

impl SlowItem {
    pub const EMPTY: Self = Self { kind: WorkKind::Blaze, label: FixedStr::EMPTY, elapsed_ms: 0 };

    pub fn new(kind: WorkKind, label: &str, elapsed_ms: u64) -> Self {
        Self { kind, label: FixedStr::new(label), elapsed_ms }
    }
}

impl Default for SlowItem {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Fixed-capacity build progress snapshot carried by [`Step::Dashboard`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DashboardSnapshot {
    /// Concise active verb (`"checking"`, `"building"`, `"linking"`, `"testing"`).
    pub verb: &'static str,
    /// Snapshot elapsed time in milliseconds.
    pub elapsed_ms: u64,
    /// Completed work items so far.
    pub done: u32,
    /// Total planned work items so far.
    pub total: u32,
    /// Upper bound (`0..=100` percent) on rendered progress while downstream phases remain
    /// unplanned; `100` removes the cap.
    pub progress_cap: u8,
    /// Completed items satisfied from the cache/store.
    pub cached_count: u32,
    /// Currently active worker count.
    pub active_workers: u16,
    /// Total available worker threads/cores (`0` falls back to [`Step::Workers`]).
    pub total_workers: u16,
    /// Current process RSS / memory footprint in bytes (`0` = omitted).
    pub rss_bytes: u64,
    /// Peak process RSS / memory footprint in bytes (`0` = omitted).
    pub peak_rss_bytes: u64,
    /// Pipeline phases (`0..=MAX_PHASES`).
    pub phases: [PhaseProgress; MAX_PHASES],
    pub phase_count: u8,
    /// Active and blocked frontier crates (`0..=MAX_CRATES`).
    pub crates: [CrateProgress; MAX_CRATES],
    pub crate_count: u8,
    /// Active worker lanes (`0..=MAX_WORKERS`).
    pub workers: [WorkerLane; MAX_WORKERS],
    pub worker_count: u8,
    /// Slowest items (`0..=MAX_SLOWEST`).
    pub slowest: [SlowItem; MAX_SLOWEST],
    pub slowest_count: u8,
    /// Diagnostic error count so far.
    pub errors: u32,
    /// Diagnostic warning count so far.
    pub warnings: u32,
    /// Optional live trace viewer URL (empty = omitted).
    pub viewer_url: FixedStr<URL_BYTES>,
    /// Optional top root-cause / stall hint (empty = omitted).
    pub top_root_cause: FixedStr<ROOT_CAUSE_BYTES>,
    /// Live per-core CPU and per-worker-slot utilization telemetry (`CoreUtilization::EMPTY` = omitted).
    pub core_util: CoreUtilization,
}

pub(super) fn push_row<T>(rows: &mut [T], count: &mut u8, item: T) -> bool {
    let Some(slot) = rows.get_mut(usize::from(*count)) else {
        return false;
    };
    *slot = item;
    *count = count.saturating_add(1);
    true
}

impl DashboardSnapshot {
    /// Empty snapshot with `progress_cap = 100` (uncapped).
    pub const EMPTY: Self = Self {
        verb: "building",
        elapsed_ms: 0,
        done: 0,
        total: 0,
        progress_cap: 100,
        cached_count: 0,
        active_workers: 0,
        total_workers: 0,
        rss_bytes: 0,
        peak_rss_bytes: 0,
        phases: [PhaseProgress::EMPTY; MAX_PHASES],
        phase_count: 0,
        crates: [CrateProgress::EMPTY; MAX_CRATES],
        crate_count: 0,
        workers: [WorkerLane::EMPTY; MAX_WORKERS],
        worker_count: 0,
        slowest: [SlowItem::EMPTY; MAX_SLOWEST],
        slowest_count: 0,
        errors: 0,
        warnings: 0,
        viewer_url: FixedStr::EMPTY,
        top_root_cause: FixedStr::EMPTY,
        core_util: CoreUtilization::EMPTY,
    };

    pub fn push_phase(&mut self, phase: PhaseProgress) -> bool {
        push_row(&mut self.phases, &mut self.phase_count, phase)
    }

    pub fn push_crate(&mut self, item: CrateProgress) -> bool {
        push_row(&mut self.crates, &mut self.crate_count, item)
    }

    pub fn push_worker(&mut self, worker: WorkerLane) -> bool {
        push_row(&mut self.workers, &mut self.worker_count, worker)
    }

    pub fn push_slowest(&mut self, item: SlowItem) -> bool {
        push_row(&mut self.slowest, &mut self.slowest_count, item)
    }

    pub fn set_viewer_url(&mut self, url: &str) {
        self.viewer_url = FixedStr::new(url);
    }

    pub fn set_top_root_cause(&mut self, hint: &str) {
        self.top_root_cause = FixedStr::new(hint);
    }

    pub fn phases(&self) -> &[PhaseProgress] {
        self.phases.get(..usize::from(self.phase_count)).unwrap_or(&self.phases)
    }

    pub fn crates(&self) -> &[CrateProgress] {
        self.crates.get(..usize::from(self.crate_count)).unwrap_or(&self.crates)
    }

    pub fn workers(&self) -> &[WorkerLane] {
        self.workers.get(..usize::from(self.worker_count)).unwrap_or(&self.workers)
    }

    pub fn slowest(&self) -> &[SlowItem] {
        self.slowest.get(..usize::from(self.slowest_count)).unwrap_or(&self.slowest)
    }

    pub fn viewer_url(&self) -> Option<&str> {
        self.viewer_url.nonempty()
    }

    pub fn top_root_cause(&self) -> Option<&str> {
        self.top_root_cause.nonempty()
    }
}

impl Default for DashboardSnapshot {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Maximum logical cores represented in [`CoreUtilization`] (Rule 18 bound; 128-core servers).
pub const MAX_CORES: usize = 128;

/// Minimum utilization percentage (`5%`) for a core or worker slot to count as active.
pub const CORE_ACTIVE_THRESHOLD_PCT: u8 = 5;

/// Sliding-window depth (in samples) for [`WorkerDutyTracker`] (8 × ~200–250 ms ≈ 1.6–2.0 s).
pub const WORKER_DUTY_WINDOW: u8 = 8;

/// Provenance of the active per-core / per-worker utilization readings in [`CoreUtilization`].
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum CoreSampleSource {
    /// No utilization samples have been recorded yet.
    #[default]
    None,
    /// Real per-core OS CPU utilization deltas (`0..=100%` from `blaze-sys`).
    OsCpu,
    /// Blaze's own per-worker-slot sliding-window busy duty cycle (`0..=100%`).
    WorkerSlots,
}

/// Fixed-capacity, zero-allocation snapshot of live per-core CPU and per-worker-slot utilization.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CoreUtilization {
    /// Per-core OS CPU utilization (`0..=100` percent).
    pub pct: [u8; MAX_CORES],
    /// Number of valid entries in `pct` (`0..=MAX_CORES`).
    pub count: u8,
    /// Primary source displayed by the meter (`OsCpu` when available, else `WorkerSlots`).
    pub source: CoreSampleSource,
    /// Blaze's own per-worker-slot sliding-window busy percentage (`0..=100`).
    pub worker_busy_pct: [u8; MAX_WORKERS],
    /// Number of valid worker slots in `worker_busy_pct` (`0..=MAX_WORKERS`).
    pub worker_slot_count: u8,
}

impl CoreUtilization {
    /// Empty snapshot with no readings.
    pub const EMPTY: Self = Self {
        pct: [0; MAX_CORES],
        count: 0,
        source: CoreSampleSource::None,
        worker_busy_pct: [0; MAX_WORKERS],
        worker_slot_count: 0,
    };

    /// Builds a snapshot populated from OS per-core CPU utilization percentages (`0..=100`).
    pub fn from_os_pct(samples: &[u8]) -> Self {
        let mut out = Self::EMPTY;
        out.set_os_pct(samples);
        out
    }

    /// Builds a snapshot populated from Blaze's per-worker-slot busy percentages (`0..=100`).
    pub fn from_worker_busy_pct(samples: &[u8]) -> Self {
        let mut out = Self::EMPTY;
        out.set_worker_busy_pct(samples);
        out
    }

    /// Replaces the OS per-core CPU percentages (clamping each value to `0..=100`).
    pub fn set_os_pct(&mut self, samples: &[u8]) {
        self.count = copy_percentages(&mut self.pct, samples);
        if self.count > 0 {
            self.source = CoreSampleSource::OsCpu;
        } else if self.worker_slot_count > 0 {
            self.source = CoreSampleSource::WorkerSlots;
        } else {
            self.source = CoreSampleSource::None;
        }
    }

    /// Replaces Blaze's per-worker-slot busy percentages (clamping each value to `0..=100`).
    pub fn set_worker_busy_pct(&mut self, samples: &[u8]) {
        self.worker_slot_count = copy_percentages(&mut self.worker_busy_pct, samples);
        if self.count == 0 {
            self.source = if self.worker_slot_count > 0 {
                CoreSampleSource::WorkerSlots
            } else {
                CoreSampleSource::None
            };
        }
    }

    /// Merges non-empty OS CPU and/or worker-slot readings from `other` into `self` without
    /// discarding existing telemetry of the other kind.
    pub fn merge_from(&mut self, other: &Self) {
        if other.count > 0 && other.source == CoreSampleSource::OsCpu {
            self.set_os_pct(sample_prefix(&other.pct, other.count));
        }
        if other.worker_slot_count > 0 {
            self.set_worker_busy_pct(sample_prefix(
                &other.worker_busy_pct,
                other.worker_slot_count,
            ));
        }
    }

    /// Returns the primary utilization slice and its source: OS per-core CPU when available,
    /// otherwise Blaze's per-worker-slot busy percentages.
    pub fn active_slice(&self) -> (&[u8], CoreSampleSource) {
        if self.source == CoreSampleSource::OsCpu && self.count > 0 {
            (sample_prefix(&self.pct, self.count), CoreSampleSource::OsCpu)
        } else if self.worker_slot_count > 0 {
            (
                sample_prefix(&self.worker_busy_pct, self.worker_slot_count),
                CoreSampleSource::WorkerSlots,
            )
        } else {
            (&[], CoreSampleSource::None)
        }
    }

    /// Whether no OS CPU or worker-slot samples are present.
    pub fn is_empty(&self) -> bool {
        self.active_slice().0.is_empty()
    }

    /// Rounded mean utilization (`0..=100`) across the active slice.
    pub fn aggregate_pct(&self) -> u8 {
        mean_pct(self.active_slice().0)
    }

    /// Rounded mean busy percentage across Blaze's own worker slots, if tracked.
    pub fn worker_aggregate_pct(&self) -> Option<u8> {
        let samples = sample_prefix(&self.worker_busy_pct, self.worker_slot_count);
        (!samples.is_empty()).then(|| mean_pct(samples))
    }

    /// Number of cores/slots in the active slice at or above [`CORE_ACTIVE_THRESHOLD_PCT`] (`5%`).
    pub fn active_count(&self) -> usize {
        self.active_slice().0.iter().filter(|&&p| p >= CORE_ACTIVE_THRESHOLD_PCT).count()
    }

    /// Peak utilization (`0..=100`) across the active slice.
    pub fn peak_pct(&self) -> u8 {
        self.active_slice().0.iter().copied().max().unwrap_or(0).min(100)
    }
}

impl Default for CoreUtilization {
    fn default() -> Self {
        Self::EMPTY
    }
}

// A caller-supplied count above capacity selects all available readings.
fn sample_prefix(samples: &[u8], count: u8) -> &[u8] {
    samples.get(..usize::from(count)).unwrap_or(samples)
}

fn copy_percentages(dst: &mut [u8], samples: &[u8]) -> u8 {
    for (slot, &sample) in dst.iter_mut().zip(samples) {
        *slot = sample.min(100);
    }
    u8::try_from(dst.len().min(samples.len())).unwrap_or(u8::MAX)
}

pub(super) fn mean_pct(slice: &[u8]) -> u8 {
    if slice.is_empty() {
        return 0;
    }
    // Folding can pass raw sample slices larger than the bounded display buffers.
    // Even 100 times the largest addressable slice fits in u128 on 64-bit targets.
    let (sum, count) = slice
        .iter()
        .fold((0u128, 0u128), |(sum, count), &v| (sum + u128::from(v.min(100)), count + 1));
    u8::try_from((sum + count / 2) / count).unwrap_or(100)
}

/// Zero-allocation sliding-window duty-cycle tracker for up to [`MAX_WORKERS`] (64) worker slots.
///
/// Stores an 8-tick bitmask per slot so each ~200–250 ms sample yields a smooth `0..=100%`
/// saturation reading over the trailing ~1.6–2.0 s window even when OS CPU sampling is unavailable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct WorkerDutyTracker {
    history: [u8; MAX_WORKERS],
    slot_count: u8,
    samples: u8,
}

impl WorkerDutyTracker {
    pub const EMPTY: Self = Self { history: [0; MAX_WORKERS], slot_count: 0, samples: 0 };

    pub const fn new() -> Self {
        Self::EMPTY
    }

    /// Records one tick of per-slot busy booleans (`busy.len()` clamped to [`MAX_WORKERS`]).
    pub fn record_busy(&mut self, busy: &[bool]) {
        self.record_slots(busy.len(), |i| busy.get(i).copied().unwrap_or(false));
    }

    fn record_slots(&mut self, count: usize, busy: impl Fn(usize) -> bool) {
        if count == 0 {
            return;
        }
        let count = u8::try_from(count.min(MAX_WORKERS)).unwrap_or(u8::MAX);
        self.slot_count = self.slot_count.max(count);
        self.samples = self.samples.saturating_add(1).min(WORKER_DUTY_WINDOW);
        for (i, mask) in self.history.iter_mut().take(usize::from(self.slot_count)).enumerate() {
            *mask = (*mask << 1) | u8::from(busy(i));
        }
    }

    /// Convenience tick when only `(active, total)` worker counts are known: marks slots
    /// `0..active` busy and `active..total` idle.
    pub fn record_active_count(&mut self, active: usize, total: usize) {
        self.record_slots(total.max(active), |i| i < active);
    }

    /// Writes each tracked worker slot's sliding-window busy percentage (`0..=100`) into `out`
    /// and returns the number of valid slots.
    pub fn write_pct(&self, out: &mut [u8; MAX_WORKERS]) -> u8 {
        let count = usize::from(self.slot_count).min(MAX_WORKERS);
        let denom = u32::from(self.samples);
        if count == 0 || denom == 0 {
            return 0;
        }
        let valid_mask: u8 = if self.samples >= 8 { u8::MAX } else { (1u8 << self.samples) - 1 };
        for (dst, &history) in out.iter_mut().zip(&self.history).take(count) {
            let ones = (history & valid_mask).count_ones();
            let pct = ones.saturating_mul(100).saturating_add(denom / 2) / denom;
            *dst = u8::try_from(pct).unwrap_or(100).min(100);
        }
        self.slot_count
    }

    /// Builds a [`CoreUtilization`] populated from this tracker's worker-slot busy percentages.
    pub fn to_utilization(&self) -> CoreUtilization {
        let mut pcts = [0u8; MAX_WORKERS];
        let count = self.write_pct(&mut pcts);
        CoreUtilization::from_worker_busy_pct(sample_prefix(&pcts, count))
    }
}

impl Default for WorkerDutyTracker {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Minimum cadence for generating grouped activity snapshots.
pub const RUN_EVERY_MS: u64 = 50;
/// Maximum active items rendered per category row (longest-running first).
pub const MAX_GROUP_ITEMS: usize = 3;
/// Maximum UTF-8 bytes kept for one active item's label.
pub const ITEM_LABEL_BYTES: usize = 96;
/// Maximum UTF-8 bytes kept for the concise stage hint (e.g. `names / bodies`).
pub const HINT_BYTES: usize = 48;
/// Number of distinct work categories in [`WorkKind`].
pub const WORK_KINDS: usize = 4;

/// What kind of work an active task belongs to: separates slow external work
/// (`build.rs` / C/C++ compiles, crate `fetch`, `proc-macro`) from Blaze itself.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum WorkKind {
    /// External build script (`build.rs`) and its native C/C++ compiles (`cc`/`c++`/`make`).
    BuildScript = 0,
    /// Downloading or adopting crate sources (`fetch`).
    Fetch = 1,
    /// Proc-macro module lookup or native in-process expansion (`proc-macro`).
    ProcMacro = 2,
    /// Blaze's own compiler/runner work (checking, building, linking, testing).
    Blaze = 3,
}

impl WorkKind {
    /// All categories in display order (external work first so slow `build.rs` stands out).
    pub const ALL: [WorkKind; WORK_KINDS] =
        [WorkKind::BuildScript, WorkKind::Fetch, WorkKind::ProcMacro, WorkKind::Blaze];

    /// Fixed index in `0..WORK_KINDS`.
    pub const fn index(self) -> usize {
        match self {
            WorkKind::BuildScript => 0,
            WorkKind::Fetch => 1,
            WorkKind::ProcMacro => 2,
            WorkKind::Blaze => 3,
        }
    }

    /// Short display label for this category; `Blaze` takes the current command verb.
    pub const fn label(self, verb: &'static str) -> &'static str {
        match self {
            WorkKind::BuildScript => "build.rs",
            WorkKind::Fetch => "fetch",
            WorkKind::ProcMacro => "proc-macro",
            WorkKind::Blaze => verb,
        }
    }
}

/// One active task item passed into [`Step::Activity`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ActiveItemRef<'a> {
    pub label: &'a str,
    pub elapsed_ms: u64,
}

/// One category's active tasks (at most [`MAX_GROUP_ITEMS`], slowest first, plus `extra`
/// additional active tasks in this category not listed).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ActiveGroupRef<'a> {
    pub kind: WorkKind,
    pub items: &'a [ActiveItemRef<'a>],
    pub extra: u16,
}

/// Live snapshot of active build work passed through [`Step::Activity`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Activity<'a> {
    /// Concise verb for Blaze's own work (`"checking"`, `"building"`, `"linking"`, `"testing"`).
    pub verb: &'static str,
    /// Overall `(done, total)` progress bar counts, when known.
    pub progress: Option<(u32, u32)>,
    /// Total currently active tasks across all categories.
    pub active: u32,
    /// Optional concise sub-stage hint for Blaze's row (e.g. `"names / bodies"`).
    pub hint: Option<&'a str>,
    /// Non-empty groups (up to [`WORK_KINDS`]), ordered by [`WorkKind`].
    pub groups: &'a [ActiveGroupRef<'a>],
}

/// A stretch of a command's work before its items: what the status line names while no item
/// is being worked on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// The workspace checked (the gate: a body that is not clean is never built).
    Checking,
    /// The crates of the program found (`run_names::found_answered`).
    Crates,
    /// The body ids read (the check's proofs, by item).
    BodyIds,
    /// The names records opened (the front end's tables of the program's crates).
    Names,
    /// The program's root instances found (`main`, the runtime's start, the specials).
    Roots,
    /// Linking the native image for `blaze run` / `blaze test`.
    Linking,
    /// Whole-program ThinLTO optimization (`blaze build --release`).
    Lto,
    /// Assembling compiled records and datums before linking (`blaze build --release`).
    Assembling,
    /// Running test suites (`blaze test`).
    Testing,
}

impl Stage {
    /// The stage as the status line says it.
    pub const fn word(self) -> &'static str {
        match self {
            Stage::Checking => "checking",
            Stage::Crates => "finding crates",
            Stage::BodyIds => "reading body ids",
            Stage::Names => "opening names",
            Stage::Roots => "finding roots",
            Stage::Linking => "linking",
            Stage::Lto => "lto",
            Stage::Assembling => "assembling",
            Stage::Testing => "testing",
        }
    }
}

/// How a function's first call was answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answered {
    /// Its code record was in the store under its key.
    Found,
    /// It was built now and put under its key.
    Made,
    /// It was built now and has no key (a body read no record keys).
    Unkeyed,
}

/// One thing a command did, as it happens. `path` borrows the caller's words for the event's
/// moment only: a sink that keeps it copies it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step<'a> {
    /// A stage begun.
    Began(Stage),
    /// `rows` functions placed ahead from today's start list: answered before they are asked.
    Placed { rows: u32 },
    /// A function's first call being answered: its item path when the sink wants paths
    /// ([`Watch::paths`]) and the front end names it, else `None`.
    Resolving { path: Option<&'a str> },
    /// That first call answered.
    Answered(Answered),
    /// The program is about to start: from now on it may write to the terminal.
    Started,
    /// The program asked (it is blocked on a need) and the command is answering it.
    Waits,
    /// The answer is about to be sent: the program may write again once it reads it.
    Answers,
    /// A check/build stage making live progress (`done` of `total` tasks), with an optional
    /// active item label (`detail`, e.g. crate or file path).
    Progress { stage: &'static str, done: u32, total: u32, detail: Option<&'a str> },
    /// Structured live activity snapshot grouped by [`WorkKind`] (`build.rs`, `fetch`,
    /// `proc-macro`, Blaze).
    Activity(Activity<'a>),
    /// Persistent target/profile label shown on line 0 of [`StatusBlock`] (e.g. `"rg (release)"`,
    /// `"rg (dev)"`). Preserved across stage transitions and [`Step::Activity`] snapshots.
    Target(&'a str),
    /// Upper bound (`0..=10` bar segments) on the rendered progress bar while downstream stages
    /// remain unplanned (e.g. `blaze check` before `Bodies`/`Lints` are planned). `10` removes the
    /// cap.
    ProgressCap(u8),
    /// Build progress snapshot (fixed-capacity, zero-allocation).
    Dashboard(&'a DashboardSnapshot),
    /// Total worker pool size / core count for the current build.
    Workers(u16),
    /// The command is about to write a line of its own: nothing live until the next event.
    Says,
}

/// The one sink a command's events go to. It is told each event as it happens, on the thread
/// that does the work; what it does with one must be quick, and a sink that draws must have
/// erased what it drew by the time it returns from [`Step::Started`], [`Step::Answers`] and
/// [`Step::Says`] (the terminal is the program's, or the command's own line's, after them).
pub trait Watch {
    /// One event.
    fn see(&self, step: Step<'_>);
    /// Whether [`Step::Resolving`] should carry the item's path (naming it costs a lookup in
    /// the names records: a sink that shows nothing asks for none).
    fn paths(&self) -> bool;
}

/// The sink that keeps nothing: a command off a terminal, and every caller with no sink.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Unwatched;

impl Watch for Unwatched {
    fn see(&self, _step: Step<'_>) {}

    fn paths(&self) -> bool {
        false
    }
}

/// A command's current progress, independent of any terminal or output stream.
#[derive(Clone, Copy, Debug)]
pub struct RunStatusOpts {
    pub command: Command,
}

#[derive(Clone, Copy, Debug)]
pub struct RunStatus {
    command: Command,
    stage: Option<&'static str>,
    done: u32,
    total: u32,
    active: u32,
}

impl RunStatus {
    pub const fn new(opts: RunStatusOpts) -> Self {
        Self { command: opts.command, stage: None, done: 0, total: 0, active: 0 }
    }

    pub const fn command(&self) -> Command {
        self.command
    }
    pub const fn stage(&self) -> Option<&'static str> {
        self.stage
    }
    pub const fn progress(&self) -> (u32, u32) {
        (self.done, self.total)
    }
    pub const fn active(&self) -> u32 {
        self.active
    }

    pub fn see(&mut self, step: Step<'_>) {
        match step {
            Step::Began(stage) => {
                self.stage = Some(stage.word());
                self.done = 0;
                self.total = 0;
            }
            Step::Progress { stage, done, total, .. } => {
                self.stage = Some(stage);
                self.done = done;
                self.total = total;
            }
            Step::Activity(activity) => {
                self.stage = Some(activity.verb);
                self.active = activity.active;
                if let Some((done, total)) = activity.progress {
                    self.done = done;
                    self.total = total;
                }
            }
            Step::Dashboard(snapshot) => {
                self.stage = Some(snapshot.verb);
                self.done = snapshot.done;
                self.total = snapshot.total;
                self.active = u32::from(snapshot.active_workers);
            }
            Step::Started | Step::Says => {
                self.stage = None;
                self.active = 0;
            }
            Step::Placed { .. }
            | Step::Resolving { .. }
            | Step::Answered(_)
            | Step::Waits
            | Step::Answers
            | Step::Target(_)
            | Step::ProgressCap(_)
            | Step::Workers(_) => {}
        }
    }
}

impl Default for RunStatus {
    fn default() -> Self {
        Self::new(RunStatusOpts { command: Command::Other })
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn explicit_progress_survives_unrelated_events_and_stops_on_output() {
        let mut status = RunStatus::new(RunStatusOpts { command: Command::Build });
        status.see(Step::Progress { stage: "building", done: 3, total: 10, detail: None });
        status.see(Step::Workers(4));
        assert_eq!(status.stage(), Some("building"));
        assert_eq!(status.progress(), (3, 10));
        status.see(Step::Says);
        assert_eq!(status.stage(), None);
    }
}
