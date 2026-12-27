//! Compiler probe answerer + content-addressed probe cache (`c-probe/<64-hex>`), implementing
//! [`blaze_build_script::c_tasks_probe::ProbeAnswerer`] (rule 78, D174/D177).
//!
//! - On Linux hosts with a pinned `clang-23` shelf (`pins/clang.json`), [`open_command_c_probes`]
//!   opens [`HermeticClangProbe`]: every probe miss executes the kernel-sealed `MFD_EXEC`
//!   `clang-23` snapshot (`F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE`) from
//!   `/proc/self/fd/<fd>` using an explicit-environment subprocess with
//!   `-fintegrated-cc1 --no-default-config`, live pre/post-exec ELF
//!   runtime closure validation, and only the probe's own `OUT_DIR` inputs staged in a fresh
//!   task folder.
//! - On non-Linux hosts (e.g. macOS, where XNU lacks descriptor-bound `execveat` / sealed `memfd`),
//!   `spawn_route::ScriptSandbox::spawn_probe` preserves the existing `pins/answers/clang.json`
//!   pinned-table route untouched, and [`open_command_c_probes`] returns
//!   [`CProbeSetting::Unavailable`].
//! - If a Linux host has no clang pin in `pins/clang.json`, [`open_command_c_probes`] returns a
//!   named refusal retained as [`CProbeSetting::Unavailable`] so unrelated build scripts still
//!   run, while any script issuing a C compiler probe fails explicitly naming what is missing.
//! - Every resolved probe's canonical answer is cached in [`CProbeStore`] (`DirStore` under
//!   `c-probe/<64-hex>` or [`MemCProbeStore`] in tests), and [`c_probe_reply_now`] revalidates
//!   `cc-probe\n<answerer>\n<clang>\n<sdk>\n<key>` against BOTH the active `(answerer_id,
//!   clang_sha256, sdk_digest)` and the cached canonical answer without hashing any table into
//!   every script's base key.

// #![blaze::host_glue]

use blaze_own::cap::SharedSliceIn;
use blaze_own::cap::SharedStrIn;
use blaze_own::cap::VecCompat;
use core::fmt;
#[cfg(any(target_os = "linux", test))]
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(target_os = "linux", test))]
use core::time::Duration;
#[cfg(any(target_os = "linux", test))]
use std::process;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

use crate::hook::AtomicList;
#[cfg(any(target_os = "linux", test))]
use crate::guarded::{Scratch, format_scratch};

use blaze_build_script::c_tasks_probe::{
    self, ProbeAnswerer, ProbeKey, canonical_reply_digest, decode_answer,
};
#[cfg(target_os = "linux")]
use blaze_build_script::c_tasks_probe::{CanonicalProbe, ProbeAnswer, Segment};
#[cfg(any(target_os = "linux", test))]
use blaze_build_script::c_tasks_probe::{OUT_DIR, SDKROOT};
use blaze_build_script::facts;
use blaze_build_script::guarded::{GuardedString, GuardedVec};
#[cfg(any(target_os = "linux", test))]
use blaze_build_script::shelf_pins;
use blaze_build_script::toolchain;
use blaze_ids::ContentId;
use blaze_own::Alloc;
use std::sync::Arc as OwnArc;
use blaze_own::SharedAlloc;
#[cfg(any(target_os = "linux", test))]
use blaze_own::cap::{String, Vec};
#[cfg(target_os = "linux")]
use blaze_own::Share as _;
use blaze_own::String as OwnString;
use blaze_pins::CLANG_JSON;
#[cfg(any(target_os = "linux", test))]
use blaze_roots::{Digest, Mount, Root, RootId, RootKind, Roots};
#[cfg(target_os = "linux")]
use blaze_core::linked::Exit;

use crate::record::{DirStore, FilesError as StoreFilesError};

#[cfg(target_os = "linux")]
type SharedStr = OwnString<SharedAlloc<'static>>;

#[cfg(target_os = "linux")]
fn feed_runtime_closure(path: &Path, feed: &mut impl FnMut(&[u8])) -> Result<(), String> {
    use std::io::Read as _;
    let mut executable = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut header = [0u8; 64];
    executable.read_exact(&mut header).map_err(|e| format!("ELF header: {e}"))?;
    if &header[..5] != b"\x7fELF\x02" || header[5] != 1 {
        return Err("clang is not a little-endian ELF64 executable".into());
    }
    let number = u16::from_le_bytes([header[56], header[57]]) as usize;
    let size = u16::from_le_bytes([header[54], header[55]]) as usize;
    let offset = u64::from_le_bytes(header[32..40].try_into().map_err(|_| "invalid ELF header")?);
    if number > 128 || size < 56 || size > 256 {
        return Err("invalid ELF program header table".into());
    }
    use std::io::{Seek as _, SeekFrom};
    let mut loader = None;
    for n in 0..number {
        let at = offset.checked_add((n * size) as u64).ok_or("ELF program header overflow")?;
        executable.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
        let mut segment = [0u8; 56];
        executable.read_exact(&mut segment).map_err(|e| e.to_string())?;
        if u32::from_le_bytes(segment[0..4].try_into().map_err(|_| "invalid ELF segment")?) == 3 {
            let at = u64::from_le_bytes(segment[8..16].try_into().map_err(|_| "invalid PT_INTERP")?);
            let len = u64::from_le_bytes(segment[32..40].try_into().map_err(|_| "invalid PT_INTERP")?);
            if !(2..=4096).contains(&len) { return Err("invalid PT_INTERP length".into()); }
            let mut bytes = vec![0u8; len as usize];
            executable.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
            executable.read_exact(&mut bytes).map_err(|e| e.to_string())?;
            if bytes.pop() != Some(0) { return Err("unterminated PT_INTERP".into()); }
            let spelling = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
            if !Path::new(spelling).is_absolute() { return Err("relative PT_INTERP".into()); }
            loader = Some(PathBuf::from(spelling));
        }
    }
    let loader = loader.ok_or("clang has no PT_INTERP")?;
    let real_loader = std::fs::canonicalize(&loader).map_err(|e| e.to_string())?;
    if !["/lib", "/lib64", "/usr/lib", "/nix/store"].iter().any(|root| real_loader.starts_with(root)) {
        return Err(format!("ELF interpreter is outside trusted system roots: {}", real_loader.display()));
    }
    let mut paths = std::collections::BTreeSet::new();
    paths.insert(path.to_path_buf());
    paths.insert(loader.clone());
    if Path::new("/etc/ld.so.cache").exists() {
        paths.insert(PathBuf::from("/etc/ld.so.cache"));
    }
    let mut command = std::process::Command::new(&loader);
    command.arg("--list").arg(path).env_clear();
    let executable = loader.to_str().ok_or("non-UTF-8 ELF interpreter")?;
    let source = path.to_str().ok_or("non-UTF-8 executable")?;
    let mut roots = vec![source];
    roots.extend(["/lib", "/lib64", "/usr/lib", "/nix/store"].into_iter().filter(|root| Path::new(root).exists()));
    let policy = crate::confinement::Policy {
        reads: &roots, list_roots: &[], writes: &[], executable, sealed: false,
        helpers: &[], helper_folders: &[], channels: &[],
        memory: 1 << 30, cpu: Duration::from_secs(10),
    };
    let listed = crate::native_script::run_confined(&mut command, Duration::from_secs(10), 1 << 20, 1 << 20, &policy)
        .map_err(|e| format!("resolve ELF runtime closure: {e}"))?;
    if listed.exit != blaze_core::linked::Exit::Exited(0) {
        return Err(format!("dynamic loader could not resolve clang dependencies: {}", String::from_utf8_lossy(&listed.stderr)));
    }
    let listing = std::str::from_utf8(&listed.stdout).map_err(|e| e.to_string())?;
    for line in listing.lines().map(str::trim) {
        if line.is_empty() || line.starts_with("linux-vdso") { continue; }
        if line.contains("not found") { return Err(format!("unresolved ELF dependency: {line}")); }
        let candidate = line.split_once("=>").map_or(line, |(_, after)| after).trim().split_whitespace().next().unwrap_or("");
        let library = Path::new(candidate);
        if !library.is_absolute() { return Err(format!("unrecognized ELF dependency: {line}")); }
        paths.insert(library.to_path_buf());
    }
    for file in paths {
        let real = std::fs::canonicalize(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut opened = std::fs::File::open(&real).map_err(|e| format!("{}: {e}", real.display()))?;
        let before = opened.metadata().map_err(|e| e.to_string())?;
        if !before.is_file() || before.len() > 1 << 30 { return Err(format!("invalid runtime file: {}", real.display())); }
        feed(&(real.as_os_str().len() as u64).to_le_bytes());
        feed(real.as_os_str().as_encoded_bytes());
        feed(&before.len().to_le_bytes());
        let mut buffer = [0u8; 64 << 10];
        let mut remaining = before.len();
        while remaining > 0 {
            let take = buffer.len().min(remaining as usize);
            let n = opened.read(&mut buffer[..take])
                .map_err(|e| format!("{}: {e}", real.display()))?;
            if n == 0 { return Err(format!("runtime file shortened: {}", real.display())); }
            feed(&buffer[..n]);
            remaining -= n as u64;
        }
        if opened.read(&mut [0u8; 1]).map_err(|e| e.to_string())? != 0
            || opened.metadata().map_err(|e| e.to_string())?.modified().map_err(|e| e.to_string())?
                != before.modified().map_err(|e| e.to_string())? {
            return Err(format!("runtime file changed: {}", real.display()));
        }
    }
    Ok(())
}

/// Strategy id for [`HermeticClangProbe`] (hashed into [`ProbeKey`] and `cc-probe` read subjects).
#[cfg(target_os = "linux")]
const HERMETIC_STRATEGY_DOMAIN: &str = "blaze-build-script c-probe shelf clang 1";

/// Domain for hashing an SDK root id into [`HermeticClangProbe::sdk_digest`].
#[cfg(target_os = "linux")]
const SDK_ROOT_DOMAIN: &str = "blaze c-probe sdk root 1";

/// Maximum captured stdout or stderr bytes for one compiler probe.
const PROBE_STREAM_SHIFT: u32 = 20;
#[cfg(target_os = "linux")]
const PROBE_MOST_STREAM: u32 = 1 << PROBE_STREAM_SHIFT;

/// Maximum `OUT_DIR` input file size classified for hermetic probe execution; larger generated
/// sources stay on the ordinary compiler route so they never trip `PROBE_MOST_STREAM`.
#[cfg(any(target_os = "linux", test))]
pub(crate) const MAX_PROBE_INPUT_BYTES: usize = 64 << 10;

/// Error prefix emitted when a probe child exceeds `PROBE_MOST_STREAM` (`Stop::Stream`), signaling
/// `spawn_probe` to route the invocation to the ordinary compiler path instead of aborting.
#[cfg(any(target_os = "linux", test))]
pub(crate) const STREAM_OVERFLOW_PREFIX: &str = "c-probe stream limit exceeded:";

/// Returns whether any `OUT_DIR` input file referenced by `args` (excluding `-o` / `--output`
/// destination paths, and normalized via `normalize_under_out_dir` so spellings like
/// `/out/./flag_check.c` match the `OUT_DIR` map key) exceeds `MAX_PROBE_INPUT_BYTES`.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn has_oversized_probe_input<'a, 'b>(
    args: &[&str],
    out_dir: &str,
    input_bytes: &mut impl FnMut(&str) -> Option<&'b [u8]>,
    alloc: Alloc<'a>,
) -> bool {
    let mut skip_output = false;
    for &arg in args {
        if skip_output {
            skip_output = false;
            continue;
        }
        if matches!(arg, "-o" | "--output") {
            skip_output = true;
            continue;
        }
        if arg.starts_with("-o") || arg.starts_with("--output=") {
            continue;
        }
        let Some(rel) = c_tasks_probe::normalize_under_out_dir(arg, out_dir, alloc) else {
            continue;
        };
        if input_bytes(rel.as_str()).map_or(false, |bytes| bytes.len() > MAX_PROBE_INPUT_BYTES) {
            return true;
        }
    }
    false
}

