//! Bounded, atomic local toolchain shelf self-healing ([`ensure_toolchain_with_env`]).
//!
//! When `crates/blaze-toolchain/PINNED` advances on `main` or a branch and `~/.blaze/toolchain/<id>`
//! is missing locally, this module:
//! 1. Fast-paths (`0` locks, `0` status lines, `0` cutter calls) when `<shelf>/<id>` and every
//!    crate pack referenced by its manifest are already present and valid.
//! 2. Refuses cleanly with a `FixBox` naming the exact missing `PINNED` hash when
//!    `BLAZE_NO_AUTO_TOOLCHAIN_CUT=1` is set or matching Blaze checkout sources are unavailable.
//! 3. Otherwise acquires a per-hash exclusive lockfile `<shelf>/.<id>.lock` (bounded wait via
//!    the caller's [`ShelfClock`]), re-checks the shelf after locking (eliminating duplicate
//!    concurrent cuts), then cuts the verified shelf in-process from checkout sources.
//! 4. Strictly verifies `ToolchainView::open` + exact digest equality (`actual == expected`) +
//!    every pack's BLAKE3 footer and length BEFORE installing packs atomically first and the
//!    manifest atomically last. Never silently substitutes a stale or mismatched shelf.

use core::fmt;
use core::time::Duration;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{ErrorKind, IsTerminal as _, Write as _};
use std::path::{Path as StdPath, PathBuf};

use blaze_own::Alloc;
use blaze_proc_macro::clang_shelf::ShelfMode;
use blaze_report::frame::{Caps, FixBox, FixOption, fix_box};
use blaze_tool_rt::home::HomeRoot;
use blaze_toolchain::{ToolchainId, ToolchainView};
use bstd::clock::Clock;
use bstd::cx::Cx;

use super::ToolchainEnsureEnv;
use super::cut::{self, CutError, CutShelfOutput, CutWorkspaceRequest};

/// Environment variable disabling automatic local toolchain shelf cutting (for tests/CI).
pub(crate) const NO_AUTO_CUT_ENV: &str = "BLAZE_NO_AUTO_TOOLCHAIN_CUT";
/// Environment variable forbidding network access (mirrors `--offline`).
pub(crate) const OFFLINE_ENV: &str = "BLAZE_OFFLINE";

/// Maximum ancestors walked upward from the checkout root when searching for a Blaze repository.
const MAX_WORKSPACE_ANCESTORS: usize = 32;
/// Bounded deadline for waiting on a sibling process holding the per-hash shelf lockfile.
const LOCK_WAIT_DEADLINE: Duration = Duration::from_secs(120);
/// Poll interval while waiting on the per-hash shelf lockfile.
const LOCK_POLL_STEP: Duration = Duration::from_millis(50);
/// Hard upper bound on lock-poll iterations (defense-in-depth alongside `LOCK_WAIT_DEADLINE`).
const MAX_LOCK_POLLS: usize = 10_000;
/// Maximum unique temporary-file allocation retries on `AlreadyExists`.
const MAX_TMP_ATTEMPTS: usize = 64;

#[derive(Clone, Copy)]
enum EnsureIgnore {
    RemoveTempFile,
    StatusStderrLine,
    NonUtf8EnvVar,
}

impl bstd::error::Why for EnsureIgnore {
    fn id(self) -> &'static str {
        match self {
            EnsureIgnore::RemoveTempFile => "best-effort cleanup of a temporary shelf staging file after an error",
            EnsureIgnore::StatusStderrLine => "informational toolchain status line on stderr must not abort a verified ensure",
            EnsureIgnore::NonUtf8EnvVar => "non-UTF-8 opt-out/offline env var value is treated as unset",
        }
    }
}

/// Typed clock/sleep capability for bounded waits and unique staging filenames (Rule 75).
pub(crate) trait ShelfClock {
    /// Monotonic elapsed duration since an arbitrary fixed origin.
    fn now(&self) -> Duration;
    /// Wall-clock nanoseconds since Unix epoch (used only to salt atomic temp filenames).
    fn wall_ns(&self) -> u64;
    /// Sleeps for `step`, respecting cancellation when backed by `bstd::cx::Cx`.
    fn sleep(&self, step: Duration) -> Result<(), SleepError>;
}

/// Production [`ShelfClock`] backed by `bstd::clock::Clock` + `bstd::cx::Cx` (zero ambient clock).
struct BstdShelfClock<'a> {
    cx: &'a Cx,
    clock: &'a Clock,
}

#[cfg(all(target_pointer_width = "64", not(mblaze)))]
const _: () = assert!(core::mem::size_of::<BstdShelfClock<'_>>() == 16);

impl ShelfClock for BstdShelfClock<'_> {
    fn now(&self) -> Duration {
        self.clock.now().since_start()
    }

    fn wall_ns(&self) -> u64 {
        self.clock.wall().as_ns()
    }

    fn sleep(&self, step: Duration) -> Result<(), SleepError> {
        self.clock
            .sleep(self.cx, step)
            .map_err(|e| SleepError::new(format!("wait sleep interrupted: {e}")))
    }
}

/// Typed error from interrupted shelf-lock waiting.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct SleepError {
    pub(crate) detail: String,
}

impl SleepError {
    pub(crate) fn new(detail: String) -> SleepError {
        SleepError { detail }
    }
}

impl fmt::Display for SleepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.detail.as_str())
    }
}

impl core::error::Error for SleepError {}

/// Typed error from reading `<workspace>/crates/blaze-toolchain/PINNED`.
#[derive(Clone, PartialEq, Eq, Debug)]
enum PinReadError {
    Io(String),
    InvalidHex,
}

impl fmt::Display for PinReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PinReadError::Io(detail) => write!(f, "unreadable ({detail})"),
            PinReadError::InvalidHex => f.write_str("not 64 lower-case hex digits"),
        }
    }
}

/// Explicit configuration passed into [`ensure_local_toolchain_shelf_with`] (Rule 75).
pub(crate) struct EnsureConfig<'a> {
    /// Target toolchain shelf directory (e.g. `<home>/.blaze/toolchain`).
    pub(crate) shelf_dir: &'a StdPath,
    /// Human-facing label for the shelf in the single status line (e.g. `~/.blaze/toolchain`).
    pub(crate) shelf_label: &'a str,
    /// Exact `PINNED` toolchain digest required by this `blaze` binary.
    pub(crate) expected_id: ToolchainId,
    /// Blaze repository checkout root found from the invocation or executable, else `None`.
    pub(crate) workspace_root: Option<&'a StdPath>,
    /// Explicit opt-out (`BLAZE_NO_AUTO_TOOLCHAIN_CUT=1`).
    pub(crate) no_auto_cut: bool,
    /// Maximum time to wait for a sibling process holding `.<hash>.lock`.
    pub(crate) lock_wait_deadline: Duration,
}

