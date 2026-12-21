//! The edition of the Rust language used in a crate.
//!
//! A sans-IO core: `core` only, and nothing allocates. The blaze editions were retired: a
//! manifest's `blaze-` value is [`NoEdition::Retired`].
// This should live in a separate crate because we use it in both actual code and codegen.

#![no_std]
#![feature(register_tool, custom_inner_attributes)]
#![register_tool(blaze)]
#![blaze::sans_io]
#![deny(blaze::sans_io_core, blaze::std_use, blaze::implicit_allocator, blaze::process_static)]
#![forbid(unsafe_code)]

use core::fmt;

/// Whether `ghost` and `proof` introduce blocks in expression position.
/// This is a parse-wide choice, separate from per-token syntax extensions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VerificationEnabled {
    #[default]
    Disabled,
    Enabled,
}

impl VerificationEnabled {
    pub const fn from_bool(enabled: bool) -> Self {
        match enabled {
            false => Self::Disabled,
            true => Self::Enabled,
        }
    }

    pub const fn is_enabled(self) -> bool {
        match self {
            Self::Disabled => false,
            Self::Enabled => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Edition {
    // The syntax context stuff needs the discriminants to start from 0 and be consecutive.
    Edition2015 = 0,
    Edition2018,
    Edition2021,
    Edition2024,
}

impl Edition {
    pub const DEFAULT: Edition = Edition::Edition2015;
    pub const LATEST: Edition = Edition::Edition2024;
    pub const CURRENT: Edition = Edition::Edition2024;

    /// Decode a syntax-context discriminant. Unknown values use the default
    /// edition so they cannot enable newer syntax.
    pub fn from_u32(u32: u32) -> Edition {
        match u32 {
            0 => Edition::Edition2015,
            1 => Edition::Edition2018,
            2 => Edition::Edition2021,
            3 => Edition::Edition2024,
            _ => Self::DEFAULT,
        }
    }

    pub fn at_least_2024(self) -> bool {
        self >= Edition::Edition2024
    }

    pub fn at_least_2021(self) -> bool {
        self >= Edition::Edition2021
    }

    pub fn at_least_2018(self) -> bool {
        self >= Edition::Edition2018
    }

    pub fn number(&self) -> usize {
        match self {
            Edition::Edition2015 => 2015,
            Edition::Edition2018 => 2018,
            Edition::Edition2021 => 2021,
            Edition::Edition2024 => 2024,
        }
    }

    pub fn iter() -> impl Iterator<Item = Edition> {
        [Edition::Edition2015, Edition::Edition2018, Edition::Edition2021, Edition::Edition2024]
            .iter()
            .copied()
    }
}

/// A text that is no Rust edition. The text is the caller's, so the error holds none of it
/// (the caller names it beside this).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseEditionError(());

impl core::error::Error for ParseEditionError {}
impl fmt::Display for ParseEditionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid edition: none of `2015`, `2018`, `2021` or `2024`")
    }
}

impl core::str::FromStr for Edition {
    type Err = ParseEditionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let res = match s {
            "2015" => Edition::Edition2015,
            "2018" => Edition::Edition2018,
            "2021" => Edition::Edition2021,
            "2024" => Edition::Edition2024,
            _ => return Err(ParseEditionError(())),
        };
        Ok(res)
    }
}

impl fmt::Display for Edition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Edition::Edition2015 => "2015",
            Edition::Edition2018 => "2018",
            Edition::Edition2021 => "2021",
            Edition::Edition2024 => "2024",
        })
    }
}

/// What a package's `edition` means for the code under it: the Rust edition its files are
/// parsed and resolved in. The one reading of a manifest's `edition` value
/// ([`PackageEdition::of_manifest`]); every reader of a manifest asks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackageEdition {
    /// The Rust edition its syntax and name resolution are.
    pub syntax: Edition,
}

/// A source file inherits its package's resolved edition.
pub use PackageEdition as FileEdition;

/// The retired blaze editions. No value exists: `Option<BlazeEdition>` is always `None`, so
/// the type system proves every blaze-edition path dead while the code that matched on one is
/// deleted. This type goes with the last such path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BlazeEdition {}