/// Returns whether a probe answerer error indicates stream-capture overflow (`Stop::Stream`).
#[cfg(test)]
pub(crate) fn is_stream_overflow_error(msg: &str) -> bool {
    msg.starts_with(STREAM_OVERFLOW_PREFIX)
}

/// Both captured streams can double when escaping literal dollars. Reserve the
/// binary header and seal as well, so even those answers are readable on replay.
pub const MAX_RECORD_BYTES: u64 = 4 * (1 << PROBE_STREAM_SHIFT) + 4096;

/// Per-probe wall and CPU deadline (rule 18).
#[cfg(target_os = "linux")]
const PROBE_DEADLINE: Duration = Duration::from_secs(30);

/// Virtual address-space cap for `clang-23` under `RLIMIT_AS` (342 MB binary + shared libs + LLVM).
#[cfg(target_os = "linux")]
const PROBE_MEMORY_BYTES: u64 = 8 << 30;

/// Monotonic sequence counter for per-probe isolated task folders.
#[cfg(any(target_os = "linux", test))]
static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistent content-addressed store of encoded `c_tasks_probe` records (`bzcp` v1).
pub trait CProbeStore: Send + Sync {
    fn get<'a>(&self, key: &ProbeKey, alloc: Alloc<'a>) -> Result<Option<GuardedVec<'a, u8>>, CProbeStoreError>;
    fn put(&self, key: &ProbeKey, bytes: &[u8]) -> Result<(), CProbeStoreError>;
}

/// Why a [`CProbeStore`] operation failed.
#[derive(Debug)]
pub enum CProbeStoreError {
    Files(StoreFilesError),
    Twice(ProbeKey),
}

impl fmt::Display for CProbeStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CProbeStoreError::Files(error) => write!(f, "the c-probe records: {error}"),
            CProbeStoreError::Twice(key) => {
                let prefix = key.0.0.get(..8).unwrap_or(&[]);
                write!(f, "another answer is already held under c-probe {prefix:02x?} (rule 21)")
            }
        }
    }
}

impl CProbeStore for DirStore {
    fn get<'a>(&self, key: &ProbeKey, alloc: Alloc<'a>) -> Result<Option<GuardedVec<'a, u8>>, CProbeStoreError> {
        self.get_c_probe(&key.0, alloc).map_err(CProbeStoreError::Files)
    }

    fn put(&self, key: &ProbeKey, bytes: &[u8]) -> Result<(), CProbeStoreError> {
        self.put_c_probe(&key.0, bytes).map_err(CProbeStoreError::Files)
    }
}

/// In-memory [`CProbeStore`] for tests and isolated runs.
pub struct MemCProbeStore {
    rows: AtomicList<(ProbeKey, OwnArc<[u8], SharedAlloc<'static>>)>,
    /// Where each stored answer's bytes are copied: the caller's (a test's root).
    alloc: SharedAlloc<'static>,
}

impl MemCProbeStore {
    /// An empty store whose rows and answers live in `alloc`.
    pub fn new_in(alloc: SharedAlloc<'static>) -> Self {
        Self { rows: AtomicList::new(alloc), alloc }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Replaces the stored answer for `key` (test helper for rule 23 selective-invalidation proofs).
    #[cfg(test)]
    pub fn overwrite(&self, key: ProbeKey, bytes: &[u8]) {
        let owned = OwnArc::from_slice_in(bytes, self.alloc);
        let is_new = self.rows.find(|(have, _)| *have == key).is_none();
        self.rows.prepend((key, owned), is_new);
    }
}

impl CProbeStore for MemCProbeStore {
    fn get<'a>(&self, key: &ProbeKey, alloc: Alloc<'a>) -> Result<Option<GuardedVec<'a, u8>>, CProbeStoreError> {
        Ok(self.rows.find(|(have, _)| have == key).map(|(_, bytes)| GuardedVec::from_slice_in(bytes, alloc)))
    }

