//! Which workspace a command is in, and what `blaze run` and `blaze test` select in it (run.md,
//! "Run and test read the engine's answer (D147)", piece R3): the workspace's root found by
//! walking up from the folder the command was given, then a member's package and one of its
//! binaries for `run`, the packages (and a binary's tests) for `test`.
//!
//! **The root** ([`locate`]), as cargo finds it (the Cargo book, "The `[workspace]` section":
//! "the root is found by the `workspace` key or by walking parents"; cargo's `find_root`):
//! the package is the nearest folder at or above the one given (`blaze test crates/a`, or
//! `crates/a/src`) that holds a `Cargo.toml`; its root is its own manifest when it has
//! `[workspace]`, else the one `package.workspace` names, else the nearest folder above with
//! `[workspace]` whose `exclude` does not leave it out, else the package alone. The walk up to
//! the start folder is the workspace's one manifest reader's (blaze-manifest `Layout`, started
//! at the package); above the start folder it inspects parent manifests read-only. A root found
//! there cannot be used as this command's checkout anchor, so it is a refusal naming how to start
//! there ([`PickError::RootAboveStart`]), never the package read alone against a root that
//! says otherwise.
//!
//! **The selection** (useful, not parity, rule 5; the words a cargo user already types):
//!
//! - The package: `-p <name>` (`--package`) names a member by its package name; `run` takes
//!   one, `test` any number. Else, in a member's folder ([`Select::member`]), that member
//!   (cargo's current package; `default-members` is the root's alone). Else, for `run`, with
//!   `--bin <name>`, the one member that has a binary of that name. Else the root's own
//!   package when the root is one. Else, under a virtual root, the one package with a binary
//!   among the root's `default-members` when it is written, or among all members when it is not
//!   (cargo's `cargo run` in a virtual workspace with one binary). Else a refusal that lists
//!   every package with a binary: "say which: `blaze run -p <name>`". For `test`, the
//!   defaults are the root's `default-members`, else the root's package, else every member.
//! - The binary: `--bin <name>` names one of the package's. Else its one binary. Else a
//!   refusal that lists them: "say which: `--bin <name>`". For `test`, `--bin <name>` keeps
//!   the selected packages that have that binary (its tests alone run: run_names.rs filters the
//!   units by it), a refusal listing the binaries there are when none has it.
//!
//! Nothing is guessed past that: a name that matches nothing, or matches twice, is a refusal
//! naming what was asked and what there is (rule 3), never another package run instead.
//!
//! The choice is read from the manifests by the workspace's one manifest reader (blaze-manifest
//! `Layout`) laid from the root (the reader the engine's unit graph is made from, so the names
//! are the graph's units' package names, which run_names.rs selects the units by), plus the
//! root's `workspace.default-members`, which that reader leaves out. The program's crate root
//! names the program in its start list (engine_start.rs `RUN_SHAPE`), so two choices never
//! share one (rule 21).

use crate::guarded::dedup_sorted_by_key;
use blaze_drive::Name;
use blaze_manifest::layout::{Entry, Layout, Member, Need, Pass, Units};
use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::vec::Vec;
use std::vec::Vec as CapVec;

use crate::CliError;
use crate::checkout::Checkout;
use crate::sweep::{FromMeta, Stamp, Stamps};

/// The passes the layout may take (units.rs `MOST_PASSES`; rule 18).
const MOST_PASSES: usize = 64;

/// The manifest's file name in a package's folder.
const MANIFEST: &str = "Cargo.toml";

/// What the command line asks of the choice: `-p <name>` and `--bin <name>`, each optional,
/// and the member's folder the command was given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Select<'a> {
    /// The last `-p`: the package `run` runs.
    pub(crate) package: Option<&'a str>,
    pub(crate) bin: Option<&'a str>,
    /// Every `-p`, in the order given: `test` selects them all; `run` refuses more than one
    /// ([`PickError::SeveralPackages`]).
    pub(crate) test_packages: &'a [&'a str],
    /// The folder of the member the command was started in or given, relative to the root
    /// ([`Located::member`]); `""` at the root. With no `-p`, the selected package.
    pub(crate) member: &'a str,
}

impl Select<'_> {
    /// Neither flag, at the root: the rule's defaults.
    pub(crate) const NONE: Select<'static> =
        Select { package: None, bin: None, test_packages: &[], member: "" };
}

/// Where the command's workspace is ([`locate`]).
pub(crate) struct Located {
    /// The checkout anchor folder: the workspace root, or an enclosing folder when the workspace
    /// reaches path packages above its root (`manifest` then names the nested workspace's
    /// `Cargo.toml` relative to `root`).
    pub(crate) root: PathBuf,
    /// The anchor's path beneath the start folder (`""` for the start folder itself), what a
    /// shown path is joined to (engine_check.rs `Place::checkout`).
    pub(crate) at: String,
    /// The package's folder the command was given, relative to `root` (`""` at the workspace root):
    /// [`Select::member`].
    pub(crate) member: String,
    /// Anchor-relative manifest path when `root` is an enclosing anchor above the workspace root
    /// (e.g. `Some("workspaces/w/Cargo.toml")`); `None` when `root` IS the workspace root.
    pub(crate) manifest: Option<String>,
}

/// The program chosen: its package, binary target name, the package's manifest, the binary's crate
/// root (each checkout-relative) and the package's edition as a manifest writes it (`2024`,
/// `blaze-2026.11`), what the runner's front end is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProgramFields<T> {
    pub(crate) package: T,
    pub(crate) bin: T,
    pub(crate) manifest: T,
    pub(crate) root: T,
    pub(crate) edition: T,
}

pub(crate) type Program<'a> = ProgramFields<&'a str>;
pub(crate) type PickedProgram = ProgramFields<String>;

impl PickedProgram {
    pub(crate) fn view(&self) -> Program<'_> {
        Program {
            package: &self.package,
            bin: &self.bin,
            manifest: &self.manifest,
            root: &self.root,
            edition: &self.edition,
        }
    }
}

impl<T: AsRef<str>> ProgramFields<T> {
    #[cfg(test)]
    /// The units of the program's package: where `run`'s closure starts (units.rs names each
    /// member's units by its manifest's path).
    pub(crate) fn units(&self) -> Name {
        Name::manifest(self.manifest.as_ref().as_bytes())
    }

    /// The folder of the binary's crate root, with its slash (`src/`, `bin/tempo/src/`): where
    /// the program's own files are (program.rs `sources`).
    pub(crate) fn sources(&self) -> &str {
        let root = self.root.as_ref();
        match root.rfind('/') {
            Some(at) => &root[..=at],
            None => "",
        }
    }
}

type Owned = Box<str>;
type Owneds = Vec<Owned>;

/// Why no program was chosen: each names what was asked and what the workspace has.
#[derive(Debug, PartialEq, Eq)]
pub enum PickError {
    /// `-p <asked>` names no member: the members' packages, in the layout's order.
    NoSuchPackage { asked: Owned, packages: Owneds },
    /// The package has no binary target (a library alone).
    NoBinary { package: Owned },
    /// `--bin <asked>` names no binary of `package` (or of any member, `package` `None`): the
    /// binaries there are, each `package/bin`.
    NoSuchBin { asked: Owned, package: Option<Owned>, bins: Owneds },
    /// `--bin <asked>` with no `-p` names a binary of more than one member.
    BinInSeveral { asked: Owned, packages: Owneds },
    /// The package has several binaries and no `--bin`: each `name (root)`.
    WhichBin { package: Owned, bins: Owneds },
    /// A virtual root, no flag and no one package to run: the packages that have a binary.
    WhichPackage { packages: Owneds },
    /// The root's `default-members` names a path no member is at.
    DefaultNotMember { path: Owned },
    /// The root's `default-members` is not an array of strings, at its line and column.
    DefaultMembers { line: usize, column: usize },
    /// The root manifest could not be read as TOML (its `default-members`, its `[workspace]`).
    RootToml(toml_edit::TomlError),
    /// No `Cargo.toml` in the folder given (`""`: the start folder) nor in any folder above it.
    NoManifest { start: Owned },
    /// The nearest `Cargo.toml` is above the start folder (`../Cargo.toml`): blaze reads a
    /// checkout only beneath the folder it starts in.
    ManifestAboveStart { manifest: Owned },
    /// The package's workspace root is above the start folder: the root's manifest
    /// (`../Cargo.toml`) and the package's folder from the start (`.` for the start itself).
    RootAboveStart { manifest: Owned, package: Owned },
    /// A manifest above the start folder could not be read as TOML.
    AboveToml { manifest: Owned, error: toml::de::Error },
    /// The folders above the start folder could not be read.
    Above(Owned),
    /// The root `package.workspace` names is not above the package's folder, so the package is
    /// not beneath the checkout that root is.
    OutsideRoot { package: Owned, root: Owned },
    /// The member's folder the command was given is no member of the root's layout: its
    /// folder, and the members' packages.
    NotAMember { dir: Owned, packages: Owneds },
    /// `blaze run` with more than one `-p`: it runs one program.
    SeveralPackages { asked: Owneds },
    /// `-p <selector>` query expression matched zero workspace packages.
    EmptySelector { selector: Owned },
    /// `blaze test --bin <asked>`: no selected package has a binary `asked`; the binaries of
    /// the selected packages, each `package/bin`.
    TestBin { asked: Owned, bins: Owneds },
    /// A positional checkout path was given, and no such directory exists beneath the start folder.
    NoSuchDir { dir: Owned },
    /// A positional checkout path was given, and it names a non-directory file.
    NotADirectory { path: Owned },
    /// Opening an enclosing anchor folder above the start folder (for sibling `path = "../..."`
    /// dependencies or repo-internal `#[path = "../..."]` modules) failed.
    EnclosingAnchor { at: Owned, why: Owned },
}

/// Suggests remote-spec syntax when a missing positional directory looks like a truncated remote
/// specifier (`github`, `crate`, `https`, etc.).
fn missing_dir_remote_hint(dir: &str) -> Option<&'static str> {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.eq_ignore_ascii_case("github")
        || trimmed.eq_ignore_ascii_case("crate")
        || trimmed.eq_ignore_ascii_case("crates")
        || trimmed.eq_ignore_ascii_case("https")
        || trimmed.eq_ignore_ascii_case("http")
        || trimmed.starts_with("github/")
        || trimmed.starts_with("crate/")
        || trimmed.starts_with("crates/")
        || trimmed.starts_with("https:")
        || trimmed.starts_with("http:")
    {
        Some("did you mean `github:<owner>/<repo>` or `crate:<name>[@version]`?")
    } else {
        None
    }
}

/// Each item, back-quoted, comma-separated.
fn listed(f: &mut core::fmt::Formatter<'_>, items: &[Owned]) -> core::fmt::Result {
    for (at, item) in items.iter().enumerate() {
        let comma = if at == 0 { "" } else { ", " };
        write!(f, "{comma}`{item}`")?;
    }
    Ok(())
}

impl core::fmt::Display for PickError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let rule = "run_package.rs";
        match self {
            PickError::NoSuchPackage { asked, packages } => {
                write!(f, "`-p {asked}`: the workspace has no package `{asked}`; its packages: ")?;
                listed(f, packages)?;
                write!(f, " ({rule})")
            }
            PickError::NoBinary { package } => write!(
                f,
                "`blaze run`: the package `{package}` has no binary target (no `src/main.rs` and no `[[bin]]`): it is a library, so there is no program to run; `blaze check` and `blaze test` take it ({rule})"
            ),
            PickError::NoSuchBin { asked, package, bins } => {
                match package {
                    Some(package) => write!(
                        f,
                        "`blaze run --bin {asked}`: the package `{package}` has no binary `{asked}`; its binaries: "
                    )?,
                    None => write!(
                        f,
                        "`blaze run --bin {asked}`: no package of the workspace has a binary `{asked}`; the binaries: "
                    )?,
                }
                listed(f, bins)?;
                write!(f, " ({rule})")
            }
            PickError::BinInSeveral { asked, packages } => {
                write!(
                    f,
                    "`blaze run --bin {asked}`: more than one package has a binary `{asked}`, say which: `blaze run -p <name> --bin {asked}`; the packages: "
                )?;
                listed(f, packages)?;
                write!(f, " ({rule})")
            }
            PickError::WhichBin { package, bins } => {
                write!(
                    f,
                    "`blaze run`: the package `{package}` has more than one binary, say which: `blaze run --bin <name>`; its binaries: "
                )?;
                listed(f, bins)?;
                write!(f, " ({rule})")
            }
            PickError::WhichPackage { packages } if packages.is_empty() => {
                write!(
                    f,
                    "`blaze run`: the workspace's root has no package of its own and no member has a binary target, so there is no program to run ({rule})"
                )
            }
            PickError::WhichPackage { packages } => {
                write!(
                    f,
                    "`blaze run`: the workspace's root has no package of its own and no one package is the program, say which: `blaze run -p <name>`; the packages with a binary: "
                )?;
                listed(f, packages)?;
                write!(f, " ({rule})")
            }
            PickError::DefaultNotMember { path } => {
                write!(
                    f,
                    "the root's `default-members` names `{path}`, which is no member of the workspace ({rule})"
                )
            }
            PickError::DefaultMembers { line, column } => {
                write!(
                    f,
                    "the root's `default-members` at line {line}, column {column} is not an array of paths ({rule})"
                )
            }
            PickError::RootToml(error) => {
                write!(f, "the workspace root's Cargo.toml: {error} ({rule})")
            }
            PickError::NoManifest { start } => {
                let start: &str =
                    if start.is_empty() { "the folder blaze was started in" } else { &**start };
                write!(
                    f,
                    "no `Cargo.toml` in `{start}` or in any folder above it: there is no package to read ({rule} `locate`)"
                )
            }
            PickError::ManifestAboveStart { manifest } => write!(
                f,
                "the nearest manifest is `{manifest}`, above the folder blaze was started in; blaze reads a checkout only beneath the folder it starts in: start blaze in that manifest's folder ({rule} `locate`)"
            ),
            PickError::RootAboveStart { manifest, package } => write!(
                f,
                "the package in `{package}` is in the workspace whose root is `{manifest}` (the nearest `[workspace]` above it that does not exclude it, cargo's rule), above the folder blaze was started in; blaze reads a checkout only beneath the folder it starts in: start blaze in the root's folder and give `-p <name>` or this member's folder, or make this package its own root with an empty `[workspace]` in its manifest ({rule} `locate`)"
            ),
            PickError::AboveToml { manifest, error } => write!(
                f,
                "`{manifest}`, read while looking for the workspace's root above the start folder: {error} ({rule} `locate`)"
            ),
            PickError::Above(error) => write!(
                f,
                "looking for the workspace's root above the start folder: {error} ({rule} `locate`)"
            ),
            PickError::OutsideRoot { package, root } => write!(
                f,
                "the package in `{package}` names the workspace root `{root}`, which is not a folder above it, so the package is not beneath the checkout that root is ({rule} `locate`)"
            ),
            PickError::NotAMember { dir, packages } => {
                write!(f, "`{dir}` is no member's folder of the workspace; its packages: ")?;
                listed(f, packages)?;
                write!(f, " ({rule})")
            }
            PickError::SeveralPackages { asked } => {
                write!(f, "`blaze run` runs one program, and was given more than one `-p`: ")?;
                listed(f, asked)?;
                write!(f, " ({rule})")
            }
            PickError::EmptySelector { selector } => {
                write!(f, "`-p {selector}` matched zero workspace packages ({rule})")
            }
            PickError::TestBin { asked, bins } if bins.is_empty() => {
                write!(f, "`blaze test --bin {asked}`: no selected package has a binary ({rule})")
            }
            PickError::TestBin { asked, bins } => {
                write!(
                    f,
                    "`blaze test --bin {asked}`: no selected package has a binary `{asked}`; their binaries: "
                )?;
                listed(f, bins)?;
                write!(f, " ({rule})")
            }
            PickError::NoSuchDir { dir } => match missing_dir_remote_hint(dir) {
                Some(hint) => write!(f, "`{dir}`: no such directory ({hint}) ({rule} `locate`)"),
                None => write!(
                    f,
                    "`{dir}`: no such directory beneath the folder blaze was started in ({rule} `locate`)"
                ),
            },
            PickError::NotADirectory { path } => {
                write!(f, "`{path}`: is not a directory ({rule} `locate`)")
            }
            PickError::EnclosingAnchor { at, why } => {
                f.write_str("enclosing checkout anchor `")?;
                f.write_str(at)?;
                f.write_str("`: ")?;
                f.write_str(why)?;
                f.write_str(" (")?;
                f.write_str(rule)?;
                f.write_str(" `locate`)")
            }
        }
    }
}

fn owned(text: &str) -> Owned {
    Owned::from(text)
}

/// A binary target borrowed from the layout or the stat-validated package index (`BPI1`).
#[derive(Clone, Copy)]
struct IndexedBin<'f> {
    name: &'f str,
    root: &'f str,
}

/// One workspace member's selection metadata, unified across fresh `Layout` runs and `BPI1`
/// stat-validated cache hits (rule 30: one selection path).
#[derive(Clone, Copy)]
struct IndexedMember<'f> {
    name: &'f str,
    dir: &'f str,
    manifest: &'f str,
    edition: &'f str,
    is_root: bool,
    bins: &'f [IndexedBin<'f>],
}

/// Resolved `workspace.default-members` state in a [`WorkspaceSnapshot`].
enum IndexedDefaults {
    Absent,
    Empty,
    Listed(Vec<u32>),
    Invalid(Option<PickError>),
}

/// Workspace member table + default-members state used by both [`pick_with_manifest`] and
/// [`test_selection_with_manifest`].
struct WorkspaceSnapshot<'f> {
    members: Vec<IndexedMember<'f>>,
    defaults: IndexedDefaults,
}

fn named<'u, 'f>(
    members: &'u [IndexedMember<'f>],
    asked: &str,
) -> Result<&'u IndexedMember<'f>, PickError> {
    members.iter().find(|member| member.name == asked).ok_or_else(|| PickError::NoSuchPackage {
        asked: owned(asked),
        packages: members.iter().map(|member| owned(member.name)).collect(),
    })
}

/// Resolve each package once, preserving command-line order and the first member per name.
fn select_named<'u, 'f>(
    members: &'u [IndexedMember<'f>],
    packages: &[&str],
    selected: &mut CapVec<&'u IndexedMember<'f>>,
) -> Result<(), PickError> {
    let mut by_name = std::collections::BTreeMap::new();
    for member in members {
        by_name.entry(member.name).or_insert(Some(member));
    }
    for &package in packages {
        let Some(slot) = by_name.get_mut(package) else {
            return Err(PickError::NoSuchPackage {
                asked: owned(package),
                packages: members.iter().map(|member| owned(member.name)).collect(),
            });
        };
        if let Some(member) = slot.take() {
            {
                selected.push(member);
            }
        }
    }
    Ok(())
}

/// The member whose folder is `dir` (root-relative); `None` for `""`, the root, whose defaults
/// are the root's rules. A folder no member is at is refused with the members' packages.
fn at_dir<'u, 'f>(
    members: &'u [IndexedMember<'f>],
    dir: &str,
) -> Result<Option<&'u IndexedMember<'f>>, PickError> {
    if dir.is_empty() {
        return Ok(None);
    }
    match members.iter().find(|member| member.dir == dir) {
        Some(member) => Ok(Some(member)),
        None => Err(PickError::NotAMember {
            dir: owned(dir),
            packages: members.iter().map(|member| owned(member.name)).collect(),
        }),
    }
}

