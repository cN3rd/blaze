//! One index file parsed into its record ([`super::record`]): cargo 1.99's format, a JSON
//! object a line, one per published version (`name`, `vers`, `deps`, `cksum`, `features`,
//! `features2`, `yanked`, `links`, `rust_version`, `pubtime`, `v`; each dependency `name`,
//! `req`, `features`, `optional`, `default_features`, `target`, `kind`, `registry`, `package`,
//!   `public`, `artifact`), read with serde_json and versions and
//! requirements with semver's Cargo-compatible parser (the same one `Dependency` uses).
//!
//! What cargo does with a line is kept, and nothing is let pass in silence:
//!
//! - a line that is not JSON (a torn file), not an object, without a `name` or `vers`, with a
//!   `vers` that is no version, of another crate, with a key twice, or repeating an exact
//!   version with differing line bytes: the file is refused, by
//!   [`IndexRefused`] naming the line and the field (cargo drops such a line; blaze names it);
//! - a line whose other fields are not what an index line holds (a dependency's `req` no
//!   requirement, a `cksum` not 64 hex digits, a field of the wrong type, `deps` or `cksum`
//!   missing): the version is kept as [`Status::Invalid`] naming the field, with no
//!   dependencies or features, as cargo keeps it (`IndexSummary::Invalid`);
//! - a line of a schema past [`INDEX_V_MAX`]: [`Status::Unsupported`];
//! - keys the format gains later are let be: the registry's format grows, and a reader must
//!   tolerate it.

use alloc::collections::TryReserveError;
use alloc::string::ToString;
use alloc::vec::Vec as CapVec;
use serde::Deserialize;

use super::record::{
    DRow, DepKind, FLAG_ARTIFACT, FLAG_DEFAULT_FEATURES, FLAG_OPTIONAL, FLAG_PUBLIC, FRow, Run,
    Span, Status, Table, VRow, Validator,
};

/// The newest schema (`v`) of an index line cargo 1.99 reads without `-Zbindeps`.
pub const INDEX_V_MAX: u32 = 2;

/// Every bound on one index file (rule 18).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct IndexLimits {
    /// Bytes of one file; capped by `IndexLimits::REAL`, so every offset of its record fits.
    pub most_bytes: u64,
    /// Lines of one file.
    pub most_lines: u32,
}

impl IndexLimits {
    /// 32 MiB and 256 Ki lines: the largest crates.io files (a few thousand versions) are a
    /// few MiB (blaze-audit's `MOST_INDEX_BYTES` is the same bound).
    pub const REAL: IndexLimits = IndexLimits { most_bytes: 32 << 20, most_lines: 1 << 18 };
}

/// A line's JSON: no line nests deeper than a dependency's feature list.
const MAX_LINE_DEPTH: usize = 16;
const MAX_NUMBER_LEN: usize = 40;

// Keep null distinct from an absent field: the registry assigns different validity to them.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Default, Deserialize)]
struct IndexLine {
    #[serde(default, deserialize_with = "present")]
    name: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    vers: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    deps: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    cksum: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    features: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    features2: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    yanked: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    links: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    rust_version: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    pubtime: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    v: Option<serde_json::Value>,
}

impl IndexLine {
    fn fields(&self) -> impl Iterator<Item = (Field, &serde_json::Value)> {
        [
            (Field::Name, &self.name),
            (Field::Vers, &self.vers),
            (Field::Deps, &self.deps),
            (Field::Cksum, &self.cksum),
            (Field::Features, &self.features),
            (Field::Features2, &self.features2),
            (Field::Yanked, &self.yanked),
            (Field::Links, &self.links),
            (Field::RustVersion, &self.rust_version),
            (Field::Pubtime, &self.pubtime),
            (Field::V, &self.v),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.as_ref().map(|value| (field, value)))
    }
}

#[derive(Default, Deserialize)]
struct IndexDependency {
    #[serde(default, deserialize_with = "present")]
    name: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    req: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    features: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    optional: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    default_features: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    target: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    kind: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    registry: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    package: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    public: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "present")]
    artifact: Option<serde_json::Value>,
}

