//! `blaze gc [--max-gb <N> | --max-bytes <N>] [--dry-run] [--all-formats] [--background]`:
//! bounded disk-space maintenance for the global plain store under `<HOME>/.blaze/store`.
//!
//! - Compacts/sweeps segments and runs S3-FIFO root eviction (down to the 75% low watermark
//!   whenever committed and live bytes exceed the 85% high watermark of the budget, default
//!   12 GiB; configurable via `BLAZE_STORE_MAX_BYTES`, `BLAZE_STORE_MAX_GB`, or `--max-gb`).
//! - Removes stale old-format store directories (`f5s2`, legacy format-4 files directly in
//!   `v2/store/`) untouched for longer than `forms::EXPIRY_DAYS` (or all other-format stores
//!   immediately with `--all-formats`) via the filesystem, never touching the active
//!   `STORE_DIR` (`f5s3`) or `CACHEDIR.TAG`.
//! - When spawned detached by `after_answer_printed` (`--background`), lowers thread QoS to
//!   `QOS_CLASS_BACKGROUND` (macOS) / nice 19 + idle IO (Linux) and acquires a non-blocking
//!   exclusive advisory lock (`v2/store/gc.lock`) so at most one background GC runs at a time
//!   and foreground CLI exit is never delayed.

use core::fmt;

use blaze_cas::plain::{
    DEFAULT_MAX_STORE_BYTES, ExclusiveLock, Liveness, MIN_MAX_STORE_BYTES, OsPidCheck, PidCheck,
    Settings, Sliced,
};
use blaze_core::FileName;
use blaze_keyed::store::StoreError;
use std::io::Write as _;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::CliError;
use crate::clean::remove_other;
use crate::store::plain_place::{Facts, PlaceError, STORE_DIR, STORE_ROOT, StoreAlloc, forms};
use crate::store::{Home, StoreFailure, TRUSTED_BUILDER, nonce};

/// Environment variable configuring the store byte budget directly in bytes (`0` = unlimited).
pub(crate) const ENV_MAX_BYTES: &str = "BLAZE_STORE_MAX_BYTES";

/// Environment variable configuring the store byte budget in GiB (`0` = unlimited).
pub(crate) const ENV_MAX_GB: &str = "BLAZE_STORE_MAX_GB";

/// Lock file beneath `v2/store/` ensuring at most one GC process runs at a time.
const GC_LOCK_LEAF: &str = "gc.lock";

/// Directory beneath `<HOME>/.blaze/` holding per-process active reader/writer session leases
/// (`session-<pid>-<nonce>.lease`) so background GC never unlinks segments or freshly written
/// records while a live `blaze` or `blaze jit-exec` process is warming up or reading them.
pub(crate) const STORE_LOCKS_DIR: &str = "store/locks";

/// Minimum mtime/retirement grace window (10 minutes) enforced whenever any live `blaze` process
/// holds a session lease under [`STORE_LOCKS_DIR`].
pub(crate) const ACTIVE_SESSION_GRACE_NS: u64 = 10 * 60 * 1_000_000_000;

/// Maximum bytes read from a session lease file (`pid=<u32>\nopened_ns=<u64>\n`).
const SESSION_LEASE_READ_MOST: u64 = 256;

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |dur| u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX))
}

/// Live-process session lease guard stored on [`Home`]: writes
/// `<HOME>/.blaze/store/locks/session-<pid>-<nonce>.lease` before opening the store and removes
/// it on explicit [`SessionLease::release`] (before spawning background GC) or on [`Drop`].
pub(crate) struct SessionLease {
    rel_path: blaze_own::String<StoreAlloc>,
    host_path: std::path::PathBuf,
    released: bool,
}

impl SessionLease {
    /// Explicitly removes this session lease file through `blaze_dir` so a subsequent
    /// `blaze gc --background` spawned by this exiting process does not treat it as still active.
    pub(crate) fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = std::fs::remove_file(&self.host_path);
    }

    #[cfg(test)]
    pub(crate) fn rel_path(&self) -> &str {
        self.rel_path.as_str()
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let _ = std::fs::remove_file(&self.host_path);
    }
}

/// Publishes a live-process session lease file under `<HOME>/.blaze/store/locks/`.
pub(crate) fn acquire_session_lease(
    blaze_dir: &std::path::Path,
    pid: u32,
    nonce: u64,
    opened_ns: u64,
    alloc: StoreAlloc,
) -> Result<SessionLease, CliError> {
    let leaf = std::format!("session-{pid}-{nonce:016x}.lease");
    let locks = blaze_dir.join(STORE_LOCKS_DIR);
    std::fs::create_dir_all(&locks)?;
    let mut temp = tempfile::NamedTempFile::new_in(&locks)?;
    use std::io::Write as _;
    write!(temp, "pid={pid}\nopened_ns={opened_ns}\n")?;
    temp.as_file().sync_all()?;
    let host_path = locks.join(&leaf);
    temp.persist(&host_path).map_err(|e| e.error)?;
    let mut rel_path = blaze_own::String::new_in(alloc);
    rel_path.push_str(STORE_LOCKS_DIR);
    rel_path.push('/');
    rel_path.push_str(&leaf);
    Ok(SessionLease { rel_path, host_path, released: false })
}

/// Pure parser for `<HOME>/.blaze/store/locks/session-<pid>-<nonce>.lease` contents.
pub(crate) fn parse_session_lease(bytes: &[u8]) -> Option<(u32, u64)> {
    let text = core::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let pid = lines.next()?.strip_prefix("pid=")?.parse::<u32>().ok()?;
    let opened_ns = lines.next()?.strip_prefix("opened_ns=")?.parse::<u64>().ok()?;
    (pid > 0 && opened_ns > 0 && lines.next().is_none()).then_some((pid, opened_ns))
}

/// Pure parser for the PID embedded in a `session-<pid>-<nonce>.lease` file name.
fn parse_session_lease_name_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("session-")?.strip_suffix(".lease")?;
    let (pid_str, _nonce) = rest.split_once('-')?;
    let pid = pid_str.parse::<u32>().ok()?;
    (pid > 0).then_some(pid)
}

/// Result of scanning `<HOME>/.blaze/store/locks/` for live `blaze` process session leases.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct ActiveSessions {
    pub(crate) live_count: u32,
    /// Earliest open timestamp across all live `blaze` sessions (`None` when none are active).
    pub(crate) oldest_opened_ns: Option<u64>,
    /// Number of dead-PID stale session lease files reaped during this scan.
    pub(crate) stale_reaped: u32,
}

impl ActiveSessions {
    /// A partial listing or an unverifiable lease cannot rule out even the oldest reader.
    fn incomplete(self) -> Self {
        Self { oldest_opened_ns: Some(0), ..self }
    }