/// The package and binary `select` chooses from the workspace snapshot.
fn choose<'u, 'f>(
    snapshot: &'u mut WorkspaceSnapshot<'f>,
    select: Select<'_>,
) -> Result<(&'u IndexedMember<'f>, &'u IndexedBin<'f>), PickError> {
    let members = snapshot.members.as_slice();
    if select.test_packages.len() > 1 {
        let Some(asked) = select.bin else {
            return Err(PickError::SeveralPackages {
                asked: select.test_packages.iter().map(|asked| owned(asked)).collect(),
            });
        };
        let mut selected: Vec<&IndexedMember<'f>> = Vec::with_capacity(select.test_packages.len());
        select_named(members, select.test_packages, &mut selected)?;
        let mut matches = selected.iter().copied().filter_map(|member| {
            member.bins.iter().find(|bin| bin.name == asked).map(|bin| (member, bin))
        });
        return match (matches.next(), matches.next()) {
            (Some(found), None) => Ok(found),
            (Some(_), Some(_)) => {
                let packages = selected
                    .iter()
                    .filter(|member| member.bins.iter().any(|bin| bin.name == asked))
                    .map(|member| owned(member.name))
                    .collect();
                Err(PickError::BinInSeveral { asked: owned(asked), packages })
            }
            (None, _) => {
                let bins = selected
                    .iter()
                    .flat_map(|member| member.bins.iter().map(move |bin| (member, bin)))
                    .map(|(member, bin)| {
                        owned(
                            std::fmt::format(core::format_args!("{}/{}", member.name, bin.name))
                                .as_str(),
                        )
                    })
                    .collect();
                Err(PickError::NoSuchBin { asked: owned(asked), package: None, bins })
            }
        };
    }
    let with_bins = || -> Owneds {
        members
            .iter()
            .filter(|member| !member.bins.is_empty())
            .map(|member| owned(member.name))
            .collect()
    };
    let here = at_dir(members, select.member)?;
    let asked_package = select
        .package
        .or_else(|| (select.test_packages.len() == 1).then(|| select.test_packages[0]));
    let member = match (asked_package, select.bin, here) {
        (Some(asked), _, _) => named(members, asked)?,
        // In a member's folder that member is the package, its binaries the ones `--bin` names.
        (None, _, Some(member)) => member,
        (None, Some(asked), None) => {
            let mut having =
                members.iter().filter(|member| member.bins.iter().any(|bin| bin.name == asked));
            match (having.next(), having.next()) {
                (Some(member), None) => member,
                (Some(_), Some(_)) => {
                    let packages = members
                        .iter()
                        .filter(|member| member.bins.iter().any(|bin| bin.name == asked))
                        .map(|member| owned(member.name))
                        .collect();
                    return Err(PickError::BinInSeveral { asked: owned(asked), packages });
                }
                (None, _) => {
                    let bins = members
                        .iter()
                        .flat_map(|member| member.bins.iter().map(move |bin| (member, bin)));
                    let bins = bins
                        .map(|(member, bin)| {
                            owned(
                                std::fmt::format(core::format_args!(
                                    "{}/{}",
                                    member.name,
                                    bin.name
                                ))
                                .as_str(),
                            )
                        })
                        .collect();
                    return Err(PickError::NoSuchBin { asked: owned(asked), package: None, bins });
                }
            }
        }
        (None, None, None) => match members.iter().find(|member| member.is_root) {
            // The root's own package.
            Some(member) => member,
            None => {
                // The members `default-members` names that have a binary (each once); with none
                // written, every member.
                let mut programs: Vec<&IndexedMember<'f>> = Vec::new();
                match &mut snapshot.defaults {
                    IndexedDefaults::Listed(indices) => {
                        let mut seen = std::collections::BTreeSet::new();
                        for &idx in indices.iter() {
                            let Some(member) = u32_to_usize(idx).and_then(|at| members.get(at))
                            else {
                                continue;
                            };
                            if !member.bins.is_empty() && seen.insert(idx) {
                                {
                                    programs.push(member);
                                }
                            }
                        }
                    }
                    IndexedDefaults::Absent | IndexedDefaults::Empty => {
                        programs.extend(members.iter().filter(|member| !member.bins.is_empty()));
                    }
                    IndexedDefaults::Invalid(err) => {
                        if let Some(err) = err.take() {
                            return Err(err);
                        }
                        return Err(PickError::WhichPackage { packages: with_bins() });
                    }
                }
                match programs.as_slice() {
                    [member] => *member,
                    _ => return Err(PickError::WhichPackage { packages: with_bins() }),
                }
            }
        },
    };
    let bin = match select.bin {
        Some(asked) => match member.bins.iter().find(|bin| bin.name == asked) {
            Some(bin) => bin,
            None => {
                let bins = member
                    .bins
                    .iter()
                    .map(|bin| {
                        owned(
                            std::fmt::format(core::format_args!("{}/{}", member.name, bin.name))
                                .as_str(),
                        )
                    })
                    .collect();
                return Err(PickError::NoSuchBin {
                    asked: owned(asked),
                    package: Some(owned(member.name)),
                    bins,
                });
            }
        },
        None => match member.bins {
            [] => return Err(PickError::NoBinary { package: owned(member.name) }),
            [bin] => bin,
            bins => {
                let bins = bins
                    .iter()
                    .map(|bin| {
                        owned(
                            std::fmt::format(core::format_args!("{} ({})", bin.name, bin.root))
                                .as_str(),
                        )
                    })
                    .collect();
                return Err(PickError::WhichBin { package: owned(member.name), bins });
            }
        },
    };
    Ok((member, bin))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DefaultPaths {
    Absent,
    Empty,
    Listed,
}

/// Anchor-relative directory of `units.root` (`""` for `"Cargo.toml"`, `"apps"` for `"apps/Cargo.toml"`).
fn root_dir_of<'a>(units: &'a Units) -> &'a str {
    units
        .manifests
        .get(units.root.0 as usize)
        .and_then(|m| m.as_str().strip_suffix(MANIFEST))
        .map(|dir| dir.strip_suffix('/').unwrap_or(dir))
        .unwrap_or("")
}

/// Visit the members named by the root's `workspace.default-members`. An explicitly empty
/// array selects zero test packages. The existing single-program picker treats it as absent.
fn for_defaults(
    root_dir: &str,
    root_text: &str,
    members: &[Member],
    mut visit: impl FnMut(u32),
) -> Result<DefaultPaths, PickError> {
    let doc = toml_edit::Document::parse(root_text).map_err(PickError::RootToml)?;
    let line_col = |at: usize| {
        root_text[..at].chars().fold((1, 1), |(line, col), ch| {
            if ch == '\n' { (line + 1, 1) } else { (line, col + 1) }
        })
    };
    {
        let Some(item) =
            doc.as_table().get("workspace").and_then(|workspace| workspace.get("default-members"))
        else {
            return Ok(DefaultPaths::Absent);
        };
        let (line, column) = line_col(item.span().map_or(0, |span| span.start));
        let Some(entries) = item.as_array() else {
            return Err(PickError::DefaultMembers { line, column });
        };
        let mut by_dir = std::collections::BTreeMap::new();
        // The workspace index bounds the entire member list by u32 before selection.
        for (index, member) in (0u32..).zip(members) {
            by_dir.entry(member.dir.as_str()).or_insert(index);
        }
        let mut paths = DefaultPaths::Empty;
        for entry in entries.iter() {
            let Some(path) = entry.as_str() else {
                let (line, column) = line_col(entry.span().map_or(0, |span| span.start));
                return Err(PickError::DefaultMembers { line, column });
            };
            let mut path = path.trim_end_matches('/');
            while let Some(rest) = path.strip_prefix("./") {
                path = rest;
            }
            let path = if path == "." { "" } else { path };
            let full_path = join_rel(root_dir, path);
            let index = by_dir
                .get(full_path.as_ref())
                .copied()
                .ok_or_else(|| PickError::DefaultNotMember { path: owned(path) })?;
            visit(index);
            paths = DefaultPaths::Listed;
        }
        Ok(paths)
    }
}

/// The workspace the command was given (`checkout`: the start folder, or a folder beneath it),
/// found as the module says: its root as the checkout, and the package's folder from it.
///
/// COST: one read a folder from the one given up to its package; a `[workspace]` root stops at
/// that single manifest read (with zero TOML DOM allocation when `[workspace]` is the leading
/// table header); a standalone package (no `[workspace]`, no `package.workspace`, no
/// workspace-inherited keys, and no `[workspace]` in any parent beneath the start folder) checks
/// only the folders above the start folder (one `getcwd`, one `stat` a folder, nearest first,
/// zero file reads or error allocations on missing ancestors) with zero `Layout` or directory
/// listings; only a member inside a workspace beneath the start folder (or a manifest needing
/// `Layout`'s refusal) walks the layout.
pub(crate) fn locate(checkout: &Checkout) -> Result<Located, CliError> {
    let manifest_path = crate::units::active_manifest_path();
    locate_with_manifest(checkout, manifest_path.as_deref())
}

/// Verifies that an explicit positional checkout path (`Checkout::Under(dir)`) actually exists as
/// a directory beneath the start folder (Rule 3: never silently walk up from a nonexistent path
/// into the enclosing workspace).
pub(crate) fn validate_checkout_dir(checkout: &Checkout) -> Result<(), CliError> {
    let Checkout::Under(dir) = checkout else {
        return Ok(());
    };
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(CliError::RunPackage(PickError::NotADirectory {
            path: owned(&dir.to_string_lossy()),
        })),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Err(CliError::RunPackage(PickError::NoSuchDir { dir: owned(&dir.to_string_lossy()) }))
        }
        Err(error) => Err(CliError::Fs(error)),
    }
}

/// Like [`locate`], with an explicit optional `--manifest-path` (e.g. `Some("apps/Cargo.toml")`).
/// When `manifest_path` is `Some`, keeps the checkout root anchored at the repository root (`.`)
/// so sibling path dependencies (`../crates/*`) remain inside the anchor while `Layout::new(start)`
/// starts at the manifest's parent directory.
pub(crate) fn locate_with_manifest(
    checkout: &Checkout,
    manifest_path: Option<&str>,
) -> Result<Located, CliError> {
    let here = std::env::current_dir().map_err(CliError::Fs)?;
    locate_at(&here, None, checkout, manifest_path)
}

fn locate_at(
    here: &Path,
    ceiling: Option<&Path>,
    checkout: &Checkout,
    manifest_path: Option<&str>,
) -> Result<Located, CliError> {
    if let Checkout::Under(dir) = checkout {
        match std::fs::metadata(here.join(dir)) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(CliError::RunPackage(PickError::NotADirectory {
                    path: owned(&dir.to_string_lossy()),
                }));
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Err(CliError::RunPackage(PickError::NoSuchDir {
                    dir: owned(&dir.to_string_lossy()),
                }));
            }
            Err(error) => return Err(CliError::Fs(error)),
        }
    }
    if let Some(raw) = manifest_path {
        let start = crate::units::manifest_start_dir(raw)?;
        let start = start.as_str();
        let (anchor_dir, at) = match checkout {
            Checkout::Here => (here.to_path_buf(), Cow::Borrowed("")),
            Checkout::Under(dir) => (here.join(dir), dir.to_string_lossy()),
        };
        let manifest = manifest_in(start);
        let mut text = std::vec::Vec::new();
        match crate::sweep::read_checkout_file(&anchor_dir, &manifest, &mut text) {
            Ok(_) => {}
            Err(crate::work::Unread::Fs(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) =>
            {
                return Err(CliError::RunPackage(PickError::NoManifest {
                    start: owned(&manifest),
                }));
            }
            Err(error) => return Err(error.into()),
        }
        if starts_with_workspace_header(&text) {
            return finish_manifest_located(
                ceiling, checkout, anchor_dir, &at, start, "", &manifest, &text,
            );
        }
        if let Ok(text_str) = core::str::from_utf8(&text) {
            if toml::from_str::<toml::Value>(text_str)
                .is_ok_and(|doc| doc.get("workspace").is_some())
            {
                return finish_manifest_located(
                    ceiling, checkout, anchor_dir, &at, start, "", &manifest, &text,
                );
            }
        }
        let is_root = with_layout(&anchor_dir, start, |units, _| {
            let root_manifest = units.manifests.get(units.root.0 as usize).ok_or_else(|| {
                CliError::Text { what: "the layout names no root manifest (run_package.rs)" }
            })?;
            Ok(root_manifest.as_str() == manifest.as_ref())
        })?;
        let member = if is_root { "" } else { start };
        return finish_manifest_located(
            ceiling, checkout, anchor_dir, &at, start, member, &manifest, &text,
        );
    }
    let start = match checkout {
        Checkout::Here => Cow::Borrowed(""),
        Checkout::Under(dir) => dir.to_string_lossy(),
    };
    let start = start.as_ref();
    // The package's folder: the nearest at or above `start` beneath the start folder with a
    // manifest (cargo's `find_root_manifest_for_wd`). Read directly so the found manifest is not
    // `stat`'d twice before its bytes are parsed.
    let mut package = None;
    let mut package_manifest = Cow::Borrowed(MANIFEST);
    let mut dir = start;
    let mut text = std::vec::Vec::new();
    loop {
        text.clear();
        let manifest_path = manifest_in(dir);
        match crate::sweep::read_checkout_file(here, &manifest_path, &mut text) {
            Ok(_) => {
                package = Some(dir);
                package_manifest = manifest_path;
                break;
            }
            Err(crate::work::Unread::Fs(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {}
            Err(error) => return Err(error.into()),
        }
        match up(dir) {
            Some(above) => dir = above,
            None => break,
        }
    }
    let picked = |why: PickError| CliError::RunPackage(why);
    let Some(package) = package else {
        return Err(match above(here, ceiling, start, Want::Manifest)? {
            Some(manifest) => picked(PickError::ManifestAboveStart { manifest }),
            None => picked(PickError::NoManifest { start: owned(start) }),
        });
    };
    // Fast paths from the already-read manifest (avoiding `with_layout`, which lists the root and
    // `src/` with `getattrlistbulk` and maps a 2 MiB buffer on every edit):
    // 1. Leading `[workspace]` header: no multiline string or array can be open before the first
    //    non-comment line, so cargo's `find_root` stops here without parsing a large root
    //    manifest (e.g. thousands of `[workspace.dependencies]`) into a TOML DOM.
    // 2. `[workspace]` anywhere else in a valid TOML manifest: cargo's `find_root` stops here.
    // 3. Standalone package: no `[workspace]`, no `package.workspace`, no `[workspace]` in any
    //    parent folder beneath the start folder, and no `[workspace]` above the start folder that
    //    claims it. When it has `[package]` and no `*.workspace = true` inheritance, it stands
    //    alone as its own root with zero directory listings; otherwise `with_layout` refuses it
    //    with its manifest span.
    if starts_with_workspace_header(text.as_slice()) {
        return finish_located(here, ceiling, package, "", Some(&text));
    }
    let mut checked_above_none = false;
    if let Ok(text_str) = core::str::from_utf8(&text) {
        if let Ok((has_workspace, has_pkg, pkg_workspace, inherits)) =
            toml::from_str::<toml::Value>(text_str).map(|doc| {
                let has_workspace = doc.get("workspace").is_some();
                let pkg = doc.get("package");
                let has_pkg = pkg.is_some();
                let pkg_workspace = pkg.and_then(|pkg| pkg.get("workspace")).is_some();
                let inherits =
                    !has_workspace && !pkg_workspace && has_pkg && uses_workspace_inheritance(&doc);
                (has_workspace, has_pkg, pkg_workspace, inherits)
            })
        {
            if has_workspace {
                return finish_located(here, ceiling, package, "", Some(&text));
            }
            if !pkg_workspace && (package.is_empty() || !workspace_beneath(&here, package)?) {
                if let Some(manifest) = above(here, ceiling, package, Want::Workspace)? {
                    return Err(picked(PickError::RootAboveStart {
                        manifest,
                        package: owned(shown_dir(package)),
                    }));
                }
                checked_above_none = true;
                if has_pkg && !inherits {
                    return finish_located(here, ceiling, package, "", Some(&text));
                }
            }
        }
    }
    let laid = with_layout(&here, package, |units, root_text| {
        let root_manifest = units.manifests.get(units.root.0 as usize).ok_or_else(|| {
            CliError::Text { what: "the layout names no root manifest (run_package.rs)" }
        })?;
        let root = match root_manifest.as_str().strip_suffix(MANIFEST) {
            Some("") => String::new(),
            Some(dir) => match dir.strip_suffix('/') {
                Some(dir) => dir.to_owned(),
                None => {
                    return Err(CliError::Text {
                        what: "the layout's root manifest is not a folder's `Cargo.toml` (run_package.rs)",
                    });
                }
            },
            None => {
                return Err(CliError::Text {
                    what: "the layout's root manifest is not a folder's `Cargo.toml` (run_package.rs)",
                });
            }
        };
        // The root is a workspace's when the layout found one away from the package, or the
        // package's own manifest has `[workspace]`; else the package stands alone, under the
        // start folder at least.
        let workspace = root_manifest.as_str() != package_manifest.as_ref()
            || has(root_text, &["workspace"]).map_err(picked)?;
        Ok((root, workspace))
    });
    let root = match laid {
        Ok((root, true)) => Cow::Owned(root),
        Ok((_, false)) if checked_above_none => Cow::Borrowed(package),
        Ok((_, false)) => match above(here, ceiling, package, Want::Workspace)? {
            Some(manifest) => {
                return Err(picked(PickError::RootAboveStart {
                    manifest,
                    package: owned(shown_dir(package)),
                }));
            }
            None => Cow::Borrowed(package),
        },
        // A refusal of the layout's (a key `workspace = true` with no root to offer it, say):
        // when nothing beneath the start folder names a root, the root above that claims the
        // package is the cause, and is named; else the layout's words stand.
        Err(refused) => {
            let cause = match checked_above_none {
                true => Ok(None),
                false => match root_beneath(&here, package) {
                    Ok(true) => Ok(None),
                    Ok(false) => above(here, ceiling, package, Want::Workspace),
                    Err(probe) => Err(probe),
                },
            };
            return Err(match cause {
                Ok(None) => refused,
                Ok(Some(manifest)) => {
                    drop(refused);
                    picked(PickError::RootAboveStart {
                        manifest,
                        package: owned(shown_dir(package)),
                    })
                }
                Err(probe) => {
                    drop(refused);
                    probe
                }
            });
        }
    };
    let root = root.as_ref();
    let member = match package.strip_prefix(root) {
        Some(_) | None if root.is_empty() => package,
        Some("") => "",
        Some(rest) if rest.starts_with('/') => &rest[1..],
        Some(_) | None => {
            return Err(picked(PickError::OutsideRoot {
                package: owned(shown_dir(package)),
                root: owned(shown_dir(root)),
            }));
        }
    };
    finish_located(here, ceiling, root, member, None)
}

/// Hard upper bound on ancestor ascent when no enclosing `.git` repository exists (Rule 18).
const MAX_NO_GIT_UP: usize = 8;
/// Hard upper bound on Cargo manifests read while discovering a transitive sibling `path = "../..."`
/// closure above the start folder (Rule 18).
const MAX_ENCLOSING_MANIFESTS: usize = 256;

/// Plan to widen a command's checkout anchor `up` levels above `here` when the workspace
/// or package reaches sibling `path = "../..."` dependencies (or repo-internal `#[path = "../..."]`
/// module files) outside the start folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WidenedAnchor {
    /// How many directory levels above `here` the widened anchor sits (`>= 1`).
    pub(crate) up: u8,
    /// Relative path from `here` to the widened anchor (`".."`, `"../.."`, ...).
    pub(crate) at: String,
    /// Workspace root directory relative to the widened anchor (e.g. `"verify-worker"` or `"storage/router"`).
    pub(crate) root: String,
    /// Selected member directory relative to the widened anchor (`""` at workspace root).
    pub(crate) member: String,
}

/// Finishes `--manifest-path` location: when started at `Checkout::Here` and the selected
/// workspace reaches sibling `path = "../..."` dependencies (or repo-internal `#[path = "../..."]`
/// module files) above `here`, widens the anchor within the enclosing repository / valid
/// manifest closure so every path stays anchor-relative.
#[expect(clippy::too_many_arguments, reason = "manifest-path locate context")]
fn finish_manifest_located(
    ceiling: Option<&Path>,
    checkout: &Checkout,
    anchor_dir: PathBuf,
    at: &str,
    start: &str,
    member: &str,
    manifest: &str,
    manifest_bytes: &[u8],
) -> Result<Located, CliError> {
    if matches!(checkout, Checkout::Here) {
        if let Some(plan) =
            plan_enclosing_anchor(&anchor_dir, ceiling, start, member, Some(manifest_bytes))?
        {
            let widened = open_ancestor_anchor(&anchor_dir, &plan.at)?;
            return Ok(Located {
                root: widened,
                at: plan.at,
                member: plan.member,
                manifest: Some(manifest_in(&plan.root).into_owned()),
            });
        }
    }
    Ok(Located {
        root: anchor_dir,
        at: at.to_owned(),
        member: member.to_owned(),
        manifest: Some(manifest.to_owned()),
    })
}

/// Builds a [`Located`] for workspace root `root` beneath `here`, with `member`
/// relative to `root`.
///
/// 1. When the workspace reaches sibling `path = "../..."` dependencies (or repo-internal
///    `#[path = "../..."]` modules) above `here`, widens the anchor up to the enclosing `.git`
///    repository root (or minimal verified manifest common ancestor when not in a git repo) while
///    refusing any traversal past that security boundary.
/// 2. Otherwise, when `root` is strictly beneath `here` and its manifests (or target roots) reach
///    outside `root` while staying beneath `here`, keeps `here` as the anchor (`at = ""`,
///    `manifest = Some("<root>/Cargo.toml")`) so every sibling package resolves anchor-relative
///    without `PathOutsideAnchor`.
fn finish_located(
    here: &Path,
    ceiling: Option<&Path>,
    root: &str,
    member: &str,
    root_manifest_bytes: Option<&[u8]>,
) -> Result<Located, CliError> {
    if let Some(plan) = plan_enclosing_anchor(here, ceiling, root, member, root_manifest_bytes)? {
        let widened = open_ancestor_anchor(here, &plan.at)?;
        return Ok(Located {
            root: widened,
            at: plan.at,
            member: plan.member,
            manifest: Some(manifest_in(&plan.root).into_owned()),
        });
    }
    if root.is_empty() {
        return Ok(Located {
            root: here.to_path_buf(),
            at: String::new(),
            member: member.to_owned(),
            manifest: None,
        });
    }
    if workspace_reaches_parent(here, root)? || target_roots_climb_out_of_root(here, root)? {
        let anchor_member =
            if member.is_empty() { String::new() } else { join_rel(root, member).into_owned() };
        return Ok(Located {
            root: here.to_path_buf(),
            at: String::new(),
            member: anchor_member,
            manifest: Some(manifest_in(root).into_owned()),
        });
    }
    let root_dir = here.join(root);
    Ok(Located { root: root_dir, at: root.to_owned(), member: member.to_owned(), manifest: None })
}

/// Resolves the enclosing anchor at relative path `at` (`".."`, `"../.."`), refusing the
/// filesystem root via `HomeRoot::split_for_fs`.
fn open_ancestor_anchor(here: &Path, at: &str) -> Result<PathBuf, CliError> {
    let real = std::fs::canonicalize(here.join(at)).map_err(CliError::Fs)?;
    let abs = real.to_str().ok_or_else(|| {
        CliError::RunPackage(PickError::EnclosingAnchor {
            at: owned(at),
            why: owned("resolved anchor path is not valid UTF-8"),
        })
    })?;
    let _ = crate::store::HomeRoot::BlazeHome(abs).split_for_fs().map_err(|e| {
        let msg = std::fmt::format(core::format_args!("{e}"));
        CliError::RunPackage(PickError::EnclosingAnchor { at: owned(at), why: owned(msg.as_str()) })
    })?;
    Ok(real)
}

/// Plans whether the workspace rooted at `root` beneath `here` needs the checkout
/// anchor widened above `here` to cover sibling `path = "../..."` dependencies (including
/// transitive chains) or enclosing-repo `#[path = "../..."]` module files.
///
/// Security boundary:
/// - If `here` itself contains `.git`, returns `Ok(None)` immediately (never climbs past a repo root).
/// - If an ancestor contains `.git` at `git_up`, `git_up` is a hard ceiling; paths escaping past
///   `git_up` (e.g. `../../../../../../etc`) are never followed and never trigger widening.
/// - Without `.git`, ascent stops strictly below the filesystem root (`/` on native), caps at
///   [`MAX_NO_GIT_UP`], and only widens to the lowest common ancestor of verified sibling packages
///   whose `Cargo.toml` actually exists and contains `[package]`.
fn plan_enclosing_anchor(
    here: &Path,
    // Native fixtures cannot control ancestors outside the checkout; production always uses None.
    ceiling: Option<&Path>,
    root: &str,
    member: &str,
    root_manifest_bytes: Option<&[u8]>,
) -> Result<Option<WidenedAnchor>, CliError> {
    // Hard ceiling 0: `here` is already a git repository root.
    if here.join(".git").try_exists().map_err(CliError::Fs)? {
        return Ok(None);
    }

    // Fast pre-check when root manifest bytes are already in memory: if there is no `..` substring
    // and no `[workspace]` with `members`, the manifest itself cannot reach above `here`. We only
    // proceed further if an enclosing `.git` exists (to check target roots for `#[path = "../..."]`).
    let manifest_may_climb = match root_manifest_bytes {
        Some(bytes) => bytes.windows(2).any(|w| w == b"..") || workspace_has_members_hint(bytes),
        None => true,
    };

    let ancestors = ancestors_until(here, ceiling);
    if ancestors.is_empty() {
        return Ok(None);
    }

    let mut git_up: Option<usize> = None;
    for (idx, ancestor) in ancestors.iter().enumerate() {
        if ancestor.parent().is_none() {
            break;
        }
        match ancestor.join(".git").try_exists() {
            Ok(true) => {
                git_up = Some(idx + 1);
                break;
            }
            Ok(false) => {}
            Err(err) => {
                return Err(CliError::RunPackage(PickError::Above(owned(&err.to_string()))));
            }
        }
    }

    let max_up = match git_up {
        Some(g) => g,
        None => {
            if !manifest_may_climb {
                return Ok(None);
            }
            // The topmost ancestor is `/` (or drive root); never open it.
            let available =
                if ceiling.is_some() { ancestors.len() } else { ancestors.len().saturating_sub(1) };
            available.min(MAX_NO_GIT_UP)
        }
    };
    if max_up == 0 {
        return Ok(None);
    }

    let Some(bounded_ancestors) = ancestors.get(..max_up) else {
        return Ok(None);
    };
    let ceiling_prefix = prefix_from_ancestors(here, bounded_ancestors)?;
    let start_dir = join_rel(ceiling_prefix, root);

    let mut verified_outside = Vec::new();
    let mut any_inside_ceiling_outside_here = false;

    if manifest_may_climb {
        // Seed BFS with `start_dir` (and any workspace members beneath `here`).
        // Tuple: `(dir_from_ceiling, is_workspace_member, is_root_manifest)`.
        let mut seen = std::collections::BTreeSet::from([start_dir.as_ref().to_owned()]);
        let mut queue = std::collections::VecDeque::from([(start_dir.into_owned(), true, true)]);

        // If `root` is a multi-member workspace beneath `here`, include its members so member-level
        // `path = "../../..."` dependencies are discovered too.
        let root_has_members = match root_manifest_bytes {
            Some(bytes) => workspace_has_members_hint(bytes),
            None => true,
        };
        if root_has_members {
            let mut member_dirs = Vec::new();
            collect_local_workspace_members(here, root, &mut member_dirs)?;
            for mdir in &member_dirs {
                let full = join_rel(ceiling_prefix, mdir).into_owned();
                if seen.insert(full.clone()) {
                    queue.push_back((full, true, false));
                }
            }
        }

        let mut bytes = std::vec::Vec::new();
        let mut head = 0usize;
        while let Some((dir, is_member, is_root_manifest)) = queue.pop_front() {
            let dir = dir.as_str();
            head += 1;
            if head > MAX_ENCLOSING_MANIFESTS {
                break;
            }
            let manifest_rel = manifest_in(dir);
            let Some(()) = read_above_or_here(here, bounded_ancestors, &manifest_rel, &mut bytes)?
            else {
                continue;
            };
            let Ok(text) = core::str::from_utf8(bytes.as_slice()) else {
                continue;
            };
            let Ok(doc) = toml::from_str::<toml::Value>(text) else { continue };
            if doc.get("package").is_some() && !is_within(dir, ceiling_prefix) {
                verified_outside.push(dir.to_owned());
            }
            let mut extracted = Vec::new();
            extract_manifest_dep_paths(&doc, is_member, is_root_manifest, &mut extracted);
            for raw_path in extracted {
                if raw_path.is_empty() || raw_path.starts_with('/') || raw_path.starts_with('\\') {
                    continue;
                }
                let Some(target) = join_within_ceiling(dir, raw_path) else {
                    // Climbs past the security ceiling (`git_up` or `max_up`): refused by construction.
                    continue;
                };
                if !is_within(&target, ceiling_prefix) {
                    any_inside_ceiling_outside_here = true;
                }
                if seen.len() < MAX_ENCLOSING_MANIFESTS && seen.insert(target.clone()) {
                    queue.push_back((target, false, false));
                }
            }
        }
    }

    let chosen_up = match git_up {
        Some(g) => {
            if !verified_outside.is_empty()
                || any_inside_ceiling_outside_here
                || target_roots_climb_into_ceiling(here, root, ceiling_prefix)?
            {
                g
            } else {
                return Ok(None);
            }
        }
        None => {
            if verified_outside.is_empty() {
                return Ok(None);
            }
            let mut lca_depth = max_up;
            for dir in &verified_outside {
                let common = common_segment_count(ceiling_prefix, dir);
                if common < lca_depth {
                    lca_depth = common;
                }
            }
            let needed = max_up.saturating_sub(lca_depth);
            if needed == 0 {
                return Ok(None);
            }
            needed
        }
    };

    let Ok(up) = u8::try_from(chosen_up) else {
        return Ok(None);
    };
    let at = dots_up(chosen_up);
    let Some(chosen_ancestors) = ancestors.get(..chosen_up) else {
        return Ok(None);
    };
    let anchor_prefix = prefix_from_ancestors(here, chosen_ancestors)?;
    let new_root = join_rel(anchor_prefix, root).into_owned();
    let new_member =
        if member.is_empty() { String::new() } else { join_rel(&new_root, member).into_owned() };
    Ok(Some(WidenedAnchor { up, at, root: new_root, member: new_member }))
}

/// Whether `bytes` is a TOML manifest with a `[workspace]` table that declares a non-empty `members`
/// list (a single-package `[workspace]` like `grim-replay-infra`'s `replay-reader` returns `false`,
/// avoiding directory listings).
fn workspace_has_members_hint(bytes: &[u8]) -> bool {
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    toml::from_str::<toml::Value>(text)
        .map(|doc| {
            doc.get("workspace")
                .and_then(|ws| ws.get("members"))
                .is_some_and(|list| list.as_array().is_some_and(|entries| !entries.is_empty()))
        })
        .unwrap_or(false)
}

/// Collects workspace member directories beneath `here` for a workspace rooted at `root`.
fn collect_local_workspace_members(
    here: &Path,
    root: &str,
    out: &mut Vec<String>,
) -> Result<(), CliError> {
    let Ok(mut layout) = Layout::new(root) else {
        return Ok(());
    };
    for _ in 0..MOST_PASSES {
        let Ok(pass) = layout.pass() else {
            return Ok(());
        };
        let needs = match pass {
            Pass::Need(needs) => needs,
            Pass::Done(units) => {
                out.extend(units.members.iter().map(|m| m.dir.as_str().to_owned()));
                return Ok(());
            }
        };
        for need in needs.iter() {
            match need {
                Need::Manifest(path) => {
                    let mut bytes = std::vec::Vec::new();
                    let text =
                        match crate::sweep::read_checkout_file(here, path.as_str(), &mut bytes) {
                            Ok(_) => {
                                let Ok(text) = core::str::from_utf8(&bytes) else {
                                    return Ok(());
                                };
                                Some(text)
                            }
                            Err(crate::work::Unread::Fs(error))
                                if matches!(
                                    error.kind(),
                                    ErrorKind::NotFound | ErrorKind::IsADirectory
                                ) =>
                            {
                                None
                            }
                            Err(error) => return Err(error.into()),
                        };
                    if layout.manifest(path.as_str(), text).is_err() {
                        return Ok(());
                    }
                }
                Need::Listing(dir) => {
                    let listing = crate::sweep::list_dir(here, dir.as_str())?;
                    let listed_entries: Option<Vec<Entry<'_>>> = listing.as_ref().map(|listing| {
                        let mut dir_entries = Vec::with_capacity(listing.len());
                        {
                            dir_entries.extend(
                                listing.entries().map(|(name, is_dir)| Entry { name, is_dir }),
                            );
                        }
                        dir_entries
                    });
                    layout
                        .listing(dir.as_str(), listed_entries.as_ref().map(|rows| rows.as_slice()));
                }
            }
        }
    }
    Ok(())
}