impl IndexDependency {
    fn fields(&self) -> impl Iterator<Item = (Field, &serde_json::Value)> {
        [
            (Field::DepName, &self.name),
            (Field::DepReq, &self.req),
            (Field::DepFeatures, &self.features),
            (Field::DepOptional, &self.optional),
            (Field::DepDefaultFeatures, &self.default_features),
            (Field::DepTarget, &self.target),
            (Field::DepKind, &self.kind),
            (Field::DepRegistry, &self.registry),
            (Field::DepPackage, &self.package),
            (Field::DepPublic, &self.public),
            (Field::DepArtifact, &self.artifact),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.as_ref().map(|value| (field, value)))
    }
}

/// A field of an index line. Preserve declaration order for the public discriminants.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    Json,
    Name,
    Vers,
    Deps,
    Cksum,
    Features,
    Features2,
    Yanked,
    Links,
    RustVersion,
    Pubtime,
    V,
    Dep,
    DepName,
    DepReq,
    DepFeatures,
    DepOptional,
    DepDefaultFeatures,
    DepTarget,
    DepKind,
    DepRegistry,
    DepPackage,
    DepPublic,
    DepArtifact,
    File,
}

pub(super) const FIELDS: [Field; 25] = [
    Field::Json,
    Field::Name,
    Field::Vers,
    Field::Deps,
    Field::Cksum,
    Field::Features,
    Field::Features2,
    Field::Yanked,
    Field::Links,
    Field::RustVersion,
    Field::Pubtime,
    Field::V,
    Field::Dep,
    Field::DepName,
    Field::DepReq,
    Field::DepFeatures,
    Field::DepOptional,
    Field::DepDefaultFeatures,
    Field::DepTarget,
    Field::DepKind,
    Field::DepRegistry,
    Field::DepPackage,
    Field::DepPublic,
    Field::DepArtifact,
    Field::File,
];

impl Field {
    /// As the format names it.
    pub fn name(self) -> &'static str {
        match self {
            Field::Json => "the line",
            Field::Name => "name",
            Field::Vers => "vers",
            Field::Deps => "deps",
            Field::Cksum => "cksum",
            Field::Features => "features",
            Field::Features2 => "features2",
            Field::Yanked => "yanked",
            Field::Links => "links",
            Field::RustVersion => "rust_version",
            Field::Pubtime => "pubtime",
            Field::V => "v",
            Field::Dep => "deps[]",
            Field::DepName => "deps[].name",
            Field::DepReq => "deps[].req",
            Field::DepFeatures => "deps[].features",
            Field::DepOptional => "deps[].optional",
            Field::DepDefaultFeatures => "deps[].default_features",
            Field::DepTarget => "deps[].target",
            Field::DepKind => "deps[].kind",
            Field::DepRegistry => "deps[].registry",
            Field::DepPackage => "deps[].package",
            Field::DepPublic => "deps[].public",
            Field::DepArtifact => "deps[].artifact",
            Field::File => "the file",
        }
    }

    fn top(word: &str) -> Option<Field> {
        match word {
            "name" => Some(Field::Name),
            "vers" => Some(Field::Vers),
            "deps" => Some(Field::Deps),
            "cksum" => Some(Field::Cksum),
            "features" => Some(Field::Features),
            "features2" => Some(Field::Features2),
            "yanked" => Some(Field::Yanked),
            "links" => Some(Field::Links),
            "rust_version" => Some(Field::RustVersion),
            "pubtime" => Some(Field::Pubtime),
            "v" => Some(Field::V),
            _ => None,
        }
    }

    /// Its code in a record: from 1 (0 is "no field").
    pub(crate) fn code(self) -> u8 {
        match self {
            Field::Json => 1,
            Field::Name => 2,
            Field::Vers => 3,
            Field::Deps => 4,
            Field::Cksum => 5,
            Field::Features => 6,
            Field::Features2 => 7,
            Field::Yanked => 8,
            Field::Links => 9,
            Field::RustVersion => 10,
            Field::Pubtime => 11,
            Field::V => 12,
            Field::Dep => 13,
            Field::DepName => 14,
            Field::DepReq => 15,
            Field::DepFeatures => 16,
            Field::DepOptional => 17,
            Field::DepDefaultFeatures => 18,
            Field::DepTarget => 19,
            Field::DepKind => 20,
            Field::DepRegistry => 21,
            Field::DepPackage => 22,
            Field::DepPublic => 23,
            Field::DepArtifact => 24,
            Field::File => 25,
        }
    }

    fn bit(self) -> u32 {
        1 << self.code()
    }
}

