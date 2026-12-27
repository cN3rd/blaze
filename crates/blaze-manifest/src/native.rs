//! A workspace's pinned native inputs (docs/plan/design/native-inputs.md, D232): the root
//! manifest's `[workspace.metadata.blaze.native.<name>]` tables and the pin file each names,
//! read strictly. A key the reader does not know is an error naming it, its path and the known
//! keys; nothing is guessed or defaulted past what is written
//! here.
//!
//! ```toml
//! [workspace.metadata.blaze.native.cef]
//! pin = "pins/cef.json"            # workspace-relative; its targets name the archives
//! env = "CEF_PATH"                 # set to `/native/cef` for each granted package's script
//! packages = ["cef-dll-sys"]       # `pkg`, or `pkg/feature`: given only with that feature on
//! ```
//!
//! The pin file is JSON:
//!
//! ```json
//! {"version": "...", "release": "https://host/folder/",
//!  "targets": {"aarch64-apple-darwin": {"name": "x.tar.gz", "size": 123, "sha256": "<hex>",
//!                                       "top": "x", "tree": "<hex>" | "PENDING"}},
//!  "source": {...}, "about": "..."}
//! ```
//!
//! What a script sees is only the mount's guest path (`/native/<name>`) and the tree's digest
//! (in its key): nothing here names a host path, so nothing of the machine reaches a key
//! (rule 21). Fetching, verifying and unpacking the archive is blaze-fetch's `native`. Pure:
//! text in, a table or a refusal out.
//!
//! Packages can also opt into declarative C compilation with `[package.metadata.blaze.native]`
//! or name multiple C units with `[package.metadata.blaze.native.<name>]`.

extern crate alloc;

use alloc::{
    format,
    string::{String as StdString, ToString},
};
use core::fmt;
use core::ops::Range;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use serde::Deserialize;
use toml_edit::{Document, Item};

/// The dialect selected for a native C unit.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum CDialect {
    Gnu11,
    Gnu17,
    Gnu23,
    C11,
    C17,
    C23,
}

impl CDialect {
    pub const ALL: [Self; 6] =
        [Self::C11, Self::C17, Self::C23, Self::Gnu11, Self::Gnu17, Self::Gnu23];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::C11 => "c11",
            Self::C17 => "c17",
            Self::C23 => "c23",
            Self::Gnu11 => "gnu11",
            Self::Gnu17 => "gnu17",
            Self::Gnu23 => "gnu23",
        }
    }

    pub const fn is_c23(self) -> bool {
        matches!(self, Self::C23 | Self::Gnu23)
    }
}

/// The safety mode selected for a native C unit.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[repr(u8)]
pub enum CSafetyMode {
    CheckedPointers,
    RawC,
    LeanSfi,
}

impl CSafetyMode {
    pub fn parse(s: &str) -> Option<Self> {
        [Self::CheckedPointers, Self::RawC, Self::LeanSfi]
            .into_iter()
            .find(|mode| mode.as_str() == s)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CheckedPointers => "checked",
            Self::RawC => "raw",
            Self::LeanSfi => "sfi",
        }
    }

    pub const fn tag_byte(self) -> u8 {
        self as u8
    }
}

impl fmt::Display for CSafetyMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The guest folder every native input is mounted under: `/native/<name>`.
pub const MOUNT: &str = "/native";

/// The text a pin's `tree` holds before its digest is known: the fetch refuses it, printing the
/// digest it computed, to be pinned (as base-tools.md's `PENDING`).
pub const PENDING: &str = "PENDING";

fn item<'i>(parent: &'i Item, key: &str) -> Option<&'i Item> {
    parent.as_table_like()?.get(key)
}

fn place(manifest: &Document<&str>, item: &Item) -> (usize, usize, Range<usize>) {
    let span = item.span().unwrap_or(0..0);
    let before = manifest.raw().get(..span.start).unwrap_or("");
    let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(1, |tail| tail.chars().count() + 1);
    (line, column, span)
}

/// Variables a script is given by blaze itself, which a native input may not set: an exact name,
/// or a prefix ending in `_`.
const RESERVED: &[&str] = &[
    "OUT_DIR",
    "TARGET",
    "HOST",
    "NUM_JOBS",
    "OPT_LEVEL",
    "PROFILE",
    "DEBUG",
    "RUSTC",
    "RUSTDOC",
    "PATH",
    "HOME",
    "CARGO_",
    "DEP_",
    "RUSTC_",
    "BLAZE_",
];