    /// Effective protection floor for GC unlinking and aux LRU eviction: when any live session
    /// exists, protects every record/segment modified or retired at or after
    /// `min(oldest_active_session_opened_ns, now_ns - ACTIVE_SESSION_GRACE_NS)`.
    pub(crate) fn pin_cutoff_ns(self, now_ns: u64) -> Option<u64> {
        self.oldest_opened_ns
            .map(|oldest| oldest.min(now_ns.saturating_sub(ACTIVE_SESSION_GRACE_NS)))
    }
}

/// Scans `<HOME>/.blaze/store/locks/` for live session leases, reaping dead-PID stale files
/// (unless `dry_run`). Only a complete scan may authorize reclamation.
pub(crate) fn scan_session_leases(
    blaze_dir: &std::path::Path,
    self_pid: Option<u32>,
    probe: &impl PidProbe,
    dry_run: bool,
) -> ActiveSessions {
    let mut out = ActiveSessions::default();
    let entries = match std::fs::read_dir(blaze_dir.join(STORE_LOCKS_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return out,
        Err(_) => return out.incomplete(),
    };
    // An incomplete scan pins all records, but a dead PID proves its own lease stale.
    for (i, entry) in entries.enumerate() {
        if i >= AUX_SWEEP_MOST {
            return out.incomplete();
        }
        let Ok(entry) = entry else {
            out = out.incomplete();
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            out = out.incomplete();
            continue;
        };
        if !name.starts_with("session-") || !name.ends_with(".lease") {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            out = out.incomplete();
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            out = out.incomplete();
            continue;
        };
        if !kind.is_file() || meta.len() > SESSION_LEASE_READ_MOST {
            out = out.incomplete();
            continue;
        }
        let path = entry.path();
        let Ok(buf) = std::fs::read(&path) else {
            out = out.incomplete();
            continue;
        };
        if buf.len() as u64 > SESSION_LEASE_READ_MOST {
            out = out.incomplete();
            continue;
        }
        let Some((pid, opened)) = parse_session_lease(&buf) else {
            out = out.incomplete();
            continue;
        };
        if parse_session_lease_name_pid(name) != Some(pid) {
            out = out.incomplete();
            continue;
        }
        if Some(pid) == self_pid {
            continue;
        }
        match probe.probe(pid) {
            PidState::Alive => {
                let modified_ns = meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |dur| u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX));
                let opened_ns = opened.min(modified_ns);
                out.live_count = out.live_count.saturating_add(1);
                out.oldest_opened_ns =
                    Some(out.oldest_opened_ns.map_or(opened_ns, |cur| cur.min(opened_ns)));
            }
            PidState::Dead => {
                if !dry_run {
                    if let Err(error) = std::fs::remove_file(&path) {
                        drop(error);
                        continue;
                    }
                }
                out.stale_reaped = out.stale_reaped.saturating_add(1);
            }
            PidState::Unknown => out = out.incomplete(),
        }
    }
    out
}

/// Maximum compaction/sweep slices per `blaze gc` invocation (rule 18: bounded progress).
const GC_SLICES_MOST: u32 = 1024;
/// Maximum manifest-refresh retries when a compaction slice aborts due to a concurrent
/// foreground commit touching a candidate segment or renewing a root across worktrees (rule 18).
const GC_CONFLICT_RETRIES_MOST: u32 = 8;

/// Arguments passed to the detached background GC helper.
#[cfg(unix)]
const BG_GC_ARGS: [&str; 2] = ["gc", "--background"];

/// Usage text for `blaze gc`.
const USAGE: &str =
    "`blaze gc` takes [--max-gb <N>] [--max-bytes <N>] [--dry-run] [--all-formats] [--background]";

/// Why `blaze gc` or budget configuration refused (rule 19).
#[derive(Debug)]
pub enum GcError {
    /// Invalid budget in an environment variable or CLI flag.
    InvalidBudget { source: &'static str, why: &'static str },
    /// Failed to acquire the exclusive GC lock file.
    Lock(StoreError),
    /// Failed to lower thread QoS to background class on macOS.
    #[cfg(target_os = "macos")]
    Qos(blaze_core::threads::qos::QosError),
    /// Failed to lower thread CPU/IO priority for background GC on Linux.
    #[cfg(target_os = "linux")]
    Priority { call: &'static str, errno: std::io::Error },
}

impl fmt::Display for GcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GcError::InvalidBudget { source, why } => write!(f, "store budget {source}: {why}"),
            GcError::Lock(error) => {
                write!(f, "blaze gc: lock under .blaze/{STORE_ROOT}/{GC_LOCK_LEAF}: {error}")
            }
            #[cfg(target_os = "macos")]
            GcError::Qos(error) => write!(f, "blaze gc --background: {error}"),
            #[cfg(target_os = "linux")]
            GcError::Priority { call, errno } => {
                write!(f, "blaze gc --background: {call} failed with {errno}")
            }
        }
    }
}

/// Parsed options for `blaze gc`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct GcOpts {
    /// Explicit budget override in bytes (`Some(0)` = unlimited; `None` = env or default).
    pub max_store_bytes: Option<u64>,
    pub dry_run: bool,
    pub all_formats: bool,
    pub background: bool,
}

impl GcOpts {
    pub fn with_max_gb(mut self, gb: u64) -> Self {
        self.max_store_bytes =
            Some(if gb == 0 { 0 } else { gb.saturating_mul(1 << 30).max(MIN_MAX_STORE_BYTES) });
        self
    }
}

/// Summary of one `blaze gc` execution (used for output and tests).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct GcSummary {
    /// True if another GC process already held `gc.lock` and this run exited early.
    pub(crate) skipped_locked: bool,
    pub(crate) bytes_before: u64,
    pub(crate) bytes_after: u64,
    pub(crate) cap_bytes: u64,
    pub(crate) slices: u32,
    pub(crate) merge_passes: u32,
    pub(crate) evicted_roots: u32,
    pub(crate) files_unlinked: u32,
    pub(crate) other_forms_removed: u32,
    pub(crate) other_forms_bytes: u64,
    pub(crate) aux_files_removed: u32,
    pub(crate) aux_bytes_freed: u64,
    /// Auxiliary entries kept unjudged because a list, stat, read or remove of them failed
    /// (`AuxSummary::unread`), said on the error stream.
    pub(crate) aux_unread: u32,
}

