//! One manifest's text to what the layout needs of it, read once when the text is handed in:
//! `[workspace]` (members, exclude, the package fields and dependencies it offers) and
//! `[package]` (name, edition, targets, dependencies, features), every piece with the byte
//! range of its line. Nothing here knows another manifest or a file.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use edition::PackageEdition;
use semver::{Version, VersionReq};
use toml_edit::{Document, Item, Value};

use super::meta::{AUTHORS, LICENSE_FILE, META_KEYS, README};
use super::{DepKind, ExtraKind, Feature, LayoutError, ManifestId, Span};

type Release = (String, Version);

fn entry<'i>(item: &'i Item, key: &str) -> Option<&'i Item> {
    item.as_table_like()?.get(key)
}

/// A single Cargo feature name, without dependency activation or forwarding syntax.
fn feature_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else { return false };
    (first == '_' || first.is_ascii_digit() || unicode_ident::is_xid_start(first))
        && chars.all(|ch| matches!(ch, '-' | '+' | '.') || unicode_ident::is_xid_continue(ch))
}

/// A target name can become part of an inferred filename or output path.
fn target_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(|ch| ch.is_control() || ch.is_whitespace())
}

/// What a manifest's `[workspace]` says.
pub(super) struct RawWorkspace {
    /// `members`, each with the range of its entry; `None` when the key is absent.
    pub members: Option<Vec<(String, Span)>>,
    /// Normalized literal prefixes for exclusion. Explicit membership takes precedence.
    prefixes: BTreeMap<String, bool>,
    /// Glob suffixes indexed by their literal directory. Each ends with an additional
    /// `/**` so a match on a directory can cover its subtree without rescanning every parent.
    globs: BTreeMap<String, Vec<(String, Span)>>,
    /// `workspace.package.edition`, read.
    pub edition: Option<PackageEdition>,
    /// Sorted by key once for every inherited edge.
    dependencies: Vec<RawDep>,
    /// `workspace.package.version`.
    pub version: Option<Release>,
    /// `workspace.package`'s metadata keys ([`META_KEYS`]' order), each in the form a crate
    /// reads it ([`Reader::meta_value`]); `None` where the root does not offer the key.
    pub meta: [Option<String>; 8],
    /// `workspace.resolver`, as written, with its line.
    pub resolver: Option<(String, Span)>,
}

fn exclusion_pattern(pattern: &str, at: Span) -> Result<globset::GlobMatcher, LayoutError> {
    if pattern.is_empty() {
        return Err(LayoutError::Expected {
            at,
            key: "workspace.exclude",
            kind: "a nonempty path pattern",
        });
    }
    globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .backslash_escape(true)
        .case_insensitive(false)
        .build()
        .map(|glob| glob.compile_matcher())
        .map_err(|error| LayoutError::Expected {
            at,
            key: "workspace.exclude",
            kind: match error.kind() {
                globset::ErrorKind::UnclosedClass => {
                    "a pattern with a closing `]` for each character class"
                }
                globset::ErrorKind::DanglingEscape => "a pattern without a trailing escape",
                globset::ErrorKind::InvalidRange(_, _) => "a character class with ordered bounds",
                globset::ErrorKind::InvalidRecursive
                | globset::ErrorKind::UnopenedAlternates
                | globset::ErrorKind::UnclosedAlternates
                | globset::ErrorKind::NestedAlternates
                | globset::ErrorKind::TooManyNestedAlternates
                | globset::ErrorKind::Regex(_) => "a valid path pattern",
                _ => "a valid path pattern",
            },
        })
}

impl RawWorkspace {
    pub(super) fn excluded(&self, dir: &str) -> Result<bool, LayoutError> {
        if self.prefixes.is_empty() && self.globs.is_empty() {
            return Ok(false);
        }
        let mut excluded = false;
        let mut base = dir;
        loop {
            match self.prefixes.get(base) {
                Some(true) => return Ok(false),
                Some(false) => excluded = true,
                None => {}
            }
            if !excluded {
                if let Some(patterns) = self.globs.get(base) {
                    // `base` is an ancestor of `dir`. A match excludes its entire subtree,
                    // unless an explicit member wins higher up in the prefix index.
                    for (subtree, at) in patterns.iter() {
                        let invalid = || LayoutError::Expected {
                            at: *at,
                            key: "workspace.exclude",
                            kind: "a valid path pattern",
                        };
                        let tail =
                            dir.strip_prefix(base).ok_or_else(invalid)?.trim_start_matches('/');
                        let direct = subtree.strip_suffix("/**").ok_or_else(invalid)?;
                        // A trailing `/**` requires at least one more segment.
                        if exclusion_pattern(direct, *at)?.is_match(tail)
                            || exclusion_pattern(subtree, *at)?.is_match(tail)
                        {
                            excluded = true;
                            break;
                        }
                    }
                }
            }
            let Some(up) = super::parent(base) else { return Ok(excluded) };
            base = up;
        }
    }

    pub(super) fn dependency(&self, key: &str) -> Option<&RawDep> {
        match self.dependencies.binary_search_by(|dep| dep.key.as_str().cmp(key)) {
            Ok(index) => self.dependencies.get(index),
            Err(_) => None,
        }
    }
}

/// A package's metadata key ([`META_KEYS`]) as written.
pub(super) enum RawMeta {
    Absent,
    /// The value in the form a crate reads it ([`Reader::meta_value`]).
    Written(String),
    /// `key.workspace = true`: the line that asks.
    Inherited(Span),
}

/// A package's `build` key as written.
pub(super) enum RawBuild {
    /// Discover `build.rs` if present. Keep the line of an explicit `build = true`
    /// so edition policy can refuse it even when the file is absent.
    Auto(Option<Span>),
    /// `build = false`.
    None,
    /// `build = "path"`, with its line.
    Path(String, Span),
}

/// A package's `version` as written.
pub(super) enum RawVersion {
    Absent,
    Written(Release),
    /// `version.workspace = true`: the line that asks.
    Inherited(Span),
}

/// A package's `edition` as written.
pub(super) enum RawEdition {
    Absent,
    Written(PackageEdition, Span),
    /// `edition.workspace = true`: the line that asks.
    Inherited(Span),
}

