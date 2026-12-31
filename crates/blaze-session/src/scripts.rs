//! The `Script` task: one build script's run, one a (script unit, target) (decision D115;
//! docs/plan/design/drive.md, "Build scripts in the command").
//!
//! - NAMED by the `UnitGraph` record: one `Locate::Source` part per build-script unit
//!   ([`parts`]), its subject the unit's package, version, the side of the unit it serves and
//!   its features ([`subject`]), its source that subject over the graph's source (the lock's
//!   pins, the manifests, the target, the ask and the home's module listings, among them
//!   [`MODULE_LISTING`]) and the command's [`MODE`]. Nothing of the machine is in it: the roots a
//!   script sees are `/package`, `/repo/<dir>` (a git dependency, D230) or `/workspace/<dir>`
//!   (D96).
//! - READS: the `UnitGraph` record (its graph); the `Script` record of each script whose
//!   `links` metadata it is given (`DEP_<LINKS>_*`: the links graph) AND of every script
//!   upstream of those (their `links_inputs` closure: a producer may forward an upstream
//!   script's path, brief S1b), each listed in the record's reads with the out it had, so an
//!   equal output moves no reader and another output reruns it. A path in a value is served
//!   through the producers' views (`script_unit::outputs_viewing`, blaze-build-script
//!   `dep_paths`): under a producer's `OUT_DIR` its record's files, under its served tree that
//!   tree at `/deps/<links>`; a machine path is refused by name. The engine records a member's
//!   own and mounted workspace reads as checkout cells; a request that planned no such cells
//!   ([`CheckoutReads::Hole`]) treats them as holes.
//! - OUT: the outputs record (`blaze_build_script::Outputs::encode`: the `cargo:` lines in
//!   order and `OUT_DIR`'s files), its digest the out. Its readers (the unit's `CrateScope`)
//!   read it as a read (decision D115 (B)).
//! - RUNS on the pool, in its worker's task frame ([`pooled`]): the graph decoded there from
//!   the record's bytes, the package's files served from its fetched record or the member's
//!   folder, the run `script_unit::outputs` (wasm, or the D112 native runner where
//!   `native_unit::placed` says so: one choice point, before anything runs). The run's limits
//!   (fuel, memory, `OUT_DIR` size; the native runner's deadline) end it; an expiry is the
//!   run's own typed error, a finding by the script's name.
//! - SETTING: made once a command, at the first `Script` task, from what `main` read at the
//!   edge (rule 75: the home, the SDK folder): the facts table, the spawn setting
//!   (`fact_pins::command_spawn_setting`) and the native setting
//!   (`native_setting::command_native_setting`). A missing home, shelf or SDK is a typed error
//!   naming the path: the scripts that need it fail by name (a native one), or every script
//!   does (the runtime, the spawn setting); none is run without it, none is skipped.
//!
//! [`command_parts`] binds native runs to the macOS SDK version, build and tree content.
//! Its installation folder stays out of the source key.
//!
//! Owed (said in the closing note's words of each refusal): the setting's other machine facts
//! (the OS pins) become a fact the record reads when the drive takes command
//! facts (`Ask::facts`, DRIVER runner 17); a checkout file read becomes a read when
//! `key::content_of` exists; `cargo:warning` lines are not printed yet.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use blaze_build_script::key::CMode;
use blaze_build_script::native::Runner;
use blaze_build_script::outputs::OutputsRef;
use blaze_build_script::probe::Row;
use blaze_build_script::toolchain::Mode;
use blaze_drive::{Input, Kind, Name, Task, Want};
use blaze_ids::ContentId;
use blaze_manifest::lock::{Lock, LockId, LockSource};
use blaze_proc_macro::native_unit::{NativeSetting, placed};
use blaze_proc_macro::script::ScriptRuntime;
use blaze_proc_macro::script_sandbox::{RealRoot, ScriptRoot, Tree, dir_tree, fetched_tree};
use blaze_proc_macro::script_unit::{self, Setting, links_closure};
use blaze_proc_macro::spawn_route::SpawnSetting;
use blaze_unit_graph::{CfgAtom, Records, StoreSources, Unit, UnitGraph, UnitId, UnitKind};
use blaze_world::Side;
use elsa::FrozenVec;

use crate::CliError;
use crate::engine_script_reads::{self as reads, NoCell, READS_CAP, Subject};
use crate::fetch::FetchEnv;
use crate::store::Store;
use crate::work::Record;

#[cfg(test)]
#[path = "scripts_tests.rs"]
mod tests;
const SOURCE_DOMAIN: &str = "blaze-cli script unit source 2";
/// The out: the outputs record's bytes ("1": `bzbsout4`, blaze-build-script's form).
const OUT_DOMAIN: &str = "blaze-cli script outputs out 1";
/// The rule a refusal of this task names.
pub(crate) const RULE: &str = "scripts.rs (D115)";

/// How a `Script` record's run was made: its payload's first byte, a field of the record's own
/// bytes (decision D71 as ruled for D115: the store's sharing seam keeps a natively run
/// record, and so every record that reads it, off the public namespace).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub(crate) enum RanAs {
    /// Through the D112/D175 native runner: the host binary ran confined.
    Native = 2,
}

impl RanAs {
    pub(crate) const fn wire_byte(self) -> u8 {
        match self {
            Self::Native => 2,
        }
    }

    /// How a script placed on `runner` runs: the one map from D112's choice point.
    pub(crate) fn of(runner: &Runner) -> RanAs {
        match runner {
            Runner::Native { .. } => RanAs::Native,
        }
    }
}

/// Whether the run of a crate's build script may be shared (ruling D115 sharing (i)): a native
/// run is never shared on the public namespace, so its record — and by the store's public-reads
/// rule every record reading it — stays this machine's (D112's "local records only").
pub(crate) fn run_is_public(_crate_public: bool, ran_as: RanAs) -> bool {
    match ran_as {
        RanAs::Native => false,
    }
}

/// How the run of build-script unit `script` is placed: D112 / D175 zero-Wasm choice point,
/// made before anything runs; the same function the job asks (`job`), so the key and the run agree.
pub(crate) fn placement(
    home_root: Option<crate::store::HomeRoot<'_>>,
    graph: &UnitGraph,
    script: UnitId,
) -> RanAs {
    match home_root {
        Some(home_root) => {
            let store = home_root.store_dir();
            RanAs::of(&blaze_proc_macro::native_unit::placed_in_store(
                &store,
                graph,
                script,
                MODE,
                crate::graph::TRIPLE,
            ))
        }
        None => RanAs::of(&placed(graph, script, MODE)),
    }
}

/// A `Script` record's payload split into how it ran and its outputs record (`bzbsout`, read
/// in place with `OutputsRef::open`). `None`: not a `Script` payload (empty, legacy wasm tag
/// byte `1`, or another first byte), so stale wasm script records cleanly recompute.
pub(crate) fn payload_parts(payload: &[u8]) -> Option<(RanAs, &[u8])> {
    let (&first, record) = payload.split_first()?;
    (first == RanAs::Native.wire_byte()).then_some((RanAs::Native, record))
}

/// The stored files of `outputs` as this command reads them: from the canonical home root's
/// file area (`<home_root>/build-script/files/<sha256 hex>`, honoring `BLAZE_HOME` over `HOME`),
/// each read on its first ask ([`blaze_world::StoredFiles`]); no home root, no area (each ask
/// refused).
pub(crate) fn file_area(
    home_root: Option<crate::store::HomeRoot<'_>>,
    outputs: &OutputsRef<'_>,
) -> blaze_world::StoredFiles {
    let folder =
        home_root.map(|root| root.store_dir().join(blaze_build_script::outputs::FILE_AREA));
    blaze_world::StoredFiles::new(folder, outputs.stored().map(|file| *file.sha256))
}

/// The build-script module store's folder under blaze's folder in the home (`<home>/.blaze`):
/// `build-script/modules/<key>/{identity,module.wasm,wasm-sha256}`, filled by the bootstrap
/// builder (`toolrun.sh proc_macro_modules`, build-script mode). Its listing is a
/// `HomeListing` row read with the layout (main.rs), so it is in the units' source, the
/// graph's source and every `Script` part's: a module that comes or goes asks again.
pub(crate) const MODULE_LISTING: &str = "build-script/modules";

/// The store `script_unit::Setting::store` names: `<home>/.blaze` (its `build-script/`).
#[cfg(test)]
pub(crate) const STORE_UNDER_HOME: &str = blaze_paths::home::ROOT;

/// What every command asks of a script today: `check`'s placement and C mode (C requests kept,
/// nothing compiled; `NATIVE_EVERY_MODE` native). `run` and `build` take the same records
/// until the command links C: then the mode joins [`subject`] (rule 21), and a deferred record
/// is never what a build takes (`CMode::Deferred`'s contract).
pub(crate) const MODE: Mode = Mode::Check;
const C_MODE: CMode = CMode::Deferred;

/// The native work folder's command name (`<home>/.blaze/native-work/<this>`).
const NATIVE_WORK: &str = "blaze";

#[cfg(test)]
const MACRO_TARGET: &str = "wasm32-wasip1";

/// The subject of the run of build-script unit `script` for `side`: the one function,
/// `blaze_world::script_subject`, over the unit it serves (package, version, features) and the
/// world's side, never `for_host` (ruling D115 (2)). `None`: no build-script unit, or one that
/// serves no unit.
pub(crate) fn subject(graph: &UnitGraph, script: UnitId, side: Side) -> Option<ContentId> {
    let unit = graph.units.get(script.index())?;
    if unit.kind != UnitKind::BuildScript {
        return None;
    }
    let serves = graph.units.get(script_unit::served(graph, script)?.index())?;
    {
        let mut features = std::vec::Vec::with_capacity(serves.features.len());
        features.extend(serves.features.iter().map(|f| f.as_str()));
        Some(blaze_world::script_subject(
            serves.name.as_str(),
            serves.version.as_str(),
            side,
            features.as_slice(),
        ))
    }
}

/// The `Script` name of the run of build-script unit `script` for `side`.
pub(crate) fn name_of(graph: &UnitGraph, script: UnitId, side: Side) -> Option<Name> {
    subject(graph, script, side).map(|subject| Name::new(Kind::Script, subject))
}

/// Platform-neutral target C library sysroot identity hashed into a native `Script` task's
/// source key (Rule 21): never a host folder path (Rule 25).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeSysrootId {
    /// macOS SDK version + build identity (`blaze-apple-sdk`).
    Macos(blaze_apple_sdk::SdkId),
    /// Linux host sysroot content SHA-256 (all granted headers, libraries, GCC runtime,
    /// external symlinks, and NixOS link inputs).
    LinuxHost([u8; 32]),
    /// Verified pinned sysroot content SHA-256 (`Sysroot::Pinned`).
    Pinned([u8; 32]),
}

/// Target C library sysroot model selected strictly from `(host, target)`:
/// - host builds (`target == host`) follow `pins/clang.json` (`host_sysroot(host)`),
/// - cross-target builds (`target != host`) ALWAYS require `Sysroot::Pinned` for `target`
///   so a cross-compiled build script can never silently compile against the host's `/usr`
///   headers or macOS SDK (Rule 3, Rule 21).
enum TargetSysrootKind<'t> {
    Host(blaze_build_script::toolchain::Sysroot),
    CrossPinned(&'t str),
}

fn target_sysroot_kind<'h, 't>(
    host: &'h str,
    target: &'t str,
) -> Result<TargetSysrootKind<'t>, blaze_build_script::toolchain::PinError<'h>> {
    if target == host {
        blaze_proc_macro::native_setting::host_sysroot(host).map(TargetSysrootKind::Host)
    } else {
        Ok(TargetSysrootKind::CrossPinned(target))
    }
}

/// Resolves the pinned cross-sysroot SHA-256 for `target`, auto-fetching Blaze's pinned
/// sysroot archive first when `env.target_sysroot_env` is unset and `pins/clang.json` pins a URL.
fn cross_pinned_sysroot_sha256(env: &FetchEnv<'_>, target: &str) -> Option<[u8; 32]> {
    if let Some(home) = env.home.filter(|home| {
        env.target_sysroot_env.map_or(true, |v| v.trim_end_matches('/').is_empty())
            && blaze_proc_macro::clang_shelf::resolve_cross_sysroot_paths(home, target).is_ok()
    }) {
        if let Err(err) = blaze_proc_macro::clang_shelf::ensure_cross_sysroot(
            blaze_proc_macro::clang_shelf::EnsureCrossSysrootOpts {
                home,
                target,
                mode: env.shelf_mode,
            },
            None,
        ) {
            drop(err);
        }
    }
    match blaze_proc_macro::native_setting::resolve_verified_pinned_sysroot(
        target,
        env.target_sysroot_env,
        env.home,
    ) {
        Ok((_, observed_sha256, _)) => Some(observed_sha256),
        Err(err) => {
            drop(err);
            None
        }
    }
}

/// The identity of the command's target C library sysroot (macOS `SdkId`, Linux host sysroot
/// content SHA-256, or pinned sysroot SHA-256, never its folder), selected strictly by
/// `(crate::graph::TRIPLE, env.target)` so keying matches `open_native_run` on both host and
/// cross-target builds (Rule 21); `None` when the command has none, and then a native run fails
/// naming why ([`run`]).
pub(crate) fn sdk_identity(env: &FetchEnv<'_>) -> Option<NativeSysrootId> {
    sdk_identity_for(env, crate::graph::TRIPLE, env.target.as_str())
}

fn sdk_identity_for(env: &FetchEnv<'_>, host: &str, target: &str) -> Option<NativeSysrootId> {
    match target_sysroot_kind(host, target) {
        Ok(TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::MacosSdk)) => {
            env.sdk.ok().map(|sdk| NativeSysrootId::Macos(sdk.identity()))
        }
        Ok(TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::LinuxHost)) => {
            env.linux_sysroot.ok().flatten().map(|linux| NativeSysrootId::LinuxHost(linux.id))
        }
        Ok(TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::Pinned { sha256 })) => {
            Some(NativeSysrootId::Pinned(sha256))
        }
        Ok(TargetSysrootKind::CrossPinned(cross_target)) => {
            cross_pinned_sysroot_sha256(env, cross_target).map(NativeSysrootId::Pinned)
        }
        Err(_) => None,
    }
}

#[cfg(test)]
fn sdk_identity_for_host(env: &FetchEnv<'_>, host: &str) -> Option<NativeSysrootId> {
    sdk_identity_for(env, host, host)
}

const MAX_SDK_KEY_LEN: usize =
    if blaze_apple_sdk::SdkId::KEY_LEN > 32 { blaze_apple_sdk::SdkId::KEY_LEN } else { 32 };

/// What a run's key holds of the target C library sysroot (rule 21): a native run's compiles and
/// links are made against it, so its identity ([`sdk_identity`]; a marker for none).
fn sdk_bytes(ran_as: RanAs, sdk: Option<NativeSysrootId>) -> ([u8; 1 + MAX_SDK_KEY_LEN], usize) {
    let mut out = [0; 1 + MAX_SDK_KEY_LEN];
    match (ran_as, sdk) {
        (RanAs::Native, None) => (out, 1),
        (RanAs::Native, Some(NativeSysrootId::Macos(id))) => {
            if let Some(tag) = out.first_mut() {
                *tag = 1;
            }
            let key = id.key();
            if let Some(dst) = out.get_mut(1..1 + key.len()) {
                dst.copy_from_slice(&key);
            }
            (out, 1 + key.len())
        }
        (RanAs::Native, Some(NativeSysrootId::LinuxHost(digest))) => {
            if let Some(tag) = out.first_mut() {
                *tag = 2;
            }
            if let Some(dst) = out.get_mut(1..33) {
                dst.copy_from_slice(&digest);
            }
            (out, 33)
        }
        (RanAs::Native, Some(NativeSysrootId::Pinned(digest))) => {
            if let Some(tag) = out.first_mut() {
                *tag = 3;
            }
            if let Some(dst) = out.get_mut(1..33) {
                dst.copy_from_slice(&digest);
            }
            (out, 33)
        }
    }
}

