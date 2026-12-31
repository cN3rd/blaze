//! The lock's units and the `Fetch` tasks' work (blaze_drive::fetch_task; fetch.md).
//!
//! - **The plan.** The layout reads `Cargo.lock` as one of its reads (units.rs), so a lock
//!   edit moves the units' source and with it the certificate. [`Lockfile::read`] plans it once
//!   a command, and only when the layout was read. Each unit's key is a `Fetch` subject, asked
//!   for by the `UnitGraph` task only once the graph reaches it (graph.rs).
//! - **The records.** One file a unit, `<home>/.blaze/sources/<64 hex key>`, outside the
//!   packs: tempo's are hundreds of MiB, and a pack is merged and read whole. One store a
//!   machine, so a second project or worktree fetches and adopts nothing another holds.
//!   Whichever place gave the bytes (cargo's archive or the registry), the record is written
//!   whole under a temporary name and renamed onto its key.
//!   - A small record (a crate) is published unsynced.
//!   - A large one (a git commit) is written in place through `crate::reserve`, synced:
//!     the fetch is the cold path, its wait the network's.
//! - **What a record proves.** Nothing until it is checked. `lookup` reads the record whole
//!   and checks its BLAKE3 (`PackView::open_source`). One that fails is removed, and the unit
//!   is fetched again. `lookup` runs only when the `Fetch` task runs, which is when its own
//!   record is missing: a cold home, or a lock edit.
//! - **The machine** is one a command, made at the graph's first ask. It wants each level's
//!   units at once ([`Lockfile::want_ahead`]), so their fetches overlap up to its in-flight
//!   limit, and never a unit the graph does not reach. Each task then steps it until its own
//!   unit's outcome is known.
//! - **Without `fetch`** no socket is opened. A unit whose record the store holds stands; one it
//!   lacks is the [`CANNOT_FETCH`] finding, kept as a record: another build has another tool id
//!   and so other keys.

use blaze_drive::fetch_task::{self, Index};
use blaze_drive::{Name, TaskFailure, Why};
use blaze_fetch::local::{self, Miss, Try};
use blaze_fetch::pack::PackView;
use blaze_fetch::plan::{self, Unit};
use blaze_ids::ContentId;
use blaze_manifest::lock::Lock;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::CliError;
use crate::work::{Did, Record};

/// The finding number of a `Cargo.lock` the lock reader or the fetch plan refuses. Its one
/// argument is the refusal.
pub(crate) const LOCK_UNREAD: u16 = 11;
/// The finding number of a unit whose bytes are not what the lock pins: the same key meets the
/// same bytes again, so it is kept as a record. Its one argument is the unit and why.
pub(crate) const SOURCE_REFUSED: u16 = 12;
/// The finding number of a unit the store lacks in a build without `fetch`. Its one argument
/// names the unit.
pub(crate) const CANNOT_FETCH: u16 = 13;

/// Where the units' records are: the machine's sources store, under the user's home (fetch.md,
/// "Where bytes come from", place 1; piece 3), beneath blaze's folder there (store.rs
/// `HOME_FOLDER`). One record a unit, keyed from the lock's text alone, so every project and
/// every worktree on the machine reads the same bytes in place and none fetches or adopts a
/// unit another already holds. Never under a checkout.
pub(crate) const SOURCES: &str = blaze_paths::home::SOURCES;

/// The sources store ([`SOURCES`] beneath the home main.rs read, rule 75), through the effect
/// layer's second tree (`Fs::home`). No home is a typed stop, never a folder chosen instead.
/// Sweeps any stale `.part-<tag>` reservation scratch files left behind by crashed processes
/// (preserving scratch files whose encoded PID is still alive).
pub(crate) fn sources_dir(env: &FetchEnv<'_>) -> Result<PathBuf, SourcesDirError> {
    let Some(home_root) = env.home_root() else {
        return Err(SourcesDirError::NoHome);
    };
    let dir =
        home_root.open_subpath(blaze_paths::home::names::SOURCES).map_err(SourcesDirError::Io)?;
    for entry in std::fs::read_dir(&dir).map_err(SourcesDirError::Io)? {
        let entry = entry.map_err(SourcesDirError::Io)?;
        let name = entry.file_name();
        let Some((pid, true)) = name.to_str().and_then(crate::reserve::part_tag).map(|tag| {
            (
                u32::try_from(tag >> 32).unwrap_or(0),
                entry.file_type().map(|kind| kind.is_file()).unwrap_or(false),
            )
        }) else {
            continue;
        };
        if pid != 0
            && crate::gc::PidProbe::probe(&crate::gc::OsPidProbe, pid) == crate::gc::PidState::Dead
        {
            std::fs::remove_file(entry.path()).map_err(SourcesDirError::Io)?;
        }
    }
    Ok(dir)
}

/// Why [`sources_dir`] could not open the sources store. Plain data (`Send`, no frame or heap
/// handle), so an error that crosses a worker thread (names.rs `NamesError::SourcesDir`) can hold
/// it; it becomes a [`CliError`] on the command thread.
#[derive(Debug)]
pub(crate) enum SourcesDirError {
    /// `HOME` is not set: the sources store is beneath it.
    NoHome,
    /// [`SOURCES`] was refused as a path.
    Io(io::Error),
}

impl core::fmt::Display for SourcesDirError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SourcesDirError::NoHome => {
                f.write_str("HOME is not set: the sources store (fetch.rs `SOURCES`) is beneath it")
            }
            SourcesDirError::Io(error) => {
                write!(f, "the sources store (fetch.rs `SOURCES`) under the home: {error}")
            }
        }
    }
}

impl From<SourcesDirError> for CliError {
    fn from(error: SourcesDirError) -> CliError {
        match error {
            SourcesDirError::NoHome => CliError::Text {
                what: "HOME is not set: the sources store (fetch.rs `SOURCES`) is beneath it",
            },
            SourcesDirError::Io(error) => CliError::Fs(error),
        }
    }
}

/// The sources store's folder as the machine names it, `<home>/.blaze/sources`, in `frame`:
/// for the readers that map a record in place (graph.rs `Mapped`) and the reservations' driver.
/// `None` when no home is set.
pub(crate) fn sources_native(env: &FetchEnv<'_>) -> Option<String> {
    let home_root = env.home_root()?;
    let path = home_root.format_subpath(blaze_paths::home::names::SOURCES).ok()?;
    Some(std::fmt::format(format_args!("{}", path.display())))
}

const REFUSED_DOMAIN: &str = "blaze-cli fetch refused 1";

#[derive(Default)]
pub(crate) struct FetchStorage {
    locks: elsa::sync::FrozenVec<Box<LockInput>>,
    mappings: elsa::sync::FrozenVec<Box<blaze_core::Mapping>>,
    run_trees: elsa::sync::FrozenVec<Box<crate::body_types::LazyTreesHeld>>,
    crate_lists: elsa::sync::FrozenVec<Vec<u8>>,
}

impl FetchStorage {
    pub(crate) fn keep_mapping(&self, mapping: blaze_core::Mapping) -> &blaze_core::Mapping {
        self.mappings.push_get(Box::new(mapping))
    }

    pub(crate) fn keep_run_trees(
        &self,
        trees: crate::body_types::LazyTreesHeld,
    ) -> &crate::body_types::LazyTreesHeld {
        self.run_trees.push_get(Box::new(trees))
    }

    pub(crate) fn keep_crate_list(&self, bytes: Vec<u8>) -> &[u8] {
        self.crate_lists.push_get(bytes)
    }
}

struct LockInput {
    text: Vec<u8>,
    lock: Lock,
}