    fn put(&self, key: &ProbeKey, bytes: &[u8]) -> Result<(), CProbeStoreError> {
        let owned = OwnArc::from_slice_in(bytes, self.alloc);
        self.rows.try_insert_with((*key, owned), |(have, held), (_, candidate)| {
            if have == key {
                Some(if held.as_ref() == candidate.as_ref() {
                    Ok(())
                } else {
                    Err(CProbeStoreError::Twice(*key))
                })
            } else {
                None
            }
        })
    }
}

/// Adapter bridging [`CProbeStore`] to [`c_tasks_probe::ProbeCache`].
#[cfg(any(target_os = "linux", test))]
pub(crate) struct CacheAdapter<'s>(pub(crate) &'s dyn CProbeStore);

#[cfg(any(target_os = "linux", test))]
impl<'a> c_tasks_probe::ProbeCache<'a> for CacheAdapter<'_> {
    type Bytes = GuardedVec<'a, u8>;

    fn get(&self, key: &ProbeKey, alloc: Alloc<'a>) -> Result<Option<Self::Bytes>, GuardedString<'a>> {
        self.0.get(key, alloc).map_err(|e| own_fmt(format_args!("{e}"), alloc))
    }

    fn put(&self, key: &ProbeKey, bytes: &[u8], alloc: Alloc<'a>) -> Result<(), GuardedString<'a>> {
        if u64::try_from(bytes.len()).map_or(true, |n| n > MAX_RECORD_BYTES - 32) {
            return Err(GuardedString::from_str_in("encoded c-probe answer exceeds sealed record limit", alloc));
        }
        self.0.put(key, bytes).map_err(|e| own_fmt(format_args!("{e}"), alloc))
    }
}

/// Shared C compiler probe configuration carried on `Script` and `script_unit::Setting`.
#[derive(Clone)]
pub struct CScriptProbes {
    pub answerer: OwnArc<dyn ProbeAnswerer + Send + Sync, SharedAlloc<'static>>,
    /// Optional cancellation-aware Linux hermetic probe handle backing [`Self::answerer_id_in_cx`]
    /// so live runtime-closure scans respect caller cancellation and deadlines.
    #[cfg(target_os = "linux")]
    pub hermetic: Option<OwnArc<HermeticClangProbe, SharedAlloc<'static>>>,
    pub records: OwnArc<dyn CProbeStore, SharedAlloc<'static>>,
    /// Configured host SDK directory (`""` when no SDK is active), verified against child
    /// `SDKROOT` overrides before canonicalizing a probe (rule 21).
    pub sdk_dir: OwnArc<str, SharedAlloc<'static>>,
    /// SDK / sysroot identity hashed into every [`ProbeKey`] (`""` on Linux with no sysroot).
    pub sdk_id: OwnArc<str, SharedAlloc<'static>>,
    /// Digest of `sdk_id` (`facts::sdk_id_digest`) verified in `cc-probe` read revalidation.
    pub sdk_digest: [u8; 32],
    /// Host pinned clang archive SHA-256 (verified in `cc-probe` read revalidation).
    pub clang_sha256: [u8; 32],
}

impl CScriptProbes {
    pub fn answerer_id<'a>(&self, alloc: Alloc<'a>) -> Result<ContentId, GuardedString<'a>> {
        #[cfg(target_os = "linux")]
        if let Some(hermetic) = &self.hermetic {
            return hermetic.live_strategy_id(alloc);
        }
        self.answerer.id(alloc)
    }
}

#[cfg(target_os = "linux")]
struct SharedHermetic(OwnArc<HermeticClangProbe, SharedAlloc<'static>>);

#[cfg(target_os = "linux")]
impl ProbeAnswerer for SharedHermetic {
    fn id<'a>(&self, alloc: Alloc<'a>) -> Result<ContentId, GuardedString<'a>> {
        self.0.id(alloc)
    }

    fn answer<'a, 'b>(
        &self,
        probe: &CanonicalProbe<'_, '_>,
        input_bytes: &mut dyn FnMut(&str) -> Option<&'b [u8]>,
        alloc: Alloc<'a>,
    ) -> Result<ProbeAnswer<'a>, GuardedString<'a>> {
        self.0.answer(probe, input_bytes, alloc)
    }
}

impl blaze_own::Share for CScriptProbes {}

/// Command-level C probe state: either ready with a verified hermetic runner and CAS store, or
/// a retained refusal (`Unavailable`) that fails ONLY scripts that actually issue a C compiler
/// probe (never blocking unrelated build scripts on hosts without a clang pin or unpacked shelf).
#[derive(Clone)]
pub enum CProbeSetting {
    Ready(CScriptProbes),
    Unavailable(OwnArc<str, SharedAlloc<'static>>),
}

impl blaze_own::Share for CProbeSetting {}

impl CProbeSetting {
    pub fn ready(&self) -> Option<&CScriptProbes> {
        match self {
            CProbeSetting::Ready(probes) => Some(probes),
            CProbeSetting::Unavailable(_) => None,
        }
    }

}

/// Default strategy id for this host OS (used when no home/runtime-closure context is available
/// and by cross-platform `sweep` tests).
pub fn default_answerer_strategy_id() -> ContentId {
    #[cfg(target_os = "linux")]
    {
        HermeticClangProbe::strategy_id()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let table_id = c_tasks_probe::table_id(blaze_pins::CLANG_ANSWERS_JSON.as_bytes());
        ContentId::of("blaze-build-script c-probe non-linux table 1", &table_id.0)
    }
}

#[cfg(target_os = "linux")]
#[derive(Clone)]
struct VerifiedClang {
    exec: std::sync::Arc<std::fs::File>,
}

/// OS-confined pinned `clang-23` compiler probe runner on Linux.
#[cfg(target_os = "linux")]
pub struct HermeticClangProbe {
    host: SharedStr,
    clang_path: SharedStr,
    shelf_dir: SharedStr,
    shelf_digest: [u8; 32],
    shelf_mode: crate::clang_shelf::ShelfMode,
    heap: &'static blaze_own::Heap,
    sdk_dir: Option<SharedStr>,
    sdk_digest: Option<[u8; 32]>,
    work_root: SharedStr,
    deadline: Duration,
    verify_flight: std::sync::OnceLock<Result<VerifiedClang, String>>,
}

#[cfg(target_os = "linux")]
impl HermeticClangProbe {
    /// Base strategy id of this answerer, derived directly from the complete transitive
    /// implementation source bytes of `probe_clang.rs`, `spawn_route.rs`, `record.rs`,
    /// `c_tasks_probe.rs`, and the native runner and confinement source.
    pub fn strategy_id() -> ContentId {
        let mut h = blaze_ids::Hasher::new(HERMETIC_STRATEGY_DOMAIN);
        h.part(include_bytes!("probe_clang.rs"))
            .part(include_bytes!("spawn_route.rs"))
            .part(include_bytes!("record.rs"))
            .id(&c_tasks_probe::implementation_id());
        h.part(include_bytes!("native_script.rs"))
            .part(include_bytes!("confinement.rs"))
            .part(include_bytes!("include_reads.rs"));
        h.finish()
    }