/// Read the Darwin tree once for all native runs, before either planning or reusing them.
pub(crate) fn command_parts(
    keys: impl Iterator<Item = (ContentId, ContentId, RanAs)>,
    env: &FetchEnv<'_>,
    probes: &SharedCommandProbes,
) -> Result<std::vec::Vec<(Name, ContentId)>, CliError> {
    let mut keys = keys.peekable();
    if keys.peek().is_none() {
        return Ok(std::vec::Vec::new());
    }
    let identity = sdk_identity(env);
    if let Some(NativeSysrootId::Macos(id)) = identity {
        let sdk =
            env.sdk.map_err(|why| CliError::Sdk(std::fmt::format(core::format_args!("{why}"))))?;
        let tree = probes.encode_sdk_hex(sdk).map_err(|why| CliError::Sdk(why.detail))?;
        return Ok(darwin_parts(keys, id, tree));
    }
    Ok(parts(keys, identity))
}

fn darwin_parts(
    keys: impl Iterator<Item = (ContentId, ContentId, RanAs)>,
    id: blaze_apple_sdk::SdkId,
    tree: &str,
) -> std::vec::Vec<(Name, ContentId)> {
    let bound = keys.map(|(subject, crate_key, ran_as)| {
        let mut h = blaze_ids::Hasher::new("blaze-cli script crate and Darwin SDK tree 1");
        (subject, h.id(&crate_key).part(tree.as_bytes()).finish(), ran_as)
    });
    parts(bound, Some(NativeSysrootId::Macos(id)))
}

/// The `Script` parts of a world whose crates read the runs `keys` (`Names::script_keys`: each
/// run's subject and its reading crate's world key, named with the crates' `CrateScope` parts),
/// for a command whose target sysroot is `sdk` ([`sdk_identity`]): one a subject, sorted and
/// without repeats (two crates of one subject read one run, and have one crate key: ruling D115 (3)).
pub(crate) fn parts(
    keys: impl Iterator<Item = (ContentId, ContentId, RanAs)>,
    sdk: Option<NativeSysrootId>,
) -> std::vec::Vec<(Name, ContentId)> {
    let mut parts = std::vec::Vec::new();
    // Piece 2c (ruling D115 (5), (c)): no module listing in a run's source. Its module is a
    // read (script_modules.rs); its crate's world key holds the package's identity and its
    // dependencies' (which `links` inputs it has). Its placement is in it too (ruling D115
    // sharing (ii), rule 21): a native run and a wasm run are never one record. A native run's
    // holds the SDK's identity, never its folder (rules 21, 25).
    for (subject, crate_key, ran_as) in keys {
        let mut h = blaze_ids::Hasher::new(SOURCE_DOMAIN);
        h.id(&subject).id(&crate_key).update(&[
            mode_byte(MODE),
            match C_MODE {
                CMode::Deferred => 0,
                CMode::Built => 1,
            },
            ran_as.wire_byte(),
        ]);
        let (bytes, len) = sdk_bytes(ran_as, sdk);
        h.update(&bytes[..len]);
        parts.push((Name::new(Kind::Script, subject), h.finish()));
    }
    parts.sort_unstable_by_key(|(name, _)| name.subject);
    parts.dedup_by_key(|(name, _)| name.subject);
    parts
}

/// The cfg `cfg` (a world row's, sorted, each once) as the atoms a script's environment is made
/// from, in `alloc`, in the same order.
pub(crate) fn side_atoms(cfg: &[(&str, Option<&str>)]) -> std::vec::Vec<CfgAtom> {
    {
        let mut atoms = std::vec::Vec::with_capacity(cfg.len());
        for (name, value) in cfg.iter() {
            atoms.push(match value {
                Some(value) => CfgAtom::pair(name, value),
                None => CfgAtom::flag(name),
            });
        }
        atoms
    }
}

const fn mode_byte(mode: Mode) -> u8 {
    match mode {
        Mode::Check => 1,
        Mode::Build => 2,
        Mode::Run => 3,
    }
}

/// What every `Script` job of the command shares on the pool: `Sync`, made once
/// ([`Scripts::open`]) and held in the request's frame to its end.
pub(crate) struct Shared<'f> {
    runtime: ScriptRuntime,
    /// `<home>/.blaze`.
    store: PathBuf,
    /// The checkout's root, resolved once at the command's edge (engine_script_reads.rs
    /// `Served::at_edge`); a simulated world's member script run is refused naming it.
    checkout: Option<RealRoot>,
    spawn: Arc<SpawnSetting>,
    /// The command resolved no macOS SDK (sdk.rs). A native run's key then holds "no SDK"
    /// ([`sdk_bytes`]), so its refusal is a function of its key: filed as its record, standing
    /// until an SDK resolves, which moves the key. Never a hole, which left tempo's answer
    /// uncertified and every dependent walked again each command (check-g043851: 37 s a no-op).
    no_sdk: bool,
    /// Resolved Linux host sysroot inputs and digest retained for pre-commit revalidation after
    /// native build-script execution and before coordinator publication (Rule 21, Rule 25).
    linux_sysroot: Option<crate::sdk::ResolvedLinuxHost<'f>>,
    /// Canonical 64-hex `ProducerId<Scripts>` digest scoping self-compiled native build-script
    /// modules (`builder blaze-native`, Issue #3075, Rule 21).
    producer_id: &'f str,
    /// Runtime target triple (`--target <TRIPLE>`) passed as `TARGET` for `Side::Target` build
    /// scripts while `Side::Macro` build scripts continue to target `crate::graph::TRIPLE`.
    target: crate::graph::TargetTriple,
    /// The graph record's bytes, decoded again on each worker (its `Alloc` is a task's).
    graph_record: &'f [u8],
}

/// The command's scripts: what the pool shares, and what only the main thread touches (the
/// names world's graph, the fetched sources' records).
pub(crate) struct Scripts<'f> {
    native_table: Option<Result<&'f Arc<std::vec::Vec<Row>>, &'f str>>,
    /// What the pool shares, opened at the first job made ready to run ([`Scripts::shared`]):
    /// a command whose scripts all stand, or whose jobs only ask for inputs, opens none.
    shared: Option<Result<&'f Shared<'f>, &'f str>>,
    /// The graph record's bytes, held in the request's frame for the workers (each run decodes
    /// them again in its own frame, [`run`]).
    graph_record: &'f [u8],
    /// The unit graph decoded into the request's frame.
    graph: &'f UnitGraph,
    /// Lightweight toolchain + script-cfg world when `Names` has not built the full world yet.
    script_world: Option<&'f blaze_world::ScriptWorld<'f>>,
    /// (subject, script unit, side), sorted: each run a crate of the world reads, by the world's
    /// own subject (names.rs `Names::script_runs`): the runs a `Script` part can name.
    by_subject: std::vec::Vec<(ContentId, UnitId, Side)>,
    sources: StoreSources<'f, 'f, SourcesDir<'f>>,
    lock: &'f Lock,
    /// Each checkout path package's lock entry, folder (checkout-relative), and kind (member vs
    /// external), copied into the request's frame.
    members: &'f [blaze_world::CheckoutPath<'f>],
    /// Each fetched package's files as first located ([`files_of`]), sorted by lock id: a
    /// package's manifests are laid out once a command, not once for each job that runs its
    /// script or is served by it as a `links` producer (rule 77).
    files: Vec<(LockId, Files<'f>)>,
    /// Memoized checkout path-package `files_digest` hex strings (in `frame`), sorted by `LockId`,
    /// so `script_deps_digest_with` hashes each path build-dependency at most once per command.
    dep_files: Vec<(LockId, Arc<str>)>,
    /// The shared setups opened ([`Scripts::shared`]): 1 when a job was made ready, else 0.
    setups_opened: u32,
}

/// Why the command's scripts could not be set up: every `Script` task fails with these
/// words (a hole: a fact outside every key, asked again next command).
#[derive(Debug)]
pub(crate) enum SetupError<'f> {
    NoHome,
    NoLock,
    NoMembers,
    Runtime(&'f str),
    /// The graph, toolchain shelf or shared spawn setting could not be opened.
    Setting(&'f str),
    Sources(&'f str),
}

impl core::fmt::Display for SetupError<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SetupError::NoHome => f.write_str("HOME is not set: the build-script module store and the native setting are under it"),
            SetupError::NoLock => f.write_str("no lock was read this command: a build script's package is pinned by it"),
            SetupError::NoMembers => f.write_str("the workspace's members were not matched to the lock this command: a member's script has no folder"),
            SetupError::Runtime(words) => write!(f, "the build-script runtime: {words}"),
            SetupError::Setting(words) => write!(f, "the build scripts' setting: {words}"),
            SetupError::Sources(words) => write!(f, "the fetched sources: {words}"),
        }
    }
}

/// The fetched sources' records, `<home>/.blaze/sources/<hex of the key>`, MAPPED read-only
/// and read in place, as graph.rs `Mapped` does (rule 51): a package's record (a `-sys` crate's
/// is megabytes) is never copied into the request's frame, which holds only the mapping's
/// handle. `StoreSources` opens each record once a command.
struct SourcesDir<'f> {
    /// The sources store's folder as the machine names it (fetch.rs `sources_native`).
    folder: String,
    mappings: &'f FrozenVec<Box<blaze_core::Mapping>>,
}

impl<'f> Records<'f> for SourcesDir<'f> {
    fn record(&mut self, source: &blaze_fetch::SourceId<'_>) -> Option<&'f [u8]> {
        let hex = crate::fetch::key_hex(&source.key());
        let mut path = std::string::String::with_capacity(self.folder.len() + 1 + hex.len());
        path.push_str(&self.folder);
        path.push('/');
        path.extend(hex.iter().map(|digit| char::from(*digit)));
        // A record that cannot be mapped is the package's `NotFetched` (blaze-unit-graph
        // `SourceError`), named by its package and key: the same answer a missing one gets.
        let mapping = blaze_core::Mapping::map_file(std::path::Path::new(&path)).ok()?;
        // Kept for the command: the view over its bytes is read by every later job.
        let mapping = self.mappings.push_get(Box::new(mapping));
        Some(mapping.bytes())
    }
}

/// Bind the archive pin to the entire locally served BLZFPK05 record. The
/// archive checksum in its header alone cannot detect a repacked or edited
/// tree. A different packing also declines the optimization conservatively.
pub(crate) fn audited_source_pack(
    env: &FetchEnv<'_>,
    name: &str,
    version: &str,
    checksum: &str,
) -> bool {
    use blaze_fetch::pack::{FOOTER, PackView};

    let pin = match (name, version) {
        ("crossbeam-deque", "0.8.8") => {
            "ba4de96bb6d56e0137d11457ae5cea333f89748f455e08a3d9b672b3ace9ea33"
        }
        ("crossbeam-epoch", "0.9.21") => {
            "b003e24be89486da0851306ac7a11c920899e9f261ea655bb95e0719238a4659"
        }
        ("zmij", "1.0.23") => "ded3da35397eae5516c5c4361099599d10fc32597d5b7ad5341a58925ec86a54",
        ("encoding_rs", "0.8.44") => {
            "ffa05d1e4a3df0730c41f00ee7a36b48692a27ea54ba44591a19efe9a38b70e1"
        }
        ("rustversion", "1.0.23") => {
            "da9d72d810fb174d98e32750c34d4c9775207cea4c643276b0ec93d002d897a0"
        }
        ("multiversion_no_op", "1.0.0") => {
            "be0947238e2574f531a4fa726c6e75e7f1d3c3055b4ff816c75aa95815efd402"
        }
        _other => return false,
    };
    let Some(home) = env.home_root() else { return false };
    if checksum.len() != 64 {
        return false;
    }
    let Ok(sha256) = const_hex::decode_to_array::<_, 32>(checksum.as_bytes()) else { return false };
    let source = blaze_fetch::SourceId::Crate { name, version, sha256 };
    let key = crate::fetch::key_hex(&source.key());
    let Ok(file) = core::str::from_utf8(&key) else { return false };
    let path = home.store_dir().join(blaze_paths::home::names::SOURCES).join(file);
    let Ok(mapping) = blaze_core::Mapping::map_file(&path) else { return false };
    let bytes = mapping.bytes();
    if pin.len() != FOOTER * 2 {
        return false;
    }
    let Ok(digest) = const_hex::decode_to_array::<_, FOOTER>(pin.as_bytes()) else { return false };
    bytes.ends_with(&digest) && PackView::open_source(&source, bytes).is_ok()
}

/// The library-features records (blaze-world lib_features_record.rs) in the command's store:
/// a hit is read in place and never walks (rule 77); a miss is walked once and put. Each record
/// read or put is kept under the toolchain's root ([`Store::keep_with_toolchain`]): its key is
/// of the toolchain and blaze's build alone, so it lives as long as the toolchain's crates'
/// records, not as long as one checkout's answer.
pub(crate) struct CommandFeatures<'s, 'm> {
    pub(crate) store: &'s mut dyn Store<'m>,
    /// Owned copy of the last record read (`Store::get_into`), so reading an uncommitted
    /// features record never pins its shared arena in `Lent::kept_arenas`.
    pub(crate) held: std::vec::Vec<u8>,
}

impl blaze_world::lib_features_record::FeatureRecords for CommandFeatures<'_, '_> {
    type Error = CliError;

    fn get(&mut self, key: ContentId) -> Result<Option<&[u8]>, CliError> {
        self.held.clear();
        if !self.store.get_into(blaze_drive::Key(key), &mut self.held)? {
            return Ok(None);
        }
        self.store.keep_with_toolchain(blaze_drive::Key(key))?;
        Ok(Some(self.held.as_slice()))
    }

    fn put(&mut self, key: ContentId, bytes: &[u8]) -> Result<(), CliError> {
        self.store.put(blaze_drive::Key(key), bytes)?;
        self.store.keep_with_toolchain(blaze_drive::Key(key))
    }
}

#[derive(Default)]
pub(crate) struct ScriptStorage<'f> {
    strings: FrozenVec<String>,
    bytes: FrozenVec<Vec<u8>>,
    graphs: FrozenVec<Box<blaze_unit_graph::record::Decoded>>,
    listed: FrozenVec<Box<blaze_world::Listed<'f, crate::toolchain::Held>>>,
    worlds: FrozenVec<Box<blaze_world::ScriptWorld<'f>>>,
    world: blaze_world::WorldStorage,
    paths: FrozenVec<Vec<blaze_world::CheckoutPath<'f>>>,
    mappings: FrozenVec<Box<blaze_core::Mapping>>,
    tables: FrozenVec<Box<Arc<Vec<Row>>>>,
    shared: FrozenVec<Box<Shared<'f>>>,
    sdk: crate::sdk::SdkStorage<'f>,
}

#[derive(Default)]
pub(crate) struct ScriptJobBytes {
    strings: FrozenVec<String>,
    bytes: FrozenVec<Vec<u8>>,
}

pub(crate) struct ScriptJobStorage<'j> {
    backing: &'j ScriptJobBytes,
    cfg: FrozenVec<Vec<(&'j str, Option<&'j str>)>>,
    producers: FrozenVec<Vec<Producer<'j>>>,
    pub(crate) features: FrozenVec<Vec<&'j str>>,
}

impl<'j> ScriptJobStorage<'j> {
    pub(crate) fn new(backing: &'j ScriptJobBytes) -> Self {
        Self {
            backing,
            cfg: FrozenVec::new(),
            producers: FrozenVec::new(),
            features: FrozenVec::new(),
        }
    }

    pub(crate) fn text(&self, text: impl Into<String>) -> &'j str {
        self.backing.strings.push_get(text.into())
    }

    pub(crate) fn bytes(&self, bytes: Vec<u8>) -> &'j [u8] {
        self.backing.bytes.push_get(bytes)
    }
}

/// Empty checkout tree for [`blaze_world::script_world`]: toolchain packs never read tree 0.
struct NoCheckout;

impl blaze_world::Tree for NoCheckout {
    fn file(&self, _path: &str) -> Option<&[u8]> {
        None
    }
}

static NO_CHECKOUT: NoCheckout = NoCheckout;

/// Places only checkout path packages for [`blaze_world::open_list`], without touching any
/// fetched registry or git package.
struct MembersOnly<'f> {
    members: &'f [blaze_world::CheckoutPath<'f>],
    lock: &'f Lock,
}

