//! The sweep follows what was read; nothing walks the checkout (drive.md, "The system side").
//!
//! The leaf table (the pointer file's second part, seal.rs) holds exactly what the last answer
//! read, as rows ([`Leaf`]): each source file the walk opened (a crate root, or a `mod x;` slot,
//! whose `x/mod.rs` probe rides in its row), each manifest the workspace's layout read or found
//! absent, and each directory it listed, by the digest of the names it was handed. A repeat
//! ([`Follow`]) stats those paths and nothing else: its cost is in proportion to what the build
//! reads, and a path no row names (`.venv`, `target`, a symlinked `.claude`) is never touched. A
//! file is read and hashed only when its [`Stamp`] does not prove it unchanged: unknown,
//! different, or racy (changed within the clock's granularity of the sweep). A directory is
//! listed again only when its own stamp moved. A new file matters only if something probes for
//! it, which is Rust's rule: a `mod x;` probes `x.rs` and `x/mod.rs`, a manifest's layout probes
//! the manifests and lists the directories it names.
//!
//! A cold run (no table) has nothing to follow: the layout discovers forward from the root
//! manifest (units.rs), and the drive opens each file as a record names it (`Effect::Open`,
//! [`probe_slot`], [`opened`]); each read or probe becomes a row ([`Rows`]). Stamps come from a [`Stamps`]
//! strategy (rule 78): [`FromMeta`] at the command edge.

use blaze_drive::{WireError, WireWhy};
pub(crate) use blaze_driver::edition::source_slot::{
    AT_BL, AT_MOD_RS, BOTH, MODULE, module_slot_stem,
};
pub(crate) use blaze_driver::edition::source_slot::{
    alternate_paths, both_id, real_path, real_path_parts, split_above,
};
use blaze_ids::ContentId;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use std::vec::Vec;

use crate::CliError;
use crate::home::{self, Older};
use crate::work::Unread;

/// Files in the runner's fact mount use absolute logical names. Checkout file observations
/// can only create relative names (engine_script_reads.rs `observed`). No part of a saved
/// question is ever opened as a host path.
pub(crate) const FACT_MOUNT: &str = "/blaze/facts/";
pub(crate) const REPLY_FILES: &str = "/blaze/facts/reply/";
pub(crate) const SHIM_FILE: &str = "/blaze/facts/bin/blaze-fact-shim";
pub(crate) const PINS_FILE: &str = "/blaze/facts/pins";
pub(crate) const EXECUTOR_FILE: &str = "/blaze/facts/executor";

/// The command reads the pins once, however many question files share them. These are the
/// same pins used by ScriptSetup::open before a script can receive a successful reply.
#[derive(Default)]
struct FactFiles<'a> {
    setting: Option<blaze_proc_macro::spawn_route::SpawnSetting>,
    exe_dir: Option<&'a str>,
    home: Option<&'a Path>,
    /// Host `$HOME` path string (for computing the Nix runtime closure identity on NixOS when a
    /// `cc-probe` leaf row is followed).
    home_path: Option<&'a str>,
    /// Lazy active SDK identity digest (`facts::sdk_id_digest`): resolved at most once when a
    /// `cc-probe` leaf row is actually followed (zero overhead on pure-Rust workspaces). Real
    /// SDK resolution failures propagate as `Err(CliError)` instead of substituting an empty SDK.
    sdk_digest: Option<&'a dyn Fn() -> Result<[u8; 32], CliError>>,
    cached_sdk: Option<[u8; 32]>,
}

/// Reads a sealed `c-probe/<64-hex>` record from the command's `.blaze` home capability after
/// verifying the subject's `(answerer, clang, sdk)` against the active command's hermetic answerer
/// (including the Nix runtime closure on NixOS), `pins/clang.json` host pin, and active SDK
/// identity, capping on-disk size before allocating.
fn read_c_probe_reply(
    home: Option<&Path>,
    parsed: blaze_build_script::facts::CcProbeSubject,
    key_hex: &str,
    active_answerer: &ContentId,
    active_sdk: &[u8; 32],
) -> Result<ContentId, CliError> {
    let Some(active_pin) = blaze_proc_macro::probe_clang::active_clang_pin(crate::graph::TRIPLE)
    else {
        return Ok(crate::engine_script_reads::NONE);
    };
    read_c_probe_reply_with(home, parsed, key_hex, active_answerer, &active_pin, active_sdk)
}

fn read_c_probe_reply_with(
    home: Option<&Path>,
    parsed: blaze_build_script::facts::CcProbeSubject,
    key_hex: &str,
    active_answerer: &ContentId,
    active_pin: &[u8; 32],
    active_sdk: &[u8; 32],
) -> Result<ContentId, CliError> {
    if parsed.answerer != *active_answerer
        || parsed.clang != *active_pin
        || parsed.sdk != *active_sdk
    {
        return Ok(crate::engine_script_reads::NONE);
    }
    let Some(dir) = home else {
        return Ok(crate::engine_script_reads::NONE);
    };
    if key_hex.len() != 64 || !key_hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Ok(crate::engine_script_reads::NONE);
    }
    let path = dir.join("build-script/records/c-probe").join(key_hex);
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(crate::engine_script_reads::NONE);
        }
        Err(error) => return Err(CliError::Fs(error)),
    };
    let len_u64 = match file.metadata() {
        Ok(meta) => meta.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(crate::engine_script_reads::NONE);
        }
        Err(error) => return Err(CliError::Fs(error)),
    };
    if len_u64 > blaze_proc_macro::probe_clang::MAX_RECORD_BYTES {
        return Ok(crate::engine_script_reads::NONE);
    }
    let mut raw = std::vec::Vec::with_capacity(len_u64 as usize);
    file.take(blaze_proc_macro::probe_clang::MAX_RECORD_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(CliError::Fs)?;
    if raw.len() as u64 > blaze_proc_macro::probe_clang::MAX_RECORD_BYTES {
        return Ok(crate::engine_script_reads::NONE);
    }
    let Some(body) = blaze_proc_macro::record::unseal_record(&raw) else {
        return Ok(crate::engine_script_reads::NONE);
    };
    let Ok(answer) = blaze_build_script::c_tasks_probe::decode_answer(body) else {
        return Ok(crate::engine_script_reads::NONE);
    };
    Ok(blaze_build_script::c_tasks_probe::canonical_reply_digest(&answer))
}

impl<'a> FactFiles<'a> {
    fn active_sdk_digest(&mut self) -> Result<[u8; 32], CliError> {
        if let Some(cached) = self.cached_sdk {
            return Ok(cached);
        }
        let digest = match self.sdk_digest {
            Some(resolve) => resolve()?,
            None => blaze_build_script::facts::sdk_id_digest(""),
        };
        self.cached_sdk = Some(digest);
        Ok(digest)
    }

    fn active_answerer_id(&self) -> Result<ContentId, CliError> {
        #[cfg(target_os = "linux")]
        {
            // Recompute live for every saved probe: the Nix runtime closure can change during a sweep.
            let id = match self.home_path {
                Some(home) if self.home.is_some() => {
                    blaze_proc_macro::probe_clang::HermeticClangProbe::strategy_id_for_home(
                        home,
                        crate::graph::TRIPLE,
                    )
                    .map_err(|_| CliError::Text {
                        what: "cannot compute active c-probe runtime closure identity",
                    })?
                    .unwrap_or_else(blaze_proc_macro::probe_clang::HermeticClangProbe::strategy_id)
                }
                _ => blaze_proc_macro::probe_clang::HermeticClangProbe::strategy_id(),
            };
            Ok(id)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(blaze_proc_macro::probe_clang::default_answerer_strategy_id())
        }
    }

    fn read(&mut self, path: &str) -> Result<ContentId, CliError> {
        if let Some(subject) = path.strip_prefix(REPLY_FILES) {
            if let Some(parsed) = blaze_build_script::facts::parse_cc_probe_subject(subject) {
                if let Some(key_hex) = subject.rsplit('\n').next() {
                    let active_sdk = self.active_sdk_digest()?;
                    let active_answerer = self.active_answerer_id()?;
                    return read_c_probe_reply(
                        self.home,
                        parsed,
                        key_hex,
                        &active_answerer,
                        &active_sdk,
                    );
                }
            }
        }
        if path == SHIM_FILE {
            #[cfg(test)]
            let fixture_image = TEST_FACT_INPUTS
                .with_borrow(|inputs| inputs.as_ref().and_then(|(_, image)| image.clone()));
            let installed = || {
                #[cfg(test)]
                if let Some(image) = fixture_image {
                    return Ok::<_, CliError>(image);
                }
                if let Some(dir) = self.exe_dir {
                    return Ok::<_, CliError>(
                        std::path::Path::new(dir).join(blaze_build_script::fact_shim::SHIM_NAME),
                    );
                }
                let exe = std::env::current_exe().map_err(|_| CliError::Text {
                    what: "cannot locate blaze to follow the native fact shim image",
                })?;
                let dir = exe.parent().ok_or_else(|| CliError::Text {
                    what: "blaze has no parent folder for its native fact shim",
                })?;
                Ok::<_, CliError>(dir.join(blaze_build_script::fact_shim::SHIM_NAME))
            };
            let shim = installed()?;
            return match blaze_proc_macro::native_facts::image_digest(&shim) {
                Ok(digest) => Ok(digest),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    Ok(crate::engine_script_reads::NONE)
                }
                Err(error) => Err(CliError::FactShim { kind: error.kind() }),
            };
        }
        use blaze_proc_macro::fact_pins::{FactNow, command_spawn_setting, fact_now};
        let setting = if let Some(setting) = &mut self.setting {
            setting
        } else {
            let from_host = || {
                command_spawn_setting(crate::graph::TRIPLE)
                .map_err(|_| CliError::Text { what: "cannot obtain the command's pinned userland and clang setting to replay a build-script fact" })
            };
            #[cfg(test)]
            let read = TEST_FACT_INPUTS
                .with_borrow(|inputs| {
                    inputs.as_ref().map(|(pins, _)| {
                        blaze_proc_macro::spawn_route::SpawnSetting::facts_only(pins.clone())
                    })
                })
                .map_or_else(from_host, Ok)?;
            #[cfg(not(test))]
            let read = from_host()?;
            self.setting.insert(read)
        };
        if path == PINS_FILE {
            return Ok(blaze_proc_macro::native_facts::pins_digest(setting.pins.as_ref()));
        }
        if path == EXECUTOR_FILE {
            return Ok(setting.executor_id().unwrap_or(crate::engine_script_reads::NONE));
        }
        let subject = path.strip_prefix(REPLY_FILES).ok_or_else(|| CliError::Text {
            what: "unknown file in the saved build-script fact mount",
        })?;
        match fact_now(subject, setting.pins.as_ref()) {
            FactNow::Answer(Some(answer)) => Ok(answer),
            FactNow::Answer(None) | FactNow::NoPins => Ok(crate::engine_script_reads::NONE),
            FactNow::NotAFact => Err(CliError::Text {
                what: "saved build-script reply names no question in the pinned fact table",
            }),
        }
    }
}

#[cfg(test)]
type TestFactInputs = (blaze_proc_macro::spawn_route::FactPins, Option<std::path::PathBuf>);
#[cfg(test)]
std::thread_local! {
    static TEST_FACT_INPUTS: core::cell::RefCell<Option<TestFactInputs>> = const { core::cell::RefCell::new(None) };
}
#[cfg(test)]
pub(crate) fn with_fact_inputs<R>(
    pins: &blaze_proc_macro::spawn_route::FactPins,
    image: Option<&std::path::Path>,
    run: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<TestFactInputs>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_FACT_INPUTS.set(self.0.take());
        }
    }
    let _restore = Restore(
        TEST_FACT_INPUTS.replace(Some((pins.clone(), image.map(std::path::Path::to_owned)))),
    );
    run()
}

/// What a stat says of a file, enough to prove it unchanged when every part is equal: git's
/// index fields less the mode and owner, which a content id does not depend on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Stamp {
    pub(crate) len: u64,
    /// The last change of the content, and of the inode, in ns since the epoch.
    pub(crate) mtime_ns: u64,
    pub(crate) ctime_ns: u64,
    pub(crate) ino: u64,
    pub(crate) dev: u64,
}

/// File facts returned by checkout sources, including test-backed virtual files.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stat {
    pub(crate) dir: bool,
    pub(crate) len: u64,
    pub(crate) stamp: Option<Stamp>,
}

impl Stamp {
    /// Bytes in a leaf row.
    const BYTES: usize = 40;

    /// The stamp proves the content only when its last change is more than `granularity` before
    /// the sweep began: a change after the stat, in the same tick, would leave the stamp equal.
    pub(crate) fn settled(self, swept_at_ns: u64, granularity_ns: u64) -> bool {
        self.mtime_ns.max(self.ctime_ns).saturating_add(granularity_ns) < swept_at_ns
    }

    fn put(self, out: &mut Vec<u8>) {
        for part in [self.len, self.mtime_ns, self.ctime_ns, self.ino, self.dev] {
            out.extend_from_slice(&part.to_le_bytes());
        }
    }

    fn get(bytes: &[u8]) -> Option<Stamp> {
        let mut words = bytes.chunks_exact(8);
        let mut part = || {
            let [a, b, c, d, e, f, g, h] = *words.next()? else { return None };
            Some(u64::from_le_bytes([a, b, c, d, e, f, g, h]))
        };
        Some(Stamp {
            len: part()?,
            mtime_ns: part()?,
            ctime_ns: part()?,
            ino: part()?,
            dev: part()?,
        })
    }
}

/// Where a sweep's stamps come from, and the clock they are on.
pub(crate) trait Stamps {
    /// The stamp of what is at `path`, whose stat gave `meta`; `None` when unknown.
    fn stamp(&self, path: &str, meta: &Stat) -> Option<Stamp>;
    /// When the sweep began, on the stamps' clock.
    fn swept_at_ns(&self) -> u64;
    /// The coarsest step of the stamps' clock.
    fn granularity_ns(&self) -> u64;
}