/// Extracts all relative `path = "..."` strings from a parsed `Cargo.toml` dependency, workspace
/// dependency, and (for root manifests) `[patch.*]` tables.
fn extract_manifest_dep_paths<'d>(
    doc: &'d toml::Value,
    include_dev: bool,
    include_patches: bool,
    out: &mut Vec<&'d str>,
) {
    let root = doc;
    let mut collect_table = |table: &'d toml::Value| {
        for dep in table.as_table().into_iter().flat_map(|table| table.values()) {
            if dep.is_table() {
                if let Some(p) = dep.get("path").and_then(|v| v.as_str()) {
                    out.push(p);
                }
            }
        }
    };
    for section in ["dependencies", "build-dependencies"] {
        if let Some(table) = root.get(section) {
            collect_table(table);
        }
    }
    if include_dev {
        if let Some(table) = root.get("dev-dependencies") {
            collect_table(table);
        }
    }
    if let Some(targets) = root.get("target") {
        for target in targets.as_table().into_iter().flat_map(|table| table.values()) {
            for section in ["dependencies", "build-dependencies"] {
                if let Some(table) = target.get(section) {
                    collect_table(table);
                }
            }
            if include_dev {
                if let Some(table) = target.get("dev-dependencies") {
                    collect_table(table);
                }
            }
        }
    }
    if let Some(ws_deps) = root.get("workspace").and_then(|ws| ws.get("dependencies")) {
        collect_table(ws_deps);
    }
    if include_patches {
        if let Some(patches) = root.get("patch") {
            for source_table in patches.as_table().into_iter().flat_map(|table| table.values()) {
                collect_table(source_table);
            }
        }
    }
}

/// Reads `rel_from_top` (normalized relative path beneath `ancestors.last()`) by stepping down
/// through `ancestors` whenever the leading segment matches `ancestor.toward()` (avoiding
/// `AboveRefused::IntoStart`) and reading from `here` once depth reaches 0.
fn read_above_or_here(
    here: &Path,
    ancestors: &[&Path],
    rel_from_top: &str,
    bytes: &mut std::vec::Vec<u8>,
) -> Result<Option<()>, CliError> {
    let top = ancestors.last().copied().unwrap_or(here);
    if rel_from_top.is_empty()
        || !Path::new(rel_from_top)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Ok(None);
    }
    let mut checked = top.to_path_buf();
    for component in Path::new(rel_from_top).components() {
        checked.push(component);
        match std::fs::symlink_metadata(&checked) {
            Ok(meta) if meta.file_type().is_symlink() => return Ok(None),
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(CliError::RunPackage(PickError::Above(owned(&error.to_string()))));
            }
        }
    }
    match std::fs::read(checked) {
        Ok(read) => {
            *bytes = read;
            Ok(Some(()))
        }
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(CliError::RunPackage(PickError::Above(owned(&error.to_string())))),
    }
}

/// Joins relative `rel` onto normalized ceiling-relative directory `base`. Returns `None` if `rel`
/// is absolute or climbs above the ceiling (security boundary).
pub(crate) fn join_within_ceiling(base: &str, rel: &str) -> Option<String> {
    if rel.starts_with('/') || rel.starts_with('\\') {
        return None;
    }
    let mut segs: Vec<&str> = base.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    for seg in rel.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                segs.pop()?;
            }
            part => segs.push(part),
        }
    }
    Some(segs.join("/"))
}

/// Joins two normalized `/`-separated relative paths (`""` is identity).
fn join_rel<'a>(a: &'a str, b: &'a str) -> Cow<'a, str> {
    if a.is_empty() {
        return b.into();
    }
    if b.is_empty() {
        return a.into();
    }
    format!("{a}/{b}").into()
}

/// Builds the path from `ancestors.last()` down to `here` (`ancestors` is nearest-first).
fn prefix_from_ancestors<'a>(here: &'a Path, ancestors: &[&Path]) -> Result<&'a str, CliError> {
    let top = ancestors.last().copied().unwrap_or(here);
    let relative = here.strip_prefix(top).expect("ancestor of start folder");
    relative
        .to_str()
        .ok_or(CliError::Text { what: "an ancestor's folder name is not UTF-8 (run_package.rs)" })
}

/// Formats `up` repetitions of `".."` separated by `'/'` (`1` -> `".."`, `2` -> `"../.."`).
fn dots_up(up: usize) -> String {
    let mut out = String::with_capacity(up.saturating_mul(3));
    for i in 0..up {
        if i > 0 {
            out.push('/');
        }
        out.push_str("..");
    }
    out
}

/// Number of shared leading `/`-separated segments between two normalized paths.
fn common_segment_count(a: &str, b: &str) -> usize {
    a.split('/')
        .filter(|s| !s.is_empty())
        .zip(b.split('/').filter(|s| !s.is_empty()))
        .take_while(|(x, y)| x == y)
        .count()
}

/// Checks whether standard crate root files (`src/lib.rs`, `src/main.rs`) under `root` contain a
/// `#[path = "..."]` attribute that climbs above `root` while staying inside the ceiling
/// (`ceiling_prefix` above `here`). Used when inside an enclosing `.git` repo so standalone crates
/// sharing sibling source files via `#[path = "../../sibling/src/foo.rs"]` widen cleanly while
/// paths escaping the repo (e.g. `#[path = "../../../../../../etc/passwd"]`) remain refused.
fn target_roots_climb_into_ceiling(
    here: &Path,
    root: &str,
    ceiling_prefix: &str,
) -> Result<bool, CliError> {
    let pkg_from_ceiling = join_rel(ceiling_prefix, root);
    for rel_file in ["src/lib.rs", "src/main.rs"] {
        let here_path = join_rel(root, rel_file);
        let mut bytes = std::vec::Vec::new();
        match crate::sweep::read_checkout_file(here, &here_path, &mut bytes) {
            Ok(_) => {
                if source_has_climbing_path_attr(&bytes, "src", &pkg_from_ceiling) {
                    return Ok(true);
                }
            }
            Err(crate::work::Unread::Fs(error))
                if matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

/// Like [`target_roots_climb_into_ceiling`] for `Checkout::Under(root)` where `here` is already
/// the enclosing anchor (`ceiling_prefix = ""`).
fn target_roots_climb_out_of_root(here: &Path, root: &str) -> Result<bool, CliError> {
    target_roots_climb_into_ceiling(here, root, "")
}

/// Scans Rust source bytes for `#[path = "..."]` literals whose target climbs above `pkg_file_dir`
/// (relative to the package root, e.g. `"src"`) while remaining inside the enclosing ceiling
/// (`pkg_from_ceiling` + `pkg_file_dir`).
fn source_has_climbing_path_attr(bytes: &[u8], pkg_file_dir: &str, pkg_from_ceiling: &str) -> bool {
    if !bytes.windows(2).any(|w| w == b"..") || !bytes.windows(4).any(|w| w == b"path") {
        return false;
    }
    let Ok(text) = core::str::from_utf8(bytes) else {
        return false;
    };
    let ceiling_file_dir = join_rel(pkg_from_ceiling, pkg_file_dir);
    let mut rest = text;
    while let Some(at) = rest.find("#[") {
        let Some(after_attr) = rest.get(at + 2..) else {
            break;
        };
        rest = after_attr;
        let trimmed = rest.trim_start();
        let Some(after_path) = trimmed.strip_prefix("path") else {
            continue;
        };
        if after_path.as_bytes().first().map_or(false, |b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            continue;
        }
        let after_eq = match after_path.trim_start().strip_prefix('=') {
            Some(s) => s.trim_start(),
            None => continue,
        };
        let Some(literal) = extract_str_literal(after_eq) else {
            continue;
        };
        if literal.starts_with('/') || literal.starts_with('\\') {
            continue;
        }
        // Must climb out of the package root (`join_within_ceiling(pkg_file_dir, literal)` is `None`)
        // AND stay inside the security ceiling (`join_within_ceiling(ceiling_file_dir, literal)` is `Some`).
        if join_within_ceiling(pkg_file_dir, literal).is_none()
            && join_within_ceiling(&ceiling_file_dir, literal).is_some()
        {
            return true;
        }
    }
    false
}

/// Extracts the inner slice of a Rust `"..."` or `r#"..."#` string literal at the start of `s`.
fn extract_str_literal(s: &str) -> Option<&str> {
    if let Some(after_q) = s.strip_prefix('"') {
        let end = after_q.find('"')?;
        return after_q.get(..end);
    }
    let after_r = s.strip_prefix('r')?;
    let hashes = after_r.bytes().take_while(|&b| b == b'#').count();
    let body = after_r.get(hashes..)?.strip_prefix('"')?;
    let close = [b'#'; 16];
    let need = close.get(..hashes)?;
    let mut pos = 0usize;
    while let Some(q) = body.get(pos..)?.find('"') {
        let q_abs = pos + q;
        let tail = body.get(q_abs + 1..)?;
        if tail.as_bytes().starts_with(need) {
            return body.get(..q_abs);
        }
        pos = q_abs + 1;
    }
    None
}

/// Whether `path` equals `dir` or lies strictly beneath `dir` (both normalized `/`-separated).
fn is_within(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path == dir
        || (path.starts_with(dir) && path.as_bytes().get(dir.len()) == Some(&b'/'))
}

/// Whether the workspace rooted at `root` (strictly beneath `here`) references any local path
/// package outside `root` (via member/workspace `path` dependencies or root `[patch.*]`).
fn workspace_reaches_parent(here: &Path, root: &str) -> Result<bool, CliError> {
    let Ok(mut layout) = Layout::new(root).map(Layout::with_path_packages) else {
        return Ok(false);
    };
    for _ in 0..MOST_PASSES {
        let needs = match layout.pass() {
            Ok(Pass::Need(needs)) => needs,
            Ok(Pass::Done(units)) => {
                if units.path_packages.iter().any(|pkg| !is_within(pkg.dir.as_str(), root)) {
                    return Ok(true);
                }
                for m in units.members.iter() {
                    if m.dependencies.iter().any(|dep| {
                        matches!(&dep.source, blaze_manifest::layout::Source::Path(dir) if !is_within(dir.as_str(), root))
                    }) {
                        return Ok(true);
                    }
                }
                return Ok(false);
            }
            // A missing manifest outside `root` (e.g. `path = "../../../libs/missing"` inside `here`)
            // still needs `here` as anchor so `units::lay` reports `NoManifest` rather than `PathOutsideAnchor`.
            Err(blaze_manifest::layout::LayoutError::NoManifest { path }) => {
                return Ok(!is_within(path.as_str(), root));
            }
            Err(_) => return Ok(false),
        };
        for need in needs.iter() {
            match need {
                Need::Manifest(path) => {
                    let mut bytes = std::vec::Vec::new();
                    let text =
                        match crate::sweep::read_checkout_file(here, path.as_str(), &mut bytes) {
                            Ok(_) => match core::str::from_utf8(&bytes) {
                                Ok(text) => Some(text),
                                Err(_) => return Ok(false),
                            },
                            Err(crate::work::Unread::Fs(error))
                                if matches!(
                                    error.kind(),
                                    ErrorKind::NotFound | ErrorKind::IsADirectory
                                ) =>
                            {
                                None
                            }
                            Err(error) => return Err(error.into()),
                        };
                    if layout.manifest(path.as_str(), text).is_err() {
                        return Ok(false);
                    }
                }
                Need::Listing(dir) => {
                    let listing = crate::sweep::list_dir(here, dir.as_str())?;
                    let entries: Option<Vec<Entry<'_>>> = listing.as_ref().map(|listing| {
                        let mut entries = Vec::with_capacity(listing.len());
                        {
                            entries.extend(
                                listing.entries().map(|(name, is_dir)| Entry { name, is_dir }),
                            );
                        }
                        entries
                    });
                    layout.listing(dir.as_str(), entries.as_ref().map(|rows| rows.as_slice()));
                }
            }
        }
    }
    Ok(false)
}

/// The folder above `dir` beneath the start folder; `None` for the start folder itself.
fn up(dir: &str) -> Option<&str> {
    match dir.rfind('/') {
        Some(cut) => Some(&dir[..cut]),
        None if !dir.is_empty() => Some(""),
        None => None,
    }
}

/// `dir`'s manifest (`Cargo.toml` for the start folder, `a/Cargo.toml` beneath it).
fn manifest_in(dir: &str) -> Cow<'_, str> {
    join_rel(dir, MANIFEST)
}