/// Every native input the root manifest declares, sorted by name.
pub struct NativeInputs {
    pub inputs: Vec<NativeInput>,
}

/// One `[workspace.metadata.blaze.native.<name>]` table.
pub struct NativeInput {
    /// Its name: lowercase ASCII letters, digits and `-`; its mount is `/native/<name>`.
    pub name: String,
    /// The pin file, workspace-relative, with no `.`, `..` or empty part.
    pub pin: String,
    /// The variable set to the mount's guest path for each granted script.
    pub env: String,
    /// Which packages' build scripts are given it.
    pub grants: Vec<Grant>,
}

/// A `packages` entry: a package, and the feature it must have on, if any.
pub struct Grant {
    pub package: String,
    pub feature: Option<String>,
}

impl NativeInput {
    /// The guest path the input is mounted at: `/native/<name>`.
    pub fn mount(&self) -> GuestPath<'_> {
        GuestPath { name: self.name.as_str() }
    }

    /// Whether `package`'s script is given this input, `on` saying which of its features are on.
    pub fn granted(&self, package: &str, on: impl Fn(&str) -> bool) -> bool {
        self.grants.iter().any(|grant| {
            grant.package.as_str() == package
                && match &grant.feature {
                    None => true,
                    Some(feature) => on(feature.as_str()),
                }
        })
    }
}

/// `/native/<name>`, written by [`fmt::Display`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GuestPath<'n> {
    pub name: &'n str,
}

impl fmt::Display for GuestPath<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{MOUNT}/{}", self.name)
    }
}

/// Why the root manifest's native table was refused: where (the table's line and column) and
/// the value's path under `workspace.metadata.blaze.native`, with why.
pub struct NativeRefused {
    pub line: usize,
    pub column: usize,
    pub span: Range<usize>,
    pub error: StdString,
}

impl fmt::Display for NativeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Cargo.toml:{}:{}: [workspace.metadata.blaze.native] {}",
            self.line, self.column, self.error
        )
    }
}

impl fmt::Debug for NativeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NativeRefused({self})")
    }
}

impl core::error::Error for NativeRefused {}

fn malformed(path: &str, why: impl fmt::Display) -> StdString {
    format!("{path}: {why}")
}

fn checked_table(table: &Item, path: &str, known: &[&str]) -> Result<(), StdString> {
    let Some(fields) = table.as_table_like() else {
        return Err(malformed(path, "not a TOML table"));
    };
    for (name, _) in fields.iter() {
        if !known.contains(&name) {
            let listed = known
                .iter()
                .map(|field| format!("\"{field}\""))
                .collect::<alloc::vec::Vec<_>>()
                .join(", ");
            return Err(malformed(path, format!("unknown field \"{name}\" (known: {listed})")));
        }
    }
    Ok(())
}

fn required<'t>(table: &'t Item, key: &str, path: &str) -> Result<&'t Item, StdString> {
    item(table, key).ok_or_else(|| malformed(&format!("{path}.{key}"), "missing"))
}

fn required_text<'t>(table: &'t Item, key: &str, path: &str) -> Result<&'t str, StdString> {
    let field = required(table, key, path)?;
    field.as_str().ok_or_else(|| {
        malformed(
            &format!("{path}.{key}"),
            if field.as_datetime().is_some() { "found a datetime" } else { "not a TOML string" },
        )
    })
}