/// Verified outcome of [`ensure_local_toolchain_shelf_with`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum EnsureOutcome {
    /// The exact verified manifest and every referenced pack were already installed locally.
    AlreadyPresent { manifest_path: PathBuf },
    /// Cut from local Blaze workspace sources, digest-verified, and installed atomically.
    CutFromWorkspace { manifest_path: PathBuf, files_written: usize },
}

impl EnsureOutcome {
    /// Path to the verified `<shelf>/<expected_id>` manifest file on disk.
    pub(crate) fn manifest_path(&self) -> &StdPath {
        match self {
            EnsureOutcome::AlreadyPresent { manifest_path }
            | EnsureOutcome::CutFromWorkspace { manifest_path, .. } => manifest_path.as_path(),
        }
    }
}

impl fmt::Display for EnsureOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnsureOutcome::AlreadyPresent { manifest_path } => {
                write!(f, "toolchain shelf already present at {}", manifest_path.display())
            }
            EnsureOutcome::CutFromWorkspace { manifest_path, files_written } => {
                write!(
                    f,
                    "toolchain shelf cut from workspace into {} ({files_written} file(s) written)",
                    manifest_path.display()
                )
            }
        }
    }
}

/// Typed, lossless refusal from [`ensure_local_toolchain_shelf_with`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum EnsureError {
    /// Auto-ensure was explicitly disabled via `BLAZE_NO_AUTO_TOOLCHAIN_CUT=1`.
    DisabledByEnv {
        id: ToolchainId,
        shelf_dir: PathBuf,
        has_workspace: bool,
        rendered_fix: String,
    },
    /// No matching Blaze checkout sources are available for cutting the pinned shelf.
    Unavailable {
        id: ToolchainId,
        shelf_dir: PathBuf,
        reason: String,
        rendered_fix: String,
    },
    /// The cutter produced a manifest whose BLAKE3 digest does not match `expected`.
    DigestMismatch {
        expected: ToolchainId,
        found: ToolchainId,
        shelf_dir: PathBuf,
    },
    /// The cutter produced manifest bytes that failed `ToolchainView::open`.
    InvalidManifest {
        expected: ToolchainId,
        shelf_dir: PathBuf,
        detail: String,
    },
    /// A pack referenced by the freshly cut manifest was missing or failed BLAKE3/length checks.
    PackVerificationFailed {
        expected_toolchain: ToolchainId,
        pack_digest: [u8; 32],
        detail: String,
    },
    /// An existing file on disk under the expected digest is corrupt or holds mismatched bytes.
    CorruptExisting { path: PathBuf, detail: String },
    /// Timed out waiting on another process holding the per-hash lockfile.
    LockTimeout { lock_path: PathBuf, waited_secs: u64 },
    /// Bounded wait was interrupted or cancelled by `Cx` before completion.
    Interrupted { what: &'static str, detail: String },
    /// Filesystem error while creating directories, locking, or atomically installing files.
    Io { what: &'static str, path: PathBuf, detail: String },
    /// Workspace toolchain cutting failed.
    CutFailed {
        id: ToolchainId,
        shelf_dir: PathBuf,
        detail: String,
        rendered_fix: String,
    },
}

impl fmt::Display for EnsureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EnsureError::DisabledByEnv { id, shelf_dir, has_workspace, rendered_fix } => {
                let scope = if *has_workspace {
                    "workspace sources are present, but auto-ensure is disabled"
                } else {
                    "auto-ensure is disabled"
                };
                write!(
                    f,
                    "pinned toolchain {id} is missing from {} ({scope} via {NO_AUTO_CUT_ENV}=1)\n{rendered_fix}",
                    shelf_dir.display()
                )
            }
            EnsureError::Unavailable { id, shelf_dir, reason, rendered_fix } => {
                write!(
                    f,
                    "pinned toolchain {id} is missing from {} ({reason})\n{rendered_fix}",
                    shelf_dir.display()
                )
            }
            EnsureError::DigestMismatch { expected, found, shelf_dir } => {
                write!(
                    f,
                    "refused mismatched toolchain shelf for {}: cut produced digest {found}, expected PINNED {expected} (nothing written; never substituting a mismatched shelf)",
                    shelf_dir.display()
                )
            }
            EnsureError::InvalidManifest { expected, shelf_dir, detail } => {
                write!(
                    f,
                    "refused invalid cut toolchain manifest {expected} for {}: {detail}",
                    shelf_dir.display()
                )
            }
            EnsureError::PackVerificationFailed { expected_toolchain, pack_digest, detail } => {
                write!(
                    f,
                    "refused toolchain {expected_toolchain} pack {}: {detail}",
                    blaze_toolchain::Hex::of(pack_digest)
                )
            }
            EnsureError::CorruptExisting { path, detail } => {
                write!(
                    f,
                    "existing shelf entry {} is invalid ({detail}); remove it and retry",
                    path.display()
                )
            }
            EnsureError::LockTimeout { lock_path, waited_secs } => {
                write!(
                    f,
                    "timed out after {waited_secs}s waiting for toolchain shelf lock {}",
                    lock_path.display()
                )
            }
            EnsureError::Interrupted { what, detail } => {
                write!(f, "{what} interrupted: {detail}")
            }
            EnsureError::Io { what, path, detail } => {
                write!(f, "{what} {}: {detail}", path.display())
            }
            EnsureError::CutFailed { id, shelf_dir, detail, rendered_fix } => {
                write!(
                    f,
                    "failed cutting pinned toolchain {id} into {}: {detail}\n{rendered_fix}",
                    shelf_dir.display()
                )
            }
        }
    }
}

impl core::error::Error for EnsureError {}

/// Injectable seam for cutting a toolchain from checkout sources (Rule 23 / 78).
pub(crate) trait ToolchainCutter {
    /// Cuts the canonical toolchain manifest and source packs from a local Blaze checkout.
    fn cut_from_workspace(
        &mut self,
        workspace_root: &StdPath,
        expected_id: ToolchainId,
    ) -> Result<CutShelfOutput, CutError>;

}

/// Strategy selected when the pinned shelf is missing locally.
#[derive(Clone, PartialEq, Eq, Debug)]
enum EnsureStrategy {
    /// Cut in-process from matching Blaze workspace sources.
    CutWorkspace { workspace_root: PathBuf },
}

/// State of `<shelf_dir>/<expected_id>` and its referenced packs on disk.
#[derive(Clone, PartialEq, Eq, Debug)]
enum ShelfState {
    Complete { manifest_path: PathBuf },
    Missing,
    Corrupt { path: PathBuf, detail: String },
}

/// Parses boolean opt-in/opt-out env vars (`1`, `true`, `TRUE`, `yes`, `YES`).
fn is_truthy_env(value: &str) -> bool {
    matches!(value.trim(), "1" | "true" | "TRUE" | "yes" | "YES")
}

