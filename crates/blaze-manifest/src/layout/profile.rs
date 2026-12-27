//! Workspace root `[profile.<name>]` settings (`opt-level`, `debug`, `lto`, `overflow-checks`,
//! `codegen-units`, `inherits`) and per-package overrides (`[profile.<name>.package."*"]`,
//! `[profile.<name>.package.<pkg>]`), read sans-IO from the workspace root's manifest text.
//!
//! Cargo's profiles reference ("Profiles"):
//! - Built-in root profiles: `dev` (`opt-level = 0`, `debug = true`, `overflow-checks = true`,
//!   `lto = false`) and `release` (`opt-level = 3`, `debug = false`, `overflow-checks = false`,
//!   `lto = false`). Root profiles must not specify `inherits`.
//! - Built-in derived profiles: `test` inherits `dev` by default; `bench` inherits `release` by
//!   default.
//! - Custom profiles must specify `inherits`, which resolves transitively (cycles and unknown
//!   targets are refused loudly).
//! - Per-package overrides (`[profile.<name>.package.<pkg>]` and `[profile.<name>.package."*"]`)
//!   may override `opt-level`, `debug`, `overflow-checks`, and `codegen-units`; `lto` and
//!   `inherits` are refused inside package overrides.
//! - Profiles in a member's manifest are not read (Cargo: "profiles ... are only read from the
//!   root of the workspace").

use core::num::NonZeroU32;

use alloc::collections::BTreeMap;
use toml_edit::{Document, Item};

use super::{LayoutError, ManifestId, Span};

/// A built-in root profile a command builds with: `run` and `test` take `Dev`, `export` takes
/// `Release`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BuiltinProfile {
    Dev,
    Release,
}

impl BuiltinProfile {
    /// The table's name under `[profile]`.
    pub const fn name(self) -> &'static str {
        match self {
            BuiltinProfile::Dev => "dev",
            BuiltinProfile::Release => "release",
        }
    }

    /// The profile's `overflow-checks` when the manifest does not set it.
    pub const fn default_overflow_checks(self) -> bool {
        match self {
            BuiltinProfile::Dev => true,
            BuiltinProfile::Release => false,
        }
    }

    /// The profile's `opt-level` when the manifest does not set it.
    pub const fn default_opt_level(self) -> OptLevel {
        match self {
            BuiltinProfile::Dev => OptLevel::Zero,
            BuiltinProfile::Release => OptLevel::Three,
        }
    }

    /// The profile's `debug` setting when the manifest does not set it.
    pub const fn default_debug(self) -> DebugInfo {
        match self {
            BuiltinProfile::Dev => DebugInfo::Full,
            BuiltinProfile::Release => DebugInfo::None,
        }
    }

    /// The profile's `lto` setting when the manifest does not set it.
    pub const fn default_lto(self) -> Lto {
        Lto::ThinLocal
    }
}

/// Typed `opt-level` setting (`0 | 1 | 2 | 3 | "0" | "1" | "2" | "3" | "s" | "z"`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OptLevel {
    Zero,
    One,
    Two,
    Three,
    Size,
    MinSize,
}

impl OptLevel {
    /// Cargo's canonical spelling (`"0"`, `"1"`, `"2"`, `"3"`, `"s"`, `"z"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            OptLevel::Zero => "0",
            OptLevel::One => "1",
            OptLevel::Two => "2",
            OptLevel::Three => "3",
            OptLevel::Size => "s",
            OptLevel::MinSize => "z",
        }
    }

    /// Parses an integer `opt-level` (`0..=3`).
    pub const fn from_int(value: i64) -> Option<OptLevel> {
        match value {
            0 => Some(OptLevel::Zero),
            1 => Some(OptLevel::One),
            2 => Some(OptLevel::Two),
            3 => Some(OptLevel::Three),
            _ => None,
        }
    }

    /// Parses a string `opt-level` (`"0"`, `"1"`, `"2"`, `"3"`, `"s"`, `"z"`).
    pub fn parse_str(value: &str) -> Option<OptLevel> {
        match value {
            "0" => Some(OptLevel::Zero),
            "1" => Some(OptLevel::One),
            "2" => Some(OptLevel::Two),
            "3" => Some(OptLevel::Three),
            "s" => Some(OptLevel::Size),
            "z" => Some(OptLevel::MinSize),
            _ => None,
        }
    }
}