/// Parses `BLAZE_STORE_MAX_BYTES` and `BLAZE_STORE_MAX_GB` values cleanly at the CLI edge.
/// - `0` means unlimited (`Some(0)` -> `Settings::cap_bytes()` yields `u64::MAX`).
/// - Non-zero values are clamped to at least [`MIN_MAX_STORE_BYTES`] (1 GiB).
/// - `BLAZE_STORE_MAX_BYTES` takes precedence over `BLAZE_STORE_MAX_GB`.
/// - Unset/empty yields `Ok(None)` (uses [`DEFAULT_MAX_STORE_BYTES`] = 12 GiB).
pub(crate) fn parse_budget_values(
    max_bytes: Option<&str>,
    max_gb: Option<&str>,
) -> Result<Option<u64>, GcError> {
    if let Some(raw) = max_bytes.map(str::trim).filter(|s| !s.is_empty()) {
        let parsed = raw.parse::<u64>().map_err(|_| GcError::InvalidBudget {
            source: ENV_MAX_BYTES,
            why: "must be a non-negative integer number of bytes (0 = unlimited)",
        })?;
        return Ok(Some(if parsed == 0 { 0 } else { parsed.max(MIN_MAX_STORE_BYTES) }));
    }
    if let Some(raw) = max_gb.map(str::trim).filter(|s| !s.is_empty()) {
        let gb = raw.parse::<u64>().map_err(|_| GcError::InvalidBudget {
            source: ENV_MAX_GB,
            why: "must be a non-negative integer number of GiB (0 = unlimited)",
        })?;
        return Ok(Some(if gb == 0 {
            0
        } else {
            gb.saturating_mul(1 << 30).max(MIN_MAX_STORE_BYTES)
        }));
    }
    Ok(None)
}

/// Reads the store byte budget from the process environment at the CLI edge (rule 75).
pub(crate) fn budget_from_env() -> Result<Option<u64>, CliError> {
    let max_bytes = crate::env_var(ENV_MAX_BYTES)?;
    let max_gb = crate::env_var(ENV_MAX_GB)?;
    parse_budget_values(max_bytes.as_deref(), max_gb.as_deref()).map_err(CliError::Gc)
}

/// Parses CLI arguments after `blaze gc`.
pub(crate) fn parse_args<'a>(mut words: impl Iterator<Item = &'a str>) -> Result<GcOpts, CliError> {
    let mut opts = GcOpts::default();
    while let Some(word) = words.next() {
        match word {
            "--dry-run" => opts.dry_run = true,
            "--all-formats" => opts.all_formats = true,
            "--background" => opts.background = true,
            "--max-gb" => {
                let raw = words.next().ok_or_else(|| CliError::Usage(USAGE))?;
                opts.max_store_bytes = Some(parse_max_gb_flag(raw)?);
            }
            "--max-bytes" => {
                let raw = words.next().ok_or_else(|| CliError::Usage(USAGE))?;
                opts.max_store_bytes = Some(parse_max_bytes_flag(raw)?);
            }
            other => {
                if let Some(rest) = other.strip_prefix("--max-gb=") {
                    opts.max_store_bytes = Some(parse_max_gb_flag(rest)?);
                } else if let Some(rest) = other.strip_prefix("--max-bytes=") {
                    opts.max_store_bytes = Some(parse_max_bytes_flag(rest)?);
                } else {
                    return Err(CliError::Usage(USAGE));
                }
            }
        }
    }
    Ok(opts)
}

fn parse_max_gb_flag(raw: &str) -> Result<u64, CliError> {
    let gb = raw.trim().parse::<u64>().map_err(|_| {
        CliError::Gc(GcError::InvalidBudget {
            source: "--max-gb",
            why: "must be a non-negative integer number of GiB (0 = unlimited)",
        })
    })?;
    Ok(if gb == 0 { 0 } else { gb.saturating_mul(1 << 30).max(MIN_MAX_STORE_BYTES) })
}

fn parse_max_bytes_flag(raw: &str) -> Result<u64, CliError> {
    raw.trim().parse::<u64>().map_err(|_| {
        CliError::Gc(GcError::InvalidBudget {
            source: "--max-bytes",
            why: "must be a non-negative integer number of bytes (0 = unlimited)",
        })
    })
}

/// Detached background GC spawner carried by [`Home`] so `after_answer_printed` can spawn
/// `blaze gc --background` in a new session (`POSIX_SPAWN_SETSID` / `setsid`) without blocking
/// CLI exit.
pub(crate) enum BgGc {
    None,
    #[cfg(unix)]
    Detached {
        exe: std::path::PathBuf,
        home_env_key: &'static str,
        home_env_val: blaze_own::String<StoreAlloc>,
        max_store_bytes: Option<u64>,
    },
}

impl BgGc {
    /// Captures the detached spawner when running on a real native Unix host with a known
    /// executable and `BLAZE_HOME`/`HOME`; returns [`BgGc::None`] in tests or simulated worlds.
    #[cfg(unix)]
    pub(crate) fn detached(
        home: Option<crate::store::HomeRoot<'_>>,
        max_store_bytes: Option<u64>,
        alloc: StoreAlloc,
    ) -> BgGc {
        if cfg!(test) {
            return BgGc::None;
        }
        let (Ok(exe), Some(home_root)) = (std::env::current_exe(), home) else {
            return BgGc::None;
        };
        let (home_env_key, raw_val) = match home_root {
            crate::store::HomeRoot::BlazeHome(bh) => (blaze_paths::env_vars::BLAZE_HOME, bh),
            crate::store::HomeRoot::UserHome(uh) => (blaze_paths::env_vars::HOME, uh),
        };
        let mut home_env_val = blaze_own::String::new_in(alloc);
        home_env_val.push_str(raw_val);
        BgGc::Detached { exe, home_env_key, home_env_val, max_store_bytes }
    }

    #[cfg(not(unix))]
    pub(crate) fn detached(
        _home: Option<crate::store::HomeRoot<'_>>,
        _max_store_bytes: Option<u64>,
        _alloc: StoreAlloc,
    ) -> BgGc {
        BgGc::None
    }

    /// Whether this handle can spawn a detached background GC helper.
    pub(crate) fn is_detached(&self) -> bool {
        !matches!(self, BgGc::None)
    }

    /// Spawns detached `blaze gc --background` in a new session with `/dev/null` stdio when no
    /// other GC process currently holds `v2/store/gc.lock`. Returns `true` if a child was spawned,
    /// `false` if skipped (non-detached handle or GC already active). Never waits for the child.
    pub(crate) fn spawn(&self, blaze_dir: &std::path::Path, err: &mut dyn std::io::Write) -> bool {
        match self {
            BgGc::None => false,
            #[cfg(unix)]
            BgGc::Detached { exe, home_env_key, home_env_val, max_store_bytes } => {
                // Fast non-blocking probe of `gc.lock`: skip spawning a duplicate `blaze gc`
                // process on every rapid edit while an existing background GC is already running.
                match gc_lock_is_free(blaze_dir) {
                    Ok(true) => {}
                    Ok(false) => return false,
                    Err(error) => {
                        let said = writeln!(
                            err,
                            "blaze: warning: failed to probe background gc lock: {error}"
                        );
                        let _ = said;
                        return false;
                    }
                }
                let mut command = std::process::Command::new(exe);
                command
                    .args(BG_GC_ARGS)
                    .env(home_env_key, home_env_val.as_str())
                    .current_dir(home_env_val.as_str())
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                if let Some(bytes) = max_store_bytes {
                    command.env(ENV_MAX_BYTES, bytes.to_string());
                }
                use std::os::unix::process::CommandExt as _;
                command.process_group(0);
                if let Err(error) = command.spawn() {
                    let said = writeln!(
                        err,
                        "blaze: warning: failed to start detached background gc: {error}"
                    );
                    let _ = said;
                    return false;
                }
                true
            }
        }
    }
}