/// Strips a single trailing `\r\n` or `\n` from `crates/blaze-toolchain/PINNED`.
fn strip_pin_newline(bytes: &[u8]) -> &[u8] {
    bytes.strip_suffix(b"\r\n").or_else(|| bytes.strip_suffix(b"\n")).unwrap_or(bytes)
}

/// Returns `true` when `dir` holds the required Blaze workspace toolchain sources.
fn is_blaze_workspace_checkout(dir: &StdPath) -> bool {
    dir.join("crates/blaze-toolchain/PINNED").is_file()
        && dir.join("toolchain/UPSTREAM").is_file()
        && dir.join("toolchain/rust-src.sha256").is_file()
        && dir.join("Cargo.lock").is_file()
        && dir.join(cut::ANSWERS_PATH).is_file()
        && dir.join(cut::OWN_TARGETS_PATH).is_file()
}

/// Walks upward from `start` (bounded by [`MAX_WORKSPACE_ANCESTORS`]) to locate a Blaze repo root.
pub(crate) fn find_blaze_repo_root(start: &StdPath) -> Option<PathBuf> {
    for candidate in start.ancestors().take(MAX_WORKSPACE_ANCESTORS) {
        if is_blaze_workspace_checkout(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    None
}

fn find_workspace_root<'a>(
    start: Option<&StdPath>,
    exe_dir: impl FnOnce() -> Option<&'a StdPath>,
) -> Option<PathBuf> {
    start
        .and_then(find_blaze_repo_root)
        .or_else(|| exe_dir().and_then(find_blaze_repo_root))
}

/// Reads and parses `<workspace_root>/crates/blaze-toolchain/PINNED`.
fn read_workspace_pinned(workspace_root: &StdPath) -> Result<ToolchainId, PinReadError> {
    let bytes = std::fs::read(workspace_root.join("crates/blaze-toolchain/PINNED"))
        .map_err(|e| PinReadError::Io(format!("{e}")))?;
    let decoded = blaze_toolchain::parse_hex(strip_pin_newline(&bytes))
        .ok_or(PinReadError::InvalidHex)?;
    Ok(ToolchainId(decoded))
}

/// Checks whether `<shelf_dir>/<expected_id>` and every pack listed in its manifest are present
/// and valid on disk.
fn inspect_shelf(shelf_dir: &StdPath, expected_id: ToolchainId) -> ShelfState {
    let manifest_path = shelf_dir.join(expected_id.hex().as_str());
    let manifest_bytes = match std::fs::read(&manifest_path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return ShelfState::Missing,
        Err(e) => {
            return ShelfState::Corrupt {
                path: manifest_path,
                detail: format!("could not read manifest: {e}"),
            };
        }
    };
    let view = match ToolchainView::open(&manifest_bytes, expected_id) {
        Ok(view) => view,
        Err(e) => {
            return ShelfState::Corrupt {
                path: manifest_path,
                detail: format!("manifest failed verification: {e}"),
            };
        }
    };
    for krate in view.crates() {
        let pack_hex = blaze_toolchain::Hex::of(&krate.pack);
        let pack_path = shelf_dir.join(pack_hex.as_str());
        match std::fs::metadata(&pack_path) {
            Ok(meta) if !meta.is_file() => {
                return ShelfState::Corrupt {
                    path: pack_path,
                    detail: String::from("expected regular pack file, found non-file"),
                };
            }
            Ok(meta) if meta.len() != krate.pack_len => {
                return ShelfState::Corrupt {
                    path: pack_path,
                    detail: format!("pack length {} does not match manifest {}", meta.len(), krate.pack_len),
                };
            }
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => return ShelfState::Missing,
            Err(e) => {
                return ShelfState::Corrupt {
                    path: pack_path,
                    detail: format!("could not stat pack: {e}"),
                };
            }
        }
    }
    ShelfState::Complete { manifest_path }
}

/// Renders an actionable `FixBox` naming the exact missing `PINNED` hash.
fn render_missing_toolchain_fix_box(
    expected_id: ToolchainId,
    include_unset_env: bool,
    caps: Caps,
    alloc: Alloc<'_>,
) -> String {
    let build_label = format!("Build blaze from a checkout with PINNED {expected_id}");
    let options = [
        FixOption {
            label: build_label.as_str(),
            file_hint: "crates/blaze-toolchain/PINNED",
            command: "cd /path/to/blaze && blaze build -p blaze-cli",
            code_lines: &[],
        },
        FixOption {
            label: "Allow automatic local cutting from checkout sources",
            file_hint: "crates/blaze-toolchain/PINNED",
            command: "unset BLAZE_NO_AUTO_TOOLCHAIN_CUT",
            code_lines: &[],
        },
    ];
    let options = if include_unset_env { &options[..] } else { &options[..1] };
    let mut rendered = blaze_own::cap::String::new();
    fix_box(&mut rendered, &FixBox { title: "fix", options }, caps, alloc);
    String::from(rendered.as_str().trim_end_matches('\n'))
}

/// Acquires an exclusive per-hash lockfile `<shelf_dir>/.<id>.lock` within `wait_deadline`.
fn acquire_shelf_lock(
    shelf_dir: &StdPath,
    expected_id: ToolchainId,
    wait_deadline: Duration,
    clock: &dyn ShelfClock,
) -> Result<File, EnsureError> {
    std::fs::create_dir_all(shelf_dir).map_err(|e| EnsureError::Io {
        what: "creating toolchain shelf directory",
        path: shelf_dir.to_path_buf(),
        detail: format!("{e}"),
    })?;
    let lock_path = shelf_dir.join(format!(".{}.lock", expected_id.hex()));
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
    {
        Ok(file) => file,
        Err(e) => {
            return Err(EnsureError::Io {
                what: "opening toolchain shelf lockfile",
                path: lock_path,
                detail: format!("{e}"),
            });
        }
    };
    let started = clock.now();
    for _ in 0..MAX_LOCK_POLLS {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                let elapsed = clock.now().saturating_sub(started);
                if elapsed >= wait_deadline {
                    return Err(EnsureError::LockTimeout {
                        lock_path,
                        waited_secs: wait_deadline.as_secs(),
                    });
                }
                let remaining = wait_deadline.saturating_sub(elapsed);
                let step = LOCK_POLL_STEP.min(remaining);
                if let Err(err) = clock.sleep(step) {
                    return Err(EnsureError::Interrupted {
                        what: "waiting for toolchain shelf lock",
                        detail: err.detail,
                    });
                }
            }
            Err(TryLockError::Error(e)) => {
                return Err(EnsureError::Io {
                    what: "locking toolchain shelf lockfile",
                    path: lock_path,
                    detail: format!("{e}"),
                });
            }
        }
    }
    Err(EnsureError::LockTimeout {
        lock_path,
        waited_secs: wait_deadline.as_secs(),
    })
}

