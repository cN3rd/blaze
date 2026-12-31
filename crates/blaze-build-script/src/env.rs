//! The environment a script is given: exactly what the Cargo Book's "Environment variables
//! Cargo sets for build scripts" documents, computed from the unit graph, and nothing of the
//! machine. Paths are the sandbox's view (decision D96): a dependency's package at `/package`, a
//! member at `/workspace/<dir>` with its workspace above it, and `OUT_DIR` an in-memory folder
//! at `/target/debug/build/<name>-<config>/out`, the shape scripts parse (tempo-node takes the
//! profile from its fourth part from the end).
//!
//! What is set, for `check` (the dev profile):
//!
//! - `CARGO_MANIFEST_DIR`, `CARGO_MANIFEST_PATH`, `CARGO_MANIFEST_LINKS` (with `links`);
//! - `CARGO_FEATURE_<NAME>` = `1` for each feature, uppercased, `-` as `_`;
//! - `CARGO_CFG_<NAME>` for each cfg of the target the crate is built for: a flag as an empty
//!   value, a name with values as the values joined by `,` (in the target description's
//!   sorted order); `test` and `proc_macro`, which no `--print cfg` gives, left out;
//! - `OUT_DIR`, `TARGET`, `HOST`, `OPT_LEVEL` `0`, `DEBUG` `true`, `PROFILE` `debug`;
//! - `RUSTC` `rustc` and `RUSTDOC` `rustdoc` (names the sandbox's process host answers, not
//!   paths), `CARGO` `cargo`, `CARGO_ENCODED_RUSTFLAGS` empty;
//! - `CARGO_PKG_*` from the manifest, absent values as `""`;
//! - `DEP_<LINKS>_<KEY>` from each direct dependency's `links` metadata;
//! - for an `-apple-darwin` target, `MACOSX_DEPLOYMENT_TARGET`
//!   ([`crate::toolchain::MACOS_MIN`]): not cargo's, but what `cc` reads first, so it never asks
//!   `xcrun --show-sdk-version` (a deferred tool) for the `-mmacosx-version-min` of its
//!   compiles; a compiler probe's row (pins/answers/clang.json) is keyed with it;
//! - for each pinned native input the root manifest grants the package
//!   (docs/plan/design/native-inputs.md), its declared variable set to its mount's guest
//!   path, `/native/<name>` ([`Env::give_native`]); never a path of the machine.
//!
//! Not set: `RUSTC_WRAPPER`, `RUSTC_WORKSPACE_WRAPPER`, `RUSTC_LINKER`, `PATH`, `HOME`, and every
//! variable of the user's: a switch such as `LIBC_CI` is unset.
//!
//! The parallelism a script's children get is NOT in [`Env`]: a job count is a hint about the
//! machine, never an input of the run's result, so it is in no key and no record (rules 21, 25).
//! A run is given [`Env::for_run`], a [`RunEnv`] (another type, so no key can take it): the keyed
//! variables and its [`Jobs`]:
//!
//! - a wasm run ([`Jobs::One`], it has no threads): `NUM_JOBS` `1`, no jobserver;
//! - a native run ([`Jobs::Shared`]): `NUM_JOBS` the command's worker count and
//!   `CARGO_MAKEFLAGS` naming the command's jobserver fifo exactly as cargo writes it
//!   ([`makeflags`]), which the `jobserver` crate (`cc`'s `parallel`), cmake and make read
//!   (`CARGO_MAKEFLAGS`, then `MAKEFLAGS`, then `MFLAGS`; `NUM_JOBS` only when none is set).

use blaze_expand::seen::SeenRoot;
use blaze_ids::Hasher;
use blaze_unit_graph::{CfgAtom, PackageMetaVars};
use std::string::String as CapString;

/// The manifest's package facts a script is told (`CARGO_PKG_*`); an absent value is `""`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PackageFacts<'s> {
    pub name: &'s str,
    /// The full version: `2.1.2+zstd.1.5.7`.
    pub version: &'s str,
    /// The `[package]` metadata (`CARGO_PKG_AUTHORS`, ..), from the one table (blaze-manifest
    /// layout meta.rs, carried as `UnitGraph::meta`): an unstated key `""` as cargo sets it.
    /// `None`: the graph does not carry it, and the script is told none of those names.
    pub meta: Option<PackageMetaVars<'s>>,
    pub links: Option<&'s str>,
}