/// Non-blocking check of whether `v2/store/gc.lock` is currently unheld by another GC process.
/// Immediately releases the probe lock if free so a newly spawned `blaze gc --background` can
/// acquire it; returns `Ok(false)` when contended (another GC is already running), or `Err` on
/// lock-path/I/O failure.
pub(crate) fn gc_lock_is_free(blaze_dir: &std::path::Path) -> Result<bool, CliError> {
    Ok(try_acquire_gc_lock(blaze_dir)?.is_some())
}

/// Acquires the non-blocking exclusive GC lock at `<HOME>/.blaze/store/gc.lock`.
/// Returns `Ok(None)` when another GC process already holds the lock.
pub(crate) fn try_acquire_gc_lock(
    blaze_dir: &std::path::Path,
) -> Result<Option<ExclusiveLock<blaze_core::Native>>, CliError> {
    std::fs::create_dir_all(blaze_dir.join(STORE_ROOT))?;
    let driver = blaze_core::native(blaze_dir, 1)?;
    let file = FileName::new("store/gc.lock")
        .ok_or_else(|| CliError::Text { what: "gc lock path is not a valid relative file name" })?;
    ExclusiveLock::try_acquire(driver, file).map_err(|error| CliError::Gc(GcError::Lock(error)))
}

/// Top-level entry for `blaze gc`.
#[cfg(test)]
pub(crate) fn run(
    args: &[String],
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
    heap: &'static blaze_own::Heap,
) -> Result<u8, CliError> {
    let opts = parse_args(args.iter().skip(2).map(String::as_str))?;
    run_options(out, err, heap, opts)
}

pub(crate) fn run_options(
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
    heap: &'static blaze_own::Heap,
    mut opts: GcOpts,
) -> Result<u8, CliError> {
    if opts.max_store_bytes.is_none() {
        opts.max_store_bytes = budget_from_env()?;
    }
    let _summary = run_with(opts, out, err, heap)?;
    Ok(0)
}

/// Core `blaze gc` execution.
pub(crate) fn run_with(
    opts: GcOpts,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
    heap: &'static blaze_own::Heap,
) -> Result<GcSummary, CliError> {
    let probe = OsPidProbe;
    run_with_probe(opts, &probe, out, err, heap)
}