/// Typed `debug` setting (`false | 0 | "none"`, `"line-directives-only"`, `"line-tables-only"`,
/// `1 | "limited"`, `true | 2 | "full"`).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum DebugInfo {
    None,
    LineDirectivesOnly,
    LineTablesOnly,
    Limited,
    Full,
}

/// Typed `lto` setting (`"off"`, `false` -> thin-local, `"thin"`, `true | "fat"` -> fat).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lto {
    Off,
    ThinLocal,
    Thin,
    Fat,
}

/// Whether a package being resolved is an external/dependency package or a workspace member.
/// Cargo applies `[profile.<name>.package."*"]` to non-workspace-member dependencies, whereas
/// named `[profile.<name>.package.<pkg>]` overrides apply to any matching package.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackageScope {
    Dependency,
    WorkspaceMember,
}

/// Per-package override settings under `[profile.<name>.package.<spec>]`.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct PackageProfile {
    pub opt_level: Option<OptLevel>,
    pub debug: Option<DebugInfo>,
    pub overflow_checks: Option<bool>,
    pub codegen_units: Option<NonZeroU32>,
}

/// One `[profile.<name>]` table as parsed from the workspace root manifest.
#[derive(Clone, PartialEq, Eq)]
pub struct ProfileTable {
    pub name: String,
    pub inherits: Option<String>,
    pub opt_level: Option<OptLevel>,
    pub debug: Option<DebugInfo>,
    pub lto: Option<Lto>,
    pub overflow_checks: Option<bool>,
    pub codegen_units: Option<NonZeroU32>,
    /// `[profile.<name>.package."*"]`, if written.
    pub wildcard_package: Option<PackageProfile>,
    /// `[profile.<name>.package.<pkg>]` overrides, sorted by package spec.
    pub packages: BTreeMap<String, PackageProfile>,
    pub span: Span,
}

/// Why parsing or validating `[profile.*]` tables failed.
pub enum ProfileError {
    /// The manifest is no TOML, or a table/value has the wrong TOML type.
    Layout(LayoutError),
    /// An `opt-level` integer or string outside `0..=3`, `"s"`, `"z"`.
    InvalidOptLevel {
        manifest: String,
        profile: String,
        package: Option<String>,
        written: String,
        at: Span,
    },
    /// A `debug` value outside Cargo's valid forms.
    InvalidDebug {
        manifest: String,
        profile: String,
        package: Option<String>,
        written: String,
        at: Span,
    },
    /// An `lto` value outside `bool`, `"off"`, `"thin"`, `"fat"`.
    InvalidLto { manifest: String, profile: String, written: String, at: Span },
    /// A `codegen-units` integer that is `<= 0` or overflows `u32`.
    InvalidCodegenUnits {
        manifest: String,
        profile: String,
        package: Option<String>,
        written: i64,
        at: Span,
    },
    /// `inherits` specified in a root profile (`dev` or `release`).
    InheritsInRoot { manifest: String, profile: String, at: Span },
    /// A custom profile (not `dev`, `release`, `test`, `bench`) missing `inherits`.
    MissingInherits { manifest: String, profile: String, at: Span },
    /// `inherits` names a profile that is neither built-in nor defined in `[profile]`.
    UnknownInherits { manifest: String, profile: String, target: String, at: Span },
    /// A cycle in `inherits` links.
    InheritsCycle { manifest: String, profile: String, at: Span },
    /// A setting (`lto`, `inherits`) forbidden inside `[profile.<name>.package.<spec>]`.
    ForbiddenInPackageOverride {
        manifest: String,
        profile: String,
        package: String,
        key: &'static str,
        at: Span,
    },
    /// An empty package override key (`[profile.<name>.package.""]`).
    EmptyPackageSpec { manifest: String, profile: String, at: Span },
}