impl NativeInputs {
    /// The native inputs `manifest` (the workspace root's, already read) declares; none when it
    /// has no `[workspace.metadata.blaze.native]`.
    pub fn read(manifest: &Document<&str>) -> Result<NativeInputs, NativeRefused> {
        let mut inputs = Vec::new();
        let root = manifest.as_item();
        let Some(table) = item(root, "workspace")
            .and_then(|w| item(w, "metadata"))
            .and_then(|m| item(m, "blaze"))
            .and_then(|b| item(b, "native"))
        else {
            return Ok(NativeInputs { inputs });
        };
        let refuse = |at: &Item, error: StdString| {
            let (line, column, span) = place(manifest, at);
            NativeRefused { line, column, span, error }
        };
        let Some(map) = table.as_table_like() else {
            return Err(refuse(table, malformed("native", "not a TOML table")));
        };
        let mut variables = BTreeMap::new();
        for (name, _) in map.iter() {
            let at = item(table, name).unwrap_or(table);
            let read = read_input(name, at).map_err(|error| refuse(at, error))?;
            // One variable is set by one input: two would make the script's view depend on
            // which was laid last.
            if let Some(first) = variables.insert(read.env.clone(), name) {
                let why = Twice { var: read.env.as_str(), first };
                return Err(refuse(at, malformed(&format!("{name}.env"), why)));
            }
            inputs.push(read);
        }
        inputs.sort_unstable_by(|a: &NativeInput, b: &NativeInput| {
            a.name.as_str().cmp(b.name.as_str())
        });
        Ok(NativeInputs { inputs })
    }

    /// The input called `name`.
    pub fn get(&self, name: &str) -> Option<&NativeInput> {
        let at = self.inputs.partition_point(|input| input.name.as_str() < name);
        self.inputs.get(at).filter(|input| input.name.as_str() == name)
    }

    /// Each input `package`'s script is given, `on` saying which of its features are on.
    pub fn granted<'s>(&'s self, package: &'s str, on: &'s dyn Fn(&str) -> bool) -> Granted<'s> {
        Granted { iter: self.inputs.iter(), package, on }
    }
}

/// Iterator over the [`NativeInput`]s granted to a package ([`NativeInputs::granted`]).
pub struct Granted<'s> {
    iter: core::slice::Iter<'s, NativeInput>,
    package: &'s str,
    on: &'s dyn Fn(&str) -> bool,
}

impl<'s> Iterator for Granted<'s> {
    type Item = &'s NativeInput;

    fn next(&mut self) -> Option<Self::Item> {
        while let Some(input) = self.iter.next() {
            if input.granted(self.package, self.on) {
                return Some(input);
            }
        }
        None
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (0, Some(self.iter.len()))
    }
}

struct Twice<'t> {
    var: &'t str,
    first: &'t str,
}