impl<'f> blaze_world::Packages<'f> for MembersOnly<'f> {
    fn place(
        &mut self,
        package: LockId,
    ) -> Result<blaze_world::Place<'f>, blaze_world::WorldError<'f>> {
        match self.members.iter().find(|entry| entry.id == package) {
            Some(blaze_world::CheckoutPath {
                dir, kind: blaze_world::PathKind::Member, ..
            }) => Ok(blaze_world::Place::Checkout { dir }),
            Some(blaze_world::CheckoutPath {
                dir, kind: blaze_world::PathKind::External, ..
            }) => Ok(blaze_world::Place::Path { dir }),
            None => Err(blaze_world::WorldError::PathNotPlaced {
                package: &self.lock.package(package).name,
            }),
        }
    }
}

impl<'f> Scripts<'f> {
    /// The command's scripts, made once at its first `Script` job from an already-made names world.
    pub(crate) fn open(
        env: &FetchEnv<'_>,
        names: &crate::names::NamesWorld<'_>,
        graph_record: &'f [u8],
        lock: Option<&'f Lock>,
        members: Option<&[crate::graph::CheckoutDir]>,
        frame: &'f ScriptStorage<'f>,
    ) -> Result<Scripts<'f>, SetupError<'f>> {
        let by_subject = names.script_runs();
        let graph = Self::decode_graph(graph_record, frame)?;
        Self::finish_open(
            env,
            graph,
            None,
            by_subject,
            graph_record,
            lock,
            members.map(|dirs| Self::checkout_paths(dirs, frame)),
            frame,
        )
    }

    /// Lightweight scripts setup when no `Names` task has built the full world yet: decodes the
    /// unit graph and opens only the toolchain shelf (for native probe answers) and
    /// script-reading crates' `cfg`s, without mapping or laying out any fetched package.
    #[expect(
        clippy::too_many_arguments,
        reason = "lightweight Scripts setup taking graph, lock, members, and frame"
    )]
    pub(crate) fn open_light(
        env: &FetchEnv<'_>,
        names: &crate::names::Names<'f>,
        graph_record: &'f [u8],
        lock: Option<&'f Lock>,
        members: Option<&[crate::graph::CheckoutDir]>,
        frame: &'f ScriptStorage<'f>,
    ) -> Result<Scripts<'f>, SetupError<'f>> {
        let home_root = env.home_root().ok_or(SetupError::NoHome)?;
        let lock_ref: &'f Lock = lock.ok_or(SetupError::NoLock)?;
        let member_slice = Self::checkout_paths(members.ok_or(SetupError::NoMembers)?, frame);
        let graph = Self::decode_graph(graph_record, frame)?;
        let mut shelf = crate::toolchain::HomeShelf::open_ensured(env, home_root).map_err(|e| {
            SetupError::Setting(
                frame.strings.push_get(std::fmt::format(format_args!("toolchain shelf: {e}"))),
            )
        })?;
        let mut packages = MembersOnly { members: member_slice, lock: lock_ref };
        let target = frame.strings.push_get(env.target.as_str().to_owned());
        let listed = blaze_world::open_list(
            &mut shelf,
            env.toolchain,
            target,
            graph,
            lock_ref,
            &mut packages,
            &frame.world,
        )
        .map_err(|e| {
            SetupError::Setting(
                frame.strings.push_get(std::fmt::format(format_args!("script list: {e}"))),
            )
        })?;
        let listed = frame.listed.push_get(Box::new(listed));
        let sw =
            blaze_world::script_world(graph, listed, &NO_CHECKOUT, &frame.world).map_err(|e| {
                SetupError::Setting(
                    frame.strings.push_get(std::fmt::format(format_args!("script world: {e}"))),
                )
            })?;
        let sw = frame.worlds.push_get(Box::new(sw));
        let by_subject = names.script_runs();
        Self::finish_open(
            env,
            graph,
            Some(sw),
            by_subject,
            graph_record,
            lock,
            Some(member_slice),
            frame,
        )
    }

    fn checkout_paths(
        listed: &[crate::graph::CheckoutDir],
        frame: &'f ScriptStorage<'f>,
    ) -> &'f [blaze_world::CheckoutPath<'f>] {
        frame.paths.push_get(
            listed
                .iter()
                .map(|entry| blaze_world::CheckoutPath {
                    id: entry.id,
                    dir: frame.strings.push_get(entry.dir.clone()),
                    kind: entry.kind,
                })
                .collect(),
        )
    }

    fn decode_graph(
        graph_record: &[u8],
        frame: &'f ScriptStorage<'f>,
    ) -> Result<&'f UnitGraph, SetupError<'f>> {
        let decoded = blaze_unit_graph::record::decode(graph_record).map_err(|e| {
            SetupError::Setting(
                frame.strings.push_get(std::fmt::format(format_args!("unit graph decode: {e}"))),
            )
        })?;
        let decoded = frame.graphs.push_get(Box::new(decoded));
        Ok(&decoded.graph)
    }

    #[expect(clippy::too_many_arguments, reason = "shared Scripts constructor")]
    fn finish_open(
        env: &FetchEnv<'_>,
        graph: &'f UnitGraph,
        script_world: Option<&'f blaze_world::ScriptWorld<'f>>,
        by_subject: std::vec::Vec<(ContentId, UnitId, Side)>,
        graph_record: &'f [u8],
        lock: Option<&'f Lock>,
        members: Option<&'f [blaze_world::CheckoutPath<'f>]>,
        frame: &'f ScriptStorage<'f>,
    ) -> Result<Scripts<'f>, SetupError<'f>> {
        if env.home_root().is_none() {
            return Err(SetupError::NoHome);
        }
        let lock: &'f Lock = lock.ok_or(SetupError::NoLock)?;
        let members = members.ok_or(SetupError::NoMembers)?;
        let folder = crate::fetch::sources_native(env).ok_or(SetupError::NoHome)?;
        let dir = SourcesDir { folder, mappings: &frame.mappings };
        let sources = StoreSources::new(lock, dir, blaze_fetch::pack::PackView::open_source_put)
            .map_err(|error| {
                SetupError::Sources(
                    frame.strings.push_get(std::fmt::format(format_args!("{error}"))),
                )
            })?;
        Ok(Scripts {
            native_table: None,
            shared: None,
            graph_record,
            graph,
            script_world,
            by_subject,
            sources,
            lock,
            members,
            files: Vec::new(),
            dep_files: Vec::new(),
            setups_opened: 0,
        })
    }

    /// The shared setups opened this command: 1 once a job was made ready to run, else 0.
    pub(crate) fn setups_opened(&self) -> u32 {
        self.setups_opened
    }

    /// Only native admission needs try-compile facts. Keep the result (including
    /// a refusal) on the coordinator, which owns the mutable record store.
    pub(crate) fn native_table(
        &mut self,
        names: Option<&crate::names::Names<'f>>,
        records: &mut dyn Store<'_>,
        tool: blaze_drive::Tool,
        frame: &'f ScriptStorage<'f>,
    ) -> Result<&'f Arc<std::vec::Vec<Row>>, &'f str> {
        if let Some(table) = self.native_table {
            return table;
        }
        let world = match names.and_then(|names| names.made()).filter(|made| made.has_open_packs())
        {
            Some(made) => made.world(),
            None => &self.script_world.ok_or("missing script world for native probes")?.world,
        };
        let mut features = CommandFeatures { store: records, held: std::vec::Vec::new() };
        // Both native placements used the host table. The old setup also
        // scanned wasm32-wasip1 and immediately discarded that table.
        let table = crate::work::unwinding(|| {
            let rows = blaze_world::script_setting::probe_table(
                world,
                Side::Target,
                crate::graph::TRIPLE,
                tool.0,
                &mut features,
            )
            .map_err(|error| {
                let failure = frame
                    .strings
                    .push_get(std::fmt::format(format_args!("the probe table: {error}")));
                drop(error);
                failure
            })?;
            let held = frame.tables.push_get(Box::new(Arc::new(rows.to_vec())));
            Ok(held)
        })
        .unwrap_or(Err("opening the native script probe table panicked"));
        self.native_table = Some(table);
        table
    }

    /// The runtime and spawn snapshot are shared across jobs. Native probes
    /// open separately after the coordinator admits a binary.
    fn shared(
        &mut self,
        env: &FetchEnv<'_>,
        probes: CommandProbes<'_>,
        scripts_producer: blaze_ids::producer::ProducerId<blaze_ids::producer::Scripts>,
        frame: &'f ScriptStorage<'f>,
    ) -> Result<&'f Shared<'f>, &'f str> {
        if let Some(opened) = self.shared {
            return opened;
        }
        self.setups_opened = self.setups_opened.saturating_add(1);
        let opened = Scripts::open_shared(env, probes, scripts_producer, self.graph_record, frame)
            .map_err(|error| frame.strings.push_get(std::fmt::format(format_args!("{error}"))));
        self.shared = Some(opened);
        opened
    }

    fn open_shared(
        env: &FetchEnv<'_>,
        probes: CommandProbes<'_>,
        scripts_producer: blaze_ids::producer::ProducerId<blaze_ids::producer::Scripts>,
        graph_record: &'f [u8],
        frame: &'f ScriptStorage<'f>,
    ) -> Result<&'f Shared<'f>, SetupError<'f>> {
        let home_root = env.home_root().ok_or(SetupError::NoHome)?;
        let store = home_root.store_dir();
        let fs_root = probes.fs_root().map_err(|error| {
            SetupError::Runtime(frame.strings.push_get((error.detail.as_str()).to_owned()))
        })?;
        let runtime = ScriptRuntime::new(&store, fs_root).map_err(|error| {
            let text = std::format!("{}", &error);
            SetupError::Runtime(frame.strings.push_get((text.as_str()).to_owned()))
        })?;

        // Native runner setup (clang shelf download/verification, jobserver FIFO, fact shim) runs
        // lazily on the worker thread inside `scripts::run` (never synchronously on the coordinator
        // thread during `AdmitPipeline`), and skips the 1.83 GiB clang download for pure-Rust
        // `VerifiedSafe` build scripts (Rule 3, Rule 30, Rule 100).
        let spawn_snapshot = match probes.spawn_setting_snapshot() {
            Ok(spawn) => spawn,
            Err(error) => {
                return Err(SetupError::Setting(
                    frame.strings.push_get(std::fmt::format(format_args!("{error}"))),
                ));
            }
        };
        let spawn = Arc::new(spawn_snapshot);
        let checkout = env.served.owned_root();
        let linux_sysroot = if env.target.is_host() {
            env.linux_sysroot.ok().flatten().map(|linux| linux.within(&frame.sdk))
        } else {
            None
        };
        let no_sdk = sdk_identity(env).is_none();
        let producer_hex = crate::producers::proc_macro_compiler_id(scripts_producer);
        let producer_id = frame.strings.push_get((producer_hex.as_str()).to_owned());
        let shared = frame.shared.push_get(Box::new(Shared {
            runtime,
            store,
            checkout,
            spawn,
            no_sdk,
            linux_sysroot,
            producer_id,
            target: env.target,
            graph_record,
        }));
        Ok(shared)
    }

    /// Revalidates the live Linux host sysroot against the command's pinned digest right before
    /// coordinator-side publication of a native `Script` record (Codex #4730283376, Rule 21/25).
    pub(crate) fn verify_linux_sysroot_unchanged<'a>(
        &self,
        host: &str,
    ) -> Result<(), blaze_proc_macro::native_setting::NativeSettingError<'a>> {
        if let Some(linux) =
            self.shared.and_then(Result::ok).and_then(|shared| shared.linux_sysroot)
        {
            linux.verify_unchanged(host)?;
        }
        Ok(())
    }

    fn unit_of(&self, name: Name) -> Option<(UnitId, Side)> {
        let at =
            self.by_subject.binary_search_by_key(&name.subject, |(subject, _, _)| *subject).ok()?;
        self.by_subject.get(at).map(|row| (row.1, row.2))
    }
}

/// Builds the Linux native build-script setting strictly from the command's already-resolved
/// [`FetchEnv::linux_sysroot`]. When `linux_sysroot` is `Ok(None)` (deferred because the command
/// planned zero `RanAs::Native` build scripts), refuses without touching `/usr/include` or the GCC
/// runtime directory (preventing redundant recursive sysroot hashing).
fn linux_native_setting_for_env<'f>(
    shelf_dir: Option<&str>,
    work_dir: &str,
    linux_sysroot: Result<Option<crate::sdk::ResolvedLinuxHost<'_>>, &str>,
    host: &'f str,
) -> Result<blaze_proc_macro::native_setting::OwnedNativeSetting, String> {
    match linux_sysroot {
        Err(why) => Err(why.to_owned()),
        Ok(Some(resolved)) => {
            let built = match shelf_dir {
                Some(shelf) => blaze_proc_macro::native_setting::native_setting_from_resolved_linux(
                    shelf,
                    resolved.as_setting(),
                    work_dir,
                    host,
                ),
                None => blaze_proc_macro::native_setting::native_setting_from_resolved_linux_no_shelf(
                    resolved.as_setting(),
                    work_dir,
                    host,
                ),
            };
            built.map_err(|error| format!("the native runner's setting (D112): {error}"))
        }
        Ok(None) => Err(
            "the native runner's setting (D112): Linux host sysroot was not resolved for this command (no native build script planned)".to_owned(),
        ),
    }
}

/// Shared handle to the single command-level [`blaze_proc_macro::native_setting::NativeRun`]
/// (pinned clang shelf, resolved macOS SDK / Linux sysroot, placed fact shim, and jobserver fifo).
/// The handle is shared across pool workers and ends the jobserver when the last reference
/// drops (Rule 30).
pub(crate) struct SharedNativeRun {
    shelf: String,
    sdk: String,
    sdk_extra: Option<String>,
    sdk_lib: Option<String>,
    sdk_gcc_lib: Option<String>,
    sdk_dynamic_linker: Option<String>,
    sdk_rpaths_nul: String,
    sdk_extra_reads_nul: String,
    sdk_version: String,
    sysroot: blaze_build_script::toolchain::Sysroot,
    work: String,
    shim: String,
    deadline: core::time::Duration,
    jobs: blaze_proc_macro::jobserver::Jobserver,
    fs_root: PathBuf,
}

impl SharedNativeRun {
    pub(crate) fn setting(&self) -> NativeSetting<'_> {
        NativeSetting {
            shelf: self.shelf.as_str(),
            sdk: self.sdk.as_str(),
            sdk_extra: self.sdk_extra.as_deref(),
            sdk_lib: self.sdk_lib.as_deref(),
            sdk_gcc_lib: self.sdk_gcc_lib.as_deref(),
            sdk_dynamic_linker: self.sdk_dynamic_linker.as_deref(),
            sdk_rpaths: blaze_proc_macro::native_unit::Rpaths::from_nul(
                self.sdk_rpaths_nul.as_str(),
            ),
            sdk_extra_reads: blaze_proc_macro::native_unit::Rpaths::from_nul(
                self.sdk_extra_reads_nul.as_str(),
            ),
            sdk_version: self.sdk_version.as_str(),
            sysroot: self.sysroot,
            work: self.work.as_str(),
            deadline: self.deadline,
            jobs: &self.jobs,
            shim: Some(self.shim.as_str()),
            fs_root: &self.fs_root,
        }
    }
}

impl Drop for SharedNativeRun {
    fn drop(&mut self) {
        end_jobs(&self.jobs);
    }
}

/// Stable semantic class of a dependency build-script probe/pin setup failure (hashed into
/// error-tagged task keys instead of diagnostic prose or machine paths, Rule 21).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ProbeErrorKind {
    CProbesOpen = 1,
    SpawnPinsOpen = 2,
    AnswererIdentity = 3,
    RootUnitMissing = 5,
    PlannedDrift = 7,
    RustcProbesOpen = 8,
    NativeRunOpen = 9,
}

impl ProbeErrorKind {
    pub(crate) const fn tag(self) -> u8 {
        match self {
            ProbeErrorKind::CProbesOpen => 1,
            ProbeErrorKind::SpawnPinsOpen => 2,
            ProbeErrorKind::AnswererIdentity => 3,
            ProbeErrorKind::RootUnitMissing => 5,
            ProbeErrorKind::PlannedDrift => 7,
            ProbeErrorKind::RustcProbesOpen => 8,
            ProbeErrorKind::NativeRunOpen => 9,
        }
    }
}

/// Error initializing shared command-level C-probe or derived-fact pin settings.
#[derive(Debug)]
pub(crate) struct ProbeSetupError {
    pub(crate) kind: ProbeErrorKind,
    pub(crate) detail: String,
}