/// Trim leading ASCII horizontal whitespace (TOML `ws`: space and tab).
fn trim_toml_ws_start(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b' ' || first == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Whether `bytes` begins (after optional UTF-8 BOM, blank lines, and `#` comments) with a
/// top-level `[workspace]` TOML table header.
///
/// No multiline string or array can be open before the first non-comment line, so a leading
/// `[workspace]` header unambiguously marks this manifest as a workspace root (Cargo's
/// `find_root` stops immediately) without parsing a large root manifest into a TOML DOM. Any
/// other manifest (`# [workspace]`, `[package]` first, `[workspaces]`, `[[workspace]]`, trailing
/// tokens) returns `false` and falls through to TOML parsing.
fn starts_with_workspace_header(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        let trimmed = trim_toml_ws_start(line);
        if trimmed.is_empty() || trimmed.first() == Some(&b'#') {
            continue;
        }
        let Some(after_open) = trimmed.strip_prefix(b"[") else { return false };
        let after_open = trim_toml_ws_start(after_open);
        let Some(after_key) = after_open.strip_prefix(b"workspace") else { return false };
        let after_key = trim_toml_ws_start(after_key);
        let Some(after_close) = after_key.strip_prefix(b"]") else { return false };
        let trailing = trim_toml_ws_start(after_close);
        return trailing.is_empty() || trailing.first() == Some(&b'#');
    }
    false
}

/// A folder beneath the start folder as a refusal shows it: `.` for the start folder.
fn shown_dir(dir: &str) -> &str {
    if dir.is_empty() { "." } else { dir }
}

/// Format an ancestor manifest path (`../../Cargo.toml`) for `up` levels above the start folder.
fn shown_above(up: u8) -> Owned {
    let mut shown = String::with_capacity(usize::from(up) * 3 + MANIFEST.len());
    for _ in 0..up {
        shown.push_str("../");
    }
    shown.push_str(MANIFEST);
    shown.into_boxed_str()
}

/// Whether `text` (a manifest) has the key at `path` (`["workspace"]`, `["package",
/// "workspace"]`).
fn has(text: &str, path: &[&str]) -> Result<bool, PickError> {
    toml_edit::Document::parse(text)
        .map(|doc| {
            let mut keys = path.iter();
            let mut item = keys.next().and_then(|key| doc.as_table().get(key));
            for key in keys {
                item = item.and_then(|item| item.get(key));
            }
            item.is_some()
        })
        .map_err(PickError::RootToml)
}

/// Whether `doc` contains any Cargo workspace-inheritance entry (`*.workspace = true` under
/// `[package]`, `[lints]`, or any dependency table including `[target.<cfg>.*-dependencies]`).
/// When true, a standalone package without a workspace root falls through to `Layout` so the
/// missing inheritance is refused with its manifest span.
fn uses_workspace_inheritance(doc: &toml::Value) -> bool {
    let root = doc;
    if let Some(pkg) = root.get("package") {
        if pkg.as_table().is_some_and(|table| {
            table.values().any(|child| child.is_table() && child.get("workspace").is_some())
        }) {
            return true;
        }
    }
    if root.get("lints").map_or(false, |lints| lints.get("workspace").is_some()) {
        return true;
    }
    let dep_table_inherits = |table: &toml::Value| {
        table.as_table().is_some_and(|table| {
            table.values().any(|dep| dep.is_table() && dep.get("workspace").is_some())
        })
    };
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if root.get(section).map_or(false, dep_table_inherits) {
            return true;
        }
    }
    if let Some(targets) = root.get("target") {
        for target in targets.as_table().into_iter().flat_map(|table| table.values()) {
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if target.get(section).map_or(false, dep_table_inherits) {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether any folder strictly above `package` beneath the start folder has a `Cargo.toml` with
/// `[workspace]` (or a manifest that cannot be read as UTF-8/TOML, which `Layout` should refuse).
fn workspace_beneath(here: &Path, package: &str) -> Result<bool, CliError> {
    let mut dir = up(package);
    while let Some(at) = dir {
        let mut bytes = std::vec::Vec::new();
        match crate::sweep::read_checkout_file(here, &manifest_in(at), &mut bytes) {
            Ok(_) => {
                if starts_with_workspace_header(&bytes) {
                    return Ok(true);
                }
                let Ok(text) = core::str::from_utf8(&bytes) else { return Ok(true) };
                match has(text, &["workspace"]) {
                    Ok(true) | Err(_) => return Ok(true),
                    Ok(false) => {}
                }
            }
            Err(crate::work::Unread::Fs(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {}
            Err(error) => return Err(error.into()),
        }
        dir = up(at);
    }
    Ok(false)
}

/// Whether a manifest beneath the start folder names the package's root: the package's own
/// with `[workspace]` or `package.workspace`, or one in a folder above it (up to the start
/// folder) with `[workspace]`. A manifest that is no TOML counts as naming it: the layout's
/// refusal is about it. Read only when the layout refused, so its reads are not kept.
fn root_beneath(here: &Path, package: &str) -> Result<bool, CliError> {
    let mut dir = Some(package);
    while let Some(at) = dir {
        let mut bytes = std::vec::Vec::new();
        match crate::sweep::read_checkout_file(here, &manifest_in(at), &mut bytes) {
            Ok(_) => {
                if starts_with_workspace_header(&bytes) {
                    return Ok(true);
                }
                let Ok(text) = core::str::from_utf8(&bytes) else { return Ok(true) };
                let names = match has(text, &["workspace"]) {
                    Ok(workspace) => {
                        workspace
                            || (at == package
                                && has(text, &["package", "workspace"]).unwrap_or(true))
                    }
                    Err(_) => true,
                };
                if names {
                    return Ok(true);
                }
            }
            Err(crate::work::Unread::Fs(error))
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) => {}
            Err(error) => return Err(error.into()),
        }
        dir = up(at);
    }
    Ok(false)
}

/// What the walk above the start folder looks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Any manifest: the package's, when none is beneath the start folder.
    Manifest,
    /// A `[workspace]` whose `exclude` does not leave the package out (cargo's `find_root`).
    Workspace,
}

/// The nearest folder above the start folder whose `Cargo.toml` is what `want` asks, as its
/// manifest's name from the start folder (`../../Cargo.toml`); `None` when none has one. The
/// package is `package` beneath the start folder (`""`: the start folder).
fn ancestors_until<'a>(here: &'a Path, ceiling: Option<&Path>) -> std::vec::Vec<&'a Path> {
    let mut ancestors = std::vec::Vec::new();
    for ancestor in here.ancestors().skip(1) {
        ancestors.push(ancestor);
        if ceiling == Some(ancestor) {
            break;
        }
    }
    ancestors
}

fn above(
    here: &Path,
    ceiling: Option<&Path>,
    package: &str,
    want: Want,
) -> Result<Option<Owned>, CliError> {
    let failed =
        |error: std::io::Error| CliError::RunPackage(PickError::Above(owned(&error.to_string())));
    let ancestors = ancestors_until(here, ceiling);
    for (at, ancestor) in ancestors.iter().enumerate() {
        // `stat` first so missing ancestor manifests skip `Ancestor::read_all`'s error-path
        // formatting allocation, and `Want::Manifest` skips reading the manifest bytes altogether.
        let path = ancestor.join(MANIFEST);
        match std::fs::metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error)),
            Ok(meta) if meta.is_file() && want == Want::Manifest => {
                return Ok(Some(shown_above(u8::try_from(at + 1).unwrap_or(u8::MAX))));
            }
            Ok(_) => {}
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(failed(error)),
        };
        let text = core::str::from_utf8(&bytes).map_err(|_| CliError::Text {
            what: "a manifest above the start folder is not UTF-8 (run_package.rs)",
        })?;
        let doc = toml::from_str::<toml::Value>(text).map_err(|error| {
            CliError::RunPackage(PickError::AboveToml {
                manifest: shown_above(u8::try_from(at + 1).unwrap_or(u8::MAX)),
                error,
            })
        })?;
        let matches = (|| -> Result<bool, CliError> {
            let Some(workspace) = doc.get("workspace") else { return Ok(false) };
            let path = here.strip_prefix(ancestor).expect("ancestor of start folder").join(package);
            let path = path.to_str().ok_or(CliError::Text {
                what: "folder names joined by `/` are UTF-8 (run_package.rs)",
            })?;
            Ok(!left_out(workspace, path))
        })()?;
        if matches {
            return Ok(Some(shown_above(u8::try_from(at + 1).unwrap_or(u8::MAX))));
        }
    }
    Ok(None)
}

/// cargo's `is_excluded` (layout.rs `excluded`) for a root above the start folder: `path` (the
/// package's folder from the root) is under an `exclude` entry and under no `members` entry,
/// each read as a path, not a glob.
pub(crate) fn left_out(workspace: &toml::Value, path: &str) -> bool {
    let under = |key: &str| {
        workspace.get(key).and_then(toml::Value::as_array).is_some_and(|list| {
            list.iter().any(|entry| entry.as_str().is_some_and(|entry| beneath(path, entry)))
        })
    };
    under("exclude") && !under("members")
}

/// Whether `path` is `entry` or beneath it, both from one root, `.` and empty parts skipped. An
/// entry with `..` leaves the root, and covers nothing here.
fn beneath(path: &str, entry: &str) -> bool {
    let mut parts = path.split('/').filter(|part| !part.is_empty() && *part != ".");
    for want in entry.split('/').filter(|part| !part.is_empty() && *part != ".") {
        if want == ".." || parts.next() != Some(want) {
            return false;
        }
    }
    true
}

/// The program `select` chooses in the checkout at `root` (the workspace's root, [`locate`]),
/// read by the workspace's manifest reader (blaze-manifest `Layout`) through `root`.
pub(crate) fn pick(root: &Path, select: Select<'_>) -> Result<PickedProgram, CliError> {
    let manifest_path = crate::units::active_manifest_path();
    pick_with_manifest(root, select, manifest_path.as_deref())
}

/// Like [`pick`], starting `Layout` at `manifest_path`'s parent directory when given.
pub(crate) fn pick_with_manifest(
    root: &Path,
    select: Select<'_>,
    manifest_path: Option<&str>,
) -> Result<PickedProgram, CliError> {
    let start = match manifest_path {
        Some(path) => crate::units::manifest_start_dir(path)?,
        None => String::new(),
    };
    let needs_defaults = select.test_packages.is_empty()
        && select.package.is_none()
        && select.bin.is_none()
        && select.member.is_empty();
    with_workspace(root, &start, needs_defaults, |mut snapshot| {
        let (member, bin) = choose(&mut snapshot, select).map_err(CliError::RunPackage)?;
        Ok(PickedProgram {
            package: member.name.to_owned(),
            bin: bin.name.to_owned(),
            manifest: member.manifest.to_owned(),
            root: bin.root.to_owned(),
            edition: member.edition.to_owned(),
        })
    })
}

/// Fast-path classification of default `blaze test` selection from reading ONLY the root
/// `Cargo.toml` (1 read, 0 `getattrlistbulk`, 0 member manifest reads), avoiding `with_layout()`.
pub(crate) enum FastTestSelection {
    /// Standalone single-package checkout (no `[workspace]`, has `[package]` with literal name
    /// and no `*.workspace = true` inheritance): `total_members == 1` -> `CheckScope::Whole`.
    Standalone(String),
    /// Virtual workspace without `workspace.default-members` (`[workspace]`, no `[package]`):
    /// default selection ALWAYS covers every member (`packages.len() == total_members`) ->
    /// `CheckScope::Whole`, and member package names come from `Standing`'s `CrateList`.
    AllWorkspaceMembers,
    /// Root-package workspace without `workspace.default-members` (`[workspace]` + `[package]`):
    /// default selection is always `[package]`; total member count (1 vs >1) can be resolved from
    /// a standing stored `CrateList` when root `Cargo.toml` has not moved.
    RootPackage(String),
    /// Explicit `-p`, `--bin`, subdir `member`, `workspace.default-members`, or a manifest needing
    /// full layout / error diagnostics.
    NeedsMembers,
}

/// Attempts to classify `select` for `blaze test` from ONLY the root `Cargo.toml` without
/// running `with_layout()` (0 directory listings, 0 member manifest reads). Returns
/// [`FastTestSelection::NeedsMembers`] whenever member manifests, `default-members`, `--bin`,
/// `-p`, subdir `member`, or full layout error diagnostics are needed.
pub(crate) fn fast_test_selection(
    root: &Path,
    select: Select<'_>,
) -> Result<FastTestSelection, CliError> {
    if !select.test_packages.is_empty()
        || select.bin.is_some()
        || !select.member.is_empty()
        || crate::units::active_manifest_path().is_some()
    {
        return Ok(FastTestSelection::NeedsMembers);
    }
    let mut bytes = std::vec::Vec::new();
    match crate::sweep::read_checkout_file(root, MANIFEST, &mut bytes) {
        Ok(_) => {}
        Err(crate::work::Unread::Fs(error))
            if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::IsADirectory) =>
        {
            return Ok(FastTestSelection::NeedsMembers);
        }
        Err(error) => return Err(error.into()),
    }
    let Ok(text) = core::str::from_utf8(bytes.as_slice()) else {
        return Ok(FastTestSelection::NeedsMembers);
    };
    let Ok(selection) = toml::from_str::<toml::Value>(text).map(|doc| {
        let root_table = &doc;
        match (root_table.get("workspace"), root_table.get("package")) {
            (None, Some(pkg)) => {
                if let Some(name) = pkg.get("name").and_then(|item| item.as_str()) {
                    if !name.is_empty() && !uses_workspace_inheritance(&doc) {
                        return FastTestSelection::Standalone(name.to_owned());
                    }
                }
                FastTestSelection::NeedsMembers
            }
            (Some(ws), None) => {
                if ws.get("default-members").is_some() {
                    return FastTestSelection::NeedsMembers;
                }
                FastTestSelection::AllWorkspaceMembers
            }
            (Some(ws), Some(pkg)) => {
                if ws.get("default-members").is_some() {
                    return FastTestSelection::NeedsMembers;
                }
                if let Some(name) = pkg.get("name").and_then(|item| item.as_str()) {
                    if !name.is_empty() {
                        return FastTestSelection::RootPackage(name.to_owned());
                    }
                }
                FastTestSelection::NeedsMembers
            }
            (None, None) => FastTestSelection::NeedsMembers,
        }
    }) else {
        return Ok(FastTestSelection::NeedsMembers);
    };
    Ok(selection)
}

/// What `blaze test` selected in the workspace: the sorted, deduplicated package names, any
/// `--bin <name>` crate roots (checkout-relative, sorted, deduplicated), and how many members the
/// workspace has in total (so a selection of every member with no `--bin` runs the whole-workspace
/// check while a strict subset or `--bin` scopes the check to its transitive unit closure).
pub(crate) struct TestSelection {
    pub(crate) packages: Vec<String>,
    pub(crate) bin_roots: Vec<String>,
    pub(crate) total_members: usize,
}

/// The packages `blaze test` runs the tests of, with their optional `--bin` crate roots and the
/// workspace's total member count. Every `-p` given, else the member the command was given
/// ([`Select::member`]), else the root's `default-members`, else the root's package of a real
/// workspace and every member of a virtual one. With `--bin <name>`, the selected packages that
/// have that binary, at least one.
pub(crate) fn test_selection(root: &Path, select: Select<'_>) -> Result<TestSelection, CliError> {
    let manifest_path = crate::units::active_manifest_path();
    test_selection_with_manifest(root, select, manifest_path.as_deref())
}

/// Like [`test_selection`], starting `Layout` at `manifest_path`'s parent directory when given.
pub(crate) fn test_selection_with_manifest(
    root: &Path,
    select: Select<'_>,
    manifest_path: Option<&str>,
) -> Result<TestSelection, CliError> {
    let start = match manifest_path {
        Some(path) => crate::units::manifest_start_dir(path)?,
        None => String::new(),
    };
    let needs_defaults = select.test_packages.is_empty() && select.member.is_empty();
    with_workspace(root, &start, needs_defaults, |snapshot| select_tests(snapshot, select))
}

fn select_tests(
    mut snapshot: WorkspaceSnapshot<'_>,
    select: Select<'_>,
) -> Result<TestSelection, CliError> {
    let members = snapshot.members.as_slice();
    let total_members = members.len();
    let mut selected = Vec::new();
    if !select.test_packages.is_empty() {
        select_named(members, select.test_packages, &mut selected).map_err(CliError::RunPackage)?;
    } else if let Some(member) = at_dir(members, select.member).map_err(CliError::RunPackage)? {
        {
            selected.push(member);
        }
    } else {
        match &mut snapshot.defaults {
            IndexedDefaults::Listed(indices) => {
                for &idx in indices.iter() {
                    if let Some(member) = u32_to_usize(idx).and_then(|at| members.get(at)) {
                        {
                            selected.push(member);
                        }
                    }
                }
            }
            IndexedDefaults::Empty => {}
            IndexedDefaults::Absent => match members.iter().find(|member| member.is_root) {
                Some(member) => selected.push(member),
                None => selected.extend(members.iter()),
            },
            IndexedDefaults::Invalid(err) => {
                if let Some(err) = err.take() {
                    return Err(CliError::RunPackage(err));
                }
                return Err(CliError::Text {
                    what: "invalid default-members in workspace package index (run_package.rs)",
                });
            }
        }
    }
    let mut bin_roots = Vec::new();
    if let Some(asked) = select.bin {
        let has_bin = |member: &&IndexedMember<'_>| member.bins.iter().any(|bin| bin.name == asked);
        if !selected.iter().any(has_bin) {
            let bins =
                selected.iter().flat_map(|member| member.bins.iter().map(move |bin| (member, bin)));
            let bins = bins
                .map(|(member, bin)| {
                    owned(
                        std::fmt::format(core::format_args!("{}/{}", member.name, bin.name))
                            .as_str(),
                    )
                })
                .collect();
            return Err(CliError::RunPackage(PickError::TestBin { asked: owned(asked), bins }));
        }
        selected.retain_mut(|member| has_bin(member));
        for member in selected.iter() {
            for bin in member.bins.iter() {
                if bin.name == asked {
                    bin_roots.push(bin.root);
                }
            }
        }
        bin_roots.sort_unstable();
        bin_roots.dedup();
    }
    selected.sort_unstable_by(|a, b| a.name.cmp(b.name));
    dedup_sorted_by_key(&mut selected, |member| core::ptr::from_ref(*member));
    Ok(TestSelection {
        packages: selected.iter().map(|member| member.name.to_owned()).collect(),
        bin_roots: bin_roots.into_iter().map(str::to_owned).collect(),
        total_members,
    })
}

/// The packages `blaze test` runs the tests of, by name, sorted, each once (run_names.rs
/// `tests_of` selects the unit graph's units by them).
pub(crate) fn test_packages(root: &Path, select: Select<'_>) -> Result<Vec<String>, CliError> {
    Ok(test_selection(root, select)?.packages)
}

// ---- Stat-validated workspace package index record (`BPI1`, rule 51: outputs are records) ----
//
// Repeated `-p <pkg>` selection on warm no-op `blaze check` / `blaze test` / `blaze run` previously
// re-ran `Layout` serially across every workspace member manifest and target directory (~44 ms on
// blaze's 172-member workspace). Persisting a compact binary index record under `.blaze/records/`
// guarded by settled `Stamp` / `Gone` rows for every manifest and directory `Layout` observed cuts
// warm selection to stat checks of each recorded guard while invalidating
// immediately when any manifest, directory listing, or `default-members` changes.

const PKG_INDEX_MAGIC: &[u8; 4] = b"BPI1";
const PKG_INDEX_HEADER: usize = 64;
const MAX_PKG_INDEX_BYTES: u64 = 32 * 1024 * 1024;
const PKG_INDEX_MEMBER_ROW: usize = 40;
const PKG_INDEX_BIN_ROW: usize = 16;
const PKG_INDEX_GUARD_ROW: usize = 52;
const PKG_INDEX_DEFAULT: &blaze_paths::ConstPath =
    &blaze_paths::checkout::paths::RECORDS.join("pkg-index");

const DEFAULTS_ABSENT: u8 = 0;
const DEFAULTS_EMPTY: u8 = 1;
const DEFAULTS_LISTED: u8 = 2;
const DEFAULTS_INVALID: u8 = 3;

const GUARD_PRESENT_FILE: u8 = 0;
const GUARD_ABSENT_FILE: u8 = 1;
const GUARD_PRESENT_DIR: u8 = 2;
const GUARD_ABSENT_DIR: u8 = 3;

const MEMBER_IS_ROOT_BIT: u32 = 1 << 31;

#[cfg(test)]
std::thread_local! {
    static PKG_INDEX_HITS: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    static PKG_INDEX_MISSES: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
}

#[cfg(test)]
fn pkg_index_counts() -> (u64, u64) {
    (PKG_INDEX_HITS.with(core::cell::Cell::get), PKG_INDEX_MISSES.with(core::cell::Cell::get))
}