impl fmt::Display for Twice<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` is already set by the native input `{}`", self.var, self.first)
    }
}

fn read_input(name: &str, table: &Item) -> Result<NativeInput, StdString> {
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(malformed(
            name,
            "not a native input name (lowercase ASCII letters, digits and `-`)",
        ));
    }
    checked_table(table, name, &["pin", "env", "packages"])?;
    let pin_text = required_text(table, "pin", name)?;
    relative_path(pin_text).map_err(|why| {
        malformed(&format!("{name}.pin"), format!("not a workspace-relative path: {why}"))
    })?;
    let env_text = required_text(table, "env", name)?;
    variable(env_text)
        .map_err(|why| malformed(&format!("{name}.env"), format!("not a variable name: {why}")))?;
    let packages = required(table, "packages", name)?;
    let Some(packages) = packages.as_array() else {
        return Err(malformed(&format!("{name}.packages"), "not a list of package names"));
    };
    let mut grants = Vec::new();
    for (index, entry) in packages.iter().enumerate() {
        let path = format!("{name}.packages[{index}]");
        let text = entry.as_str().ok_or_else(|| {
            malformed(
                &path,
                if entry.as_datetime().is_some() {
                    "found a datetime"
                } else {
                    "not a TOML string"
                },
            )
        })?;
        let (package, feature) = match text.split_once('/') {
            Some((package, feature)) => (package, Some(feature)),
            None => (text, None),
        };
        if crate::names::package_name(package).is_err() {
            return Err(malformed(&path, "not a package name cargo accepts"));
        }
        let feature_bad = match feature {
            None => false,
            Some(feature) => {
                feature.is_empty()
                    || !feature
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_' | '+' | '.'))
            }
        };
        if feature_bad {
            return Err(malformed(
                &path,
                "feature name must use letters, digits, `-`, `_`, `+` and `.`",
            ));
        }
        grants.push(Grant {
            package: String::from(package),
            feature: feature.map(|f| String::from(f)),
        });
    }
    if grants.is_empty() {
        return Err(malformed(
            &format!("{name}.packages"),
            "an input granted to no package is read by nothing",
        ));
    }
    Ok(NativeInput {
        name: String::from(name),
        pin: String::from(pin_text),
        env: String::from(env_text),
        grants,
    })
}

/// A workspace-relative path without a root, drive prefix, NUL or ambiguous component.
fn relative_path(path: &str) -> Result<(), &'static str> {
    if !crate::layout::relative_path(path) {
        if path.contains('\0') {
            return Err("a path cannot contain a NUL byte");
        }
        return Err("a rooted or drive-prefixed path or one with `\\` cannot be used here");
    }
    match path.split('/').all(|part| !part.is_empty() && part != "." && part != "..") {
        true => Ok(()),
        false => Err("a path with an empty, `.` or `..` part could leave the workspace"),
    }
}

/// `[A-Z_][A-Z0-9_]*`, and none blaze sets itself.
fn variable(name: &str) -> Result<(), &'static str> {
    let mut bytes = name.bytes();
    let first_ok = bytes.next().is_some_and(|b| b.is_ascii_uppercase() || b == b'_');
    if !first_ok || !bytes.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_') {
        return Err("a variable is `[A-Z_][A-Z0-9_]*`");
    }
    let reserved = RESERVED.iter().any(|r| match r.ends_with('_') {
        true => name.starts_with(r),
        false => name == *r,
    });
    match reserved {
        true => Err(
            "blaze sets this variable itself (OUT_DIR, TARGET, HOST, NUM_JOBS, OPT_LEVEL, PROFILE, DEBUG, RUSTC*, RUSTDOC, PATH, HOME, CARGO_*, DEP_*, BLAZE_*)",
        ),
        false => Ok(()),
    }
}

/// A pin file: the archives of one native input, one per target.
pub struct NativePin {
    pub version: String,
    /// The URL prefix each archive's `name` is fetched under (percent-encoded by the fetch).
    pub release: String,
    /// (target triple, archive), sorted by triple.
    pub targets: Vec<(String, Archive)>,
}

/// A malformed native pin preserves JSON syntax and typed shape refusals separately.
#[derive(Debug)]
pub enum PinReadError {
    TooLarge { len: usize, most: usize },
    Json(serde_json::Error),
    Schema(serde_json::Error),
    Invalid(&'static str),
    Shape(StdString),
}

impl fmt::Display for PinReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PinReadError::TooLarge { len, most } => {
                write!(f, "pin is {len} bytes, past the {most}-byte JSON limit")
            }
            PinReadError::Json(error) => fmt::Display::fmt(error, f),
            PinReadError::Schema(error) => f.write_str(&error.to_string().replace('`', "\"")),
            PinReadError::Invalid(why) => f.write_str(why),
            PinReadError::Shape(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl core::error::Error for PinReadError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            PinReadError::Json(error) | PinReadError::Schema(error) => Some(error),
            PinReadError::TooLarge { .. } | PinReadError::Invalid(_) | PinReadError::Shape(_) => {
                None
            }
        }
    }
}