impl ProbeSetupError {
    pub(crate) fn new(kind: ProbeErrorKind, detail: String) -> Self {
        Self { kind, detail }
    }

    pub(crate) fn from_str(kind: ProbeErrorKind, detail: &str) -> Self {
        Self { kind, detail: String::from(detail) }
    }

    pub(crate) fn duplicate(&self) -> Self {
        Self::new(self.kind, self.detail.clone())
    }
}

impl core::fmt::Display for ProbeSetupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.detail.as_str())
    }
}

/// Lock-free updatable `Option<Hex64>` snapshot (`Send + Sync`, zero allocations, zero `std`).
///
/// Uses a seqlock over the 32-byte `ContentId` representation of `Hex64` so a completed check
/// (certificate hit, accepted ready preflight, phase planning, or pinned JIT launch) can always
/// publish or clear the exact dependency-probe tag it selected — overwriting any earlier
/// preflight observation without blocking or allocating.
struct CheckedHexSlot {
    seq: core::sync::atomic::AtomicU64,
    present: core::sync::atomic::AtomicBool,
    words: [core::sync::atomic::AtomicU64; 4],
}

impl CheckedHexSlot {
    fn new() -> Self {
        Self {
            seq: core::sync::atomic::AtomicU64::new(0),
            present: core::sync::atomic::AtomicBool::new(false),
            words: [
                core::sync::atomic::AtomicU64::new(0),
                core::sync::atomic::AtomicU64::new(0),
                core::sync::atomic::AtomicU64::new(0),
                core::sync::atomic::AtomicU64::new(0),
            ],
        }
    }

    fn acquire_write(&self) -> u64 {
        use core::sync::atomic::Ordering;
        let mut seq = self.seq.load(Ordering::Relaxed);
        loop {
            if seq & 1 != 0 {
                core::hint::spin_loop();
                seq = self.seq.load(Ordering::Relaxed);
                continue;
            }
            let odd = seq.wrapping_add(1);
            match self.seq.compare_exchange_weak(seq, odd, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => {
                    // Pair with try_load_once's acquire fence. A reader that sees any
                    // relaxed payload write must also see at least this odd sequence.
                    core::sync::atomic::fence(Ordering::Release);
                    return odd;
                }
                Err(actual) => seq = actual,
            }
        }
    }

    fn publish(&self, hex: crate::native_module_compile::Hex64) {
        self.publish_with_hook(hex, || {});
    }

    fn publish_with_hook(
        &self,
        hex: crate::native_module_compile::Hex64,
        on_mid_write: impl FnOnce(),
    ) {
        use core::sync::atomic::Ordering;
        let odd = self.acquire_write();
        let bytes = hex.to_content_id().0;
        let mut hook = Some(on_mid_write);
        for (idx, (dst, chunk)) in self.words.iter().zip(bytes.chunks_exact(8)).enumerate() {
            if let Ok(arr) = <[u8; 8]>::try_from(chunk) {
                dst.store(u64::from_le_bytes(arr), Ordering::Relaxed);
            }
            if idx == 1 {
                if let Some(cb) = hook.take() {
                    cb();
                }
            }
        }
        self.present.store(true, Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    fn clear(&self) {
        use core::sync::atomic::Ordering;
        let odd = self.acquire_write();
        self.present.store(false, Ordering::Relaxed);
        self.seq.store(odd.wrapping_add(1), Ordering::Release);
    }

    /// Single non-blocking seqlock read attempt: returns `Ok(val)` when a consistent snapshot was
    /// observed, or `Err(())` when a concurrent write was in progress and the caller must retry.
    fn try_load_once(&self) -> Result<Option<crate::native_module_compile::Hex64>, ()> {
        use core::sync::atomic::Ordering;
        let [w0, w1, w2, w3] = &self.words;
        let s1 = self.seq.load(Ordering::Acquire);
        if s1 & 1 != 0 {
            return Err(());
        }
        let present = self.present.load(Ordering::Relaxed);
        let words = [
            w0.load(Ordering::Relaxed),
            w1.load(Ordering::Relaxed),
            w2.load(Ordering::Relaxed),
            w3.load(Ordering::Relaxed),
        ];
        core::sync::atomic::fence(Ordering::Acquire);
        let s2 = self.seq.load(Ordering::Relaxed);
        if s1 != s2 {
            return Err(());
        }
        if !present {
            return Ok(None);
        }
        let mut bytes = [0u8; 32];
        for (dst, word) in bytes.chunks_exact_mut(8).zip(words) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
        Ok(Some(crate::native_module_compile::Hex64::from_bytes(bytes)))
    }

    fn load(&self) -> Option<crate::native_module_compile::Hex64> {
        loop {
            match self.try_load_once() {
                Ok(val) => return val,
                Err(()) => core::hint::spin_loop(),
            }
        }
    }
}

/// Lifetime-free command-level lazy holder for `CProbeSetting` and derived-fact `SpawnSetting`,
/// instantiated once at the command's edge and paired with `&FetchEnv` via [`CommandProbes`] so:
/// - Zero home/clang-shelf/userland I/O runs until actually needed (workspace `Script` run, or a
///   unit whose host-unit closure runs dependency build scripts).
/// - `open_command_c_probes` (`HermeticClangProbe`'s `verify_flight` and `VerifiedExec`) and
///   `fact_pins::command_spawn_setting` are each opened at most once per command and reused
///   between planning, wave-0 self-compiles/keying, and wave-1 `Script` runs (Rule 30).
/// - `fact_pins::command_spawn_setting` errors are preserved and propagated verbatim (Rule 3).
pub(crate) struct SharedCommandProbes {
    c_probes: std::sync::OnceLock<Option<blaze_proc_macro::probe_clang::CProbeSetting>>,
    sdk_hex: std::sync::OnceLock<Result<String, ProbeSetupError>>,
    rustc_probes: std::sync::OnceLock<
        Result<Option<blaze_proc_macro::script_probes::ScriptProbes>, ProbeSetupError>,
    >,
    spawn_setting: std::sync::OnceLock<Result<SpawnSetting, ProbeSetupError>>,
    native_run: std::sync::OnceLock<Result<Arc<SharedNativeRun>, ProbeSetupError>>,
    safe_native_run: std::sync::OnceLock<Result<Arc<SharedNativeRun>, ProbeSetupError>>,
    fs_root: std::sync::OnceLock<Result<PathBuf, ProbeSetupError>>,
    checked_dep_probe_hex: CheckedHexSlot,
}

impl SharedCommandProbes {
    pub(crate) fn new() -> Self {
        Self {
            c_probes: std::sync::OnceLock::new(),
            sdk_hex: std::sync::OnceLock::new(),
            rustc_probes: std::sync::OnceLock::new(),
            spawn_setting: std::sync::OnceLock::new(),
            native_run: std::sync::OnceLock::new(),
            safe_native_run: std::sync::OnceLock::new(),
            fs_root: std::sync::OnceLock::new(),
            checked_dep_probe_hex: CheckedHexSlot::new(),
        }
    }

    pub(crate) fn encode_sdk_hex(
        &self,
        sdk: blaze_apple_sdk::Sdk<'_>,
    ) -> Result<&str, ProbeSetupError> {
        match self.sdk_hex.get_or_init(|| {
            crate::sdk::darwin_tree_digest(sdk.folder())
                .map(|tree| {
                    let mut hex = [0u8; 64];
                    String::from(
                        const_hex::encode_to_str(&tree.0, &mut hex)
                            .expect("exact hex output buffer"),
                    )
                })
                .map_err(|why| {
                    ProbeSetupError::new(
                        ProbeErrorKind::CProbesOpen,
                        std::fmt::format(core::format_args!(
                            "hashing Darwin SDK {}: {why}",
                            sdk.folder()
                        )),
                    )
                })
        }) {
            Ok(hex) => Ok(hex.as_str()),
            Err(why) => Err(why.duplicate()),
        }
    }

    pub(crate) fn with_env<'a>(&'a self, env: &'a FetchEnv<'a>) -> CommandProbes<'a> {
        CommandProbes { inner: self, env, sdk: env.sdk, reuse_checked_dep_probes: false }
    }

    pub(crate) fn publish_checked_dep_probe_hex(&self, hex: crate::native_module_compile::Hex64) {
        self.checked_dep_probe_hex.publish(hex);
    }

    pub(crate) fn clear_checked_dep_probe_hex(&self) {
        self.checked_dep_probe_hex.clear();
    }

    #[cfg(test)]
    pub(crate) fn c_probes_initialized(&self) -> bool {
        self.c_probes.get().is_some()
    }
    #[cfg(test)]
    pub(crate) fn native_run_initialized(&self) -> bool {
        self.native_run.get().is_some()
    }
    #[cfg(test)]
    pub(crate) fn safe_native_run_initialized(&self) -> bool {
        self.safe_native_run.get().is_some()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CommandProbes<'a> {
    inner: &'a SharedCommandProbes,
    env: &'a FetchEnv<'a>,
    sdk: Result<blaze_apple_sdk::Sdk<'a>, blaze_apple_sdk::SdkRefused<'a>>,
    reuse_checked_dep_probes: bool,
}

impl<'a> CommandProbes<'a> {
    pub(crate) fn audited_source_pack(&self, unit: &Unit, checksum: &str) -> bool {
        audited_source_pack(self.env, unit.name.as_str(), unit.version.as_str(), checksum)
    }

    pub(crate) fn shared(&self) -> std::alloc::Global {
        std::alloc::Global
    }
    pub(crate) fn sdk(&self) -> Result<blaze_apple_sdk::Sdk<'a>, blaze_apple_sdk::SdkRefused<'a>> {
        self.sdk
    }

    pub(crate) fn fs_root(&self) -> Result<PathBuf, ProbeSetupError> {
        self.shared();
        match self.inner.fs_root.get_or_init(|| {
            let home = self.env.home_root().ok_or_else(|| {
                ProbeSetupError::from_str(
                    ProbeErrorKind::NativeRunOpen,
                    "BLAZE_HOME and HOME are not set: cannot open filesystem root",
                )
            })?;
            home.open_dir().map_err(|error| {
                ProbeSetupError::from_str(
                    ProbeErrorKind::NativeRunOpen,
                    &format!("opening command filesystem root: {error}"),
                )
            })
        }) {
            Ok(path) => Ok(path.clone()),
            Err(why) => Err(why.duplicate()),
        }
    }

    pub(crate) fn native_run(&self, workers: u32) -> Result<Arc<SharedNativeRun>, ProbeSetupError> {
        self.shared();
        let root = self.fs_root()?;
        match self
            .inner
            .native_run
            .get_or_init(|| open_native_run(self.env, self.sdk, workers, root, true))
        {
            Ok(run) => Ok(Arc::clone(run)),
            Err(why) => Err(why.duplicate()),
        }
    }

    pub(crate) fn native_run_for_script(
        &self,
        workers: u32,
        can_skip_clang_shelf: bool,
    ) -> Result<Arc<SharedNativeRun>, ProbeSetupError> {
        if let Some(Ok(run)) = self.inner.native_run.get() {
            return Ok(Arc::clone(run));
        }
        if can_skip_clang_shelf
            && self
                .env
                .home_root()
                .is_some_and(|hr| !clang_shelf_dir_present(&hr.store_dir(), crate::graph::TRIPLE))
        {
            self.shared();
            let root = self.fs_root()?;
            return match self
                .inner
                .safe_native_run
                .get_or_init(|| open_native_run(self.env, self.sdk, workers, root, false))
            {
                Ok(run) => Ok(Arc::clone(run)),
                Err(why) => Err(why.duplicate()),
            };
        }
        self.native_run(workers)
    }

    pub(crate) fn with_sdk(
        self,
        sdk: Result<blaze_apple_sdk::Sdk<'a>, blaze_apple_sdk::SdkRefused<'a>>,
    ) -> Self {
        Self { sdk, ..self }
    }

    pub(crate) fn with_checked_snapshot(self) -> Self {
        Self { reuse_checked_dep_probes: true, ..self }
    }

    pub(crate) fn c_probes(
        &self,
    ) -> Result<Option<blaze_proc_macro::probe_clang::CProbeSetting>, ProbeSetupError> {
        let Some(home_root) = self.env.home_root() else { return Ok(None) };
        let sdk_pair = match self.sdk {
            Ok(sdk) => Some((sdk.folder(), self.inner.encode_sdk_hex(sdk)?)),
            Err(_) => None,
        };
        Ok(self
            .inner
            .c_probes
            .get_or_init(|| {
                Some(open_c_probes_with_sdk(self.env, sdk_pair, home_root, crate::graph::TRIPLE))
            })
            .as_ref()
            .map(Clone::clone))
    }

    pub(crate) fn rustc_probes(
        &self,
        producers: Option<&blaze_ids::producer::Producers>,
    ) -> Result<Option<blaze_proc_macro::script_probes::ScriptProbes>, ProbeSetupError> {
        self.shared();
        let slot = self.inner.rustc_probes.get_or_init(|| {
            let Some(home_root) = self.env.home_root() else { return Ok(None) };
            let default_producers;
            let prod = match producers {
                Some(p) => p,
                None => {
                    default_producers = crate::producers::scripts_source()
                        .and_then(|source| crate::producers::table(&source))
                        .map_err(|why| {
                            ProbeSetupError::from_str(ProbeErrorKind::RustcProbesOpen, why)
                        })?;
                    &default_producers
                }
            };
            crate::probe_checker::open_command_rustc_probes(home_root, self.env.toolchain, prod)
                .map(Some)
                .map_err(|why| ProbeSetupError::from_str(ProbeErrorKind::RustcProbesOpen, &why))
        });
        match slot {
            Ok(opt) => Ok(opt.as_ref().map(Clone::clone)),
            Err(why) => Err(why.duplicate()),
        }
    }

    pub(crate) fn spawn_setting(&self) -> Result<&'a SpawnSetting, ProbeSetupError> {
        match self.inner.spawn_setting.get_or_init(|| open_spawn_setting()) {
            Ok(setting) => Ok(setting),
            Err(why) => Err(why.duplicate()),
        }
    }

    pub(crate) fn spawn_setting_snapshot(&self) -> Result<SpawnSetting, ProbeSetupError> {
        Ok(crate::native_module_compile::dep_script_spawn_setting(Some(self.spawn_setting()?)))
    }

    pub(crate) fn dep_probe_identity_hex(
        &self,
    ) -> Result<crate::native_module_compile::Hex64, ProbeSetupError> {
        if self.reuse_checked_dep_probes {
            if let Some(hex) = self.inner.checked_dep_probe_hex.load() {
                return Ok(hex);
            }
        }
        let spawn = self.spawn_setting()?;
        let c_probes = self.c_probes()?;
        use blaze_proc_macro::probe_clang::CProbeSetting;
        let sdk_id = match c_probes.as_ref() {
            Some(CProbeSetting::Unavailable(_)) => match self.sdk {
                Ok(sdk) => Some(self.inner.encode_sdk_hex(sdk)?),
                Err(_) => None,
            },
            Some(CProbeSetting::Ready(_)) | None => None,
        };
        crate::native_module_compile::dep_probe_identity_from_setting(
            crate::graph::TRIPLE,
            spawn,
            c_probes.as_ref(),
            sdk_id,
        )
    }
}

pub(crate) fn clang_shelf_dir_present(store_dir: &Path, host: &str) -> bool {
    let Some(sha256) = blaze_proc_macro::probe_clang::active_clang_pin(host) else {
        return false;
    };
    let mut hex = [0u8; 64];
    for (i, &b) in sha256.iter().enumerate() {
        let hi = b >> 4;
        let lo = b & 15;
        hex[2 * i] = if hi < 10 { b'0' + hi } else { b'a' + (hi - 10) };
        hex[2 * i + 1] = if lo < 10 { b'0' + lo } else { b'a' + (lo - 10) };
    }
    let hex_str = match core::str::from_utf8(&hex) {
        Ok(s) => s,
        Err(_) => {
            return false;
        }
    };
    store_dir.join("toolchain").join("clang").join(hex_str).is_dir()
}