fn pkg_index_path(start: &str) -> Result<PathBuf, CliError> {
    if start.is_empty() {
        return Ok(PathBuf::from(PKG_INDEX_DEFAULT.as_str()));
    }
    let id = Name::manifest(start.as_bytes()).subject.0;
    let prefix = u64::from_le_bytes([id[0], id[1], id[2], id[3], id[4], id[5], id[6], id[7]]);
    let path = std::fmt::format(core::format_args!(
        "{}/pkg-index-{prefix:016x}",
        blaze_paths::checkout::RECORDS
    ));
    Ok(PathBuf::from(path.as_str()))
}

fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64_le(bytes: &[u8], at: usize) -> Option<u64> {
    let slice = bytes.get(at..at.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_stamp(bytes: &[u8], at: usize) -> Option<Stamp> {
    Some(Stamp {
        len: read_u64_le(bytes, at)?,
        mtime_ns: read_u64_le(bytes, at.checked_add(8)?)?,
        ctime_ns: read_u64_le(bytes, at.checked_add(16)?)?,
        ino: read_u64_le(bytes, at.checked_add(24)?)?,
        dev: read_u64_le(bytes, at.checked_add(32)?)?,
    })
}

fn push_stamp(out: &mut CapVec<u8>, stamp: Stamp) {
    for part in [stamp.len, stamp.mtime_ns, stamp.ctime_ns, stamp.ino, stamp.dev] {
        out.extend_from_slice(&part.to_le_bytes());
    }
}

fn u32_to_usize(value: u32) -> Option<usize> {
    Some(value as usize)
}

fn usize_to_u32(value: usize) -> Option<u32> {
    if value > (u32::MAX as usize) {
        return None;
    }
    Some(value as u32)
}

fn slice_str<'a>(strings: &'a str, off: u32, len: u32) -> Option<&'a str> {
    let start = u32_to_usize(off)?;
    let end = start.checked_add(u32_to_usize(len)?)?;
    strings.get(start..end)
}

#[derive(Clone, Copy)]
struct GuardRow {
    kind: u8,
    stamp: Stamp,
}