/// One archive of a pin: everything the fetch checks before and after unpacking.
pub struct Archive {
    /// The file name under the pin's `release`; its suffix names the format.
    pub name: String,
    /// Its exact length, checked before its digest.
    pub size: u64,
    pub sha256: [u8; 32],
    /// The one folder every entry is under, stripped; `None` keeps the entries' own paths.
    pub top: Option<String>,
    /// The BLAKE3 of the unpacked tree's listing (blaze-fetch `tree`), or still to be pinned.
    pub tree: TreePin,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TreePin {
    /// `"PENDING"`: the fetch refuses, printing the digest it computed.
    Pending,
    Blake3([u8; 32]),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinDocument {
    version: StdString,
    release: StdString,
    targets: alloc::collections::BTreeMap<StdString, PinArchive>,
    #[serde(rename = "about")]
    _about: Option<StdString>,
    #[serde(rename = "source")]
    _source: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinArchive {
    name: StdString,
    size: u64,
    sha256: StdString,
    top: Option<StdString>,
    tree: StdString,
}

impl NativePin {
    /// Read the pin file's `bytes`; the caller names the file in its
    /// error.
    pub fn read(bytes: &[u8]) -> Result<NativePin, PinReadError> {
        const MOST: usize = 256 << 20;
        if bytes.len() > MOST {
            return Err(PinReadError::TooLarge { len: bytes.len(), most: MOST });
        }
        serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(bytes)
            .map_err(PinReadError::Json)?;
        let parsed: serde_json::Value =
            serde_json::from_slice(bytes).map_err(PinReadError::Json)?;
        if !blaze_json_check::representable(&parsed, 128) {
            return Err(PinReadError::Invalid(
                "JSON pin contains an out-of-range number or exceeds 128 levels",
            ));
        }
        let document: PinDocument = serde_json::from_value(parsed).map_err(PinReadError::Schema)?;
        if !document.release.starts_with("https://") || !document.release.ends_with('/') {
            return Err(PinReadError::Shape(
                "release: not a release URL (expected https:// ending in /)".into(),
            ));
        }
        if document.targets.is_empty() {
            return Err(PinReadError::Shape("targets: a pin names at least one target".into()));
        }
        let mut targets = Vec::new();
        for (triple, archive) in document.targets {
            let at = |field: &str, why: &str| {
                PinReadError::Shape(format!("targets.{triple}.{field}: {why}"))
            };
            if relative_path(&archive.name).is_err()
                || archive.name.contains('/')
                || archive.name.starts_with('.')
            {
                return Err(at(
                    "name",
                    "not a archive name (one relative file name not starting with `.`)",
                ));
            }
            if archive.size == 0 {
                return Err(at("size", "not a archive size (must be nonzero)"));
            }
            let sha256 =
                hex32(&archive.sha256).ok_or_else(|| at("sha256", "not a SHA-256 digest"))?;
            let top = archive
                .top
                .map(|top| {
                    if relative_path(&top).is_err() || top.contains('/') {
                        Err(at("top", "not a top folder (one relative folder name)"))
                    } else {
                        Ok(String::from(&top))
                    }
                })
                .transpose()?;
            let tree = if archive.tree == PENDING {
                TreePin::Pending
            } else {
                TreePin::Blake3(
                    hex32(&archive.tree).ok_or_else(|| at("tree", "not a tree digest"))?,
                )
            };
            targets.push((
                String::from(&triple),
                Archive {
                    name: String::from(&archive.name),
                    size: archive.size,
                    sha256,
                    top,
                    tree,
                },
            ));
        }
        Ok(NativePin {
            version: String::from(&document.version),
            release: String::from(&document.release),
            targets,
        })
    }

    /// The archive for `target`; a target the pin does not name is the caller's refusal.
    pub fn archive(&self, target: &str) -> Option<&Archive> {
        self.targets
            .iter()
            .find(|(triple, _)| triple.as_str() == target)
            .map(|(_, archive)| archive)
    }
}

/// 64 lowercase hex digits as 32 bytes.
fn hex32(text: &str) -> Option<[u8; 32]> {
    let bytes = text.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let digit = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    let mut digits = bytes.iter().copied();
    for octet in &mut out {
        *octet = digit(digits.next()?)? << 4 | digit(digits.next()?)?;
    }
    Some(out)
}

const PACKAGE_NATIVE: &str = "package.metadata.blaze.native";
const DEFAULT_C_UNIT: &str = "default";
const SOURCES: &str = "sources";
const INCLUDE_DIRS: &str = "include_dirs";
const DEFINES: &str = "defines";
const LINK_LIBS: &str = "link_libs";
const SAFETY: &str = "safety";
const DIALECT: &str = "std";
const C_UNIT_FIELDS: &[&str] = &[SOURCES, INCLUDE_DIRS, DEFINES, LINK_LIBS, SAFETY, DIALECT];

/// A package's declarative C units, sorted by name.
#[derive(Debug, PartialEq, Eq)]
pub struct PackageNativeC {
    pub units: Vec<NativeCUnit>,
}

/// One native C unit. Source and include paths are relative to the package directory.
#[derive(Debug, PartialEq, Eq)]
pub struct NativeCUnit {
    pub name: String,
    pub sources: Vec<String>,
    pub include_dirs: Vec<String>,
    pub defines: Vec<NativeCDefine>,
    pub link_libs: Vec<String>,
    pub safety: CSafetyMode,
    pub dialect: Option<CDialect>,
}

/// A preprocessor definition spelled `NAME` or `NAME=VALUE` in the manifest.
#[derive(Debug, PartialEq, Eq)]
pub struct NativeCDefine {
    pub name: String,
    pub value: Option<String>,
}

/// Why a package's native table was refused, with its source location.
pub struct PackageNativeRefused {
    pub line: usize,
    pub column: usize,
    pub span: Range<usize>,
    pub error: StdString,
}

impl fmt::Display for PackageNativeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Cargo.toml:{}:{}: [{PACKAGE_NATIVE}] {}", self.line, self.column, self.error)
    }
}

impl fmt::Debug for PackageNativeRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PackageNativeRefused({self})")
    }
}