impl ProfileError {
    /// Renders this profile error as text.
    pub fn describe(&self) -> String {
        let prefix = |manifest: &String, span: &Span| {
            format!("{} bytes {}..{}: ", manifest.as_str(), span.start, span.end)
        };
        let push_key_prefix = |out: &mut String, profile: &String, package: Option<&String>| {
            out.push_str("profile.");
            out.push_str(profile.as_str());
            if let Some(pkg) = package {
                out.push_str(".package.");
                out.push_str(pkg.as_str());
            }
        };
        match self {
            ProfileError::Layout(error) => format!("{error}"),
            ProfileError::InvalidOptLevel { manifest, profile, package, written, at: span } => {
                let mut out = prefix(manifest, span);
                out.push('`');
                push_key_prefix(&mut out, profile, package.as_ref());
                out.push_str(".opt-level = ");
                out.push_str(written.as_str());
                out.push_str("` is invalid: expected `0`, `1`, `2`, `3`, `\"s\"`, or `\"z\"`");
                out
            }
            ProfileError::InvalidDebug { manifest, profile, package, written, at: span } => {
                let mut out = prefix(manifest, span);
                out.push('`');
                push_key_prefix(&mut out, profile, package.as_ref());
                out.push_str(".debug = ");
                out.push_str(written.as_str());
                out.push_str("` is invalid: expected `bool`, `0..=2`, `\"none\"`, `\"line-directives-only\"`, `\"line-tables-only\"`, `\"limited\"`, or `\"full\"`");
                out
            }
            ProfileError::InvalidLto { manifest, profile, written, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".lto = ");
                out.push_str(written.as_str());
                out.push_str("` is invalid: expected `bool`, `\"off\"`, `\"thin\"`, or `\"fat\"`");
                out
            }
            ProfileError::InvalidCodegenUnits { manifest, profile, package, written, at: span } => {
                let mut out = prefix(manifest, span);
                out.push('`');
                push_key_prefix(&mut out, profile, package.as_ref());
                let tail = format!(
                    ".codegen-units = {written}` is invalid: expected an integer in `1..={}`",
                    u32::MAX
                );
                out.push_str(tail.as_str());
                out
            }
            ProfileError::InheritsInRoot { manifest, profile, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".inherits`: `");
                out.push_str(profile.as_str());
                out.push_str("` is a root profile and inherits from none");
                out
            }
            ProfileError::MissingInherits { manifest, profile, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str("`: custom profiles must specify `inherits`");
                out
            }
            ProfileError::UnknownInherits { manifest, profile, target, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".inherits = \"");
                out.push_str(target.as_str());
                out.push_str("\"` names an unknown profile");
                out
            }
            ProfileError::InheritsCycle { manifest, profile, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".inherits` forms a cycle");
                out
            }
            ProfileError::ForbiddenInPackageOverride {
                manifest,
                profile,
                package,
                key,
                at: span,
            } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".package.");
                out.push_str(package.as_str());
                out.push('.');
                out.push_str(key);
                out.push_str("` may not be set in a package override");
                out
            }
            ProfileError::EmptyPackageSpec { manifest, profile, at: span } => {
                let mut out = prefix(manifest, span);
                out.push_str("`profile.");
                out.push_str(profile.as_str());
                out.push_str(".package.\"\"`: package override key must not be empty");
                out
            }
        }
    }
}

/// Why resolving a profile on a validated [`Profiles`] failed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UnknownProfileError<'p> {
    UnknownProfile { profile: &'p str },
}

impl UnknownProfileError<'_> {
    /// Renders this lookup error as text.
    pub fn describe(&self) -> String {
        match self {
            UnknownProfileError::UnknownProfile { profile } => {
                let mut out = String::from("unknown profile `");
                out.push_str(profile);
                out.push_str("`: not a built-in profile (`dev`, `release`, `test`, `bench`) or defined under `[profile]`");
                out
            }
        }
    }
}

/// All `[profile.*]` tables parsed and validated from a workspace root manifest.
#[derive(Clone, PartialEq, Eq)]
pub struct Profiles {
    tables: BTreeMap<String, ProfileTable>,
}