/// One `links` metadata pair of a direct dependency: `DEP_<LINKS>_<KEY>=value`.
#[derive(Clone, Copy, Debug)]
pub struct DepMetadata<'s> {
    pub links: &'s str,
    pub key: &'s str,
    pub value: &'s str,
}

/// What the environment is computed from.
#[derive(Clone, Copy, Debug)]
pub struct Given<'s> {
    pub package: PackageFacts<'s>,
    /// What the script sees as its package's root (D96): `SeenRoot::Package` for a dependency
    /// (`/package`), `SeenRoot::member(dir)` for a workspace member (`/workspace/<dir>`).
    pub seen: SeenRoot<'s>,
    /// The unit's features, sorted.
    pub features: &'s [String],
    /// The cfgs of the target the crate is built for, sorted (the library unit's).
    pub target_cfg: &'s [CfgAtom],
    pub target: &'s str,
    pub host: &'s str,
    pub deps: &'s [DepMetadata<'s>],
}

/// The variables, sorted by name, each once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Env {
    pub vars: Vec<(String, String)>,
}

/// A native input's variable that is already set (by blaze, or by another input): refused, never
/// overwritten (rule 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VarTaken<'v> {
    pub var: &'v str,
}

impl core::fmt::Display for VarTaken<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "the native input's variable `{}` is already set for this script (native-inputs.md)",
            self.var
        )
    }
}

impl Env {
    /// A native input given (native-inputs.md): `var` set to `guest`, the input's mount
    /// (`/native/<name>`), in its sorted place, so it is in the key as every variable is.
    pub fn give_native<'v>(&mut self, var: &'v str, guest: &str) -> Result<(), VarTaken<'v>> {
        // These names belong to the jobserver even before for_run installs them.
        // Accepting them would key one mount and pass another value to the script.
        if matches!(var, "NUM_JOBS" | "CARGO_MAKEFLAGS") {
            return Err(VarTaken { var });
        }
        match self.vars.binary_search_by(|(n, _)| n.as_str().cmp(var)) {
            Ok(_) => Err(VarTaken { var }),
            Err(at) => {
                self.vars.insert(at, (String::from(var), String::from(guest)));
                Ok(())
            }
        }
    }
}

impl Env {
    pub fn get(&self, name: &str) -> Option<&str> {
        let at = self.vars.binary_search_by(|(n, _)| n.as_str().cmp(name)).ok()?;
        Some(self.vars.get(at)?.1.as_str())
    }

    /// Appends the bytes the key hashes: a count, then each name and value length-prefixed.
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&crate::wire_len(self.vars.len()).to_le_bytes());
        for (name, value) in self.vars.iter() {
            out.extend_from_slice(&crate::wire_len(name.len()).to_le_bytes());
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&crate::wire_len(value.len()).to_le_bytes());
            out.extend_from_slice(value.as_bytes());
        }
    }

    /// The environment a run is given: these variables and the job variables of `jobs`
    /// ([`job_vars`]), sorted by name, each once. Never keyed: [`crate::key::KeyInputs`] takes an
    /// [`Env`], and this is a [`RunEnv`].
    pub fn for_run(&self, jobs: Jobs<'_>) -> RunEnv {
        let mut vars = crate::initial_vec(self.vars.len() + 2);
        for (name, value) in self.vars.iter() {
            vars.push((String::from(name), String::from(value)));
        }
        for (name, value) in job_vars(jobs) {
            let at = vars.partition_point(|(n, _)| n.as_str() < name);
            // Override any job variable supplied by the caller.
            match vars.get_mut(at) {
                Some((n, previous)) if n.as_str() == name => *previous = value,
                Some(_) | None => vars.insert(at, (String::from(name), value)),
            }
        }
        RunEnv { vars }
    }
}