impl BlazeEdition {
    /// Every blaze edition: none.
    pub const ALL: [BlazeEdition; 0] = [];
    /// What a manifest's `edition` started with when it named a blaze edition.
    pub const MANIFEST_PREFIX: &'static str = RETIRED_PREFIX;
    /// The name of the dependency a crate of a blaze edition called `std`.
    pub const STD: &'static str = "bstd";
    /// The path of the crate attribute that said a crate's blaze edition.
    pub const ATTR: &'static str = "blaze::edition";
    /// The module blaze appended to a blaze-edition program's root.
    pub const ENTRY_MODULE: &'static str = "__blaze_entry";
    /// Language features a blaze edition enabled by default: none now.
    pub const DEFAULT_LANG_FEATURES: &'static [&'static str] = &[];

    pub const fn version(self) -> &'static str {
        match self {}
    }

    pub const fn manifest(self) -> &'static str {
        match self {}
    }

    pub const fn rust(self) -> Edition {
        match self {}
    }

    pub const fn prelude(self) -> &'static str {
        match self {}
    }

    pub const fn crate_attr(self) -> &'static str {
        match self {}
    }

    pub const fn is_blaze_safe_by_default(self) -> bool {
        match self {}
    }

    pub const fn forbids_unsafe_by_default(self) -> bool {
        match self {}
    }

    pub const fn denies_prod_panics(self) -> bool {
        match self {}
    }

    pub const fn denies_finite_enum_wildcards(self) -> bool {
        match self {}
    }

    pub const fn requires_deterministic_collections(self) -> bool {
        match self {}
    }

    pub const fn enforces_bounded_wire_alloc(self) -> bool {
        match self {}
    }

    pub const fn denies_macros(self) -> bool {
        match self {}
    }

    pub const fn enables_comptime_type_fns(self) -> bool {
        match self {}
    }

    pub const fn forces_cap_prelude(self) -> bool {
        match self {}
    }

    pub const fn forces_auto_drop_with(self) -> bool {
        match self {}
    }

    pub const fn forces_native_entry_and_test(self) -> bool {
        match self {}
    }

    pub const fn forces_comptime_type_position(self) -> bool {
        match self {}
    }

    pub const fn forces_safe_defaults(self) -> bool {
        match self {}
    }

    pub const fn forces_explicit_effects(self) -> bool {
        match self {}
    }

    pub const fn forces_single_canonical_syntax(self) -> bool {
        match self {}
    }

    pub const fn forces_checked_arith(self) -> bool {
        match self {}
    }

    pub const fn forces_named_ambiguous_args(self) -> bool {
        match self {}
    }

    pub const fn denies_glob_imports(self) -> bool {
        match self {}
    }

    pub const fn forces_witness_diagnostics(self) -> bool {
        match self {}
    }

    pub fn allows_dir_modules(self) -> bool {
        match self {}
    }

    pub const fn allows_pub_signature_inference(self) -> bool {
        match self {}
    }

    pub const fn unifies_const_comptime_params(self) -> bool {
        match self {}
    }

    pub const fn allows_pattern_widening(self) -> bool {
        match self {}
    }

    pub const fn allows_explicit_variance(self) -> bool {
        match self {}
    }

    pub const fn allows_is_pattern_expr(self) -> bool {
        match self {}
    }

    pub const fn allows_fn_param_defaults(self) -> bool {
        match self {}
    }

    pub const fn allows_scoped_unsafe_hazards(self) -> bool {
        match self {}
    }

    pub const fn unifies_callable_effects(self) -> bool {
        match self {}
    }

    pub const fn closed_effects_by_default(self) -> bool {
        match self {}
    }

    pub const fn forbids_scripts_and_proc_macros(self) -> bool {
        match self {}
    }

    pub const fn default_extensions(self) -> Extensions {
        match self {}
    }

    pub const fn default_arbitrary_ints(self) -> bool {
        match self {}
    }

    pub const fn default_lang_features(self) -> &'static [&'static str] {
        match self {}
    }

    /// The edition whose version a `#![blaze::edition = ".."]` attribute says: none now.
    pub fn from_version(_version: &str) -> Option<BlazeEdition> {
        None
    }

    /// A manifest's `edition`: never a blaze edition now ([`NoEdition::Retired`] for a
    /// `blaze-` value).
    pub fn of_manifest(written: &str) -> Result<Option<BlazeEdition>, NoEdition> {
        if written.starts_with(RETIRED_PREFIX) { Err(NoEdition::Retired) } else { Ok(None) }
    }
}