impl Profiles {
    /// Parses and validates all `[profile.*]` tables in the workspace root manifest `text`.
    pub fn parse(text: &str, id: ManifestId, path: &str) -> Result<Profiles, ProfileError> {
        let doc = Document::parse(text).map_err(|error| {
            ProfileError::Layout(LayoutError::Toml { manifest: String::from(path), error })
        })?;
        {
            let parser = ProfileParser { id, path };
            let mut tables: BTreeMap<String, ProfileTable> = BTreeMap::new();
            let mut inherits_spans: BTreeMap<String, Span> = BTreeMap::new();

            let Some(profiles) = doc.as_table().get("profile") else {
                return Ok(Profiles { tables });
            };
            let Some(profile_table) = profiles.as_table_like() else {
                return Err(ProfileError::Layout(LayoutError::Expected {
                    at: parser.span(profiles.span()),
                    key: "profile",
                    kind: "a table",
                }));
            };
            for (entry_name, entry) in profile_table.iter() {
                let (table, inherits_span) = parser.parse_profile_table(entry_name, entry)?;
                let name = table.name.clone();
                if let Some(span) = inherits_span {
                    inherits_spans.insert(name.clone(), span);
                }
                tables.insert(name, table);
            }

            let parsed = Profiles { tables };
            // Verify-once: check that every `inherits` target exists and forms no cycle.
            // Each profile has one parent. A revisit during this walk is a cycle,
            // while a previous walk already exhausted the shared suffix.
            let mut visited = BTreeMap::new();
            for (name, table) in parsed.tables.iter() {
                let at = inherits_spans.get(name.as_str()).copied().unwrap_or(table.span);
                if let Some(target) =
                    table.inherits.as_ref().filter(|target| !parsed.is_known(target.as_str()))
                {
                    return Err(ProfileError::UnknownInherits {
                        manifest: String::from(path),
                        profile: name.clone(),
                        target: target.clone(),
                        at,
                    });
                }
                let mut cur = name.as_str();
                loop {
                    if let Some(previous) = visited.insert(cur, name.as_str()) {
                        if previous != name.as_str() {
                            break;
                        }
                        return Err(ProfileError::InheritsCycle {
                            manifest: String::from(path),
                            profile: name.clone(),
                            at,
                        });
                    }
                    match parsed.parent_of(cur) {
                        Some(next) => cur = next,
                        None => break,
                    }
                }
            }
            drop(visited);
            Ok(parsed)
        }
    }

    /// Returns the parsed `[profile.<name>]` table if explicitly written in the manifest.
    pub fn table(&self, profile: &str) -> Option<&ProfileTable> {
        self.tables.get(profile)
    }