    pub fn strategy_id_for_clang<'a>(
        host: &str,
        clang_path: &str,
        alloc: Alloc<'a>,
    ) -> Result<ContentId, GuardedString<'a>> {
        let base = Self::strategy_id();
        let prog = shelf_pins::shelf_program(CLANG_JSON, host, "clang-23")
            .map_err(|e| own_fmt(format_args!("{e}"), alloc))?;
        let mut h = blaze_ids::Hasher::new("blaze-build-script c-probe runtime closure 3");
        h.id(&base)
            .part(host.as_bytes())
            .part(prog.shelf_path.as_bytes())
            .part(&prog.sha256);
        feed_runtime_closure(Path::new(clang_path), &mut |chunk| { h.update(chunk); })
            .map_err(|fault| own_fmt(format_args!("c-probe runtime closure for `{clang_path}`: {fault}"), alloc))?;
        h.part(b"linux-elf-closure-ok");
        Ok(h.finish())
    }

    pub fn strategy_id_for_home<'a>(
        home: &str,
        host: &str,
        alloc: Alloc<'a>,
    ) -> Result<Option<ContentId>, GuardedString<'a>> {
        let Ok(pin) = toolchain::clang_pin(CLANG_JSON, host) else {
            return Ok(None);
        };
        let Ok(prog) = shelf_pins::shelf_program(CLANG_JSON, host, "clang-23") else {
            return Ok(None);
        };
        let mut shelf_hex = [0; 64];
        let shelf_hex = const_hex::encode_to_str(&pin.sha256, &mut shelf_hex).expect("exact hex output buffer");
        let clang_path = Path::new(home)
            .join(crate::native_setting::SHELF_DIR)
            .join(shelf_hex)
            .join(prog.shelf_path);
        let Some(path_str) = clang_path.to_str() else {
            return Err(GuardedString::from_str_in("c-probe clang shelf path is not UTF-8", alloc));
        };
        Self::strategy_id_for_clang(host, path_str, alloc).map(Some)
    }

    /// Opens [`HermeticClangProbe`] for `host` using already-open deadline-aware directory
    /// capabilities (`io`, `shelf_dir_cap`, `work_base_dir`) derived from the command's `bstd::fs::Fs`.
    /// Performs zero synchronous `std::fs` calls and never opens a `NativeWorld` outside a context:
    /// both work-directory creation and `clang-23` inode verification run lazily under the probe
    /// deadline on the first cache miss.
    #[expect(clippy::too_many_arguments, reason = "command-edge capability bundle passed explicitly without ambient globals")]
    pub fn open_from_shelf<'a>(
        home: &str,
        host: &str,
        sdk: Option<(&str, &str)>,
        shelf_mode: crate::clang_shelf::ShelfMode,
        heap: &'static blaze_own::Heap,
        work_root: PathBuf,
        shared: SharedAlloc<'static>,
        alloc: Alloc<'a>,
    ) -> Result<(HermeticClangProbe, [u8; 32]), GuardedString<'a>> {
        let shelf_root = Path::new(home).join(crate::native_setting::SHELF_DIR);
        Self::open_from_shelf_at_root(
            &shelf_root,
            host,
            sdk,
            shelf_mode,
            heap,
            work_root,
            shared,
            alloc,
        )
    }

    /// [`Self::open_from_shelf`] rooted directly at `shelf_root` (`<blaze_root>/toolchain/clang`),
    /// honoring `$BLAZE_HOME` without assuming `<home>/.blaze`.
    #[expect(clippy::too_many_arguments, reason = "command-edge capability bundle passed explicitly without ambient globals")]
    pub fn open_from_shelf_at_root<'a>(
        shelf_root: &Path,
        host: &str,
        sdk: Option<(&str, &str)>,
        shelf_mode: crate::clang_shelf::ShelfMode,
        heap: &'static blaze_own::Heap,
        work_root: PathBuf,
        shared: SharedAlloc<'static>,
        alloc: Alloc<'a>,
    ) -> Result<(HermeticClangProbe, [u8; 32]), GuardedString<'a>> {
        let pin = toolchain::clang_pin(CLANG_JSON, host).map_err(|e| own_fmt(format_args!("{e}"), alloc))?;
        let mut shelf_hex = [0; 64];
        let shelf_hex = const_hex::encode_to_str(&pin.sha256, &mut shelf_hex).expect("exact hex output buffer");
        let shelf_path = shelf_root.join(shelf_hex);
        let prog = shelf_pins::shelf_program(CLANG_JSON, host, "clang-23").map_err(|e| own_fmt(format_args!("{e}"), alloc))?;
        let clang_candidate = shelf_path.join(prog.shelf_path);
        let shelf_str = path_utf8(&shelf_path, shared, alloc)?;
        let clang_str = path_utf8(&clang_candidate, shared, alloc)?;
        let work_str = path_utf8(&work_root, shared, alloc)?;
        let (sdk_dir, sdk_digest) = match sdk {
            Some(("", "")) | None => (None, None),
            Some((dir, id)) => {
                if dir.is_empty() || id.is_empty() {
                    return Err(GuardedString::from_str_in("c-probe requires both SDK directory and identity", alloc));
                }
                let dig = ContentId::of(SDK_ROOT_DOMAIN, id.as_bytes()).0;
                (Some(OwnString::from_str_in(dir, shared)), Some(dig))
            }
        };
        let probe = HermeticClangProbe {
            host: OwnString::from_str_in(host, shared),
            clang_path: clang_str,
            shelf_dir: shelf_str,
            shelf_digest: pin.sha256,
            shelf_mode,
            heap,
            sdk_dir,
            sdk_digest,
            work_root: work_str,
            deadline: PROBE_DEADLINE,
            verify_flight: std::sync::OnceLock::new(),
        };
        Ok((probe, pin.sha256))
    }

    fn ensure_work_dir<'a>(&self, alloc: Alloc<'a>) -> Result<&Path, GuardedString<'a>> {
        let root = Path::new(self.work_root.as_str());
        std::fs::create_dir_all(root).map_err(|e| own_fmt(format_args!("create c-probe work dir: {e}"), alloc))?;
        crate::include_reads::open_root(root).map_err(|e| own_fmt(format_args!("pin c-probe work dir: {e}"), alloc))?;
        Ok(root)
    }

    fn ensure_verified<'a>(&self, started: std::time::Instant, alloc: Alloc<'a>) -> Result<VerifiedClang, GuardedString<'a>> {
        let result = self.verify_flight.get_or_init(|| {
            use std::io::{Read as _, Write as _};
            let failed = |e: &dyn std::fmt::Display| e.to_string();
            let prog = shelf_pins::shelf_program(CLANG_JSON, self.host.as_str(), "clang-23").map_err(|e| failed(&e))?;
            if !Path::new(self.shelf_dir.as_str()).exists() {
                let root = Path::new(self.shelf_dir.as_str()).parent().and_then(Path::to_str)
                    .ok_or_else(|| "invalid clang shelf parent".to_owned())?;
                crate::clang_shelf::ensure_clang_shelf_at_root(root, self.host.as_str(), self.shelf_mode, self.heap, None)
                    .map_err(|e| failed(&e))?;
            }
            let root = crate::include_reads::open_root(Path::new(self.shelf_dir.as_str())).map_err(|e| failed(&e))?;
            let mut input = crate::include_reads::open_native(&root, Path::new(prog.shelf_path))
                .map_err(|e| failed(&e))?.ok_or_else(|| format!("missing pinned clang-23 at {}", self.clang_path.as_str()))?;
            let before = input.metadata().map_err(|e| failed(&e))?;
            let flags = match rustix::fs::memfd_create(c"blaze-memfd-exec-probe", rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::EXEC) {
                Ok(_) => rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING | rustix::fs::MemfdFlags::EXEC,
                Err(rustix::io::Errno::INVAL) => rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
                Err(e) => return Err(format!("MFD_EXEC unavailable: {e}")),
            };
            let mut exec = std::fs::File::from(rustix::fs::memfd_create(c"blaze-verified-exec", flags).map_err(|e| failed(&e))?);
            let mut hasher = crate::Sha256::new();
            let mut buffer = [0u8; 64 << 10];
            let mut length = 0u64;
            loop {
                if started.elapsed() >= self.deadline {
                    return Err("c-probe deadline exhausted before clang verification".to_owned());
                }
                let n = input.read(&mut buffer).map_err(|e| failed(&e))?;
                if n == 0 { break; }
                let chunk = &buffer[..n];
                hasher.update(chunk);
                exec.write_all(chunk).map_err(|e| failed(&e))?;
                length = length.checked_add(n as u64).ok_or_else(|| "clang length overflow".to_owned())?;
            }
            if length != before.len() || input.metadata().map_err(|e| failed(&e))?.modified().map_err(|e| failed(&e))?
                != before.modified().map_err(|e| failed(&e))? {
                return Err("pinned clang changed during verification".to_owned());
            }
            rustix::fs::fcntl_add_seals(&exec,
                rustix::fs::SealFlags::WRITE | rustix::fs::SealFlags::SHRINK | rustix::fs::SealFlags::GROW | rustix::fs::SealFlags::SEAL)
                .map_err(|e| failed(&e))?;
            shelf_pins::check_member(self.host.as_str(), prog, hasher.finish()).map_err(|e| failed(&e))?;
            Ok(VerifiedClang { exec: std::sync::Arc::new(exec) })
        });
        result.as_ref().cloned().map_err(|e| GuardedString::from_str_in(e, alloc))
    }
}