/// The lock's units, planned once a command.
pub(crate) struct Lockfile<'f> {
    pub(crate) storage: &'f FetchStorage,
    /// The lock's text, as read: the `UnitGraph` task's source reads it (graph.rs).
    pub(crate) text: &'f [u8],
    /// The lock, read once a command; the `UnitGraph` task resolves over it.
    pub(crate) lock: &'f Lock,
    units: Arc<[Unit<'f>]>,
    index: Index,
    /// Cargo's archive cache, looked at once a command, at the first unit the sources store
    /// lacks.
    cargo: CargoCache,
    /// The sources store ([`sources_dir`]), opened at the command's first `Fetch` task.
    sources: Option<PathBuf>,
    #[cfg(feature = "fetch")]
    net: Option<net::Net<'f>>,
}

impl<'f> Lockfile<'f> {
    /// Share the opened store and its one cleanup sweep across discovery levels.
    pub(crate) fn source_store(&mut self, env: &FetchEnv<'_>) -> Result<&Path, CliError> {
        Ok(match &mut self.sources {
            Some(dir) => dir,
            slot => slot.insert(sources_dir(env)?),
        })
    }

    /// The fetched source record `key`, mapped read-only from the sources store through the
    /// directory `Fetch` opened (opened here when this command's fetches were all satisfied
    /// by an earlier one): the unit graph reads its records in place through the same
    /// directory the fetch wrote them by, never through a path of the host's (lane BD4: a
    /// simulated world has no such path, so no graph was made of a registry crate there).
    pub(crate) fn map_source(
        &mut self,
        env: &FetchEnv<'_>,
        key: &ContentId,
    ) -> Result<blaze_core::Mapping, CliError> {
        let dir = self.source_store(env)?;
        blaze_core::Mapping::map_file(&dir.join(record_path(key))).map_err(CliError::Fs)
    }

    /// Maps the fetched source record `key` if present as a regular file in the sources store,
    /// returning `Ok(None)` when absent (or a directory). Combines the existence check and mmap
    /// into a single open+fstat+mmap instead of statting and then re-opening.
    pub(crate) fn try_map_source(
        &mut self,
        env: &FetchEnv<'_>,
        key: &ContentId,
    ) -> Result<Option<blaze_core::Mapping>, CliError> {
        let dir = self.source_store(env)?;
        match blaze_core::Mapping::map_file(&dir.join(record_path(key))) {
            Ok(mapping) => Ok(Some(mapping)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::IsADirectory
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(CliError::Fs(error)),
        }
    }

    /// The lock's text planned. A refusal is `Err` with its words, which the caller makes a
    /// [`LOCK_UNREAD`] finding.
    ///
    /// Readers retain the parsed lock and original bytes independently of fetch progress.
    pub(crate) fn read(text: Vec<u8>, storage: &'f FetchStorage) -> Result<Lockfile<'f>, String> {
        let lock = Lock::read(&text).map_err(|refused| refused.to_string())?;
        let input = storage.locks.push_get(Box::new(LockInput { text, lock }));
        let planned = plan::plan(&input.lock).map_err(|refused| refused.to_string())?;
        let index = fetch_task::index(&planned.units);
        Ok(Lockfile {
            storage,
            text: &input.text,
            lock: &input.lock,
            units: planned.units.into(),
            index,
            cargo: CargoCache::new(),
            sources: None,
            #[cfg(feature = "fetch")]
            net: None,
        })
    }

    /// Look up one requested lock entry in the command's existing plan.
    pub(crate) fn unit(&self, name: Name) -> Option<&Unit<'f>> {
        let at = usize::try_from(fetch_task::unit_of(&self.index, name)?).ok()?;
        self.units.get(at)
    }

    /// Short human-readable crate or repository name for a `Fetch` task (for live status display).
    pub(crate) fn display_name(&self, name: Name) -> Option<&str> {
        match self.unit(name)? {
            Unit::Crate { name, .. } => Some(name),
            Unit::Git { repo, .. } => {
                let trimmed = repo.trim_end_matches('/').trim_end_matches(".git");
                Some(trimmed.rsplit('/').next().unwrap_or(trimmed))
            }
        }
    }

    /// The units of the `Fetch` subjects a level of the graph asked for, wanted of the
    /// command's machine at once, before their tasks run one after another: each task then
    /// steps the machine, so the level's fetches overlap up to its in-flight limit. Nothing is
    /// looked up or sent here. A subject no unit has is left to its task, which names it.
    pub(crate) fn want_ahead(&mut self, pending: impl Iterator<Item = Name>, env: &FetchEnv<'_>) {
        #[cfg(feature = "fetch")]
        {
            if env.shelf_mode == blaze_proc_macro::clang_shelf::ShelfMode::Offline {
                return;
            }
            for name in pending {
                if let Some(at) = fetch_task::unit_of(&self.index, name) {
                    self.net
                        .get_or_insert_with(|| net::Net::new(Arc::clone(&self.units), env))
                        .want(at);
                }
            }
        }
        #[cfg(not(feature = "fetch"))]
        let _ = (pending, env);
    }
}

/// What the fetch needs of the command beyond the plan: its clock, for the machine's
/// deadlines, and where the checkout is, for the records' driver.
pub(crate) struct FetchEnv<'f> {
    pub(crate) locks: &'f FetchStorage,
    /// The checkout, relative to where blaze was started ("" for there).
    pub(crate) checkout: &'f str,
    /// The checkout's absolute root, resolved once at the command's edge
    /// (engine_script_reads.rs `Served::at_edge`): what a script's served tree is rooted at.
    pub(crate) served: crate::engine_script_reads::Served<'f>,
    /// `CARGO_ENCODED_RUSTFLAGS`, `RUSTFLAGS` and the two config variables of cargo's rustflags
    /// rule, read at the edge (rule 75): the units' `--cfg`s (graph.rs `target`).
    pub(crate) rustflags: blaze_manifest::rustflags::RustflagsEnv<'f>,
    /// The user's home, read at the edge (rule 75): the shared store is under it (the module
    /// store, macros.rs). `None` when `HOME` is not set.
    pub(crate) home: Option<&'f str>,
    /// Explicit `$BLAZE_HOME` override read at the edge (rule 75): when non-empty, used directly
    /// as blaze's `.blaze` root instead of `<HOME>/.blaze`.
    pub(crate) blaze_home: Option<&'f str>,
    /// Cargo's home, read at the edge (rule 75; D78): `CARGO_HOME`, else `<HOME>/.cargo`; `None`
    /// when neither is set. Its `registry/cache` is the second place a crate's archive comes
    /// from (fetch.md, "Where bytes come from"), adopted only by the lock's pin.
    pub(crate) cargo_home: Option<&'f str>,
    /// The checkout's root as the edge resolved it (`Served::at_edge`, one realpath; never
    /// `PWD`, rule 75). `None` in a simulated world. No stage reads it today: the shelf is opened
    /// from `home` alone (toolchain.rs `HomeShelf::open`).
    pub(crate) start: Option<&'f str>,
    /// The toolchain this command opens, given by `main` (`blaze_toolchain::PINNED`) and never
    /// read deeper (rule 75): the target's cfg, the units' output and the names world take it.
    pub(crate) toolchain: blaze_toolchain::ToolchainId,
    /// The command's files: the toolchain's shelf and the names step read through them.
    /// The macOS SDK, resolved once at the edge (rule 75; sdk.rs, blaze-apple-sdk): `SDKROOT`,
    /// else what xcrun prints. The native build-script runner (D112) takes its folder and the
    /// scripts' keys its identity (scripts.rs); a refusal fails only a script placed native,
    /// with its words.
    pub(crate) sdk: Result<blaze_apple_sdk::Sdk<'f>, blaze_apple_sdk::SdkRefused<'f>>,
    /// The Linux host C library sysroot and its 32-byte content digest, resolved once at the edge
    /// on demand when build scripts run on a `Sysroot::LinuxHost` target (rule 75; sdk.rs).
    /// `Ok(None)` on macOS, pure-Rust commands, or when no Linux sysroot is present; `Err` when
    /// probing or hashing a concrete host path failed.
    pub(crate) linux_sysroot: Result<Option<crate::sdk::ResolvedLinuxHost<'f>>, &'f str>,
    /// Edge-read Linux sysroot probe env (`PATH`, `NIX_CFLAGS_COMPILE`, `NIX_LDFLAGS`) so
    /// deferred wave-0 proc-macro dependency build scripts can resolve non-FHS/NixOS sysroots
    /// lazily without ambient `env::var` reads (Rule 75).
    pub(crate) linux_sysroot_env: crate::sdk::LinuxSysrootEnv<'f>,
    /// The folder of the running blaze, read once at the edge (rule 75; main's ruling for N7):
    /// the fact shim (`blaze-fact-shim`) is looked for beside it (scripts.rs). A native script
    /// is refused naming why when it is not known.
    pub(crate) exe_dir: Result<&'f str, ExeDirWhy>,
    /// Optional LAN UDP peer-to-peer `.crate` fetch configuration, read at the edge (rule 75:
    /// `BLAZE_NO_LAN_PEER=1` disables it; disabled in offline unit tests).
    pub(crate) lan_peer: LanPeerConfig,
    /// Whether dependency and pinned clang shelf fetches may access the network (`--offline` / simulated
    /// worlds set `Offline`, rule 75).
    pub(crate) shelf_mode: blaze_proc_macro::clang_shelf::ShelfMode,
    /// Runtime compilation target (`--target <TRIPLE>`), defaulting to the host target triple.
    pub(crate) target: crate::graph::TargetTriple,
    /// Whether `--target <TRIPLE>` was passed explicitly on the CLI (affecting cargo's rustflags
    /// resolution and target cfg selection).
    pub(crate) target_given: bool,
    /// Optional explicit pinned cross-sysroot override read once at the CLI edge from
    /// `BLAZE_SYSROOT_<TARGET_TRIPLE>` (Rule 75).
    pub(crate) target_sysroot_env: Option<&'f str>,
}