    /// Resolves the effective [`OptLevel`] for `pkg_name` under `profile` (treating `pkg_name`
    /// as a dependency so `[profile.<name>.package."*"]` applies when no exact override exists).
    ///
    /// Precedence (deterministic, walking the `inherits` chain within each tier):
    /// 1. `[profile.<name>.package.<pkg_name>]` `opt-level`
    /// 2. `[profile.<name>.package."*"]` `opt-level`
    /// 3. `[profile.<name>]` `opt-level`
    /// 4. Root built-in default (`dev` -> `0`, `release` -> `3`).
    pub fn resolve_opt_level<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
    ) -> Result<OptLevel, UnknownProfileError<'p>> {
        self.resolve_opt_level_for(profile, pkg_name, PackageScope::Dependency)
    }

    /// Resolves the effective [`OptLevel`] for `pkg_name` under `profile`, respecting `scope`
    /// (`PackageScope::WorkspaceMember` skips `[profile.<name>.package."*"]` per Cargo's rule).
    pub fn resolve_opt_level_for<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
        scope: PackageScope,
    ) -> Result<OptLevel, UnknownProfileError<'p>> {
        let root =
            self.root_builtin(profile).ok_or(UnknownProfileError::UnknownProfile { profile })?;
        if let Some(opt) =
            self.walk_chain(profile, |t| t.packages.get(pkg_name).and_then(|p| p.opt_level))
        {
            return Ok(opt);
        }
        if scope == PackageScope::Dependency {
            if let Some(opt) =
                self.walk_chain(profile, |t| t.wildcard_package.and_then(|p| p.opt_level))
            {
                return Ok(opt);
            }
        }
        if let Some(opt) = self.walk_chain(profile, |t| t.opt_level) {
            return Ok(opt);
        }
        Ok(root.default_opt_level())
    }

    /// Resolves the effective [`DebugInfo`] for `pkg_name` under `profile` (as a dependency).
    pub fn resolve_debug<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
    ) -> Result<DebugInfo, UnknownProfileError<'p>> {
        self.resolve_debug_for(profile, pkg_name, PackageScope::Dependency)
    }

    /// Resolves the effective [`DebugInfo`] for `pkg_name` under `profile`, respecting `scope`.
    pub fn resolve_debug_for<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
        scope: PackageScope,
    ) -> Result<DebugInfo, UnknownProfileError<'p>> {
        let root =
            self.root_builtin(profile).ok_or(UnknownProfileError::UnknownProfile { profile })?;
        if let Some(d) =
            self.walk_chain(profile, |t| t.packages.get(pkg_name).and_then(|p| p.debug))
        {
            return Ok(d);
        }
        if scope == PackageScope::Dependency {
            if let Some(d) = self.walk_chain(profile, |t| t.wildcard_package.and_then(|p| p.debug))
            {
                return Ok(d);
            }
        }
        if let Some(d) = self.walk_chain(profile, |t| t.debug) {
            return Ok(d);
        }
        Ok(root.default_debug())
    }

    /// Resolves the effective `overflow-checks` for `pkg_name` under `profile` (as a dependency).
    pub fn resolve_overflow_checks<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
    ) -> Result<bool, UnknownProfileError<'p>> {
        self.resolve_overflow_checks_for(profile, pkg_name, PackageScope::Dependency)
    }

    /// Resolves the effective `overflow-checks` for `pkg_name` under `profile`, respecting `scope`.
    pub fn resolve_overflow_checks_for<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
        scope: PackageScope,
    ) -> Result<bool, UnknownProfileError<'p>> {
        let root =
            self.root_builtin(profile).ok_or(UnknownProfileError::UnknownProfile { profile })?;
        if let Some(v) =
            self.walk_chain(profile, |t| t.packages.get(pkg_name).and_then(|p| p.overflow_checks))
        {
            return Ok(v);
        }
        if scope == PackageScope::Dependency {
            if let Some(v) =
                self.walk_chain(profile, |t| t.wildcard_package.and_then(|p| p.overflow_checks))
            {
                return Ok(v);
            }
        }
        if let Some(v) = self.walk_chain(profile, |t| t.overflow_checks) {
            return Ok(v);
        }
        Ok(root.default_overflow_checks())
    }

    /// Resolves the effective `codegen-units` for `pkg_name` under `profile` (`None` when unset).
    pub fn resolve_codegen_units<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
    ) -> Result<Option<NonZeroU32>, UnknownProfileError<'p>> {
        self.resolve_codegen_units_for(profile, pkg_name, PackageScope::Dependency)
    }

    /// Resolves the effective `codegen-units` for `pkg_name` under `profile`, respecting `scope`.
    pub fn resolve_codegen_units_for<'p>(
        &self,
        profile: &'p str,
        pkg_name: &str,
        scope: PackageScope,
    ) -> Result<Option<NonZeroU32>, UnknownProfileError<'p>> {
        let _root =
            self.root_builtin(profile).ok_or(UnknownProfileError::UnknownProfile { profile })?;
        if let Some(cgu) =
            self.walk_chain(profile, |t| t.packages.get(pkg_name).and_then(|p| p.codegen_units))
        {
            return Ok(Some(cgu));
        }
        if scope == PackageScope::Dependency {
            if let Some(cgu) =
                self.walk_chain(profile, |t| t.wildcard_package.and_then(|p| p.codegen_units))
            {
                return Ok(Some(cgu));
            }
        }
        Ok(self.walk_chain(profile, |t| t.codegen_units))
    }

    /// Resolves the effective [`Lto`] setting for `profile`.
    pub fn resolve_lto<'p>(&self, profile: &'p str) -> Result<Lto, UnknownProfileError<'p>> {
        let root =
            self.root_builtin(profile).ok_or(UnknownProfileError::UnknownProfile { profile })?;
        if let Some(lto) = self.walk_chain(profile, |t| t.lto) {
            return Ok(lto);
        }
        Ok(root.default_lto())
    }

    fn is_known(&self, name: &str) -> bool {
        matches!(name, "dev" | "release" | "test" | "bench") || self.tables.contains_key(name)
    }

    fn parent_of<'s>(&'s self, name: &str) -> Option<&'s str> {
        if let Some(inherits) = self.tables.get(name).and_then(|table| table.inherits.as_ref()) {
            return Some(inherits.as_str());
        }
        match name {
            "dev" | "release" => None,
            "test" => Some("dev"),
            "bench" => Some("release"),
            _ => None,
        }
    }

    fn root_builtin(&self, profile: &str) -> Option<BuiltinProfile> {
        if !self.is_known(profile) {
            return None;
        }
        let mut cur = profile;
        let max_steps = self.tables.len().saturating_add(4);
        for _ in 0..=max_steps {
            match cur {
                "dev" => return Some(BuiltinProfile::Dev),
                "release" => return Some(BuiltinProfile::Release),
                _ => match self.parent_of(cur) {
                    Some(next) => cur = next,
                    None => return None,
                },
            }
        }
        None
    }

    fn walk_chain<T>(
        &self,
        profile: &str,
        mut f: impl FnMut(&ProfileTable) -> Option<T>,
    ) -> Option<T> {
        let mut cur = profile;
        let max_steps = self.tables.len().saturating_add(4);
        for _ in 0..=max_steps {
            if let Some(val) = self.tables.get(cur).and_then(&mut f) {
                return Some(val);
            }
            match self.parent_of(cur) {
                Some(next) => cur = next,
                None => return None,
            }
        }
        None
    }
}