fn open_native_run(
    env: &FetchEnv<'_>,
    sdk: Result<blaze_apple_sdk::Sdk<'_>, blaze_apple_sdk::SdkRefused<'_>>,
    workers: u32,
    fs_root: PathBuf,
    require_clang_shelf: bool,
) -> Result<Arc<SharedNativeRun>, ProbeSetupError> {
    let Some(home_root) = env.home_root() else {
        return Err(ProbeSetupError::from_str(
            ProbeErrorKind::NativeRunOpen,
            "BLAZE_HOME and HOME are not set: the native runner's clang shelf and work folder are under them",
        ));
    };
    let store_dir = home_root.store_dir();
    let shelf_root_path = store_dir.join("toolchain").join("clang");
    let Some(shelf_root_str) = shelf_root_path.to_str() else {
        return Err(ProbeSetupError::from_str(
            ProbeErrorKind::NativeRunOpen,
            "the native runner's clang shelf root path is not UTF-8",
        ));
    };
    let work_leaf = if require_clang_shelf { NATIVE_WORK } else { "native-safe" };
    let work_path = store_dir.join("native-work").join(work_leaf);
    let Some(work_str) = work_path.to_str() else {
        return Err(ProbeSetupError::from_str(
            ProbeErrorKind::NativeRunOpen,
            "the native runner's work folder path is not UTF-8",
        ));
    };
    let Some(workers) = core::num::NonZeroU32::new(workers) else {
        return Err(ProbeSetupError::from_str(
            ProbeErrorKind::NativeRunOpen,
            "the command's worker count is 0: the native runner's jobserver needs at least one (scripts.rs)",
        ));
    };
    let host = crate::graph::TRIPLE;
    let ensure_shelf = || {
        blaze_proc_macro::clang_shelf::ensure_clang_shelf_at_root(
            shelf_root_str,
            host,
            env.shelf_mode,
            None,
        )
    };
    let owned = match target_sysroot_kind(host, env.target.as_str()) {
        Ok(TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::MacosSdk)) => {
            match sdk {
                Err(refused) => {
                    let mut msg = String::new();
                    _ = core::fmt::Write::write_fmt(&mut msg, format_args!("{}", &refused));
                    return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                }
                Ok(sdk) => {
                    let built = if require_clang_shelf {
                        let ensured = match ensure_shelf() {
                            Ok(ensured) => ensured,
                            Err(error) => {
                                let mut msg = String::from("the native runner's setting (D112): ");
                                let err_s = error.to_string();
                                msg.push_str(err_s.as_str());
                                return Err(ProbeSetupError::new(
                                    ProbeErrorKind::NativeRunOpen,
                                    msg,
                                ));
                            }
                        };
                        blaze_proc_macro::native_setting::native_setting(
                            ensured.shelf_dir(),
                            sdk.folder(),
                            work_str,
                            host,
                        )
                    } else {
                        blaze_proc_macro::native_setting::native_setting_no_shelf(
                            sdk.folder(),
                            work_str,
                            host,
                        )
                    };
                    match built {
                        Ok(owned) => owned,
                        Err(error) => {
                            let mut msg = String::from("the native runner's setting (D112): ");
                            let err_s = error.to_string();
                            msg.push_str(err_s.as_str());
                            return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                        }
                    }
                }
            }
        }
        Ok(TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::LinuxHost)) => {
            let ensured_shelf = if require_clang_shelf && matches!(env.linux_sysroot, Ok(Some(_))) {
                match ensure_shelf() {
                    Ok(ensured) => Some(ensured),
                    Err(error) => {
                        let mut msg = String::from("the native runner's setting (D112): ");
                        let err_s = error.to_string();
                        msg.push_str(err_s.as_str());
                        return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                    }
                }
            } else {
                None
            };
            match linux_native_setting_for_env(
                ensured_shelf.as_ref().map(|e| e.shelf_dir()),
                work_str,
                env.linux_sysroot,
                host,
            ) {
                Ok(owned) => owned,
                Err(why) => return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, why)),
            }
        }
        Ok(
            kind @ (TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::Pinned {
                ..
            })
            | TargetSysrootKind::CrossPinned(_)),
        ) => {
            let (sysroot_target, expected_sha256) = match kind {
                TargetSysrootKind::Host(blaze_build_script::toolchain::Sysroot::Pinned {
                    sha256,
                }) => (host, Some(sha256)),
                TargetSysrootKind::CrossPinned(cross_target) => (cross_target, None),
                TargetSysrootKind::Host(
                    blaze_build_script::toolchain::Sysroot::LinuxHost
                    | blaze_build_script::toolchain::Sysroot::MacosSdk,
                ) => {
                    return Err(ProbeSetupError::from_str(
                        ProbeErrorKind::NativeRunOpen,
                        "expected a pinned native sysroot",
                    ));
                }
            };
            let ensured_shelf = if require_clang_shelf {
                match ensure_shelf() {
                    Ok(ensured) => Some(ensured),
                    Err(error) => {
                        let mut msg = String::from("the native runner's setting (D112): ");
                        _ = core::fmt::Write::write_fmt(&mut msg, format_args!("{}", &error));
                        return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                    }
                }
            } else {
                None
            };
            let cross_home = env.home;
            if let Some(home) = cross_home.filter(|home| {
                env.target_sysroot_env.map_or(true, |v| v.trim_end_matches('/').is_empty())
                    && blaze_proc_macro::clang_shelf::resolve_cross_sysroot_paths(
                        home,
                        sysroot_target,
                    )
                    .is_ok()
            }) {
                if let Err(error) = blaze_proc_macro::clang_shelf::ensure_cross_sysroot(
                    blaze_proc_macro::clang_shelf::EnsureCrossSysrootOpts {
                        home,
                        target: sysroot_target,
                        mode: env.shelf_mode,
                    },
                    None,
                ) {
                    let mut msg = String::from("the native runner's pinned sysroot: ");
                    _ = core::fmt::Write::write_fmt(&mut msg, format_args!("{}", &error));
                    return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                }
            }
            let (sysroot_path, observed_sha256, source) =
                match blaze_proc_macro::native_setting::resolve_verified_pinned_sysroot(
                    sysroot_target,
                    env.target_sysroot_env,
                    cross_home,
                ) {
                    Ok(found) => found,
                    Err(error) => {
                        let mut msg = String::new();
                        _ = core::fmt::Write::write_fmt(&mut msg, format_args!("{}", &error));
                        return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                    }
                };
            let verified = match blaze_build_script::toolchain::verify_pinned_sysroot(
                sysroot_target,
                sysroot_path.as_str(),
                source,
                expected_sha256.unwrap_or(observed_sha256),
                |_| Some(observed_sha256),
            ) {
                Ok(v) => v,
                Err(error) => {
                    let msg = { error.format_message() };
                    return Err(ProbeSetupError::from_str(
                        ProbeErrorKind::NativeRunOpen,
                        msg.as_str(),
                    ));
                }
            };
            let built = match ensured_shelf.as_ref() {
                Some(ensured) => blaze_proc_macro::native_setting::native_setting_for_pinned(
                    ensured.shelf_dir(),
                    &verified,
                    work_str,
                    host,
                ),
                None => blaze_proc_macro::native_setting::native_setting_for_pinned_no_shelf(
                    &verified, work_str, host,
                ),
            };
            match built {
                Ok(owned) => owned,
                Err(error) => {
                    let mut msg = String::from("the native runner's setting (D112): ");
                    _ = core::fmt::Write::write_fmt(&mut msg, format_args!("{}", &error));
                    return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
                }
            }
        }
        Err(error) => {
            let mut msg = String::from("the native runner's setting (D112): ");
            let err_s = error.to_string();
            msg.push_str(err_s.as_str());
            return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
        }
    };
    let shim_dir = match env.exe_dir {
        Ok(dir) => dir,
        Err(why) => {
            let mut msg = String::from("the native runner's fact shim (D112, N7): ");
            let why_s = why.to_string();
            msg.push_str(why_s.as_str());
            return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
        }
    };
    let mut shim =
        String::with_capacity(shim_dir.len() + 1 + blaze_build_script::fact_shim::SHIM_NAME.len());
    shim.push_str(shim_dir);
    shim.push('/');
    shim.push_str(blaze_build_script::fact_shim::SHIM_NAME);
    let run = match blaze_proc_macro::native_setting::NativeRun::new(
        blaze_proc_macro::native_setting::NativeRunOpts {
            setting: owned,
            shim: shim.as_str(),
            workers,
            fs_root,
        },
    ) {
        Ok(run) => run,
        Err(error) => {
            let mut msg = String::new();
            let err_s = error.to_string();
            msg.push_str(err_s.as_str());
            return Err(ProbeSetupError::new(ProbeErrorKind::NativeRunOpen, msg));
        }
    };
    let s = run.setting();
    let shelf = String::from(s.shelf);
    let sdk = String::from(s.sdk);
    let sdk_extra = s.sdk_extra.map(|v| String::from(v));
    let sdk_lib = s.sdk_lib.map(|v| String::from(v));
    let sdk_gcc_lib = s.sdk_gcc_lib.map(|v| String::from(v));
    let sdk_dynamic_linker = s.sdk_dynamic_linker.map(|v| String::from(v));
    let sdk_rpaths_nul = String::from(s.sdk_rpaths.as_nul());
    let sdk_extra_reads_nul = String::from(s.sdk_extra_reads.as_nul());
    let sdk_version = String::from(s.sdk_version);
    let sysroot = s.sysroot;
    let work = String::from(s.work);
    let deadline = s.deadline;
    let shim = String::from(run.shim.as_str());
    Ok(Arc::new(SharedNativeRun {
        shelf,
        sdk,
        sdk_extra,
        sdk_lib,
        sdk_gcc_lib,
        sdk_dynamic_linker,
        sdk_rpaths_nul,
        sdk_extra_reads_nul,
        sdk_version,
        sysroot,
        work,
        shim,
        deadline,
        jobs: run.jobs,
        fs_root: run.fs_root,
    }))
}

fn open_spawn_setting() -> Result<SpawnSetting, ProbeSetupError> {
    blaze_proc_macro::fact_pins::command_spawn_setting(crate::graph::TRIPLE).map_err(|error| {
        let mut msg = String::new();
        let _ = core::fmt::Write::write_fmt(
            &mut msg,
            format_args!("the command's spawn setting (the derived facts' pins): {error}"),
        );
        ProbeSetupError::new(ProbeErrorKind::SpawnPinsOpen, msg)
    })
}

/// Opens the command's hermetic C compiler probe setting (`probe_clang::open_command_c_probes_at_root`)
/// for `host`, honoring `HomeRoot` (`$BLAZE_HOME` or `<home>/.blaze`) and encoding any resolved
/// Apple SDK identity into the `(folder, hex_id)` pair.
/// Called lazily at most once per command through [`SharedCommandProbes`] (rule 30).
fn open_c_probes_with_sdk(
    env: &FetchEnv<'_>,
    sdk_pair: Option<(&str, &str)>,
    home_root: crate::store::HomeRoot<'_>,
    host: &str,
) -> blaze_proc_macro::probe_clang::CProbeSetting {
    let (home_parent, home_leaf) = match home_root.split_for_fs() {
        Ok(pair) => pair,
        Err(error) => {
            let msg = std::format!("c-probe home root: {}", &error);
            return blaze_proc_macro::probe_clang::CProbeSetting::Unavailable(msg.into());
        }
    };
    let store_dir = home_root.store_dir();
    blaze_proc_macro::probe_clang::open_command_c_probes_at_root(
        home_parent,
        home_leaf,
        &store_dir,
        host,
        sdk_pair,
        env.shelf_mode,
    )
}

/// The command's jobserver ended: its descriptor closed, its fifo removed. A drop cannot return
/// the failure, so it is said on standard error naming the fifo (rule 3: never quiet).
pub(crate) fn end_jobs(jobs: &blaze_proc_macro::jobserver::Jobserver) {
    if let Err(error) = jobs.end() {
        _ = std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("blaze: {error}\n"));
    }
}

/// Where a script's package files come from, as a job carries them to its worker.
#[derive(Clone, Copy)]
enum Files<'j> {
    /// A workspace member at `dir` (checkout-relative): its script sees `/workspace/<dir>`.
    Member { dir: &'j str },
    /// An external checkout path package (`[patch.*]` or excluded path dep) at `dir`
    /// (checkout-relative): its script is confined to `/package` (its own folder, never the whole
    /// workspace).
    External { dir: &'j str },
    /// A fetched package's record: its files under `dir`; a git source answers `git` from the
    /// lock's commit (D54).
    Pack {
        view: blaze_fetch::pack::PackView<'j>,
        dir: &'j str,
        git: Option<blaze_build_script::git::Oid>,
    },
}

/// A source refusal can resume exactly once, retaining the original input
/// snapshot and the digest that admission verified for this binary.
#[derive(Clone, Copy)]
pub(crate) enum Admission<'j> {
    Native,
    Source(crate::script_modules::Wanted<'j>),
    /// A restored synthetic module no longer qualifies for the fast path.
    NeedsNative(crate::script_modules::Wanted<'j>),
    Resumed(crate::script_modules::Wanted<'j>, ContentId),
}

impl<'j> Admission<'j> {
    pub(crate) fn pending_module(self) -> Option<crate::script_modules::Wanted<'j>> {
        match self {
            Self::Source(wanted) | Self::NeedsNative(wanted) => Some(wanted),
            Self::Native | Self::Resumed(..) => None,
        }
    }

    pub(crate) fn native_probes<T>(self, open: impl FnOnce() -> T) -> Option<T> {
        self.pending_module().is_none().then(open)
    }
}

#[cfg(test)]
#[test]
fn source_jobs_never_open_native_feature_records() {
    let pin = crate::native_module_compile::Hex64::from_bytes([1; 32]);
    let wanted = crate::script_modules::Wanted {
        script_unit: UnitId(0),
        ran_as: RanAs::Native,
        package: "ripgrep",
        version: "16.0.0",
        features: &[],
        files: Some(pin.as_str()),
        deps: None,
        expected_probes: None,
    };
    let mut opens = 0;
    let mut open = || {
        opens += 1;
        opens
    };
    assert_eq!(Admission::Source(wanted).native_probes(&mut open), None);
    assert_eq!(Admission::NeedsNative(wanted).native_probes(&mut open), None);
    assert_eq!(
        Admission::NeedsNative(wanted).pending_module().map(|w| w.script_unit),
        Some(wanted.script_unit)
    );
    assert_eq!(
        Admission::Source(wanted).pending_module().and_then(|w| w.files),
        Some(pin.as_str())
    );
    let digest = ContentId::of("test script module", b"binary");
    assert!(Admission::Resumed(wanted, digest).pending_module().is_none());
    assert_eq!(Admission::Resumed(wanted, digest).native_probes(&mut open), Some(1));
    assert_eq!(Admission::Native.native_probes(&mut open), Some(2));
}

/// One `Script` task's job: all of it `Sync`, so it runs on any worker.
#[derive(Clone, Copy)]
pub(crate) struct ScriptJob<'j> {
    pub(crate) admission: Admission<'j>,
    pub(crate) native_table: Option<Result<&'j Arc<std::vec::Vec<Row>>, &'j str>>,
    name: Name,
    shared: &'j Shared<'j>,
    /// Command-level lazy probe/native-runner handle resolved on the worker thread so
    /// `AdmitPipeline` never blocks synchronously on clang shelf downloads or jobserver setup.
    probes: CommandProbes<'j>,
    workers: u32,
    pub(crate) script: UnitId,
    /// The side of the crates that read it: a macro-side run has the host triple as TARGET.
    side: Side,
    /// The cfg of the crate of the list that reads this run (its world row's, sorted): a
    /// macro-side run's `CARGO_CFG_*` (wasm32-wasip1's atoms, the profile's, its features).
    cfg: &'j [(&'j str, Option<&'j str>)],
    files: Files<'j>,
    /// Includes the unit's script root, so it cannot live in the package-wide files cache.
    fetched_pin: Option<&'j str>,
    /// Each script of its `links` closure ([`links_closure`]), sorted by unit, each once.
    producers: &'j [Producer<'j>],
    /// What a member's run that read the checkout gives ([`CheckoutReads`]): a hole unless its
    /// caller keeps the reads as cells.
    pub(crate) checkout: CheckoutReads,
    /// Transitive build-dependency digest (`deps <sha256>`, rule 21) when the build script has
    /// build-dependencies; `None` when it has none.
    deps_digest: Option<&'j str>,
}