/// The environment a run is given ([`Env::for_run`]): the keyed variables and the job
/// variables, sorted by name, each once. A separate type so no key can hold it (rule 25).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunEnv {
    pub vars: Vec<(String, String)>,
}

impl RunEnv {
    pub fn get(&self, name: &str) -> Option<&str> {
        let at = self.vars.binary_search_by(|(n, _)| n.as_str().cmp(name)).ok()?;
        Some(self.vars.get(at)?.1.as_str())
    }
}

/// How many jobs a run's children may run at once: a hint about the machine, never an input of
/// the run's result (no key or record holds it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Jobs<'s> {
    /// One: a wasm run (it has no threads), or a native run given no jobserver (an example's).
    One,
    /// A native run: the command's `workers` and its jobserver's fifo (an absolute path), which
    /// holds the tokens the command lends its scripts' children.
    Shared { workers: core::num::NonZeroU32, fifo: &'s str },
}

/// `CARGO_MAKEFLAGS`' value for the jobserver fifo `fifo`, as cargo writes it (the `jobserver`
/// crate's `Client::configure`: both spellings, for old and new make):
/// `-j --jobserver-fds=fifo:<fifo> --jobserver-auth=fifo:<fifo>`.
pub fn makeflags(fifo: &str) -> String {
    let mut out = crate::initial_text(fifo.len().saturating_mul(2).saturating_add(48));
    out.push_str("-j --jobserver-fds=fifo:");
    out.push_str(fifo);
    out.push_str(" --jobserver-auth=fifo:");
    out.push_str(fifo);
    out
}

/// The job variables of `jobs`, sorted by name: `NUM_JOBS` (`1`, or the worker count) and, for a
/// shared jobserver, `CARGO_MAKEFLAGS` ([`makeflags`]).
pub fn job_vars(jobs: Jobs<'_>) -> Vec<(&'static str, String)> {
    let mut out = crate::initial_vec(2);
    match jobs {
        Jobs::One => out.push(("NUM_JOBS", String::from("1"))),
        Jobs::Shared { workers, fifo } => {
            out.push(("CARGO_MAKEFLAGS", makeflags(fifo)));
            let mut count = crate::initial_text(10);
            // Writing into a string cannot fail (`GuardedString`'s `fmt::Write` never errs).
            _ = core::fmt::Write::write_fmt(&mut count, format_args!("{workers}"));
            out.push(("NUM_JOBS", count));
        }
    }
    out
}

/// `-` as `_`, uppercased: how Cargo spells a feature or cfg name in a variable's name.
fn shout(out: &mut CapString, name: &str) {
    for ch in name.chars() {
        out.push(if ch == '-' { '_' } else { ch.to_ascii_uppercase() });
    }
}

/// The 16 hex digits naming a configuration in `OUT_DIR`'s path. Frame features
/// and cfgs separately and use the guest root so host checkout paths stay private.
fn config<'a>(given: &Given<'_>, digits: &'a mut [u8; 16]) -> &'a str {
    let mut hasher = Hasher::new("blaze v2 build-script out-dir 2");
    hasher
        .part(given.package.name.as_bytes())
        .part(given.package.version.as_bytes())
        .part(given.seen.mount().as_bytes())
        .part(given.seen.folder().as_bytes())
        .part(given.host.as_bytes())
        .part(given.target.as_bytes())
        .update(&crate::wire_len(given.features.len()).to_le_bytes());
    for feature in given.features {
        hasher.part(feature.as_bytes());
    }
    hasher.update(&crate::wire_len(given.target_cfg.len()).to_le_bytes());
    for atom in given.target_cfg {
        hasher.part(atom.name.as_bytes()).opt_part(atom.value.as_ref().map(|v| v.as_bytes()));
    }
    let id = hasher.finish();
    let [a, b, c, d, e, f, g, h, ..] = id.0;
    const_hex::encode_to_str(&[a, b, c, d, e, f, g, h], digits).expect("exact hex output buffer")
}

/// `major.minor.patch[-pre][+build]` split as Cargo's `CARGO_PKG_VERSION_*` give it.
fn version_parts(version: &str) -> (&str, &str, &str, &str) {
    let core_pre = version.split_once('+').map_or(version, |(v, _)| v);
    let (core, pre) = core_pre.split_once('-').unwrap_or((core_pre, ""));
    let mut parts = core.splitn(3, '.');
    (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""), pre)
}