/// Atomically writes `bytes` to `<shelf_dir>/<name>` via a unique sibling temp file and rename.
/// Returns `Ok(true)` if written, `Ok(false)` if an identical file was already present (including
/// when a cross-hash concurrent writer or Windows mapped reader raced at rename), and refuses
/// loudly if an existing file at that digest holds different bytes.
fn install_file_atomically(
    shelf_dir: &StdPath,
    name: &str,
    bytes: &[u8],
    clock: &dyn ShelfClock,
) -> Result<bool, EnsureError> {
    let dst = shelf_dir.join(name);
    match std::fs::read(&dst) {
        Ok(existing) => {
            if existing == bytes {
                return Ok(false);
            }
            return Err(EnsureError::CorruptExisting {
                path: dst,
                detail: String::from("existing file under this digest holds different bytes"),
            });
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => {
            return Err(EnsureError::Io {
                what: "reading existing shelf entry",
                path: dst,
                detail: format!("{e}"),
            });
        }
    }

    let salt = clock.wall_ns();
    let mut created: Option<(PathBuf, File)> = None;
    for attempt in 0..MAX_TMP_ATTEMPTS {
        let candidate = shelf_dir.join(format!(".{name}.tmp.{salt:x}.{attempt}"));
        match OpenOptions::new().write(true).create_new(true).open(&candidate) {
            Ok(file) => {
                created = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(EnsureError::Io {
                    what: "creating temporary shelf file",
                    path: candidate,
                    detail: format!("{e}"),
                });
            }
        }
    }
    let Some((tmp_path, mut file)) = created else {
        return Err(EnsureError::Io {
            what: "allocating unique temporary shelf file",
            path: dst,
            detail: String::from("exhausted temporary filename attempts"),
        });
    };

    let write_res = (|| -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);

    if let Err(e) = write_res {
        if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
            drop(rm_err);
        }
        return Err(EnsureError::Io {
            what: "writing temporary shelf file",
            path: tmp_path,
            detail: format!("{e}"),
        });
    }

    if let Err(rename_err) = std::fs::rename(&tmp_path, &dst) {
        if let Err(rm_err) = std::fs::remove_file(&tmp_path) {
            drop(rm_err);
        }
        // On Windows (or cross-hash concurrent pack installs), replacing an open/mapped file fails
        // with PermissionDenied/AlreadyExists even when `&dst` already holds identical verified bytes.
        match std::fs::read(&dst) {
            Ok(existing) if existing == bytes => return Ok(false),
            Ok(_) => {
                return Err(EnsureError::CorruptExisting {
                    path: dst,
                    detail: String::from("existing file under this digest holds different bytes"),
                });
            }
            Err(_) => {
                return Err(EnsureError::Io {
                    what: "atomically installing shelf file",
                    path: dst,
                    detail: format!("{rename_err}"),
                });
            }
        }
    }

    Ok(true)
}

/// Verifies a cutter's output against `expected_id` and installs packs first, manifest last.
fn verify_and_install_cut(
    shelf_dir: &StdPath,
    expected_id: ToolchainId,
    cut_out: &CutShelfOutput,
    clock: &dyn ShelfClock,
) -> Result<(PathBuf, usize), EnsureError> {
    let actual_id = ToolchainView::id_of_bytes(&cut_out.manifest);
    if actual_id != expected_id || cut_out.id != expected_id {
        let reported = if actual_id != expected_id { actual_id } else { cut_out.id };
        return Err(EnsureError::DigestMismatch {
            expected: expected_id,
            found: reported,
            shelf_dir: shelf_dir.to_path_buf(),
        });
    }
    let view = ToolchainView::open(&cut_out.manifest, expected_id).map_err(|e| {
        EnsureError::InvalidManifest {
            expected: expected_id,
            shelf_dir: shelf_dir.to_path_buf(),
            detail: format!("{e}"),
        }
    })?;

    // Verify every crate pack referenced by the manifest BEFORE mutating disk.
    let mut verified_packs: BTreeMap<[u8; 32], &[u8]> = BTreeMap::new();
    for krate in view.crates() {
        let Some(pack_bytes) = cut_out.packs.get(&krate.pack) else {
            return Err(EnsureError::PackVerificationFailed {
                expected_toolchain: expected_id,
                pack_digest: krate.pack,
                detail: format!("crate `{}` pack was not returned by cutter", krate.name),
            });
        };
        let actual_len = u64::try_from(pack_bytes.len()).map_err(|_| {
            EnsureError::PackVerificationFailed {
                expected_toolchain: expected_id,
                pack_digest: krate.pack,
                detail: String::from("pack length overflows u64"),
            }
        })?;
        if actual_len != krate.pack_len {
            return Err(EnsureError::PackVerificationFailed {
                expected_toolchain: expected_id,
                pack_digest: krate.pack,
                detail: format!("pack length {actual_len} != manifest expected {}", krate.pack_len),
            });
        }
        // Every reference must agree on length. Hash each distinct pack only once.
        if verified_packs.contains_key(&krate.pack) {
            continue;
        }
        if blaze_toolchain::shelf::pack_digest(pack_bytes) != Some(krate.pack) {
            return Err(EnsureError::PackVerificationFailed {
                expected_toolchain: expected_id,
                pack_digest: krate.pack,
                detail: String::from("pack BLAKE3 footer did not match manifest digest"),
            });
        }
        let _prev = verified_packs.insert(krate.pack, pack_bytes.as_slice());
    }

    // Install every verified pack atomically FIRST so no reader ever sees a manifest referencing
    // an uncommitted pack.
    let mut files_written: usize = 0;
    for (digest, pack_bytes) in verified_packs {
        let hex = blaze_toolchain::Hex::of(&digest);
        if install_file_atomically(shelf_dir, hex.as_str(), pack_bytes, clock)? {
            files_written = files_written.saturating_add(1);
        }
    }

    // Order the directory entries too. A durable manifest must never outlive
    // the renames that made its packs reachable.
    #[cfg(unix)]
    let sync_shelf = || {
        File::open(shelf_dir).and_then(|dir| dir.sync_all()).map_err(|e| EnsureError::Io {
            what: "syncing toolchain shelf directory",
            path: shelf_dir.to_path_buf(),
            detail: format!("{e}"),
        })
    };
    #[cfg(unix)]
    sync_shelf()?;

    // Commit the manifest atomically LAST (fsynced before rename).
    let manifest_name = expected_id.hex();
    if install_file_atomically(shelf_dir, manifest_name.as_str(), &cut_out.manifest, clock)? {
        files_written = files_written.saturating_add(1);
    }

    #[cfg(unix)]
    sync_shelf()?;

    match inspect_shelf(shelf_dir, expected_id) {
        ShelfState::Complete { manifest_path } => Ok((manifest_path, files_written)),
        ShelfState::Missing => Err(EnsureError::InvalidManifest {
            expected: expected_id,
            shelf_dir: shelf_dir.to_path_buf(),
            detail: String::from("installed shelf failed post-install completeness check"),
        }),
        ShelfState::Corrupt { path, detail } => Err(EnsureError::CorruptExisting { path, detail }),
    }
}