/// Core `blaze gc` execution with an injected [`PidProbe`] seam (rule 78) so deterministic tests
/// can verify live-process session leases and dead-PID lease reaping without OS PID flakiness.
pub(crate) fn run_with_probe(
    opts: GcOpts,
    probe: &impl PidProbe,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
    heap: &'static blaze_own::Heap,
) -> Result<GcSummary, CliError> {
    #[cfg(target_os = "macos")]
    let _qos = if opts.background {
        Some(
            blaze_core::threads::qos::Lowered::at_most(blaze_core::threads::qos::Qos::Background)
                .map_err(|e| CliError::Gc(GcError::Qos(e)))?,
        )
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    if opts.background {
        // Lower CPU priority to nice 19 and I/O priority to idle class so detached
        // `blaze gc --background` on 128-core servers
        // never steals CPU or disk bandwidth from foreground compiles.
        rustix::process::setpriority_process(None, 19).map_err(|errno| {
            CliError::Gc(GcError::Priority {
                call: "setpriority(PRIO_PROCESS, 0, 19)",
                errno: errno.into(),
            })
        })?;
        // rustix has no ioprio_set. This syscall takes IOPRIO_WHO_PROCESS (1), the
        // current thread (0), and IOPRIO_CLASS_IDLE (3) in the top three bits.
        // SAFETY: the kernel reads only these three integer arguments.
        #[allow(
            unsafe_code,
            reason = "rustix has no ioprio_set; the kernel reads only three integer arguments"
        )]
        let changed = unsafe { libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13) };
        if changed == -1 {
            return Err(CliError::Gc(GcError::Priority {
                call: "ioprio_set(IOPRIO_CLASS_IDLE)",
                errno: std::io::Error::last_os_error(),
            }));
        }
    }

    let home = Home::of_env()?;
    let settings = Settings {
        max_store_bytes: opts.max_store_bytes,
        trusted_writer: TRUSTED_BUILDER,
        ..Settings::default()
    };
    let cap_bytes = settings.cap_bytes();
    let now_ns = now_ns();

    // Acquire non-blocking exclusive GC lock unless --dry-run.
    let _lock = if !opts.dry_run {
        match try_acquire_gc_lock(home.dir())? {
            Some(lock) => Some(lock),
            None => {
                if !opts.background {
                    writeln!(out, "blaze gc: another gc process is already running")?;
                }
                return Ok(GcSummary { skipped_locked: true, cap_bytes, ..GcSummary::default() });
            }
        }
    } else {
        None
    };

    let store_exists = home.dir().join(STORE_DIR).exists();

    let boot = crate::store::boot_or_said(err)?;
    let facts = Facts { boot, nonce: nonce().map_err(CliError::Fs)? };

    let pid = std::process::id();
    let self_pid = (pid > 0).then_some(pid);
    if opts.dry_run {
        return run_dry(
            &home,
            &settings,
            facts,
            store_exists,
            now_ns,
            self_pid,
            opts.all_formats,
            probe,
            out,
            heap,
        );
    }

    let mut summary = GcSummary { cap_bytes, ..GcSummary::default() };

    if store_exists {
        #[cfg(target_os = "macos")]
        if let Some(store_root_abs) = home.host_store_root() {
            crate::store::plain_place::exclude_store_from_backup(store_root_abs)?;
        }
        let mut retries = 0;
        let mut totals = Sliced::default();
        let mut register_targets = true;
        // Open the store ONCE: on a compaction conflict (`slice.aborted`), `Plain` refreshes its
        // manifest in-place and maps only delta segments from the concurrent writer so all
        // existing segment `mmap`s and `ReachCache` survive across conflict retries.
        let lent =
            home.open_store_with_liveness(&settings, facts, Liveness::Reached, heap.alloc())?;
        // This process holds `gc.lock` exclusively, so no concurrent GC can unlink segments while
        // it runs multi-slice compaction past `GRACE_NS`.
        lent.set_session_pinned(true);
        lent.set_pid(pid);
        let pid_check: &dyn PidCheck = &OsPidCheck;
        let _reclaimed = lent.reclaim_dead_leases(pid_check);
        summary.bytes_before = lent.total_bytes();
        // A lease published during a scan may be absent from its listing. Bound reclamation
        // by the start of that scan and refresh it before every slice, including retries.
        let refresh_sessions = || {
            let scanned_ns = self::now_ns();
            let sessions = scan_session_leases(home.dir(), self_pid, probe, false);
            lent.set_external_reader_since(sessions.pin_cutoff_ns(scanned_ns), scanned_ns);
        };
        while summary.slices < GC_SLICES_MOST {
            refresh_sessions();
            if register_targets {
                crate::store::roots::register_toolchain_targets(&lent)
                    .map_err(|why| CliError::Store(StoreFailure::Root(why)))?;
                register_targets = false;
            }
            let par = crate::store::CxPar::new();
            let ran = if opts.background {
                lent.compact_par(1, &par)
            } else {
                lent.compact_foreground_par(1, &par)
            }
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
            let slice = *ran
                .first()
                .ok_or_else(|| CliError::Text { what: "GC compaction returned no slice" })?;
            if slice.aborted {
                if retries == GC_CONFLICT_RETRIES_MOST {
                    break;
                }
                retries += 1;
                register_targets = true;
                // `Plain` already adopted the newer manifest and mapped delta segments in-place;
                // re-probe any newly discovered same-boot leases and retry compaction directly.
                let _ = lent.reclaim_dead_leases(pid_check);
                continue;
            }
            totals = totals.and(slice);
            if slice.segments == 0
                && slice.evicted_roots == 0
                && slice.removed == 0
                && slice.orphans == 0
            {
                break;
            }
            summary.slices += 1;
            if !slice.more {
                break;
            }
        }
        // Refresh live session leases before the final metadata-only unlink slice so any newly
        // started `blaze` / `blaze jit-exec` process pins its open generation and recent writes.
        refresh_sessions();
        // Ensure any older retired files whose `GRACE_NS` elapsed before or during compaction
        // are unlinked via a zero-conflict metadata-only slice before exiting.
        if lent
            .plan_gc()
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?
            .retired_ready
            > 0
        {
            let par = crate::store::CxPar::new();
            let cleanup = if opts.background {
                lent.compact_par(1, &par)
            } else {
                lent.compact_foreground_par(1, &par)
            }
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
            for slice in &cleanup {
                if !slice.aborted {
                    totals = totals.and(*slice);
                    if slice.segments > 0
                        || slice.evicted_roots > 0
                        || slice.removed > 0
                        || slice.orphans > 0
                    {
                        summary.slices += 1;
                    }
                }
            }
        }
        // Seal unsealed local segments so post-reboot opens verify them in O(1) without full
        // BLAKE3 re-hashing. Up to 2 passes: pass 1 stamps any earlier-boot segments checked
        // during `map_all` onto the current boot; pass 2 barrier-seals them.
        for _ in 0..2u8 {
            crate::check_cancelled()?;
            let sealed = if opts.background { lent.seal() } else { lent.seal_foreground() }
                .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
            if !sealed || !lent.needs_seal() {
                break;
            }
        }
        summary.bytes_after = lent.total_bytes();
        drop(lent);
        summary.evicted_roots = totals.evicted_roots;
        summary.merge_passes = totals.merge_passes;
        summary.files_unlinked = totals.removed;
    }

    // Clean stale old-format store directories (e.g. f5s2, legacy format <=4 files in v2/store/).
    let found = forms::list(home.dir())?;
    for form in found.iter() {
        if !opts.all_formats && !forms::expired(form, now_ns) {
            continue;
        }
        let gone = remove_other(home.dir(), form).map_err(CliError::Clean)?;
        summary.other_forms_removed += 1;
        summary.other_forms_bytes = summary.other_forms_bytes.saturating_add(gone.bytes);
        if !opts.background {
            writeln!(
                out,
                "removed old-format store ~/.blaze/{}{}: {} files, {} freed",
                gone.path.display(),
                if matches!(form.kind, forms::FormKind::Legacy) { " (format <=4)" } else { "" },
                gone.files,
                blaze_report::ui::fmt_bytes(gone.bytes),
            )?;
        }
    }

    // Sweep dead-PID telemetry rings / build summaries (`runs/`), orphaned test temp dirs
    // (`test/tmp/`), expired legacy run record files (`run/records/`), and evicted CAS binary
    // snapshots (`bins/`, preserving `current`, `previous`, and last K = 5). When the store
    // budget is unlimited (`BLAZE_STORE_MAX_GB=0` / `--max-gb 0`), auxiliary caches are swept by
    // age only (no byte-cap eviction of live `build-script/files` outputs).
    let aux_now_ns = self::now_ns();
    let aux = sweep_aux_for_budget_in_home(
        home.dir(),
        aux_now_ns,
        summary.cap_bytes,
        probe,
        false,
        AuxSweepPlant::None,
    );
    summary.aux_files_removed = aux.files;
    summary.aux_bytes_freed = aux.bytes;
    summary.aux_unread = aux.unread;

    if !opts.background {
        let active_freed = summary.bytes_before.saturating_sub(summary.bytes_after);
        let budget_label = format_budget(summary.cap_bytes);
        writeln!(
            out,
            "blaze gc: store ~/.blaze/{STORE_DIR}: {} -> {} ({} freed; budget {}); {} slices, {} merge passes, {} roots evicted, {} files unlinked",
            blaze_report::ui::fmt_bytes(summary.bytes_before),
            blaze_report::ui::fmt_bytes(summary.bytes_after),
            blaze_report::ui::fmt_bytes(active_freed),
            budget_label,
            summary.slices,
            summary.merge_passes,
            summary.evicted_roots,
            summary.files_unlinked,
        )?;
        if summary.other_forms_removed > 0 {
            writeln!(
                out,
                "blaze gc: removed {} old-format store(s), {} freed",
                summary.other_forms_removed,
                blaze_report::ui::fmt_bytes(summary.other_forms_bytes),
            )?;
        }
        if summary.aux_files_removed > 0 {
            writeln!(
                out,
                "blaze gc: swept {} stale run/temp file(s), {} freed",
                summary.aux_files_removed,
                blaze_report::ui::fmt_bytes(summary.aux_bytes_freed),
            )?;
        }
    }
    if summary.aux_unread > 0 {
        writeln!(
            err,
            "blaze gc: {} run/temp/cache entr(ies) could not be listed, statted, read or removed, and were kept unjudged",
            summary.aux_unread,
        )?;
    }
    Ok(summary)
}