impl<'f> FetchEnv<'f> {
    /// Canonical `.blaze` home root (`$BLAZE_HOME` directly when set and non-empty, else
    /// `$HOME/.blaze`, Rule 30).
    pub(crate) fn home_root(&self) -> Option<crate::store::HomeRoot<'f>> {
        crate::store::HomeRoot::resolve(self.blaze_home, self.home)
    }
}

impl blaze_cli_source::toolchain::ToolchainEnsureEnv for FetchEnv<'_> {
    type ExeDirError = ExeDirWhy;

    fn shelf_mode(&self) -> blaze_proc_macro::clang_shelf::ShelfMode {
        self.shelf_mode
    }

    fn start(&self) -> Option<&str> {
        self.start
    }

    fn checkout(&self) -> &str {
        self.checkout
    }

    fn exe_dir(&self) -> Result<&str, Self::ExeDirError> {
        self.exe_dir
    }

    fn toolchain(&self) -> blaze_toolchain::ToolchainId {
        self.toolchain
    }

    fn target_triple(&self) -> &str {
        self.target.as_str()
    }

    fn cargo_home(&self) -> Option<&str> {
        self.cargo_home
    }
}

/// Configuration for optional parallel LAN UDP peer-to-peer `.crate` racing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LanPeerConfig {
    /// Whether LAN UDP peer discovery is enabled.
    pub(crate) enabled: bool,
    /// UDP discovery port (default `blaze_fetch::peer::DEFAULT_UDP_PORT` = 41729).
    pub(crate) udp_port: u16,
    /// Optional direct unicast probe target (for deterministic loopback integration tests).
    pub(crate) unicast_target: Option<core::net::SocketAddr>,
}

impl LanPeerConfig {
    /// Default enabled configuration on port 41729.
    pub(crate) const DEFAULT: LanPeerConfig = LanPeerConfig {
        enabled: true,
        udp_port: blaze_fetch::peer::DEFAULT_UDP_PORT,
        unicast_target: None,
    };

    #[cfg(test)]
    /// Disabled configuration (no UDP socket opened).
    pub(crate) const DISABLED: LanPeerConfig = LanPeerConfig {
        enabled: false,
        udp_port: blaze_fetch::peer::DEFAULT_UDP_PORT,
        unicast_target: None,
    };

    /// Parses `BLAZE_NO_LAN_PEER`: `"1"`, `"true"`, or `"yes"` disables LAN peer probing.
    pub(crate) fn from_env(no_lan_peer: Option<&str>) -> LanPeerConfig {
        let disabled = matches!(no_lan_peer, Some("1" | "true" | "TRUE" | "yes" | "YES"));
        LanPeerConfig { enabled: !disabled, ..LanPeerConfig::DEFAULT }
    }
}

/// Why the running blaze's own folder is not known (FetchEnv::exe_dir).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExeDirWhy {
    /// The OS does not name the running program's own file (`current_exe`).
    Unknown(io::ErrorKind),
    /// Its path has no parent folder, or that folder's path is not UTF-8.
    NotUtf8,
    /// This caller did not read it (a test that runs no native script).
    NotRead,
}

impl core::fmt::Display for ExeDirWhy {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ExeDirWhy::Unknown(kind) => {
                write!(f, "the running blaze's own path is not known ({kind})")
            }
            ExeDirWhy::NotUtf8 => f.write_str("the running blaze's own folder is not a UTF-8 path"),
            ExeDirWhy::NotRead => {
                f.write_str("the running blaze's own folder was not read by this caller (a test)")
            }
        }
    }
}

/// One `Fetch` task: its unit's record held in the machine's sources store (never the
/// checkout's: [`SOURCES`]), or the finding of why not.
pub(crate) fn run(
    lockfile: &mut Lockfile<'_>,
    env: &FetchEnv<'_>,
    name: Name,
) -> Result<Did, CliError> {
    let Some(at) = fetch_task::unit_of(&lockfile.index, name) else {
        return Ok(Did::Failed(TaskFailure {
            name,
            why: Why::Refused {
                what: "a `Fetch` name no unit of the lock has",
                rule: "fetch_task::unit_of",
            },
        }));
    };
    let index = usize::try_from(at)
        .map_err(|_| CliError::Text { what: "fetch index exceeds address space" })?;
    let unit = lockfile
        .units
        .get(index)
        .ok_or_else(|| CliError::Text { what: "fetch index outside lockfile units" })?;
    // The sources store, where every place's record is looked for and written.
    let root: &Path = match &mut lockfile.sources {
        Some(sources) => &*sources,
        none => &*none.insert(sources_dir(env)?),
    };
    #[cfg(feature = "fetch")]
    let made = if env.shelf_mode == blaze_proc_macro::clang_shelf::ShelfMode::Offline {
        local_only(root, &mut lockfile.cargo, env, unit, "; --offline forbids network access")?
    } else {
        let units = &lockfile.units;
        let net = match &mut lockfile.net {
            Some(net) => net,
            none => none.insert(net::Net::new(Arc::clone(units), env)),
        };
        // The machine's `lookup` tries the places on this machine first (net.rs `Scope::lookup`);
        // what they gave is named beside the network's outcome when no place gave the unit.
        match net.outcome(root, &mut lockfile.cargo, env, units, &lockfile.index, at)? {
            Ok(outcome) => {
                let mut made = fetch_task::made(unit, &outcome).ok_or_else(|| CliError::Text {
                    what: "the fetch machine stopped with a unit pending",
                })?;
                if let fetch_task::Made::Failed { message, .. } = &mut made {
                    if let Some(info) = net.unauthorized(at) {
                        message.push_str("; ");
                        _ = core::fmt::Write::write_fmt(message, format_args!("{}", info));
                    }
                    if let Some(tried) = net.tried(at) {
                        _ = core::fmt::Write::write_fmt(
                            message,
                            format_args!("; before the network: {}", tried),
                        );
                    }
                    if let Some(off) = net.peer_off() {
                        _ = core::fmt::Write::write_fmt(message, format_args!("; {off}"));
                    }
                }
                made
            }
            Err(untrusted) => {
                let mut words = String::new();
                _ = core::fmt::Write::write_fmt(&mut words, format_args!("{}", unit));
                if let Some(tried) = net.tried(at) {
                    _ = core::fmt::Write::write_fmt(
                        &mut words,
                        format_args!(" (before the network: {})", tried),
                    );
                }
                if let Some(off) = net.peer_off() {
                    _ = core::fmt::Write::write_fmt(&mut words, format_args!(" ({off})"));
                }
                let words = std::fmt::format(core::format_args!("{}: {untrusted}", words.as_str()));
                return Ok(Did::Hole(
                    TaskFailure {
                        name,
                        why: Why::Refused {
                            what: "its sources were not fetched now; the next command asks again",
                            rule: "fetch_task::made",
                        },
                    },
                    words,
                ));
            }
        }
    };
    // fetch.md's order of places, each checked against the unit's one key (D78): the sources
    // store, then cargo's archive (adopted only by the lock's SHA-256); this build has no third
    // place (the registry). Not a fallback (rule 3): every place gives the same bytes at the same
    // key or is refused, and a unit no place gives fails naming every place tried.
    #[cfg(not(feature = "fetch"))]
    let made = local_only(
        root,
        &mut lockfile.cargo,
        env,
        unit,
        "; this build cannot fetch (built without `fetch`)",
    )?;
    let mut record = Record::new(name);
    match made {
        fetch_task::Made::Held { out, .. } => record.out = out,
        fetch_task::Made::Failed { message, lasting } => {
            let rule = match cfg!(feature = "fetch") {
                true => SOURCE_REFUSED,
                false => CANNOT_FETCH,
            };
            // Not lasting, with the network: the network's or the store's fault, which the
            // next command may not meet. No record; the job fails with the words, and the
            // stage owes it (engine_units.rs `owes`), so the answer's certificate does not stand
            // and the next command runs it again. (Until 2026-11-20 nothing owed it: the
            // answer was written with the failure in it and the next command's certificate
            // replayed it, turso's 152 fetches, though the sources were in cargo's cache.)
            if !lasting && cfg!(feature = "fetch") {
                return Ok(Did::Hole(
                    TaskFailure {
                        name,
                        why: Why::Refused {
                            what: "its sources were not fetched now (the network's or the store's fault); the next command asks again",
                            rule: "fetch_task::made",
                        },
                    },
                    message,
                ));
            }
            record.find(rule, (0, 0), &[message.as_str()]);
            record.out = ContentId::of(REFUSED_DOMAIN, &name.subject.0);
        }
    }
    Ok(Did::Done(record))
}