impl core::error::Error for PackageNativeRefused {}

impl PackageNativeC {
    /// Read the package's C units; unmarked units use raw C safety.
    pub fn read(manifest: &Document<&str>) -> Result<Self, PackageNativeRefused> {
        let mut units = Vec::new();
        let mut table = manifest.as_item();
        for key in PACKAGE_NATIVE.split('.') {
            let Some(child) = item(table, key) else {
                return Ok(Self { units });
            };
            table = child;
        }
        let default_safety = CSafetyMode::RawC;
        let refuse = |at: &Item, error| {
            let (line, column, span) = place(manifest, at);
            PackageNativeRefused { line, column, span, error }
        };
        let Some(map) = table.as_table_like() else {
            return Err(refuse(table, malformed(PACKAGE_NATIVE, "not a TOML table")));
        };
        // A named unit may use a field name, such as `sources`, as its table key.
        let flat_field = map
            .iter()
            .any(|(key, value)| C_UNIT_FIELDS.contains(&key) && value.as_table_like().is_none());
        let only_scalar_fields =
            !map.is_empty() && map.iter().all(|(_, value)| value.as_table_like().is_none());
        if flat_field || only_scalar_fields {
            let unit = read_c_unit(DEFAULT_C_UNIT, table, default_safety)
                .map_err(|error| refuse(table, error))?;
            units.push(unit);
        } else {
            for (name, _) in map.iter() {
                let at = item(table, name).unwrap_or(table);
                units.push(
                    read_c_unit(name, at, default_safety).map_err(|error| refuse(at, error))?,
                );
            }
            units.sort_unstable_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        }
        Ok(Self { units })
    }

    /// Render a canonical TOML fragment for these units, with each resolved safety mode explicit.
    pub fn render_toml(&self) -> String {
        let mut out = String::new();
        let mut define_text = String::new();
        for unit in self.units.iter() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push('[');
            out.push_str(PACKAGE_NATIVE);
            if self.units.len() != 1 || unit.name.as_str() != DEFAULT_C_UNIT {
                out.push('.');
                out.push_str(&toml_edit::Key::new(unit.name.as_str()).to_string());
            }
            out.push_str("]\n");
            write_c_list(&mut out, SOURCES, &unit.sources, |text, out| {
                write_toml_string(text.as_str(), out)
            });
            write_c_list(&mut out, INCLUDE_DIRS, &unit.include_dirs, |text, out| {
                write_toml_string(text.as_str(), out)
            });
            write_c_list(&mut out, DEFINES, &unit.defines, |define, out| {
                define_text.clear();
                define_text.push_str(define.name.as_str());
                if let Some(value) = &define.value {
                    define_text.push('=');
                    define_text.push_str(value.as_str());
                }
                write_toml_string(define_text.as_str(), out);
            });
            write_c_list(&mut out, LINK_LIBS, &unit.link_libs, |text, out| {
                write_toml_string(text.as_str(), out)
            });
            write_c_text(&mut out, SAFETY, unit.safety.as_str());
            if let Some(dialect) = unit.dialect {
                write_c_text(&mut out, DIALECT, dialect.as_str());
            }
        }
        out
    }
}