fn run_dry(
    home: &Home,
    settings: &Settings,
    facts: Facts,
    store_exists: bool,
    now_ns: u64,
    self_pid: Option<u32>,
    all_formats: bool,
    probe: &impl PidProbe,
    out: &mut dyn std::io::Write,
    heap: &'static blaze_own::Heap,
) -> Result<GcSummary, CliError> {
    let cap_bytes = settings.cap_bytes();
    let budget_label = format_budget(cap_bytes);
    let mut summary = GcSummary { cap_bytes, ..GcSummary::default() };

    if store_exists {
        let lent =
            home.open_store_with_liveness(settings, facts, Liveness::Reached, heap.alloc())?;
        let active_sessions = scan_session_leases(home.dir(), self_pid, probe, true);
        lent.set_external_reader_since(active_sessions.pin_cutoff_ns(now_ns), now_ns);
        let pid_check: &dyn PidCheck = &OsPidCheck;
        let _reclaimed = lent.reclaim_dead_leases(pid_check);
        let plan = lent
            .plan_gc()
            .map_err(|error| CliError::Store(StoreFailure::Place(PlaceError::Lent(error))))?;
        summary.bytes_before = plan.total_bytes;
        summary.bytes_after = plan.total_bytes.saturating_sub(plan.reclaimable_bytes);
        summary.evicted_roots = plan.evict_roots;
        summary.files_unlinked = plan.retired_ready;
        writeln!(
            out,
            "blaze gc (dry-run): store ~/.blaze/{STORE_DIR}: {} total, {} live, ~{} reclaimable (budget {}, watermarks {}/{})",
            blaze_report::ui::fmt_bytes(plan.total_bytes),
            blaze_report::ui::fmt_bytes(plan.live_bytes),
            blaze_report::ui::fmt_bytes(plan.reclaimable_bytes),
            budget_label,
            format_budget(plan.low_watermark_bytes),
            format_budget(plan.high_watermark_bytes),
        )?;
        writeln!(
            out,
            "blaze gc (dry-run): {} segments, {} roots ({} expired, {} to evict), {} retired files ready to unlink",
            plan.segments,
            plan.total_roots,
            plan.expired_roots,
            plan.evict_roots,
            plan.retired_ready,
        )?;
    } else {
        writeln!(
            out,
            "blaze gc (dry-run): store ~/.blaze/{STORE_DIR}: absent (budget {budget_label})"
        )?;
    }

    let found = forms::list(home.dir())?;
    for form in found.iter() {
        let would_remove = all_formats || forms::expired(form, now_ns);
        if would_remove {
            summary.other_forms_removed += 1;
            summary.other_forms_bytes = summary.other_forms_bytes.saturating_add(form.bytes);
        }
        let action = if would_remove { "would remove" } else { "kept within grace period" };
        match form.kind {
            forms::FormKind::Legacy => writeln!(
                out,
                "blaze gc (dry-run): {action} ~/.blaze/{STORE_ROOT} (format <=4 · {} files · {})",
                form.files,
                blaze_report::ui::fmt_bytes(form.bytes),
            )?,
            forms::FormKind::Folder(name) => writeln!(
                out,
                "blaze gc (dry-run): {action} ~/.blaze/{STORE_ROOT}/{} ({} files · {})",
                name.as_str(),
                form.files,
                blaze_report::ui::fmt_bytes(form.bytes),
            )?,
        }
    }

    let aux = sweep_aux_for_budget_in_home(
        home.dir(),
        now_ns,
        summary.cap_bytes,
        probe,
        true,
        AuxSweepPlant::None,
    );
    summary.aux_files_removed = aux.files;
    summary.aux_bytes_freed = aux.bytes;
    summary.aux_unread = aux.unread;
    if aux.files > 0 {
        writeln!(
            out,
            "blaze gc (dry-run): would sweep {} stale run/temp file(s), {}",
            aux.files,
            blaze_report::ui::fmt_bytes(aux.bytes),
        )?;
    }
    if aux.unread > 0 {
        writeln!(
            out,
            "blaze gc (dry-run): {} run/temp/cache entr(ies) could not be listed, statted or read, and would be kept unjudged",
            aux.unread
        )?;
    }

    Ok(summary)
}

fn format_budget(bytes: u64) -> String {
    if bytes == u64::MAX {
        "unlimited".to_owned()
    } else {
        format!("{}", blaze_report::ui::fmt_bytes(bytes))
    }
}

// ---- Auxiliary directory sweeps (`runs`, `test/tmp`, `run/records`, `bins`) ----

/// Runs directory beneath `<HOME>/.blaze`.
const RUNS_DIR: &str = "runs";
/// Test temporary root beneath `<HOME>/.blaze`.
const TEST_TMP_DIR: &str = "test/tmp";
/// Legacy run records / native dylib directory beneath `<HOME>/.blaze`.
const RUN_RECORDS_DIR: &str = "run/records";
/// Native unit work root (`<cmd>/{pkg,out,deps,facts,jobs}/...`) beneath `<HOME>/.blaze`.
const NATIVE_WORK_DIR: &str = blaze_paths::home::names::NATIVE_WORK;
/// Build-script emitted file cache beneath `<HOME>/.blaze`.
const BUILD_SCRIPT_FILES_DIR: &str = "build-script/files";
/// Immutable on-disk ELF inode records beneath `<HOME>/.blaze` (swept independently of
/// `build-script/records` so individual records expire past `CACHE_EXPIRY_NS` and evict LRU).
const ELF_INODE_RECORDS_DIR: &str = "build-script/records/elf-inodes-v1";
/// Fetched dependency source records beneath `<HOME>/.blaze`.
const SOURCES_DIR: &str = blaze_paths::home::names::SOURCES;
/// Compiled proc-macro module cache beneath `<HOME>/.blaze`.
const PROC_MACRO_COMPILED_DIR: &str = "proc-macro/compiled";
/// Proc-macro expansion record cache beneath `<HOME>/.blaze`.
const PROC_MACRO_EXPANSIONS_DIR: &str = "proc-macro/expansions";
/// Immutable CAS Blaze binary snapshot shelf beneath `<HOME>/.blaze`.
const BINS_DIR: &str = blaze_paths::home::names::BINS;
/// Retired legacy directories beneath `<HOME>/.blaze` that this blaze never reads or writes
/// (layout.rs `Scope::All` retired rows; store.rs `OLD_HOME`).
const LEGACY_RETIRED_DIRS: [&str; 3] = ["shared", "own", "daemon"];
/// Scratch temporary directory root (`~/.blaze/t/`) holding `bd-*` / `*-<pid>-*` scratch dirs.
const SCRATCH_TMP_DIR: &str = "t";
/// Toolchain shelf root beneath `<HOME>/.blaze`.
const TOOLCHAIN_DIR: &str = blaze_paths::home::names::TOOLCHAIN;
/// Remaining rebuildable cache directories (never touching `modules/` bootstrap dirs) expired at
/// [`CACHE_EXPIRY_NS`] (`ROOT_LIFE_NS` = 14 days, matching store root lifetime).
const CACHE_EXPIRY_DIRS: [&str; 4] = [
    "build-script/compiled",
    "build-script/records",
    BUILD_SCRIPT_FILES_DIR,
    blaze_paths::home::names::SDK_ANSWERS,
];
/// Tightened size caps for auxiliary directories under `<HOME>/.blaze/` so total disk footprint
/// stays bounded. When a directory exceeds its cap, oldest-mtime entries evict down to 75%.
pub(crate) const BUILD_SCRIPT_FILES_MAX_BYTES: u64 = 4 << 30;
pub(crate) const NATIVE_WORK_MAX_BYTES: u64 = 2 << 30;
pub(crate) const RUN_RECORDS_MAX_BYTES: u64 = 2 << 30;
pub(crate) const SOURCES_MAX_BYTES: u64 = 2 << 30;
pub(crate) const PROC_MACRO_MAX_BYTES: u64 = 1 << 30;
pub(crate) const ELF_INODE_RECORDS_MAX_BYTES: u64 = 16 << 20;
/// Stale age threshold (24 hours) for non-PID scratch directories under `~/.blaze/t/`.
pub(crate) const SCRATCH_STALE_NS: u64 = 24 * 3600 * 1_000_000_000;
/// Low-watermark percentage (75%) after an auxiliary LRU sweep (matches store GC watermarks).
const AUX_LOW_WATERMARK_PCT: u64 = 75;
/// Total directory entries visited across one auxiliary size-budget scan (rule 18).
const AUX_BUDGET_VISIT_MOST: usize = 65_536;
/// Maximum file/directory removal operations performed across one auxiliary GC pass (rule 18:
/// shared cap prevents nested-loop multiplication across directory trees).
pub(crate) const AUX_OPS_MOST: usize = 16_384;