/// Both offline requests and builds without HTTPS verify the same local sources. An offline
/// miss is transient so a later online request can complete it.
fn local_only(
    root: &Path,
    cargo: &mut CargoCache,
    env: &FetchEnv<'_>,
    unit: &Unit<'_>,
    reason: &str,
) -> Result<fetch_task::Made, CliError> {
    let mut tries = {
        let mut tries = std::vec::Vec::new();
        tries.push(Try { place: STORE_PLACE, miss: Miss::Absent });
        tries
    };
    if held_record(root, unit)? || adopt_local(root, cargo, env, unit, &mut tries)? {
        return Ok(fetch_task::Made::Held { out: fetch_task::source(unit), down: 0 });
    }
    let mut message = String::new();
    _ = core::fmt::Write::write_fmt(
        &mut message,
        format_args!("{}{}", &local::Tried { unit, tries: tries.as_slice() }, reason),
    );
    Ok(fetch_task::Made::Failed { message, lasting: false })
}

/// The record file's name at `key`: its 64 hex digits.
pub(crate) fn key_hex(key: &ContentId) -> [u8; 64] {
    let mut name = [0u8; 64];
    const_hex::encode_to_slice(key.0, &mut name).expect("32 bytes take 64 hex digits");
    name
}

/// The path of the record at `key` in the sources store ([`sources_dir`]): its 64 hex digits.
fn record_path(key: &ContentId) -> PathBuf {
    let hex = key_hex(key);
    PathBuf::from(core::str::from_utf8(&hex).expect("hex digits are ASCII"))
}

/// Whether the sources store `root` ([`sources_dir`]) holds `unit`'s record whole: read and
/// checked against its BLAKE3. One that fails the check is removed (it is made again).
fn held_record(root: &Path, unit: &Unit<'_>) -> Result<bool, CliError> {
    let path = root.join(record_path(&unit.key()));
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(CliError::Fs(error)),
    };
    if PackView::open_source(&unit.source(), &bytes).is_ok() {
        return Ok(true);
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CliError::Fs(error)),
    }
}

/// `record` published at `path` (a record's, [`record_path`]), as every source record is,
/// whichever place its bytes came from: whole bytes under a unique temporary name, renamed onto
/// the key (`Dir::publish`), so a reader never sees a part; unsynced (a lost record is made
/// again from its place).
fn write_record(root: &Path, path: &Path, record: &[u8]) -> io::Result<()> {
    let mut stage = tempfile::NamedTempFile::new_in(root)?;
    stage.write_all(record)?;
    stage.persist(root.join(path)).map_err(|error| error.error)?;
    Ok(())
}

/// The first place of fetch.md's order, as a finding names it.
const STORE_PLACE: &str = "blaze's sources store";

/// The folder of cargo's home opened as a second tree, and the folder in it listed: together
/// `local::CARGO_CACHE`. The listing is asked of the parent so that a cargo home without a
/// cache is a miss named "absent", not an error.
const CARGO_REGISTRY: &str = "registry";
const CARGO_CACHE_IN_REGISTRY: &str = "cache";

/// Cargo's local crate cache on this machine: `<cargo home>/registry/cache` for `.crate` archives
/// (D78; fetch.md, "Where bytes come from", place 2). It is looked at once a command, lazily on the
/// first missing unit, through the effect layer's second tree (`Fs::home`), never `std::fs`.
/// Nothing is believed of the place: only a `.crate`'s SHA-256.
pub(crate) struct CargoCache {
    looked: Option<Looked>,
}

impl CargoCache {
    pub(crate) fn new() -> CargoCache {
        CargoCache { looked: None }
    }
}

/// What looking at cargo's crate cache found.
enum Looked {
    /// No archive can come from it: the one place a finding names, and why (no cargo home, the
    /// home not opened, no cache, or no crates.io folder in it).
    Closed { shown: String, miss: Miss },
    /// The cache's parent folder, read only, and crates.io's folders in the cache
    /// (`local::crates_io_folder`), sorted by the names' bytes so every machine tries them in one
    /// order: each as the person knows it (`<cargo home>/registry/cache/<folder>`) with where its
    /// own name starts.
    Open { registry: PathBuf, folders: std::vec::Vec<(String, usize)> },
}

impl CargoCache {
    /// What the crate cache holds, looked at on the first crate miss of the command.
    fn looked(&mut self, env: &FetchEnv<'_>) -> Result<&Looked, CliError> {
        Ok(match &mut self.looked {
            Some(looked) => &*looked,
            none => &*none.insert(Looked::open(env)?),
        })
    }
}