/// Filesystem stamps compared against Unix wall-clock nanoseconds captured as the sweep begins.
#[derive(Clone, Copy)]
pub(crate) struct FromMeta {
    pub(crate) swept_at_ns: u64,
}

impl FromMeta {
    pub(crate) fn now() -> FromMeta {
        FromMeta {
            swept_at_ns: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
                .min(u128::from(u64::MAX)) as u64,
        }
    }
}

impl Stamps for FromMeta {
    fn stamp(&self, _: &str, meta: &Stat) -> Option<Stamp> {
        meta.stamp.filter(|it| it.ino != 0)
    }

    fn swept_at_ns(&self) -> u64 {
        self.swept_at_ns
    }

    fn granularity_ns(&self) -> u64 {
        // Linux's file times step with the kernel's tick (`current_time`, up to 10 ms at
        // HZ=100); APFS's in ns. Use the coarser bound on all filesystems.
        10_000_000
    }
}

/// A file's content id: re-exported from `blaze_zir::FILE_ITEMS_DOMAIN` (one digest of a file in
/// the tree, single canonical home per Rule 30).
pub(crate) const FILE_DOMAIN: &str = blaze_zir::FILE_ITEMS_DOMAIN;

/// One copy of a verified spelling, shared by the sweep and the request's outline.
#[derive(Clone)]
pub(crate) struct SourceSnapshot {
    pub(crate) digest: ContentId,
    pub(crate) text: String,
}

impl SourceSnapshot {
    fn new(digest: ContentId, text: &str) -> Self {
        Self { digest, text: String::from(text) }
    }

    pub(crate) fn verified(path: &str, digest: ContentId, text: &str) -> Self {
        cached_source(path.as_bytes(), |id| id == digest).unwrap_or_else(|| Self::new(digest, text))
    }
}

// Region outlines consume the sweep's digest but do not retain the spelling. Bridge the
// interval to the first reader with a bounded cache. A path selects candidates only. Even
// concurrent checkouts at the same path must match the exact edition-bound source digest.
struct SourceBucket {
    bytes: usize,
    entries: Vec<(ContentId, SourceSnapshot)>,
}

const BUCKET_BYTES: usize = 1 << 20;
const BUCKET_ENTRIES: usize = 256;
static SOURCES: [parking_lot::Mutex<SourceBucket>; 256] =
    [const { parking_lot::Mutex::new(SourceBucket { bytes: 0, entries: Vec::new() }) }; 256];

fn remember_source(path: &str, digest: ContentId, data: &[u8]) {
    if !edition::is_source_path(path) || data.len() > BUCKET_BYTES {
        return;
    }
    let Ok(text) = core::str::from_utf8(data) else { return };
    let id = blaze_drive::Name::file(path.as_bytes()).subject;
    let Some(source_bucket) = SOURCES.get(usize::from(id.0[0])) else { return };
    let mut bucket = source_bucket.lock();
    if bucket.entries.iter().any(|(key, source)| *key == id && source.digest == digest) {
        return;
    }
    let mut expired = 0;
    let mut retained = bucket.bytes;
    for (_, source) in bucket.entries.iter() {
        if retained + text.len() <= BUCKET_BYTES && bucket.entries.len() - expired < BUCKET_ENTRIES
        {
            break;
        }
        retained -= source.text.as_str().len();
        expired += 1;
    }
    drop(bucket.entries.drain(..expired));
    bucket.bytes = retained + text.len();
    bucket.entries.push((id, SourceSnapshot::new(digest, text)));
}

fn cached_source(path: &[u8], matches: impl Fn(ContentId) -> bool) -> Option<SourceSnapshot> {
    let id = blaze_drive::Name::file(path).subject;
    let bucket = SOURCES.get(usize::from(id.0[0]))?.lock();
    bucket
        .entries
        .iter()
        .rev()
        .find_map(|(key, source)| (*key == id && matches(source.digest)).then(|| source.clone()))
}

pub(crate) fn outlined_source(one: &crate::engine_tasks::Outlined) -> Option<SourceSnapshot> {
    cached_source(&one.path, |digest| {
        crate::engine_tasks::edition_source(digest, one.edition) == one.source
    })
}

const LISTING_DOMAIN: &str = "blaze-cli listing 1";
const UNITS_SOURCE_DOMAIN: &str = "blaze-cli units source 2";

/// What a row is of.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) enum LeafKind {
    /// A source file the walk opened, by the path its part names: a crate root, or a `mod x;`
    /// slot `x.rs` ([`MODULE`]).
    Slot = 0,
    /// A manifest the layout read or probed.
    Manifest = 1,
    /// A directory the layout listed: the digest of the names it was handed ([`list_dir`]).
    Listing = 2,
    /// A directory under blaze's folder in the home (`<home>/.blaze`), by its path there: the
    /// proc-macro module store's listing ([`crate::macros::MODULE_LISTING`]), whose names are
    /// the modules there by identity (each renamed into place whole). A fact the answer reads
    /// outside the checkout: in the units' source, so the certificate and the dependency
    /// graph's source move when a module comes or goes, and a `MacroModule` lookup that found
    /// none is a filed failure asked again only then ([`read_home_listing`]).
    HomeListing = 3,
    /// A workspace member proc-macro crate's folder, whole (macro_files.rs): its id is
    /// `blaze_proc_macro::module::files_digest` of every file under it, the digest its module
    /// key holds. In the units' source, so an edit of any of its files moves the dependency
    /// graph's source and each `MacroModule` part's. No stamp of its own: it stands while every
    /// [`LeafKind::MacroFile`] and [`LeafKind::MacroFolder`] row beneath it does
    /// (`macro_files::proven`), so an unchanged crate is read no byte.
    MacroFiles = 4,
    /// A file of a member proc-macro crate: its stamp and its id (`FILE_DOMAIN`), read with the
    /// crate's digest from one read; followed as a manifest is.
    MacroFile = 5,
    /// A folder of a member proc-macro crate: its stamp and the [`listing_id`] of the entries
    /// the files digest walks (`macro_files::walked`); followed as a listing is, so a file made
    /// or removed beneath the crate moves a row.
    MacroFolder = 6,
    /// A checkout file or a file of the runner's [`FACT_MOUNT`]: its id the answer the run saw,
    /// the file's bytes as the sandbox digests them (engine_script_reads.rs). The script reads
    /// its `Given` cell; nothing of the layout does, so it moves no layout.
    ScriptFile = 7,
    /// A checkout folder a member's build script listed (`dir:`): its id the sandbox's listing
    /// answer, every entry one level (engine_script_reads.rs).
    ScriptListing = 8,
    /// A checkout path a member's build script stat'd (`stat:`): its id its kind, and a file's
    /// size; a folder's does not depend on what is in it (engine_script_reads.rs).
    ScriptStat = 9,
    /// A git fact a member's build script asked (`git:`): its id the answer the run saw, as the
    /// sandbox digests it (engine_script_reads.rs `ReadKind::Git`). Read from `.git` files the
    /// journal may not see, so it is always followed (journal_sweep.rs).
    ScriptGit = 10,
    /// Active dependency build-script probe/pin identity (`DepProbeIdentity`, `POST_GRAPH_MACRO`
    /// flag), recorded ONLY when the workspace has at least one probe-dependent `MacroModule`.
    /// Always followed so certificate hits validate live derived-fact pins / SDK / Linux clang
    /// runtime closure AND populate `SharedCommandProbes` for start-time runners
    /// (`run`/`test`/`export`), while workspaces without probe-dependent `MacroModule`s emit no
    /// row and pay zero overhead.
    DepProbes = 11,
}

/// Virtual path name of the single `LeafKind::DepProbes` row in a pointer's leaf table.
pub(crate) const DEP_PROBES_LEAF: &str = "native-dep-probes";

/// Records the active dependency-probe identity leaf onto `rows` (`POST_GRAPH_MACRO` so it
/// invalidates certificates and ready wakes on drift without invalidating `Stood` graph read-back).
pub(crate) fn record_dep_probes(rows: &mut Rows, id: ContentId) {
    rows.push(LeafKind::DepProbes, POST_GRAPH_MACRO, DEP_PROBES_LEAF, None, id);
}

impl LeafKind {
    const fn tag(self) -> u8 {
        match self {
            Self::Slot => 0,
            Self::Manifest => 1,
            Self::Listing => 2,
            Self::HomeListing => 3,
            Self::MacroFiles => 4,
            Self::MacroFile => 5,
            Self::MacroFolder => 6,
            Self::ScriptFile => 7,
            Self::ScriptListing => 8,
            Self::ScriptStat => 9,
            Self::ScriptGit => 10,
            Self::DepProbes => 11,
        }
    }

    /// Exactly the observations served by SourceTree::follow_leaf. Native scripts
    /// read a separately projected, writable directory, even on GitHub runs.
    pub(crate) fn in_snapshot(self, path: &str) -> bool {
        matches!(self, Self::Slot | Self::Manifest | Self::MacroFile | Self::Listing)
            && !path.starts_with('/')
            && split_above(path).is_none()
    }

    /// A row a build script's read made: followed by engine_script_reads.rs `now`, read by a
    /// `Given` cell and never by the layout.
    pub(crate) fn by_script(self) -> bool {
        matches!(
            self,
            LeafKind::ScriptFile
                | LeafKind::ScriptListing
                | LeafKind::ScriptStat
                | LeafKind::ScriptGit
        )
    }
}

/// Nothing is there: a probe that came back absent. Its stamp is none and its id zeros.
pub(crate) const ABSENT: u8 = 4;
/// Set on a `ScriptFile` / `ScriptStat` / `ScriptListing` row when every path component from
/// the checkout root to this path was verified not to be a symlink, so the journal's own reach
/// (`Index::reaches`) suffices instead of re-reading every script file on unrelated edits.
pub(crate) const DIRECT_PATH: u8 = 16;
/// Set on post-graph `MacroFiles` / `MacroFile` / `MacroFolder` rows emitted for `[patch.*]`
/// path closures reached by registry/git proc-macro crates (units.rs `emit_proc_macro_lock_files`).
/// Those rows are excluded from `units_source` and do not set `layout_moved`, so editing them
/// preserves `Stood` graph read-back while still appearing in `Followed::changed` so the
/// affected `MacroModule` task updates on the phase path.
pub(crate) const POST_GRAPH_MACRO: u8 = 32;

/// One row: what was read (or probed) at a path, and how it was.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Leaf {
    pub(crate) kind: LeafKind,
    pub(crate) flags: u8,
    /// The path's index in its table's names.
    pub(crate) path: u32,
    pub(crate) stamp: Option<Stamp>,
    pub(crate) id: ContentId,
}

impl Leaf {
    pub(crate) fn absent(&self) -> bool {
        self.flags & ABSENT != 0
    }

    /// Whether this row is a post-graph `MacroFiles` / `MacroFile` / `MacroFolder` row excluded
    /// from `units_source` and `layout_moved`.
    pub(crate) fn post_graph_macro(&self) -> bool {
        self.flags & POST_GRAPH_MACRO != 0
    }

    /// What a reader of the row sees: the flags that say where it was found, and the id.
    pub(crate) fn state(&self) -> (u8, ContentId) {
        (self.flags & (AT_MOD_RS | ABSENT | BOTH | AT_BL), self.id)
    }
}

/// A bug the sweep's test plants, to show the test catches it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Plant {
    None,

    /// A probe that came back absent is taken as still absent, unstatted: a file created at a
    /// probed path is missed.
    AbsentForgotten,
}

/// UTF-8 runs and their contiguous 32-bit offsets.
pub(crate) struct CapTexts {
    bytes: std::vec::Vec<u8>,
    // Bound the count as well as each offset, even for a run of empty strings.
    ends: std::vec::Vec<u32>,
}

impl CapTexts {
    pub(crate) fn new() -> Self {
        Self { bytes: Vec::new(), ends: Vec::new() }
    }

    pub(crate) fn len(&self) -> usize {
        self.ends.len()
    }

    pub(crate) fn try_push(&mut self, text: &str) -> Result<u32, &'static str> {
        let end = self
            .bytes
            .len()
            .checked_add(text.len())
            .and_then(|end| u32::try_from(end).ok())
            .ok_or("sweep text exceeds 4 GiB")?;
        let index = u32::try_from(self.len()).map_err(|_| "too many sweep text entries")?;
        self.ends.try_reserve(1).map_err(|_| "cannot reserve sweep text offsets")?;
        self.bytes.try_reserve(text.len()).map_err(|_| "cannot reserve sweep text bytes")?;
        self.bytes.extend_from_slice(text.as_bytes());
        self.ends.push(end);
        Ok(index)
    }

    pub(crate) fn push(&mut self, text: &str) -> u32 {
        self.try_push(text).expect("cannot append to the sweep text table")
    }

    pub(crate) fn get(&self, i: usize) -> Option<&str> {
        let end = (*self.ends.get(i)?) as usize;
        let start = if i == 0 { 0 } else { (*self.ends.get(i - 1)?) as usize };
        let bytes = self.bytes.get(start..end)?;
        match core::str::from_utf8(bytes) {
            Ok(text) => Some(text),
            Err(_) => None,
        }
    }

    /// Only for indices returned by this table's push. Layout IDs use get.
    pub(crate) fn text(&self, index: usize) -> &str {
        match self.get(index) {
            Some(text) => text,
            None => unreachable!("invalid sweep text index {index}"),
        }
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = &str> {
        (0..self.len()).map(|i| self.text(i))
    }
}