/// Size-budget caps (in bytes; `0` = age-only) for the three largest auxiliary directories.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct AuxCaps {
    pub(crate) build_script_files: u64,
    pub(crate) native_work: u64,
    pub(crate) run_records: u64,
}

impl AuxCaps {
    pub(crate) const DEFAULT: AuxCaps = AuxCaps {
        build_script_files: BUILD_SCRIPT_FILES_MAX_BYTES,
        native_work: NATIVE_WORK_MAX_BYTES,
        run_records: RUN_RECORDS_MAX_BYTES,
    };

    /// Age-only auxiliary caps (`0` = no byte-budget eviction) used when `BLAZE_STORE_MAX_GB=0` /
    /// `--max-gb 0` sets an unlimited store budget.
    pub(crate) const UNBOUNDED: AuxCaps =
        AuxCaps { build_script_files: 0, native_work: 0, run_records: 0 };
}

/// Bounded budgets for one auxiliary GC sweep (rule 18: bounded progress).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct AuxLimits {
    pub(crate) caps: AuxCaps,
    /// Shared maximum removal/tree-expansion operations across the entire auxiliary sweep.
    pub(crate) max_ops: usize,
    /// Maximum directory entries visited during byte-budget scans per capped directory.
    pub(crate) max_visits: usize,
}

impl AuxLimits {
    pub(crate) const DEFAULT: AuxLimits = AuxLimits {
        caps: AuxCaps::DEFAULT,
        max_ops: AUX_OPS_MOST,
        max_visits: AUX_BUDGET_VISIT_MOST,
    };
}

/// Target low-watermark byte budget (75% of `cap`) for auxiliary LRU eviction.
const fn aux_low_watermark(cap: u64) -> u64 {
    (cap / 100)
        .saturating_mul(AUX_LOW_WATERMARK_PCT)
        .saturating_add(((cap % 100).saturating_mul(AUX_LOW_WATERMARK_PCT)) / 100)
}
/// Maximum bytes read when verifying the active `PINNED` toolchain manifest (typically ~64 KiB).
const TOOLCHAIN_MANIFEST_MOST: u64 = 8 << 20;
/// Expiry window for cache directories and superseded toolchain packs (14 days = `ROOT_LIFE_NS`).
pub(crate) const CACHE_EXPIRY_NS: u64 = blaze_cas::plain::ROOT_LIFE_NS;

/// Maximum entries inspected per auxiliary directory in one GC pass (rule 18).
const AUX_SWEEP_MOST: usize = 4096;
/// Maximum depth when removing an orphaned temp directory iteratively (rule 18).
const TREE_DEPTH_MOST: usize = 32;
/// Maximum bytes read from a `.meta` file when checking its PID.
const META_READ_MOST: u64 = 64 << 10;
/// Grace period for dead-PID telemetry rings while a live viewer holds `viewer.lock` (4x viewer's
/// 15s `collect_after`).
pub(crate) const VIEWER_DEAD_GRACE_NS: u64 = 60 * 1_000_000_000;
/// Fallback age threshold for `.telem` / temp dirs whose `.meta` or PID is missing/unparseable.
pub(crate) const ORPHAN_GRACE_NS: u64 = 3600 * 1_000_000_000;
/// Maximum historical `.build.json` summaries retained in `v2/runs/` (matches viewer's `builds_most`).
const BUILDS_KEEP_MOST: usize = 64;
/// Maximum age for `.build.json` summaries and unreferenced `v2/run/records/` files (7 days).
pub(crate) const AUX_EXPIRY_NS: u64 = 7 * 86_400 * 1_000_000_000;

/// Process liveness state reported by [`PidProbe`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PidState {
    Alive,
    Dead,
    Unknown,
}

/// Process liveness seam (rule 78) so auxiliary GC sweeps run deterministically under `SimWorld`.
pub(crate) trait PidProbe {
    fn probe(&self, pid: u32) -> PidState;
}

/// Native Unix PID probe via `kill(pid, 0)` (safe, allocation-free).
pub(crate) struct OsPidProbe;

impl PidProbe for OsPidProbe {
    #[cfg_attr(
        windows,
        expect(unsafe_code, reason = "Windows process probing owns and closes its process handle")
    )]
    fn probe(&self, pid: u32) -> PidState {
        #[cfg(unix)]
        {
            let Ok(pid_i32) = i32::try_from(pid) else {
                return PidState::Unknown;
            };
            if pid_i32 <= 0 {
                return PidState::Dead;
            }
            let Some(pid) = rustix::process::Pid::from_raw(pid_i32) else {
                return PidState::Dead;
            };
            match rustix::process::test_kill_process(pid) {
                Ok(()) | Err(rustix::io::Errno::PERM) => PidState::Alive,
                Err(rustix::io::Errno::SRCH) => PidState::Dead,
                Err(_) => PidState::Unknown,
            }
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::{
                CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, GetLastError,
                WAIT_OBJECT_0, WAIT_TIMEOUT,
            };
            use windows_sys::Win32::System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                WaitForSingleObject,
            };
            if pid == 0 {
                return PidState::Dead;
            }
            // SAFETY: OpenProcess returns a distinct owned handle on success.
            let mut handle = unsafe {
                OpenProcess(windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE, 0, pid)
            };
            let query_only = handle.is_null() && unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
            if query_only {
                // SAFETY: this fallback requests only the process exit code.
                handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            }
            if handle.is_null() {
                // SAFETY: GetLastError reads the error of the immediately preceding OpenProcess.
                return match unsafe { GetLastError() } {
                    ERROR_INVALID_PARAMETER => PidState::Dead,
                    ERROR_ACCESS_DENIED => PidState::Alive,
                    _ => PidState::Unknown,
                };
            }
            let state = if query_only {
                let mut code = 0;
                // SAFETY: handle is live and code is writable.
                if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
                    PidState::Unknown
                } else if code == 259 {
                    PidState::Alive
                } else {
                    PidState::Dead
                }
            } else {
                // SAFETY: handle is live; zero timeout only probes its current state.
                match unsafe { WaitForSingleObject(handle, 0) } {
                    WAIT_OBJECT_0 => PidState::Dead,
                    WAIT_TIMEOUT => PidState::Alive,
                    _ => PidState::Unknown,
                }
            };
            // SAFETY: OpenProcess transferred this one owned handle to us.
            unsafe { CloseHandle(handle) };
            state
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = pid;
            PidState::Unknown
        }
    }
}