/// Opens the command's [`CProbeSetting`] once at the command's edge (rule 75) through the
/// command's existing deadline-aware [`bstd::fs::Fs`] capability (never opening a separate
/// `NativeWorld` outside a context):
/// - On Linux, uses `DirStore::build_scripts` for `c-probe/<64-hex>` records and
///   [`HermeticClangProbe`] (kernel-sealed `MFD_EXEC` + `execveat`).
/// - On non-Linux hosts, returns [`CProbeSetting::Unavailable`] (non-Linux hosts continue using
///   `pins/answers/clang.json` directly in `spawn_route::ScriptSandbox::spawn_probe`).
/// - On hosts without a clang pin, returns [`CProbeSetting::Unavailable`] immediately with zero
///   filesystem I/O.
pub fn open_command_c_probes<'a>(
    home: &str,
    host: &str,
    sdk: Option<(&str, &str)>,
    alloc: Alloc<'a>,
) -> CProbeSetting {
    open_command_c_probes_in(home, host, sdk, SharedAlloc::global(), alloc)
}

/// [`open_command_c_probes`] with the command's shared allocator `shared` named: the setting,
/// its records' handle, the answerer and every text it keeps live in it; `alloc` holds only
/// the call's scratch.
pub fn open_command_c_probes_in<'a>(
    home: &str,
    host: &str,
    sdk: Option<(&str, &str)>,
    shared: SharedAlloc<'static>,
    alloc: Alloc<'a>,
) -> CProbeSetting {
    open_command_c_probes_with_shelf(
        home,
        host,
        sdk,
        crate::clang_shelf::ShelfMode::Offline,
        blaze_own::Heap::process(),
        shared,
        alloc,
    )
}

/// [`open_command_c_probes_in`] with explicit [`crate::clang_shelf::ShelfMode`] and
/// heap handle for on-demand SHA-256-verified clang shelf population on cache miss.
#[expect(clippy::too_many_arguments, reason = "command-edge capability bundle passed explicitly without ambient globals")]
pub fn open_command_c_probes_with_shelf<'a>(
    home: &str,
    host: &str,
    sdk: Option<(&str, &str)>,
    shelf_mode: crate::clang_shelf::ShelfMode,
    heap: &'static blaze_own::Heap,
    shared: SharedAlloc<'static>,
    alloc: Alloc<'a>,
) -> CProbeSetting {
    let store_dir = Path::new(home).join(blaze_paths::home::ROOT);
    open_command_c_probes_at_root(
        home,
        blaze_paths::home::ROOT,
        &store_dir,
        host,
        sdk,
        shelf_mode,
        heap,
        shared,
        alloc,
    )
}

/// [`open_command_c_probes_with_shelf`] rooted at an explicit `(home_parent, home_leaf, store_dir)`
/// so `$BLAZE_HOME` and `<user_home>/.blaze` share one canonical probe store, shelf, and work dir
/// (Rule 30).
#[expect(clippy::too_many_arguments, reason = "command-edge capability bundle passed explicitly without ambient globals")]
pub fn open_command_c_probes_at_root<'a>(
    home_parent: &str,
    home_leaf: &str,
    store_dir: &Path,
    host: &str,
    sdk: Option<(&str, &str)>,
    shelf_mode: crate::clang_shelf::ShelfMode,
    heap: &'static blaze_own::Heap,
    shared: SharedAlloc<'static>,
    alloc: Alloc<'a>,
) -> CProbeSetting {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (home_parent, home_leaf, store_dir, host, sdk, shelf_mode, heap, alloc);
        CProbeSetting::Unavailable(OwnArc::from_str_in(
            "hermetic live C compiler probes require Linux kernel-sealed execveat (MFD_EXEC); non-Linux hosts use pins/answers/clang.json",
            shared,
        ))
    }
    #[cfg(target_os = "linux")]
    {
        let pin = match toolchain::clang_pin(CLANG_JSON, host) {
            Ok(pin) => pin,
            Err(e) => {
                let msg = format_scratch(alloc, format_args!("{e}"));
                return CProbeSetting::Unavailable(OwnArc::from_str_in(msg.as_str(), shared));
            }
        };
        if let Err(e) = shelf_pins::shelf_program(CLANG_JSON, host, "clang-23") {
            let msg = format_scratch(alloc, format_args!("{e}"));
            return CProbeSetting::Unavailable(OwnArc::from_str_in(msg.as_str(), shared));
        }
        if crate::include_reads::validate(home_leaf).is_err() {
            return CProbeSetting::Unavailable(OwnArc::from_str_in("invalid blaze home path", shared));
        }
        // Task publication and cleanup use the capability, while the compiler
        // mounts host paths. Both must designate the same store.
        if Path::new(home_parent).join(home_leaf).as_path() != store_dir {
            return CProbeSetting::Unavailable(OwnArc::from_str_in("c-probe store path disagrees with home capability", shared));
        }
        if let Err(e) = std::fs::create_dir_all(store_dir).and_then(|()| crate::include_reads::open_root(store_dir).map(drop)) {
            let msg = format_scratch(alloc, format_args!("c-probe home directory: {e}"));
            return CProbeSetting::Unavailable(OwnArc::from_str_in(msg.as_str(), shared));
        }
        let records: OwnArc<dyn CProbeStore, SharedAlloc<'static>> =
            OwnArc::new_in(DirStore::build_scripts(store_dir), shared);
        let work_root = store_dir.join("native-work").join("c-probes");
        let shelf_root = store_dir.join("toolchain").join("clang");
        let (hermetic, clang_sha256) = match HermeticClangProbe::open_from_shelf_at_root(
            &shelf_root,
            host,
            sdk,
            shelf_mode,
            heap,
            work_root,
            shared,
            alloc,
        ) {
            Ok(pair) => pair,
            Err(why) => return CProbeSetting::Unavailable(OwnArc::from_str_in(why.as_str(), shared)),
        };
        let (sdk_dir_str, sdk_str) = sdk.map_or(("", ""), |(dir, id)| (dir, id));
        let sdk_dir: OwnArc<str, SharedAlloc<'static>> = OwnArc::from_str_in(sdk_dir_str, shared);
        let sdk_id: OwnArc<str, SharedAlloc<'static>> = OwnArc::from_str_in(sdk_str, shared);
        let sdk_digest = facts::sdk_id_digest(sdk_str);
        let hermetic_arc = OwnArc::new_in(hermetic, shared);
        let answerer: OwnArc<dyn ProbeAnswerer + Send + Sync, SharedAlloc<'static>> =
            OwnArc::new_in(SharedHermetic(blaze_own::Share::share(&hermetic_arc)), shared);
        CProbeSetting::Ready(CScriptProbes {
            answerer,
            hermetic: Some(hermetic_arc),
            records,
            sdk_dir,
            sdk_id,
            sdk_digest,
            clang_sha256,
        })
    }
}

/// Host's pinned clang archive SHA-256 from `pins/clang.json`, or `None` when `host` has no pin.
pub fn active_clang_pin(host: &str) -> Option<[u8; 32]> {
    toolchain::clang_pin(CLANG_JSON, host).ok().map(|pin| pin.sha256)
}