/// What is wrong with a field.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Bad {
    Alloc(TryReserveError),
    /// Not JSON, at this column (in bytes, from 1).
    Json {
        what: alloc::string::String,
        column: u32,
    },
    NotAnObject,
    Missing,
    /// The key comes twice in one object, or different lines name the same exact version.
    Twice,
    WrongType,
    NotAVersion,
    /// The line is of another crate than the file's.
    OtherCrate,
    TooLarge {
        len: u64,
        most: u64,
    },
    TooManyLines {
        most: u32,
    },
}

/// Why an index file was refused: the line (from 1; 0 for the file as a whole), the field and
/// what is wrong with it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IndexRefused {
    pub line: u32,
    pub field: Field,
    pub bad: Bad,
}

impl core::fmt::Display for IndexRefused {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        if self.line != 0 {
            write!(out, "{}{}{}", "line ", self.line, ", ")?;
        }
        write!(out, "{}{}{}", "`", self.field.name(), "`: ")?;
        match &self.bad {
            Bad::Alloc(why) => write!(out, "{}", why)?,
            Bad::Json { what, column } => {
                write!(out, "{}{}{}{}", "not JSON at column ", *column, ": ", what)?
            }
            Bad::NotAnObject => write!(out, "{}", "not a JSON object")?,
            Bad::Missing => write!(out, "{}", "missing")?,
            Bad::Twice => write!(out, "{}", "given twice")?,
            Bad::WrongType => write!(out, "{}", "not of its type")?,
            Bad::NotAVersion => write!(out, "{}", "not a version")?,
            Bad::OtherCrate => write!(out, "{}", "of another crate than its file's")?,
            Bad::TooLarge { len, most } => write!(
                out,
                "{}{}{}{}",
                "of ",
                format_args!("{} B", *len),
                ", past its limit of ",
                format_args!("{} B", *most)
            )?,
            Bad::TooManyLines { most } => write!(out, "{}{}{}", "more than ", *most, " lines")?,
        };
        Ok(())
    }
}

fn refused(line: u32, field: Field, bad: Bad) -> IndexRefused {
    IndexRefused { line, field, bad }
}

fn json(line: u32, error: serde_json::Error) -> IndexRefused {
    let column = u32::try_from(error.column()).unwrap_or(u32::MAX);
    refused(line, Field::Json, Bad::Json { what: error.to_string(), column })
}

/// The index file `bytes` of the crate `name` (the file's name: lower case, as asked) parsed
/// into its record, `validator` the answer's, every buffer in `alloc`: see the module.
pub fn parse_in(
    name: &str,
    bytes: &[u8],
    validator: Validator<'_>,
    limits: IndexLimits,
) -> Result<CapVec<u8>, IndexRefused> {
    let most = limits.most_bytes.min(IndexLimits::REAL.most_bytes);
    if (bytes.len() as u64) > most {
        return Err(refused(0, Field::File, Bad::TooLarge { len: (bytes.len() as u64), most }));
    }
    let most_lines = limits.most_lines.min(IndexLimits::REAL.most_lines);
    let mut table = Table::new();
    let mut parsed = CapVec::<(semver::Version, u32, &[u8])>::new();
    let mut no = 0u32;
    // A final newline adds no row. Exclude its empty suffix so the one-based
    // line number fits even for u32::MAX consecutive newlines.
    for line in bytes.strip_suffix(b"\n").unwrap_or(bytes).split(|it| *it == b'\n') {
        no += 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let row = u32::try_from(parsed.len()).map_err(|_overflow| {
            refused(no, Field::File, Bad::TooManyLines { most: most_lines })
        })?;
        if row >= most_lines {
            return Err(refused(no, Field::File, Bad::TooManyLines { most: most_lines }));
        }
        let version = Line { table: &mut table, no }.read(name, line)?;
        parsed.push((version, row, line));
    }
    let mut order = CapVec::new();
    order
        .try_reserve_exact(parsed.len())
        .map_err(|why| refused(0, Field::File, Bad::Alloc(why)))?;
    {
        let table = &table;
        let lookup = |row: u32| {
            let Ok(index) = usize::try_from(row) else { return None };
            table.versions.as_slice().get(index)
        };
        let vers = |row: u32| lookup(row).map(|entry| table.str(entry.vers));
        parsed.as_mut_slice().sort_unstable_by(|a, b| {
            a.0.cmp_precedence(&b.0).then_with(|| vers(a.1).cmp(&vers(b.1))).then(a.1.cmp(&b.1))
        });
        // Exact spellings are adjacent in input order. Equal precedence alone
        // does not make two versions identical (build metadata can differ).
        let mut previous = None;
        for (_, row, line) in parsed.as_slice() {
            let entry = lookup(*row).ok_or_else(|| refused(0, Field::Vers, Bad::Missing))?;
            let version = table.str(entry.vers);
            if let Some((prior_version, prior_line)) = previous {
                if prior_version == version && prior_line != *line {
                    return Err(refused(entry.line, Field::Vers, Bad::Twice));
                }
            }
            previous = Some((version, *line));
            order.push(*row);
        }
    }
    drop(parsed);
    table
        .into_record_in(order.as_slice(), name, validator)
        .map_err(|bad| refused(0, Field::File, bad))
}