/// Sweep rows, with paths stored separately in one buffer.
pub(crate) struct Rows {
    pub(crate) names: CapTexts,
    pub(crate) rows: Vec<Leaf>,
    /// The checkout's workspace, when this request read its lock's bytes (the layout's
    /// [`read_manifest`] of it, or the follow of its row when its stamp did not prove it): what
    /// the save keys the home's bases by (engine_answer.rs `BASES_ROOT`). `None` when the lock
    /// was not read, or names no path package.
    pub(crate) workspace: Option<crate::engine_answer::Workspace>,
}

/// The checkout's lock, at its root: the one manifest row whose bytes name the workspace.
const LOCK_ROW: &str = "Cargo.lock";

impl Rows {
    pub(crate) fn new() -> Rows {
        Rows { names: CapTexts::new(), rows: Vec::new(), workspace: None }
    }

    /// Whether `path` names the workspace's `Cargo.lock` (at root or under a widened/nested manifest dir).
    fn is_lock_row(path: &str) -> bool {
        path == LOCK_ROW || path.ends_with("/Cargo.lock")
    }

    /// The workspace of the lock read as `text`, when `path` is the checkout's lock.
    fn lock_read(&mut self, path: &str, text: &[u8]) {
        if Self::is_lock_row(path) {
            self.workspace = crate::engine_answer::Workspace::of_lock(text);
        }
    }

    /// The workspace of the members' own lock (graph.rs `members_lock`), for a layout that reads
    /// no `Cargo.lock` (nothing outside the workspace, units.rs `lay`).
    pub(crate) fn members_read(&mut self, members_lock: &[u8]) {
        self.workspace = crate::engine_answer::Workspace::of_lock(members_lock);
    }

    /// The id of the checkout's lock row, when there is one and a file was there.
    pub(crate) fn lock_id(&self) -> Option<ContentId> {
        self.rows
            .iter()
            .rev()
            .find(|leaf| {
                leaf.kind == LeafKind::Manifest
                    && Self::is_lock_row(self.path(leaf))
                    && !leaf.absent()
            })
            .map(|leaf| leaf.id)
    }

    pub(crate) fn path(&self, leaf: &Leaf) -> &str {
        self.names.text(leaf.path as usize)
    }

    pub(crate) fn push(
        &mut self,
        kind: LeafKind,
        flags: u8,
        path: &str,
        stamp: Option<Stamp>,
        id: ContentId,
    ) {
        let path = self.names.push(path);
        self.rows.push(Leaf { kind, flags, path, stamp, id });
    }

    /// The rows of `kind`, in (path) order.
    pub(crate) fn of(&self, kind: LeafKind) -> impl Iterator<Item = &Leaf> + '_ {
        self.rows.iter().filter(move |leaf| leaf.kind == kind)
    }

    /// Removes all [`LeafKind::HomeListing`] rows from `self` when no `MacroModule` lookup failed
    /// during the command, so newly self-compiled modules in shared `~/.blaze/*/modules` never
    /// invalidate certificates or `Stood` across workspaces.
    pub(crate) fn remove_home_listings(&mut self) {
        self.rows.retain(|leaf| leaf.kind != LeafKind::HomeListing);
    }
}

/// The units' source: every manifest and listing row (path, where found, id), in path order.
/// What the layout read: equal sources, equal layouts.
pub(crate) fn units_source<'r>(rows: impl Iterator<Item = (&'r str, &'r Leaf)>) -> ContentId {
    let mut sorted = std::vec::Vec::new();
    // A build script's read is a cell its script reads, and a post-graph macro closure row is
    // tracked per `MacroModule` task: neither enters the layout's source.
    sorted.extend(rows.filter(|(_, leaf)| {
        leaf.kind != LeafKind::Slot && !leaf.kind.by_script() && !leaf.post_graph_macro()
    }));
    sorted.sort_unstable_by(|a, b| (a.1.kind, a.0).cmp(&(b.1.kind, b.0)));
    let mut h = blaze_ids::Hasher::new(UNITS_SOURCE_DOMAIN);
    for (path, leaf) in sorted.iter() {
        let (flags, id) = leaf.state();
        h.update(&[leaf.kind.tag(), flags]).part(path.as_bytes()).update(&id.0);
    }
    h.finish()
}

/// What is at `path`: the stamp (settled, else none) and the content id, reusing `old`'s id when
/// its stamp proves the file unchanged; `None` when no file is there (a directory is none).
/// The stat comes before the read: `bytes` holds what was read, whenever one was.
pub(crate) fn look(
    root: &Path,
    stamps: &impl Stamps,
    plant: Plant,
    path: &str,
    old: Option<(Stamp, ContentId)>,
    bytes: &mut std::vec::Vec<u8>,
) -> Result<Option<(Option<Stamp>, ContentId)>, CliError> {
    match file_meta(root, path)? {
        None => Ok(None),
        Some(meta) => Ok(look_at(root, stamps, plant, path, &meta, old, bytes)?),
    }
}

fn checkout_path(root: &Path, path: &str) -> Result<std::path::PathBuf, Unread> {
    if path.is_empty()
        || Path::new(path).is_absolute()
        || (split_above(path).is_none()
            && path.split('/').any(|part| matches!(part, "" | "." | "..")))
    {
        return Err(Unread::Fs(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid checkout-relative path",
        )));
    }
    Ok(root.join(path))
}

fn metadata_stat(meta: &std::fs::Metadata) -> Stat {
    #[cfg(unix)]
    let stamp = {
        use std::os::unix::fs::MetadataExt;
        let ns = |secs: i64, nanos: i64| {
            u64::try_from(secs)
                .unwrap_or(0)
                .saturating_mul(1_000_000_000)
                .saturating_add(u64::try_from(nanos).unwrap_or(0))
        };
        Some(Stamp {
            len: meta.len(),
            mtime_ns: ns(meta.mtime(), meta.mtime_nsec()),
            ctime_ns: ns(meta.ctime(), meta.ctime_nsec()),
            ino: meta.ino(),
            dev: meta.dev(),
        })
    };
    #[cfg(not(unix))]
    let stamp = None;
    Stat { dir: meta.is_dir(), len: meta.len(), stamp }
}

/// Stats a checkout-relative path or canonical above-checkout path (`"../../far/code.rs"`).
/// Returns `Ok(None)` when absent or past the filesystem top.
pub(crate) fn stat_checkout_entry(root: &Path, path: &str) -> Result<Option<Stat>, Unread> {
    if let Some(tree) = crate::source_tree::active_source_tree() {
        if let crate::source_tree::Lookup::Hit(meta) = tree.stat(path) {
            return Ok(meta);
        }
    }
    let path = checkout_path(root, path)?;
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(metadata_stat(&meta))),
        Err(error)
            if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
        {
            Ok(None)
        }
        Err(error) => Err(Unread::Fs(error)),
    }
}

/// Only `Ok(None)` permits a disk read. Absence in a complete tree is authoritative.
pub(crate) fn read_active_tree(
    path: &str,
    into: &mut std::vec::Vec<u8>,
) -> Result<Option<usize>, Unread> {
    use crate::source_tree::Lookup;
    let Some(tree) = crate::source_tree::active_source_tree() else { return Ok(None) };
    match tree.read_file(path, into).map_err(Unread::Fs)? {
        Lookup::Hit(Some(n)) => Ok(Some(n)),
        Lookup::Hit(None) => Err(Unread::Fs(io::ErrorKind::NotFound.into())),
        Lookup::Miss => Ok(None),
    }
}

/// Reads all bytes of a checkout-relative path or canonical above-checkout path
/// (`"../../far/code.rs"`) into `into`.
pub(crate) fn read_checkout_file(
    root: &Path,
    path: &str,
    into: &mut std::vec::Vec<u8>,
) -> Result<usize, Unread> {
    if let Some(n) = read_active_tree(path, into)? {
        return Ok(n);
    }
    let file = checkout_path(root, path)?;
    if edition::is_source_path(path) {
        if let Some(inputs) = crate::multi_target::active() {
            return Ok(inputs.read_source(root, Path::new(path), into)?);
        }
    }
    let read = std::fs::read(file)?;
    let n = read.len();
    into.extend_from_slice(&read);
    Ok(n)
}

/// The stat of the file at `path`; `None` when no file is there (a directory is none). Its
/// errors, and [`look_at`]'s and [`slot_now`]'s, are [`Unread`]: `Send`, so a pool worker
/// opens a slot.
fn file_meta(root: &Path, path: &str) -> Result<Option<Stat>, Unread> {
    Ok(stat_checkout_entry(root, path)?.filter(|meta| !meta.dir))
}