/// Planted bug controls for auxiliary GC DST tests (rule 43).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AuxSweepPlant {
    None,
    /// Planted bug: treats `PidState::Alive` as `Dead`, proving the test oracle catches live-run
    /// deletion.
    #[cfg(test)]
    IgnorePidAlive,
    /// Planted bug: ignores the active `PINNED` toolchain pack set, proving the test oracle
    /// catches active-pack deletion.
    #[cfg(test)]
    IgnoreActiveToolchain,
    /// Planted bug: ignores live session leases under `store/locks/`, proving the test oracle
    /// catches active/recently-written record unlinking while a live process runs.
    #[cfg(test)]
    IgnoreSessionLease,
}

/// Counts from an auxiliary directory sweep.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct AuxSummary {
    pub(crate) files: u32,
    pub(crate) bytes: u64,
    /// Entries the sweep could not list, stat, read or remove: kept, never judged as old or
    /// dead from a failed read, and counted so the run says so (`blaze gc`'s output) instead of
    /// passing over them quietly (rule 3).
    pub(crate) unread: u32,
}

impl AuxSummary {
    /// One entry the sweep could not list, stat, read or remove (see `unread`).
    fn unread_one(&mut self) {
        self.unread = self.unread.saturating_add(1);
    }
}

/// Pure parser for `pid=<u32>` inside a run's `.meta` file (`viewer/pump.rs` format).
pub(crate) fn parse_meta_pid(bytes: &[u8]) -> Option<u32> {
    let text = core::str::from_utf8(bytes).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("pid=") {
            let pid = rest.trim().parse::<u32>().ok()?;
            return (pid > 0).then_some(pid);
        }
    }
    None
}

/// Pure parser for leading `<pid>-...` directory names under `v2/test/tmp/` and `v2/native-work/`.
pub(crate) fn parse_pid_prefix(name: &str) -> Option<u32> {
    let (head, _) = name.split_once('-')?;
    let pid = head.parse::<u32>().ok()?;
    (pid > 0).then_some(pid)
}

/// Pure parser for a process ID embedded in a `v2/native-work/` entry name:
/// - `<64-hex>-<pid>-<seq>` or `<64-hex>-<pid>-<seq>.lock` (native unit run folders/locks,
///   `blaze-proc-macro/src/native_unit.rs`);
/// - `<pid>-<rest>` (PID-prefixed temp directories).
/// Returns `None` for legacy key-only names without a PID (e.g. `oldkey`).
pub(crate) fn parse_native_work_pid(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(".lock").unwrap_or(name);
    if stem.as_bytes().get(64) == Some(&b'-')
        && blaze_toolchain::parse_hex(&stem.as_bytes()[..64]).is_some()
    {
        let parts = stem.get(65..).and_then(|rest| rest.split_once('-'));
        if let Some((pid_str, _)) = parts.filter(|(_, seq)| seq.parse::<u64>().is_ok()) {
            let pid = pid_str.parse::<u32>().ok()?;
            return (pid > 0).then_some(pid);
        }
    }
    parse_pid_prefix(stem)
}

/// Pure parser for a process ID embedded in a `~/.blaze/t/` scratch entry name:
/// - `<64-hex>-<pid>-<seq>[.lock]` or `<pid>-<rest>` (same as [`parse_native_work_pid`]);
/// - `<prefix>-<pid>-<suffix>[.lock]` (e.g. `bd-4242-0`, `work-4242-tmp`).
pub(crate) fn parse_scratch_pid(name: &str) -> Option<u32> {
    if let Some(pid) = parse_native_work_pid(name) {
        return Some(pid);
    }
    let stem = name.strip_suffix(".lock").unwrap_or(name);
    let (head, _tail) = stem.rsplit_once('-')?;
    head.rsplit_once('-')
        .and_then(|(_, pid)| pid.parse::<u32>().ok())
        .filter(|&pid| pid > 0)
        .or_else(|| stem.split_once('-').and_then(|(_, rest)| parse_pid_prefix(rest)))
}

fn effective_pid_state(pid_state: Option<PidState>, plant: AuxSweepPlant) -> Option<PidState> {
    match (pid_state, plant) {
        #[cfg(test)]
        (Some(PidState::Alive), AuxSweepPlant::IgnorePidAlive) => Some(PidState::Dead),
        (state, _) => state,
    }
}

/// Sans-IO decision for whether a run's `.telem`/`.meta` pair should be swept.
pub(crate) fn should_sweep_run(
    pid_state: Option<PidState>,
    viewer_active: bool,
    mtime_ns: u64,
    now_ns: u64,
    plant: AuxSweepPlant,
) -> bool {
    let age_ns = now_ns.saturating_sub(mtime_ns);
    match effective_pid_state(pid_state, plant) {
        Some(PidState::Alive) => false,
        Some(PidState::Dead) => !viewer_active || age_ns >= VIEWER_DEAD_GRACE_NS,
        Some(PidState::Unknown) | None => age_ns >= ORPHAN_GRACE_NS,
    }
}

/// Probes whether a live telemetry viewer currently holds `LOCK_SH` on `<HOME>/.blaze/runs/viewer.lock`.
/// Fast path: 1 `stat` syscall returning `false` when `viewer.lock` does not exist (never creates it).
pub(crate) fn viewer_lock_is_held(blaze_dir: &std::path::Path) -> bool {
    let path = blaze_dir.join(RUNS_DIR).join(blaze_launch::telemetry::VIEWER_LOCK_LEAF);
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
        Ok(_) => {}
    }
    let Ok(driver) = blaze_core::native(blaze_dir, 1) else { return true };
    let Some(file) = FileName::new("runs/viewer.lock") else { return true };
    match ExclusiveLock::try_acquire(driver, file) {
        Ok(Some(lock)) => {
            drop(lock);
            false
        }
        Ok(None) | Err(_) => true,
    }
}

#[inline]
fn take_op(ops_budget: &mut usize) -> bool {
    if *ops_budget == 0 {
        return false;
    }
    *ops_budget -= 1;
    true
}

#[path = "gc_aux.rs"]
mod aux;

pub(crate) use aux::sweep_aux_for_budget_in_home;

#[cfg(test)]
#[path = "gc_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "gc_unified_tests.rs"]
mod unified_gc_tests;