/// Re-checks a recorded `cc-probe\n<answerer>\n<clang>\n<sdk>\n<key>` read subject against the
/// command's active `(answerer_id, clang_sha256, sdk_digest)` and `store`:
/// - `Ok(None)`: `subject` is not a `cc-probe` subject, or no store was provided.
/// - `Ok(Some(None))`: active answerer, clang pin, or SDK changed, or the record is genuinely
///   absent/corrupt (differs from any recorded digest, so only scripts that asked this probe re-run).
/// - `Ok(Some(Some(digest)))`: active identity matches and cached canonical probe answer hashes to
///   `digest`.
/// - `Err(why)`: reading from `store` failed with a real [`CProbeStoreError`] (e.g. I/O,
///   permission, or deadline error), propagated instead of silently downgrading to a cache miss.
pub fn c_probe_reply_now<'a>(
    subject: &str,
    active_answerer: &ContentId,
    active_clang: &[u8; 32],
    active_sdk: &[u8; 32],
    store: Option<&dyn CProbeStore>,
    alloc: Alloc<'a>,
) -> Result<Option<Option<ContentId>>, GuardedString<'a>> {
    let Some(parsed) = facts::parse_cc_probe_subject(subject) else {
        return Ok(None);
    };
    if parsed.answerer != *active_answerer || parsed.clang != *active_clang || parsed.sdk != *active_sdk {
        return Ok(Some(None));
    }
    let Some(store) = store else {
        return Ok(None);
    };
    let Some(bytes) = store
        .get(&parsed.key, alloc)
        .map_err(|e| own_fmt(format_args!("{e}"), alloc))?
    else {
        return Ok(Some(None));
    };
    let Ok(ans) = decode_answer(bytes.as_slice(), alloc) else {
        return Ok(Some(None));
    };
    Ok(Some(Some(canonical_reply_digest(&ans))))
}

#[cfg(any(target_os = "linux", test))]
struct TaskDirGuard {
    path: PathBuf,
    cleaned: bool,
}

#[cfg(any(target_os = "linux", test))]
impl TaskDirGuard {
    fn cleanup<'a>(mut self, alloc: Alloc<'a>) -> Result<(), GuardedString<'a>> {
        std::fs::remove_dir_all(&self.path)
            .map_err(|e| own_fmt(format_args!("remove c-probe task dir: {e}"), alloc))?;
        self.cleaned = true;
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
impl Drop for TaskDirGuard {
    fn drop(&mut self) {
        if !self.cleaned {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn resolve_source_date_epoch(env: &mut Vec<(&str, &str)>) -> Result<(), &'static str> {
    if let Some((_, val)) = env.iter().find(|(key, _)| *key == "SOURCE_DATE_EPOCH") {
        if val.is_empty() || (val.len() > 1 && val.starts_with('0')) || val.parse::<u64>().is_err() {
            return Err("invalid SOURCE_DATE_EPOCH");
        }
    } else {
        env.push(("SOURCE_DATE_EPOCH", "0"));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
impl HermeticClangProbe {
    fn live_strategy_id<'a>(&self, alloc: Alloc<'a>) -> Result<ContentId, GuardedString<'a>> {
        Self::strategy_id_for_clang(self.host.as_str(), self.clang_path.as_str(), alloc)
    }

    fn remaining<'a>(&self, began: std::time::Instant, stage: &str, alloc: Alloc<'a>) -> Result<Duration, GuardedString<'a>> {
        let Some(probe_rem) = self.deadline.checked_sub(began.elapsed()).filter(|d| !d.is_zero()) else {
            return Err(own_fmt(format_args!("c-probe deadline exhausted {stage}"), alloc));
        };
        Ok(probe_rem)
    }

    fn answer_with_bound<'a, 'b>(
        &self,
        probe: &CanonicalProbe<'_, '_>,
        input_bytes: &mut dyn FnMut(&str) -> Option<&'b [u8]>,
        alloc: Alloc<'a>,
    ) -> Result<ProbeAnswer<'a>, GuardedString<'a>> {
        let sdk_digest = if probe.sdk_id.as_str().is_empty() {
            None
        } else {
            Some(ContentId::of(SDK_ROOT_DOMAIN, probe.sdk_id.as_str().as_bytes()).0)
        };
        if probe.clang != self.shelf_digest || sdk_digest != self.sdk_digest {
            return Err(GuardedString::from_str_in("c-probe key disagrees with configured clang or SDK identity", alloc));
        }
        let probe_began = std::time::Instant::now();
        self.remaining(probe_began, "before work dir setup", alloc)?;
        let work_root = self.ensure_work_dir(alloc)?;
        let verified = self.ensure_verified(probe_began, alloc)?;
        self.remaining(probe_began, "before staging", alloc)?;
        let (dir_name, task_dir) = make_unique_task_dir(work_root, alloc)?;
        let task_real = format_scratch(alloc, format_args!("{}/{}", self.work_root.as_str(), dir_name.as_str()));
        let guard = TaskDirGuard { path: task_dir.clone(), cleaned: false };

        let run_res = {
            self.run_in_task_dir(
                probe,
                input_bytes,
                &verified,
                probe_began,
                &task_dir,
                task_real.as_str(),
                alloc,
            )
        };
        // Cleanup runs on a short uncancelled context so already-created temporary task folders
        // are always removed even when the caller cancelled mid-probe.
        let cleanup_res = guard.cleanup(alloc);
        finish_with_cleanup(run_res, cleanup_res, alloc)
    }
}

#[cfg(target_os = "linux")]
impl ProbeAnswerer for HermeticClangProbe {
    fn id<'a>(&self, alloc: Alloc<'a>) -> Result<ContentId, GuardedString<'a>> {
        // Recompute the live runtime-closure identity on every lookup so a mid-command
        // `/run/current-system` switch invalidates cache hits as well as misses.
        self.live_strategy_id(alloc)
    }

    fn answer<'a, 'b>(
        &self,
        probe: &CanonicalProbe<'_, '_>,
        input_bytes: &mut dyn FnMut(&str) -> Option<&'b [u8]>,
        alloc: Alloc<'a>,
    ) -> Result<ProbeAnswer<'a>, GuardedString<'a>> {
        self.answer_with_bound(probe, input_bytes, alloc)
    }
}

/// Combines a probe run outcome with its mandatory task-directory cleanup outcome. When BOTH fail,
/// the combined error deliberately does NOT start with [`STREAM_OVERFLOW_PREFIX`] so
/// `is_stream_overflow_error` never reroutes past a failed cleanup and silently drops stale files.
#[cfg(any(target_os = "linux", test))]
fn finish_with_cleanup<'a, T>(
    run_res: Result<T, GuardedString<'a>>,
    cleanup_res: Result<(), GuardedString<'a>>,
    alloc: Alloc<'a>,
) -> Result<T, GuardedString<'a>> {
    match (run_res, cleanup_res) {
        (Ok(val), Ok(())) => Ok(val),
        (Ok(_), Err(clean_err)) => Err(clean_err),
        (Err(run_err), Ok(())) => Err(run_err),
        (Err(run_err), Err(clean_err)) => Err(own_fmt(
            format_args!("task-dir cleanup failed after probe error ({run_err}): {clean_err}"),
            alloc,
        )),
    }
}