/// [`look`], its stat `meta` taken.
fn look_at(
    root: &Path,
    stamps: &impl Stamps,
    plant: Plant,
    path: &str,
    meta: &Stat,
    old: Option<(Stamp, ContentId)>,
    bytes: &mut std::vec::Vec<u8>,
) -> Result<Option<(Option<Stamp>, ContentId)>, Unread> {
    let _ = checkout_path(root, path)?;
    let seen = stamps.stamp(path, meta);
    let stamp = match plant {
        Plant::None | Plant::AbsentForgotten => {
            seen.filter(|it| it.settled(stamps.swept_at_ns(), stamps.granularity_ns()))
        }
    };
    if let (Some(now), Some((was, id))) = (stamp, old) {
        if now == was {
            return Ok(Some((stamp, id)));
        }
    }
    bytes.truncate(0);
    match read_checkout_file(root, path, bytes) {
        Ok(_) => {
            let digest = ContentId::of(FILE_DOMAIN, bytes.as_slice());
            remember_source(path, digest, bytes.as_slice());
            Ok(Some((stamp, digest)))
        }
        // A symbolic link to a directory: no file.
        Err(Unread::Fs(error))
            if matches!(error.kind(), io::ErrorKind::IsADirectory | io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The two conflicting candidate files currently present on disk for a [`BOTH`] module slot.
/// Falls back to `(slot, x/mod.rs)` if disk state changed between sweep and outline.
pub(crate) fn both_paths<'s>(
    root: &Path,
    slot: &'s str,
) -> Result<(Cow<'s, str>, Cow<'s, str>), Unread> {
    let [mod_rs, bl, mod_bl] = alternate_paths(slot);
    let mut first = None;
    for candidate in [bl, Cow::Borrowed(slot), mod_bl, mod_rs] {
        if file_meta(root, &candidate)?.is_some() {
            if let Some(previous) = first {
                return Ok((previous, candidate));
            }
            first = Some(candidate);
        }
    }
    Ok((Cow::Borrowed(slot), real_path(slot, AT_MOD_RS)))
}

/// Where a slot is today: its flags and stamp and id, or absent. `old` is its last row.
fn slot_now(
    root: &Path,
    stamps: &impl Stamps,
    plant: Plant,
    slot: &str,
    module: bool,
    old: Option<&Leaf>,
    bytes: &mut std::vec::Vec<u8>,
) -> Result<(u8, Option<Stamp>, ContentId), Unread> {
    let was = |at_mod_rs: bool, at_bl: bool| {
        old.filter(|leaf| {
            !leaf.absent()
                && leaf.flags & BOTH == 0
                && (leaf.flags & AT_MOD_RS != 0) == at_mod_rs
                && (leaf.flags & AT_BL != 0) == at_bl
        })
        .and_then(|leaf| leaf.stamp.map(|stamp| (stamp, leaf.id)))
    };
    let base = if module { MODULE } else { 0 };
    let absent = (base | ABSENT, None, ContentId([0; 32]));
    let rs = file_meta(root, slot)?;
    if !module {
        return Ok(match rs {
            Some(meta) => {
                match look_at(root, stamps, plant, slot, &meta, was(false, false), bytes)? {
                    Some((stamp, id)) => (base, stamp, id),
                    None => absent,
                }
            }
            None => absent,
        });
    }
    // The planted bug: a probe absent last time is not looked at again.
    let forgotten = plant == Plant::AbsentForgotten
        && old.map_or(false, |leaf| leaf.flags & (AT_MOD_RS | AT_BL | BOTH) == 0);
    let [mod_rs, bl, mod_bl] = alternate_paths(slot);
    let (at_mod_rs, at_bl, at_mod_bl) = match forgotten {
        true => (None, None, None),
        false => (file_meta(root, &mod_rs)?, file_meta(root, &bl)?, file_meta(root, &mod_bl)?),
    };
    // Each probe stats; only the one file found is read (and only when its stamp does not
    // prove it). Two or more found is the finding whatever they hold: none is read.
    let mut hit: Option<(&str, Stat, bool, bool)> = None;
    let mut hits = 0u8;
    let mut mask = 0u8;
    for (bit, (path, meta, is_mod, is_bl)) in [
        (slot, rs, false, false),
        (mod_rs.as_ref(), at_mod_rs, true, false),
        (bl.as_ref(), at_bl, false, true),
        (mod_bl.as_ref(), at_mod_bl, true, true),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(meta) = meta {
            mask |= 1u8 << bit;
            hits += 1;
            if hits == 1 {
                hit = Some((path, meta, is_mod, is_bl));
            }
        }
    }
    if hits >= 2 {
        return Ok((base | BOTH, None, both_id(slot, mask)));
    }
    let found = match hit {
        Some((path, meta, is_mod, is_bl)) => {
            let extra = (if is_mod { AT_MOD_RS } else { 0 }) | (if is_bl { AT_BL } else { 0 });
            look_at(root, stamps, plant, path, &meta, was(is_mod, is_bl), bytes)?
                .map(|(stamp, id)| (base | extra, stamp, id))
        }
        None => None,
    };
    Ok(found.unwrap_or(absent))
}

/// A slot's flags, stamp and id as requested by the drive (`Effect::Open`).
pub(crate) fn probe_slot(
    root: &Path,
    stamps: &impl Stamps,
    slot: &str,
    module: bool,
) -> Result<Probed, Unread> {
    let mut bytes = std::vec::Vec::new();
    slot_now(root, stamps, Plant::None, slot, module, None, &mut bytes)
}

/// A slot's flags, stamp and id, as [`slot_now`] found them.
pub(crate) type Probed = (u8, Option<Stamp>, ContentId);

/// A probed slot's row, pushed onto `rows`; its id, or none when nothing is there.
pub(crate) fn opened(slot: &str, (flags, stamp, id): Probed, rows: &mut Rows) -> Option<ContentId> {
    rows.push(LeafKind::Slot, flags, slot, stamp, id);
    (flags & ABSENT == 0).then_some(id)
}

/// The manifest at `path` for the layout: its text into `text` and its row onto `rows`; `false`
/// when none is there.
pub(crate) fn read_manifest(
    root: &Path,
    stamps: &impl Stamps,
    path: &str,
    rows: &mut Rows,
    text: &mut std::vec::Vec<u8>,
) -> Result<bool, CliError> {
    match look(root, stamps, Plant::None, path, None, text)? {
        Some((stamp, id)) => {
            rows.push(LeafKind::Manifest, 0, path, stamp, id);
            // No `old` was given: the bytes were read, so `text` holds them.
            rows.lock_read(path, text.as_slice());
            Ok(true)
        }
        None => {
            rows.push(LeafKind::Manifest, ABSENT, path, None, ContentId([0; 32]));
            Ok(false)
        }
    }
}
/// The ignore file of blaze's folder in the checkout's root, made by the first command (print.rs
/// `ensure_checkout_ignore`) so its state stays out of the checkout's git status.
pub(crate) const HOME_IGNORE: &str = blaze_paths::checkout::GITIGNORE;
/// git's entry in the checkout's root: a directory in a clone, a file (`gitdir: ...`) in a
/// worktree or a submodule. Not listed, whichever it is.
pub(crate) const GIT: &str = ".git";
/// The tag cargo writes in its build directory in the checkout's root
/// (`Workspace::default_target_dir`, the root joined with `target`): a `target` holding it whose
/// first bytes are the Cache Directory Tagging signature is cargo's, no package's, and not
/// listed; any other `target` is a package's folder (blaze_build_script::served, rule 4).
pub(crate) const TARGET_TAG: &str = "target/CACHEDIR.TAG";

/// Whether the root's `target` is cargo's build directory: the first bytes of
/// [`TARGET_TAG`], as many as the signature has (blaze_build_script::served::tagged). Read inside
/// the root's listing, so the listing's row moves when the tag comes or goes. No tag (or no
/// `target`): `false`.
pub(crate) fn cargo_target_tagged(root: &Path) -> Result<bool, CliError> {
    use blaze_build_script::served::{CACHEDIR_SIGNATURE, tagged};
    use std::io::Read;
    let file = match std::fs::File::open(root.join(TARGET_TAG)) {
        Ok(file) => file,
        Err(error)
            if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    let mut head = std::vec::Vec::new();
    file.take(CACHEDIR_SIGNATURE.len() as u64).read_to_end(&mut head).map_err(CliError::Fs)?;
    Ok(tagged(Some(&head)))
}

pub(crate) fn list_dir(root: &Path, dir: &str) -> Result<Option<Listing>, CliError> {
    let mut listing = Listing::new();
    if let Some(tree) = crate::source_tree::active_source_tree() {
        if let crate::source_tree::Lookup::Hit(entries_opt) = tree.list_dir(dir) {
            let Some(entries) = entries_opt else {
                return Ok(None);
            };
            let last = dir.rsplit('/').next().unwrap_or(dir);
            for (name, is_dir) in entries {
                if wanted(last, &name, is_dir, false) {
                    listing.try_push(&name, is_dir)?;
                }
            }
            return Ok(Some(listing));
        }
    }
    let path = if dir.is_empty() { root.to_path_buf() } else { checkout_path(root, dir)? };
    let listed = match std::fs::read_dir(path) {
        Ok(entries) => entries.collect::<io::Result<std::vec::Vec<_>>>().map_err(CliError::Fs)?,
        Err(error)
            if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(CliError::Fs(error)),
    };
    // Only the root's listing asks: only there is a `target` cargo's.
    let target_tagged = dir.is_empty() && cargo_target_tagged(root)?;
    let last = dir.rsplit('/').next().unwrap_or(dir);
    let mut listed = listed;
    listed.sort_unstable_by_key(|entry| entry.file_name());
    for entry in listed {
        let name = entry.file_name();
        let Some(first) = name.to_str() else { continue };
        let kind = entry.file_type().map_err(CliError::Fs)?;
        if !kind.is_file() && !kind.is_dir() && !kind.is_symlink() {
            continue;
        }
        let is_dir = kind.is_dir();
        if wanted(last, first, is_dir, target_tagged) {
            listing.try_push(first, is_dir)?;
        }
    }
    Ok(Some(listing))
}

/// Whether `name`, in the checkout's root, is blaze's, git's or cargo's folder (`target` only
/// when `target_tagged`, [`cargo_target_tagged`]): no row is under it, and the journal's names
/// there move none (journal_sweep.rs).
pub(crate) fn not_the_checkouts(name: &str, target_tagged: bool) -> bool {
    use blaze_build_script::served::{CACHEDIR_SIGNATURE, served_at_root};
    name == GIT || !served_at_root(name.as_bytes(), target_tagged.then_some(CACHEDIR_SIGNATURE))
}

/// Whether the layout reads entry `name` of the folder whose last component is `last` (`""`
/// for the checkout's root); `target_tagged`: the root's `target` is cargo's
/// ([`cargo_target_tagged`]).
pub(crate) fn wanted(last: &str, name: &str, is_dir: bool, target_tagged: bool) -> bool {
    match (last, is_dir) {
        // blaze's own home is derived data, never the checkout's: a first command makes it,
        // and a listing that held it would move the layout under the second (a certificate
        // missed after every cold run, the probe's "sometimes", 2026-11-16). The same for what
        // git and cargo keep in the root: the listing is in the units' source
        // (`units_source`), so a worktree (whose `.git` is a file, a clone's a directory) or a
        // checkout where cargo made `target/` laid out its units again (`Units` and
        // `UnitGraph` rerun on a second checkout's first check, 2026-11-17). No manifest is
        // under either: a member glob that matched one named a missing manifest. A `target`
        // without cargo's tag is a package's folder and listed (rule 4).
        ("", _) if not_the_checkouts(name, target_tagged) => false,
        ("src", true) => name == "bin",
        ("src", false) => edition::is_root_file_name(name),
        ("bin", false) => edition::is_source_path(name),
        // A member's test, example and bench targets are found by their files
        // (blaze-manifest layout/extra.rs `inferred`).
        ("tests" | "examples" | "benches", false) => edition::is_source_path(name),
        (_, true) => true,
        // A package's directory: `build.rs` is its build script when `package.build` is not
        // written (blaze-manifest layout `RawBuild::Auto`). Left out, a member's script was
        // never seen and its `rustc-cfg` never applied (tests/build_scripts.rs, 2026-11-17).
        (_, false) => edition::is_root_file_name(name) || name == "build.rs",
    }
}

/// A directory's entries as the layout is handed them, in name order.
pub(crate) struct Listing {
    names: CapTexts,
    /// Whether entry `i` is a directory.
    dirs: std::vec::Vec<bool>,
}

impl Listing {
    pub(crate) fn new() -> Self {
        Self { names: CapTexts::new(), dirs: Vec::new() }
    }

    pub(crate) fn try_push(&mut self, name: &str, is_dir: bool) -> Result<(), CliError> {
        {
            self.dirs
                .try_reserve(1)
                .map_err(|_| CliError::Text { what: "cannot reserve directory entry flags" })?;
            self.names.try_push(name).map_err(|_| CliError::Text {
                what: "cannot store directory entry names in the 32-bit text slab",
            })?;
            self.dirs.push(is_dir);
        }
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.names.len()
    }

    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, bool)> + '_ {
        self.names.iter().zip(self.dirs.iter().copied())
    }
}

/// The digest of a listing as handed to the layout: (name, is a directory), in name order.
pub(crate) fn listing_id<'e>(
    entries: Option<impl Iterator<Item = (&'e str, bool)>>,
) -> (u8, ContentId) {
    let Some(entries) = entries else { return (ABSENT, ContentId([0; 32])) };
    let mut h = blaze_ids::Hasher::new(LISTING_DOMAIN);
    for (name, is_dir) in entries {
        h.part(name.as_bytes()).update(&[u8::from(is_dir)]);
    }
    (0, h.finish())
}

/// The stamp of directory `dir` (its entries' last change), settled, or none.
pub(crate) fn dir_stamp(
    root: &Path,
    stamps: &impl Stamps,
    plant: Plant,
    dir: &str,
) -> Result<Option<Option<Stamp>>, CliError> {
    if dir.is_empty() {
        // The checkout's root: its stamp is not asked (a listing of it is listed again).
        return Ok(Some(None));
    }
    let meta = match crate::source_tree::active_source_tree().map(|tree| tree.stat(dir)) {
        Some(crate::source_tree::Lookup::Hit(hit)) => hit,
        Some(crate::source_tree::Lookup::Miss) | None => stat_checkout_entry(root, dir)?,
    };
    Ok(match meta {
        Some(meta) if meta.dir => Some(match plant {
            Plant::None | Plant::AbsentForgotten => stamps
                .stamp(dir, &meta)
                .filter(|it| it.settled(stamps.swept_at_ns(), stamps.granularity_ns())),
        }),
        None | Some(_) => None,
    })
}

/// A listing for the layout: its entries, and its row onto `rows`.
pub(crate) fn read_listing(
    root: &Path,
    stamps: &impl Stamps,
    dir: &str,
    rows: &mut Rows,
) -> Result<Option<Listing>, CliError> {
    let stamp = dir_stamp(root, stamps, Plant::None, dir)?.flatten();
    let entries = list_dir(root, dir)?;
    let (flags, id) = listing_id(entries.as_ref().map(Listing::entries));
    rows.push(LeafKind::Listing, flags, dir, if entries.is_some() { stamp } else { None }, id);
    Ok(entries)
}

/// The row of `dir` under blaze's folder in the home (`home`; none with no home, or no such
/// folder: an absent row), onto `rows`: a [`LeafKind::HomeListing`]. Read once per layout; the
/// sweep follows it as it follows a listing in the checkout.
pub(crate) fn read_home_listing(
    home: Option<&Path>,
    stamps: &impl Stamps,
    dir: &str,
    rows: &mut Rows,
) -> Result<(), CliError> {
    let (flags, stamp, id) = home_listing_now(home, stamps, Plant::None, dir, None)?;
    rows.push(LeafKind::HomeListing, flags, dir, stamp, id);
    Ok(())
}

/// A home listing's row today: `old`'s id kept when its stamp proves the folder unchanged.
fn home_listing_now(
    home: Option<&Path>,
    stamps: &impl Stamps,
    plant: Plant,
    dir: &str,
    old: Option<&Leaf>,
) -> Result<(u8, Option<Stamp>, ContentId), CliError> {
    let Some(home) = home else { return Ok((ABSENT, None, ContentId([0; 32]))) };
    // The virtual checkout cannot answer questions about the user's module store.
    let _checkout = crate::source_tree::ActiveSourceTreeGuard::enter(None);
    Ok(match (dir_stamp(home, stamps, plant, dir)?, old) {
        (None, _) => (ABSENT, None, ContentId([0; 32])),
        (Some(Some(stamp)), Some(old)) if old.stamp == Some(stamp) && !old.absent() => {
            (0, Some(stamp), old.id)
        }
        (Some(stamp), _) => {
            let entries = list_dir(home, dir)?;
            let (flags, id) = listing_id(entries.as_ref().map(Listing::entries));
            (flags, stamp.filter(|_| flags & ABSENT == 0), id)
        }
    })
}

/// The retired batched-look counters remain in the profile's stable row format.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct LookCounts {
    pub(crate) asked: u32,
    pub(crate) batches: u32,
    pub(crate) listed: u32,
    pub(crate) stamped: u32,
    pub(crate) proved: u32,
}

/// A repeat of the last answer's reads: each row looked at again.
pub(crate) struct Follow<S> {
    pub(crate) stamps: S,
    pub(crate) plant: Plant,
}

/// The last answer's reads as they are today.
pub(crate) struct Followed {
    /// Today's rows, one per row of the table, in its order.
    pub(crate) now: Rows,
    /// Each row's state in the table: what changed is what differs.
    pub(crate) was: std::vec::Vec<(u8, ContentId)>,
    /// A manifest or a listing moved: the layout is read again.
    pub(crate) layout_moved: bool,
    /// Legacy profile counters (the serial full-stat sweep does not batch looks).
    pub(crate) looks: LookCounts,
}

impl Followed {
    /// Row `i` changed since the table.
    pub(crate) fn changed(&self, i: usize) -> bool {
        self.now.rows.get(i).zip(self.was.get(i)).map_or(true, |(row, old)| row.state() != *old)
    }
}

impl<S: Stamps> Follow<S> {
    #[cfg(test)]
    /// Follow the last answer's rows on disk. `home` is Blaze's folder in the home.
    pub(crate) fn follow(
        &self,
        root: &Path,
        home: Option<&Path>,
        last: &Leaves<'_>,
    ) -> Result<Followed, CliError> {
        self.follow_marked(root, home, last, None).map(|(followed, _)| followed)
    }

    #[cfg(test)]
    /// [`Follow::follow`] of the rows `marked` (one mark a row of `last`; `None`: all) and the
    /// rows looked at: an unmarked row is today's row as the table has it, nothing asked of
    /// it (journal_sweep.rs says why that is sound: the journal named no change to it since
    /// its read). A [`LeafKind::MacroFiles`] row is decided by its files' and folders' rows
    /// either way, and not counted.
    pub(crate) fn follow_marked(
        &self,
        root: &Path,
        home: Option<&Path>,
        last: &Leaves<'_>,
        marked: Option<&[bool]>,
    ) -> Result<(Followed, u32), CliError> {
        self.follow_served(root, home, last, marked, None)
    }