fn read_c_unit(
    name: &str,
    table: &Item,
    default_safety: CSafetyMode,
) -> Result<NativeCUnit, StdString> {
    // Validate the shape first so an unknown key is reported even when `sources` is absent.
    checked_table(table, name, C_UNIT_FIELDS)?;
    let path = |at: &str, text: &str| {
        relative_path(text)
            .map_err(|why| malformed(at, format!("not a package-relative path: {why}")))?;
        Ok(String::from(text))
    };
    let sources = read_c_list(table, SOURCES, path)?;
    if sources.is_empty() {
        if item(table, SOURCES).is_none() {
            return Err(malformed(SOURCES, "missing"));
        }
        return Err(malformed(SOURCES, "not a source list (a C unit needs at least one source)"));
    }
    let include_dirs = read_c_list(table, INCLUDE_DIRS, path)?;
    let defines = read_c_list(table, DEFINES, |at, text| {
        let (name, value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (text, None),
        };
        let mut chars = name.chars();
        if !chars.next().is_some_and(|c| c == '_' || unicode_ident::is_xid_start(c))
            || !chars.all(unicode_ident::is_xid_continue)
        {
            return Err(malformed(
                at,
                "not a C definition (expected a C identifier as NAME or NAME=VALUE)",
            ));
        }
        Ok(NativeCDefine {
            name: String::from(name),
            value: value.map(|value| String::from(value)),
        })
    })?;
    if defines.len() > 1 {
        let mut names = Vec::with_capacity(defines.len().min(crate::MAX_INITIAL_CAPACITY));
        for (index, define) in defines.iter().enumerate() {
            names.push((define.name.as_str(), index));
        }
        names.as_mut_slice().sort_unstable();
        for (left, right) in names.iter().zip(names.iter().skip(1)) {
            if left.0 == right.0 {
                return Err(malformed(
                    &format!("{DEFINES}[{}]", right.1),
                    "not a C definition: name already defined",
                ));
            }
        }
    }
    let link_libs = read_c_list(table, LINK_LIBS, |at, text| {
        if text.is_empty()
            || !text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
        {
            return Err(malformed(
                at,
                "not a library name (expected ASCII letters, digits, `_`, `+` or `-`)",
            ));
        }
        Ok(String::from(text))
    })?;
    let safety = match item(table, SAFETY) {
        None => default_safety,
        Some(safety) => CSafetyMode::parse(
            safety.as_str().ok_or_else(|| malformed(SAFETY, "not a TOML string"))?,
        )
        .ok_or_else(|| {
            malformed(SAFETY, "not a C safety mode (expected `checked`, `raw` or `sfi`)")
        })?,
    };
    let dialect = match item(table, DIALECT) {
        None => None,
        Some(dialect) => {
            let text = dialect.as_str().ok_or_else(|| malformed(DIALECT, "not a TOML string"))?;
            Some(
                CDialect::ALL
                    .into_iter()
                    .find(|dialect| dialect.as_str() == text)
                    .ok_or_else(|| malformed(DIALECT, format!("unknown variant \"{text}\"")))?,
            )
        }
    };
    Ok(NativeCUnit {
        name: String::from(name),
        sources,
        include_dirs,
        defines,
        link_libs,
        safety,
        dialect,
    })
}

fn read_c_list<T>(
    table: &Item,
    key: &str,
    mut read: impl FnMut(&str, &str) -> Result<T, StdString>,
) -> Result<Vec<T>, StdString> {
    let mut list = Vec::new();
    if let Some(field) = item(table, key) {
        let array = field.as_array().ok_or_else(|| malformed(key, "not a TOML list"))?;
        for (index, entry) in array.iter().enumerate() {
            let at = format!("{key}[{index}]");
            let text = entry.as_str().ok_or_else(|| {
                malformed(
                    &at,
                    if entry.as_datetime().is_some() {
                        "not a TOML string (found a datetime)"
                    } else {
                        "not a TOML string"
                    },
                )
            })?;
            list.push(read(&at, text)?);
        }
    }
    Ok(list)
}

fn write_c_list<T>(
    out: &mut String,
    key: &str,
    values: &[T],
    mut write: impl FnMut(&T, &mut String),
) {
    if values.is_empty() {
        return;
    }
    out.push_str(key);
    out.push_str(" = [");
    for (index, value) in values.iter().enumerate() {
        if index != 0 {
            out.push_str(", ");
        }
        write(value, out);
    }
    out.push_str("]\n");
}

fn write_c_text(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push_str(" = ");
    write_toml_string(value, out);
    out.push('\n');
}

fn write_toml_string(value: &str, out: &mut String) {
    out.push_str(&toml_edit::Value::from(value).to_string());
}

#[cfg(test)]
mod tests;