/// Attempts to load and stat-validate the persisted `BPI1` workspace package index record.
/// Returns `Ok(None)` on any miss (absent, older magic, malformed, racy/unsettled stamp, or any
/// moved manifest/directory), so the caller rebuilds from `Layout` and refreshes the record.
fn try_load_workspace_index<T>(
    root: &Path,
    start: &str,
    stamps: &FromMeta,
    needs_defaults: bool,
    select: &impl Fn(WorkspaceSnapshot<'_>) -> Result<T, CliError>,
) -> Result<Option<T>, CliError> {
    let index_path = pkg_index_path(start)?;
    let index_file = root.join(&index_path);
    let parent =
        index_file.parent().ok_or(CliError::Text { what: "package index has no parent" })?;
    if !std::fs::symlink_metadata(root.join(".blaze")).is_ok_and(|meta| meta.file_type().is_dir())
        || !std::fs::symlink_metadata(parent).is_ok_and(|meta| meta.file_type().is_dir())
        || !std::fs::symlink_metadata(&index_file).is_ok_and(|meta| meta.file_type().is_file())
    {
        return Ok(None);
    }
    let file = match std::fs::File::open(index_file) {
        Ok(file) => file,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound | ErrorKind::IsADirectory | ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(CliError::Fs(error)),
    };
    if file.metadata().map_err(CliError::Fs)?.len() > MAX_PKG_INDEX_BYTES {
        return Ok(None);
    }
    let mut raw = std::vec::Vec::new();
    let mut limited = std::io::Read::take(file, MAX_PKG_INDEX_BYTES + 1);
    std::io::Read::read_to_end(&mut limited, &mut raw).map_err(CliError::Fs)?;
    if raw.len() as u64 > MAX_PKG_INDEX_BYTES {
        return Ok(None);
    }
    let bytes = raw.as_slice();
    if bytes.len() < PKG_INDEX_HEADER || bytes.get(0..4) != Some(PKG_INDEX_MAGIC.as_slice()) {
        return Ok(None);
    }
    let Some(start_len) = read_u32_le(bytes, 4).and_then(u32_to_usize) else { return Ok(None) };
    let Some(members_count) = read_u32_le(bytes, 8).and_then(u32_to_usize) else { return Ok(None) };
    let Some(bins_count) = read_u32_le(bytes, 12).and_then(u32_to_usize) else { return Ok(None) };
    let Some(&defaults_state) = bytes.get(16) else { return Ok(None) };
    let Some(&root_listed) = bytes.get(17) else { return Ok(None) };
    let Some(defaults_count) = read_u32_le(bytes, 20).and_then(u32_to_usize) else {
        return Ok(None);
    };
    let Some(guards_count) = read_u32_le(bytes, 24).and_then(u32_to_usize) else { return Ok(None) };
    let Some(strings_bytes) = read_u32_le(bytes, 28).and_then(u32_to_usize) else {
        return Ok(None);
    };
    if defaults_state > DEFAULTS_INVALID || root_listed > 1 {
        return Ok(None);
    }
    if needs_defaults && defaults_state == DEFAULTS_INVALID {
        return Ok(None);
    }
    let Some(root_listing_id) = bytes.get(32..64) else { return Ok(None) };

    let start_off = PKG_INDEX_HEADER;
    let Some(strings_off) = start_off.checked_add(start_len) else { return Ok(None) };
    let Some(members_off) = strings_off.checked_add(strings_bytes) else { return Ok(None) };
    let Some(bins_off) =
        members_count.checked_mul(PKG_INDEX_MEMBER_ROW).and_then(|n| members_off.checked_add(n))
    else {
        return Ok(None);
    };
    let Some(defaults_off) =
        bins_count.checked_mul(PKG_INDEX_BIN_ROW).and_then(|n| bins_off.checked_add(n))
    else {
        return Ok(None);
    };
    let Some(guards_off) = defaults_count.checked_mul(4).and_then(|n| defaults_off.checked_add(n))
    else {
        return Ok(None);
    };
    let Some(total_end) =
        guards_count.checked_mul(PKG_INDEX_GUARD_ROW).and_then(|n| guards_off.checked_add(n))
    else {
        return Ok(None);
    };
    if bytes.len() != total_end {
        return Ok(None);
    }
    let Some(start_slice) = bytes.get(start_off..strings_off) else { return Ok(None) };
    let Ok(recorded_start) = core::str::from_utf8(start_slice) else { return Ok(None) };
    if recorded_start != start {
        return Ok(None);
    }
    let Some(strings_slice) = bytes.get(strings_off..members_off) else { return Ok(None) };
    let Ok(strings) = core::str::from_utf8(strings_slice) else { return Ok(None) };

    // Validate root directory listing if `Layout` listed `""`.
    if root_listed == 1 {
        let listing = crate::sweep::list_dir(root, "")?;
        let (_, id) =
            crate::sweep::listing_id(listing.as_ref().map(crate::sweep::Listing::entries));
        if id.0.as_slice() != root_listing_id {
            return Ok(None);
        }
    }

    // Parse & pre-check every guard row (strictly sorted by path bytes, settled stamps).
    let mut guards: Vec<GuardRow> = Vec::with_capacity(guards_count);
    let mut guard_paths: Vec<&str> = Vec::with_capacity(guards_count);
    let mut prev_path: Option<&[u8]> = None;
    for i in 0..guards_count {
        let at = guards_off + i * PKG_INDEX_GUARD_ROW;
        let Some(&kind) = bytes.get(at) else { return Ok(None) };
        if kind > GUARD_ABSENT_DIR {
            return Ok(None);
        }
        let Some(path_off) = read_u32_le(bytes, at + 4) else { return Ok(None) };
        let Some(path_len) = read_u32_le(bytes, at + 8) else { return Ok(None) };
        let Some(path_str) = slice_str(strings, path_off, path_len) else { return Ok(None) };
        if let Some(prev) = prev_path {
            if prev >= path_str.as_bytes() {
                return Ok(None);
            }
        }
        prev_path = Some(path_str.as_bytes());
        let Some(stamp) = read_stamp(bytes, at + 12) else { return Ok(None) };
        if matches!(kind, GUARD_PRESENT_FILE | GUARD_PRESENT_DIR)
            && (stamp.ino == 0 || !stamp.settled(stamps.swept_at_ns(), stamps.granularity_ns()))
        {
            return Ok(None);
        }
        if blaze_tool_rt::checkout::checked_path(path_str).is_err() {
            return Ok(None);
        }
        {
            guards.push(GuardRow { kind, stamp });
        }
        {
            guard_paths.push(path_str);
        }
    }

    for (&path, &guard) in guard_paths.iter().zip(guards.iter()) {
        let Ok(look) = crate::sweep::stat_checkout_entry(root, path) else { return Ok(None) };
        let valid = match guard.kind {
            GUARD_PRESENT_FILE | GUARD_PRESENT_DIR => look.is_some_and(|look| {
                look.dir == (guard.kind == GUARD_PRESENT_DIR)
                    && look.stamp == Some(guard.stamp)
                    && guard.stamp.settled(stamps.swept_at_ns(), stamps.granularity_ns())
            }),
            GUARD_ABSENT_FILE | GUARD_ABSENT_DIR => look.is_none(),
            _ => false,
        };
        if !valid {
            return Ok(None);
        }
    }

    let mut all_bins = Vec::with_capacity(bins_count);
    for i in 0..bins_count {
        let at = bins_off + i * PKG_INDEX_BIN_ROW;
        let Some(name_off) = read_u32_le(bytes, at) else { return Ok(None) };
        let Some(name_len) = read_u32_le(bytes, at + 4) else { return Ok(None) };
        let Some(root_off) = read_u32_le(bytes, at + 8) else { return Ok(None) };
        let Some(root_len) = read_u32_le(bytes, at + 12) else { return Ok(None) };
        let Some(name) = slice_str(strings, name_off, name_len) else { return Ok(None) };
        let Some(root_str) = slice_str(strings, root_off, root_len) else { return Ok(None) };
        all_bins.push(IndexedBin { name, root: root_str });
    }
    let mut members = Vec::with_capacity(members_count);
    for i in 0..members_count {
        let at = members_off + i * PKG_INDEX_MEMBER_ROW;
        let Some(name_off) = read_u32_le(bytes, at) else { return Ok(None) };
        let Some(name_len) = read_u32_le(bytes, at + 4) else { return Ok(None) };
        let Some(dir_off) = read_u32_le(bytes, at + 8) else { return Ok(None) };
        let Some(dir_len) = read_u32_le(bytes, at + 12) else { return Ok(None) };
        let Some(manifest_off) = read_u32_le(bytes, at + 16) else { return Ok(None) };
        let Some(manifest_len) = read_u32_le(bytes, at + 20) else { return Ok(None) };
        let Some(edition_off) = read_u32_le(bytes, at + 24) else { return Ok(None) };
        let Some(edition_len) = read_u32_le(bytes, at + 28) else { return Ok(None) };
        let Some(bins_start) = read_u32_le(bytes, at + 32).and_then(u32_to_usize) else {
            return Ok(None);
        };
        let Some(bins_word) = read_u32_le(bytes, at + 36) else { return Ok(None) };
        let is_root = (bins_word & MEMBER_IS_ROOT_BIT) != 0;
        let Some(bcount) = u32_to_usize(bins_word & !MEMBER_IS_ROOT_BIT) else { return Ok(None) };
        let Some(bins_end) = bins_start.checked_add(bcount) else { return Ok(None) };
        let Some(member_bins) = all_bins.get(bins_start..bins_end) else { return Ok(None) };
        let Some(name) = slice_str(strings, name_off, name_len) else { return Ok(None) };
        let Some(dir) = slice_str(strings, dir_off, dir_len) else { return Ok(None) };
        let Some(manifest) = slice_str(strings, manifest_off, manifest_len) else {
            return Ok(None);
        };
        let Some(edition) = slice_str(strings, edition_off, edition_len) else { return Ok(None) };
        members.push(IndexedMember { name, dir, manifest, edition, is_root, bins: member_bins });
    }

    let defaults = match defaults_state {
        DEFAULTS_ABSENT => IndexedDefaults::Absent,
        DEFAULTS_EMPTY => IndexedDefaults::Empty,
        DEFAULTS_LISTED => {
            let mut indices: Vec<u32> = Vec::with_capacity(defaults_count);
            for i in 0..defaults_count {
                let Some(idx) = read_u32_le(bytes, defaults_off + i * 4) else { return Ok(None) };
                let Some(idx_usize) = u32_to_usize(idx) else { return Ok(None) };
                if idx_usize >= members_count {
                    return Ok(None);
                }
                indices.push(idx);
            }
            IndexedDefaults::Listed(indices)
        }
        _ => IndexedDefaults::Invalid(None),
    };

    #[cfg(test)]
    PKG_INDEX_HITS.with(|c| c.set(c.get().saturating_add(1)));

    select(WorkspaceSnapshot { members, defaults }).map(Some)
}

struct RecordedLayout {
    guards: Vec<(u8, String)>,
    root_listed: bool,
    root_listing_id: [u8; 32],
}

fn push_interned(strings: &mut CapVec<u8>, text: &str) -> Option<(u32, u32)> {
    let off = usize_to_u32(strings.len())?;
    let len = usize_to_u32(text.len())?;
    strings.extend_from_slice(text.as_bytes());
    Some((off, len))
}

/// Persists a `BPI1` workspace package index record after stamping all recorded guard paths in one
/// stat pass across the recorded guard paths.
fn write_workspace_index(
    root: &Path,
    start: &str,
    stamps: &FromMeta,
    snapshot: &WorkspaceSnapshot<'_>,
    recorded: &mut RecordedLayout,
) -> Result<(), CliError> {
    // Deduplicate guards by path (keeping the last observation per path) and sort strictly by path bytes.
    recorded.guards.reverse();
    recorded.guards.sort_by(|a, b| a.1.as_bytes().cmp(b.1.as_bytes()));
    recorded.guards.dedup_by(|a, b| a.1 == b.1);

    if recorded.guards.iter().any(|(_, path)| blaze_tool_rt::checkout::checked_path(path).is_err())
    {
        return Ok(());
    }

    let zero_stamp = Stamp { len: 0, mtime_ns: 0, ctime_ns: 0, ino: 0, dev: 0 };
    let mut guard_stamps = Vec::with_capacity(recorded.guards.len());
    for (kind, path) in &recorded.guards {
        let kind = *kind;
        let Ok(look) = crate::sweep::stat_checkout_entry(root, path) else { return Ok(()) };
        let stamp = look
            .and_then(|look| {
                (matches!(kind, GUARD_PRESENT_FILE | GUARD_PRESENT_DIR)
                    && look.dir == (kind == GUARD_PRESENT_DIR))
                    .then_some(look.stamp)
                    .flatten()
            })
            .filter(|stamp| {
                stamp.ino != 0 && stamp.settled(stamps.swept_at_ns(), stamps.granularity_ns())
            })
            .unwrap_or(zero_stamp);
        {
            guard_stamps.push(stamp);
        }
    }

    let mut strings = Vec::new();
    let mut member_rows = { CapVec::with_capacity(snapshot.members.len() * PKG_INDEX_MEMBER_ROW) };
    let total_bins: usize = snapshot.members.iter().map(|m| m.bins.len()).sum();
    let mut bin_rows = { CapVec::with_capacity(total_bins * PKG_INDEX_BIN_ROW) };
    let mut bin_cursor: u32 = 0;

    for member in snapshot.members.iter() {
        let Some((name_off, name_len)) = ({ push_interned(&mut strings, member.name) }) else {
            return Ok(());
        };
        let Some((dir_off, dir_len)) = ({ push_interned(&mut strings, member.dir) }) else {
            return Ok(());
        };
        let Some((manifest_off, manifest_len)) = ({ push_interned(&mut strings, member.manifest) })
        else {
            return Ok(());
        };
        let Some((edition_off, edition_len)) = ({ push_interned(&mut strings, member.edition) })
        else {
            return Ok(());
        };
        let bins_start = bin_cursor;
        let Ok(bcount) = u32::try_from(member.bins.len()) else { return Ok(()) };
        if bcount >= MEMBER_IS_ROOT_BIT {
            return Ok(());
        }
        let Some(next_cursor) = bin_cursor.checked_add(bcount) else { return Ok(()) };
        bin_cursor = next_cursor;
        let bins_word = bcount | if member.is_root { MEMBER_IS_ROOT_BIT } else { 0 };
        for word in [
            name_off,
            name_len,
            dir_off,
            dir_len,
            manifest_off,
            manifest_len,
            edition_off,
            edition_len,
            bins_start,
            bins_word,
        ] {
            member_rows.extend_from_slice(&word.to_le_bytes());
        }
        for bin in member.bins.iter() {
            let Some((bname_off, bname_len)) = ({ push_interned(&mut strings, bin.name) }) else {
                return Ok(());
            };
            let Some((broot_off, broot_len)) = ({ push_interned(&mut strings, bin.root) }) else {
                return Ok(());
            };
            for word in [bname_off, bname_len, broot_off, broot_len] {
                bin_rows.extend_from_slice(&word.to_le_bytes());
            }
        }
    }

    let (defaults_state, defaults_slice): (u8, &[u32]) = match &snapshot.defaults {
        IndexedDefaults::Absent => (DEFAULTS_ABSENT, &[]),
        IndexedDefaults::Empty => (DEFAULTS_EMPTY, &[]),
        IndexedDefaults::Listed(indices) => (DEFAULTS_LISTED, indices),
        IndexedDefaults::Invalid(_) => (DEFAULTS_INVALID, &[]),
    };

    let mut guard_rows = { CapVec::with_capacity(recorded.guards.len() * PKG_INDEX_GUARD_ROW) };
    for ((kind, path_str), &stamp) in recorded.guards.iter().zip(&guard_stamps) {
        let Some((path_off, path_len)) = ({ push_interned(&mut strings, path_str) }) else {
            return Ok(());
        };
        guard_rows.extend_from_slice(&[*kind, 0, 0, 0]);
        guard_rows.extend_from_slice(&path_off.to_le_bytes());
        guard_rows.extend_from_slice(&path_len.to_le_bytes());
        push_stamp(&mut guard_rows, stamp);
    }

    let Ok(start_len) = u32::try_from(start.len()) else { return Ok(()) };
    let Ok(members_count) = u32::try_from(snapshot.members.len()) else { return Ok(()) };
    let Ok(bins_count) = u32::try_from(total_bins) else { return Ok(()) };
    let Ok(defaults_count) = u32::try_from(defaults_slice.len()) else { return Ok(()) };
    let Ok(guards_count) = u32::try_from(recorded.guards.len()) else { return Ok(()) };
    let Ok(strings_bytes) = u32::try_from(strings.len()) else { return Ok(()) };

    let total_bytes = PKG_INDEX_HEADER
        + start.len()
        + strings.len()
        + member_rows.len()
        + bin_rows.len()
        + defaults_slice.len() * 4
        + guard_rows.len();
    let mut out = { CapVec::with_capacity(total_bytes) };
    out.extend_from_slice(PKG_INDEX_MAGIC);
    out.extend_from_slice(&start_len.to_le_bytes());
    out.extend_from_slice(&members_count.to_le_bytes());
    out.extend_from_slice(&bins_count.to_le_bytes());
    out.extend_from_slice(&[defaults_state, u8::from(recorded.root_listed), 0, 0]);
    out.extend_from_slice(&defaults_count.to_le_bytes());
    out.extend_from_slice(&guards_count.to_le_bytes());
    out.extend_from_slice(&strings_bytes.to_le_bytes());
    out.extend_from_slice(&recorded.root_listing_id);
    out.extend_from_slice(start.as_bytes());
    out.extend_from_slice(strings.as_slice());
    out.extend_from_slice(member_rows.as_slice());
    out.extend_from_slice(bin_rows.as_slice());
    for &m_idx in defaults_slice.iter() {
        out.extend_from_slice(&m_idx.to_le_bytes());
    }
    out.extend_from_slice(guard_rows.as_slice());

    crate::print::ensure_checkout_ignore(root)?;
    let index_path = pkg_index_path(start)?;
    let full_path = root.join(index_path);
    let parent =
        full_path.parent().ok_or(CliError::Text { what: "package index has no parent" })?;
    match std::fs::create_dir(parent) {
        Ok(()) => {}
        Err(error)
            if error.kind() == ErrorKind::AlreadyExists
                && std::fs::symlink_metadata(parent)
                    .map_err(CliError::Fs)?
                    .file_type()
                    .is_dir() => {}
        Err(error) => return Err(CliError::Fs(error)),
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(CliError::Fs)?;
    use std::io::Write as _;
    temp.write_all(out.as_slice()).map_err(CliError::Fs)?;
    temp.persist(full_path).map_err(|e| CliError::Fs(e.error))?;
    Ok(())
}

/// Loads the stat-validated workspace package index record when warm, or runs `Layout` once,
/// captures all manifest/directory guards, and publishes the updated `BPI1` record.
fn with_workspace<T>(
    root: &Path,
    start: &str,
    needs_defaults: bool,
    select: impl Fn(WorkspaceSnapshot<'_>) -> Result<T, CliError>,
) -> Result<T, CliError> {
    // A PACK checkout's disk anchor only holds metadata. Its file stamps cannot
    // validate a BPI1 selection against the active in-memory manifests.
    let stamps =
        if crate::source_tree::active_source_tree().is_some_and(|tree| !tree.has_disk_backing()) {
            None
        } else {
            Some(FromMeta::now())
        };
    if let Some(stamps) = &stamps {
        if let Some(hit) = try_load_workspace_index(root, start, stamps, needs_defaults, &select)? {
            return Ok(hit);
        }
    }
    #[cfg(test)]
    PKG_INDEX_MISSES.with(|c| c.set(c.get().saturating_add(1)));

    let mut recorded =
        RecordedLayout { guards: Vec::new(), root_listed: false, root_listing_id: [0u8; 32] };
    let guards = stamps.as_ref().map(|_| &mut recorded);
    with_layout_inner(root, start, guards, |units, root_text, recorded| {
        let raw_members = units.members.as_slice();
        usize_to_u32(raw_members.len()).ok_or_else(|| CliError::Text {
            what: "too many workspace members for the package index",
        })?;
        let sidecars: Vec<_> = raw_members
            .iter()
            .map(|member| {
                let edition = member.edition.syntax.to_string();
                let bins: Vec<_> = member
                    .bins
                    .iter()
                    .map(|bin| IndexedBin { name: bin.name.as_str(), root: bin.root.as_str() })
                    .collect();
                (edition, bins)
            })
            .collect();
        let mut members = Vec::with_capacity(raw_members.len());
        for (member, (edition, bins)) in raw_members.iter().zip(&sidecars) {
            let manifest = u32_to_usize(member.manifest.0)
                .and_then(|at| units.manifests.get(at))
                .ok_or_else(|| CliError::Text {
                what: "the layout names a manifest it did not read (run_package.rs)",
            })?;
            members.push(IndexedMember {
                name: member.name.as_str(),
                dir: member.dir.as_str(),
                manifest: manifest.as_str(),
                edition,
                is_root: member.manifest == units.root,
                bins,
            });
        }
        let mut default_indices: Vec<u32> = Vec::new();
        let defaults = match for_defaults(root_dir_of(units), root_text, raw_members, |idx| {
            default_indices.push(idx)
        }) {
            Ok(DefaultPaths::Absent) => IndexedDefaults::Absent,
            Ok(DefaultPaths::Empty) => IndexedDefaults::Empty,
            Ok(DefaultPaths::Listed) => IndexedDefaults::Listed(default_indices),
            Err(err) => IndexedDefaults::Invalid(Some(err)),
        };
        let snapshot = WorkspaceSnapshot { members, defaults };
        if let (Some(stamps), Some(recorded)) = (&stamps, recorded) {
            write_workspace_index(root, start, stamps, &snapshot, recorded)?;
        }
        select(snapshot)
    })
}

/// The layout of the workspace of the package in `start` (beneath `root`; `""` for `root`
/// itself), then `select` over it and the root manifest's text.
fn with_layout<T>(
    root: &Path,
    start: &str,
    select: impl FnOnce(&Units, &str) -> Result<T, CliError>,
) -> Result<T, CliError> {
    with_layout_inner(root, start, None, |units, text, _| select(units, text))
}

fn with_layout_inner<T>(
    root: &Path,
    start: &str,
    mut recorded: Option<&mut RecordedLayout>,
    select: impl FnOnce(&Units, &str, Option<&mut RecordedLayout>) -> Result<T, CliError>,
) -> Result<T, CliError> {
    let refused = |why: &dyn core::fmt::Display| CliError::Program(crate::ManifestRefused::of(why));
    // Each manifest read (path, text), for the root's `default-members`.
    let mut read: Vec<(String, String)> = Vec::new();
    let mut layout = Layout::new(start).map_err(|e| refused(&e))?;
    for _ in 0..MOST_PASSES {
        let needs = match layout.pass().map_err(|e| refused(&e))? {
            Pass::Need(needs) => needs,
            Pass::Done(units) => {
                let root_path = units.manifests.get(units.root.0 as usize).ok_or_else(|| {
                    CliError::Text { what: "the layout names no root manifest (run_package.rs)" }
                })?;
                let (_, text) = read.iter().find(|(path, _)| path == root_path.as_str())
                    .ok_or_else(|| CliError::Text { what: "the root manifest is absent from the layout's reads (run_package.rs)" })?;
                return select(&units, text, recorded);
            }
        };
        for need in needs.iter() {
            match need {
                Need::Manifest(path) => {
                    let mut bytes = std::vec::Vec::new();
                    let text =
                        match crate::sweep::read_checkout_file(root, path.as_str(), &mut bytes) {
                            Ok(_) => {
                                Some(String::from_utf8(bytes).map_err(|_| CliError::Text {
                                    what: "a manifest is not UTF-8",
                                })?)
                            }
                            Err(crate::work::Unread::Fs(error))
                                if error.kind() == ErrorKind::NotFound =>
                            {
                                None
                            }
                            Err(error) => return Err(error.into()),
                        };
                    if let Some(rec) = recorded.as_deref_mut() {
                        let kind =
                            if text.is_some() { GUARD_PRESENT_FILE } else { GUARD_ABSENT_FILE };
                        rec.guards.push((kind, path.as_str().to_owned()));
                    }
                    layout.manifest(path.as_str(), text.as_deref()).map_err(|e| refused(&e))?;
                    if let Some(text) = text {
                        read.push((path.as_str().to_owned(), text));
                    }
                }
                Need::Listing(dir) => {
                    // Direct entries of `dir` (one level, same filter as `units::lay`), never
                    // `Dir::list` (which walks recursively and can truncate or emit nested paths).
                    let listing = crate::sweep::list_dir(root, dir.as_str())?;
                    if let Some(rec) = recorded.as_deref_mut() {
                        if dir.as_str().is_empty() {
                            rec.root_listed = true;
                            rec.root_listing_id = crate::sweep::listing_id(
                                listing.as_ref().map(crate::sweep::Listing::entries),
                            )
                            .1
                            .0;
                        } else {
                            let kind = if listing.is_some() {
                                GUARD_PRESENT_DIR
                            } else {
                                GUARD_ABSENT_DIR
                            };
                            rec.guards.push((kind, dir.as_str().to_owned()));
                        }
                    }
                    let entries: Option<Vec<Entry<'_>>> = listing.as_ref().map(|listing| {
                        let mut entries = Vec::with_capacity(listing.len());
                        {
                            entries.extend(
                                listing.entries().map(|(name, is_dir)| Entry { name, is_dir }),
                            );
                        }
                        entries
                    });
                    layout.listing(dir.as_str(), entries.as_ref().map(|rows| rows.as_slice()));
                }
            }
        }
    }
    Err(CliError::Text {
        what: "the workspace's layout asked for more than 64 passes (run_package.rs)",
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        Checkout, CliError, FastTestSelection, MANIFEST, Name, Owneds, PKG_INDEX_DEFAULT,
        PickError, Program, Select, WidenedAnchor, fast_test_selection, locate_at, owned, pick,
        pick_with_manifest, pkg_index_counts, pkg_index_path, plan_enclosing_anchor,
        starts_with_workspace_header, test_packages, test_selection, test_selection_with_manifest,
        with_layout,
    };

    /// `result` is refused with an error `is` holds for, which ends there; a panic naming `what`
    /// and showing the outcome otherwise.
    #[track_caller]
    fn refused_as<T>(result: Result<T, CliError>, is: impl FnOnce(&CliError) -> bool, what: &str) {
        match result {
            Err(error) if is(&error) => drop(error),
            Err(error) => panic!("{what}: refused otherwise: {error}"),
            Ok(_) => panic!("{what}: passed"),
        }
    }

    /// `result` is refused, by any error, which ends there; a panic naming `what` otherwise.
    #[track_caller]
    fn refused<T>(result: Result<T, CliError>, what: &str) {
        match result {
            Err(error) => drop(error),
            Ok(_) => panic!("{what}: passed"),
        }
    }

    fn checkout<T>(files: &[(&str, &str)], read: impl FnOnce(&Path) -> T) -> T {
        let dir = tempfile::Builder::new().prefix("pkg-choice-").tempdir_in(".").expect("tempdir");
        let root = dir.path();
        for (path, text) in files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, text.as_bytes()).expect("write");
        }
        read(root)
    }

    /// The choice `select` makes in a simulated checkout of `files` (path, text), its texts
    /// returned by the package picker.
    fn picked(
        files: &[(&str, &str)],
        select: Select<'_>,
    ) -> Result<(std::string::String, std::string::String, std::string::String), PickError> {
        checkout(files, |root| match pick(root, select) {
            Ok(program) => {
                Ok((program.package.into(), program.manifest.into(), program.root.into()))
            }
            Err(CliError::RunPackage(why)) => Err(why),
            Err(other) => panic!("a refusal that is not the choice's: {other}"),
        })
    }

    fn package(name: &str) -> std::string::String {
        std::format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n")
    }

    #[test]
    fn remote_pick_reads_virtual_manifest_and_bin_without_disk_index() {
        checkout(&[], |root| {
            let tree = std::sync::Arc::new(crate::source_tree::SourceTree::new_virtual());
            let manifest =
                package("ripgrep") + "\n[[bin]]\nname = \"rg\"\npath = \"crates/core/main.rs\"\n";
            tree.apply_workspace_edit(MANIFEST, manifest.as_bytes(), None).expect("manifest");
            tree.apply_workspace_edit("crates/core/main.rs", b"fn main() {}", None)
                .expect("binary");
            let _guard = crate::source_tree::ActiveSourceTreeGuard::enter(Some(tree.clone()));
            for bin in [None, Some("rg")] {
                let program = pick(root, Select { bin, ..Select::NONE }).expect("virtual pick");
                let program = program.view();
                assert_eq!(
                    (program.package, program.bin, program.root),
                    ("ripgrep", "rg", "crates/core/main.rs")
                );
            }
            assert_eq!(tree.stats_snapshot().disk_fallbacks, 0);
            assert!(!root.join(pkg_index_path("").expect("path")).exists());
        });
    }

    fn strings(items: &[&str]) -> Owneds {
        items.iter().map(|item| owned(item)).collect()
    }

    fn triple(
        package: &str,
        manifest: &str,
        root: &str,
    ) -> (std::string::String, std::string::String, std::string::String) {
        (package.into(), manifest.into(), root.into())
    }

    /// A virtual root over `app` and `tool` (each a binary) and `lib` (a library), with the
    /// root's text `root`.
    fn virtual_three(root: &str, test: impl FnOnce(&[(&str, &str)])) {
        let (app, tool, lib) = (package("app"), package("tool"), package("lib"));
        let files = [
            ("Cargo.toml", root),
            ("app/Cargo.toml", app.as_str()),
            ("app/src/main.rs", "fn main() {}"),
            ("tool/Cargo.toml", tool.as_str()),
            ("tool/src/main.rs", "fn main() {}"),
            ("lib/Cargo.toml", lib.as_str()),
            ("lib/src/lib.rs", ""),
        ];
        test(&files);
    }

    const THREE: &str = "[workspace]\nmembers = [\"app\", \"tool\", \"lib\"]\n";

    #[test]
    fn test_selection_honors_workspace_defaults_before_the_root_package() {
        let project = std::format!("{}\n{THREE}", package("here"));
        let explicit =
            std::format!("{project}default-members = [\"./tool/\", \"lib\", \"tool\"]\n");
        let empty = std::format!("{project}default-members = []\n");
        for (manifest, expected) in [
            (THREE, &["app", "lib", "tool"][..]),
            (project.as_str(), &["here"][..]),
            (explicit.as_str(), &["lib", "tool"][..]),
            (empty.as_str(), &[][..]),
        ] {
            virtual_three(manifest, |files| {
                let mut files = files.to_vec();
                files.push(("src/main.rs", "fn main() {}"));
                checkout(&files, |root| {
                    let defaults =
                        test_packages(root, Select::NONE).expect("test's default packages");
                    assert_eq!(defaults, expected);
                    let explicit = test_packages(root, asked(&["tool", "app", "tool"]))
                        .expect("the named packages");
                    assert_eq!(explicit, ["app", "tool"]);
                    refused_as(
                        test_packages(root, asked(&["absent", "app"])),
                        |e| matches!(e, CliError::RunPackage(PickError::NoSuchPackage { .. })),
                        "an absent `-p` is refused by name",
                    );
                });
            });
        }
    }

    /// The checkout's root is a package with `src/main.rs`: it is the program, with no flag.
    #[test]
    fn the_root_package_is_the_program() {
        let hello = package("hello");
        let files = [("Cargo.toml", hello.as_str()), ("src/main.rs", "fn main() {}")];
        assert_eq!(picked(&files, Select::NONE), Ok(triple("hello", "Cargo.toml", "src/main.rs")));
        let lib = [("Cargo.toml", hello.as_str()), ("src/lib.rs", "")];
        assert_eq!(
            picked(&lib, Select::NONE),
            Err(PickError::NoBinary { package: owned("hello") })
        );
    }

    /// Under a virtual root `-p` names the member; a name no member has is refused with the
    /// members' names.
    #[test]
    fn a_virtual_root_runs_the_package_p_names() {
        virtual_three(THREE, |files| {
            assert_eq!(
                picked(files, Select { package: Some("tool"), ..Select::NONE }),
                Ok(triple("tool", "tool/Cargo.toml", "tool/src/main.rs"))
            );
            assert_eq!(
                picked(files, Select { package: Some("lib"), ..Select::NONE }),
                Err(PickError::NoBinary { package: owned("lib") })
            );
            assert_eq!(
                picked(files, Select { package: Some("nope"), ..Select::NONE }),
                Err(PickError::NoSuchPackage {
                    asked: owned("nope"),
                    packages: strings(&["app", "tool", "lib"])
                })
            );
        });
    }

    /// A virtual root whose `default-members` names one package with a binary (and a library):
    /// that package, with no flag. One that names no member is refused by its path.
    #[test]
    fn a_virtual_root_runs_its_one_default_member() {
        virtual_three(
            "[workspace]\nmembers = [\"app\", \"tool\", \"lib\"]\ndefault-members = [\"./tool/\", \"lib\"]\n",
            |files| {
                assert_eq!(
                    picked(files, Select::NONE),
                    Ok(triple("tool", "tool/Cargo.toml", "tool/src/main.rs"))
                );
            },
        );
        virtual_three(
            "[workspace]\nmembers = [\"app\", \"tool\", \"lib\"]\ndefault-members = [\"gone\"]\n",
            |files| {
                assert_eq!(
                    picked(files, Select::NONE),
                    Err(PickError::DefaultNotMember { path: owned("gone") })
                );
            },
        );
    }

    /// A virtual root with two packages that have a binary and neither flag nor default member:
    /// the refusal names both, and says how to choose.
    #[test]
    fn a_virtual_root_with_two_programs_says_which() {
        virtual_three(THREE, |files| {
            let refused = picked(files, Select::NONE);
            assert_eq!(
                refused,
                Err(PickError::WhichPackage { packages: strings(&["app", "tool"]) })
            );
            let words = refused.err().map(|why| why.to_string()).unwrap_or_default();
            assert!(
                words.contains("say which: `blaze run -p <name>`")
                    && words.contains("`app`, `tool`"),
                "{words}"
            );
        });
        // Default members that name both are no choice either.
        virtual_three(
            "[workspace]\nmembers = [\"app\", \"tool\", \"lib\"]\ndefault-members = [\"app\", \"tool\"]\n",
            |files| {
                assert_eq!(
                    picked(files, Select::NONE),
                    Err(PickError::WhichPackage { packages: strings(&["app", "tool"]) })
                );
            },
        );
        // One package with a binary in the whole workspace is the program.
        let (app, lib) = (package("app"), package("lib"));
        let one = [
            ("Cargo.toml", "[workspace]\nmembers = [\"app\", \"lib\"]\n"),
            ("app/Cargo.toml", app.as_str()),
            ("app/src/main.rs", "fn main() {}"),
            ("lib/Cargo.toml", lib.as_str()),
            ("lib/src/lib.rs", ""),
        ];
        assert_eq!(
            picked(&one, Select::NONE),
            Ok(triple("app", "app/Cargo.toml", "app/src/main.rs"))
        );
    }

    /// `--bin` picks among a package's binaries; with none named, several are refused by name;
    /// with no `-p` it finds the one member holding a binary of that name.
    #[test]
    fn bin_picks_among_a_packages_binaries() {
        let two = std::format!(
            "{}\n[[bin]]\nname = \"extra\"\npath = \"src/extra.rs\"\n",
            package("two")
        );
        let files = [
            ("Cargo.toml", two.as_str()),
            ("src/main.rs", "fn main() {}"),
            ("src/extra.rs", "fn main() {}"),
        ];
        assert_eq!(
            picked(&files, Select { bin: Some("extra"), ..Select::NONE }),
            Ok(triple("two", "Cargo.toml", "src/extra.rs"))
        );
        assert_eq!(
            picked(&files, Select { package: Some("two"), bin: Some("two"), ..Select::NONE }),
            Ok(triple("two", "Cargo.toml", "src/main.rs"))
        );
        let Err(PickError::WhichBin { package, bins }) = picked(&files, Select::NONE) else {
            panic!("two binaries and no `--bin`")
        };
        assert_eq!((package, bins.len()), (owned("two"), 2));
        assert!(matches!(
            picked(&files, Select { package: Some("two"), bin: Some("nope"), ..Select::NONE }),
            Err(PickError::NoSuchBin { package: Some(_), .. })
        ));
        virtual_three(THREE, |files| {
            assert_eq!(
                picked(files, Select { bin: Some("app"), ..Select::NONE }),
                Ok(triple("app", "app/Cargo.toml", "app/src/main.rs"))
            );
            assert!(matches!(
                picked(files, Select { bin: Some("nope"), ..Select::NONE }),
                Err(PickError::NoSuchBin { package: None, .. })
            ));
        });
    }

    /// The program's own files are under its crate root's folder.
    #[test]
    fn the_programs_sources_are_its_roots_folder() {
        let program = Program {
            package: "tempo",
            bin: "tempo",
            manifest: "bin/tempo/Cargo.toml",
            root: "bin/tempo/src/main.rs",
            edition: "2024",
        };
        assert_eq!(
            (program.sources(), program.units()),
            ("bin/tempo/src/", Name::manifest(b"bin/tempo/Cargo.toml"))
        );
    }

    /// The selection of the `-p`s `packages`, at the root.
    fn asked<'a>(packages: &'a [&'a str]) -> Select<'a> {
        Select { test_packages: packages, ..Select::NONE }
    }

    /// A native start folder holding `files`, with the folders `above` it, read by `read`.
    struct Above {
        toward: std::sync::Arc<str>,
        files: std::vec::Vec<(blaze_core::FileName, std::vec::Vec<u8>)>,
    }

    fn started<T>(
        files: &[(&str, &str)],
        above: std::vec::Vec<Above>,
        read: impl FnOnce(&Path, &Path) -> T,
    ) -> T {
        let sandbox =
            tempfile::Builder::new().prefix("pkg-start-").tempdir_in(".").expect("tempdir");
        for (idx, ancestor) in above.iter().enumerate() {
            let mut dir = sandbox.path().to_path_buf();
            for farther in above[idx + 1..].iter().rev() {
                dir.push(farther.toward.as_ref());
            }
            for (path, bytes) in &ancestor.files {
                let full = dir.join(path.as_str());
                std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
                std::fs::write(full, bytes).expect("write ancestor");
            }
        }
        let mut root = sandbox.path().to_path_buf();
        if above.is_empty() {
            root.push("case");
        } else {
            for ancestor in above.iter().rev() {
                root.push(ancestor.toward.as_ref());
            }
        }
        std::fs::create_dir_all(&root).expect("start folder");
        for (path, text) in files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, text.as_bytes()).expect("write");
        }
        read(&root, sandbox.path())
    }

    /// One folder above the start folder, holding a `Cargo.toml` of `manifest`; the start
    /// folder is `toward` in it.
    fn above_with(toward: &str, manifest: &str) -> std::vec::Vec<Above> {
        let name = blaze_core::FileName::new("Cargo.toml").expect("a name");
        std::vec![Above {
            toward: toward.into(),
            files: std::vec![(name, manifest.as_bytes().to_vec())]
        }]
    }

    /// A member's manifest that inherits its edition from the root.
    fn inheriting(name: &str) -> std::string::String {
        std::format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition.workspace = true\n"
        )
    }

    const TWO: &str =
        "[workspace]\nmembers = [\"a\", \"b\"]\n\n[workspace.package]\nedition = \"2021\"\n";

    /// A virtual root over `a` (a binary) and `b` (a library), both with `edition.workspace =
    /// true`, the root's `[workspace.package]` giving 2021.
    fn two_members() -> std::vec::Vec<(&'static str, std::string::String)> {
        std::vec![
            ("Cargo.toml", TWO.into()),
            ("a/Cargo.toml", inheriting("a")),
            ("a/src/main.rs", "fn main() {}".into()),
            ("b/Cargo.toml", inheriting("b")),
            ("b/src/lib.rs", std::string::String::new()),
        ]
    }

    fn as_files<'a>(
        files: &'a [(&'static str, std::string::String)],
    ) -> std::vec::Vec<(&'static str, &'a str)> {
        files.iter().map(|(path, text)| (*path, text.as_str())).collect()
    }

    /// Run.md R3's first test: `test` given a member's folder of a two-member workspace whose
    /// members write `edition.workspace = true` walks up to the root and reads its
    /// `[workspace.package]`: the root is the checkout, the member its default package, and the
    /// program's edition is the root's 2021. Given the member's `src` (no manifest there), the
    /// nearest manifest is the member's. Control: the member's folder opened as the checkout,
    /// today's way (the layout read from it alone), is the refusal run.md quotes ("the root's
    /// `[workspace]` does not offer it").
    #[test]
    fn a_member_folder_reads_the_roots_workspace_package() {
        let files = two_members();
        started(&as_files(&files), std::vec::Vec::new(), |root, ceiling| {
            for given in ["a", "a/src"] {
                let checkout = Checkout::Under(given.into());
                let located = locate_at(root, Some(ceiling), &checkout, None)
                    .unwrap_or_else(|error| panic!("{given}: {error}"));
                assert_eq!(
                    (located.at.as_str(), located.member.as_str()),
                    ("", "a"),
                    "given {given}"
                );
                let here = Select { member: &located.member, ..Select::NONE };
                let tested =
                    test_packages(&located.root, here).unwrap_or_else(|error| panic!("{error}"));
                assert_eq!(tested, ["a"]);
                let program = pick(&located.root, here).unwrap_or_else(|error| panic!("{error}"));
                let program = program.view();
                assert_eq!(
                    (program.package, program.manifest, program.root, program.edition),
                    ("a", "a/Cargo.toml", "a/src/main.rs", "2021")
                );
            }
            // The start folder is the root: no member, the virtual root's defaults (both).
            let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
            let tested = test_packages(&located.root, Select::NONE)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(tested, ["a", "b"]);
            // Control: the member's folder as the checkout itself.
            let alone = root.join("a");
            match pick(&alone, Select::NONE) {
                Err(CliError::Program(crate::ManifestRefused { why })) => {
                    assert!(why.contains("does not offer it"), "{why}")
                }
                Err(other) => {
                    panic!("the member read alone is refused by its layout, not: {other}")
                }
                Ok(program) => panic!("the member read alone was chosen: {program:?}"),
            }
        });
    }

    /// A start folder whose manifest has `[workspace]` is its own root, found from that one
    /// manifest: the answer is the layout's (the oracle: `with_layout`'s root, read whole), for
    /// a virtual root and a root package, and a member's manifest the layout refuses is left to
    /// the layout's later read. CONTROL: a member's folder (no `[workspace]` of its own) still
    /// walks the layout up to the root, and the refused member there still refuses.
    #[test]
    fn a_workspace_root_at_the_start_is_found_from_its_own_manifest() {
        let rooted = std::format!("{}\n{TWO}", package("here"));
        for root in [TWO, rooted.as_str()] {
            let mut files = two_members();
            files[0].1 = root.into();
            started(&as_files(&files), std::vec::Vec::new(), |root, ceiling| {
                let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                    .unwrap_or_else(|error| panic!("{error}"));
                let laid = with_layout(root, "", |units, _| {
                    Ok(units.manifests[usize::try_from(units.root.0).unwrap_or(usize::MAX)]
                        .as_str()
                        == MANIFEST)
                })
                .expect("the layout");
                assert!(laid, "the oracle: the layout's root is the start folder's manifest");
                assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
            });
        }
        // `b`'s manifest is no TOML: the root is still found, and the layout refuses it.
        let mut files = two_members();
        files[3].1 = "[package\n".into();
        started(&as_files(&files), std::vec::Vec::new(), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
            refused(with_layout(root, "", |_, _| Ok(())), "the layout refuses `b`");
            // CONTROL: from `a`, the layout is walked, and it refuses.
            refused(
                locate_at(root, Some(ceiling), &Checkout::Under("a".into()), None),
                "a member's folder reads the layout",
            );
        });
    }

    /// A root beneath the start folder (`blaze test ws/a`): the root's path is `ws`, the member
    /// `a` from it.
    #[test]
    fn a_root_beneath_the_start_folder_is_the_checkout() {
        let files = two_members();
        let placed: std::vec::Vec<(std::string::String, &str)> =
            files.iter().map(|(path, text)| (std::format!("ws/{path}"), text.as_str())).collect();
        let placed: std::vec::Vec<(&str, &str)> =
            placed.iter().map(|(path, text)| (path.as_str(), *text)).collect();
        started(&placed, std::vec::Vec::new(), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Under("ws/b".into()), None)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("ws", "b"));
            let tested =
                test_packages(&located.root, Select { member: &located.member, ..Select::NONE })
                    .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(tested, ["b"]);
        });
    }

    /// `-p a -p b` selects both for `test` (sorted, once), and overrides the member the command
    /// was given; an unknown `-p` is refused naming the candidates; `run` refuses two `-p`.
    #[test]
    fn packages_are_selected_by_every_p() {
        let files = two_members();
        started(&as_files(&files), std::vec::Vec::new(), |root, _| {
            let both = test_packages(root, asked(&["b", "a", "b"]))
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(both, ["a", "b"]);
            let over = test_packages(root, Select { member: "a", ..asked(&["b"]) })
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(over, ["b"]);
            match test_packages(root, asked(&["c"])) {
                Err(CliError::RunPackage(why)) => {
                    assert_eq!(
                        why,
                        PickError::NoSuchPackage {
                            asked: owned("c"),
                            packages: strings(&["a", "b"])
                        }
                    );
                    let words = why.to_string();
                    assert!(words.contains("`-p c`") && words.contains("`a`, `b`"), "{words}");
                }
                other => panic!(
                    "an unknown `-p` is refused by name: {:?}",
                    other.map(|names| names.len())
                ),
            }
            let two = Select { package: Some("b"), ..asked(&["a", "b"]) };
            refused_as(
                pick(root, two),
                |e| matches!(e, CliError::RunPackage(PickError::SeveralPackages { .. })),
                "one program picked from two packages",
            );
            // Multi-package `-p` with `--bin` resolves the unique matching binary across the selected set.
            let multi_bin = Select { bin: Some("a"), ..asked(&["a", "b"]) };
            let picked_bin = pick(root, multi_bin).unwrap_or_else(|error| panic!("{error}"));
            let picked_bin = picked_bin.view();
            assert_eq!((picked_bin.package, picked_bin.bin), ("a", "a"));
            let missing_bin = Select { bin: Some("nope"), ..asked(&["a", "b"]) };
            refused_as(
                pick(root, missing_bin),
                |e| matches!(e, CliError::RunPackage(PickError::NoSuchBin { .. })),
                "missing bin across multi-package selection",
            );
            assert!(
                PickError::EmptySelector { selector: owned("nonexistent-*") }
                    .to_string()
                    .contains("`-p nonexistent-*` matched zero workspace packages"),
            );
            // A member folder no member is at is refused with the members.
            refused_as(
                test_packages(root, Select { member: "c", ..Select::NONE }),
                |e| matches!(e, CliError::RunPackage(PickError::NotAMember { .. })),
                "a member folder no member is at",
            );
        });
    }

    /// `test --bin a` keeps the packages with that binary; one no selected package has is
    /// refused with the binaries there are.
    #[test]
    fn test_bin_keeps_the_packages_with_it() {
        let files = two_members();
        started(&as_files(&files), std::vec::Vec::new(), |root, _| {
            let kept = test_packages(root, Select { bin: Some("a"), ..Select::NONE })
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!(kept, ["a"]);
            match test_packages(root, Select { bin: Some("nope"), ..Select::NONE }) {
                Err(CliError::RunPackage(why)) => assert_eq!(
                    why,
                    PickError::TestBin { asked: owned("nope"), bins: strings(&["a/a"]) }
                ),
                other => {
                    panic!("an unknown `--bin` is refused: {:?}", other.map(|names| names.len()))
                }
            }
        });
    }

    /// Started in a member whose root is above the start folder: the root is found by the
    /// walk above and named, never the member read alone. Control: a root above that excludes
    /// the member is no root of it, and the layout's own refusal stands; with no folder above,
    /// a lone package is its own root.
    #[test]
    fn a_root_above_the_start_folder_is_named() {
        let member = inheriting("a");
        let files = [("Cargo.toml", member.as_str()), ("src/lib.rs", "")];
        let claims = "[workspace]\nmembers = [\"a\"]\n\n[workspace.package]\nedition = \"2021\"\n";
        started(&files, above_with("a", claims), |root, ceiling| {
            match locate_at(root, Some(ceiling), &Checkout::Here, None) {
                Err(CliError::RunPackage(why)) => assert_eq!(
                    why,
                    PickError::RootAboveStart {
                        manifest: owned("../Cargo.toml"),
                        package: owned(".")
                    }
                ),
                Err(other) => panic!("the root above is named, not: {other}"),
                Ok(located) => {
                    panic!("a root above was taken as {:?}", (located.at, located.member))
                }
            }
        });
        let excludes = "[workspace]\nmembers = []\nexclude = [\"a\"]\n";
        started(&files, above_with("a", excludes), |root, ceiling| {
            refused_as(
                locate_at(root, Some(ceiling), &Checkout::Here, None),
                |e| matches!(e, CliError::Program(crate::ManifestRefused { .. })),
                "a member the root above excludes",
            );
        });
        let lone = package("a");
        let files = [("Cargo.toml", lone.as_str()), ("src/main.rs", "fn main() {}")];
        started(&files, std::vec::Vec::new(), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                .unwrap_or_else(|error| panic!("{error}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
        });
        // No manifest anywhere: refused by the start folder.
        started(&[("src/main.rs", "fn main() {}")], std::vec::Vec::new(), |root, ceiling| {
            refused_as(
                locate_at(root, Some(ceiling), &Checkout::Here, None),
                |e| matches!(e, CliError::RunPackage(PickError::NoManifest { .. })),
                "no manifest anywhere",
            );
        });
    }

    /// A standalone single-crate package (at start, from a subdir `src`, or nested in `sub`)
    /// locates directly without walking `Layout`, while preserving exact Cargo workspace rules:
    /// comments mentioning `[workspace]` do not short-circuit parent workspace discovery,
    /// excluded standalone packages without inheritance succeed, excluded packages with
    /// dependency/lints workspace inheritance still refuse via `Layout`, and `package.workspace`
    /// resolves the named root beneath the start folder.
    #[test]
    fn standalone_package_locate_preserves_workspace_discovery_rules() {
        let lone = package("solo");
        let files = [("Cargo.toml", lone.as_str()), ("src/lib.rs", "pub fn f() {}")];
        started(&files, std::vec::Vec::new(), |root, ceiling| {
            let here = locate_at(root, Some(ceiling), &Checkout::Here, None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((here.at.as_str(), here.member.as_str()), ("", ""));
            let from_src = locate_at(root, Some(ceiling), &Checkout::Under("src".into()), None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((from_src.at.as_str(), from_src.member.as_str()), ("", ""));
        });
        // Standalone package nested beneath the start folder with no parent workspace.
        let nested = [("sub/Cargo.toml", lone.as_str()), ("sub/src/lib.rs", "")];
        started(&nested, std::vec::Vec::new(), |root, ceiling| {
            for given in ["sub", "sub/src"] {
                let located = locate_at(root, Some(ceiling), &Checkout::Under(given.into()), None)
                    .unwrap_or_else(|e| panic!("{given}: {e}"));
                assert_eq!(
                    (located.at.as_str(), located.member.as_str()),
                    ("sub", ""),
                    "given {given}"
                );
            }
        });
        // A comment `# [workspace]` must NOT fool the `[workspace]` fast path: parent workspace
        // above the start folder is still discovered.
        let commented = std::format!("# [workspace]\n{lone}");
        let claims = "[workspace]\nmembers = [\"solo\"]\n";
        started(
            &[("Cargo.toml", commented.as_str()), ("src/lib.rs", "")],
            above_with("solo", claims),
            |root, ceiling| match locate_at(root, Some(ceiling), &Checkout::Here, None) {
                Err(CliError::RunPackage(why)) => assert_eq!(
                    why,
                    PickError::RootAboveStart {
                        manifest: owned("../Cargo.toml"),
                        package: owned(".")
                    }
                ),
                Err(other) => panic!("the root above is named, not: {other}"),
                Ok(located) => {
                    panic!("a root above was taken as {:?}", (located.at, located.member))
                }
            },
        );
        // Excluded by parent workspace above: standalone without inheritance succeeds.
        let excludes = "[workspace]\nmembers = []\nexclude = [\"solo\"]\n";
        started(&files, above_with("solo", excludes), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
        });
        // Excluded by parent workspace above, but inherits a dependency: falls through to `Layout`
        // and refuses with `ManifestRefused`.
        let dep_inherit = std::format!("{lone}\n[dependencies]\nfoo = {{ workspace = true }}\n");
        started(
            &[("Cargo.toml", dep_inherit.as_str()), ("src/lib.rs", "")],
            above_with("solo", excludes),
            |root, ceiling| {
                refused_as(
                    locate_at(root, Some(ceiling), &Checkout::Here, None),
                    |e| matches!(e, CliError::Program(crate::ManifestRefused { .. })),
                    "an excluded package that inherits a dependency",
                );
            },
        );
        // Explicit `package.workspace = ".."` beneath start resolves the named workspace root.
        let explicit_ws = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\nworkspace = \"..\"\n";
        let ws_files = [
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("a/Cargo.toml", explicit_ws),
            ("a/src/lib.rs", ""),
        ];
        started(&ws_files, std::vec::Vec::new(), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Under("a".into()), None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((located.at.as_str(), located.member.as_str()), ("", "a"));
        });
    }

    #[test]
    fn fast_test_selection_classifies_root_manifests_without_layout() {
        // 1. Standalone package -> Standalone(name) for default select; NeedsMembers for -p/--bin/member.
        let solo = package("solo");
        checkout(&[("Cargo.toml", solo.as_str())], |root| {
            let f = fast_test_selection(root, Select::NONE).expect("fast solo");
            assert!(matches!(f, FastTestSelection::Standalone(name) if name == "solo"));
            let with_p =
                fast_test_selection(root, Select { test_packages: &["solo"], ..Select::NONE })
                    .expect("with -p");
            assert!(matches!(with_p, FastTestSelection::NeedsMembers));
            let with_bin = fast_test_selection(root, Select { bin: Some("app"), ..Select::NONE })
                .expect("with --bin");
            assert!(matches!(with_bin, FastTestSelection::NeedsMembers));
            let with_member = fast_test_selection(root, Select { member: "sub", ..Select::NONE })
                .expect("with member");
            assert!(matches!(with_member, FastTestSelection::NeedsMembers));
        });

        // 2. Virtual workspace without default-members -> AllWorkspaceMembers; with default-members -> NeedsMembers.
        checkout(&[("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n")], |root| {
            let f = fast_test_selection(root, Select::NONE).expect("fast virtual");
            assert!(matches!(f, FastTestSelection::AllWorkspaceMembers));
        });
        checkout(
            &[(
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/*\"]\ndefault-members = [\"crates/a\"]\n",
            )],
            |root| {
                let f = fast_test_selection(root, Select::NONE).expect("fast virtual defaults");
                assert!(matches!(f, FastTestSelection::NeedsMembers));
            },
        );

        // 3. Root-package workspace (ripgrep shape) -> RootPackage(name).
        let rg_root =
            std::format!("{}\n[workspace]\nmembers = [\"crates/*\"]\n", package("ripgrep"));
        checkout(&[("Cargo.toml", rg_root.as_str())], |root| {
            let f = fast_test_selection(root, Select::NONE).expect("fast ripgrep");
            assert!(matches!(f, FastTestSelection::RootPackage(name) if name == "ripgrep"));
        });
    }

    #[test]
    fn leading_workspace_header_fast_path_and_edge_cases() {
        assert!(starts_with_workspace_header(b"[workspace]\nmembers = []\n"));
        assert!(starts_with_workspace_header(
            b"\xEF\xBB\xBF\n# header comment\n  \t[ workspace ] # root\r\nmembers = []\r\n"
        ));
        assert!(!starts_with_workspace_header(b"# [workspace]\n[package]\nname = \"a\"\n"));
        assert!(!starts_with_workspace_header(b"[package]\nname = \"a\"\n[workspace]\n"));
        assert!(!starts_with_workspace_header(b"[workspaces]\n"));
        assert!(!starts_with_workspace_header(b"[[workspace]]\n"));
        assert!(!starts_with_workspace_header(b"[workspace] trailing\n"));
        assert!(!starts_with_workspace_header(b"[package]\ndesc = \"\"\"\n[workspace]\n\"\"\"\n"));

        // Leading BOM + comments + `[workspace]` locates directly without scanning parent dirs.
        let bom_ws = "\u{FEFF}# leading comment\n\n[ workspace ] # root\nmembers = [\"a\"]\n";
        let files = [
            ("Cargo.toml", bom_ws),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2024\"\n"),
        ];
        started(
            &files,
            above_with("child", "[workspace]\nmembers = [\"child\"]\n"),
            |root, ceiling| {
                let located = locate_at(root, Some(ceiling), &Checkout::Here, None)
                    .unwrap_or_else(|e| panic!("{e}"));
                assert_eq!((located.at.as_str(), located.member.as_str()), ("", ""));
            },
        );
    }

    #[test]
    fn manifest_path_apps_workspace_locates_at_repo_root_and_selects_members() {
        let root_ws = "[workspace]\nmembers = [\"crates/shared\"]\n";
        let shared_toml = package("shared");
        let apps_ws = "\
[workspace]
members = [\"demo\", \"helper\"]
default-members = [\"demo\"]

[workspace.dependencies]
shared = { path = \"../crates/shared\" }
";
        let demo_toml = "\
[package]
name = \"demo\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
shared.workspace = true
";
        let helper_toml = package("helper");
        let files = [
            ("Cargo.toml", root_ws),
            ("crates/shared/Cargo.toml", shared_toml.as_str()),
            ("crates/shared/src/lib.rs", "pub fn shared() {}\n"),
            ("apps/Cargo.toml", apps_ws),
            ("apps/demo/Cargo.toml", demo_toml),
            ("apps/demo/src/main.rs", "fn main() {}\n"),
            ("apps/helper/Cargo.toml", helper_toml.as_str()),
            ("apps/helper/src/lib.rs", ""),
        ];
        started(&files, std::vec::Vec::new(), |root, ceiling| {
            let located = locate_at(root, Some(ceiling), &Checkout::Here, Some("apps/Cargo.toml"))
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                (located.at.as_str(), located.member.as_str()),
                ("", ""),
                "anchor stays at repo root"
            );

            let picked = pick_with_manifest(&located.root, Select::NONE, Some("apps/Cargo.toml"))
                .unwrap_or_else(|e| panic!("{e}"));
            let picked = picked.view();
            assert_eq!(
                (picked.package, picked.bin, picked.manifest, picked.root),
                ("demo", "demo", "apps/demo/Cargo.toml", "apps/demo/src/main.rs")
            );

            let sel =
                test_selection_with_manifest(&located.root, Select::NONE, Some("apps/Cargo.toml"))
                    .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(sel.packages, &["demo"]);
            assert_eq!(sel.total_members, 2);

            let member_loc =
                locate_at(root, Some(ceiling), &Checkout::Here, Some("apps/demo/Cargo.toml"))
                    .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((member_loc.at.as_str(), member_loc.member.as_str()), ("", "apps/demo"));

            refused_as(
                locate_at(root, Some(ceiling), &Checkout::Here, Some("missing/Cargo.toml")),
                |e| matches!(e, CliError::RunPackage(PickError::NoManifest { .. })),
                "missing --manifest-path is refused",
            );
        });
    }

    #[test]
    fn nested_workspace_with_parent_path_dep_keeps_enclosing_anchor() {
        let outer_ws =
            "[workspace]\nmembers = [\"libs/*\"]\nexclude = [\"workspaces/w\", \"isolated\"]\n";
        let inner_toml = package("inner");
        let nested_ws = "[workspace]\nmembers = [\"app\"]\n";
        let app_toml = "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
inner = { path = \"../../../libs/inner\" }
";
        let isolated_ws = "[workspace]\nmembers = [\"solo\"]\n";
        let solo_toml = package("solo");
        let files = [
            ("Cargo.toml", outer_ws),
            ("libs/inner/Cargo.toml", inner_toml.as_str()),
            ("libs/inner/src/lib.rs", "pub fn inner() {}\n"),
            ("workspaces/w/Cargo.toml", nested_ws),
            ("workspaces/w/app/Cargo.toml", app_toml),
            ("workspaces/w/app/src/main.rs", "fn main() {}\n"),
            ("isolated/Cargo.toml", isolated_ws),
            ("isolated/solo/Cargo.toml", solo_toml.as_str()),
            ("isolated/solo/src/lib.rs", ""),
        ];
        started(&files, std::vec::Vec::new(), |root, ceiling| {
            let loc = locate_at(root, Some(ceiling), &Checkout::Under("workspaces/w".into()), None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                (loc.at.as_str(), loc.member.as_str(), loc.manifest.as_deref()),
                ("", "", Some("workspaces/w/Cargo.toml"))
            );

            let member_loc =
                locate_at(root, Some(ceiling), &Checkout::Under("workspaces/w/app".into()), None)
                    .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                (
                    member_loc.at.as_str(),
                    member_loc.member.as_str(),
                    member_loc.manifest.as_deref()
                ),
                ("", "workspaces/w/app", Some("workspaces/w/Cargo.toml"))
            );

            // Control: a nested workspace without parent path deps still narrows to its own dir.
            let iso = locate_at(root, Some(ceiling), &Checkout::Under("isolated".into()), None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                (iso.at.as_str(), iso.member.as_str(), iso.manifest.as_deref()),
                ("isolated", "", None)
            );
        });
    }

    #[test]
    fn nonexistent_positional_dir_fails_immediately_with_remote_hint() {
        let files = two_members();
        started(&as_files(&files), std::vec::Vec::new(), |root, ceiling| {
            // `blaze run github` / `crate` / `https` inside a workspace root MUST fail immediately
            // with `NoSuchDir` + remote-spec hint, NEVER walking up into the enclosing workspace!
            for raw in ["github", "crate", "https"] {
                let checkout = Checkout::Under(raw.into());
                match locate_at(root, Some(ceiling), &checkout, None) {
                    Err(CliError::RunPackage(PickError::NoSuchDir { dir })) => {
                        assert_eq!(dir.as_ref(), raw);
                        let rendered = PickError::NoSuchDir { dir }.to_string();
                        assert!(
                            rendered.contains("no such directory")
                                && rendered.contains("github:<owner>/<repo>")
                                && rendered.contains("crate:<name>[@version]"),
                            "expected remote-spec hint for `{raw}`, got: {rendered}"
                        );
                    }
                    Err(other) => panic!("expected NoSuchDir for `{raw}`, got: {other}"),
                    Ok(located) => panic!(
                        "nonexistent `{raw}` silently fell back to {:?}",
                        (located.at, located.member)
                    ),
                }
            }
            // Any ordinary missing directory fails cleanly naming the path without falling back to `.`.
            let missing = Checkout::Under("does-not-exist".into());
            match locate_at(root, Some(ceiling), &missing, None) {
                Err(CliError::RunPackage(PickError::NoSuchDir { dir })) => {
                    assert_eq!(dir.as_ref(), "does-not-exist");
                    let rendered = PickError::NoSuchDir { dir }.to_string();
                    assert!(
                        rendered.contains("does-not-exist")
                            && rendered.contains("no such directory"),
                        "{rendered}"
                    );
                    assert!(!rendered.contains("github:<owner>/<repo>"), "{rendered}");
                }
                Err(other) => panic!("expected NoSuchDir for `does-not-exist`, got: {other}"),
                Ok(located) => panic!(
                    "nonexistent dir silently fell back to {:?}",
                    (located.at, located.member)
                ),
            }
            // Passing a regular file path fails cleanly with `NotADirectory`.
            let file_path = Checkout::Under("Cargo.toml".into());
            match locate_at(root, Some(ceiling), &file_path, None) {
                Err(CliError::RunPackage(PickError::NotADirectory { path })) => {
                    assert_eq!(path.as_ref(), "Cargo.toml");
                }
                Err(other) => panic!("expected NotADirectory for `Cargo.toml`, got: {other}"),
                Ok(located) => panic!(
                    "regular file was accepted as checkout: {:?}",
                    (located.at, located.member)
                ),
            }
        });
    }

    /// Causality & invalidation test (rule 23): repeated `-p` selection and `pick` hit the
    /// stat-validated `BPI1` workspace package index (`hits > 0`), never trust racy same-tick
    /// writes, and invalidate immediately when a manifest, glob member directory, `default-members`,
    /// or index magic changes.
    #[test]
    fn package_index_hits_invalidates_and_rejects_previous_magic() {
        let sandbox =
            tempfile::Builder::new().prefix("pkg-index-").tempdir_in(".").expect("tempdir");
        let root = sandbox.path();
        let write = |path: &str, text: &str| {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, text).expect("write");
        };
        let ws_toml = "[workspace]\nmembers = [\"crates/*\"]\n";
        let a_toml = package("alpha");
        let b_toml = package("beta");
        write("Cargo.toml", ws_toml);
        write("crates/a/Cargo.toml", &a_toml);
        write("crates/a/src/main.rs", "fn main() {}\n");
        write("crates/b/Cargo.toml", &b_toml);
        write("crates/b/src/lib.rs", "");

        // A cold call misses and builds the workspace package index.
        let (h0, m0) = pkg_index_counts();
        let sel1 = test_selection(root, asked(&["alpha"])).expect("cold -p alpha");
        let (h1, m1) = pkg_index_counts();
        assert_eq!(sel1.packages, ["alpha"]);
        assert_eq!(sel1.total_members, 2);
        assert_eq!(h1 - h0, 0, "cold call must not hit");
        assert_eq!(m1 - m0, 1, "cold call must miss once");

        // Let the native filesystem stamps settle before asking for a validated hit.
        std::thread::sleep(core::time::Duration::from_millis(50));
        let sel_settle = test_selection(root, asked(&["beta"])).expect("settle -p beta");
        assert_eq!(sel_settle.packages, ["beta"]);
        let (h3, m3) = pkg_index_counts();
        assert_eq!(h3 - h1, 0, "re-indexing after racy write misses once to write settled stamps");
        assert_eq!(m3 - m1, 1);

        let sel_hit = test_selection(root, asked(&["alpha"])).expect("warm hit -p alpha");
        let (h4, m4) = pkg_index_counts();
        assert_eq!(sel_hit.packages, ["alpha"]);
        assert_eq!(sel_hit.total_members, 2);
        assert_eq!(h4 - h3, 1, "warm settled repeat MUST hit BPI1 index");
        assert_eq!(m4 - m3, 0, "warm settled repeat must not miss");

        // `pick` also shares the exact same validated BPI1 index and hits!
        let picked_hit =
            pick(root, Select { package: Some("alpha"), ..Select::NONE }).expect("warm hit pick");
        let picked_hit = picked_hit.view();
        let (h5, m5) = pkg_index_counts();
        assert_eq!(
            (picked_hit.package, picked_hit.bin, picked_hit.root),
            ("alpha", "alpha", "crates/a/src/main.rs")
        );
        assert_eq!(h5 - h4, 1, "warm pick MUST hit BPI1 index");
        assert_eq!(m5 - m4, 0);

        // Edit member Cargo.toml (rename package) -> immediate invalidation.
        let renamed = package("alpha-renamed");
        write("crates/a/Cargo.toml", &renamed);
        std::thread::sleep(core::time::Duration::from_millis(50));
        let sel_renamed = test_selection(root, asked(&["alpha-renamed"])).expect("renamed pkg");
        let (h6, m6) = pkg_index_counts();
        assert_eq!(sel_renamed.packages, ["alpha-renamed"]);
        assert_eq!(h6 - h5, 0, "manifest edit MUST invalidate BPI1 index");
        assert_eq!(m6 - m5, 1);

        // Next call after settled refresh hits again.
        let sel_hit2 =
            test_selection(root, asked(&["alpha-renamed"])).expect("warm hit after rename");
        let (h7, m7) = pkg_index_counts();
        assert_eq!(sel_hit2.packages, ["alpha-renamed"]);
        assert_eq!(h7 - h6, 1);
        assert_eq!(m7 - m6, 0);

        // Add a new member directory under `crates/*` glob -> immediate invalidation.
        let c_toml = package("gamma");
        write("crates/c/Cargo.toml", &c_toml);
        write("crates/c/src/lib.rs", "");
        std::thread::sleep(core::time::Duration::from_millis(50));
        let sel_gamma = test_selection(root, asked(&["gamma"])).expect("new glob member");
        let (h8, m8) = pkg_index_counts();
        assert_eq!(sel_gamma.packages, ["gamma"]);
        assert_eq!(sel_gamma.total_members, 3);
        assert_eq!(h8 - h7, 0, "new glob directory MUST invalidate BPI1 index");
        assert_eq!(m8 - m7, 1);

        // Edit root Cargo.toml `default-members` -> immediate invalidation.
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/*\"]\ndefault-members = [\"crates/b\"]\n",
        );
        std::thread::sleep(core::time::Duration::from_millis(50));
        let sel_defaults = test_selection(root, Select::NONE).expect("default-members");
        let (h9, m9) = pkg_index_counts();
        assert_eq!(sel_defaults.packages, ["beta"]);
        assert_eq!(sel_defaults.total_members, 3);
        assert_eq!(h9 - h8, 0, "root Cargo.toml edit MUST invalidate BPI1 index");
        assert_eq!(m9 - m8, 1);

        // Corrupt/older magic on disk -> cleanly misses and rebuilds.
        std::fs::write(root.join(PKG_INDEX_DEFAULT.as_str()), b"BPI0corrupt")
            .expect("corrupt index");
        let sel_rebuilt = test_selection(root, asked(&["gamma"])).expect("rebuilt after corrupt");
        let (h10, m10) = pkg_index_counts();
        assert_eq!(sel_rebuilt.packages, ["gamma"]);
        assert_eq!(h10 - h9, 0, "corrupt/older magic must miss and rebuild");
        assert_eq!(m10 - m9, 1);

        std::fs::File::create(root.join(PKG_INDEX_DEFAULT.as_str()))
            .expect("oversized index")
            .set_len(super::MAX_PKG_INDEX_BYTES + 1)
            .expect("sparse oversized index");
        let sel_bounded =
            test_selection(root, asked(&["gamma"])).expect("rebuilt after oversized index");
        let (h11, m11) = pkg_index_counts();
        assert_eq!(sel_bounded.packages, ["gamma"]);
        assert_eq!(h11 - h10, 0, "oversized index must miss without reading it");
        assert_eq!(m11 - m10, 1);
    }

    fn sim_above(toward: &str, files: &[(&str, &str)]) -> Above {
        Above {
            toward: toward.into(),
            files: files
                .iter()
                .map(|(path, text)| {
                    (
                        blaze_core::FileName::new(path).expect("above filename"),
                        text.as_bytes().to_vec(),
                    )
                })
                .collect(),
        }
    }

    fn started_above<T>(
        files: &[(&str, &str)],
        above: &[(&str, &[(&str, &str)])],
        read: impl FnOnce(&Path, &Path) -> T,
    ) -> T {
        started(
            files,
            above.iter().map(|(toward, entries)| sim_above(toward, entries)).collect(),
            read,
        )
    }

    /// Multi-package silo repos without a top-level `[workspace]` (e.g. `grim-replay-infra`):
    /// starting inside `verify-worker/`, `storage/router/`, `storage/` (with `Checkout::Under("router")`),
    /// or a standalone crate using repo-internal `#[path = "../../coordinator/src/credentials.rs"]`
    /// widens cleanly to the enclosing `.git` root.
    #[test]
    fn enclosing_anchor_widens_for_sibling_and_transitive_path_deps_inside_git_repo() {
        // 1. 1-level sub-package (`verify-worker -> ../replay-reader -> ../reencode/v5 -> ./vendor/grimrply`).
        let verify_toml = "\
[package]
name = \"grim-verify-worker\"
version = \"0.1.0\"
edition = \"2021\"

[dependencies]
grim-replay-reader = { path = \"../replay-reader\" }
grimrply = { path = \"../reencode/v5/vendor/grimrply\" }
";
        let reader_toml = "\
[package]
name = \"grim-replay-reader\"
version = \"0.1.0\"
edition = \"2021\"

[dependencies]
grim-v5-storage = { path = \"../reencode/v5\" }

[workspace]
";
        let v5_toml = "\
[package]
name = \"grim-v5-storage\"
version = \"0.1.0\"
edition = \"2021\"

[dependencies]
grimrply = { path = \"vendor/grimrply\" }

[workspace]
";
        let grimrply_toml = package("grimrply");
        let files = [("Cargo.toml", verify_toml), ("src/main.rs", "fn main() {}\n")];
        let above_files: &[(&str, &str)] = &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("replay-reader/Cargo.toml", reader_toml),
            ("reencode/v5/Cargo.toml", v5_toml),
            ("reencode/v5/vendor/grimrply/Cargo.toml", grimrply_toml.as_str()),
        ];
        started_above(&files, &[("verify-worker", above_files)], |root, ceiling| {
            let plan =
                plan_enclosing_anchor(root, Some(ceiling), "", "", Some(verify_toml.as_bytes()))
                    .expect("plan enclosing anchor");
            assert_eq!(
                plan,
                Some(WidenedAnchor {
                    up: 1,
                    at: "..".to_owned(),
                    root: "verify-worker".to_owned(),
                    member: "".to_owned()
                })
            );
        });

        // 2. 2-level sub-package (`storage/router` depending on `../dependencies` and `../../reencode/v5`).
        let router_toml = "\
[package]
name = \"grim-s3-router\"
version = \"0.1.0\"
edition = \"2021\"

[dependencies]
grim-recording-dependencies = { path = \"../dependencies\" }
grim-v5-storage = { path = \"../../reencode/v5\" }
";
        let deps_toml = package("grim-recording-dependencies");
        let router_files = [("Cargo.toml", router_toml), ("src/lib.rs", "")];
        let router_up1: &[(&str, &str)] = &[("dependencies/Cargo.toml", deps_toml.as_str())];
        let router_up2: &[(&str, &str)] =
            &[(".git/HEAD", "ref: refs/heads/main\n"), ("reencode/v5/Cargo.toml", v5_toml)];
        started_above(
            &router_files,
            &[("router", router_up1), ("storage", router_up2)],
            |root, ceiling| {
                let plan = plan_enclosing_anchor(
                    root,
                    Some(ceiling),
                    "",
                    "",
                    Some(router_toml.as_bytes()),
                )
                .expect("plan 2-level enclosing anchor");
                assert_eq!(
                    plan,
                    Some(WidenedAnchor {
                        up: 2,
                        at: "../..".to_owned(),
                        root: "storage/router".to_owned(),
                        member: "".to_owned()
                    })
                );
            },
        );

        // 3. Intermediate dir (`storage/`) with `Checkout::Under("router")` climbing above `storage/`.
        let storage_files = [
            ("router/Cargo.toml", router_toml),
            ("router/src/lib.rs", ""),
            ("dependencies/Cargo.toml", deps_toml.as_str()),
            ("dependencies/src/lib.rs", ""),
        ];
        started_above(&storage_files, &[("storage", router_up2)], |root, ceiling| {
            let plan = plan_enclosing_anchor(
                root,
                Some(ceiling),
                "router",
                "",
                Some(router_toml.as_bytes()),
            )
            .expect("plan intermediate enclosing anchor");
            assert_eq!(
                plan,
                Some(WidenedAnchor {
                    up: 1,
                    at: "..".to_owned(),
                    root: "storage/router".to_owned(),
                    member: "".to_owned()
                })
            );
        });

        // 4. Standalone crate with NO `path = "../..."` in Cargo.toml, ONLY repo-internal `#[path = "../../..."]`.
        let solo_toml = package("solo-tool");
        let solo_main =
            "#[path = \"../../coordinator/src/credentials.rs\"]\nmod credentials;\nfn main() {}\n";
        let solo_files = [("Cargo.toml", solo_toml.as_str()), ("src/main.rs", solo_main)];
        let solo_up: &[(&str, &str)] = &[
            (".git/HEAD", "ref: refs/heads/main\n"),
            ("coordinator/src/credentials.rs", "pub const OK: u32 = 1;\n"),
        ];
        started_above(&solo_files, &[("solo-tool", solo_up)], |root, ceiling| {
            let plan =
                plan_enclosing_anchor(root, Some(ceiling), "", "", Some(solo_toml.as_bytes()))
                    .expect("plan #[path] enclosing anchor");
            assert_eq!(
                plan,
                Some(WidenedAnchor {
                    up: 1,
                    at: "..".to_owned(),
                    root: "solo-tool".to_owned(),
                    member: "".to_owned()
                })
            );
        });

        // 5. Same standalone `#[path]` crate invoked via `Checkout::Under("solo-tool")` from repo root.
        let repo_files = [
            ("coordinator/src/credentials.rs", "pub const OK: u32 = 1;\n"),
            ("solo-tool/Cargo.toml", solo_toml.as_str()),
            ("solo-tool/src/main.rs", solo_main),
        ];
        started_above(&repo_files, &[], |root, ceiling| {
            let loc = locate_at(root, Some(ceiling), &Checkout::Under("solo-tool".into()), None)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                (loc.at.as_str(), loc.member.as_str(), loc.manifest.as_deref()),
                ("", "", Some("solo-tool/Cargo.toml"))
            );
        });
    }

    /// Without an enclosing `.git` directory, anchor widening picks the exact lowest common ancestor
    /// of verified sibling `Cargo.toml` packages (including transitive `path = "../../..."` chains),
    /// never climbing higher than needed.
    #[test]
    fn enclosing_anchor_without_git_picks_minimal_verified_lca_and_follows_transitive_chain() {
        let app_toml = "\
[package]
name = \"app\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
mid = { path = \"../mid\" }
";
        let mid_with_leaf = "\
[package]
name = \"mid\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
leaf = { path = \"../../leaf\" }
";
        let mid_solo = package("mid");
        let leaf_toml = package("leaf");
        let app_files = [("Cargo.toml", app_toml), ("src/main.rs", "fn main() {}\n")];

        // Transitive 2-level chain (`a/b/app -> a/b/mid -> a/leaf`) with an unrelated 3rd ancestor:
        // picks exact LCA `up = 2` (NOT `up = 3`).
        let up1_trans: &[(&str, &str)] = &[("mid/Cargo.toml", mid_with_leaf)];
        let up2_leaf: &[(&str, &str)] = &[("leaf/Cargo.toml", leaf_toml.as_str())];
        let up3_unrel: &[(&str, &str)] =
            &[("unrelated/Cargo.toml", "[package]\nname = \"u\"\nversion = \"0.1.0\"\n")];
        started_above(
            &app_files,
            &[("app", up1_trans), ("b", up2_leaf), ("a", up3_unrel)],
            |root, ceiling| {
                let plan =
                    plan_enclosing_anchor(root, Some(ceiling), "", "", Some(app_toml.as_bytes()))
                        .expect("plan non-git transitive");
                assert_eq!(
                    plan,
                    Some(WidenedAnchor {
                        up: 2,
                        at: "../..".to_owned(),
                        root: "b/app".to_owned(),
                        member: "".to_owned()
                    })
                );
            },
        );

        // Control: 1-level sibling dep without transitive climb picks exact LCA `up = 1` (NOT `up = 2`).
        let up1_solo: &[(&str, &str)] = &[("mid/Cargo.toml", mid_solo.as_str())];
        started_above(&app_files, &[("app", up1_solo), ("b", up2_leaf)], |root, ceiling| {
            let plan =
                plan_enclosing_anchor(root, Some(ceiling), "", "", Some(app_toml.as_bytes()))
                    .expect("plan non-git 1-level");
            assert_eq!(
                plan,
                Some(WidenedAnchor {
                    up: 1,
                    at: "..".to_owned(),
                    root: "app".to_owned(),
                    member: "".to_owned()
                })
            );
        });
    }

    /// Security controls (Rule 25 + Code Review Trust): anchor widening NEVER crosses `.git`, NEVER
    /// follows absolute paths, NEVER widens for escaping `../../../../../../etc`, and without `.git`
    /// NEVER widens for missing sibling targets.
    #[test]
    fn enclosing_anchor_security_controls_refuse_escapes_and_absolute_paths() {
        let escape_toml = "\
[package]
name = \"evil\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
etc = { path = \"../../../../../../etc\" }
";
        let abs_toml = "\
[package]
name = \"evil-abs\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
etc = { path = \"/etc/passwd\" }
";
        let missing_toml = "\
[package]
name = \"missing-sib\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
ghost = { path = \"../does-not-exist\" }
";
        let sibling_toml = "\
[package]
name = \"at-git-root\"
version = \"0.1.0\"
edition = \"2024\"

[dependencies]
outside = { path = \"../outside-repo\" }
";
        let outside_pkg = package("outside-repo");
        let git_head: &[(&str, &str)] = &[(".git/HEAD", "ref: refs/heads/main\n")];
        let outside_files: &[(&str, &str)] = &[("outside-repo/Cargo.toml", outside_pkg.as_str())];
        let unrelated_files: &[(&str, &str)] = &[("unrelated/Cargo.toml", outside_pkg.as_str())];

        // 1. Inside `.git` at `up = 1`, `../../../../../../etc` climbs past `.git` -> refused (`None`).
        started_above(
            &[("Cargo.toml", escape_toml), ("src/lib.rs", "")],
            &[("evil", git_head)],
            |root, ceiling| {
                let plan = plan_enclosing_anchor(
                    root,
                    Some(ceiling),
                    "",
                    "",
                    Some(escape_toml.as_bytes()),
                )
                .expect("escape inside git");
                assert_eq!(plan, None, "escaping path past .git must not widen");
            },
        );

        // 2. `.git` at `here` (`up = 0`) is a hard ceiling: `../outside-repo` NEVER climbs above `.git`.
        started_above(
            &[
                (".git/HEAD", "ref: refs/heads/main\n"),
                ("Cargo.toml", sibling_toml),
                ("src/lib.rs", ""),
            ],
            &[("repo", outside_files)],
            |root, ceiling| {
                let plan = plan_enclosing_anchor(
                    root,
                    Some(ceiling),
                    "",
                    "",
                    Some(sibling_toml.as_bytes()),
                )
                .expect("escape past local git root");
                assert_eq!(
                    plan, None,
                    "must never widen above a checkout that already contains .git"
                );
            },
        );

        // 3. `#[path = "../../../../../../etc/passwd"]` escapes `.git` -> refused (`None`).
        let evil_src = "#[path = \"../../../../../../etc/passwd\"]\nmod passwd;\nfn main() {}\n";
        let plain_toml = package("evil-attr");
        started_above(
            &[("Cargo.toml", plain_toml.as_str()), ("src/main.rs", evil_src)],
            &[("evil-attr", git_head)],
            |root, ceiling| {
                let plan =
                    plan_enclosing_anchor(root, Some(ceiling), "", "", Some(plain_toml.as_bytes()))
                        .expect("escape #[path] inside git");
                assert_eq!(plan, None, "escaping #[path] past .git must not widen");
            },
        );

        // 4. Without `.git`: escaping `../../../../../../etc`, absolute `/etc/passwd`, and missing sibling -> all `None`.
        for (label, toml) in [
            ("escape without git", escape_toml),
            ("absolute path", abs_toml),
            ("missing sibling without git", missing_toml),
        ] {
            started_above(
                &[("Cargo.toml", toml), ("src/lib.rs", "")],
                &[("app", unrelated_files)],
                |root, ceiling| {
                    let plan =
                        plan_enclosing_anchor(root, Some(ceiling), "", "", Some(toml.as_bytes()))
                            .expect(label);
                    assert_eq!(plan, None, "{label} must not widen");
                },
            );
        }
    }
}