#[cfg(target_os = "linux")]
impl HermeticClangProbe {
    #[expect(clippy::too_many_arguments, reason = "internal helper factoring result-bearing cleanup around probe execution")]
    fn run_in_task_dir<'a, 'b>(
        &self,
        probe: &CanonicalProbe<'_, '_>,
        input_bytes: &mut dyn FnMut(&str) -> Option<&'b [u8]>,
        verified: &VerifiedClang,
        probe_began: std::time::Instant,
        task_dir: &Path,
        task_real: &str,
        alloc: Alloc<'a>,
    ) -> Result<ProbeAnswer<'a>, GuardedString<'a>> {
        // Materialize ONLY the probe's own OUT_DIR input files (`$IN<n><ext>` -> `<task>/in<n><ext>`)
        // through deadline-aware `bstd::fs`.
        let mut placeholders = Scratch::new(alloc);
        for (spelled, rel) in probe.input_rels.iter() {
            let Some(bytes) = input_bytes(rel.as_str()) else {
                return Err(own_fmt(format_args!("c-probe input `{}` missing from OUT_DIR", rel.as_str()), alloc));
            };
            let local_name = placeholder_filename(spelled.as_str(), alloc);
            crate::include_reads::validate(local_name.as_str())
                .map_err(|e| own_fmt(format_args!("invalid probe input `{}`: {e}", local_name.as_str()), alloc))?;
            let host_file = format_scratch(alloc, format_args!("{task_real}/{}", local_name.as_str()));
            std::fs::write(task_dir.join(local_name.as_str()), bytes)
                .map_err(|e| own_fmt(format_args!("write probe input {}: {e}", host_file.as_str()), alloc))?;
            placeholders.push((spelled.as_str(), host_file));
        }

        // Collect output placeholders strictly from structural `Segment::Placeholder` nodes so
        // literal arguments containing `$OUT` are never mistaken for output files.
        for segs in probe.exec_args.iter() {
            for seg in segs.iter() {
                let Segment::Placeholder(spelled) = seg else { continue };
                if spelled.as_str().starts_with(c_tasks_probe::OUTPUT)
                    && !placeholders.iter().any(|(k, _)| *k == spelled.as_str()) {
                    let local_name = placeholder_filename(spelled.as_str(), alloc);
                    let host_file = format_scratch(alloc, format_args!("{task_real}/{}", local_name.as_str()));
                    placeholders.push((spelled.as_str(), host_file));
                }
            }
        }

        // Build canonical argv executed by pinned `clang-23` from structural segments so literal
        // sentinel text like `-DROOT="$OUT_DIR"` is preserved verbatim.
        let mut owned_args = Scratch::with_capacity(probe.exec_args.len(), alloc);
        // Pin Clang's builtin resource directory explicitly to the shelf since `argv[0]` carries
        // the requested compiler spelling (`cc`, `c++`, `gcc`, etc.) rather than `<shelf>/bin/clang-23`.
        let resource_dir = format_scratch(alloc, format_args!("{}/lib/clang/23", self.shelf_dir.as_str()));

        let sdk_str = self.sdk_dir.as_ref().map(OwnString::as_str);
        for segs in probe.exec_args.iter() {
            let rendered = render_segments(segs.as_slice(), task_real, sdk_str, placeholders.as_slice(), alloc)?;
            owned_args.push(rendered);
        }
        let mut arg_refs = Scratch::with_capacity(owned_args.len() + 7, alloc);
        if matches!(probe.row.program.as_str(), "c++" | "clang++" | "g++") {
            arg_refs.push("--driver-mode=g++");
        }
        arg_refs.extend_from_slice(&["-fintegrated-cc1", "--no-default-config", "-resource-dir", resource_dir.as_str()]);
        // Canonicalization refuses explicit sysroot flags. Place the implicit
        // root before guest arguments so neither "--" nor an option operand
        // such as "-D --sysroot" can consume or suppress it.
        if let Some(sdk) = sdk_str {
            arg_refs.extend_from_slice(&["-isysroot", sdk]);
        }
        arg_refs.extend(owned_args.iter().map(|arg| arg.as_str()));

        // Build strictly ascending environment (`CLANG_ENV` + synchronized `SOURCE_DATE_EPOCH`).
        let mut owned_env = Scratch::with_capacity(probe.exec_env.len(), alloc);
        for (k, segs) in probe.exec_env.iter() {
            let value = render_segments(segs.as_slice(), task_real, sdk_str, placeholders.as_slice(), alloc)?;
            owned_env.push((k.as_str(), value));
        }
        // Always give Clang its own confined output directory as `TMPDIR` (ambient host `TMPDIR`
        // values are intentionally excluded from `CLANG_ENV` / `ProbeKey` for machine independence).
        let mut env_refs = Scratch::with_capacity(owned_env.len() + 2, alloc);
        env_refs.extend(owned_env.iter().map(|(key, value)| (*key, value.as_str())));
        env_refs.push(("TMPDIR", task_real));
        resolve_source_date_epoch(&mut env_refs).map_err(|e| GuardedString::from_str_in(e, alloc))?;
        env_refs.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let mut previous = None;
        env_refs.retain_mut(|entry| previous.replace(entry.0) != Some(entry.0));

        // Build hermetic roots: shelf (Tree), optional sdk (Tree), task dir (Output).
        let mut roots_vec = Scratch::with_capacity(3, alloc);
        let mut mounts_vec = Scratch::with_capacity(3, alloc);
        roots_vec.push(Root { name: "clang shelf", kind: RootKind::Tree { tree: Digest(self.shelf_digest) } });
        mounts_vec.push(Mount { spelling: self.shelf_dir.as_bytes(), root: RootId(0) });
        if let (Some(sdk_dir), Some(sdk_digest)) = (sdk_str, self.sdk_digest) {
            let id = RootId::from_index(roots_vec.len()).map_err(|e| own_fmt(format_args!("too many roots: {e:?}"), alloc))?;
            roots_vec.push(Root { name: "sdk", kind: RootKind::Tree { tree: Digest(sdk_digest) } });
            mounts_vec.push(Mount { spelling: sdk_dir.as_bytes(), root: id });
        }
        let out_id = RootId::from_index(roots_vec.len()).map_err(|e| own_fmt(format_args!("too many roots: {e:?}"), alloc))?;
        roots_vec.push(Root { name: "c-probe output", kind: RootKind::Output });
        mounts_vec.push(Mount { spelling: task_real.as_bytes(), root: out_id });
        let roots = Roots::new(roots_vec.as_slice()).map_err(|e| own_fmt(format_args!("c-probe roots refused: {e:?}"), alloc))?;

        let _ = roots;
        let run_rem = self.remaining(probe_began, "before clang execution", alloc)?;
        // Re-hash the Linux ELF runtime closure under `cx` immediately before launching to ensure
        // `/run/current-system` or host shared libraries did not switch since `probe.answerer_id`
        // was computed. `verified.exec` itself is already a kernel-sealed immutable `memfd`.
        let pre_id = self.live_strategy_id(alloc)?;
        if pre_id != probe.answerer_id {
            return Err(GuardedString::from_str_in("host runtime closure changed before probe execution (rule 21)", alloc));
        }
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let executable = format!("/proc/self/fd/{}", verified.exec.as_raw_fd());
        let mut command = std::process::Command::new(executable);
        command.arg0(probe.row.program.as_str()).args(arg_refs.as_slice())
            .current_dir(task_real).env_clear().envs(env_refs.iter().copied());
        let reads: Vec<&str> = mounts_vec.iter().take(mounts_vec.len() - 1)
            .map(|mount| std::str::from_utf8(mount.spelling).expect("UTF-8 mount")).collect();
        let policy = crate::confinement::Policy {
            reads: &reads, list_roots: &[], writes: &[task_real], executable: self.clang_path.as_str(), sealed: true,
            helpers: &[], helper_folders: &[], channels: &[],
            memory: PROBE_MEMORY_BYTES, cpu: run_rem,
        };
        let ran = crate::native_script::run_confined(&mut command, run_rem, PROBE_MOST_STREAM as usize, PROBE_MOST_STREAM as usize, &policy)
            .map_err(|e| match e {
                crate::native_script::CaptureError::Stream { stdout, most } =>
                    own_fmt(format_args!("{STREAM_OVERFLOW_PREFIX} {} exceeded {most} bytes", if stdout { "Stdout" } else { "Stderr" }), alloc),
                e => own_fmt(format_args!("c-probe clang run failed: {e}"), alloc),
            })?;
        self.remaining(probe_began, "before post-exec runtime closure revalidation", alloc)?;
        let post_id = self.live_strategy_id(alloc)?;
        if post_id != probe.answerer_id {
            return Err(GuardedString::from_str_in("host runtime closure changed during probe execution (rule 21)", alloc));
        }

        let code = match ran.exit {
            Exit::Exited(code) => code,
            Exit::Signaled(sig) => return Err(own_fmt(format_args!("c-probe clang-23 killed by signal {sig}"), alloc)),
        };

        let raw_out = core::str::from_utf8(ran.stdout.as_slice())
            .map_err(|e| own_fmt(format_args!("c-probe stdout is not UTF-8: {e}"), alloc))?;
        let raw_err = core::str::from_utf8(ran.stderr.as_slice())
            .map_err(|e| own_fmt(format_args!("c-probe stderr is not UTF-8: {e}"), alloc))?;

        // Normalize host paths back to canonical placeholders (longest match first) while escaping
        // literal `$` -> `$$` so literal `$OUT_DIR`/`$IN0.c` in Clang output round-trip verbatim
        // through `CanonicalProbe::unspell` and `<shelf>/bin` (`InstalledDir:`) never leaks `$HOME`.
        // Driver diagnostics already carry the requested compiler spelling natively via `with_arg0`,
        // so user-produced preprocessor output (e.g. `clang-23: marker`) is never rewritten.
        let requested = probe.row.program.as_str();
        let placeholder_pairs = || placeholders.iter().map(|(key, path)| (*key, path.as_str()));
        let stdout = normalize_reply(raw_out, requested, self.clang_path.as_str(), self.shelf_dir.as_str(), task_real, sdk_str, placeholder_pairs(), alloc);
        let stderr = normalize_reply(raw_err, requested, self.clang_path.as_str(), self.shelf_dir.as_str(), task_real, sdk_str, placeholder_pairs(), alloc);
        Ok(ProbeAnswer { code, stdout, stderr })
    }
}