    #[cfg(test)]
    /// Follow the script's served tree.
    pub(crate) fn follow_served(
        &self,
        root: &Path,
        home: Option<&Path>,
        last: &Leaves<'_>,
        marked: Option<&[bool]>,
        served: Option<&mut crate::engine_script_reads::CheckoutSweep>,
    ) -> Result<(Followed, u32), CliError> {
        self.follow_served_with_sdk(root, home, None, last, marked, served, None, None)
    }

    /// [`Follow::follow_served`] carrying lazy active SDK identity and dependency-probe resolvers
    /// (each invoked at most once, only if `last` contains a `cc-probe` or `DepProbes` leaf).
    #[expect(
        clippy::too_many_arguments,
        reason = "sweep follow: each input one capability or proof"
    )]
    pub(crate) fn follow_served_with_sdk(
        &self,
        root: &Path,
        home: Option<&Path>,
        home_path: Option<&str>,
        last: &Leaves<'_>,
        marked: Option<&[bool]>,
        served: Option<&mut crate::engine_script_reads::CheckoutSweep>,
        sdk_digest: Option<&dyn Fn() -> Result<[u8; 32], CliError>>,
        dep_probes: Option<&dyn Fn() -> Result<ContentId, CliError>>,
    ) -> Result<(Followed, u32), CliError> {
        self.follow_served_rows(root, home, home_path, last, marked, served, sdk_digest, dep_probes)
    }

    /// A served script observation can depend on paths beyond its recorded name, including
    /// symlink targets and, for a git fact, every tracked file: whether the journal reaches it
    /// is journal_sweep.rs `ServedReach`'s, folded into `marked`, so an unmarked row is kept
    /// here as any other. Each served row's ask is bracketed by two events in a span naming its
    /// kind, so the profile says what the served reads cost.
    #[expect(
        clippy::too_many_arguments,
        reason = "sweep follow: each input one capability or proof"
    )]
    fn follow_served_rows(
        &self,
        root: &Path,
        home: Option<&Path>,
        home_path: Option<&str>,
        last: &Leaves<'_>,
        marked: Option<&[bool]>,
        mut served: Option<&mut crate::engine_script_reads::CheckoutSweep>,
        sdk_digest: Option<&dyn Fn() -> Result<[u8; 32], CliError>>,
        dep_probes: Option<&dyn Fn() -> Result<ContentId, CliError>>,
    ) -> Result<(Followed, u32), CliError> {
        let mut statted = 0u32;
        let mut now = Rows::new();
        let mut was = std::vec::Vec::with_capacity(last.len());
        let mut bytes = std::vec::Vec::new();
        let mut layout_moved = false;
        let mut fact_files = FactFiles {
            setting: None,
            exe_dir: None,
            home,
            home_path,
            sdk_digest,
            cached_sdk: None,
        };
        // The `MacroFiles` rows, decided after the loop: their files' and folders' rows come
        // after them in the table's (kind, path) order.
        let mut crates = std::vec::Vec::new();
        if marked.map_or(false, |marks| marks.len() != last.len()) {
            return Err(CliError::Text {
                what: "sweep journal marks do not match the leaf table length",
            });
        }
        let unmarked = |i: usize| marked.and_then(|marks| marks.get(i)) == Some(&false);
        let active_source_tree = crate::source_tree::active_source_tree();
        let snapshot = active_source_tree.as_deref().filter(|tree| !tree.has_disk_backing());
        let initial_root = snapshot.map(crate::source_tree::SourceTree::workspace_lthash);
        let same_tree = self.plant == Plant::None
            && initial_root.as_ref().map_or(false, |root| last.matches_root(root));
        let from_virtual = last.has_snapshot();
        for i in 0..last.len() {
            let mut old = last.row(i);
            let path = last.path(i);
            let old_state = old.state();
            let fact_file = old.kind == LeafKind::ScriptFile && path.starts_with(FACT_MOUNT);
            let covered = old.kind.in_snapshot(path);
            let script_path = matches!(
                old.kind,
                LeafKind::ScriptFile | LeafKind::ScriptListing | LeafKind::ScriptStat
            ) && !fact_file;
            let virtual_rows = snapshot.is_some() || from_virtual;
            if virtual_rows && !same_tree && (covered || script_path) && unmarked(i) {
                // dirty_rows only visits marked slots. Never report success
                // for an edit it would omit after a concurrent root change.
                return Err(CliError::Text {
                    what: "source tree changed after journal marking, retry the sweep",
                });
            }
            if from_virtual && snapshot.is_none() && (covered || old.kind == LeafKind::MacroFolder)
            {
                // A synthetic stamp (or a supplied overlay stamp) proves nothing on disk.
                old.stamp = None;
            }
            if virtual_rows && !same_tree && script_path {
                old.stamp = None;
            }
            let reuse = if virtual_rows && covered {
                same_tree
            } else {
                unmarked(i)
                    && !fact_file
                    && !matches!(old.kind, LeafKind::MacroFiles | LeafKind::DepProbes)
            };
            if reuse {
                now.push(old.kind, old.flags, path, old.stamp, old.id);
                was.push(old_state);
                continue;
            }
            if old.kind != LeafKind::MacroFiles {
                statted = statted.saturating_add(1);
            }
            if let Some(tree) = snapshot.filter(|_| self.plant == Plant::None) {
                if let crate::source_tree::Lookup::Hit((flags, stamp, id)) =
                    tree.follow_leaf(old.kind, old.flags, path)
                {
                    now.push(old.kind, flags, path, stamp, id);
                    was.push(old_state);
                    if old.kind != LeafKind::Slot
                        && !old.kind.by_script()
                        && !old.post_graph_macro()
                        && now.rows.get(i).map_or(false, |r| r.state() != old_state)
                    {
                        layout_moved = true;
                    }
                    continue;
                }
            }
            let (flags, stamp, id) = match old.kind {
                LeafKind::Slot => slot_now(
                    root,
                    &self.stamps,
                    self.plant,
                    path,
                    old.flags & MODULE != 0,
                    Some(&old),
                    &mut bytes,
                )?,
                LeafKind::Manifest if old.absent() && self.plant == Plant::AbsentForgotten => {
                    (ABSENT, None, old.id)
                }
                LeafKind::Manifest | LeafKind::MacroFile => {
                    let post_graph = old.flags & POST_GRAPH_MACRO;
                    let reuse = old.stamp.filter(|_| !old.absent()).map(|stamp| (stamp, old.id));
                    // Emptied first: after the look, bytes are there only when it read them.
                    bytes.clear();
                    match look(root, &self.stamps, self.plant, path, reuse, &mut bytes)? {
                        Some((stamp, id)) => {
                            if old.kind == LeafKind::Manifest && !bytes.as_slice().is_empty() {
                                now.lock_read(path, bytes.as_slice());
                            }
                            (post_graph, stamp, id)
                        }
                        None => (ABSENT | post_graph, None, ContentId([0; 32])),
                    }
                }
                LeafKind::Listing if old.absent() && self.plant == Plant::AbsentForgotten => {
                    (ABSENT, None, old.id)
                }
                LeafKind::Listing => match dir_stamp(root, &self.stamps, self.plant, path)? {
                    None => (ABSENT, None, ContentId([0; 32])),
                    Some(Some(stamp)) if old.stamp == Some(stamp) && !old.absent() => {
                        (0, Some(stamp), old.id)
                    }
                    Some(stamp) => {
                        let entries = list_dir(root, path)?;
                        let (flags, id) = listing_id(entries.as_ref().map(Listing::entries));
                        (flags, stamp.filter(|_| flags & ABSENT == 0), id)
                    }
                },
                LeafKind::HomeListing => {
                    home_listing_now(home, &self.stamps, self.plant, path, Some(&old))?
                }
                // Kept here and decided below, when its files' and folders' rows are followed.
                LeafKind::MacroFiles => {
                    crates.push(i);
                    (old.flags, None, old.id)
                }
                LeafKind::MacroFolder => {
                    // A crate's own folder is the one its `MacroFiles` row names: those rows
                    // come first in the table's (kind, path) order, so all are in `crates` here.
                    let post_graph = old.flags & POST_GRAPH_MACRO;
                    let own = crates.binary_search_by(|&at| last.path(at).cmp(path)).is_ok();
                    let place = if own {
                        blaze_build_script::served::InPackage::Root
                    } else {
                        blaze_build_script::served::InPackage::Beneath
                    };
                    // A virtual directory's synthetic inode hashes only its
                    // path, so it cannot vouch for the package listing.
                    let prior = snapshot.is_none().then_some(&old);
                    let (flags, stamp, id) = crate::macro_files::folder_now(
                        root,
                        &self.stamps,
                        self.plant,
                        path,
                        place,
                        prior,
                    )?;
                    (flags | post_graph, stamp, id)
                }
                LeafKind::DepProbes => {
                    let id = match dep_probes {
                        Some(resolve) => resolve()?,
                        None => ContentId([0; 32]),
                    };
                    (old.flags, None, id)
                }
                LeafKind::ScriptFile if fact_file => (0, None, fact_files.read(path)?),
                LeafKind::ScriptFile if split_above(path).is_some() => {
                    crate::engine_script_reads::now(
                        root,
                        &self.stamps,
                        self.plant,
                        crate::engine_script_reads::ReadKind::File,
                        path,
                        Some((old.stamp, old.id)),
                    )?
                }
                LeafKind::ScriptFile
                | LeafKind::ScriptListing
                | LeafKind::ScriptStat
                | LeafKind::ScriptGit => {
                    let kind = crate::engine_script_reads::ReadKind::of_leaf(old.kind).ok_or_else(|| CliError::Text { what: "a script read's leaf row has no read kind (sweep.rs `follow_served`)" })?;
                    match (served.as_deref_mut(), snapshot, kind) {
                        (Some(checkout), _, _) => {
                            // The served tree's reads go around the effect layer (std paths,
                            // a git status's walk): timed by the two events, not by a wait.
                            let before_stamp = match kind {
                                crate::engine_script_reads::ReadKind::File
                                | crate::engine_script_reads::ReadKind::Listing => {
                                    crate::engine_script_reads::settled_path_stamp(
                                        root,
                                        &self.stamps,
                                        self.plant,
                                        path,
                                    )
                                }
                                crate::engine_script_reads::ReadKind::Stat
                                | crate::engine_script_reads::ReadKind::Git => None,
                            };
                            if old.flags & DIRECT_PATH != 0
                                && matches!(
                                    kind,
                                    crate::engine_script_reads::ReadKind::File
                                        | crate::engine_script_reads::ReadKind::Listing
                                )
                                && before_stamp.is_some()
                                && before_stamp == old.stamp
                                && old.id != crate::engine_script_reads::NONE
                                && old.id != crate::engine_script_reads::DENIED
                                && old.id != crate::engine_script_reads::NOT_A_FILE
                                && old.id != crate::engine_script_reads::NOT_A_FOLDER
                            {
                                (old.flags, old.stamp, old.id)
                            } else {
                                let (flags, _, id) = checkout.row(kind, path)?;
                                let meta_only = match kind {
                                    crate::engine_script_reads::ReadKind::Stat => true,
                                    crate::engine_script_reads::ReadKind::File => {
                                        id == crate::engine_script_reads::NOT_A_FILE
                                    }
                                    crate::engine_script_reads::ReadKind::Listing => {
                                        id == crate::engine_script_reads::NOT_A_FOLDER
                                    }
                                    crate::engine_script_reads::ReadKind::Git => false,
                                };
                                let stamp = if meta_only {
                                    crate::engine_script_reads::settled_meta_stamp(
                                        root,
                                        &self.stamps,
                                        self.plant,
                                        kind,
                                        path,
                                        id,
                                    )
                                } else if matches!(
                                    kind,
                                    crate::engine_script_reads::ReadKind::File
                                        | crate::engine_script_reads::ReadKind::Listing
                                ) && before_stamp.is_some()
                                    && id != crate::engine_script_reads::NONE
                                    && id != crate::engine_script_reads::DENIED
                                {
                                    let after_stamp =
                                        crate::engine_script_reads::settled_meta_stamp(
                                            root,
                                            &self.stamps,
                                            self.plant,
                                            kind,
                                            path,
                                            id,
                                        );
                                    (after_stamp == before_stamp).then_some(before_stamp).flatten()
                                } else {
                                    None
                                };
                                (flags, stamp, id)
                            }
                        }
                        (None, Some(tree), crate::engine_script_reads::ReadKind::Listing)
                            if split_above(path).is_none() =>
                        {
                            // The simulated reader lists the disk directory,
                            // which may be an empty anchor for this checkout.
                            let id = match tree.list_dir(path) {
                                crate::source_tree::Lookup::Hit(Some(entries)) => {
                                    blaze_proc_macro::script_sandbox::listing_answer(
                                        entries.iter().map(|(name, dir)| (name.as_bytes(), *dir)),
                                    )
                                }
                                crate::source_tree::Lookup::Hit(None) => {
                                    if stat_checkout_entry(root, path)?.is_some() {
                                        crate::engine_script_reads::NOT_A_FOLDER
                                    } else {
                                        crate::engine_script_reads::NONE
                                    }
                                }
                                crate::source_tree::Lookup::Miss => {
                                    return Err(CliError::Text {
                                        what: "virtual checkout missed a script directory",
                                    });
                                }
                            };
                            (0, None, id)
                        }
                        (None, _, _) => {
                            // A simulated read may consult the live overlay. Its
                            // directory inode is path-derived, not a listing proof.
                            let prior = (snapshot.is_none() && !from_virtual)
                                .then_some((old.stamp, old.id));
                            crate::engine_script_reads::now(
                                root,
                                &self.stamps,
                                self.plant,
                                kind,
                                path,
                                prior,
                            )?
                        }
                    }
                }
            };
            now.push(old.kind, flags, path, stamp, id);
            was.push(old_state);
            if old.kind != LeafKind::Slot
                && !old.kind.by_script()
                && !old.post_graph_macro()
                && now.rows.get(i).map_or(false, |r| r.state() != old_state)
            {
                layout_moved = true;
            }
        }
        // A member macro crate's digest stands, no file of it read, while every row of its files
        // and folders does; else the layout reads the crate whole once (macro_files.rs
        // `read_row`: the digest and the files' ids from one read), and the row reads as moved
        // (zeros) until then. Post-graph macro closure rows (`POST_GRAPH_MACRO`) are excluded
        // from `units_source` and therefore do not set `layout_moved` so `Stood` graph read-back
        // still succeeds and only the affected `MacroModule` task updates.
        // The singleton check is linear. With multiple (possibly nested)
        // crates, index changed paths once instead of rescanning every row
        // for each crate. The table orders folders by path within their kind.
        let macro_rows = if crates.len() > 1 {
            now.rows
                .iter()
                .filter(|leaf| matches!(leaf.kind, LeafKind::MacroFolder | LeafKind::MacroFile))
                .count()
        } else {
            0
        };
        let mut changed = std::vec::Vec::with_capacity(macro_rows);
        let mut folders = std::vec::Vec::with_capacity(macro_rows);
        if macro_rows != 0 {
            for (i, leaf) in now.rows.iter().enumerate() {
                if leaf.kind == LeafKind::MacroFolder {
                    folders.push(last.path(i));
                }
                if matches!(leaf.kind, LeafKind::MacroFolder | LeafKind::MacroFile)
                    && Some(&leaf.state()) != was.get(i)
                {
                    changed.push(last.path(i));
                }
            }
            changed.sort_unstable();
        }
        for &i in crates.iter() {
            let dir = last.path(i);
            let stands = if crates.len() == 1 {
                crate::macro_files::proven(&now, &was, dir)
            } else {
                // Search for "dir/" separately: "dir-other" sorts between
                // the directory itself and its first descendant.
                let prefix = dir.bytes().chain(core::iter::once(b'/'));
                let at = changed.partition_point(|path| path.bytes().lt(prefix.clone()));
                let beneath = changed.get(at).map_or(false, |path| {
                    path.strip_prefix(dir).map_or(false, |tail| tail.starts_with('/'))
                });
                let moved = if dir.is_empty() {
                    !changed.is_empty()
                } else {
                    changed.binary_search(&dir).is_ok() || beneath
                };
                folders.binary_search(&dir).is_ok() && !moved
            };
            if !stands {
                if let Some(row) = now.rows.get_mut(i) {
                    let post_graph = row.flags & POST_GRAPH_MACRO;
                    row.flags = post_graph;
                    row.id = ContentId([0; 32]);
                    if post_graph == 0 {
                        layout_moved = true;
                    }
                }
            }
        }
        if let (Some(tree), Some(root)) = (snapshot, initial_root) {
            if tree.workspace_lthash() != root {
                return Err(CliError::Text {
                    what: "source tree changed during the sweep, retry the sweep",
                });
            }
        }
        Ok((Followed { now, was, layout_moved, looks: LookCounts::default() }, statted))
    }
}