/// Decides whether to cut from matching checkout sources or refuse loudly.
fn decide_strategy(
    cfg: &EnsureConfig<'_>,
    caps: Caps,
    alloc: Alloc<'_>,
) -> Result<EnsureStrategy, EnsureError> {
    let valid_workspace = cfg.workspace_root.filter(|root| is_blaze_workspace_checkout(root));

    if cfg.no_auto_cut {
        let rendered_fix = render_missing_toolchain_fix_box(cfg.expected_id, valid_workspace.is_some(), caps, alloc);
        return Err(EnsureError::DisabledByEnv {
            id: cfg.expected_id,
            shelf_dir: cfg.shelf_dir.to_path_buf(),
            has_workspace: valid_workspace.is_some(),
            rendered_fix,
        });
    }

    if let Some(root) = valid_workspace {
        match read_workspace_pinned(root) {
            Ok(tree_pin) if tree_pin == cfg.expected_id => {
                return Ok(EnsureStrategy::CutWorkspace {
                    workspace_root: root.to_path_buf(),
                });
            }
            Ok(tree_pin) => {
                let rendered_fix = render_missing_toolchain_fix_box(cfg.expected_id, false, caps, alloc);
                return Err(EnsureError::Unavailable {
                    id: cfg.expected_id,
                    shelf_dir: cfg.shelf_dir.to_path_buf(),
                    reason: format!(
                        "workspace crates/blaze-toolchain/PINNED ({tree_pin}) differs from this binary's PINNED ({})",
                        cfg.expected_id
                    ),
                    rendered_fix,
                });
            }
            Err(pin_err) => {
                let rendered_fix = render_missing_toolchain_fix_box(cfg.expected_id, false, caps, alloc);
                return Err(EnsureError::Unavailable {
                    id: cfg.expected_id,
                    shelf_dir: cfg.shelf_dir.to_path_buf(),
                    reason: format!("workspace crates/blaze-toolchain/PINNED is {pin_err}"),
                    rendered_fix,
                });
            }
        }
    }

    let rendered_fix = render_missing_toolchain_fix_box(cfg.expected_id, false, caps, alloc);
    Err(EnsureError::Unavailable {
        id: cfg.expected_id,
        shelf_dir: cfg.shelf_dir.to_path_buf(),
        reason: String::from("not inside a Blaze repository checkout; build blaze from a checkout so the toolchain can be cut from its sources"),
        rendered_fix,
    })
}

/// Core testable entry point: ensures `cfg.expected_id` is installed and verified on `cfg.shelf_dir`.
pub(crate) fn ensure_local_toolchain_shelf_with<C: ToolchainCutter>(
    cfg: &EnsureConfig<'_>,
    cutter: &mut C,
    clock: &dyn ShelfClock,
    status: &mut dyn FnMut(&str),
    caps: Caps,
    alloc: Alloc<'_>,
) -> Result<EnsureOutcome, EnsureError> {
    // Fast path: shelf already present & verified -> 0 locks, 0 status output, 0 cutter calls.
    match inspect_shelf(cfg.shelf_dir, cfg.expected_id) {
        ShelfState::Complete { manifest_path } => {
            return Ok(EnsureOutcome::AlreadyPresent { manifest_path });
        }
        ShelfState::Corrupt { path, detail } => {
            return Err(EnsureError::CorruptExisting { path, detail });
        }
        ShelfState::Missing => {}
    }

    let strategy = decide_strategy(cfg, caps, alloc)?;

    // Acquire per-hash lockfile so concurrent `blaze` processes never race cutting the same shelf.
    let _lock = acquire_shelf_lock(cfg.shelf_dir, cfg.expected_id, cfg.lock_wait_deadline, clock)?;

    // Double-check after acquiring the lock: a sibling process may have just finished installing it.
    match inspect_shelf(cfg.shelf_dir, cfg.expected_id) {
        ShelfState::Complete { manifest_path } => {
            return Ok(EnsureOutcome::AlreadyPresent { manifest_path });
        }
        ShelfState::Corrupt { path, detail } => {
            return Err(EnsureError::CorruptExisting { path, detail });
        }
        ShelfState::Missing => {}
    }

    let id_hex = cfg.expected_id.hex();
    let hash12 = &id_hex.as_str()[..12];

    match strategy {
        EnsureStrategy::CutWorkspace { workspace_root } => {
            let line = format!(
                "toolchain {hash12} missing locally; cutting from workspace sources into {}...",
                cfg.shelf_label
            );
            status(line.as_str());
            let cut_out = cutter
                .cut_from_workspace(workspace_root.as_path(), cfg.expected_id)
                .map_err(|err| {
                    let rendered_fix = render_missing_toolchain_fix_box(cfg.expected_id, false, caps, alloc);
                    EnsureError::CutFailed {
                        id: cfg.expected_id,
                        shelf_dir: cfg.shelf_dir.to_path_buf(),
                        detail: err.detail,
                        rendered_fix,
                    }
                })?;
            let (manifest_path, files_written) =
                verify_and_install_cut(cfg.shelf_dir, cfg.expected_id, &cut_out, clock)?;
            Ok(EnsureOutcome::CutFromWorkspace {
                manifest_path,
                files_written,
            })
        }
    }
}

/// Live production cutter: cuts in-process from Blaze checkout sources.
struct LiveToolchainCutter {
    sources_dir: Option<PathBuf>,
    cargo_home: Option<PathBuf>,
    offline: bool,
}

impl ToolchainCutter for LiveToolchainCutter {
    fn cut_from_workspace(
        &mut self,
        workspace_root: &StdPath,
        _expected_id: ToolchainId,
    ) -> Result<CutShelfOutput, CutError> {
        let req = CutWorkspaceRequest {
            tree: workspace_root,
            sources_dir: self.sources_dir.as_deref(),
            cargo_home: self.cargo_home.as_deref(),
            offline: self.offline,
        };
        cut::cut_workspace_toolchain(&req)
    }
}

fn read_truthy_env(name: &str) -> bool {
    let Some(raw) = std::env::var_os(name) else {
        return false;
    };
    match raw.into_string() {
        Ok(text) => is_truthy_env(&text),
        Err(os_val) => {
            drop(os_val);
            false
        }
    }
}