/// The script's environment.
pub fn env(given: &Given<'_>) -> Env {
    build_env(given)
}

fn build_env(given: &Given<'_>) -> Env {
    let mut entries = Vec::new();
    let mut set = |name: &str, value: &str| {
        let order = entries.len();
        entries.push((String::from(name), order, String::from(value)));
    };
    let mut text = CapString::from(given.seen.mount());
    let mut name = CapString::new();

    // D96: the mount and the folder in it come from `SeenRoot`, their one home.
    if !given.seen.folder().is_empty() {
        text.push('/');
        text.push_str(given.seen.folder());
    }
    set("CARGO_MANIFEST_DIR", text.as_str());
    text.push_str("/Cargo.toml");
    set("CARGO_MANIFEST_PATH", text.as_str());
    if let Some(links) = given.package.links {
        set("CARGO_MANIFEST_LINKS", links);
    }

    for feature in given.features {
        name.clear();
        name.push_str("CARGO_FEATURE_");
        shout(&mut name, feature);
        set(name.as_str(), "1");
    }

    // `CARGO_CFG_*`: atoms of one name joined; the atoms are sorted, so a name's are adjacent.
    let mut at = 0;
    let cfg = given.target_cfg;
    while let Some(first) = cfg.get(at) {
        let cfg_name = first.name.as_str();
        let mut end = at;
        let mut separator = "";
        text.clear();
        while let Some(atom) = cfg.get(end).filter(|atom| atom.name.as_str() == cfg_name) {
            if let Some(value) = &atom.value {
                // An empty string is a value too, including in the first position.
                text.push_str(separator);
                text.push_str(value);
                separator = ",";
            }
            end += 1;
        }
        if cfg_name != "test" && cfg_name != "proc_macro" {
            name.clear();
            name.push_str("CARGO_CFG_");
            shout(&mut name, cfg_name);
            set(name.as_str(), text.as_str());
        }
        at = end;
    }

    text.clear();
    text.push_str("/target/debug/build/");
    text.push_str(given.package.name);
    text.push('-');
    text.push_str(config(given, &mut [0; 16]));
    text.push_str("/out");
    set("OUT_DIR", text.as_str());
    set("TARGET", given.target);
    set("HOST", given.host);
    // No `NUM_JOBS` here: a job count is the machine's, never keyed (`Env::for_run` adds it).
    set("OPT_LEVEL", "0");
    set("DEBUG", "true");
    set("PROFILE", "debug");
    set("RUSTC", "rustc");
    set("RUSTDOC", "rustdoc");
    set("CARGO", "cargo");
    set("CARGO_ENCODED_RUSTFLAGS", "");
    if given.target.ends_with("-apple-darwin") {
        set("MACOSX_DEPLOYMENT_TARGET", crate::toolchain::MACOS_MIN);
    }

    let p = &given.package;
    let (major, minor, patch, pre) = version_parts(p.version);
    for (name, value) in [
        ("CARGO_PKG_NAME", p.name),
        ("CARGO_PKG_VERSION", p.version),
        ("CARGO_PKG_VERSION_MAJOR", major),
        ("CARGO_PKG_VERSION_MINOR", minor),
        ("CARGO_PKG_VERSION_PATCH", patch),
        ("CARGO_PKG_VERSION_PRE", pre),
    ] {
        set(name, value);
    }
    if let Some(meta) = p.meta {
        for (name, value) in meta.pairs() {
            set(name, value);
        }
    }

    for dep in given.deps {
        name.clear();
        name.push_str("DEP_");
        shout(&mut name, dep.links);
        name.push('_');
        shout(&mut name, dep.key);
        set(name.as_str(), dep.value);
    }

    // Sorted by name; a later value of one name (a `DEP_` pair printed twice) wins, as the
    // last `export` would.
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    entries.dedup_by(|a, b| a.0 == b.0);
    Env { vars: Vec::from_iter(entries.into_iter().map(|(name, _, value)| (name, value))) }
}