/// What an [`Older`] leaf table is named as: it is the pointer file's second part (seal.rs).
const LEAVES_PREFIX: &str = "a pointer in ";
const LEAVES_SUFFIX: &str = " (its leaf table)";
const LEAVES_LEN: usize =
    LEAVES_PREFIX.len() + blaze_paths::checkout::AT.len() + LEAVES_SUFFIX.len();
const LEAVES_BUF: &[u8; LEAVES_LEN] = &{
    let prefix = LEAVES_PREFIX.as_bytes();
    let at = blaze_paths::checkout::AT.as_bytes();
    let suffix = LEAVES_SUFFIX.as_bytes();
    let mut buf = [0u8; LEAVES_LEN];
    let mut i = 0;
    while i < prefix.len() {
        buf[i] = prefix[i];
        i += 1;
    }
    let mut j = 0;
    while j < at.len() {
        buf[prefix.len() + j] = at[j];
        j += 1;
    }
    let mut k = 0;
    while k < suffix.len() {
        buf[prefix.len() + at.len() + k] = suffix[k];
        k += 1;
    }
    buf
};
/// What the last answer read, as rows read in place:
///
/// ```text
/// "BCL9" | rows u32 | name bytes u32 | snapshot u32 (0 disk, 1 proven, 2 unproven virtual)
/// names: the paths' bytes, then rows x end u32
/// rows:  rows x (kind u8, flags u8, 0 u16, stamp [40], digest [32])   sorted by (kind, path)
/// snapshot: workspace LtHash checksum [32] if proven, zeros [32] if unproven, absent on disk
/// ```
///
/// A stamp of zeros is none (an inode of 0 proves nothing). BCL8 allowed a
/// `ROOT_MARKS` flag and a gate-only library-root digest; BCL9 always hashes
/// the whole observed file, so old tables must be rebuilt. BCL7 had no snapshot
/// proof. BCL6 had no `ScriptFile`,
/// `ScriptListing` and `ScriptStat` kinds (a member build script's reads of the checkout,
/// engine_script_reads.rs). BCL5 had no `MacroFile` and
/// `MacroFolder` kinds (member-macro-stamp-1: a member proc-macro crate's files and folders, each
/// with its stamp). BCL4 had no `MacroFiles` kind
/// (member-macro-module-2: a member proc-macro crate's files, whole). BCL3 was the whole checkout's tree
/// (directories and files), the walk this replaces; BCL2 a row a file with its whole path; BCL1
/// had no stamp: each an older form, reported and rebuilt.
pub(crate) const LEAVES_MAGIC: &[u8; 4] = b"BCL9";

// A sealed virtual table adds the checksum of the verified workspace root
// after the rows. The trailer deliberately fails
// engine_answer::encode_leaves_fast's fixed-length check:
// a patched table must be certified again, never inherit the old root.
const SNAPSHOT_BYTES: usize = 32;

const HEADER: usize = 16;
const ROW: usize = 4 + Stamp::BYTES + 32;

/// The last answer's reads, read in place from the leaf table's bytes.
pub(crate) struct Leaves<'f> {
    bytes: &'f [u8],
    rows: u32,
    names: &'f str,
    ends: usize,
    row_at: usize,
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    let [a, b, c, d, ..] = *bytes.get(at..)? else { return None };
    Some(u32::from_le_bytes([a, b, c, d]))
}

impl<'f> Leaves<'f> {
    pub(crate) const EMPTY: Leaves<'static> =
        Leaves { bytes: &[], rows: 0, names: "", ends: 0, row_at: 0 };

    /// The table in `bytes`, the pointer file's (seal.rs): none when there are none, empty with
    /// an [`Older`] when they are another form's.
    pub(crate) fn of(bytes: &'f [u8]) -> Result<(Leaves<'f>, Option<Older>), CliError> {
        if bytes.is_empty() {
            return Ok((Leaves::EMPTY, None));
        }
        let label = core::str::from_utf8(LEAVES_BUF)
            .map_err(|_| CliError::Text { what: "invalid UTF-8 in the leaf table label" })?;
        if let Err(older) = home::current(label, bytes, LEAVES_MAGIC) {
            return Ok((Leaves::EMPTY, Some(older)));
        }
        Leaves::parse(bytes).map(|leaves| (leaves, None))
    }

    /// Bytes of this form, checked once: every count, end, kind, flag and order (rule 74).
    fn parse(bytes: &'f [u8]) -> Result<Leaves<'f>, CliError> {
        let refuse = |at: usize, why| {
            CliError::Leaves(WireError {
                what: "leaf table",
                at: u32::try_from(at).unwrap_or(u32::MAX),
                why,
            })
        };
        if bytes.len() < HEADER {
            return Err(refuse(bytes.len(), WireWhy::Short));
        }
        let read = |at| word(bytes, at).ok_or_else(|| refuse(at, WireWhy::Short));
        let (rows, name_bytes) = (read(4)?, ((read(8)?) as usize));
        let count = rows as usize;
        let names = HEADER;
        // Bound both columns before multiplying or adding untrusted counts,
        // including on 32-bit readers.
        if name_bytes > bytes.len() - names
            || count > (bytes.len() - names - name_bytes) / (4 + ROW)
        {
            return Err(refuse(bytes.len(), WireWhy::Short));
        }
        let ends = names + name_bytes;
        let row_at = ends + 4 * count;
        let end = row_at + ROW * count;
        // A missing or torn optional proof is a full follow. The rows
        // themselves must still be present and well formed.
        let trailer = match read(12)? {
            0 => 0,
            1 | 2 => SNAPSHOT_BYTES,
            bad => return Err(refuse(12, WireWhy::Count(bad))),
        };
        if bytes.len() - end > trailer {
            return Err(refuse(end, WireWhy::Trailing));
        }
        let text = core::str::from_utf8(
            bytes.get(names..ends).ok_or_else(|| refuse(names, WireWhy::Short))?,
        )
        .map_err(|error| refuse(names + error.valid_up_to(), WireWhy::Utf8))?;
        let leaves = Leaves { bytes, rows, names: text, ends, row_at };
        let mut start = 0;
        let mut previous = None;
        for k in 0..count {
            let raw_end = read(ends + 4 * k)?;
            let end = raw_end as usize;
            if end < start || end > name_bytes {
                return Err(refuse(ends + 4 * k, WireWhy::Count(raw_end)));
            }
            let path = text.get(start..end).ok_or_else(|| refuse(names + start, WireWhy::Utf8))?;
            start = end;
            let at = row_at + ROW * k;
            let Some(&[tag, flags, pad0, pad1, ..]) = bytes.get(at..) else {
                return Err(refuse(at, WireWhy::Short));
            };
            if tag > LeafKind::DepProbes.tag() {
                return Err(refuse(at, WireWhy::Tag(tag)));
            }
            // All eight bits are in use across the table, but never on one
            // kind. In particular a slot must not masquerade as a script read.
            let allowed = match leaves.row(k).kind {
                LeafKind::Slot => MODULE | AT_MOD_RS | AT_BL | ABSENT | BOTH,
                LeafKind::Manifest => ABSENT,
                LeafKind::Listing | LeafKind::HomeListing => ABSENT,
                LeafKind::MacroFiles | LeafKind::MacroFile | LeafKind::MacroFolder => {
                    ABSENT | POST_GRAPH_MACRO
                }
                LeafKind::ScriptFile
                | LeafKind::ScriptListing
                | LeafKind::ScriptStat
                | LeafKind::ScriptGit => DIRECT_PATH,
                LeafKind::DepProbes => POST_GRAPH_MACRO,
            };
            if flags & !allowed != 0 {
                return Err(refuse(at + 1, WireWhy::Tag(flags)));
            }
            if [pad0, pad1] != [0, 0] {
                return Err(refuse(at + 2, WireWhy::Pad));
            }
            if previous.map_or(false, |key| key >= (tag, path)) {
                return Err(refuse(at, WireWhy::Unsorted));
            }
            previous = Some((tag, path));
        }
        if start != name_bytes {
            return Err(refuse(names + start, WireWhy::Trailing));
        }
        Ok(leaves)
    }

    pub(crate) fn len(&self) -> usize {
        self.rows as usize
    }

    pub(crate) fn has_snapshot(&self) -> bool {
        matches!(word(self.bytes, 12), Some(1 | 2))
    }

    fn matches_root(&self, root: &crate::source_tree::LtHash) -> bool {
        word(self.bytes, 12) == Some(1)
            && self.bytes.get(self.row_at + self.len() * ROW..) == Some(root.checksum().as_slice())
    }

    /// Row `k`'s path: checked UTF-8 by [`Leaves::parse`].
    pub(crate) fn path(&self, k: usize) -> &'f str {
        if k >= self.len() {
            return "";
        }
        let end = |i| word(self.bytes, self.ends + 4 * i).map(|idx| idx as usize);
        let start = k.checked_sub(1).and_then(end).unwrap_or(0);
        end(k).and_then(|stop| self.names.get(start..stop)).unwrap_or_default()
    }

    /// Row `k`, its `path` the row's own index.
    pub(crate) fn row(&self, k: usize) -> Leaf {
        let path = u32::try_from(k).unwrap_or(u32::MAX);
        let absent =
            Leaf { kind: LeafKind::Slot, flags: ABSENT, path, stamp: None, id: ContentId([0; 32]) };
        if k >= self.len() {
            return absent;
        }
        let at = self.row_at + ROW * k;
        let Some(row) = self.bytes.get(at..at + ROW) else { return absent };
        let kind = match row[0] {
            0 => LeafKind::Slot,
            1 => LeafKind::Manifest,
            2 => LeafKind::Listing,
            3 => LeafKind::HomeListing,
            4 => LeafKind::MacroFiles,
            5 => LeafKind::MacroFile,
            6 => LeafKind::MacroFolder,
            7 => LeafKind::ScriptFile,
            8 => LeafKind::ScriptListing,
            9 => LeafKind::ScriptStat,
            10 => LeafKind::ScriptGit,
            _ => LeafKind::DepProbes,
        };
        let stamp = Stamp::get(&row[4..4 + Stamp::BYTES]).filter(|stamp| stamp.ino != 0);
        let mut id = [0; 32];
        id.copy_from_slice(&row[4 + Stamp::BYTES..]);
        Leaf { kind, flags: row[1], path, stamp, id: ContentId(id) }
    }