/// A `[lib]` or `[[bin]]` table.
pub(super) struct RawTarget {
    pub name: Option<String>,
    pub path: Option<String>,
    pub proc_macro: bool,
    /// A positive underscored declaration hidden by Cargo's hyphenated spelling.
    pub shadowed_proc_macro: bool,
    /// `doctest` on `[lib]`; `None` when not written (Cargo defaults to `true` for `[lib]`).
    pub doctest: Option<bool>,
    /// `required-features`; empty when not written (the Cargo Book, "Cargo Targets", "The
    /// `required-features` field": "specifies which features the target needs in order to be
    /// built"; it has an effect on `[[bin]]`, `[[example]]`, `[[test]]` and `[[bench]]`).
    pub required_features: Vec<String>,
    pub span: Span,
}

/// A `[[test]]`, `[[example]]` or `[[bench]]` table, as written.
pub(super) struct RawExtra {
    pub kind: ExtraKind,
    pub name: Option<String>,
    pub path: Option<String>,
    pub harness: Option<bool>,
    pub test: Option<bool>,
    /// `required-features`; empty when not written.
    pub required_features: Vec<String>,
    pub span: Span,
}

/// What a manifest's `[package]` says.
pub(super) struct RawPackage {
    pub span: Span,
    pub name: String,
    pub edition: RawEdition,
    /// `package.workspace`: the root's directory, relative to this one.
    pub workspace: Option<(String, Span)>,
    pub autolib: bool,
    pub autobins: Option<bool>,
    pub lib: Option<RawTarget>,
    pub bins: Vec<RawTarget>,
    /// `autotests`, `autoexamples`, `autobenches` as written.
    pub autotests: Option<bool>,
    pub autoexamples: Option<bool>,
    pub autobenches: Option<bool>,
    /// The `[[test]]`, `[[example]]` and `[[bench]]` tables, in that order, each in written order.
    pub extras: Vec<RawExtra>,
    pub dependencies: Vec<RawDep>,
    pub underscored_table: Option<Span>,
    pub features: Vec<Feature>,
    pub build: RawBuild,
    pub links: Option<String>,
    pub version: RawVersion,
    /// The metadata keys, in [`META_KEYS`]' order.
    pub meta: [RawMeta; 8],
    /// `package.resolver`, as written, with its line.
    pub resolver: Option<(String, Span)>,
}

/// A git dependency's reference.
#[derive(Clone)]
pub enum GitRef {
    DefaultBranch,
    Branch(String),
    Tag(String),
    Rev(String),
}

/// One artifact kind requested by a `-Z bindeps` dependency (`artifact = "..."` or
/// `artifact = [...]`).
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum ArtifactKind {
    /// `artifact = "bin"`: all binary targets of the dependency.
    Bin,
    /// `artifact = "bin:<name>"`: a specific binary target of the dependency.
    BinName(String),
    /// `artifact = "cdylib"`.
    Cdylib,
    /// `artifact = "staticlib"`.
    Staticlib,
}

impl ArtifactKind {
    pub fn push_to(&self, out: &mut String) {
        match self {
            ArtifactKind::Bin => out.push_str("bin"),
            ArtifactKind::BinName(name) => {
                out.push_str("bin:");
                out.push_str(name.as_str());
            }
            ArtifactKind::Cdylib => out.push_str("cdylib"),
            ArtifactKind::Staticlib => out.push_str("staticlib"),
        }
    }

    pub fn describe(&self) -> String {
        let mut out = String::new();
        self.push_to(&mut out);
        out
    }
}

/// A `-Z bindeps` artifact dependency specification parsed from a dependency table
/// (`artifact = ...`, optional `lib = true|false`, optional `target = "..."`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ArtifactSpec {
    /// One or more requested artifact kinds (`bin`, `bin:<name>`, `cdylib`, `staticlib`),
    /// never empty.
    pub kinds: Vec<ArtifactKind>,
    /// Whether the dependency's library target is also linked (`lib = true`; Cargo defaults
    /// to `false` when `artifact` is specified).
    pub lib: bool,
    /// Optional artifact build target (`target = "target"` or a target triple such as
    /// `"wasm32-unknown-unknown"`).
    pub target: Option<String>,
}

impl ArtifactSpec {
    pub fn push_to(&self, out: &mut String) {
        if let [only] = self.kinds.as_slice() {
            out.push_str("artifact = \"");
            only.push_to(out);
            out.push('"');
        } else {
            out.push_str("artifact = [");
            for (i, kind) in self.kinds.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push('"');
                kind.push_to(out);
                out.push('"');
            }
            out.push(']');
        }
        if self.lib {
            out.push_str(", lib = true");
        }
        if let Some(target) = &self.target {
            out.push_str(", target = \"");
            out.push_str(target.as_str());
            out.push('"');
        }
    }

    pub fn describe(&self) -> String {
        let mut out = String::new();
        self.push_to(&mut out);
        out
    }
}

/// One dependency as written.
pub(super) struct RawDep {
    pub key: String,
    pub kind: DepKind,
    pub target: Option<String>,
    pub package: Option<String>,
    pub version: Option<String>,
    /// A path dependency's parsed constraint, shared by all inheriting members.
    pub requirement: Option<VersionReq>,
    pub path: Option<String>,
    pub git: Option<(String, GitRef)>,
    pub registry: Option<String>,
    pub workspace: bool,
    pub optional: bool,
    pub default_features: Option<bool>,
    /// The member's edition may itself be inherited, so check this spelling at resolution.
    pub underscored_defaults: Option<Span>,
    pub features: Vec<String>,
    pub artifact: Option<Vec<ArtifactKind>>,
    pub artifact_lib: Option<bool>,
    pub artifact_target: Option<String>,
    pub span: Span,
}

/// A manifest read.
pub(super) struct Raw {
    pub workspace: Option<RawWorkspace>,
    pub package: Option<RawPackage>,
    /// Every `[patch.<source>]` entry in this manifest as `(source_key, dep)` (only the workspace
    /// root's is read for non-member path packages).
    pub patches: Vec<(String, RawDep)>,
}