/// Ensures `env.toolchain()` is installed locally under `<home_root>/toolchain`, using `env`'s
/// checkout/offline/TLS/clock capabilities.
pub(super) fn ensure_toolchain_with_env<E: ToolchainEnsureEnv>(
    cx: &Cx,
    env: &E,
    home_root: HomeRoot<'_>,
    alloc: Alloc<'_>,
) -> Result<EnsureOutcome, EnsureError> {
    let store_dir = home_root.store_dir();
    let shelf_dir = store_dir.join(blaze_paths::home::names::TOOLCHAIN);
    let sources_dir = store_dir.join(blaze_paths::home::names::SOURCES);

    let no_auto_cut = read_truthy_env(NO_AUTO_CUT_ENV);
    let offline = matches!(env.shelf_mode(), ShelfMode::Offline) || read_truthy_env(OFFLINE_ENV);

    let search_anchor = env.start().or_else(|| {
        let checkout = env.checkout();
        (!checkout.is_empty()).then_some(checkout)
    });
    let workspace_root = find_workspace_root(
        search_anchor.map(StdPath::new),
        || env.exe_dir().ok().map(StdPath::new),
    );

    let cfg = EnsureConfig {
        shelf_dir: shelf_dir.as_path(),
        shelf_label: "~/.blaze/toolchain",
        expected_id: env.toolchain(),
        workspace_root: workspace_root.as_deref(),
        no_auto_cut,
        lock_wait_deadline: LOCK_WAIT_DEADLINE,
    };
    let mut cutter = LiveToolchainCutter {
        sources_dir: Some(sources_dir),
        cargo_home: env.cargo_home().map(PathBuf::from),
        offline,
    };
    let clock = BstdShelfClock { cx, clock: env.clock() };
    let caps = if std::io::stderr().is_terminal() { Caps::FRAMES } else { Caps::LINES };
    let mut emit_status = |line: &str| {
        if let Err(err) = writeln!(std::io::stderr(), "{line}") {
            drop(err);
        }
    };
    ensure_local_toolchain_shelf_with(&cfg, &mut cutter, &clock, &mut emit_status, caps, alloc)
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicU64, Ordering};
    use core::time::Duration;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use blaze_core::wait::{Clock as _, Deadline, Monotonic, sleep_until};
    use blaze_fetch::pack::{Builder, Kind, Limits as PackLimits};
    use blaze_fetch::tree::{self, Entry as TreeEntry};
    use blaze_fetch::{Blake3, Mode};
    use blaze_own::Erased;
    use blaze_report::frame::Caps;
    use blaze_toolchain::record::{self, CrateIn, Role};
    use blaze_toolchain::{ToolchainId, ToolchainView};

    use super::{
        CutError, CutShelfOutput, EnsureConfig, EnsureError, EnsureOutcome, NO_AUTO_CUT_ENV,
        SleepError, ShelfClock, ToolchainCutter, ensure_local_toolchain_shelf_with,
        find_blaze_repo_root, find_workspace_root,
    };
    use crate::test_support::{must_err, must_ok};
    use crate::toolchain::cut;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    struct TestShelfClock {
        mono: Monotonic,
    }

    impl TestShelfClock {
        fn new() -> TestShelfClock {
            TestShelfClock { mono: Monotonic::new() }
        }
    }

    impl ShelfClock for TestShelfClock {
        fn now(&self) -> Duration {
            self.mono.now()
        }

        fn wall_ns(&self) -> u64 {
            TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        }

        fn sleep(&self, step: Duration) -> Result<(), SleepError> {
            let until = Deadline::after(self.mono.now(), step);
            sleep_until("toolchain_shelf.test_sleep", until, &self.mono)
                .map_err(|e| SleepError::new(format!("{e}")))
        }
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> TempDir {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = PathBuf::from(format!(
                ".blaze-tc-ensure-{label}-{}-{seq}",
                std::process::id()
            ));
            must_ok(std::fs::create_dir_all(&path), "create temp test dir");
            TempDir { path }
        }

        fn path(&self) -> &Path {
            self.path.as_path()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if std::fs::remove_dir_all(&self.path).is_err() {}
        }
    }

    fn make_verified_shelf_output(seed: u8) -> CutShelfOutput {
        let frame = must_ok(blaze_mem::Frame::with_reserve(16 << 20, blaze_mem::Tag::Other), "test frame");
        let erased = Erased::new(&frame);
        let alloc = erased.handle();

        let source_bytes = vec![seed; 64];
        let mut entries = vec![TreeEntry {
            path: String::from("src/lib.rs"),
            kind: Mode::File,
            blake3: Blake3::of(&source_bytes),
            len: must_ok(u64::try_from(source_bytes.len()), "len fits u64"),
        }];
        let listing = must_ok(tree::listing(&mut entries), "tree listing");
        let source = Blake3::of(&listing).0;
        let limits = PackLimits { most_files: 16, most_bytes: 1 << 20, most_path: 256 };
        let mut builder = must_ok(
            Builder::new(
                Kind::Tree,
                source,
                limits,
                must_ok(u64::try_from(source_bytes.len()), "len fits u64"),
                alloc,
            ),
            "pack builder",
        );
        must_ok(builder.file("src/lib.rs", Mode::File, &source_bytes), "pack file");
        let pack_buf = must_ok(builder.finish(), "pack finish");
        let pack_bytes = pack_buf.as_slice().to_vec();
        let pack_digest: [u8; 32] = must_ok(pack_bytes[pack_bytes.len() - 32..].try_into(), "32-byte footer");

        let crates = [CrateIn {
            name: "demo_tc",
            version: "0.1.0",
            edition: "2024",
            lib: "demo_tc",
            root: "src/lib.rs",
            dir: "",
            role: Role::Library,
            pack_kind: 3,
            pack_len: must_ok(u64::try_from(pack_bytes.len()), "pack len fits u64"),
            pack: pack_digest,
        }];
        let manifest_buf = must_ok(record::write(&crates, &[], alloc), "manifest record");
        let manifest_buf = manifest_buf;
        let manifest = manifest_buf.as_slice().to_vec();
        let id = ToolchainView::id_of_bytes(&manifest);

        let mut packs = BTreeMap::new();
        let _prev = packs.insert(pack_digest, pack_bytes);
        CutShelfOutput { id, manifest, packs }
    }

    fn write_workspace_stub(root: &Path, pinned: ToolchainId) {
        must_ok(std::fs::create_dir_all(root.join("crates/blaze-toolchain")), "mkdir crates");
        must_ok(std::fs::create_dir_all(root.join("toolchain")), "mkdir toolchain");
        must_ok(std::fs::create_dir_all(root.join("pins/answers")), "mkdir pins/answers");
        must_ok(std::fs::write(root.join("crates/blaze-toolchain/PINNED"), format!("{pinned}\n")), "write PINNED");
        must_ok(std::fs::write(root.join("toolchain/UPSTREAM"), ""), "write upstream pin");
        must_ok(std::fs::write(root.join("toolchain/rust-src.sha256"), ""), "write source manifest");
        must_ok(std::fs::write(root.join("Cargo.lock"), ""), "write root lock");
        must_ok(std::fs::write(root.join(cut::ANSWERS_PATH), "{}"), "write rustc.json");
        must_ok(std::fs::write(root.join(cut::OWN_TARGETS_PATH), "{}"), "write own_targets.json");
    }

    struct FakeCutter {
        cut_calls: usize,
        cut_result: Option<Result<CutShelfOutput, CutError>>,
    }

    impl FakeCutter {
        fn returning(output: CutShelfOutput) -> FakeCutter {
            FakeCutter {
                cut_calls: 0,
                cut_result: Some(Ok(output)),
            }
        }

        fn empty() -> FakeCutter {
            FakeCutter {
                cut_calls: 0,
                cut_result: None,
            }
        }
    }

    impl ToolchainCutter for FakeCutter {
        fn cut_from_workspace(
            &mut self,
            _workspace_root: &Path,
            _expected_id: ToolchainId,
        ) -> Result<CutShelfOutput, CutError> {
            self.cut_calls += 1;
            self.cut_result
                .clone()
                .unwrap_or_else(|| Err(CutError::new(String::from("unexpected cut_from_workspace call"))))
        }

    }

    #[test]
    fn missing_shelf_with_workspace_cuts_once_verifies_digest_and_installs_atomically() {
        let tmp = tempfile::Builder::new().prefix("ws-cut").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x41);
        write_workspace_stub(&ws, expected_out.id);

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(expected_out.clone());
        let mut statuses = Vec::new();
        let outcome = must_ok(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |line| statuses.push(line.to_owned()),
                Caps::LINES,
                erased.handle(),
            ),
            "cut should succeed",
        );

        assert_eq!(cutter.cut_calls, 1, "must invoke cutter exactly once");
        assert!(matches!(outcome, EnsureOutcome::CutFromWorkspace { files_written: 2, .. }));
        assert_eq!(outcome.manifest_path(), shelf.join(expected_out.id.hex().as_str()));
        assert!(outcome.manifest_path().is_file(), "manifest must exist atomically on shelf");

        let hash_hex = expected_out.id.hex();
        let hash12 = &hash_hex.as_str()[..12];
        assert_eq!(statuses,
        vec![format!(
            "toolchain {hash12} missing locally; cutting from workspace sources into ~/.blaze/toolchain..."
        )]);

        // Second call hits the fast path with zero additional cutter calls.
        let mut statuses2 = Vec::new();
        let second = must_ok(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |line| statuses2.push(line.to_owned()),
                Caps::LINES,
                erased.handle(),
            ),
            "second call should find existing shelf",
        );
        assert!(matches!(second, EnsureOutcome::AlreadyPresent { .. }));
        assert_eq!(cutter.cut_calls, 1, "existing shelf must incur zero extra cutter calls");
        assert!(statuses2.is_empty(), "fast path must emit no status line");
    }

    #[test]
    fn digest_mismatch_from_cutter_is_refused_loudly_without_writing_shelf() {
        let tmp = tempfile::Builder::new().prefix("digest-mismatch").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x11);
        let wrong_out = make_verified_shelf_output(0x22);
        assert_ne!(expected_out.id, wrong_out.id);
        write_workspace_stub(&ws, expected_out.id);

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(wrong_out.clone());
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "digest mismatch must be refused loudly",
        );

        assert_eq!(cutter.cut_calls, 1);
        assert_eq!(err,
        EnsureError::DigestMismatch {
            expected: expected_out.id,
            found: wrong_out.id,
            shelf_dir: shelf.clone(),
        });
        let msg = format!("{err}");
        assert!(msg.contains(expected_out.id.hex().as_str()), "{msg}");
        assert!(msg.contains(wrong_out.id.hex().as_str()), "{msg}");
        assert!(!shelf.join(expected_out.id.hex().as_str()).exists(), "must never write expected manifest on mismatch");
        assert!(!shelf.join(wrong_out.id.hex().as_str()).exists(), "must never write wrong manifest on mismatch");
    }

    #[test]
    fn no_auto_cut_env_refuses_cleanly_with_actionable_fixbox() {
        let tmp = tempfile::Builder::new().prefix("no-auto-cut").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x33);
        write_workspace_stub(&ws, expected_out.id);

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: true,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(expected_out.clone());
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "BLAZE_NO_AUTO_TOOLCHAIN_CUT=1 must refuse cleanly",
        );

        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::DisabledByEnv { has_workspace: true, .. }));
        let msg = format!("{err}");
        assert!(msg.contains(expected_out.id.hex().as_str()), "must name exact missing hash: {msg}");
        assert!(msg.contains("blaze build -p blaze-cli"), "must include checkout build fix: {msg}");
        assert!(msg.contains(NO_AUTO_CUT_ENV), "must name env var: {msg}");
    }

    #[test]
    fn non_repo_refuses_cleanly_with_actionable_fixbox() {
        let tmp = tempfile::Builder::new().prefix("non-repo").tempdir().unwrap();
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x44);

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: None,
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::empty();
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "outside repo must refuse cleanly",
        );

        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::Unavailable { .. }));
        let msg = format!("{err}");
        assert!(msg.contains(expected_out.id.hex().as_str()), "must name exact missing hash: {msg}");
        assert!(msg.contains("not inside a Blaze repository checkout"), "{msg}");
        assert!(msg.contains("blaze build -p blaze-cli"), "must include checkout build command: {msg}");
    }

    #[test]
    fn existing_shelf_makes_zero_cutter_calls() {
        let tmp = tempfile::Builder::new().prefix("already-present").tempdir().unwrap();
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x55);
        must_ok(std::fs::create_dir_all(&shelf), "mkdir shelf");
        for (digest, bytes) in &expected_out.packs {
            let name = blaze_toolchain::Hex::of(digest);
            must_ok(std::fs::write(shelf.join(name.as_str()), bytes), "write pack");
        }
        must_ok(std::fs::write(shelf.join(expected_out.id.hex().as_str()), &expected_out.manifest), "write manifest");

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: None,
            no_auto_cut: true,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::empty();
        let mut statuses = Vec::new();
        let outcome = must_ok(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |line| statuses.push(line.to_owned()),
                Caps::LINES,
                erased.handle(),
            ),
            "existing shelf must succeed even offline with no_auto_cut",
        );

        assert_eq!(cutter.cut_calls, 0, "existing shelf must make zero cutter calls");
        assert!(statuses.is_empty());
        assert!(matches!(outcome, EnsureOutcome::AlreadyPresent { .. }));
    }

    #[test]
    fn workspace_pin_mismatch_refuses_and_does_not_cut() {
        let tmp = tempfile::Builder::new().prefix("ws-pin-mismatch").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x7a);
        let other_out = make_verified_shelf_output(0x7b);
        assert_ne!(expected_out.id, other_out.id);
        write_workspace_stub(&ws, other_out.id);

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(other_out.clone());
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "mismatched workspace PINNED must refuse without cutting",
        );

        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::Unavailable { .. }));
        let msg = format!("{err}");
        assert!(msg.contains(expected_out.id.hex().as_str()), "{msg}");
        assert!(msg.contains(other_out.id.hex().as_str()), "{msg}");
        assert!(msg.contains("blaze build -p blaze-cli"), "{msg}");
    }

    #[test]
    fn unreadable_workspace_pin_refuses_without_cutting() {
        let tmp = tempfile::Builder::new().prefix("invalid-pin").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x7c);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::write(ws.join("crates/blaze-toolchain/PINNED"), "invalid"), "overwrite PINNED");

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::empty();
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "invalid checkout PINNED must refuse without cutting",
        );
        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::Unavailable { .. }));
        assert!(format!("{err}").contains("PINNED is not 64 lower-case hex digits"));
    }

    #[test]
    fn corrupt_existing_manifest_is_refused_never_overwritten() {
        let tmp = tempfile::Builder::new().prefix("corrupt-manifest").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0x88);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::create_dir_all(&shelf), "mkdir shelf");
        must_ok(std::fs::write(shelf.join(expected_out.id.hex().as_str()), b"corrupt-bytes"), "write corrupt manifest");

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(expected_out);
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "corrupt existing manifest must fail loudly",
        );

        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::CorruptExisting { .. }));
    }

    #[test]
    fn find_blaze_repo_root_walks_up_from_nested_crate_dir() {
        let tmp = tempfile::Builder::new().prefix("find-root").tempdir().unwrap();
        let ws = tmp.path().join("blaze");
        let nested = ws.join("crates/blaze-cli/src");
        let expected_out = make_verified_shelf_output(0x99);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::create_dir_all(&nested), "mkdir nested");

        assert!(find_blaze_repo_root(&nested).as_deref() == Some(ws.as_path()));
        assert!(find_blaze_repo_root(tmp.path()).is_none());
    }

    #[test]
    fn workspace_root_falls_back_to_dev_executable_directory() {
        let tmp = tempfile::Builder::new().prefix("exe-root").tempdir().unwrap();
        let ws = tmp.path().join("blaze");
        let exe_dir = ws.join("target/debug");
        let project_dir = tmp.path().join("other-project");
        let expected_out = make_verified_shelf_output(0x9a);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::create_dir_all(&exe_dir), "mkdir executable directory");
        must_ok(std::fs::create_dir_all(&project_dir), "mkdir project");

        assert!(find_workspace_root(Some(&project_dir), || Some(&exe_dir)).as_deref() == Some(ws.as_path()));
    }

    #[test]
    fn concurrent_lock_holder_installs_shelf_so_waiter_skips_recut() {
        let tmp = tempfile::Builder::new().prefix("concurrent-lock").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0xaa);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::create_dir_all(&shelf), "mkdir shelf");

        // Hold the exact per-hash lockfile before starting the ensured call, then install the
        // shelf while holding the lock and release it so the waiter observes AlreadyPresent.
        let lock_path = shelf.join(format!(".{}.lock", expected_out.id.hex()));
        let lock_file = must_ok(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path),
            "open lock",
        );
        must_ok(lock_file.try_lock(), "acquire initial lock");

        let shelf_bg = shelf.clone();
        let out_bg = expected_out.clone();
        let handle = std::thread::spawn(move || {
            let _held = lock_file;
            let mono = Monotonic::new();
            let until = Deadline::after(mono.now(), Duration::from_millis(80));
            if sleep_until("test.hold_lock", until, &mono).is_err() {}
            for (digest, bytes) in &out_bg.packs {
                let name = blaze_toolchain::Hex::of(digest);
                must_ok(std::fs::write(shelf_bg.join(name.as_str()), bytes), "write bg pack");
            }
            must_ok(std::fs::write(shelf_bg.join(out_bg.id.hex().as_str()), &out_bg.manifest), "write bg manifest");
        });

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = TestShelfClock::new();
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(5),
        };
        let mut cutter = FakeCutter::returning(expected_out);
        let outcome = must_ok(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "waiter should observe installed shelf after lock release",
        );
        must_ok(handle.join(), "bg thread join");

        assert_eq!(cutter.cut_calls, 0, "post-lock double-check must prevent duplicate cut");
        assert!(matches!(outcome, EnsureOutcome::AlreadyPresent { .. }));
    }

    #[test]
    fn lock_wait_interrupted_aborts_immediately_without_spinning() {
        struct CancelledClock {
            sleep_calls: AtomicU64,
        }

        impl ShelfClock for CancelledClock {
            fn now(&self) -> Duration {
                Duration::ZERO
            }

            fn wall_ns(&self) -> u64 {
                1
            }

            fn sleep(&self, _step: Duration) -> Result<(), SleepError> {
                self.sleep_calls.fetch_add(1, Ordering::Relaxed);
                Err(SleepError::new(String::from("cancelled by cx")))
            }
        }

        let tmp = tempfile::Builder::new().prefix("lock-cancelled").tempdir().unwrap();
        let ws = tmp.path().join("repo");
        let shelf = tmp.path().join("home/.blaze/toolchain");
        let expected_out = make_verified_shelf_output(0xab);
        write_workspace_stub(&ws, expected_out.id);
        must_ok(std::fs::create_dir_all(&shelf), "mkdir shelf");

        let lock_path = shelf.join(format!(".{}.lock", expected_out.id.hex()));
        let _held = must_ok(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&lock_path),
            "open lock",
        );
        must_ok(_held.try_lock(), "hold lock");

        let frame = must_ok(blaze_mem::Frame::with_reserve(4 << 20, blaze_mem::Tag::Other), "frame");
        let erased = Erased::new(&frame);
        let clock = CancelledClock { sleep_calls: AtomicU64::new(0) };
        let cfg = EnsureConfig {
            shelf_dir: &shelf,
            shelf_label: "~/.blaze/toolchain",
            expected_id: expected_out.id,
            workspace_root: Some(&ws),
            no_auto_cut: false,
            lock_wait_deadline: Duration::from_secs(120),
        };
        let mut cutter = FakeCutter::returning(expected_out);
        let err = must_err(
            ensure_local_toolchain_shelf_with(
                &cfg,
                &mut cutter,
                &clock,
                &mut |_| {},
                Caps::LINES,
                erased.handle(),
            ),
            "cancelled wait must abort immediately",
        );

        assert_eq!(clock.sleep_calls.load(Ordering::Relaxed), 1, "must abort on first interrupted sleep without spinning");
        assert_eq!(cutter.cut_calls, 0);
        assert!(matches!(err, EnsureError::Interrupted { .. }));
    }
}