impl Looked {
    fn open(env: &FetchEnv<'_>) -> Result<Looked, CliError> {
        // Kept for the command (the `CargoCache` is the lock's): on the process's heap.
        let mut shown = String::new();
        let Some(home) = env.cargo_home else {
            shown.push_str("cargo's archive cache (neither CARGO_HOME nor HOME is set)");
            return Ok(Looked::Closed { shown, miss: Miss::Absent });
        };
        _ = core::fmt::Write::write_fmt(
            &mut shown,
            format_args!("{}/{}", home.trim_end_matches('/'), local::CARGO_CACHE),
        );
        let said = |shown: &mut String, error: &dyn core::fmt::Display| {
            core::fmt::Write::write_fmt(shown, format_args!(" ({error})"))
                .map_err(|_| CliError::Text { what: "a place's words could not be written" })
        };
        let registry = Path::new(home).join(CARGO_REGISTRY);
        let entries = match std::fs::read_dir(registry.join(CARGO_CACHE_IN_REGISTRY)) {
            Ok(entries) => entries,
            Err(error) => {
                said(&mut shown, &error)?;
                return Ok(Looked::Closed {
                    shown,
                    miss: if error.kind() == io::ErrorKind::NotFound {
                        Miss::Absent
                    } else {
                        Miss::Unreadable
                    },
                });
            }
        };
        let mut folders = { std::vec::Vec::new() };
        // In the listing's order: sorted by the names' bytes (`Dir::entries`).
        let mut names = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                entry.file_type().ok().filter(|kind| kind.is_dir())?;
                entry.file_name().into_string().ok()
            })
            .filter(|name| local::crates_io_folder(name))
            .collect::<std::vec::Vec<_>>();
        names.sort_unstable();
        for name in names {
            let mut place = String::new();
            _ = core::fmt::Write::write_fmt(&mut place, format_args!("{}/", shown.as_str()));
            let at = place.as_str().len();
            place.push_str(&name);
            {
                folders.push((place, at));
            }
        }
        if folders.is_empty() {
            shown.push_str(" (no crates.io folder in it)");
            return Ok(Looked::Closed { shown, miss: Miss::Absent });
        }
        Ok(Looked::Open { registry, folders })
    }
}

/// The second place of fetch.md's order for `unit`, after the sources store lacked it:
/// - for a registry crate, its archive in `<cargo home>/registry/cache`, adopted only when its
///   SHA-256 is the lock's (`local::adopt`, D78);
/// - a git commit is fetched with the `git` CLI, never adopted.
///
/// The record is written at the unit's key exactly as the network path's record is
/// ([`write_record`]): the same bytes at the same key, so no reader can tell which place gave
/// them. `true` when adopted; else every place tried, and what it gave, is pushed on `tries` for
/// the finding. Nothing is adopted without the pin, and nothing refused is passed over in silence.
fn adopt_local<'c>(
    root: &Path,
    cargo: &'c mut CargoCache,
    env: &FetchEnv<'_>,
    unit: &Unit<'_>,
    tries: &mut std::vec::Vec<Try<'c>>,
) -> Result<bool, CliError> {
    match unit {
        Unit::Crate { .. } => adopt_local_crate(root, cargo, env, unit, tries),
        Unit::Git { .. } => Ok(false),
    }
}

fn adopt_local_crate<'c>(
    root: &Path,
    cargo: &'c mut CargoCache,
    env: &FetchEnv<'_>,
    unit: &Unit<'_>,
    tries: &mut std::vec::Vec<Try<'c>>,
) -> Result<bool, CliError> {
    let looked: &'c Looked = cargo.looked(env)?;
    let (registry, folders) = match looked {
        Looked::Closed { shown, miss } => {
            {
                tries.push(Try { place: shown.as_str(), miss: miss.clone() })
            };
            return Ok(false);
        }
        Looked::Open { registry, folders } => (registry, folders),
    };
    let archive = match local::archive_name(unit) {
        Ok(archive) => archive,
        Err(refused) => {
            {
                tries.push(Try { place: local::CARGO_CACHE, miss: Miss::Refused(refused) })
            };
            return Ok(false);
        }
    };
    let archive = Path::new(archive.as_str());
    let cache = Path::new(CARGO_CACHE_IN_REGISTRY);
    for (shown, at) in folders.iter() {
        let place = shown.as_str();
        let folder = place
            .get(*at..)
            .ok_or_else(|| CliError::Text { what: "invalid registry cache folder offset" })?;
        let path = registry.join(cache).join(folder).join(archive);
        let len = match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) | Err(_) => {
                {
                    tries.push(Try { place, miss: Miss::Absent })
                };
                continue;
            }
        };
        let Ok(len) = usize::try_from(len) else {
            {
                tries.push(Try { place, miss: Miss::Unreadable })
            };
            continue;
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) if bytes.len() == len => bytes,
            _ => {
                {
                    tries.push(Try { place, miss: Miss::Unreadable })
                };
                continue;
            }
        };
        match local::adopt(unit, &bytes, &blaze_fetch::fetch::Limits::REAL.unpack) {
            Ok((record, _)) => {
                write_record(root, &record_path(&unit.key()), record.as_slice())
                    .map_err(CliError::Fs)?;
                return Ok(true);
            }
            Err(refused) => tries.push(Try { place, miss: Miss::Refused(refused) }),
        }
    }
    Ok(false)
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;

#[cfg(test)]
thread_local! {
    /// A test's network: `false` and the HTTPS client is not made (`net::client`), so a unit no
    /// place on the machine holds fails as with no network, deterministically and with no
    /// socket opened (only ever in this crate's tests).
    pub(crate) static NETWORK: core::cell::Cell<bool> = const { core::cell::Cell::new(true) };
}

#[cfg(feature = "fetch")]
mod net {
    //! The machine and its IO: HTTPS requests and git fetches on their own threads (`ureq`, the
    //! `git` CLI), their answers over one channel; the records' files; the command's clock.

    use std::collections::HashMap;
    use std::{
        path::Path,
        process,
        time::{Duration, Instant},
    };

    use crate::reserve::{Done, Next, Reserve, Step as Reserving, Tag};
    use blaze_core::FileName;
    use blaze_drive::fetch_task;
    use blaze_drive::{Kind as TaskKind, Name};
    use blaze_fetch::fetch::{Ask, Outcome};
    use blaze_fetch::plan::Unit;
    use blaze_fetch::{
        FetchIo, Limits, Machine, Method, NetFailure, Reply, Reserved, StoreFailure, Woke,
    };
    use blaze_ids::ContentId;
    use std::sync::{Arc, mpsc};

    use blaze_fetch::local::{Miss, Tried, Try};

    use super::{
        CargoCache, FetchEnv, STORE_PLACE, adopt_local, held_record, record_path, write_record,
    };
    use crate::CliError;

    const USER_AGENT: &str = concat!("blaze/", env!("CARGO_PKG_VERSION"));
    /// How long one step waits when no deadline is due: the machine's own bound.
    const STEP_MOST_NS: u64 = 1_000_000_000;
    /// Steps without any unit settling past which the current unit is considered hung (rule 18):
    /// the machine's requests each end by their deadline (`Limits::REAL.ask_ns`, each tried once,
    /// D172), so a unit settles within that many seconds' steps: the advert's and the pack's for
    /// a git unit, a resized ask past `most` at most twice.
    pub(super) const STEPS_MOST: u64 = 4 * 120;

    /// Why no request can be made: only a test turns the network off (`NETWORK`).
    #[derive(Clone, Debug)] // clone: an error's words, once a unit that needed them
    #[cfg_attr(not(test), expect(dead_code, reason = "only tests turn the network off"))]
    pub(super) enum Untrusted {
        NoNetwork,
    }