    /// The table of `rows`: sorted by (kind, path), one row a path of a kind (the last pushed).
    pub(crate) fn bytes(rows: &Rows) -> Result<Vec<u8>, CliError> {
        let too_big = |_| CliError::Text { what: "a leaf table past 4 GiB" };
        u32::try_from(rows.rows.len()).map_err(too_big)?;
        let mut order: Vec<&Leaf> = Vec::with_capacity(rows.rows.len());
        order.extend(rows.rows.iter().rev());
        // Stable, from the last pushed: the dedup below keeps a path's newest row.
        order.sort_by(|a, b| (a.kind, rows.path(a)).cmp(&(b.kind, rows.path(b))));
        order.dedup_by(|a, b| (a.kind, rows.path(a)) == (b.kind, rows.path(b)));
        let name_bytes = order
            .iter()
            .try_fold(0usize, |size, leaf| size.checked_add(rows.path(leaf).len()))
            .ok_or_else(|| CliError::Text { what: "leaf name column size overflow" })?;
        let name_count = u32::try_from(name_bytes).map_err(too_big)?;
        // Rows may come from another answer or precede an overlay edit. Certify
        // each covered observation at seal time, including absent alternatives.
        // The root commits to paths and contents, never the anchor's spelling.
        let snapshot =
            crate::source_tree::active_source_tree().filter(|tree| !tree.has_disk_backing());
        let marker = snapshot.as_ref().and_then(|tree| {
            let root = tree.workspace_lthash();
            for &leaf in order.iter() {
                let path = rows.path(leaf);
                if !leaf.kind.in_snapshot(path) {
                    continue;
                }
                match tree.follow_leaf(leaf.kind, leaf.flags, path) {
                    crate::source_tree::Lookup::Hit((flags, _, id))
                        if flags == leaf.flags && id == leaf.id => {}
                    crate::source_tree::Lookup::Hit(_) | crate::source_tree::Lookup::Miss => {
                        return None;
                    }
                }
            }
            (root == tree.workspace_lthash()).then(|| root.checksum())
        });
        // An unproven virtual table still cannot be vouched for by a quiet
        // disk journal after a checkout switch. Retain its provenance.
        let tag = if marker.is_some() {
            1u32
        } else if snapshot.is_some() {
            2
        } else {
            0
        };
        let trailer = if snapshot.is_some() { SNAPSHOT_BYTES } else { 0 };
        let size = order
            .len()
            .checked_mul(4 + ROW)
            .and_then(|n| n.checked_add(HEADER + trailer))
            .and_then(|n| n.checked_add(name_bytes))
            .ok_or_else(|| CliError::Text { what: "leaf table size overflow" })?;
        let mut bytes = Vec::with_capacity(size);
        bytes.extend_from_slice(LEAVES_MAGIC);
        bytes.extend_from_slice(&u32::try_from(order.len()).map_err(too_big)?.to_le_bytes());
        bytes.extend_from_slice(&name_count.to_le_bytes());
        bytes.extend_from_slice(&tag.to_le_bytes());
        for r in order.iter() {
            bytes.extend_from_slice(rows.path(r).as_bytes());
        }
        let mut end = 0u32;
        for r in order.iter() {
            end = end
                .checked_add(u32::try_from(rows.path(r).len()).map_err(too_big)?)
                .ok_or_else(|| CliError::Text { what: "leaf name offset overflow" })?;
            bytes.extend_from_slice(&end.to_le_bytes());
        }
        for &leaf in order.iter() {
            bytes.extend_from_slice(&[leaf.kind.tag(), leaf.flags, 0, 0]);
            leaf.stamp
                .unwrap_or(Stamp { len: 0, mtime_ns: 0, ctime_ns: 0, ino: 0, dev: 0 })
                .put(&mut bytes);
            bytes.extend_from_slice(&leaf.id.0);
        }
        if snapshot.is_some() {
            bytes.extend_from_slice(&marker.unwrap_or([0; SNAPSHOT_BYTES]));
        }
        Ok(bytes)
    }
}

/// The slots found at `x/mod.rs` or at both, by their file name's subject: where a slot's file
/// is read and printed from.
pub(crate) struct Found {
    flags: BTreeMap<ContentId, u8>,
}

impl Found {
    pub(crate) fn new() -> Found {
        Found { flags: BTreeMap::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("workspace")
    }

    fn write(root: &Path, name: &str, bytes: &[u8]) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        std::fs::write(path, bytes).expect("write");
    }

    #[test]
    fn dense_text_runs_keep_empty_and_multibyte_entries() {
        let mut texts = CapTexts::new();
        let runs = ["", "café", "", "日", ""];
        for (i, run) in runs.iter().enumerate() {
            assert_eq!(texts.try_push(run).expect("text") as usize, i);
        }
        assert_eq!(texts.ends.as_slice(), &[0, 5, 5, 8, 8]);
        assert_eq!(texts.bytes.as_slice(), "café日".as_bytes());
        assert!(texts.iter().eq(runs));
        assert_eq!(texts.get(runs.len()), None);
    }

    #[test]
    fn module_conflicts_keep_the_reported_order_and_disappearing_path_fallback() {
        let temp = workspace();
        let root = temp.path();
        let slot = "src/child.rs";
        for path in [slot, "src/child.bl", "src/child/mod.rs", "src/child/mod.bl"] {
            write(root, path, b"");
        }
        let (first, second) = both_paths(root, slot).unwrap_or_else(|_| panic!("module conflict"));
        assert_eq!((first.as_ref(), second.as_ref()), ("src/child.bl", slot));

        for path in ["src/child.bl", "src/child/mod.rs", "src/child/mod.bl"] {
            std::fs::remove_file(root.join(path)).expect("remove alternate");
        }
        let (first, second) = both_paths(root, slot).unwrap_or_else(|_| panic!("changed module"));
        assert_eq!((first.as_ref(), second.as_ref()), (slot, "src/child/mod.rs"));
    }

    #[test]
    fn a_stamp_with_no_inode_is_none() {
        let stamps = FromMeta { swept_at_ns: 0 };
        let stamp = Stamp { len: 3, mtime_ns: 1, ctime_ns: 1, ino: 9, dev: 1 };
        let meta = Stat { len: 3, dir: false, stamp: Some(stamp) };
        assert_eq!(stamps.stamp("src/main.rs", &meta), Some(stamp));
        assert_eq!(
            stamps.stamp("src/main.rs", &Stat { stamp: Some(Stamp { ino: 0, ..stamp }), ..meta }),
            None
        );
    }

    #[test]
    fn target_folders_list_their_rust_files() {
        for folder in ["tests", "examples", "benches"] {
            assert!(wanted(folder, "mm.rs", false, false));
            assert!(!wanted(folder, "notes.txt", false, false));
        }
        assert!(!wanted("m", "mm.rs", false, false));
        assert!(wanted("app", "build.rs", false, false));
        assert!(wanted("", "build.rs", false, false));
        assert!(wanted("", "target", true, false));
        assert!(!wanted("", "target", true, true));
        assert!(!wanted("", ".blaze", true, false));
        assert!(!wanted("", ".git", true, false));
        assert!(wanted("crates", "target", true, true));
    }

    #[test]
    fn the_home_a_command_writes_does_not_move_the_root_listing() {
        let temp = workspace();
        let root = temp.path();
        let id = || {
            let listing = list_dir(root, "").expect("list");
            listing_id(listing.as_ref().map(Listing::entries)).1
        };
        write(root, "Cargo.toml", b"x");
        write(root, "crates/a/Cargo.toml", b"x");
        let before = id();
        write(root, blaze_paths::checkout::LAST, b"x");
        assert_eq!(id(), before);
        write(root, "crates2/b/Cargo.toml", b"x");
        assert_ne!(id(), before);
    }

    #[test]
    fn git_and_cargo_entries_leave_the_units_source_equal() {
        let temp = workspace();
        let clone = temp.path().join("clone");
        let worktree = temp.path().join("worktree");
        let stamps = FromMeta { swept_at_ns: 0 };
        let source = |root: &Path, manifests: &[&str]| {
            let mut rows = Rows::new();
            let mut text = std::vec::Vec::new();
            for manifest in manifests {
                read_manifest(root, &stamps, manifest, &mut rows, &mut text).expect("manifest");
            }
            read_listing(root, &stamps, "", &mut rows).expect("listing");
            units_source(rows.rows.iter().map(|row| (rows.path(row), row)))
        };
        for root in [&clone, &worktree] {
            write(root, "Cargo.toml", b"x");
            write(root, "crates/a/Cargo.toml", b"x");
        }
        write(&clone, ".git/HEAD", b"x");
        write(&clone, "target/debug/.cargo-lock", b"x");
        write(&worktree, ".git", b"x");
        let base = source(&worktree, &["Cargo.toml"]);
        assert_ne!(source(&clone, &["Cargo.toml"]), base);
        write(&clone, TARGET_TAG, b"Signature: 8a477f597d28d172789f06886806bc55\n# cargo\n");
        assert_eq!(source(&clone, &["Cargo.toml"]), base);
        write(&clone, TARGET_TAG, b"Signature: not cargo's\n");
        assert_ne!(source(&clone, &["Cargo.toml"]), base);
        assert_ne!(source(&worktree, &["Cargo.toml", "crates/b/Cargo.toml"]), base);
        write(&worktree, "src/main.rs", b"x");
        let with_src = source(&worktree, &["Cargo.toml"]);
        assert_ne!(with_src, base);
        write(&worktree, "crates2/b/Cargo.toml", b"x");
        assert_ne!(source(&worktree, &["Cargo.toml"]), with_src);
    }

    #[test]
    fn a_module_put_in_the_home_store_moves_the_units_source_and_nothing_else_does() {
        let temp = workspace();
        let root = temp.path().join("data");
        let home = temp.path().join("home/.blaze");
        write(&root, "Cargo.toml", b"x");
        write(&home, "proc-macro/modules/aaaa/wasm-sha256", b"x");
        let stamps = FromMeta { swept_at_ns: 0 };
        let mut rows = Rows::new();
        read_home_listing(Some(&home), &stamps, crate::macros::MODULE_LISTING, &mut rows)
            .expect("listing");
        let source = |rows: &Rows| units_source(rows.rows.iter().map(|row| (rows.path(row), row)));
        let bytes = Leaves::bytes(&rows).expect("seal");
        let (last, _) = Leaves::of(&bytes).expect("parse");
        let follow = || {
            Follow { stamps, plant: Plant::None }.follow(&root, Some(&home), &last).expect("follow")
        };
        let same = follow();
        assert!(!same.layout_moved);
        assert_eq!(source(&same.now), source(&rows));
        write(&home, "proc-macro/modules/bbbb/wasm-sha256", b"x");
        let changed = follow();
        assert!(changed.layout_moved);
        assert_ne!(source(&changed.now), source(&rows));
    }

    #[test]
    fn mutable_same_tick_edits_with_identical_stamps_are_rehashed() {
        struct Fixed;
        impl Stamps for Fixed {
            fn stamp(&self, _: &str, meta: &Stat) -> Option<Stamp> {
                meta.stamp.map(|stamp| Stamp {
                    len: stamp.len,
                    mtime_ns: 1,
                    ctime_ns: 1,
                    ino: 7,
                    dev: 1,
                })
            }
            fn swept_at_ns(&self) -> u64 {
                2
            }
            fn granularity_ns(&self) -> u64 {
                10
            }
        }
        let temp = workspace();
        let root = temp.path();
        let stamp = Stamp { len: 1, mtime_ns: 1, ctime_ns: 1, ino: 7, dev: 1 };
        let mut rows = Rows::new();
        rows.push(LeafKind::Slot, 0, "main.rs", Some(stamp), ContentId::of(FILE_DOMAIN, b"a"));
        for text in [b"b", b"c"] {
            write(root, "main.rs", text);
            let bytes = Leaves::bytes(&rows).expect("seal");
            let (last, _) = Leaves::of(&bytes).expect("parse");
            let (edited, count) = Follow { stamps: Fixed, plant: Plant::None }
                .follow_marked(root, None, &last, None)
                .expect("follow");
            assert_eq!(count, 1);
            assert!(edited.changed(0));
            assert_eq!(edited.now.rows[0].id, ContentId::of(FILE_DOMAIN, text));
            assert_eq!(edited.now.rows[0].stamp, None);
            rows = edited.now;
        }
    }

    #[test]
    fn the_sweep_follows_what_was_read_and_nothing_else() {
        let temp = workspace();
        let root = temp.path();
        write(root, "Cargo.toml", b"[package]\nname = \"a\"\n");
        write(root, "src/main.rs", b"fn main() {}\n");
        write(root, "notes.txt", b"unread");
        let stamps = FromMeta { swept_at_ns: u64::MAX };
        let mut rows = Rows::new();
        let mut text = std::vec::Vec::new();
        read_manifest(root, &stamps, "Cargo.toml", &mut rows, &mut text).expect("manifest");
        read_manifest(root, &stamps, "m/Cargo.toml", &mut rows, &mut text)
            .expect("absent manifest");
        read_listing(root, &stamps, "src", &mut rows).expect("listing");
        opened(
            "src/main.rs",
            probe_slot(root, &stamps, "src/main.rs", false).unwrap_or_else(|_| panic!("slot")),
            &mut rows,
        );
        opened(
            "src/a.rs",
            probe_slot(root, &stamps, "src/a.rs", true).unwrap_or_else(|_| panic!("absent module")),
            &mut rows,
        );
        let bytes = Leaves::bytes(&rows).expect("seal");
        let (last, _) = Leaves::of(&bytes).expect("parse");
        let sweep =
            || Follow { stamps, plant: Plant::None }.follow(root, None, &last).expect("follow");
        assert!((0..last.len()).all(|i| !sweep().changed(i)));
        write(root, "notes.txt", b"an unrelated edit");
        assert!((0..last.len()).all(|i| !sweep().changed(i)));
        write(root, "src/a/mod.rs", b"pub fn a() {}\n");
        let found = sweep();
        assert_eq!(
            (0..last.len())
                .filter(|&i| found.changed(i))
                .map(|i| last.path(i))
                .collect::<std::vec::Vec<_>>(),
            ["src/a.rs"]
        );
        write(root, "m/Cargo.toml", b"[package]\nname = \"m\"\n");
        let found = sweep();
        assert!(found.layout_moved);
        let manifest =
            (0..last.len()).find(|&i| last.path(i) == "m/Cargo.toml").expect("manifest row");
        assert!(found.changed(manifest));
        write(root, "src/main.rs", b"fn main() { println!(\"hi\"); }\n");
        let found = sweep();
        let main = (0..last.len()).find(|&i| last.path(i) == "src/main.rs").expect("main row");
        assert!(found.changed(main));
    }