/// Reads `text`, the manifest `id`, whose path is `path` (for the error).
pub(super) fn read(text: &str, id: ManifestId, path: &str) -> Result<Raw, LayoutError> {
    let doc = Document::parse(text)
        .map_err(|error| LayoutError::Toml { manifest: String::from(path), error })?;
    {
        // A single inline table may contain every dependency. Bound the backward
        // scan for each span without allocating an offset for every blank line.
        let mut starts = Vec::new();
        let mut start = 0;
        // A block's base and the byte after its last newline are bounded by text.len().
        for (index, block) in text.as_bytes().chunks(LINE_BLOCK).enumerate() {
            starts.push(start);
            if let Some(last) = block.iter().rposition(|&b| b == b'\n') {
                start = index * LINE_BLOCK + last + 1;
            }
        }
        starts.push(start);
        let r = Reader { text, starts: starts.as_slice(), id };
        let root = doc.as_item();
        let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
        let workspace = match entry(root, "workspace") {
            Some(ws) => Some(r.workspace(ws, dir)?),
            None => None,
        };
        let package = match entry(root, "package") {
            Some(package) => Some(r.package(root, package, dir)?),
            None => None,
        };
        if workspace.is_some() {
            if let Some((_, at)) = package.as_ref().and_then(|package| package.workspace.as_ref()) {
                return Err(LayoutError::Expected {
                    at: *at,
                    key: "package.workspace",
                    kind: "absent in a workspace root",
                });
            }
        }
        let mut patches = Vec::new();
        if let Some(patch) = entry(root, "patch") {
            r.table(patch, "patch")?;
            for (source_key, source) in
                patch.as_table_like().into_iter().flat_map(|table| table.iter())
            {
                r.table(source, "patch")?;
                for (name, spec) in
                    source.as_table_like().into_iter().flat_map(|table| table.iter())
                {
                    let dep = r.dep(name, spec, "patch", DepKind::Normal, None)?;
                    patches.push((String::from(source_key), dep));
                }
            }
        }
        Ok(Raw { workspace, package, patches })
    }
}

/// A file path must end in a filename, even before lexical normalization.
pub(super) fn file_path(path: &str) -> bool {
    !matches!(path.rsplit('/').next(), None | Some("" | "." | ".."))
}

const LINE_BLOCK: usize = 256;

struct Reader<'s> {
    text: &'s str,
    starts: &'s [usize],
    id: ManifestId,
}

impl<'s> Reader<'s> {
    /// The range of `item`'s line: from the start of the line its key (or header) starts on,
    /// to the end of its value (or header); a table made by dotted keys ends at its last
    /// value's end.
    fn line_range(&self, range: Option<core::ops::Range<usize>>) -> Span {
        let range = range.unwrap_or(0..0);
        let from = range.start;
        let block = from / LINE_BLOCK;
        let base = block * LINE_BLOCK;
        let start = self
            .text
            .as_bytes()
            .get(base..from)
            .and_then(|bytes| bytes.iter().rposition(|&b| b == b'\n'))
            .map(|i| base + i + 1)
            .or_else(|| self.starts.get(block).copied())
            .unwrap_or(0);
        Span::new(self.id, start, range.end)
    }

    fn line(&self, item: &Item) -> Span {
        let mut line = self.line_range(item.span());
        if let Some(table) = item.as_table().filter(|table| table.is_dotted()) {
            for (_, child) in table.iter() {
                if let Some(span) = child.span() {
                    line.end = line.end.max(u32::try_from(span.end).unwrap_or(u32::MAX));
                }
            }
        }
        line
    }

    fn line_value(&self, value: &Value) -> Span {
        self.line_range(value.span())
    }

    fn expected_value(&self, value: &Value, key: &'static str, kind: &'static str) -> LayoutError {
        LayoutError::Expected { at: self.line_value(value), key, kind }
    }

    fn expected(&self, item: &Item, key: &'static str, kind: &'static str) -> LayoutError {
        LayoutError::Expected { at: self.line(item), key, kind }
    }

    fn text(&self, item: &Item, key: &'static str) -> Result<String, LayoutError> {
        match item.as_str() {
            Some(text) => Ok(String::from(text)),
            None => Err(self.expected(item, key, "a string")),
        }
    }

    fn opt_text(&self, table: &Item, key: &'static str) -> Result<Option<String>, LayoutError> {
        match entry(table, key) {
            Some(item) => self.text(item, key).map(Some),
            None => Ok(None),
        }
    }

    fn opt_bool(&self, table: &Item, key: &'static str) -> Result<Option<bool>, LayoutError> {
        match entry(table, key) {
            Some(item) => match item.as_bool() {
                Some(b) => Ok(Some(b)),
                None => Err(self.expected(item, key, "a bool")),
            },
            None => Ok(None),
        }
    }

    /// Keep the first occurrence of each feature in declaration order. Authors may repeat.
    fn texts(&self, item: &Item, key: &'static str) -> Result<Vec<String>, LayoutError> {
        let Some(array) = item.as_array() else {
            return Err(self.expected(item, key, "an array of strings"));
        };
        let mut out = Vec::new();
        let mut seen = BTreeMap::new();
        for entry in array.iter() {
            let text = entry.as_str().ok_or_else(|| self.expected_value(entry, key, "a string"))?;
            if key == "authors" || seen.insert(text, ()).is_none() {
                out.push(String::from(text));
            }
        }
        Ok(out)
    }

    fn table(&self, item: &Item, key: &'static str) -> Result<(), LayoutError> {
        if item.as_table_like().is_some() {
            Ok(())
        } else {
            Err(self.expected(item, key, "a table"))
        }
    }