/// What a member build script's reads of the checkout give (engine_scripts.rs sets it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum CheckoutReads {
    /// The request planned no `Given` cells for the reads (engine_scripts.rs `plan_reads` not
    /// called): a run that read the checkout is a hole, its outputs not kept, run again next
    /// command; it has no cell for a read.
    Hole,
    /// The engine keeps the outputs when its cells or a producer's pin cover every observation.
    /// An unnameable read leaves the outputs usable for this command and the script owed.
    Kept {
        plant: crate::engine_script_reads::ReadsPlant,
        status: Option<crate::engine_script_reads::StatusView>,
    },
}

/// A script whose run a reading script is served of: a direct `links` input (its metadata is
/// the reader's `DEP_<LINKS>_*`) or one upstream of those (its files serve a forwarded path).
#[derive(Clone, Copy)]
struct Producer<'j> {
    script: UnitId,
    /// The `links` of the unit it serves.
    links: &'j str,
    /// Its `Script` name and the out its record had: a read of the reader.
    name: Name,
    out: ContentId,
    /// Its outputs record, as handed.
    bytes: &'j [u8],
    /// Where its package's files are: the tree it was served, which a path under it names.
    files: Files<'j>,
    /// A `links` input of the reader itself (not only upstream of one).
    direct: bool,
}

/// Where the package of `unit` has its files: a member's folder (checkout-relative), else its
/// fetched record, located once a command and kept in `found` (its folder in `frame`). `Err`:
/// the job's refusal, naming the package (a manifest of it refused, the manifest too).
fn files_of<'f: 'j, 'j>(
    sources: &mut StoreSources<'f, 'f, SourcesDir<'f>>,
    found: &mut Vec<(LockId, Files<'f>)>,
    members: &'f [blaze_world::CheckoutPath<'f>],
    lock: &'f Lock,
    unit: &Unit,
    frame: &'f ScriptStorage<'f>,
    jobs: &'j ScriptJobStorage<'j>,
) -> Result<Files<'j>, Prepared<'j>> {
    if let Some(entry) = members.iter().find(|entry| entry.id == unit.package) {
        return Ok(match entry.kind {
            blaze_world::PathKind::Member => Files::Member { dir: entry.dir },
            blaze_world::PathKind::External => Files::External { dir: entry.dir },
        });
    }
    let at = match found.binary_search_by_key(&unit.package, |(id, _)| *id) {
        Ok(at) => return Ok(found[at].1),
        Err(at) => at,
    };
    match sources.files(unit.package) {
        Err(error @ blaze_unit_graph::SourceError::Layout { .. }) => Err(Prepared::Said {
            what: "a build script's package manifests were refused",
            words: jobs.text(std::fmt::format(format_args!(
                "the build script of {} {}: {error}",
                unit.name.as_str(),
                unit.version.as_str()
            ))),
            hole: true,
        }),
        Ok((view, dir)) => {
            let package =
                lock.packages.get(unit.package.index()).ok_or_else(|| Prepared::Said {
                    what: "a build script package outside the lock",
                    words: jobs.text(std::fmt::format(format_args!(
                        "{} {}: missing lock package {}",
                        unit.name.as_str(),
                        unit.version.as_str(),
                        unit.package.index()
                    ))),
                    hole: false,
                })?;
            let git = match &package.source {
                LockSource::Git { commit, .. } => {
                    match blaze_build_script::git::Oid::parse_hex(commit.as_bytes()) {
                        Some(oid) => Some(oid),
                        None => {
                            return Err(Prepared::Said {
                                what: "a git package whose lock commit is not 40 hex digits",
                                words: jobs.text(std::fmt::format(format_args!(
                                    "{} {}: the lock's commit `{commit}` is not 40 hex digits",
                                    unit.name.as_str(),
                                    unit.version.as_str()
                                ))),
                                hole: false,
                            });
                        }
                    }
                }
                LockSource::Path | LockSource::Registry { .. } => None,
            };
            let files: Files<'f> = Files::Pack { view, dir: frame.strings.push_get(dir), git };
            found.insert(at, (unit.package, files));
            Ok(files)
        }
        Err(error) => Err(Prepared::Said {
            what: "a build script's package has no fetched sources",
            words: jobs.text(std::fmt::format(format_args!(
                "the build script of {} {}: {error}",
                unit.name.as_str(),
                unit.version.as_str()
            ))),
            hole: true,
        }),
    }
}

/// The tree `files` serves a script of `package`, and the root it sees it at. `Err`: the
/// run's failure, naming the package and the folder.
fn tree_of(
    files: &Files<'_>,
    checkout: Option<&RealRoot>,
    package: &str,
) -> Result<(Tree, ScriptRoot), Ran> {
    match files {
        Files::Member { dir } | Files::External { dir } => {
            match (ScriptRoot::member(dir), checkout) {
                (Ok(root), Some(checkout)) => Ok((dir_tree(checkout), root)),
                (Ok(_), None) => Err(failed(
                    "a member's script with no served checkout",
                    format_args!(
                        "the build script of {package}: its folder '{dir}': a simulated world serves no checkout on disk"
                    ),
                    false,
                )),
                (Err(error), _) => Err(failed(
                    "a member folder a script cannot see",
                    format_args!("the build script of {package}: its folder '{dir}': {error}"),
                    false,
                )),
            }
        }
        // The one mount plan of a fetched package (D230): a git dependency's repository whole
        // at `/repo`, its package at `/repo/<dir>`; a registry crate at `/package`. Submodule
        // records are not handed yet (git-dep-root.md, piece C2): a gitlink stays unpopulated
        // and a read in it is refused by name.
        Files::Pack { view, dir, git } => fetched_tree(view, dir, *git, &[]).map_err(|why| {
            failed(
                "a build script's fetched tree was refused",
                format_args!("the build script of {package}: {why}"),
                false,
            )
        }),
    }
}

/// What making a job gave.
pub(crate) enum Prepared<'j> {
    Ready(ScriptJob<'j>),
    /// The inputs it lacks: the graph, or a `links` input's record.
    Need(std::vec::Vec<Want>),
    /// It fails with these words; `hole` when the cause is outside its key (asked again).
    Said {
        what: &'static str,
        words: &'j str,
        hole: bool,
    },
    /// A need of it failed this command (its module's lookup, a `links` producer): it fails
    /// `Waited` on it, alone (rule 20); asking again would loop.
    Waited(Name),
}

/// The `Script` job of `task`, made on the engine's scripts stage from record bytes
/// (engine_scripts.rs): the command's scripts opened at the first task, the unit found by its
/// subject, its `links` inputs' records read from the store into `jobs`, its files located.
#[expect(
    clippy::too_many_arguments,
    reason = "a task's edge: each argument one handle or frame of it"
)]
pub(crate) fn job<'f: 'j, 'j>(
    root: &Path,
    store: &mut dyn Store<'_>,
    scripts: &mut Option<Result<Scripts<'f>, &'f str>>,
    names: &mut Option<crate::names::Names<'f>>,
    env: &FetchEnv<'f>,
    probes: CommandProbes<'j>,
    planned_script_probes: &[(ContentId, crate::engine_scripts::PlannedProbe)],
    scripts_producer: blaze_ids::producer::ProducerId<blaze_ids::producer::Scripts>,
    workers: u32,
    lock: Option<&'f Lock>,
    members: Option<&[crate::graph::CheckoutDir]>,
    task: &Task,
    frame: &'f ScriptStorage<'f>,
    jobs: &'j ScriptJobStorage<'j>,
) -> Result<Prepared<'j>, CliError> {
    if let Some(failed) = task.failed.first() {
        return Ok(Prepared::Waited(*failed));
    }
    const NOT_SET_UP: &str = "the command's build scripts could not be set up";
    if let Some(Err(words)) = scripts {
        return Ok(Prepared::Said {
            what: NOT_SET_UP,
            words: jobs.text(std::fmt::format(format_args!("{words}"))),
            hole: true,
        });
    }
    if scripts.is_none() || names.is_none() {
        let Some(graph) =
            task.inputs.iter().find(|input: &&Input| input.name == Name::unit_graph())
        else {
            let mut wants = std::vec::Vec::new();
            wants.push(Want { name: Name::unit_graph(), home: Name::unit_graph() });
            return Ok(Prepared::Need(wants));
        };
        // Held in the request's frame: every job of the command decodes it again on its worker.
        let read = crate::work::payload(store, graph)?;
        let sections = read.unit_graph(graph.name)?;
        // The world (the crate list's rows, both sides): made once a command, here when no
        // `CrateScope` task made it first, as engine_units.rs does.
        if names.is_none() {
            match crate::names::world(root, sections.graph, lock, members, env) {
                Ok(made) => {
                    crate::names::tell_public(store, &made);
                    *names = Some(made);
                }
                Err(error) => {
                    return Ok(Prepared::Said {
                        what: "the crates' inputs could not be made",
                        words: jobs
                            .text(std::fmt::format(format_args!("names not resolved: {error}"))),
                        hole: false,
                    });
                }
            }
        }
        if scripts.is_none() {
            let bytes: &'f [u8] = frame.bytes.push_get(sections.graph.to_vec());
            let Some(listed) = names.as_ref() else {
                return Err(CliError::Text { what: "the names world, made above, is gone" });
            };
            // Avoid building the full 1,200-crate world (mapping all fetched packages) when no
            // `Names` task has needed it yet: `open_light` opens only the toolchain shelf and
            // unit graph for script execution.
            let opened = match listed.made().filter(|made| made.has_open_packs()) {
                Some(made) => Scripts::open(env, made, bytes, lock, members, frame),
                None => Scripts::open_light(env, listed, bytes, lock, members, frame),
            };
            match opened {
                Ok(opened) => *scripts = Some(Ok(opened)),
                Err(error) => {
                    // Kept for the command: the next `Script` task says it, never opens again.
                    let words = frame.strings.push_get(std::fmt::format(format_args!("{error}")));
                    *scripts = Some(Err(words));
                    return Ok(Prepared::Said {
                        what: NOT_SET_UP,
                        words: jobs.text(std::fmt::format(format_args!("{words}"))),
                        hole: true,
                    });
                }
            }
        }
    }
    let Some(Ok(scripts)) = scripts.as_mut() else {
        return Err(CliError::Text { what: "the command's scripts, opened above, are not there" });
    };
    let Some((script, side)) = scripts.unit_of(task.name) else {
        return Ok(Prepared::Said {
            what: "a `Script` part names no build script of this command's graph",
            words: "a `Script` part names no build-script unit of this command's graph",
            hole: false,
        });
    };
    // The crate of the list that reads this run: its cfg is the run's side's.
    let script_world = scripts.script_world;
    let (world, raw_cfg): (&blaze_world::World<'_>, Option<&[(&str, Option<&str>)]>) = match names
        .as_ref()
        .and_then(|n| n.made())
        .filter(|made| made.has_open_packs())
    {
        Some(made) => {
            let world = made.world();
            let wanted = blaze_world::Script::Read { subject: task.name.subject };
            match world.crates.iter().find(|krate| krate.script == wanted) {
                Some(row) => {
                    if row.side != side {
                        return Ok(Prepared::Said {
                            what: "a `Script` part whose world row is of another side",
                            words: jobs.text(std::fmt::format(format_args!("the build script run read by crate `{}` is of the {:?} side in the world and of the {side:?} side in the graph's subjects: one subject function names both (blaze_world::script_subject)", row.input.name, row.side))),
                            hole: false,
                        });
                    }
                    (world, Some(row.input.cfg))
                }
                None => (world, None),
            }
        }
        None => {
            let Some(sw) = script_world else {
                return Err(CliError::Text {
                    what: "neither the names world nor the lightweight script world is open",
                });
            };
            match sw.script_cfgs.iter().find(|(subject, _, _)| *subject == task.name.subject) {
                Some((_, row_side, row_cfg)) => {
                    if *row_side != side {
                        return Ok(Prepared::Said {
                            what: "a `Script` part whose world row is of another side",
                            words: jobs.text(std::fmt::format(format_args!("the build script run is of the {row_side:?} side in the world and of the {side:?} side in the graph's subjects"))),
                            hole: false,
                        });
                    }
                    (&sw.world, Some(*row_cfg))
                }
                None => (&sw.world, None),
            }
        }
    };
    let cfg: &'j [(&'j str, Option<&'j str>)] = if let Some(raw_cfg) = raw_cfg {
        jobs.cfg.push_get(
            raw_cfg
                .iter()
                .map(|&(name, value)| (jobs.text(name), value.map(|value| jobs.text(value))))
                .collect(),
        )
    } else if let Some(serves) =
        script_unit::served(scripts.graph, script).and_then(|u| scripts.graph.units.get(u.index()))
    {
        let mut cfg = Vec::new();
        // A transitive `links_closure` producer run with no direct crate row on `side`
        // (Issue #2894): derive its `CARGO_CFG_*` from `side`'s base cfg (if macro side) plus
        // the served unit's features, or from the served unit's graph cfg on target side.
        let macro_base = match side {
            Side::Macro => world.crates.iter().find(|krate| krate.side == Side::Macro),
            Side::Target => None,
        };
        if let Some(base) = macro_base {
            for &(name, value) in base.input.cfg.iter() {
                if name != "feature" {
                    cfg.push((
                        jobs.text((name).to_owned()) as &str,
                        value.map(|v| jobs.text((v).to_owned()) as &str),
                    ));
                }
            }
            for feat in serves.features.iter() {
                cfg.push(("feature", Some(jobs.text((feat.as_str()).to_owned()) as &str)));
            }
        } else {
            for atom in serves.cfg.iter() {
                let name = atom.name.as_str();
                let value = atom.value.as_ref().map(|v| v.as_str());
                cfg.push((
                    jobs.text((name).to_owned()) as &str,
                    value.map(|v| jobs.text((v).to_owned()) as &str),
                ));
            }
        }
        cfg.sort_unstable();
        cfg.dedup();
        jobs.cfg.push_get(cfg)
    } else {
        return Ok(Prepared::Said {
            what: "a `Script` part that no crate of the world reads",
            words: "a `Script` part names a run that no crate of this command's world reads",
            hole: false,
        });
    };
    // Copied out of `scripts`, which the sources' lookup below borrows mutably.
    let (graph, members, lock) = (scripts.graph, scripts.members, scripts.lock);
    let unit = graph
        .units
        .get(script.index())
        .ok_or_else(|| CliError::Text { what: "build script outside the unit graph" })?;
    // The links closure: each producing script's record (direct and upstream), asked for until
    // handed, and where its package's files are (a path in its metadata may name them).
    let closure = links_closure(graph, script);
    let mut wants = std::vec::Vec::new();
    // Its module, looked up by its own task (script_modules.rs, ruling D115 (c)): read, so a
    // rebuilt module reruns this run alone and an equal one moves nothing.
    let Some(module_row) = names.as_ref().and_then(|n| n.script_module_for_run(task.name)) else {
        return Ok(Prepared::Said {
            what: "a build script with no module lookup",
            words: "the build script read here has no unit in the graph to name its module by",
            hole: false,
        });
    };
    let module_subject = module_row.subject;
    let module = crate::script_modules::name(module_subject);
    if !task.inputs.iter().any(|input: &Input| input.name == module) {
        wants.push(Want { name: module, home: Name::unit_graph() });
    }
    let mut producers = Vec::with_capacity(closure.len());
    for (input, links, direct) in closure.iter() {
        // A producer of a reader on one side is that side's run (its `links` crate is a crate
        // of the same side's list).
        let Some(dep) = name_of(graph, *input, side) else {
            return Ok(Prepared::Said { what: "a `links` input that serves no unit", words: jobs.text(std::fmt::format(format_args!("the build script of {} {} reads the `links` metadata of a script that serves no unit", unit.name.as_str(), unit.version.as_str()))), hole: false });
        };
        match task.inputs.iter().find(|handed: &&Input| handed.name == dep) {
            None => wants.push(Want { name: dep, home: Name::unit_graph() }),
            Some(handed) => {
                let bytes = jobs.bytes((crate::work::payload(store, handed)?.payload()).to_vec());
                let producer = graph.units.get(input.index()).ok_or_else(|| CliError::Text {
                    what: "links producer outside the unit graph",
                })?;
                let files = match files_of(
                    &mut scripts.sources,
                    &mut scripts.files,
                    members,
                    lock,
                    producer,
                    frame,
                    jobs,
                ) {
                    Ok(files) => files,
                    Err(refused) => return Ok(refused),
                };
                producers.push(Producer {
                    script: *input,
                    links: jobs.text((links).to_owned()) as &str,
                    name: dep,
                    out: handed.out,
                    bytes,
                    files,
                    direct: *direct,
                });
            }
        }
    }
    if !wants.is_empty() {
        return Ok(Prepared::Need(wants));
    }
    let files = match files_of(
        &mut scripts.sources,
        &mut scripts.files,
        members,
        lock,
        unit,
        frame,
        jobs,
    ) {
        Ok(files) => files,
        Err(refused) => return Ok(refused),
    };
    let fetched_pin = match files {
        Files::Member { .. } | Files::External { .. } => None,
        Files::Pack { .. } => match crate::native_module_compile::fetched_script_digest(lock, unit)
        {
            Ok(pin) => Some(jobs.text((pin.as_str()).to_owned()) as &str),
            Err(error) => {
                let words = jobs.text(std::fmt::format(format_args!(
                    "pinning build script of {}: {error}",
                    unit.name.as_str()
                )));
                drop(error);
                return Ok(Prepared::Said {
                    what: "cannot pin fetched build script",
                    words,
                    hole: false,
                });
            }
        },
    };
    // The first job made ready opens what the pool shares; a job that only asked for inputs
    // (above) opened none.
    let shared = match scripts.shared(env, probes, scripts_producer, frame) {
        Ok(shared) => shared,
        Err(words) => {
            return Ok(Prepared::Said {
                what: NOT_SET_UP,
                words: jobs.text(std::fmt::format(format_args!("{words}"))),
                hole: true,
            });
        }
    };
    let dep_files = &mut scripts.dep_files;
    let deps_digest = match blaze_proc_macro::script_unit::script_deps_digest_with(
        graph,
        None,
        lock,
        script,
        |dep_pkg| match dep_files.binary_search_by_key(&dep_pkg, |(id, _)| *id) {
            Ok(at) => Ok::<_, CliError>(dep_files[at].1.clone()),
            Err(at) => {
                let member = members.iter().find(|m| m.id == dep_pkg).ok_or_else(|| {
                    CliError::Text { what: "no checkout directory for path build dependency" }
                })?;
                let held: Arc<str> =
                    crate::macro_files::package_files_digest_in_dir(root, member.dir)?.into();
                dep_files.insert(at, (dep_pkg, held.clone()));
                Ok(held)
            }
        },
    ) {
        Ok(opt) => opt.map(|hex| jobs.text((hex.as_str()).to_owned()) as &str),
        Err(error) => {
            let words = jobs.text(std::fmt::format(format_args!("{error}")));
            drop(error);
            return Ok(Prepared::Said { what: NOT_SET_UP, words, hole: true });
        }
    };
    let deps_digest = match fold_script_dep_probes(
        graph,
        script,
        module_subject,
        Some(planned_script_probes),
        deps_digest,
        probes,
        jobs,
    ) {
        Ok(folded) => folded,
        Err(error) => {
            return Ok(Prepared::Said {
                what: NOT_SET_UP,
                words: jobs.text(std::fmt::format(format_args!("{error}"))),
                hole: true,
            });
        }
    };
    Ok(Prepared::Ready(ScriptJob {
        name: task.name,
        native_table: None,
        shared,
        probes,
        workers,
        script,
        side,
        cfg,
        files,
        fetched_pin,
        producers: jobs.producers.push_get(producers),
        checkout: CheckoutReads::Hole,
        deps_digest,
        admission: Admission::Native,
    }))
}