    #[test]
    fn split_above_and_above_checkout_io_cover_subdir_ancestor_into_start_and_past_top() {
        let temp = workspace();
        let root = temp.path().join("sub/ws");
        std::fs::create_dir_all(&root).expect("checkout");
        write(temp.path(), "far_under/code.rs", b"pub fn under() -> u32 { 7 }");
        write(temp.path(), "sub/sibling/a.rs", b"pub fn a() -> u32 { 1 }");
        let mut buf = std::vec::Vec::new();
        assert!(
            stat_checkout_entry(&root, "../../far_under/code.rs")
                .unwrap_or_else(|_| panic!("stat"))
                .is_some()
        );
        read_checkout_file(&root, "../../far_under/code.rs", &mut buf)
            .unwrap_or_else(|_| panic!("read"));
        assert_eq!(buf, b"pub fn under() -> u32 { 7 }");
        buf.clear();
        assert!(
            stat_checkout_entry(&root, "../../sub/sibling/a.rs")
                .unwrap_or_else(|_| panic!("stat"))
                .is_some()
        );
        read_checkout_file(&root, "../../sub/sibling/a.rs", &mut buf)
            .unwrap_or_else(|_| panic!("read"));
        assert_eq!(buf, b"pub fn a() -> u32 { 1 }");
        let beyond = "../".repeat(root.components().count() + 2) + "nope.rs";
        assert!(
            stat_checkout_entry(&root, &beyond).unwrap_or_else(|_| panic!("past top")).is_none()
        );
        assert!(
            matches!(read_checkout_file(&root, &beyond, &mut buf), Err(Unread::Fs(error)) if error.kind() == std::io::ErrorKind::NotFound)
        );
    }

    #[test]
    fn leaves_round_trip_and_refuse_a_torn_table() {
        let mut rows = Rows::new();
        let stamp = Stamp { len: 1, mtime_ns: 2, ctime_ns: 3, ino: 4, dev: 5 };
        rows.push(LeafKind::Slot, MODULE, "src/a.rs", Some(stamp), ContentId([1; 32]));
        rows.push(LeafKind::Listing, 0, "src", None, ContentId([3; 32]));
        let bytes = Leaves::bytes(&rows).expect("seal");
        let (last, older) = Leaves::of(&bytes).expect("read");
        assert!(older.is_none());
        assert_eq!(last.len(), 2);
        assert_eq!(last.path(0), "src/a.rs");
        assert_eq!(last.row(0).stamp, Some(stamp));
        assert!(matches!(Leaves::of(&bytes[..bytes.len() - 2]), Err(CliError::Leaves(_))));
        let (old, reason) = Leaves::of(b"BCL3\x03\x00\x00\x00").expect("older form");
        assert_eq!(old.len(), 0);
        assert!(reason.is_some());
    }

    #[test]
    fn follow_reads_only_recorded_files_and_rechecks_absent_module_probe() {
        let workspace = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("checkout");
        let root = workspace.path();
        std::fs::create_dir_all(root.join("src")).expect("src");
        std::fs::write(
            root.join("src/main.rs"),
            b"fn main() {}
",
        )
        .expect("source");
        let stamps = FromMeta { swept_at_ns: u64::MAX };
        let mut rows = Rows::new();
        opened(
            "src/main.rs",
            probe_slot(root, &stamps, "src/main.rs", false).unwrap_or_else(|_| panic!("main")),
            &mut rows,
        );
        opened(
            "src/extra.rs",
            probe_slot(root, &stamps, "src/extra.rs", true).unwrap_or_else(|_| panic!("absent")),
            &mut rows,
        );
        let bytes = Leaves::bytes(&rows).expect("seal");
        let (last, _) = Leaves::of(&bytes).expect("parse");
        let follow = Follow { stamps, plant: Plant::None };
        let unchanged = follow.follow(root, None, &last).expect("first follow");
        assert!((0..last.len()).all(|i| !unchanged.changed(i)));
        std::fs::write(root.join("unread.txt"), b"ignored").expect("unread");
        let unrelated = follow.follow(root, None, &last).expect("unrelated follow");
        assert!((0..last.len()).all(|i| !unrelated.changed(i)));
        std::fs::write(
            root.join("src/extra.rs"),
            b"pub fn new() {}
",
        )
        .expect("new module");
        let changed = follow.follow(root, None, &last).expect("module follow");
        let extra = (0..last.len()).find(|&i| last.path(i) == "src/extra.rs").expect("extra row");
        let main = (0..last.len()).find(|&i| last.path(i) == "src/main.rs").expect("main row");
        assert!(changed.changed(extra));
        assert!(!changed.changed(main));
    }

    #[test]
    fn probe_record_checks_pin_and_size_before_decoding() {
        use blaze_build_script::c_tasks_probe::{
            ProbeAnswer, ProbeKey, canonical_reply_digest, encode_answer,
        };
        use blaze_build_script::facts::cc_probe_subject;
        let home = tempfile::tempdir_in(std::env::current_dir().unwrap()).expect("home");
        let key = ProbeKey(ContentId([0x11; 32]));
        let answer = ProbeAnswer {
            code: 0,
            stdout: std::string::String::from("ok"),
            stderr: std::string::String::new(),
        };
        let mut raw = std::vec::Vec::new();
        encode_answer(&answer, &mut raw);
        let mut sealed = raw.as_slice().to_vec();
        sealed.extend_from_slice(&ContentId::of("blaze expansion record seal 1", raw.as_slice()).0);
        let active_answerer = blaze_proc_macro::probe_clang::default_answerer_strategy_id();
        let pin = [0x55; 32];
        let sdk = blaze_build_script::facts::sdk_id_digest("");
        let subject = cc_probe_subject(&active_answerer, &pin, &sdk, &key);
        let key_hex = subject.as_str().rsplit('\n').next().expect("key");
        let path = home.path().join("build-script/records/c-probe");
        std::fs::create_dir_all(&path).expect("probe folder");
        std::fs::write(path.join(key_hex), &sealed).expect("sealed answer");
        let parsed =
            blaze_build_script::facts::parse_cc_probe_subject(subject.as_str()).expect("subject");
        assert_eq!(
            read_c_probe_reply_with(
                Some(home.path()),
                parsed,
                key_hex,
                &active_answerer,
                &pin,
                &sdk
            )
            .expect("valid"),
            canonical_reply_digest(&answer)
        );
        assert_eq!(
            read_c_probe_reply_with(
                Some(home.path()),
                parsed,
                key_hex,
                &active_answerer,
                &[0x77; 32],
                &sdk
            )
            .expect("stale"),
            crate::engine_script_reads::NONE
        );
        std::fs::write(
            path.join(key_hex),
            vec![0u8; blaze_proc_macro::probe_clang::MAX_RECORD_BYTES as usize + 1],
        )
        .expect("oversize");
        assert_eq!(
            read_c_probe_reply_with(
                Some(home.path()),
                parsed,
                key_hex,
                &active_answerer,
                &pin,
                &sdk
            )
            .expect("oversize"),
            crate::engine_script_reads::NONE
        );
    }

    #[test]
    fn sweep_c_probe_reply_validates_selectively_through_home_dir() {
        use blaze_build_script::c_tasks_probe::{
            ProbeAnswer, ProbeKey, canonical_reply_digest, encode_answer,
        };
        use blaze_build_script::facts::cc_probe_subject;
        let home = workspace();
        let answerer = blaze_proc_macro::probe_clang::default_answerer_strategy_id();
        let pin = [0x55; 32];
        let sdk = blaze_build_script::facts::sdk_id_digest("");
        let keys = [ProbeKey(ContentId([0x11; 32])), ProbeKey(ContentId([0x22; 32]))];
        let answers = [
            ProbeAnswer {
                code: 0,
                stdout: std::string::String::from("first"),
                stderr: std::string::String::new(),
            },
            ProbeAnswer {
                code: 0,
                stdout: std::string::String::from("second"),
                stderr: std::string::String::new(),
            },
        ];
        let subjects = keys.map(|key| cc_probe_subject(&answerer, &pin, &sdk, &key));
        let path = home.path().join("build-script/records/c-probe");
        std::fs::create_dir_all(&path).expect("folder");
        let put = |index: usize, answer: &ProbeAnswer| {
            let mut bytes = std::vec::Vec::new();
            encode_answer(answer, &mut bytes);
            let mut sealed = bytes.as_slice().to_vec();
            sealed.extend_from_slice(
                &ContentId::of("blaze expansion record seal 1", bytes.as_slice()).0,
            );
            let key = subjects[index].as_str().rsplit('\n').next().expect("key");
            std::fs::write(path.join(key), sealed).expect("record");
        };
        let read = |index: usize| {
            let key = subjects[index].as_str().rsplit('\n').next().expect("key");
            let parsed =
                blaze_build_script::facts::parse_cc_probe_subject(subjects[index].as_str())
                    .expect("subject");
            read_c_probe_reply_with(Some(home.path()), parsed, key, &answerer, &pin, &sdk)
                .expect("reply")
        };
        for (index, answer) in answers.iter().enumerate() {
            put(index, answer);
            assert_eq!(read(index), canonical_reply_digest(answer));
        }
        let before_b = read(1);
        let changed = ProbeAnswer {
            code: 1,
            stdout: std::string::String::new(),
            stderr: std::string::String::from("changed"),
        };
        put(0, &changed);
        assert_eq!(read(0), canonical_reply_digest(&changed));
        assert_ne!(read(0), canonical_reply_digest(&answers[0]));
        assert_eq!(read(1), before_b, "another probe's record must not change");
    }

    #[test]
    fn served_script_file_and_listing_rows_validate_by_batched_stamp_and_rehash_on_edit() {
        use crate::engine_script_reads::{
            CheckoutSweep, NONE, NOT_A_FILE, ReadKind, settled_meta_stamp,
        };
        use blaze_proc_macro::script_sandbox::{self, Tree};

        let temp = workspace();
        let root = temp.path();
        let first = b"version-one-payload\n";
        let second = b"version-two-edited-payload!\n";
        write(root, "crates/pkg/data.txt", first);
        let file_id = script_sandbox::file_answer(first);
        let dir_id = script_sandbox::listing_answer([(b"data.txt".as_slice(), false)].into_iter());
        let racy = FromMeta::now();
        assert_eq!(
            settled_meta_stamp(
                root,
                &racy,
                Plant::None,
                ReadKind::File,
                "crates/pkg/data.txt",
                file_id
            ),
            None
        );
        std::thread::sleep(std::time::Duration::from_millis(30));
        let settled = FromMeta::now();
        let file_stamp = settled_meta_stamp(
            root,
            &settled,
            Plant::None,
            ReadKind::File,
            "crates/pkg/data.txt",
            file_id,
        )
        .expect("settled file");
        let dir_stamp = settled_meta_stamp(
            root,
            &settled,
            Plant::None,
            ReadKind::Listing,
            "crates/pkg",
            dir_id,
        )
        .expect("settled directory");
        assert_eq!(
            settled_meta_stamp(
                root,
                &settled,
                Plant::None,
                ReadKind::File,
                "crates/pkg/data.txt",
                NOT_A_FILE
            ),
            None
        );
        assert_eq!(
            settled_meta_stamp(
                root,
                &settled,
                Plant::None,
                ReadKind::File,
                "crates/pkg/data.txt",
                NONE
            ),
            None
        );
        let mut rows = Rows::new();
        rows.push(
            LeafKind::ScriptFile,
            DIRECT_PATH,
            "crates/pkg/data.txt",
            Some(file_stamp),
            file_id,
        );
        rows.push(LeafKind::ScriptListing, DIRECT_PATH, "crates/pkg", Some(dir_stamp), dir_id);
        let bytes = Leaves::bytes(&rows).expect("seal");
        let (last, _) = Leaves::of(&bytes).expect("parse");
        let canary = Tree::Mem {
            files: std::sync::Arc::new(vec![(
                "crates/pkg/data.txt".to_owned(),
                b"CANARY-MUST-NOT-BE-READ".to_vec(),
            )]),
            submodules: std::sync::Arc::from([]),
            git: None,
        };
        let mut canary_sweep = CheckoutSweep::new(canary);
        let follow = Follow { stamps: FromMeta::now(), plant: Plant::None };
        let (unchanged, _) = follow
            .follow_served(root, None, &last, None, Some(&mut canary_sweep))
            .expect("unchanged");
        assert!(!unchanged.changed(0) && !unchanged.changed(1));
        assert_eq!(unchanged.now.rows[0].id, file_id, "a settled stamp must not read canary bytes");

        write(root, "crates/pkg/data.txt", second);
        let edited = Tree::Mem {
            files: std::sync::Arc::new(vec![("crates/pkg/data.txt".to_owned(), second.to_vec())]),
            submodules: std::sync::Arc::from([]),
            git: None,
        };
        let mut edited_sweep = CheckoutSweep::new(edited);
        let (changed, _) = Follow { stamps: FromMeta::now(), plant: Plant::None }
            .follow_served(root, None, &last, None, Some(&mut edited_sweep))
            .expect("edited");
        assert!(changed.changed(0));
        assert_eq!(changed.now.rows[0].id, script_sandbox::file_answer(second));
        assert!(!changed.changed(1));
    }
}