    impl core::fmt::Display for Untrusted {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self {
                Untrusted::NoNetwork => f.write_str("no network in this test (fetch.rs `NETWORK`)"),
            }
        }
    }

    /// Why the LAN peer race is off for the rest of the command: decided once, at the first
    /// that happens, and reported (the span's event, and the words of every unit that fails
    /// after it, [`Net::peer_off`]). The race is an optimisation beside the registry, which
    /// stays the source of every unit, so going on without it is the design, never a fallback
    /// to a second way of getting the same unit (blaze-cli take.rs `PeerUse`, the same rule).
    #[derive(Clone, Debug)]
    pub(super) enum PeerOff {}

    impl core::fmt::Display for PeerOff {
        fn fmt(&self, _: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match *self {}
        }
    }

    /// The machine and its IO, made at the command's first `Fetch` task.
    pub(super) struct Net<'f> {
        machine: Machine<'f>,
        io: Io,
    }

    impl<'f> Net<'f> {
        /// The machine over the lock's plan, wanting nothing yet: a unit is wanted when the
        /// graph reaches it ([`Lockfile::want_ahead`]) or its task asks ([`Net::outcome`]), so
        /// a lock entry nothing reaches is never looked up or fetched.
        pub(super) fn new(units: Arc<[Unit<'f>]>, env: &FetchEnv<'_>) -> Net<'f> {
            #[cfg_attr(not(test), allow(unused_mut))]
            let mut lan = env.lan_peer;
            #[cfg(test)]
            if !super::NETWORK.get() {
                lan.enabled = false;
            }
            let mut limits = Limits::REAL;
            limits.peer_race = lan.enabled;
            let machine = Machine::wanting(units, limits);
            let (to, answers) = mpsc::channel::<FetchEvent>();
            // The sources store beneath the home (`sources_native`). Empty with no home: then
            // every reservation fails as the store's, though `run` has stopped the command
            // first (`sources_dir` refuses no home).
            let mut sources = std::string::String::new();
            if let Some(home_root) = env.home_root() {
                sources = home_root
                    .store_dir()
                    .join(blaze_paths::home::names::SOURCES)
                    .to_string_lossy()
                    .into_owned();
            }
            Net {
                machine,
                io: Io {
                    started: Instant::now(),
                    agent: None,
                    untrusted: None,
                    to,
                    answers,
                    last: None,
                    kept: HashMap::new(),
                    disk: None,
                    sources,
                    tried: HashMap::new(),
                    peer_off: None,
                },
            }
        }

        /// Why the LAN peer race was turned off in this command, once it was ([`PeerOff`]).
        pub(super) fn peer_off(&self) -> Option<&PeerOff> {
            self.io.peer_off.as_ref()
        }

        /// Wants unit `at` (nothing done when it is wanted already).
        pub(super) fn want(&mut self, at: u32) {
            self.machine.want(at);
        }

        /// The places on this machine tried for unit `at` before the network, and what each gave
        /// (`local::Tried`'s words), when its `lookup` found none that held it.
        pub(super) fn tried(&self, at: u32) -> Option<&str> {
            self.io.tried.get(&at).map(|words| words.as_str())
        }

        /// Structured, secret-free 401 diagnostic for unit `at` when its request returned HTTP 401.
        pub(super) fn unauthorized(&self, at: u32) -> Option<&blaze_fetch::auth::UnauthorizedInfo> {
            self.machine.unauthorized(at)
        }

        /// Steps the machine until unit `at` has its outcome; `Err` with the words when HTTPS
        /// could not be set up and the unit needs a request (every such unit after the first).
        #[expect(
            clippy::too_many_arguments,
            reason = "the task's handles: each one the machine's IO needs"
        )]
        pub(super) fn outcome(
            &mut self,
            root: &Path,
            cargo: &mut CargoCache,
            env: &FetchEnv<'_>,
            units: &[Unit<'f>],
            index: &[(ContentId, u32)],
            at: u32,
        ) -> Result<Result<Outcome, Untrusted>, CliError> {
            self.machine.want(at);
            let mut scope = Scope {
                io: &mut self.io,
                root,
                cargo,
                env,
                units,
                index,
                failed: None,
                #[cfg(test)]
                refused_registry: None,
            };
            let mut budget = StepBudget::new(&self.machine, STEPS_MOST);
            loop {
                if !matches!(self.machine.outcome(at), Outcome::Pending) {
                    return Ok(Ok(self.machine.outcome(at).clone()));
                }
                if let Some(untrusted) = &scope.io.untrusted {
                    return Ok(Err(untrusted.clone()));
                }
                budget.check(&self.machine, at)?;
                blaze_fetch::drive::step(&mut self.machine, &mut scope, STEP_MOST_NS);
                budget.after_step(&self.machine);
                match scope.failed {
                    Some(error) => return Err(error),
                    None => scope.failed = None,
                }
            }
        }
    }

    /// Per-unit / forward-progress step bound for driving [`Machine`] (rule 18).
    ///
    /// Progress is tracked by [`Machine::settled`]: every time any unit transitions to a terminal
    /// outcome, `stalled_steps` resets to zero. A large workspace fetching hundreds or thousands
    /// of units therefore never exhausts a single-unit budget across unrelated units, while a
    /// genuinely stuck unit that fails to advance fails loudly naming the stuck unit.
    pub(super) struct StepBudget {
        stalled_steps: u64,
        last_settled: u64,
        limit: u64,
    }

    impl StepBudget {
        pub(super) fn new(machine: &Machine<'_>, limit: u64) -> Self {
            Self { stalled_steps: 0, last_settled: machine.settled(), limit }
        }

        pub(super) fn check(&self, machine: &Machine<'_>, at: u32) -> Result<(), CliError> {
            if self.stalled_steps >= self.limit {
                let mut unit = String::new();
                _ = core::fmt::Write::write_fmt(&mut unit, format_args!("{}", machine.unit(at)));
                return Err(CliError::FetchStalled { unit, steps: self.stalled_steps });
            }
            Ok(())
        }

        pub(super) fn after_step(&mut self, machine: &Machine<'_>) {
            let now_settled = machine.settled();
            if now_settled > self.last_settled {
                self.last_settled = now_settled;
                self.stalled_steps = 0;
            } else {
                self.stalled_steps += 1;
            }
        }
    }

    /// Drives `machine` over `io` until unit `at` settles using [`StepBudget`] (rule 18).
    #[cfg(test)]
    pub(super) fn settle_unit<I: FetchIo + ?Sized>(
        machine: &mut Machine<'_>,
        io: &mut I,
        at: u32,
        wait_most_ns: u64,
        limit: u64,
    ) -> Result<Outcome, CliError> {
        machine.want(at);
        let mut budget = StepBudget::new(machine, limit);
        loop {
            if !matches!(machine.outcome(at), Outcome::Pending) {
                return Ok(machine.outcome(at).clone());
            }
            budget.check(machine, at)?;
            blaze_fetch::drive::step(machine, io, wait_most_ns);
            budget.after_step(machine);
        }
    }

    /// One finished request or git fetch, sent by the thread that ran it.
    enum FetchEvent {
        Answered { key: u64, status: u16, body: std::vec::Vec<u8> },
        Failed { key: u64, failure: NetFailure },
    }

    /// The parts of the IO that outlive a task.
    struct Io {
        started: Instant,
        /// Made at the first request, never when every unit's record stands.
        agent: Option<ureq::Agent>,
        /// Why no request can be made, once that is known.
        untrusted: Option<Untrusted>,
        to: mpsc::Sender<FetchEvent>,
        answers: mpsc::Receiver<FetchEvent>,
        /// The answer the last wait gave: its unit and body.
        last: Option<(u32, std::vec::Vec<u8>)>,
        /// Answers kept for a reservation, by unit, until it is made.
        kept: HashMap<u32, std::vec::Vec<u8>>,
        /// The records' driver for reservations, made at the first.
        disk: Option<std::path::PathBuf>,
        /// The sources store's folder as the machine names it (`<home>/.blaze/sources`).
        sources: std::string::String,
        /// For each unit whose `lookup` found it on no place of this machine: the places tried
        /// and what each gave, in words, for its finding if the network does not give it either.
        tried: HashMap<u32, String>,
        /// Why the LAN peer race is off (it has no driver until it is reimplemented).
        peer_off: Option<PeerOff>,
    }

    impl Io {
        fn agent(&mut self) -> Option<ureq::Agent> {
            if self.agent.is_none() && self.untrusted.is_none() {
                #[cfg(test)]
                if !super::NETWORK.get() {
                    self.untrusted = Some(Untrusted::NoNetwork);
                    return None;
                }
                self.agent = Some(
                    ureq::Agent::config_builder()
                        .https_only(true)
                        .user_agent(USER_AGENT)
                        .build()
                        .into(),
                );
            }
            self.agent.clone()
        }

        fn failed(&self, ask: Ask, failure: NetFailure) {
            let _ = self.to.send(FetchEvent::Failed { key: key_of(ask), failure });
        }
    }

    /// The IO for one task's steps: what the machine's effects need of this task's context.
    struct Scope<'s, 'f> {
        io: &'s mut Io,
        /// The sources store (`sources_dir`), the first place `lookup` tries and where `put`
        /// writes.
        root: &'s Path,
        /// Cargo's archive cache, the second place `lookup` tries.
        cargo: &'s mut CargoCache,
        env: &'s FetchEnv<'s>,
        units: &'s [Unit<'f>],
        index: &'s [(ContentId, u32)],
        /// The first error the store gave that is the tool's, not the unit's.
        failed: Option<CliError>,
        /// The loopback fixture refuses WAN traffic. Deliver the refusal once the real peer
        /// is in flight so a fast registry failure cannot race ahead of UDP discovery.
        #[cfg(test)]
        refused_registry: Option<(Ask, bool)>,
    }

    impl Scope<'_, '_> {
        /// Keeps `error` as the task's first tool error (`failed`), which the step's caller
        /// returns after the step; a later one in the same step is ended by its reason.
        fn keep_first(&mut self, error: CliError) {
            match &self.failed {
                None => self.failed = Some(error),
                Some(_) => drop(error),
            }
        }
    }

    impl FetchIo for Scope<'_, '_> {
        fn now(&self) -> u64 {
            u64::try_from(self.io.started.elapsed().as_nanos()).unwrap_or(u64::MAX)
        }

        /// fetch.md's order of places, each checked against the unit's one key (D78): the sources
        /// store, then cargo's archive (adopted only by the lock's SHA-256), and on a miss of
        /// both the machine's next step, the registry over HTTPS. Not a fallback (rule 3): every
        /// place gives the same bytes at the same key or is refused, and what each gave is kept
        /// for the finding of a unit no place gives.
        fn lookup(&mut self, key: &ContentId) -> bool {
            // By the plan's sorted index: a scan would hash every unit's key at each lookup.
            let (units, index) = (self.units, self.index);
            let Some(at) = fetch_task::unit_of(index, Name::new(TaskKind::Fetch, *key)) else {
                return false;
            };
            let Some(unit) = units.get(usize::try_from(at).unwrap_or(usize::MAX)) else {
                return false;
            };
            match held_record(self.root, unit) {
                Ok(true) => return true,
                Ok(false) => {}
                Err(error) => {
                    self.keep_first(error);
                    return false;
                }
            }
            let mut tries = {
                let mut tries = std::vec::Vec::new();
                tries.push(Try { place: STORE_PLACE, miss: Miss::Absent });
                tries
            };
            match adopt_local(self.root, &mut *self.cargo, self.env, unit, &mut tries) {
                Ok(true) => true,
                Ok(false) => {
                    let mut words = String::new();
                    _ = core::fmt::Write::write_fmt(
                        &mut words,
                        format_args!("{}", &Tried { unit, tries: tries.as_slice() }),
                    );
                    drop(tries);
                    self.io.tried.insert(at, words);
                    false
                }
                Err(error) => {
                    drop(tries);
                    self.keep_first(error);
                    false
                }
            }
        }

        fn put(&mut self, key: &ContentId, record: &[u8]) -> Result<(), StoreFailure> {
            // The machine's `StoreFailure` has no room for the cause: the tool's error is kept
            // as the step's first (`failed`), which its caller returns, and the machine is told Io.
            let path = record_path(key);
            match write_record(self.root, &path, record) {
                Ok(_) => Ok(()),
                Err(error) if matches!(error.raw_os_error(), Some(28) | Some(122)) => {
                    Err(StoreFailure::Full)
                }
                Err(error) => {
                    self.keep_first(CliError::Fs(error));
                    Err(StoreFailure::Io)
                }
            }
        }

        fn send(
            &mut self,
            ask: Ask,
            method: Method,
            url: &str,
            headers: &[(&str, &str)],
            body: &[u8],
            most: u64,
            deadline_ns: u64,
        ) {
            #[cfg(test)]
            if self.env.lan_peer.unicast_target.is_some_and(|target| target.ip().is_loopback()) {
                assert!(
                    self.refused_registry.replace((ask, false)).is_none(),
                    "single-crate loopback fixture"
                );
                return;
            }
            let within = Duration::from_nanos(deadline_ns.saturating_sub(self.now()));
            let Some(agent) = self.io.agent() else { return };
            let url = url.to_owned();
            let headers: std::vec::Vec<(std::string::String, std::string::String)> = headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            let body = body.to_vec();
            let (to, key) = (self.io.to.clone(), key_of(ask));
            std::thread::spawn(move || {
                let event = match http_answer(&agent, method, &url, &headers, &body, most, within) {
                    Ok((status, body)) => FetchEvent::Answered { key, status, body },
                    Err(failure) => FetchEvent::Failed { key, failure },
                };
                let _ = to.send(event);
            });
        }

        fn git(
            &mut self,
            ask: Ask,
            repo: &str,
            commit: blaze_fetch::Oid,
            most: u64,
            _deadline_ns: u64,
        ) {
            #[cfg(test)]
            if !super::NETWORK.get() {
                self.io.failed(ask, NetFailure::Refused);
                return;
            }
            if self.io.sources.is_empty() {
                self.io.failed(ask, NetFailure::Refused);
                return;
            }
            let digest = <sha2::Sha256 as sha2::Digest>::digest(repo.as_bytes());
            let name: std::string::String =
                digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
            let cache = std::path::Path::new(&self.io.sources).join("git").join(name);
            let commit = commit.to_string();
            let (repo, to, key) = (repo.to_owned(), self.io.to.clone(), key_of(ask));
            std::thread::spawn(move || {
                let event = match git_tar(&cache, &repo, &commit, most) {
                    Ok(body) => FetchEvent::Answered { key, status: 200, body },
                    Err(failure) => FetchEvent::Failed { key, failure },
                };
                let _ = to.send(event);
            });
        }

        fn peer_probe(&mut self, _nonce: u64, _hashes: &[[u8; 32]]) {}

        fn send_peer(&mut self, _ask: Ask, _url: &str, _most: u64, _deadline_ns: u64) {}

        fn cancel(&mut self, _ask: Ask) {}

        fn wait(&mut self, until_ns: Option<u64>) -> Woke<'_> {
            self.io.last = None;
            if self.io.untrusted.is_some() {
                return Woke::Other;
            }
            let wait = Duration::from_nanos(
                until_ns.map_or(STEP_MOST_NS, |at| at.saturating_sub(self.now())),
            );
            #[cfg(test)]
            let wait = match self.refused_registry {
                Some((ask, true)) => {
                    self.refused_registry = None;
                    return Woke::Answer { ask, reply: Reply::Failed(NetFailure::Refused) };
                }
                Some((_, false)) => wait.min(Duration::from_secs(5)),
                None => wait,
            };
            match self.io.answers.recv_timeout(wait) {
                Ok(FetchEvent::Answered { key, status, body }) => {
                    let ask = ask_of(key);
                    let (_, body) = self.io.last.insert((ask.unit, body));
                    Woke::Answer { ask, reply: Reply::Body { status, bytes: body.as_slice() } }
                }
                Ok(FetchEvent::Failed { key, failure }) => {
                    Woke::Answer { ask: ask_of(key), reply: Reply::Failed(failure) }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => Woke::Other,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    #[cfg(test)]
                    if let Some((ask, _)) = self.refused_registry.take() {
                        return Woke::Answer { ask, reply: Reply::Failed(NetFailure::Refused) };
                    }
                    Woke::Due
                }
            }
        }

        fn keep(&mut self, unit: u32) {
            if let Some((of, body)) = self.io.last.take() {
                if of == unit {
                    self.io.kept.insert(unit, body);
                }
            }
        }

        fn reserve(
            &mut self,
            unit: u32,
            key: &ContentId,
            room: u64,
            write: &mut dyn FnMut(&[u8], Result<&mut [u8], StoreFailure>) -> Option<u64>,
        ) -> Reserved {
            // Harmless: no body is kept for a local archive's reserve (blaze-fetch drive.rs
            // `Effect::Local`), whose `write` ignores this one and copies the archive's bytes.
            let kept = self.io.kept.remove(&unit);
            let body = kept.as_ref().map_or(&[][..], |bytes| bytes.as_slice());
            let made = match &mut self.io.disk {
                Some(disk) => Ok(disk),
                None if self.io.sources.is_empty() => Err(()),
                none @ None => {
                    let folder = std::path::Path::new(self.io.sources.as_str());
                    match std::fs::create_dir_all(folder) {
                        Ok(()) => Ok(none.insert(folder.to_owned())),
                        Err(_) => Err(()),
                    }
                }
            };
            let Ok(disk) = made else {
                _ = write(body, Err(StoreFailure::Io));
                return Reserved::Abandoned;
            };
            let Some(name) = FileName::new(&hex(key)) else {
                _ = write(body, Err(StoreFailure::Io));
                return Reserved::Abandoned;
            };
            let tag = Tag((u64::from(process::id()) << 32) | u64::from(unit));
            let (mut reserve, first) = Reserve::new(name, room, tag);
            let mut done = ask_disk(disk, first);
            let mut pending_mapping = None;
            let mut notify_write_err = false;
            let outcome = loop {
                let Some(answer) = done else {
                    break Reserved::Unkept(StoreFailure::Io);
                };
                match reserve.answer(answer) {
                    Ok(Next::Write(mut mapping)) => match write(body, Ok(mapping.bytes_mut())) {
                        Some(len) => match reserve.finish(mapping, len) {
                            Ok(effect) => done = ask_disk(disk, effect),
                            Err(_) => break Reserved::Unkept(StoreFailure::Io),
                        },
                        None => {
                            pending_mapping = Some(mapping);
                            break Reserved::Abandoned;
                        }
                    },
                    Ok(Next::Ask(effect)) => done = ask_disk(disk, effect),
                    Ok(Next::Stored) => break Reserved::Kept,
                    Ok(Next::Abandoned) => break Reserved::Abandoned,
                    Err(_) => {
                        if reserve.step() == Reserving::Mapping {
                            notify_write_err = true;
                            break Reserved::Abandoned;
                        }
                        break Reserved::Unkept(StoreFailure::Io);
                    }
                }
            };
            // Single cleanup exit (Stage-1-safe until Stage-2 enables `defer` in `blaze-cli`):
            // `Reserve::abandon` returns `None` once `Stored`/`Abandoned`, otherwise drops any held
            // mapping and unlinks the `.part-<tag>` scratch file on every abnormal exit.
            if let Some(effect) = reserve.abandon(pending_mapping) {
                _ = ask_disk(disk, effect);
            }
            if notify_write_err {
                _ = write(body, Err(StoreFailure::Io));
            }
            outcome
        }
    }

    /// One request over `agent`: its status and whole body (at most `most` bytes), within `within`.
    fn http_answer(
        agent: &ureq::Agent,
        method: Method,
        url: &str,
        headers: &[(std::string::String, std::string::String)],
        body: &[u8],
        most: u64,
        within: Duration,
    ) -> Result<(u16, std::vec::Vec<u8>), NetFailure> {
        use std::io::Read as _;
        let answer = match method {
            Method::Get => {
                let mut request = agent
                    .get(url)
                    .config()
                    .timeout_global(Some(within))
                    .http_status_as_error(false)
                    .build();
                for (name, value) in headers {
                    request = request.header(name.as_str(), value.as_str());
                }
                request.call()
            }
            Method::Post => {
                let mut request = agent
                    .post(url)
                    .config()
                    .timeout_global(Some(within))
                    .http_status_as_error(false)
                    .build();
                for (name, value) in headers {
                    request = request.header(name.as_str(), value.as_str());
                }
                request.send(body)
            }
        };
        let mut answer = answer.map_err(|error| ureq_failure(&error))?;
        let status = answer.status().as_u16();
        let mut bytes = std::vec::Vec::new();
        answer.body_mut().with_config().limit(most).reader().read_to_end(&mut bytes).map_err(
            |error| match error.get_ref().and_then(|inner| inner.downcast_ref::<ureq::Error>()) {
                Some(inner) => ureq_failure(inner),
                None => NetFailure::Reset,
            },
        )?;
        Ok((status, bytes))
    }

    /// What a `ureq` error is to the machine: only no connection, a broken one and no answer in
    /// time are transient.
    fn ureq_failure(error: &ureq::Error) -> NetFailure {
        match error {
            ureq::Error::Timeout(_) => NetFailure::Timeout,
            ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => NetFailure::Connect,
            ureq::Error::BodyExceedsLimit(_) => NetFailure::TooBig { said: None },
            ureq::Error::Io(_) => NetFailure::Reset,
            _ => NetFailure::Refused,
        }
    }

    /// The tar of `commit` of `repo` (`git archive`), fetched into the bare repository `cache`
    /// with the `git` CLI (depth 1, once: a commit already there is not fetched again). Its
    /// objects' ids are git's to check.
    fn git_tar(
        cache: &std::path::Path,
        repo: &str,
        commit: &str,
        most: u64,
    ) -> Result<std::vec::Vec<u8>, NetFailure> {
        use std::io::Read as _;
        use std::process::{Command, Stdio};
        let quiet = |command: &mut Command| -> std::io::Result<std::process::ExitStatus> {
            command
                .env_remove("BLAZE_TRACE")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        };
        if !cache.join("HEAD").exists() {
            std::fs::create_dir_all(cache).map_err(|_| NetFailure::Refused)?;
            let made = quiet(Command::new("git").args(["init", "--bare", "-q"]).arg(cache))
                .map_err(|_| NetFailure::Refused)?;
            if !made.success() {
                return Err(NetFailure::Refused);
            }
        }
        let wanted = format!("{commit}^{{commit}}");
        let held = quiet(Command::new("git").arg("--git-dir").arg(cache).args([
            "cat-file",
            "-e",
            wanted.as_str(),
        ]))
        .map_err(|_| NetFailure::Refused)?;
        if !held.success() {
            let fetched = quiet(Command::new("git").arg("--git-dir").arg(cache).args([
                "fetch",
                "--depth",
                "1",
                "--no-tags",
                "-q",
                repo,
                commit,
            ]))
            .map_err(|_| NetFailure::Refused)?;
            if !fetched.success() {
                return Err(NetFailure::Connect);
            }
        }
        // `--git-dir` names the bare cache explicitly (`safe.bareRepository=explicit` refuses `-C`).
        let mut child = Command::new("git")
            .env_remove("BLAZE_TRACE")
            .arg("--git-dir")
            .arg(cache)
            .args(["archive", "--format=tar", commit])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| NetFailure::Refused)?;
        let mut out = std::vec::Vec::new();
        let read = match child.stdout.take() {
            Some(stdout) => stdout.take(most.saturating_add(1)).read_to_end(&mut out).is_ok(),
            None => false,
        };
        let over = u64::try_from(out.len()).unwrap_or(u64::MAX) > most;
        if over {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|_| NetFailure::Refused)?;
        if over {
            return Err(NetFailure::TooBig { said: None });
        }
        if !read || !status.success() {
            return Err(NetFailure::Refused);
        }
        Ok(out)
    }

    fn ask_of(key: u64) -> Ask {
        Ask { unit: (key >> 32) as u32, seq: key as u32 }
    }

    fn key_of(ask: Ask) -> u64 {
        u64::from(ask.unit) << 32 | u64::from(ask.seq)
    }

    /// One effect of a reservation run to its completion on the records' driver; `None` when
    /// the driver stalled or gave none.
    fn ask_disk(disk: &mut std::path::PathBuf, effect: crate::reserve::Effect) -> Option<Done> {
        Some(effect.run(&blaze_cas::storage::StdStorage::new(disk.as_path())))
    }

    fn hex(key: &ContentId) -> std::string::String {
        super::key_hex(key).iter().map(|digit| char::from(*digit)).collect()
    }
}