/// One line being read into the table.
struct Line<'t> {
    table: &'t mut Table,
    no: u32,
}

impl Line<'_> {
    fn refused(&self, field: Field, bad: Bad) -> IndexRefused {
        refused(self.no, field, bad)
    }

    fn run(&self, field: Field, first: usize, end: usize) -> Result<Run, IndexRefused> {
        let too_large =
            |_| self.refused(field, Bad::TooLarge { len: (end as u64), most: u64::from(u32::MAX) });
        let first = u32::try_from(first).map_err(too_large)?;
        let end = u32::try_from(end).map_err(too_large)?;
        Ok(Run { first, count: end - first })
    }

    fn parsed(&self, line: &[u8]) -> Result<serde_json::Value, IndexRefused> {
        serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(line).map_err(|error| {
            if let Some(quoted) = error
                .to_string()
                .strip_prefix("a key the object already has: ")
                .and_then(|rest| rest.rsplit_once(" at line ").map(|(name, _)| name.to_string()))
            {
                if let Ok(key) = serde_json::from_str::<alloc::string::String>(&quoted) {
                    if let Some(field) = Field::top(&key) {
                        return self.refused(field, Bad::Twice);
                    }
                }
            }
            json(self.no, error)
        })?;
        let root: serde_json::Value =
            serde_json::from_slice(line).map_err(|error| json(self.no, error))?;
        fn valid(value: &serde_json::Value, depth: usize) -> bool {
            match value {
                serde_json::Value::Array(items) => {
                    depth < MAX_LINE_DEPTH && items.iter().all(|item| valid(item, depth + 1))
                }
                serde_json::Value::Object(fields) => {
                    depth < MAX_LINE_DEPTH && fields.values().all(|item| valid(item, depth + 1))
                }
                serde_json::Value::Number(number) => number.to_string().len() <= MAX_NUMBER_LEN,
                serde_json::Value::Null
                | serde_json::Value::Bool(_)
                | serde_json::Value::String(_) => true,
            }
        }
        if !valid(&root, 0) {
            return Err(self.refused(
                Field::Json,
                Bad::Json {
                    what: "registry line exceeds JSON depth or number bound".into(),
                    column: 0,
                },
            ));
        }
        Ok(root)
    }

    /// The line read into one row; its version, parsed, for the file's order.
    fn read(mut self, name: &str, line: &[u8]) -> Result<semver::Version, IndexRefused> {
        let parsed = self.parsed(line)?;
        if !parsed.is_object() {
            return Err(self.refused(Field::Json, Bad::NotAnObject));
        }
        let fields: IndexLine =
            serde_json::from_value(parsed).map_err(|error| json(self.no, error))?;
        let marks = (self.table.deps.len(), self.table.features.len(), self.table.values.len());
        let mut row = VRow {
            name: Span::NONE,
            vers: Span::NONE,
            cksum: [0; 32],
            links: Span::NONE,
            rust_version: Span::NONE,
            pubtime: Span::NONE,
            deps: Run::EMPTY,
            features: Run::EMPTY,
            line: self.no,
            v: 1,
            status: Status::Candidate,
        };
        let mut seen = 0u32;
        let mut invalid: Option<Field> = None;
        let mut yanked = false;
        for (field, value) in fields.fields() {
            if seen & field.bit() != 0 {
                return Err(self.refused(field, Bad::Twice));
            }
            seen |= field.bit();
            match field {
                Field::Name | Field::Vers => {
                    let Some(text) = value.as_str() else {
                        return Err(self.refused(field, Bad::WrongType));
                    };
                    let span = self.table.text(text).map_err(|bad| self.refused(field, bad))?;
                    if field == Field::Name { row.name = span } else { row.vers = span }
                }
                Field::Deps => {
                    if let Some(items) = value.as_array() {
                        self.deps(items, &mut invalid)?;
                    } else {
                        invalid.get_or_insert(field);
                    }
                }
                Field::Cksum => {
                    let raw_fields: alloc::collections::BTreeMap<
                        alloc::string::String,
                        &serde_json::value::RawValue,
                    > = serde_json::from_slice(line).map_err(|error| json(self.no, error))?;
                    let plain = value.as_str().is_some_and(|text| {
                        raw_fields.get("cksum").is_some_and(|raw| {
                            raw.get().trim().strip_prefix('"').and_then(|s| s.strip_suffix('"'))
                                == Some(text)
                        })
                    });
                    if let Some(sum) = value.as_str().filter(|_| plain).and_then(hex32) {
                        row.cksum = sum;
                    } else {
                        invalid.get_or_insert(field);
                    }
                }
                Field::Features | Field::Features2 => {
                    if let Some(map) = value.as_object() {
                        self.features(map, field, &mut invalid)?;
                    } else if field == Field::Features || !value.is_null() {
                        invalid.get_or_insert(field);
                    }
                }
                Field::Yanked => match value.as_bool() {
                    Some(on) => yanked = on,
                    None if value.is_null() => {}
                    None => {
                        invalid.get_or_insert(field);
                    }
                },
                Field::Links | Field::RustVersion | Field::Pubtime => {
                    if let Some(text) = value.as_str() {
                        let span = self.table.text(text).map_err(|bad| self.refused(field, bad))?;
                        match field {
                            Field::Links => row.links = span,
                            Field::RustVersion => row.rust_version = span,
                            Field::Pubtime => {
                                if is_pubtime(self.table.str(span)) {
                                    row.pubtime = span
                                } else {
                                    invalid.get_or_insert(field);
                                }
                            }
                            Field::Json
                            | Field::Name
                            | Field::Vers
                            | Field::Deps
                            | Field::Cksum
                            | Field::Features
                            | Field::Features2
                            | Field::Yanked
                            | Field::V
                            | Field::Dep
                            | Field::DepName
                            | Field::DepReq
                            | Field::DepFeatures
                            | Field::DepOptional
                            | Field::DepDefaultFeatures
                            | Field::DepTarget
                            | Field::DepKind
                            | Field::DepRegistry
                            | Field::DepPackage
                            | Field::DepPublic
                            | Field::DepArtifact
                            | Field::File => {}
                        }
                    } else if !value.is_null() {
                        invalid.get_or_insert(field);
                    }
                }
                Field::V => match value.as_u64().and_then(|n| u32::try_from(n).ok()) {
                    Some(v) => row.v = v,
                    None if value.is_null() => {}
                    None => {
                        invalid.get_or_insert(field);
                    }
                },
                Field::Json
                | Field::Dep
                | Field::DepName
                | Field::DepReq
                | Field::DepFeatures
                | Field::DepOptional
                | Field::DepDefaultFeatures
                | Field::DepTarget
                | Field::DepKind
                | Field::DepRegistry
                | Field::DepPackage
                | Field::DepPublic
                | Field::DepArtifact
                | Field::File => {
                    invalid.get_or_insert(field);
                }
            }
        }
        if row.name.is_none() {
            return Err(self.refused(Field::Name, Bad::Missing));
        }
        if row.vers.is_none() {
            return Err(self.refused(Field::Vers, Bad::Missing));
        }
        if !self.table.str(row.name).eq_ignore_ascii_case(name) {
            return Err(self.refused(Field::Name, Bad::OtherCrate));
        }
        // NotAVersion retains the line and field. The public Bad variant has no semver payload.
        let version = semver::Version::parse(self.table.str(row.vers))
            .map_err(|_invalid_version| self.refused(Field::Vers, Bad::NotAVersion))?;
        if seen & Field::Deps.bit() == 0 {
            invalid.get_or_insert(Field::Deps);
        }
        if seen & Field::Cksum.bit() == 0 {
            invalid.get_or_insert(Field::Cksum);
        }
        let (deps, features, values) = marks;
        match invalid {
            // As cargo's `Invalid`: the name, version and `rust_version` alone.
            Some(_) => {
                self.table.deps.truncate(deps);
                self.table.features.truncate(features);
                self.table.values.truncate(values);
            }
            None => {
                row.deps = self.run(Field::Deps, deps, self.table.deps.len())?;
                row.features = self.run(Field::Features, features, self.table.features.len())?;
            }
        }
        row.status = if row.v > INDEX_V_MAX {
            Status::Unsupported(row.v)
        } else {
            match invalid {
                Some(field) => Status::Invalid(field),
                None if yanked => Status::Yanked,
                None => Status::Candidate,
            }
        };
        self.table.versions.push(row);
        Ok(version)
    }

    fn deps(
        &mut self,
        items: &[serde_json::Value],
        invalid: &mut Option<Field>,
    ) -> Result<(), IndexRefused> {
        for item in items {
            if item.is_object() {
                let fields: IndexDependency =
                    serde_json::from_value(item.clone()).map_err(|error| json(self.no, error))?;
                self.dep(&fields, invalid)?;
            } else {
                invalid.get_or_insert(Field::Dep);
            }
        }
        Ok(())
    }

    /// One dependency is kept only when all its required fields are valid.
    fn dep(
        &mut self,
        fields: &IndexDependency,
        invalid: &mut Option<Field>,
    ) -> Result<(), IndexRefused> {
        let mut dep = DRow {
            name: Span::NONE,
            package: Span::NONE,
            req: Span::NONE,
            target: Span::NONE,
            registry: Span::NONE,
            features: Run::EMPTY,
            kind: DepKind::Normal,
            flags: FLAG_DEFAULT_FEATURES,
        };
        let mut seen = 0u32;
        let mut whole = true;
        for (field, value) in fields.fields() {
            if seen & field.bit() != 0 {
                return Err(self.refused(field, Bad::Twice));
            }
            seen |= field.bit();
            let set = |flags: &mut u8, flag: u8, on: bool| match on {
                true => *flags |= flag,
                false => *flags &= !flag,
            };
            match field {
                Field::DepName
                | Field::DepReq
                | Field::DepTarget
                | Field::DepRegistry
                | Field::DepPackage => {
                    if let Some(text) = value.as_str() {
                        let span = self.table.text(text).map_err(|bad| self.refused(field, bad))?;
                        match field {
                            Field::DepName => dep.name = span,
                            Field::DepReq => {
                                dep.req = span;
                                if semver::VersionReq::parse(self.table.str(span)).is_err() {
                                    invalid.get_or_insert(field);
                                    whole = false;
                                }
                            }
                            Field::DepTarget => dep.target = span,
                            Field::DepRegistry => dep.registry = span,
                            Field::DepPackage => dep.package = span,
                            Field::Json
                            | Field::Name
                            | Field::Vers
                            | Field::Deps
                            | Field::Cksum
                            | Field::Features
                            | Field::Features2
                            | Field::Yanked
                            | Field::Links
                            | Field::RustVersion
                            | Field::Pubtime
                            | Field::V
                            | Field::Dep
                            | Field::DepFeatures
                            | Field::DepOptional
                            | Field::DepDefaultFeatures
                            | Field::DepKind
                            | Field::DepPublic
                            | Field::DepArtifact
                            | Field::File => {}
                        }
                    } else if !(value.is_null()
                        && matches!(
                            field,
                            Field::DepTarget | Field::DepRegistry | Field::DepPackage
                        ))
                    {
                        invalid.get_or_insert(field);
                        whole = false;
                    }
                }
                Field::DepFeatures => {
                    if let Some(items) = value.as_array() {
                        let (values, valid) = self.feature_values(items, field, invalid)?;
                        dep.features = values;
                        whole &= valid;
                    } else {
                        invalid.get_or_insert(field);
                        whole = false;
                    }
                }
                Field::DepOptional | Field::DepDefaultFeatures | Field::DepPublic => {
                    if let Some(on) = value.as_bool() {
                        let flag = match field {
                            Field::DepOptional => FLAG_OPTIONAL,
                            Field::DepDefaultFeatures => FLAG_DEFAULT_FEATURES,
                            Field::DepPublic => FLAG_PUBLIC,
                            Field::Json
                            | Field::Name
                            | Field::Vers
                            | Field::Deps
                            | Field::Cksum
                            | Field::Features
                            | Field::Features2
                            | Field::Yanked
                            | Field::Links
                            | Field::RustVersion
                            | Field::Pubtime
                            | Field::V
                            | Field::Dep
                            | Field::DepName
                            | Field::DepReq
                            | Field::DepFeatures
                            | Field::DepTarget
                            | Field::DepKind
                            | Field::DepRegistry
                            | Field::DepPackage
                            | Field::DepArtifact
                            | Field::File => 0,
                        };
                        set(&mut dep.flags, flag, on);
                    } else if !(field == Field::DepPublic && value.is_null()) {
                        invalid.get_or_insert(field);
                        whole = false;
                    }
                }
                Field::DepKind => {
                    if let Some(kind) = value.as_str() {
                        dep.kind = match kind {
                            "dev" => DepKind::Development,
                            "build" => DepKind::Build,
                            _ => DepKind::Normal,
                        };
                    } else if !value.is_null() {
                        invalid.get_or_insert(field);
                        whole = false;
                    }
                }
                Field::DepArtifact => {
                    if value.as_array().is_some() {
                        dep.flags |= FLAG_ARTIFACT;
                    } else if !value.is_null() {
                        invalid.get_or_insert(field);
                        whole = false;
                    }
                }
                Field::Json
                | Field::Name
                | Field::Vers
                | Field::Deps
                | Field::Cksum
                | Field::Features
                | Field::Features2
                | Field::Yanked
                | Field::Links
                | Field::RustVersion
                | Field::Pubtime
                | Field::V
                | Field::Dep
                | Field::File => {
                    invalid.get_or_insert(field);
                    whole = false;
                }
            }
        }
        if dep.name.is_none() {
            invalid.get_or_insert(Field::DepName);
            whole = false;
        }
        if dep.req.is_none() {
            invalid.get_or_insert(Field::DepReq);
            whole = false;
        }
        if whole {
            self.table.deps.push(dep);
        }
        Ok(())
    }

    fn feature_values(
        &mut self,
        items: &[serde_json::Value],
        field: Field,
        invalid: &mut Option<Field>,
    ) -> Result<(Run, bool), IndexRefused> {
        let first = self.table.values.len();
        let mut valid = true;
        for item in items {
            match item.as_str() {
                Some("") if field == Field::DepFeatures => {}
                Some(text) => {
                    let span = self.table.text(text).map_err(|bad| self.refused(field, bad))?;
                    self.table.values.push(span);
                }
                None => {
                    invalid.get_or_insert(field);
                    valid = false;
                }
            }
        }
        Ok((self.run(field, first, self.table.values.len())?, valid))
    }

    fn features(
        &mut self,
        entries: &serde_json::Map<alloc::string::String, serde_json::Value>,
        field: Field,
        invalid: &mut Option<Field>,
    ) -> Result<(), IndexRefused> {
        for (key, value) in entries {
            let name = self.table.text(key).map_err(|bad| self.refused(field, bad))?;
            if let Some(items) = value.as_array() {
                let (values, _) = self.feature_values(items, field, invalid)?;
                self.table.features.push(FRow { name, values });
            } else {
                invalid.get_or_insert(field);
            }
        }
        Ok(())
    }
}

/// 64 hex digits as 32 bytes.
fn hex32(text: &str) -> Option<[u8; 32]> {
    (text.len() == 64).then(|| const_hex::decode_to_array::<_, 32>(text.as_bytes()).ok()).flatten()
}

/// Whether `text` is a time as cargo's `parse_pubtime` takes one: `%Y-%m-%dT%H:%M:%SZ`, padded,
/// of a day that exists (blaze-units' `is_pubtime`, kept).
pub(crate) fn is_pubtime(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() != 20 {
        return false;
    }
    let shape = [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':'), (19, b'Z')];
    if shape.iter().any(|&(at, byte)| bytes.get(at) != Some(&byte)) {
        return false;
    }
    let digits = |from: usize, to: usize| -> Option<u32> {
        let mut n = 0u32;
        for &d in bytes.get(from..to)? {
            if !d.is_ascii_digit() {
                return None;
            }
            n = n * 10 + u32::from(d - b'0');
        }
        Some(n)
    };
    let (Some(year), Some(month), Some(day), Some(hour), Some(minute), Some(second)) =
        (digits(0, 4), digits(5, 7), digits(8, 10), digits(11, 13), digits(14, 16), digits(17, 19))
    else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&day) && hour < 24 && minute < 60 && second < 60
}