struct ProfileParser<'p> {
    id: ManifestId,
    path: &'p str,
}

impl<'p> ProfileParser<'p> {
    fn span(&self, range: Option<core::ops::Range<usize>>) -> Span {
        let range = range.unwrap_or(0..0);
        Span::new(self.id, range.start, range.end)
    }

    fn manifest(&self) -> String {
        String::from(self.path)
    }

    fn text(&self, s: &str) -> String {
        String::from(s)
    }

    fn parse_profile_table(
        &self,
        name: &str,
        entry: &Item,
    ) -> Result<(ProfileTable, Option<Span>), ProfileError> {
        let table_span = self.span(entry.span());
        let Some(table_like) = entry.as_table_like() else {
            return Err(ProfileError::Layout(LayoutError::Expected {
                at: table_span,
                key: "profile.<name>",
                kind: "a table",
            }));
        };
        let is_root = matches!(name, "dev" | "release");
        let is_builtin = is_root || matches!(name, "test" | "bench");

        let mut inherits_span = None;
        let inherits = match table_like.get("inherits") {
            None => {
                if !is_builtin {
                    return Err(ProfileError::MissingInherits {
                        manifest: self.manifest(),
                        profile: self.text(name),
                        at: table_span,
                    });
                }
                None
            }
            Some(item) => {
                let at = self.span(item.span());
                if is_root {
                    return Err(ProfileError::InheritsInRoot {
                        manifest: self.manifest(),
                        profile: self.text(name),
                        at,
                    });
                }
                let Some(parent) = item.as_str() else {
                    return Err(ProfileError::Layout(LayoutError::Expected {
                        at,
                        key: "profile.<name>.inherits",
                        kind: "a string",
                    }));
                };
                inherits_span = Some(at);
                Some(self.text(parent))
            }
        };

        let opt_level = match table_like.get("opt-level") {
            Some(item) => Some(self.parse_opt_level(item, name, None)?),
            None => None,
        };
        let debug = match table_like.get("debug") {
            Some(item) => Some(self.parse_debug(item, name, None)?),
            None => None,
        };
        let lto = match table_like.get("lto") {
            Some(item) => Some(self.parse_lto(item, name)?),
            None => None,
        };
        let overflow_checks = match table_like.get("overflow-checks") {
            Some(item) => match item.as_bool() {
                Some(on) => Some(on),
                None => {
                    return Err(ProfileError::Layout(LayoutError::Expected {
                        at: self.span(item.span()),
                        key: "profile.<name>.overflow-checks",
                        kind: "a bool",
                    }));
                }
            },
            None => None,
        };
        let codegen_units = match table_like.get("codegen-units") {
            Some(item) => Some(self.parse_codegen_units(item, name, None)?),
            None => None,
        };

        let mut wildcard_package = None;
        let mut packages: BTreeMap<String, PackageProfile> = BTreeMap::new();
        if let Some(pkg_table) = table_like.get("package") {
            let Some(pkg_table_like) = pkg_table.as_table_like() else {
                return Err(ProfileError::Layout(LayoutError::Expected {
                    at: self.span(pkg_table.span()),
                    key: "profile.<name>.package",
                    kind: "a table",
                }));
            };
            for (pkg_spec, pkg_entry) in pkg_table_like.iter() {
                if pkg_spec.is_empty() {
                    return Err(ProfileError::EmptyPackageSpec {
                        manifest: self.manifest(),
                        profile: self.text(name),
                        at: self.span(pkg_entry.span()),
                    });
                }
                let parsed_pkg = self.parse_package_override(pkg_entry, name, pkg_spec)?;
                if pkg_spec == "*" {
                    wildcard_package = Some(parsed_pkg);
                } else {
                    packages.insert(self.text(pkg_spec), parsed_pkg);
                }
            }
        }

        Ok((
            ProfileTable {
                name: self.text(name),
                inherits,
                opt_level,
                debug,
                lto,
                overflow_checks,
                codegen_units,
                wildcard_package,
                packages,
                span: table_span,
            },
            inherits_span,
        ))
    }