/// Stable placeholder replacing host clang shelf root paths (e.g. `InstalledDir: $CLANG_SHELF/bin`).
#[cfg(any(target_os = "linux", test))]
const CLANG_SHELF: &str = "$CLANG_SHELF";

#[cfg(any(target_os = "linux", test))]
#[expect(clippy::too_many_arguments, reason = "explicit host-root normalization arguments")]
fn normalize_reply<'a, 'p>(
    raw: &str,
    requested_program: &'p str,
    clang_path: &'p str,
    shelf_dir: &'p str,
    task_dir: &'p str,
    sdk_dir: Option<&'p str>,
    placeholders: impl Iterator<Item = (&'p str, &'p str)>,
    alloc: Alloc<'a>,
) -> GuardedString<'a> {
    let mut rev_pairs = Scratch::new(alloc);
    rev_pairs.extend(placeholders.map(|(spelled, host_file)| (host_file, spelled)));
    let driver_name = if requested_program.is_empty() { "clang-23" } else { requested_program };
    rev_pairs.push((clang_path, driver_name));
    rev_pairs.push((shelf_dir, CLANG_SHELF));
    rev_pairs.push((task_dir, OUT_DIR));
    if let Some(sdk) = sdk_dir {
        rev_pairs.push((sdk, SDKROOT));
    }
    rev_pairs.sort_unstable_by(|a, b| b.0.len().cmp(&a.0.len()));
    replace_pairs_escape_dollar(raw, rev_pairs.as_slice(), alloc)
}

#[cfg(target_os = "linux")]
fn render_segments<'a>(
    segs: &[Segment<'_>],
    task_dir: &str,
    sdk_dir: Option<&str>,
    placeholders: &[(&str, String)],
    alloc: Alloc<'a>,
) -> Result<String, GuardedString<'a>> {
    let mut out = String::new();
    for seg in segs {
        match seg {
            Segment::Literal(lit) => out.push_str(lit.as_str()),
            Segment::OutDir => out.push_str(task_dir),
            Segment::SdkRoot => match sdk_dir {
                Some(sdk) => out.push_str(sdk),
                None => {
                    return Err(GuardedString::from_str_in(
                        "c-probe references SDKROOT without a configured SDK root (rule 3)",
                        alloc,
                    ));
                }
            },
            Segment::Mount => out.push_str("/package"),
            Segment::Placeholder(spelled) => {
                if let Some((_, host_file)) = placeholders.iter().find(|(key, _)| *key == spelled.as_str()) {
                    out.push_str(host_file.as_str());
                } else {
                    return Err(own_fmt(format_args!("unbound c-probe placeholder `{}`", spelled.as_str()), alloc));
                }
            }
        }
    }
    Ok(out)
}

/// Creates a crash- and PID-reuse-safe per-probe task folder under `work_root`, mixing wall-clock
/// nanoseconds with `pid` and `PROBE_SEQ` and retrying on `FsKind::Exists` so stale directories
/// left by prior crashes never abort a valid probe.
#[cfg(any(target_os = "linux", test))]
fn make_unique_task_dir<'a>(
    work_root: &Path,
    alloc: Alloc<'a>,
) -> Result<(String, PathBuf), GuardedString<'a>>
{
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| own_fmt(format_args!("c-probe clock: {e}"), alloc))?.as_nanos();
    let pid = process::id();
    for _ in 0..32u32 {
        let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir_name = format_scratch(alloc, format_args!("p-{pid}-{wall:x}-{seq}"));
        let dir = work_root.join(dir_name.as_str());
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((dir_name, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(own_fmt(format_args!("create probe dir: {e}"), alloc)),
        }
    }
    Err(GuardedString::from_str_in("create probe dir: exhausted unique task directory attempts", alloc))
}

#[cfg(target_os = "linux")]
fn placeholder_filename<'a>(spelled: &str, alloc: Alloc<'a>) -> String {
    if let Some(rest) = spelled.strip_prefix(c_tasks_probe::INPUT) {
        format_scratch(alloc, format_args!("in{rest}"))
    } else if let Some(rest) = spelled.strip_prefix(c_tasks_probe::OUTPUT) {
        format_scratch(alloc, format_args!("out{rest}"))
    } else {
        String::from("file")
    }
}

#[cfg(any(target_os = "linux", test))]
fn replace_pairs_escape_dollar<'a>(text: &str, pairs: &[(&str, &str)], alloc: Alloc<'a>) -> GuardedString<'a> {
    let mut out = GuardedString::with_capacity(text.len(), alloc);
    let mut at = 0usize;
    'scan: while let Some(rest) = text.get(at..) {
        if rest.is_empty() {
            break;
        }
        for (from, to) in pairs.iter().copied() {
            if !from.is_empty() && rest.starts_with(from) {
                out.push_str(to);
                at += from.len();
                continue 'scan;
            }
        }
        if let Some(ch) = rest.chars().next() {
            if ch == '$' {
                out.push_str("$$");
            } else {
                out.push(ch);
            }
            at += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn own_fmt<'a>(args: fmt::Arguments<'_>, alloc: Alloc<'a>) -> GuardedString<'a> {
    let mut out = GuardedString::new_in(alloc);
    if fmt::write(&mut out, args).is_err() {
        out.push_str(" [c-probe diagnostic formatting failed]");
    }
    out
}

#[cfg(target_os = "linux")]
fn path_utf8<'a>(path: &Path, shared: SharedAlloc<'static>, alloc: Alloc<'a>) -> Result<SharedStr, GuardedString<'a>> {
    match path.to_str() {
        Some(s) => Ok(OwnString::from_str_in(s, shared)),
        None => Err(own_fmt(format_args!("{}: path is not UTF-8", path.display()), alloc)),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::TestValue as _;

    #[test]
    fn runtime_closure_rejects_invalid_executable_and_hashes_real_loader() {
        let root = std::env::temp_dir().join(format!("blaze-clang-closure-{}", std::process::id()));
        std::fs::create_dir_all(&root).required("fixture directory");
        let invalid = root.join("invalid-elf");
        std::fs::write(&invalid, b"not an executable").required("fixture");
        assert!(feed_runtime_closure(&invalid, &mut |_| {}).is_err());

        let mut first = blake3::Hasher::new();
        feed_runtime_closure(Path::new("/bin/true"), &mut |bytes| { first.update(bytes); })
            .required("resolve host ELF loader");
        let mut second = blake3::Hasher::new();
        feed_runtime_closure(Path::new("/bin/true"), &mut |bytes| { second.update(bytes); })
            .required("resolve host ELF loader again");
        assert_eq!(first.finalize(), second.finalize());
        std::fs::remove_dir_all(root).required("clean fixture");
    }

    #[test]
    fn unique_task_directory_is_removed_on_error() {
        let root = std::env::temp_dir().join(format!("blaze-clang-task-{}", std::process::id()));
        std::fs::create_dir_all(&root).required("fixture directory");
        let alloc = blaze_own::testing::heap().alloc();
        let (_, path) = make_unique_task_dir(&root, alloc).required("new task");
        let guard = TaskDirGuard { path: path.clone(), cleaned: false };
        let failed: Result<(), _> = Err(GuardedString::from_str_in("probe failed", alloc));
        let result = finish_with_cleanup(failed, guard.cleanup(alloc), alloc);
        assert!(result.is_err());
        assert!(!path.exists(), "failed probes must not leave task directories");
        std::fs::remove_dir_all(root).required("clean fixture");
    }
}