impl fmt::Display for BlazeEdition {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {}
    }
}

/// What a manifest's `edition` starts with when it names a retired blaze edition.
pub const RETIRED_PREFIX: &str = "blaze-";

/// A manifest `edition` value that is no Rust edition: the value is the caller's text, so the
/// error holds none of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoEdition {
    /// `blaze-...`: the blaze editions were retired; their code is Rust 2024.
    Retired,
    /// Anything else that is not `2015`, `2018`, `2021` or `2024`.
    Unknown,
}

impl fmt::Display for NoEdition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoEdition::Retired => f.write_str("a blaze edition, and the blaze editions were retired: write `edition = \"2024\"`"),
            NoEdition::Unknown => f.write_str("none of `2015`, `2018`, `2021` or `2024`"),
        }
    }
}

impl core::error::Error for NoEdition {}

impl PackageEdition {
    /// A package with no `edition`: 2015, as cargo reads it.
    pub const DEFAULT: PackageEdition = PackageEdition { syntax: Edition::Edition2015 };

    /// The edition a manifest's `edition = "..."` names: a Rust edition's year. A `blaze-`
    /// value is a retired blaze edition ([`NoEdition::Retired`]).
    pub fn of_manifest(written: &str) -> Result<PackageEdition, NoEdition> {
        let syntax = match written {
            "2015" => Edition::Edition2015,
            "2018" => Edition::Edition2018,
            "2021" => Edition::Edition2021,
            "2024" => Edition::Edition2024,
            _ if written.starts_with(RETIRED_PREFIX) => return Err(NoEdition::Retired),
            _ => return Err(NoEdition::Unknown),
        };
        Ok(PackageEdition { syntax })
    }
}

/// One hazard named in a scoped `unsafe(bounds | ptr)` block.
/// Its bit follows the canonical `edition::UnsafeHazardSet` layout. Translate
/// to and from legacy `blaze_ty::unsafe_cap::UnsafeCapSet` by variant, never by raw bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsafeHazard {
    Bounds,
    Ptr,
    Ffi,
    Transmute,
    Uninit,
    UnionField,
    InlineAsm,
    Sync,
}

impl UnsafeHazard {
    /// Every hazard in bit order.
    pub const ALL: [Self; 8] = [
        Self::Bounds,
        Self::Ptr,
        Self::Ffi,
        Self::Transmute,
        Self::Uninit,
        Self::UnionField,
        Self::InlineAsm,
        Self::Sync,
    ];

    /// Accept only the exact source spelling of a single hazard.
    pub const fn from_name(name: &str) -> Option<Self> {
        match name.as_bytes() {
            b"bounds" => Some(Self::Bounds),
            b"ptr" => Some(Self::Ptr),
            b"ffi" => Some(Self::Ffi),
            b"transmute" => Some(Self::Transmute),
            b"uninit" => Some(Self::Uninit),
            b"union_field" => Some(Self::UnionField),
            b"inline_asm" => Some(Self::InlineAsm),
            b"sync" => Some(Self::Sync),
            [..] => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Bounds => "bounds",
            Self::Ptr => "ptr",
            Self::Ffi => "ffi",
            Self::Transmute => "transmute",
            Self::Uninit => "uninit",
            Self::UnionField => "union_field",
            Self::InlineAsm => "inline_asm",
            Self::Sync => "sync",
        }
    }

    pub const fn bit(self) -> u8 {
        match self {
            Self::Bounds => 1 << 0,
            Self::Ptr => 1 << 1,
            Self::Ffi => 1 << 2,
            Self::Transmute => 1 << 3,
            Self::Uninit => 1 << 4,
            Self::UnionField => 1 << 5,
            Self::InlineAsm => 1 << 6,
            Self::Sync => 1 << 7,
        }
    }