/// Folds the dependency build-script probe identity digest into `deps_digest` when `script`'s
/// host-unit dependency closure executes dependency build scripts. When `planned_script_probes`
/// is supplied by `ScriptsStage`, binds strictly to the planned `MacroModule` probe tag instead
/// of rescanning live probe state so wave-1 `Script` runs always match wave-0 compilation (Rule 21).
#[expect(
    clippy::too_many_arguments,
    reason = "build-script deps-digest folding over graph, unit, module_subject, planned, digest, probes, and bump"
)]
fn fold_script_dep_probes<'j>(
    graph: &UnitGraph,
    script: UnitId,
    module_subject: ContentId,
    planned_script_probes: Option<&[(ContentId, crate::engine_scripts::PlannedProbe)]>,
    deps_digest: Option<&'j str>,
    probes: CommandProbes<'_>,
    jobs: &'j ScriptJobStorage<'j>,
) -> Result<Option<&'j str>, ProbeSetupError> {
    let planned_entry = planned_script_probes.and_then(|table| {
        let at = table.binary_search_by_key(&module_subject, |(s, _)| *s).ok()?;
        table.get(at).map(|(_, entry)| entry)
    });
    match planned_entry {
        Some(crate::engine_scripts::PlannedProbe::Digest(planned_hex)) => {
            Ok(Some(crate::native_module_compile::fold_dep_probes_opt(
                deps_digest,
                planned_hex.as_str(),
                jobs,
            )))
        }
        Some(crate::engine_scripts::PlannedProbe::Failed(err)) => Err(err.duplicate()),
        None => {
            match crate::native_module_compile::unit_has_dep_build_scripts(graph, script, false)? {
                true if planned_script_probes.is_some() => Err(ProbeSetupError::from_str(
                    ProbeErrorKind::PlannedDrift,
                    "build script has dependency build scripts at job time without a planned module probe identity",
                )),
                true => {
                    let probes_hex = probes.dep_probe_identity_hex()?;
                    Ok(Some(crate::native_module_compile::fold_dep_probes_opt(
                        deps_digest,
                        probes_hex.as_str(),
                        jobs,
                    )))
                }
                false => Ok(deps_digest),
            }
        }
    }
}

/// What a script's run gave on its worker, in `Global` (its task frame ends with it): the
/// record, or a failure with its words.
pub(crate) enum Ran {
    /// No transcript was committed. Resume this same job after module admission.
    NeedsModule,
    FastPath(Record),
    Made(Record),
    Failed {
        what: &'static str,
        words: std::vec::Vec<u8>,
        hole: bool,
    },
}

impl Ran {
    pub(crate) fn fast_path(self) -> Self {
        match self {
            Self::Made(record) => Self::FastPath(record),
            Self::NeedsModule | Self::Failed { .. } | Self::FastPath(_) => self,
        }
    }
}

/// What the pool hands back.
pub(crate) struct PooledScript {
    pub(crate) did: Result<Ran, blaze_drive::Why>,

    /// The run's reads of the checkout as cells, its record's `Given` reads in the same order:
    /// filled only for a kept member run ([`CheckoutReads::Kept`]) that made its record.
    pub(crate) checkout: crate::engine_script_reads::ReadList,
    /// Why the record made is right for this command only: a read no cell names, so no read
    /// list makes it stand. The engine uses it this command, owes its row so it runs again next
    /// command, and hands on none of its reads (engine_scripts.rs `run_phase`).
    pub(crate) unkept: Option<crate::engine_script_reads::NoCell>,
}

/// `job` on a pool worker, in the worker's task frame: a panic or a full frame fails this
/// script alone (rule 20).
pub(crate) fn pooled(job: &ScriptJob<'_>) -> PooledScript {
    let _unused = std::time::Instant::now();
    let mut checkout = crate::engine_script_reads::ReadList::new_in(std::alloc::Global);
    let mut unkept = None;
    let ran = crate::work::unwinding(|| run(job, &mut checkout, &mut unkept));
    let did = ran.map_err(|crate::work::Panicked| blaze_drive::Why::Panicked { used: 0, limit: 0 });
    // Only a kept record stands on its reads: a failure's, a panic's or an unkept record's are
    // not handed on.
    if !matches!(did, Ok(Ran::Made(_) | Ran::FastPath(_))) || unkept.is_some() {
        checkout.clear();
    }
    if !matches!(did, Ok(Ran::Made(_) | Ran::FastPath(_))) {
        unkept = None;
    }
    PooledScript { did, checkout, unkept }
}

/// A run's failure with its words; `hole` when its cause is outside its key and its reads (it is
/// asked again next command). Also a test's runner's (engine_scripts.rs `ScriptRunner`).
pub(crate) fn failed(what: &'static str, words: core::fmt::Arguments<'_>, hole: bool) -> Ran {
    Ran::Failed { what, words: std::fmt::format(words).into_bytes(), hole }
}

fn failed_text(what: &'static str, text: &str, hole: bool) -> Ran {
    Ran::Failed { what, words: text.as_bytes().to_vec(), hole }
}

/// The run on the worker; a kept member run's reads of the checkout onto `checkout`, or why its
/// record is right for this command only onto `unkept`.
fn run(
    job: &ScriptJob<'_>,
    checkout: &mut crate::engine_script_reads::ReadList,
    unkept: &mut Option<crate::engine_script_reads::NoCell>,
) -> Ran {
    let shared = job.shared;
    let decoded = {
        match blaze_unit_graph::record::decode(shared.graph_record) {
            Ok(decoded) => decoded,
            Err(refused) => {
                return failed(
                    "the unit graph record does not decode",
                    format_args!("the unit graph record at byte {}: {}", refused.at, refused.why),
                    false,
                );
            }
        }
    };
    let graph = &decoded.graph;
    let Some(unit) = graph.units.get(job.script.index()) else {
        return failed(
            "build script outside the decoded unit graph",
            format_args!("missing build script unit {}", job.script.index()),
            false,
        );
    };
    let package = std::format!("{} {}", unit.name.as_str(), unit.version.as_str());
    // Each run of its `links` closure, as its record was handed (read in place) with the tree
    // its package is served: `script_unit::outputs_given` makes the `DEP_<LINKS>_*` pairs and
    // what each producer serves (brief S1), wasm or native alike, the one function the census's
    // exporter calls too (rule 30).
    let mut given = blaze_run::guarded::GuardedVec::with_capacity(job.producers.len());
    for producer in job.producers.iter() {
        let (links, dep) = (producer.links, producer.name);
        let opened = match payload_parts(producer.bytes) {
            Some((_, record)) => OutputsRef::open(record),
            None => Err(blaze_build_script::outputs::RecordError::Layout),
        };
        let outputs = match opened {
            Ok(outputs) => outputs,
            Err(why) => {
                return failed(
                    "a `links` input's record is not an outputs record",
                    format_args!(
                        "the build script of {package}: the record of {dep:?}, whose `links = \"{links}\"` metadata it is served, is not an outputs record: {why:?}"
                    ),
                    false,
                );
            }
        };
        let (tree, root) = match tree_of(&producer.files, shared.checkout.as_ref(), &package) {
            Ok(served) => served,
            Err(ran) => return ran,
        };
        given.push(script_unit::GivenRun {
            script: producer.script,
            links,
            outputs,
            tree,
            root,
            direct: producer.direct,
        });
    }
    let (tree, root) = match tree_of(&job.files, shared.checkout.as_ref(), &package) {
        Ok(served) => served,
        Err(ran) => return ran,
    };
    let checkout_digest;
    let files_digest = match (&job.files, shared.checkout.as_ref()) {
        (Files::Member { dir } | Files::External { dir }, Some(checkout)) => {
            let pkg_dir = if dir.is_empty() {
                checkout.path().to_path_buf()
            } else {
                checkout.path().join(dir)
            };
            match script_unit::script_files_digest(&pkg_dir, unit.root.as_str()) {
                Ok(digest) => {
                    checkout_digest = digest;
                    checkout_digest.as_str()
                }
                Err(error) => {
                    return failed(
                        "cannot digest build script inputs",
                        format_args!(
                            "the build script of {package} at {}: {error}",
                            pkg_dir.display()
                        ),
                        true,
                    );
                }
            }
        }
        (Files::Member { .. } | Files::External { .. }, None) => {
            return failed(
                "no served checkout",
                format_args!("cannot digest the build script of {package}"),
                false,
            );
        }
        (Files::Pack { .. }, _) => match job.fetched_pin {
            Some(pin) => pin,
            None => {
                return failed(
                    "missing fetched build script pin",
                    format_args!("the build script of {package}"),
                    false,
                );
            }
        },
    };
    // The one choice point (D112 / D175 zero-Wasm), opened lazily on the worker thread so
    // `AdmitPipeline` never blocks on clang shelf downloads, and skipping the 1.83 GiB clang
    // archive altogether for statically verified pure-Rust build scripts (Rule 3, Rule 30).
    let runner = blaze_proc_macro::native_unit::placed_in_store(
        &shared.store,
        graph,
        job.script,
        MODE,
        crate::graph::TRIPLE,
    );
    let ran_as = RanAs::of(&runner);
    let try_source = if let Admission::Source(wanted)
    | Admission::NeedsNative(wanted)
    | Admission::Resumed(wanted, _) = job.admission
    {
        if wanted.files != Some(files_digest)
            || wanted.deps != job.deps_digest
            || wanted.script_unit != job.script
            || wanted.ran_as != ran_as
            || unit.kind != blaze_unit_graph::UnitKind::BuildScript
            || wanted.package != unit.name.as_str()
            || wanted.version != unit.version.as_str()
            || !unit
                .features
                .iter()
                .map(|feature| feature.as_str())
                .eq(wanted.features.iter().copied())
        {
            return failed(
                "build script inputs changed after planning",
                format_args!("the source inputs of {package} changed before execution"),
                true,
            );
        }
        // Revalidate the exact binary selected before resuming this job.
        if let Admission::Resumed(_, expected) = job.admission {
            match crate::script_modules::lookup_digest(&shared.store, &wanted, shared.producer_id) {
                Ok(Some(digest)) if crate::script_modules::module_out(&digest) == expected => false,
                Ok(Some(_)) | Ok(None) => {
                    return failed(
                        "build script changed after admission",
                        format_args!("the admitted module of {package} changed before execution"),
                        true,
                    );
                }
                Err(error) => {
                    return failed(
                        "cannot validate admitted build script",
                        format_args!("the build script of {package}: {error}"),
                        true,
                    );
                }
            }
        } else if matches!(job.admission, Admission::NeedsNative(_))
            || !given.is_empty()
            || !unit.deps.is_empty()
            || unit.links.is_some()
            || unit.root.as_str() != "build.rs"
        {
            return Ran::NeedsModule;
        } else {
            // Always isolate the attempt, even if a previous command published
            // a binary. Only Resumed can execute it with verified inputs.
            true
        }
    } else {
        false
    };
    let script_target = match job.side {
        Side::Target => shared.target.as_str(),
        Side::Macro => crate::graph::TRIPLE,
    };
    // A macro-side run is made with its row's cfg; a target-side run with the graph's, which its
    // row copies.
    let side_cfg = match job.side {
        Side::Target => None,
        Side::Macro => Some(side_atoms(job.cfg)),
    };
    let checkout_prefix = match job.files {
        Files::Member { .. } | Files::External { .. } => Some(""),
        Files::Pack { .. } => None,
    };
    let is_checkout = checkout_prefix.is_some();
    // A kept checkout-backed run's failure is a hole: the reads it made are not handed back with
    // its error (`ScriptError`), so no read list makes it stand, and standing on its drive inputs
    // alone would keep it failed past the edit that fixes it (rule 21).
    let failed_hole = is_checkout && matches!(job.checkout, CheckoutReads::Kept { .. });
    let mut c_probes = None;
    let ran = if try_source {
        let inputs = blaze_proc_macro::native_unit::SourceInputs {
            target: script_target,
            host: crate::graph::TRIPLE,
            c_mode: C_MODE,
            spawn: &shared.spawn,
            deadline: blaze_proc_macro::native_setting::NATIVE_RUN_DEADLINE,
        };
        match blaze_proc_macro::native_unit::source_outputs(
            inputs,
            graph,
            job.script,
            side_cfg.as_ref().map(|atoms| atoms.as_slice()),
            &tree,
            &root,
        ) {
            blaze_proc_macro::patches::inproc_eval::InprocOutcome::Done(run) => run,
            blaze_proc_macro::patches::inproc_eval::InprocOutcome::Bail(_) => {
                return Ran::NeedsModule;
            }
        }
    } else {
        let table = match job.native_table {
            Some(Ok(table)) => Arc::clone(table),
            Some(Err(words)) => {
                return failed_text("cannot open native script probes", words, true);
            }
            None => {
                return failed_text("invalid script admission", "missing native probe table", true);
            }
        };
        // Only a native job can issue compiler probes. Keep its C answerer
        // through read validation, including after a source refusal.
        let answerer = match job.probes.c_probes() {
            Ok(Some(answerer)) => answerer,
            Ok(None) => {
                return failed_text(
                    "cannot open native script probes",
                    "missing home for C probes",
                    true,
                );
            }
            Err(why) => {
                return failed("cannot open native script probes", format_args!("{why}"), true);
            }
        };
        let probes = match job.probes.rustc_probes(None) {
            Ok(Some(probes)) => Some(probes),
            Ok(None) => {
                return failed_text(
                    "cannot open native script probes",
                    "missing home for rustc probes",
                    true,
                );
            }
            Err(why) => {
                return failed("cannot open native script probes", format_args!("{why}"), true);
            }
        };
        let can_skip_clang_shelf = blaze_proc_macro::native_unit::script_can_skip_clang_shelf(
            &shared.store,
            graph,
            job.script,
            crate::graph::TRIPLE,
            blaze_proc_macro::script_unit::NativeInputs {
                files: Some(files_digest),
                build_deps: job.deps_digest,
                producer: shared.producer_id,
            },
        );
        let native_run = match runner {
            Runner::Native { .. } => {
                match job.probes.native_run_for_script(job.workers, can_skip_clang_shelf) {
                    // No SDK: a function of the run's key, which holds "no SDK" ([`Shared::no_sdk`]), so
                    // filed. An SDK and the setting still refused (its shelf, its fact shim): a fact of the
                    // machine no key holds yet, so a hole, asked again next command.
                    Err(why) => {
                        return failed(
                            "a native build script with no native setting",
                            format_args!("the build script of {package} runs native (D112): {why}"),
                            !shared.no_sdk,
                        );
                    }
                    Ok(native) => Some(native),
                }
            }
        };
        let native = native_run.as_deref().map(SharedNativeRun::setting);
        let setting = Setting {
            store: &shared.store,
            // Target-side build scripts see the requested `--target` triple in `TARGET` and
            // `CARGO_CFG_TARGET_*`, while host/macro-side build scripts keep the host triple.
            target: script_target,
            host: crate::graph::TRIPLE,
            table,
            // Blaze's own front-end probe checker + CAS `<store>/probes/` record store (Issue #2909):
            // fast pinned table answers first, any other `autocfg` / `build.rs` probe is checked by
            // Blaze's front end (ZERO `rustc`).
            probes,
            c_probes: Some(Clone::clone(&answerer)),
            c_mode: C_MODE,
            mode: MODE,
            native,
            spawn_setting: Arc::clone(&shared.spawn),
            files_digest: Some(files_digest),
            deps_digest: job.deps_digest,
            producer: Some(shared.producer_id),
        };
        c_probes = Some(answerer);
        let outputs = script_unit::outputs_given(
            &shared.runtime,
            &setting,
            graph,
            job.script,
            side_cfg.as_ref().map(|atoms| atoms.as_slice()),
            tree,
            root,
            &given,
        );
        match outputs {
            Ok(ran) => ran,
            Err(error) => {
                let hole = failed_hole || error.is_host_environment_failure();
                return failed(
                    "a build script failed",
                    format_args!("the build script of {package} failed: {error}"),
                    hole,
                );
            }
        }
    };
    if let Some(Err(why)) =
        shared.linux_sysroot.map(|linux| linux.verify_unchanged(crate::graph::TRIPLE))
    {
        return failed(
            "the Linux host sysroot changed during build-script execution",
            format_args!("the build script of {package} cannot commit outputs: {why}"),
            true,
        );
    }
    if let Some(error) = ran.outputs.errors.first() {
        let probed = ran.reads.iter().any(|read| {
            blaze_build_script::facts::parse_cc_probe_subject(read.subject.as_str()).is_some()
        });
        return failed(
            "a build script printed `cargo::error`",
            format_args!("the build script of {package} failed: cargo::error={}", error.as_str()),
            failed_hole || probed,
        );
    }
    // The record's reads, in the run's frame until the record is made.
    let mut reads =
        blaze_run::guarded::GuardedVec::with_capacity(ran.reads.len() + job.producers.len());
    // A member's tree is the checkout: what it read there is a read of today's file. A fetched
    // package's tree is its record, pinned by the lock in the graph's source: its reads (files,
    // listings, git facts from the lock's commit) are functions of that pin.
    //
    // On the engine a member's `file:`, `dir:`, `stat:` and `git:` reads are cells whose digests
    // are the sandbox's own answers (engine_script_reads.rs), so the record stands until one
    // moves. An unknown or incomplete observation leaves the record right for this command only: its row
    // owed, so it runs again next command (`unkept`; engine_scripts.rs `run_phase`); it fails no
    // dependent. Under [`CheckoutReads::Hole`] every read of the checkout is a hole: its outputs
    // serve nothing and it runs again next command.
    // Native certification sorts dir: before file: and appends probe reads
    // after those specs. The whole-workspace walk starts with files. Report
    // just the first observation: traced runs can have a different order,
    // and this says nothing about whether admission will keep the record.
    match job.checkout {
        CheckoutReads::Kept { plant, status } => match admit_reads_with_probes(
            &ran.reads,
            ran_as,
            &shared.spawn,
            c_probes.as_ref().and_then(|answerer| answerer.ready()),
            checkout_prefix,
            plant,
            status,
            checkout,
        ) {
            Ok(()) => {
                for read in checkout.iter() {
                    reads.push((read.name(), read.answer));
                }
            }
            Err(AdmitError::Unkept(no_cell)) => *unkept = Some(no_cell),
            Err(AdmitError::FactFailed(why)) => {
                return failed(
                    "a build script fact validation failed",
                    format_args!(
                        "the build script of {package} failed to validate a compiler probe fact: {why}"
                    ),
                    failed_hole,
                );
            }
        },
        // No cells planned: a hole.
        CheckoutReads::Hole => {
            if let Some(read) = ran.reads.first().filter(|_| is_checkout) {
                return failed(
                    "a member's build script read a checkout file the drive cannot name yet",
                    format_args!(
                        "the build script of {package} read `{}` of the checkout: a read of a checkout file is not a drive read on this path (engine_script_reads.rs keeps them on the engine's), so its outputs are not kept; it runs again next command",
                        read.subject
                    ),
                    true,
                );
            }
        }
    }
    // Every producer of the closure, by its out (dep_paths.rs: per producer mounted, its outputs
    // record's id; a fetched tree is under the graph's source, a member tree has checkout reads).
    for producer in job.producers.iter() {
        reads.push((producer.name, producer.out));
    }
    let record = outputs_record(job.name, &reads[..], ran_as, &ran.outputs, &package);
    if try_source { record.fast_path() } else { record }
}