    fn workspace(&self, ws: &Item, root: &str) -> Result<RawWorkspace, LayoutError> {
        self.table(ws, "workspace")?;
        let entries = |key: &str, field: &'static str| {
            let mut out = Vec::new();
            let mut seen = BTreeMap::new();
            if let Some(list) = entry(ws, key) {
                let Some(array) = list.as_array() else {
                    return Err(self.expected(list, field, "an array of strings"));
                };
                for item in array.iter() {
                    let path = item
                        .as_str()
                        .ok_or_else(|| self.expected_value(item, field, "a string"))?;
                    if path.is_empty() {
                        return Err(self.expected_value(item, field, "a nonempty path"));
                    }
                    if seen.insert(path, ()).is_none() {
                        {
                            out.push((String::from(path), self.line_value(item)));
                        }
                    }
                }
            }
            Ok(out)
        };
        let mut workspace = RawWorkspace {
            members: if entry(ws, "members").is_some() {
                Some(entries("members", "workspace.members")?)
            } else {
                None
            },
            prefixes: BTreeMap::new(),
            globs: BTreeMap::new(),
            edition: None,
            dependencies: Vec::new(),
            version: None,
            meta: core::array::from_fn(|_| None),
            resolver: None,
        };
        if entry(ws, "exclude").is_some() {
            let excluded = entries("exclude", "workspace.exclude")?;
            for (entry, at) in excluded.iter() {
                let at = *at;
                let invalid = || LayoutError::Expected {
                    at,
                    key: "workspace.exclude",
                    kind: "a valid path pattern",
                };
                let path = super::join(root, entry).ok_or(LayoutError::OutsideAnchor { at })?;
                if let Some(first) = entry.split('/').find(|s| s.contains(['*', '?', '['])) {
                    // Keep the workspace root literal, even when its name contains glob
                    // punctuation. A wildcard followed by `..` must not silently collapse
                    // to a broader exclusion when no directory actually matched.
                    let (prefix, tail) = entry.split_once(first).ok_or_else(invalid)?;
                    if tail.split('/').any(|part| part == "..") {
                        return Err(invalid());
                    }
                    let base =
                        super::join(root, prefix).ok_or(LayoutError::OutsideAnchor { at })?;
                    let pattern = path
                        .strip_prefix(base.as_str())
                        .ok_or_else(invalid)?
                        .trim_start_matches('/');
                    exclusion_pattern(pattern, at)?;
                    let mut subtree = String::from(pattern);
                    subtree.push_str("/**");
                    {
                        workspace.globs.entry(base).or_insert_with(Vec::new).push((subtree, at));
                    }
                } else {
                    workspace.prefixes.insert(path, false);
                }
            }
            if let Some(entries) = &workspace.members {
                for (entry, at) in entries.iter() {
                    if !entry.contains(['*', '?', '[']) {
                        let path = super::join(root, entry)
                            .ok_or(LayoutError::OutsideAnchor { at: *at })?;
                        workspace.prefixes.insert(path, true);
                    }
                }
            }
        }
        if let Some(package) = entry(ws, "package") {
            self.table(package, "workspace.package")?;
            if let Some(item) = entry(package, "edition") {
                workspace.edition = Some(self.edition_value(item)?.0);
            }
            workspace.version = entry(package, "version")
                .map(|item| self.release(item, "workspace.package.version"))
                .transpose()?;
            for (at, (slot, key)) in workspace.meta.iter_mut().zip(META_KEYS).enumerate() {
                if let Some(item) = entry(package, key) {
                    *slot = Some(self.meta_value(item, at, key, root)?);
                }
            }
        }
        if let Some(deps) = entry(ws, "dependencies") {
            self.deps(
                deps,
                "workspace.dependencies",
                DepKind::Normal,
                None,
                &mut workspace.dependencies,
            )?;
            workspace
                .dependencies
                .as_mut_slice()
                .sort_unstable_by(|a, b| a.key.as_str().cmp(b.key.as_str()));
        }
        workspace.resolver = self.resolver(ws, "workspace.resolver")?;
        Ok(workspace)
    }

    /// The metadata key `META_KEYS[at]`'s value `item` in the form a crate reads it (meta.rs):
    /// `authors` an array of strings joined with `:`; `readme` a path, `true` (`README.md`) or
    /// `false` (`""`); every other key a string.
    fn meta_value(
        &self,
        item: &Item,
        at: usize,
        key: &'static str,
        dir: &str,
    ) -> Result<String, LayoutError> {
        if at == AUTHORS {
            let authors = self.texts(item, key)?;
            let mut joined = String::new();
            for (i, author) in authors.iter().enumerate() {
                if i > 0 {
                    joined.push(':');
                }
                joined.push_str(author);
            }
            return Ok(joined);
        }
        if at == README {
            if let Some(on) = item.as_bool() {
                return Ok(String::from(if on { "README.md" } else { "" }));
            }
        }
        if at == README || at == LICENSE_FILE {
            let path = item.as_str().ok_or_else(|| self.expected(item, key, "a string"))?;
            if !file_path(path) {
                return Err(self.expected(item, key, "a file path"));
            }
            let joined =
                super::join(dir, path).ok_or(LayoutError::OutsideAnchor { at: self.line(item) })?;
            if super::within(dir, &joined) {
                return Err(self.expected(
                    item,
                    key,
                    "a file, not a package directory or its ancestor",
                ));
            }
            return Ok(super::meta::relative_to(&joined, dir));
        }
        self.text(item, key)
    }

    fn resolver(
        &self,
        table: &Item,
        key: &'static str,
    ) -> Result<Option<(String, Span)>, LayoutError> {
        match entry(table, "resolver") {
            Some(item) => Ok(Some((self.text(item, key)?, self.line(item)))),
            None => Ok(None),
        }
    }

    fn edition_value(&self, item: &Item) -> Result<(PackageEdition, Span), LayoutError> {
        let span = self.line(item);
        let Some(written) = item.as_str() else {
            return Err(self.expected(item, "edition", "a string"));
        };
        match PackageEdition::of_manifest(written) {
            Ok(edition) => Ok((edition, span)),
            Err(why) => Err(LayoutError::Edition { at: span, why }),
        }
    }

    /// `true` when `item` is `{ workspace = true }` (or `x.workspace = true`).
    fn inherits(&self, item: &Item, key: &'static str) -> Result<bool, LayoutError> {
        let Some(table) = item.as_table_like() else {
            return Ok(false);
        };
        match self.opt_bool(item, "workspace")? {
            Some(true) if table.len() == 1 => Ok(true),
            None | Some(_) => Err(self.expected(item, key, "a value or `{ workspace = true }`")),
        }
    }

    fn release(&self, item: &Item, key: &'static str) -> Result<Release, LayoutError> {
        let text = self.text(item, key)?;
        let version = Version::parse(&text)
            .map_err(|error| super::invalid_version(self.line(item), key, error))?;
        Ok((text, version))
    }

    fn package(&self, root: &Item, package: &Item, dir: &str) -> Result<RawPackage, LayoutError> {
        self.table(package, "package")?;
        let span = self.line(package);
        let name = match entry(package, "name") {
            Some(item) => {
                let name = self.text(item, "package.name")?;
                crate::names::package_name(&name)
                    .map_err(|_| self.expected(item, "package.name", "a valid package name"))?;
                name
            }
            None => return Err(LayoutError::NoPackageName { at: span }),
        };
        let edition = match entry(package, "edition") {
            None => RawEdition::Absent,
            Some(item) => match self.inherits(item, "package.edition")? {
                true => RawEdition::Inherited(self.line(item)),
                false => {
                    let (edition, at) = self.edition_value(item)?;
                    RawEdition::Written(edition, at)
                }
            },
        };
        let workspace = match entry(package, "workspace") {
            Some(item) => {
                let path = self.text(item, "package.workspace")?;
                if path.is_empty() || !super::relative_path(&path) {
                    return Err(LayoutError::OutsideAnchor { at: self.line(item) });
                }
                Some((path, self.line(item)))
            }
            None => None,
        };
        let autolib = self.opt_bool(package, "autolib")?.unwrap_or(true);
        let autobins = self.opt_bool(package, "autobins")?;
        let lib = match entry(root, "lib") {
            Some(lib) => Some(self.target(lib, "lib")?),
            None => None,
        };
        let mut bins = Vec::new();
        if let Some(list) = entry(root, "bin") {
            let Some(tables) = list.as_array_of_tables() else {
                return Err(self.expected(list, "bin", "an array of tables (`[[bin]]`)"));
            };
            for bin in tables.iter() {
                let target = self.target(&Item::Table(bin.clone()), "bin")?;
                {
                    bins.push(target);
                }
            }
        }
        let autotests = self.opt_bool(package, "autotests")?;
        let autoexamples = self.opt_bool(package, "autoexamples")?;
        let autobenches = self.opt_bool(package, "autobenches")?;
        let mut extras = Vec::new();
        for kind in ExtraKind::ALL {
            let key = kind.table();
            if let Some(list) = entry(root, key) {
                let Some(tables) = list.as_array_of_tables() else {
                    return Err(self.expected(
                        list,
                        key,
                        "an array of tables (`[[test]]`, `[[example]]`, `[[bench]]`)",
                    ));
                };
                for table in tables.iter() {
                    let extra = self.extra(&Item::Table(table.clone()), key, kind)?;
                    {
                        extras.push(extra);
                    }
                }
            }
        }
        let mut underscored_table = None;
        let mut dependencies = Vec::new();
        self.dep_tables(root, None, &mut underscored_table, &mut dependencies)?;
        if let Some(targets) = entry(root, "target") {
            self.table(targets, "target")?;
            for (cfg_name, cfg) in
                targets.as_table_like().into_iter().flat_map(|table| table.iter())
            {
                self.table(cfg, "target")?;
                let target = String::from(cfg_name);
                self.dep_tables(cfg, Some(&target), &mut underscored_table, &mut dependencies)?;
            }
        }
        let mut features = Vec::new();
        if let Some(table) = entry(root, "features") {
            self.table(table, "features")?;
            // A key can be optional on one platform and mandatory on another. Validate
            // against all declarations before target filtering or pruning dev dependencies.
            let mut aliases = BTreeMap::new();
            for dep in dependencies.iter() {
                if dep.optional || !aliases.contains_key(dep.key.as_str()) {
                    aliases.insert(dep.key.as_str(), dep.optional);
                }
            }
            for (name, feature) in table.as_table_like().into_iter().flat_map(|table| table.iter())
            {
                if !feature_name(name) {
                    return Err(self.expected(feature, "features", "a valid feature name"));
                }
                let enables = self.texts(feature, "features")?;
                for edge in enables.iter() {
                    let valid = if let Some(alias) = edge.strip_prefix("dep:") {
                        aliases.get(alias) == Some(&true)
                    } else if let Some((alias, child)) = edge.split_once('/') {
                        feature_name(child)
                            && match alias.strip_suffix('?') {
                                Some(name) => aliases.get(name) == Some(&true),
                                None => aliases.contains_key(alias),
                            }
                    } else {
                        feature_name(edge)
                    };
                    if !valid {
                        return Err(self.expected(
                            feature,
                            "features",
                            "a feature, dependency/feature, or optional dep:name or name?/feature",
                        ));
                    }
                }
                let row = Feature { name: String::from(name), enables, span: self.line(feature) };
                {
                    features.push(row);
                }
            }
        }
        let build = match entry(package, "build") {
            None => RawBuild::Auto(None),
            Some(item) => match (item.as_bool(), item.as_str()) {
                (Some(true), _) => RawBuild::Auto(Some(self.line(item))),
                (Some(false), _) => RawBuild::None,
                (None, Some(path)) => RawBuild::Path(String::from(path), self.line(item)),
                (None, None) => {
                    return Err(self.expected(item, "package.build", "a path or a bool"));
                }
            },
        };
        let links = self.opt_text(package, "links")?;
        let version = match entry(package, "version") {
            None => RawVersion::Absent,
            Some(item) => match self.inherits(item, "package.version")? {
                true => RawVersion::Inherited(self.line(item)),
                false => RawVersion::Written(self.release(item, "package.version")?),
            },
        };
        let mut meta: [RawMeta; 8] = core::array::from_fn(|_| RawMeta::Absent);
        for (at, (slot, key)) in meta.iter_mut().zip(META_KEYS).enumerate() {
            if let Some(item) = entry(package, key) {
                *slot = match self.inherits(item, key)? {
                    true => RawMeta::Inherited(self.line(item)),
                    false => RawMeta::Written(self.meta_value(item, at, key, dir)?),
                };
            }
        }
        let resolver = self.resolver(package, "package.resolver")?;
        Ok(RawPackage {
            span,
            name,
            edition,
            workspace,
            autolib,
            autobins,
            lib,
            bins: bins,
            autotests,
            autoexamples,
            autobenches,
            extras: extras,
            dependencies: dependencies,
            underscored_table,
            features: features,
            build,
            links,
            version,
            meta,
            resolver,
        })
    }

    fn target_name(&self, table: &Item) -> Result<Option<String>, LayoutError> {
        let Some(item) = entry(table, "name") else { return Ok(None) };
        let name = self.text(item, "name")?;
        if !target_name(&name) {
            return Err(self.expected(
                item,
                "name",
                "a nonempty target name without path separators or whitespace",
            ));
        }
        Ok(Some(name))
    }

    /// A `[[test]]`, `[[example]]` or `[[bench]]` table: `name`, `path`, `harness`, `test` and
    /// `required-features` (the Cargo Book, "Cargo Targets", "Configuring a target").
    fn extra(
        &self,
        table: &Item,
        key: &'static str,
        kind: ExtraKind,
    ) -> Result<RawExtra, LayoutError> {
        self.table(table, key)?;
        let required_features = match entry(table, "required-features") {
            Some(item) => self.texts(item, "required-features")?,
            None => Vec::new(),
        };
        Ok(RawExtra {
            kind,
            name: self.target_name(table)?,
            path: self.opt_text(table, "path")?,
            harness: self.opt_bool(table, "harness")?,
            test: self.opt_bool(table, "test")?,
            required_features,
            span: self.line(table),
        })
    }

    fn target(&self, table: &Item, key: &'static str) -> Result<RawTarget, LayoutError> {
        self.table(table, key)?;
        let (proc_macro, shadowed) = match self.opt_bool(table, "proc-macro")? {
            Some(it) => {
                (it, entry(table, "proc_macro").and_then(|item| item.as_bool()) == Some(true))
            }
            None => (self.opt_bool(table, "proc_macro")?.unwrap_or(false), false),
        };
        // Cargo also recognizes a proc-macro library written with the crate type directly.
        let is_proc_macro = |kinds: &Item| {
            let Some(array) = kinds.as_array() else {
                return Err(self.expected(kinds, "crate-type", "an array of strings"));
            };
            if array.iter().any(|kind| kind.as_str().is_none()) {
                return Err(self.expected(kinds, "crate-type", "an array of strings"));
            }
            Ok(array.iter().any(|kind| kind.as_str() == Some("proc-macro")))
        };
        let kinds = entry(table, "crate-type").map(is_proc_macro).transpose()?;
        let underscored = entry(table, "crate_type").map(is_proc_macro).transpose()?;
        let shadowed_proc_macro =
            shadowed || key == "lib" && kinds.is_some() && underscored == Some(true);
        let proc_macro = proc_macro || key == "lib" && kinds.or(underscored) == Some(true);
        let required_features = match entry(table, "required-features") {
            Some(item) => self.texts(item, "required-features")?,
            None => Vec::new(),
        };
        Ok(RawTarget {
            name: self.target_name(table)?,
            path: self.opt_text(table, "path")?,
            proc_macro,
            shadowed_proc_macro,
            doctest: self.opt_bool(table, "doctest")?,
            required_features,
            span: self.line(table),
        })
    }

    /// The three dependency tables of `table` (the root, or a `target.<cfg>`).
    fn dep_tables(
        &self,
        table: &Item,
        target: Option<&String>,
        underscored_table: &mut Option<Span>,
        out: &mut Vec<RawDep>,
    ) -> Result<(), LayoutError> {
        const TABLES: [(&str, &str, DepKind); 3] = [
            ("dependencies", "dependencies", DepKind::Normal),
            ("dev-dependencies", "dev_dependencies", DepKind::Dev),
            ("build-dependencies", "build_dependencies", DepKind::Build),
        ];
        for (dashed, underscored, kind) in TABLES {
            if let Some(deps) = entry(table, dashed) {
                self.deps(deps, dashed, kind, target, out)?;
            }
            if dashed != underscored {
                if let Some(deps) = entry(table, underscored) {
                    // Edition may be inherited. Before 2024 the dashed table takes precedence.
                    if underscored_table.is_none() {
                        *underscored_table = Some(self.line(deps));
                    }
                    if entry(table, dashed).is_none() {
                        self.deps(deps, dashed, kind, target, out)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn deps(
        &self,
        deps: &Item,
        key: &'static str,
        kind: DepKind,
        target: Option<&String>,
        out: &mut Vec<RawDep>,
    ) -> Result<(), LayoutError> {
        self.table(deps, key)?;
        for (name, dep) in deps.as_table_like().into_iter().flat_map(|table| table.iter()) {
            let row = self.dep(name, dep, key, kind, target)?;
            {
                out.push(row);
            }
        }
        Ok(())
    }

    fn dep(
        &self,
        name: &str,
        dep: &Item,
        key: &'static str,
        kind: DepKind,
        target: Option<&String>,
    ) -> Result<RawDep, LayoutError> {
        if crate::names::package_name(name).is_err() {
            return Err(self.expected(dep, key, "a valid dependency name"));
        }
        let mut raw = RawDep {
            key: String::from(name),
            kind,
            target: target.cloned(),
            package: None,
            version: None,
            requirement: None,
            path: None,
            git: None,
            registry: None,
            workspace: false,
            optional: false,
            default_features: None,
            underscored_defaults: None,
            features: Vec::new(),
            artifact: None,
            artifact_lib: None,
            artifact_target: None,
            span: self.line(dep),
        };
        let shorthand = dep.as_str().is_some();
        if !shorthand && dep.as_table_like().is_none() {
            return Err(self.expected(dep, key, "a version string or a table"));
        }
        let version = if shorthand { Some(dep) } else { entry(dep, "version") };
        let requirement = if let Some(item) = version {
            let text = self.text(item, "version")?;
            let req = VersionReq::parse(&text)
                .map_err(|error| super::invalid_version(self.line(item), "version", error))?;
            raw.version = Some(text);
            Some(req)
        } else {
            None
        };
        if shorthand {
            return Ok(raw);
        }
        raw.package = self.opt_text(dep, "package")?;
        if raw.package.as_ref().is_some_and(|name| crate::names::package_name(name).is_err()) {
            return Err(self.expected(dep, "package", "a valid package name"));
        }
        raw.path = self.opt_text(dep, "path")?;
        if let Some(path) = &raw.path {
            raw.requirement = requirement;
            // Absolute Unix dependencies are retained as Source::Outside, never joined.
            let rel = path.strip_prefix('/').unwrap_or(path.as_str());
            if rel.is_empty() || !super::relative_path(rel) {
                return Err(self.expected(
                    dep,
                    "path",
                    "a nonempty slash-separated dependency path",
                ));
            }
        }
        raw.registry = self.opt_text(dep, "registry")?;
        raw.workspace = match self.opt_bool(dep, "workspace")? {
            None => false,
            Some(true) if key != "workspace.dependencies" && key != "patch" => true,
            Some(true) => {
                return Err(self.expected(dep, "workspace", "absent outside a package dependency"));
            }
            Some(false) => return Err(self.expected(dep, "workspace", "`true` when specified")),
        };
        raw.optional = self.opt_bool(dep, "optional")?.unwrap_or(false);
        if raw.optional && (key == "workspace.dependencies" || kind == DepKind::Dev) {
            return Err(self.expected(dep, "optional", "false for workspace and dev dependencies"));
        }
        raw.underscored_defaults = entry(dep, "default_features").map(|item| self.line(item));
        raw.default_features = match self.opt_bool(dep, "default-features")? {
            Some(it) => Some(it),
            None => self.opt_bool(dep, "default_features")?,
        };
        if let Some(features) = entry(dep, "features") {
            raw.features = self.texts(features, key)?;
            if raw.features.iter().any(|name| !feature_name(name)) {
                return Err(self.expected(features, "features", "an array of child feature names"));
            }
        }
        raw.artifact = self.opt_artifact(dep)?;
        raw.artifact_lib = self.opt_bool(dep, "lib")?;
        raw.artifact_target = match entry(dep, "target") {
            Some(item) => {
                let text = self.text(item, "target")?;
                if text.is_empty() || text.as_str().bytes().any(|b| b.is_ascii_whitespace()) {
                    return Err(self.expected(
                        item,
                        "target",
                        "a non-empty target triple or `\"target\"`",
                    ));
                }
                Some(text)
            }
            None => None,
        };
        if raw.artifact.is_none() && !raw.workspace {
            if let Some(lib_item) = entry(dep, "lib") {
                return Err(self.expected(
                    lib_item,
                    "lib",
                    "only valid alongside `artifact = ...`",
                ));
            }
            if let Some(target_item) = entry(dep, "target") {
                return Err(self.expected(
                    target_item,
                    "target",
                    "only valid alongside `artifact = ...`",
                ));
            }
        }
        if let Some(item) = entry(dep, "git") {
            let text = item.as_str().ok_or_else(|| self.expected(item, "git", "a string"))?;
            let url = crate::lock::git_url(text).ok_or_else(|| {
                self.expected(dep, "git", "a repository URL without a query or fragment")
            })?;
            let reference = match (
                self.opt_text(dep, "branch")?,
                self.opt_text(dep, "tag")?,
                self.opt_text(dep, "rev")?,
            ) {
                (None, None, None) => GitRef::DefaultBranch,
                (Some(s), None, None) | (None, Some(s), None) | (None, None, Some(s))
                    if s.is_empty() || s.as_str().contains(char::is_control) =>
                {
                    return Err(self.expected(
                        dep,
                        "git",
                        "a non-empty reference without control characters",
                    ));
                }
                (Some(branch), None, None) => GitRef::Branch(branch),
                (None, Some(tag), None) => GitRef::Tag(tag),
                (None, None, Some(rev)) => GitRef::Rev(crate::lock::git_rev(rev)),
                (Some(_), Some(_), _) | (Some(_), None, Some(_)) | (None, Some(_), Some(_)) => {
                    return Err(LayoutError::GitReferences { at: raw.span });
                }
            };
            raw.git = Some((url, reference));
        } else if entry(dep, "branch").is_some()
            || entry(dep, "tag").is_some()
            || entry(dep, "rev").is_some()
        {
            return Err(self.expected(dep, "git", "specified with a branch, tag or rev"));
        }
        if raw.git.is_some() && raw.path.is_some() {
            return Err(LayoutError::GitAndPath { at: raw.span });
        }
        if raw.git.is_some() && raw.registry.is_some() {
            return Err(self.expected(dep, "registry", "absent for git dependencies"));
        }
        if raw.workspace
            && (raw.version.is_some()
                || raw.path.is_some()
                || raw.git.is_some()
                || raw.registry.is_some())
        {
            return Err(self.expected(dep, key, "inherited without a local version or source"));
        }
        if !raw.workspace && raw.version.is_none() && raw.path.is_none() && raw.git.is_none() {
            return Err(self.expected(
                dep,
                key,
                "a version, path, git URL or inherited dependency",
            ));
        }
        Ok(raw)
    }

    fn opt_artifact(&self, table: &Item) -> Result<Option<Vec<ArtifactKind>>, LayoutError> {
        let Some(item) = entry(table, "artifact") else {
            return Ok(None);
        };
        if let Some(text) = item.as_str() {
            let kind = self.parse_artifact_kind(self.line(item), text)?;
            let mut kinds = Vec::with_capacity(1);
            kinds.push(kind);
            return Ok(Some(kinds));
        }
        let Some(array) = item.as_array() else {
            return Err(self.expected(
                item,
                "artifact",
                "an artifact kind (`\"bin\"`, `\"bin:<name>\"`, `\"cdylib\"`, `\"staticlib\"`) or a non-empty array of them",
            ));
        };
        let mut kinds: Vec<ArtifactKind> = Vec::new();
        let mut seen = BTreeMap::new();
        let mut has_all_bins = false;
        let mut has_named_bin = false;
        for entry in array.iter() {
            let Some(text) = entry.as_str() else {
                return Err(self.expected_value(
                    entry,
                    "artifact",
                    "an artifact kind string (`\"bin\"`, `\"bin:<name>\"`, `\"cdylib\"`, `\"staticlib\"`)",
                ));
            };
            let kind = self.parse_artifact_kind(self.line_value(entry), text)?;
            if seen.insert(text, ()).is_some() {
                return Err(self.expected_value(
                    entry,
                    "artifact",
                    "unique artifact kinds without duplicates",
                ));
            }
            match &kind {
                ArtifactKind::Bin => {
                    if has_named_bin {
                        return Err(self.expected_value(
                            entry,
                            "artifact",
                            "either `\"bin\"` or `\"bin:<name>\"`, not both",
                        ));
                    }
                    has_all_bins = true;
                }
                ArtifactKind::BinName(_) => {
                    if has_all_bins {
                        return Err(self.expected_value(
                            entry,
                            "artifact",
                            "either `\"bin\"` or `\"bin:<name>\"`, not both",
                        ));
                    }
                    has_named_bin = true;
                }
                ArtifactKind::Cdylib | ArtifactKind::Staticlib => {}
            }
            kinds.push(kind);
        }
        if kinds.is_empty() {
            return Err(self.expected(
                item,
                "artifact",
                "a non-empty array of artifact kinds (`\"bin\"`, `\"bin:<name>\"`, `\"cdylib\"`, `\"staticlib\"`)",
            ));
        }
        Ok(Some(kinds))
    }

    fn parse_artifact_kind(&self, at: Span, text: &str) -> Result<ArtifactKind, LayoutError> {
        let expected = |kind| LayoutError::Expected { at, key: "artifact", kind };
        match text {
            "bin" => Ok(ArtifactKind::Bin),
            "cdylib" => Ok(ArtifactKind::Cdylib),
            "staticlib" => Ok(ArtifactKind::Staticlib),
            _ => {
                if let Some(name) = text.strip_prefix("bin:") {
                    if target_name(name) {
                        return Ok(ArtifactKind::BinName(String::from(name)));
                    }
                    return Err(expected("`\"bin:<name>\"` with a valid non-empty binary name"));
                }
                Err(expected(
                    "one of `\"bin\"`, `\"bin:<name>\"`, `\"cdylib\"`, or `\"staticlib\"`",
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::{format, string::String};
    use core::fmt::Write;

    use super::{LayoutError, ManifestId, Raw, read};

    fn parse(text: &str) -> Result<Raw, LayoutError> {
        read(text, ManifestId(0), "Cargo.toml")
    }

    #[test]
    fn malformed_or_truncated_manifests_are_not_partial_packages() {
        for text in [
            "[package",
            "[package]\nname = 'unfinished",
            "[package]\nname = \"bad\\q\"",
            "[package]\nname = 'p'\nname = 'q'",
            "[package]\nname = 'p'\n[features]\nx = []\nx = []",
            "[package]\nname = 'p'\n[lib]\n[lib]",
            "[package]\nname = 'p'\n[dependencies]\nx = { version = '1'",
            "[package]\nname = 'p'\n[package.metadata]\nx = 9223372036854775808",
        ] {
            assert!(matches!(parse(text), Err(LayoutError::Toml { .. })), "{text}");
        }
        assert!(matches!(parse("[package]"), Err(LayoutError::NoPackageName { .. })));
        for name in ["", "a/b", "9app", "a::"] {
            assert!(matches!(
                parse(&format!("[package]\nname = '{name}'")),
                Err(LayoutError::Expected { key: "package.name", .. })
            ));
        }
    }

    #[test]
    fn versions_are_validated_even_without_local_edges() {
        for (header, field) in [
            ("[package]\nname = 'p'", "package.version"),
            ("[workspace.package]", "workspace.package.version"),
        ] {
            for bad in ["", "1.2", "01.2.3", "18446744073709551616.0.0", "1.2.3-01", "1.2.3+"] {
                let text = format!("{header}\nversion = '{bad}'");
                assert!(
                    matches!(parse(&text), Err(LayoutError::Semver { key, .. }) if key == field),
                    "{text}"
                );
            }
            assert!(parse(&format!("{header}\nversion = '1.2.3-alpha.1+001'")).is_ok());
        }
        for bad in ["''", "'==1'", "{ version = '>=1, ' }", "{ version = '18446744073709551616' }"]
        {
            let text = format!("[package]\nname = 'p'\n[dependencies]\nx = {bad}");
            assert!(
                matches!(parse(&text), Err(LayoutError::Semver { key: "version", .. })),
                "{text}"
            );
        }
    }

    #[test]
    fn reject_ambiguous_inheritance_and_malformed_targets_or_dependencies() {
        for suffix in [
            "edition = { workspace = true, value = '2024' }",
            "version.workspace = false",
            "[lib]\ncrate-type = 'proc-macro'",
            "[lib]\ncrate_type = ['rlib', false]",
            "[[bin]]\nname = '../other'",
            "[[example]]\nname = \"bad\\u0000name\"",
            "[dependencies]\n'bad/name' = '1'",
            "[dependencies]\nx = { version = '1', package = '' }",
            "[dependencies]\nx = {}",
            "[dependencies]\nx = { version = '1', artifact = 'bin:../x' }",
            "[dependencies]\nx = { workspace = true, version = '1' }",
            "[dependencies]\nx = { path = \"a\\u0000b\" }",
        ] {
            let text = format!("[package]\nname = 'p'\n{suffix}");
            assert!(matches!(parse(&text), Err(LayoutError::Expected { .. })), "{text}");
        }
    }

    #[test]
    fn wide_inline_dependencies_and_bounded_metadata_depth()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut text = String::from("dependencies = {");
        for i in 0..4096 {
            if i != 0 {
                text.push(',');
            }
            write!(text, " d{i} = '1'")?;
        }
        text.push_str(" }\n[package]\nname = 'p'\n");
        let package = parse(&text)?.package.ok_or("missing package in wide manifest")?;
        assert_eq!(package.dependencies.len(), 4096);
        assert!(package.dependencies.iter().all(|dep| dep.span.start == 0));
        text.push_str("[package.metadata]\nx = ");
        text.push_str(&"[".repeat(4096));
        text.push_str(&"]".repeat(4096));
        assert!(
            matches!(parse(&text), Err(LayoutError::Toml { .. })),
            "excessively nested TOML must be refused"
        );
        Ok(())
    }
}