    pub const fn is_dischargeable_by_requires(self) -> bool {
        UnsafeHazardSet::REQUIRES_DISCHARGEABLE.contains(self)
    }
}

/// The hazards of an unsafe scope. Each bit represents one [`UnsafeHazard`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
#[must_use]
pub struct UnsafeHazardSet(u8);

impl UnsafeHazardSet {
    pub const EMPTY: Self = Self(0);
    pub const ALL: Self = Self(u8::MAX);
    /// Hazard kinds eligible for verification using `requires(...)` facts.
    pub const REQUIRES_DISCHARGEABLE: Self = Self::singleton(UnsafeHazard::Bounds);

    pub const fn empty() -> Self {
        Self::EMPTY
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn singleton(hazard: UnsafeHazard) -> Self {
        Self(hazard.bit())
    }

    /// Decode the canonical edition layout. All eight bits name hazards.
    /// Translate legacy `UnsafeCapSet` variants before constructing this set.
    pub const fn from_bits_exact(bits: u8) -> Self {
        Self(bits)
    }

    /// Return canonical edition bits. Never reuse this byte as a legacy `UnsafeCapSet` mask.
    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn contains(self, hazard: UnsafeHazard) -> bool {
        self.0 & hazard.bit() != 0
    }

    pub const fn insert(self, hazard: UnsafeHazard) -> Self {
        self.union(Self::singleton(hazard))
    }

    pub const fn remove(self, hazard: UnsafeHazard) -> Self {
        self.difference(Self::singleton(hazard))
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub const fn difference(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    pub const fn is_subset_of(self, other: Self) -> bool {
        self.difference(other).is_empty()
    }

    pub const fn len(self) -> u32 {
        self.0.count_ones()
    }

    /// Hazard kinds that `requires(...)` can never discharge.
    pub const fn non_dischargeable_by_requires(self) -> Self {
        self.difference(Self::REQUIRES_DISCHARGEABLE)
    }

    /// True for the empty set and bounds alone. This says nothing about proof success.
    pub const fn is_subset_of_requires_dischargeable(self) -> bool {
        self.is_subset_of(Self::REQUIRES_DISCHARGEABLE)
    }
}

/// blaze's syntax extensions a crate turns on with a crate attribute, which change what the
/// parser accepts (docs/plan/design/edition.md): with none on, the parser is Rust's, error
/// for error. A file's tree is a function of its text, its [`Edition`] and this set, and every
/// key of a parse holds all three (the `span` crate's `EditionedFileId` carries the set beside
/// the edition). Each bit is one extension; the set is closed, and an unknown bit is refused
/// when read back ([`Extensions::from_bits`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Extensions {
    bits: u8,
}

impl Extensions {
    /// No extension: Rust's syntax.
    pub const NONE: Extensions = Extensions { bits: 0 };
    /// `#![blaze::uniq]`: `&uniq T`, `&'a uniq T`, `&uniq expr`, `&uniq self`, `ref uniq x`
    /// and the pattern `&uniq pat` are the unique reference, spelled for what it guarantees; each is exactly
    /// its `mut` spelling from the syntax tree on (docs/plan/design/edition.md, change 10).
    pub const UNIQ: Extensions = Extensions { bits: 1 << 0 };
    /// `#![blaze::error_unions]`: `A | B` in type position (docs/plan/design/edition.md,
    /// change 2).
    pub const ERROR_UNIONS: Extensions = Extensions { bits: 1 << 1 };
    /// `#![blaze::records]`: the record type `{ a: T, b: U }`, the record value
    /// `{ a: x, b: y }`, the record pattern `{ a, b: p, .. }` and a record parameter's field
    /// defaults (docs/plan/design/records.md; docs/plan/design/edition.md, change 4).
    pub const RECORDS: Extensions = Extensions { bits: 1 << 2 };
    /// `#![blaze::compute]`: pure parallel comprehensions `for [i: N]` and algebraic
    /// reductions `sum[k: K]`.
    pub const COMPUTE: Extensions = Extensions { bits: 1 << 3 };
    /// `#![blaze::numeric]`: lexical `with numeric(...)` contracts.
    pub const NUMERIC: Extensions = Extensions { bits: 1 << 4 };
    /// `#![blaze::schedule]`: verified `#[blaze::schedule(...)]` lowering blocks.
    pub const SCHEDULE: Extensions = Extensions { bits: 1 << 5 };
    /// `#![blaze::enum_literals]`: inferred enum variant literals and patterns (`.Variant`,
    /// `.Variant(args...)`, `.Variant { fields... }`), enabled by default on `blaze-2026.11`.
    pub const ENUM_LITERALS: Extensions = Extensions { bits: 1 << 6 };
    /// Every finished Blaze 2040 syntax extension enabled by default under all Blaze editions
    /// (`blaze-2026.11` and `blaze-2027`).
    pub const ALL_BLAZE: Extensions = Extensions {
        bits: Self::UNIQ.bits
            | Self::ERROR_UNIONS.bits
            | Self::RECORDS.bits
            | Self::COMPUTE.bits
            | Self::NUMERIC.bits
            | Self::SCHEDULE.bits
            | Self::ENUM_LITERALS.bits,
    };
    /// Every blaze syntax extension.
    pub const BLAZE_2027: Extensions = Self::ALL_BLAZE;
    /// Every extension, in bit order: what a test walks to cover each set.
    pub const ALL: [Extensions; 7] = [
        Extensions::UNIQ,
        Extensions::ERROR_UNIONS,
        Extensions::RECORDS,
        Extensions::COMPUTE,
        Extensions::NUMERIC,
        Extensions::SCHEDULE,
        Extensions::ENUM_LITERALS,
    ];
    /// How many low bits the set takes: one per extension.
    pub const BITS: u32 = Self::KNOWN.count_ones();
    /// Every bit some extension has.
    const KNOWN: u8 = Self::ALL_BLAZE.bits;

    /// The set as one byte, for a key or an encoding, as [`Extensions::from_bits`] reads it
    /// back.
    pub const fn bits(self) -> u8 {
        self.bits
    }

    /// The set of `bits`, or `None` when a bit is no extension's.
    pub const fn from_bits(bits: u8) -> Option<Extensions> {
        match bits & !Self::KNOWN {
            0 => Some(Extensions { bits }),
            _ => None,
        }
    }

    /// Both sets' extensions.
    #[must_use]
    pub const fn with(self, other: Extensions) -> Extensions {
        Extensions { bits: self.bits | other.bits }
    }

    /// Whether no extension is on.
    pub const fn is_none(self) -> bool {
        self.bits == 0
    }

    /// Whether `#![blaze::uniq]` is on.
    pub const fn uniq(self) -> bool {
        self.bits & Self::UNIQ.bits != 0
    }

    /// Whether `#![blaze::error_unions]` is on.
    pub const fn error_unions(self) -> bool {
        self.bits & Self::ERROR_UNIONS.bits != 0
    }

    /// Whether `#![blaze::records]` is on.
    pub const fn records(self) -> bool {
        self.bits & Self::RECORDS.bits != 0
    }

    /// Whether `#![blaze::compute]` is on.
    pub const fn compute(self) -> bool {
        self.bits & Self::COMPUTE.bits != 0
    }

    /// Whether `#![blaze::numeric]` is on.
    pub const fn numeric(self) -> bool {
        self.bits & Self::NUMERIC.bits != 0
    }

    /// Whether `#![blaze::schedule]` is on.
    pub const fn schedule(self) -> bool {
        self.bits & Self::SCHEDULE.bits != 0
    }

    /// Whether `#![blaze::enum_literals]` is on (enabled by default on Blaze editions).
    pub const fn enum_literals(self) -> bool {
        self.bits & Self::ENUM_LITERALS.bits != 0
    }
}

/// Source file extensions recognized by Blaze: `.rs`.
pub const SOURCE_EXTENSIONS: [&str; 1] = [".rs"];

/// Whether a bare file extension (without leading dot, e.g. from `Path::extension()`) is a
/// recognized source extension (`"rs"`).
pub const fn is_blaze_source_ext(ext: &str) -> bool {
    matches!(ext.as_bytes(), b"rs")
}

/// Whether `path` ends with a recognized source extension (`.rs`).
pub fn is_source_path(path: &str) -> bool {
    path.ends_with(".rs")
}

/// Strip a `.rs` extension from `path`, returning `(stem, ext_with_dot)`.
pub fn strip_source_ext(path: &str) -> Option<(&str, &'static str)> {
    path.strip_suffix(".rs").map(|stem| (stem, ".rs"))
}

/// Strip a `/mod.rs` suffix from `path`, returning `(dir_stem, ext_with_dot)`.
pub fn strip_mod_file_suffix(path: &str) -> Option<(&str, &'static str)> {
    path.strip_suffix("/mod.rs").map(|stem| (stem, ".rs"))
}

/// Whether a bare file name is a directory-module index (`"mod.rs"`).
pub fn is_mod_file_name(name: &str) -> bool {
    name == "mod.rs"
}

/// Whether a bare file name is a crate root (`"lib.rs"` or `"main.rs"`).
pub fn is_root_file_name(name: &str) -> bool {
    matches!(name, "lib.rs" | "main.rs")
}

#[cfg(test)]
mod blaze_edition_tests {
    use super::{Edition, Extensions, NoEdition, PackageEdition, ParseEditionError, UnsafeHazard, UnsafeHazardSet, VerificationEnabled};

    #[test]
    fn hazard_names_and_bits_are_exact() {
        const BOUNDS: Option<UnsafeHazard> = UnsafeHazard::from_name("bounds");
        assert_eq!(BOUNDS, Some(UnsafeHazard::Bounds));
        let names = ["bounds", "ptr", "ffi", "transmute", "uninit", "union_field", "inline_asm", "sync"];
        let bits = [1, 2, 4, 8, 16, 32, 64, 128];
        for ((hazard, name), bit) in UnsafeHazard::ALL.into_iter().zip(names).zip(bits) {
            assert_eq!(hazard.name(), name);
            assert_eq!(UnsafeHazard::from_name(hazard.name()), Some(hazard));
            assert_eq!(hazard.bit(), bit);
            assert_eq!(hazard.is_dischargeable_by_requires(), hazard == UnsafeHazard::Bounds);
        }
        for unknown in ["", "Bounds", "ptr ", "bounds|ptr", "asm", "unknown"] {
            assert_eq!(UnsafeHazard::from_name(unknown), None);
        }
    }

    #[test]
    fn every_hazard_mask_preserves_all_non_bounds_bits() {
        assert_eq!(core::mem::size_of::<UnsafeHazardSet>(), 1);
        assert_eq!(UnsafeHazardSet::default(), UnsafeHazardSet::empty());
        assert_eq!(UnsafeHazardSet::empty(), UnsafeHazardSet::EMPTY);
        assert_eq!(UnsafeHazardSet::ALL.bits(), u8::MAX);
        for bits in 0..=u8::MAX {
            let set = UnsafeHazardSet::from_bits_exact(bits);
            assert_eq!(set.bits(), bits);
            assert_eq!(set.len(), bits.count_ones());
            assert_eq!(set.is_empty(), bits == 0);
            assert_eq!(set.non_dischargeable_by_requires().bits(), bits & 0xfe);
            assert_eq!(set.is_subset_of_requires_dischargeable(), bits <= 1);
            for hazard in UnsafeHazard::ALL {
                let singleton = UnsafeHazardSet::singleton(hazard);
                assert_eq!(singleton.bits(), hazard.bit());
                assert_eq!(set.contains(hazard), bits & hazard.bit() != 0);
                assert_eq!(singleton.is_subset_of(set), set.contains(hazard));
                assert_eq!(set.insert(hazard).bits(), bits | hazard.bit());
                assert_eq!(set.remove(hazard).bits(), bits & !hazard.bit());
            }
            for other_bits in 0..=u8::MAX {
                let other = UnsafeHazardSet::from_bits_exact(other_bits);
                assert_eq!(set.union(other).bits(), bits | other_bits);
                assert_eq!(set.intersection(other).bits(), bits & other_bits);
                assert_eq!(set.difference(other).bits(), bits & !other_bits);
                assert_eq!(set.is_subset_of(other), bits & other_bits == bits);
            }
        }
    }

    #[test]
    fn edition_discriminants() {
        for (raw, edition) in (0u32..).zip(Edition::iter()) {
            assert_eq!(Edition::from_u32(raw), edition);
        }
        assert_eq!(Edition::from_u32(4), Edition::DEFAULT);
        assert_eq!(Edition::from_u32(u32::MAX), Edition::DEFAULT);
    }

    #[test]
    fn verification_is_separate_from_token_extensions() {
        assert_eq!(Extensions::BITS, 7);
        assert_eq!(VerificationEnabled::default(), VerificationEnabled::Disabled);
        assert_eq!(VerificationEnabled::from_bool(false), VerificationEnabled::Disabled);
        assert_eq!(VerificationEnabled::from_bool(true), VerificationEnabled::Enabled);
        assert!(!VerificationEnabled::Disabled.is_enabled());
        assert!(VerificationEnabled::Enabled.is_enabled());
    }

    /// What `args` prints, inline: no test here prints past 128 bytes, and one that did is
    /// refused by name rather than cut.
    #[test]
    fn extensions_all_seven_bits_round_trip() -> Result<(), &'static str> {
        assert_eq!(Extensions::ALL.len(), 7);
        assert_eq!(Extensions::BITS, 7);
        assert!(Extensions::NONE.is_none());
        assert!(!Extensions::NONE.uniq());
        assert!(!Extensions::NONE.error_unions());
        assert!(!Extensions::NONE.records());
        assert!(!Extensions::NONE.compute());
        assert!(!Extensions::NONE.numeric());
        assert!(!Extensions::NONE.schedule());
        assert!(!Extensions::NONE.enum_literals());

        for raw in 0u8..=u8::MAX {
            if raw < (1u8 << Extensions::BITS) {
                let ext = Extensions::from_bits(raw).ok_or("valid 7-bit mask rejected")?;
                assert_eq!(ext.bits(), raw);
                assert_eq!(ext.is_none(), raw == 0);
                assert_eq!(ext.uniq(), raw & (1 << 0) != 0);
                assert_eq!(ext.error_unions(), raw & (1 << 1) != 0);
                assert_eq!(ext.records(), raw & (1 << 2) != 0);
                assert_eq!(ext.compute(), raw & (1 << 3) != 0);
                assert_eq!(ext.numeric(), raw & (1 << 4) != 0);
                assert_eq!(ext.schedule(), raw & (1 << 5) != 0);
                assert_eq!(ext.enum_literals(), raw & (1 << 6) != 0);
            } else {
                assert_eq!(Extensions::from_bits(raw), None, "upper bit {raw:#x} must be refused");
            }
        }

        for (i, single) in Extensions::ALL.into_iter().enumerate() {
            assert_eq!(single.bits(), 1u8 << i);
            assert!(!single.is_none());
            assert_eq!(single.with(Extensions::NONE), single);
            assert_eq!(single.with(single), single);
        }
        Ok(())
    }

    /// A Rust edition is no blaze edition and no error; a `blaze-` value blaze does not know
    /// is an error that names it and what is known.
    #[test]
    fn a_manifest_value_is_a_rust_edition_or_an_error() {
        for (written, syntax) in [("2015", Edition::Edition2015), ("2018", Edition::Edition2018), ("2021", Edition::Edition2021), ("2024", Edition::Edition2024)] {
            assert_eq!(PackageEdition::of_manifest(written), Ok(PackageEdition { syntax }), "{written}");
        }
        for retired in ["blaze-2026.11", "blaze-2027", "blaze-"] {
            assert_eq!(PackageEdition::of_manifest(retired), Err(NoEdition::Retired), "{retired}");
        }
        for unknown in ["2019", "future", ""] {
            assert_eq!(PackageEdition::of_manifest(unknown), Err(NoEdition::Unknown), "{unknown}");
        }
        assert_eq!("2019".parse::<Edition>(), Err(ParseEditionError(())));
        assert_eq!("2021".parse::<Edition>(), Ok(Edition::Edition2021));
    }

}