/// Package files in a fetched tree stand on the lock. A checkout read needs a cell.
/// The fact mount is shared by members and fetched packages. A reply file is named by the
/// whole question and followed under the next command's pins. The wasm answerer is part of
/// the producer. A native reply additionally depends on the shim image the runner observed.
/// Rebases a package-relative sandbox read subject (`file:`, `stat:`, `dir:`, `git:`) under
/// `prefix` (checkout-relative external package dir) so `collect_reads` tracks the real checkout
/// leaf path.
fn rebase_read_subject(prefix: &str, subject: &str) -> Option<std::string::String> {
    let mut out = std::string::String::new();
    if let Some((tag, rel)) = subject.split_once(':') {
        match tag {
            "file" | "stat" | "dir" => {
                out.push_str(tag);
                out.push(':');
                out.push_str(prefix);
                if !rel.is_empty() {
                    out.push('/');
                    out.push_str(rel);
                }
                return Some(out);
            }
            "git" => {
                if let Some((folder, rest)) = rel.split_once('\n') {
                    out.push_str("git:");
                    out.push_str(prefix);
                    if !folder.is_empty() {
                        out.push('/');
                        out.push_str(folder);
                    }
                    out.push('\n');
                    out.push_str(rest);
                    return Some(out);
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) enum AdmitError {
    Unkept(crate::engine_script_reads::NoCell),
    FactFailed(String),
}

#[cfg(test)]
pub(crate) fn admit_reads(
    observed: &[blaze_proc_macro::script_sandbox::Read],
    ran_as: RanAs,
    setting: &SpawnSetting,
    checkout_prefix: Option<&str>,
    plant: crate::engine_script_reads::ReadsPlant,
    status: Option<crate::engine_script_reads::StatusView>,
    cells: &mut crate::engine_script_reads::ReadList,
) -> Result<(), crate::engine_script_reads::NoCell> {
    match admit_reads_with_probes(
        observed,
        ran_as,
        setting,
        None,
        checkout_prefix,
        plant,
        status,
        cells,
    ) {
        Ok(()) => Ok(()),
        Err(AdmitError::Unkept(no_cell)) => Err(no_cell),
        Err(AdmitError::FactFailed(why)) => Err(crate::engine_script_reads::NoCell::Unobserved {
            subject: crate::engine_script_reads::Subject::from(why.as_str()),
        }),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "build-script read admission: each input one capability or mode"
)]
pub(crate) fn admit_reads_with_probes(
    observed: &[blaze_proc_macro::script_sandbox::Read],
    ran_as: RanAs,
    setting: &SpawnSetting,
    c_probes: Option<&blaze_proc_macro::probe_clang::CScriptProbes>,
    checkout_prefix: Option<&str>,
    plant: crate::engine_script_reads::ReadsPlant,
    status: Option<crate::engine_script_reads::StatusView>,
    cells: &mut crate::engine_script_reads::ReadList,
) -> Result<(), AdmitError> {
    let _unused = *cells.allocator();
    if let Some(extra) = observed.get(READS_CAP) {
        let subject = extra.subject.strip_prefix("read-limit:").unwrap_or(&extra.subject);
        return Err(AdmitError::Unkept(NoCell::TooMany {
            reads: READS_CAP + 1,
            subject: Subject::from(subject),
        }));
    }
    let RanAs::Native = ran_as;
    let image_subject = blaze_proc_macro::native_facts::IMAGE_SUBJECT;
    let image =
        observed.iter().find(|read| read.subject == image_subject).and_then(|read| read.digest);
    let mut receipts = std::collections::BTreeMap::new();
    let mut file = |path: Subject, answer| {
        cells.push(reads::CheckoutRead { kind: reads::ReadKind::File, path, answer })
    };
    for read in observed {
        let subject = read.subject.as_str();
        let rejected =
            || AdmitError::Unkept(NoCell::Unobserved { subject: Subject::from(subject) });
        if let Some((grant, key)) = blaze_build_script::host_tools::spawn_receipt(subject) {
            let pair = receipts.entry(key).or_insert([None; 2]);
            let digest = read.digest.ok_or_else(rejected)?;
            if pair[usize::from(grant)].replace(digest).map_or(false, |was| was != digest) {
                return Err(AdmitError::Unkept(NoCell::Conflicting {
                    subject: Subject::from(subject),
                }));
            }
        } else if subject == image_subject {
            let digest = read.digest.ok_or_else(rejected)?;
            if image != Some(digest) {
                return Err(AdmitError::Unkept(NoCell::Conflicting {
                    subject: Subject::from(subject),
                }));
            }
            file(Subject::from(crate::sweep::SHIM_FILE), digest);
            file(
                Subject::from(crate::sweep::PINS_FILE),
                blaze_proc_macro::native_facts::pins_digest(setting.pins.as_ref()),
            );
        } else if blaze_proc_macro::spawn_route::is_fact_reply(subject) {
            // A derived fact (pkg-config, sw_vers, cc-version, cc-probe): its reply is a function
            // of the pins or cached c-probe record, so it is a keyed read of a reply file the next
            // command answers again.
            let digest = read.digest.ok_or_else(rejected)?;
            let matched = blaze_proc_macro::spawn_route::fact_reply_matches_with_probes(
                subject,
                Some(digest),
                setting.pins.as_ref(),
                c_probes,
            )
            .map_err(AdmitError::FactFailed)?;
            if !matched {
                return Err(rejected());
            }
            let mut path = Subject::from(crate::sweep::REPLY_FILES);
            path.push_str(subject);
            file(path, digest);
        }
    }
    if !receipts.is_empty() {
        // The request key binds argv, the effective child env, stdin, the served input tree
        // and previous OUT_DIR writes. The script and its earlier reads determine those
        // values. The externally supplied tool images and userland must stand independently.
        let context = setting.executor_id();
        for (key, [reply, grant]) in receipts.iter() {
            if reply.is_none() || grant.is_none() || *grant != context {
                let mut subject = Subject::from("spawn:");
                subject.push_str(key);
                return Err(AdmitError::Unkept(NoCell::Unobserved { subject }));
            }
        }
        let executor = Subject::from(crate::sweep::EXECUTOR_FILE);
        let Some(context) = context else {
            return Err(AdmitError::Unkept(NoCell::Unobserved { subject: executor }));
        };
        file(executor, context);
    }
    let tree_reads = observed.iter().filter_map(|read| {
        let subject = read.subject.as_str();
        let executor = blaze_build_script::host_tools::spawn_receipt(subject).is_some();
        (!executor
            && !blaze_proc_macro::spawn_route::is_fact_reply(subject)
            && subject != image_subject)
            .then_some((subject, read.digest))
    });
    match checkout_prefix {
        Some("") => {
            reads::collect_reads(tree_reads, plant, status, cells).map_err(AdmitError::Unkept)
        }
        Some(prefix) => {
            let mut rebased = std::vec::Vec::new();
            for (subject, digest) in tree_reads {
                let text =
                    rebase_read_subject(prefix, subject).unwrap_or_else(|| str::to_owned(subject));
                rebased.push((text, digest));
            }
            reads::collect_reads(
                rebased.iter().map(|(s, d)| (s.as_str(), *d)),
                plant,
                status,
                cells,
            )
            .map_err(AdmitError::Unkept)
        }
        None => reads::pinned_reads(tree_reads).map_err(AdmitError::Unkept),
    }
}

/// The record `name` of a run that read `reads` and made `outputs`: how it ran, then the
/// outputs record ([`payload_parts`]); the out is the outputs' alone, so a reader moves only
/// when what it reads moves. Both encoding and record storage live on the heap so large
/// records never consume the worker's frame (rules 11 and 51). The one
/// maker of a script's record: the real run's and a test's runner's (engine_scripts.rs
/// `ScriptRunner`).
pub(crate) fn outputs_record(
    name: Name,
    reads: &[(Name, ContentId)],
    ran_as: RanAs,
    outputs: &blaze_build_script::outputs::Outputs,
    package: &str,
) -> Ran {
    let mut made = Record::new(name);
    made.reads.extend_from_slice(reads);
    let mut payload = Vec::new();
    payload.push(ran_as.wire_byte());
    outputs.encode_into(&mut payload);
    made.out = ContentId::of(OUT_DOMAIN, &payload[1..]);
    if let Err(error) = made.hand(payload) {
        return failed(
            "a build script's record refused its outputs",
            format_args!("the build script of {package}: {error}"),
            false,
        );
    }
    Ran::Made(made)
}

#[cfg(test)]
mod native_probe_tests {
    use super::{CheckedHexSlot, SharedCommandProbes};
    use crate::native_module_compile::Hex64;

    #[test]
    fn checked_probe_identity_replaces_and_clears_previous_snapshot() {
        let holder = SharedCommandProbes::new();
        assert!(holder.checked_dep_probe_hex.load().is_none());
        let prior = Hex64::from_bytes([1; 32]);
        let selected = Hex64::from_bytes([2; 32]);
        holder.publish_checked_dep_probe_hex(prior);
        holder.publish_checked_dep_probe_hex(selected);
        assert_eq!(holder.checked_dep_probe_hex.load(), Some(selected));
        holder.clear_checked_dep_probe_hex();
        assert!(holder.checked_dep_probe_hex.load().is_none());
    }

    #[test]
    fn checked_probe_identity_cannot_observe_a_partial_write() {
        let slot = CheckedHexSlot::new();
        let selected = Hex64::from_bytes([3; 32]);
        slot.publish_with_hook(selected, || assert!(slot.try_load_once().is_err()));
        assert_eq!(slot.load(), Some(selected));
    }
}