    fn parse_package_override(
        &self,
        entry: &Item,
        profile: &str,
        package: &str,
    ) -> Result<PackageProfile, ProfileError> {
        let Some(table) = entry.as_table_like() else {
            return Err(ProfileError::Layout(LayoutError::Expected {
                at: self.span(entry.span()),
                key: "profile.<name>.package.<spec>",
                kind: "a table",
            }));
        };
        if let Some(item) = table.get("lto") {
            return Err(ProfileError::ForbiddenInPackageOverride {
                manifest: self.manifest(),
                profile: self.text(profile),
                package: self.text(package),
                key: "lto",
                at: self.span(item.span()),
            });
        }
        if let Some(item) = table.get("inherits") {
            return Err(ProfileError::ForbiddenInPackageOverride {
                manifest: self.manifest(),
                profile: self.text(profile),
                package: self.text(package),
                key: "inherits",
                at: self.span(item.span()),
            });
        }
        let opt_level = match table.get("opt-level") {
            Some(item) => Some(self.parse_opt_level(item, profile, Some(package))?),
            None => None,
        };
        let debug = match table.get("debug") {
            Some(item) => Some(self.parse_debug(item, profile, Some(package))?),
            None => None,
        };
        let overflow_checks = match table.get("overflow-checks") {
            Some(item) => match item.as_bool() {
                Some(on) => Some(on),
                None => {
                    return Err(ProfileError::Layout(LayoutError::Expected {
                        at: self.span(item.span()),
                        key: "profile.<name>.package.<spec>.overflow-checks",
                        kind: "a bool",
                    }));
                }
            },
            None => None,
        };
        let codegen_units = match table.get("codegen-units") {
            Some(item) => Some(self.parse_codegen_units(item, profile, Some(package))?),
            None => None,
        };
        Ok(PackageProfile { opt_level, debug, overflow_checks, codegen_units })
    }

    fn parse_opt_level(
        &self,
        item: &Item,
        profile: &str,
        package: Option<&str>,
    ) -> Result<OptLevel, ProfileError> {
        let at = self.span(item.span());
        if let Some(n) = item.as_integer() {
            return OptLevel::from_int(n).ok_or_else(|| ProfileError::InvalidOptLevel {
                manifest: self.manifest(),
                profile: self.text(profile),
                package: package.map(|p| self.text(p)),
                written: format!("{n}"),
                at,
            });
        }
        if let Some(s) = item.as_str() {
            return OptLevel::parse_str(s).ok_or_else(|| ProfileError::InvalidOptLevel {
                manifest: self.manifest(),
                profile: self.text(profile),
                package: package.map(|p| self.text(p)),
                written: format!("\"{s}\""),
                at,
            });
        }
        Err(ProfileError::Layout(LayoutError::Expected {
            at,
            key: if package.is_some() {
                "profile.<name>.package.<spec>.opt-level"
            } else {
                "profile.<name>.opt-level"
            },
            kind: "an integer `0..=3` or a string (`\"0\"`, `\"1\"`, `\"2\"`, `\"3\"`, `\"s\"`, `\"z\"`)",
        }))
    }

    fn parse_debug(
        &self,
        item: &Item,
        profile: &str,
        package: Option<&str>,
    ) -> Result<DebugInfo, ProfileError> {
        let at = self.span(item.span());
        if let Some(b) = item.as_bool() {
            return Ok(if b { DebugInfo::Full } else { DebugInfo::None });
        }
        if let Some(n) = item.as_integer() {
            return match n {
                0 => Ok(DebugInfo::None),
                1 => Ok(DebugInfo::Limited),
                2 => Ok(DebugInfo::Full),
                _ => Err(ProfileError::InvalidDebug {
                    manifest: self.manifest(),
                    profile: self.text(profile),
                    package: package.map(|p| self.text(p)),
                    written: format!("{n}"),
                    at,
                }),
            };
        }
        if let Some(s) = item.as_str() {
            return match s {
                "none" => Ok(DebugInfo::None),
                "line-directives-only" => Ok(DebugInfo::LineDirectivesOnly),
                "line-tables-only" => Ok(DebugInfo::LineTablesOnly),
                "limited" => Ok(DebugInfo::Limited),
                "full" => Ok(DebugInfo::Full),
                _ => Err(ProfileError::InvalidDebug {
                    manifest: self.manifest(),
                    profile: self.text(profile),
                    package: package.map(|p| self.text(p)),
                    written: format!("\"{s}\""),
                    at,
                }),
            };
        }
        Err(ProfileError::Layout(LayoutError::Expected {
            at,
            key: if package.is_some() {
                "profile.<name>.package.<spec>.debug"
            } else {
                "profile.<name>.debug"
            },
            kind: "a bool, integer `0..=2`, or debug-info string",
        }))
    }

    fn parse_lto(&self, item: &Item, profile: &str) -> Result<Lto, ProfileError> {
        let at = self.span(item.span());
        if let Some(b) = item.as_bool() {
            return Ok(if b { Lto::Fat } else { Lto::ThinLocal });
        }
        if let Some(s) = item.as_str() {
            return match s {
                "off" => Ok(Lto::Off),
                "thin" => Ok(Lto::Thin),
                "fat" => Ok(Lto::Fat),
                _ => Err(ProfileError::InvalidLto {
                    manifest: self.manifest(),
                    profile: self.text(profile),
                    written: format!("\"{s}\""),
                    at,
                }),
            };
        }
        Err(ProfileError::Layout(LayoutError::Expected {
            at,
            key: "profile.<name>.lto",
            kind: "a bool or `\"off\"`, `\"thin\"`, `\"fat\"`",
        }))
    }

    fn parse_codegen_units(
        &self,
        item: &Item,
        profile: &str,
        package: Option<&str>,
    ) -> Result<NonZeroU32, ProfileError> {
        let at = self.span(item.span());
        let Some(n) = item.as_integer() else {
            return Err(ProfileError::Layout(LayoutError::Expected {
                at,
                key: if package.is_some() {
                    "profile.<name>.package.<spec>.codegen-units"
                } else {
                    "profile.<name>.codegen-units"
                },
                kind: "a positive integer (`>= 1`)",
            }));
        };
        let invalid = || ProfileError::InvalidCodegenUnits {
            manifest: self.manifest(),
            profile: self.text(profile),
            package: package.map(|p| self.text(p)),
            written: n,
            at,
        };
        let u = match u32::try_from(n) {
            Ok(u) => u,
            Err(_) => return Err(invalid()),
        };
        NonZeroU32::new(u).ok_or_else(invalid)
    }
}

/// Whether integer overflow is checked in `profile`, by the workspace root's manifest `text`
/// (whose path, for an error, is `path`; its id `id`): the table's `overflow-checks` when it
/// is there, else the profile's built-in value. A value that is not a bool, or a `profile` or
/// `profile.<name>` that is not a table, is refused naming its line.
pub fn overflow_checks(
    text: &str,
    id: ManifestId,
    path: &str,
    profile: BuiltinProfile,
) -> Result<bool, LayoutError> {
    let doc = Document::parse(text)
        .map_err(|error| LayoutError::Toml { manifest: String::from(path), error })?;
    {
        let at = |span: Option<core::ops::Range<usize>>| {
            let span = span.unwrap_or(0..0);
            Span::new(id, span.start, span.end)
        };
        let Some(profiles) = doc.as_table().get("profile") else {
            return Ok(profile.default_overflow_checks());
        };
        let Some(profiles) = profiles.as_table_like() else {
            return Err(LayoutError::Expected {
                at: at(profiles.span()),
                key: "profile",
                kind: "a table",
            });
        };
        let Some(table) = profiles.get(profile.name()) else {
            return Ok(profile.default_overflow_checks());
        };
        let Some(table) = table.as_table_like() else {
            return Err(LayoutError::Expected {
                at: at(table.span()),
                key: "profile.<name>",
                kind: "a table",
            });
        };
        match table.get("overflow-checks") {
            None => Ok(profile.default_overflow_checks()),
            Some(item) => match item.as_bool() {
                Some(on) => Ok(on),
                None => Err(LayoutError::Expected {
                    at: at(item.span()),
                    key: "profile.<name>.overflow-checks",
                    kind: "a bool",
                }),
            },
        }
    }
}
