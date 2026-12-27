//! Strict JSON schemas for Blaze build, check, run, and test requests.


#![no_std]
// #![blaze::sans_io]
// #![deny(blaze::sans_io_core)]
// #![deny(blaze::std_use)]
// #![deny(blaze::implicit_allocator)]
// #![deny(blaze::process_static)]
#![forbid(unsafe_code)]
#![feature(allocator_ext)]

extern crate alloc;

use core::alloc::Allocator;
use core::fmt;

mod wire;
pub use wire::{Kind, Shape, ShapeError};
use wire::{Cursor, Fields, FromValue, Map, ToValue, Value, object};
use blaze_own::Alloc;
use blaze_own::AllocFailure;
use blaze_own::BrandedAlloc;
use blaze_own::String;
use alloc::vec::Vec;
use blaze_own::cap;

mod build_spec;

#[cfg(test)]
mod tests;

pub use build_spec::{
    ABuildSpec, ACheckSpec, ARunSpec, ATestSpec, BuildSpec, CheckSpec, EmitMode,
    LinkMode, LtoMode, Profile, RunSpec, TestSpec, decode_build_spec_json,
    decode_check_spec_json, decode_emit_mode_json, decode_run_spec_json,
    decode_test_spec_json, encode_build_spec_json,
    encode_check_spec_json, encode_emit_mode_json, encode_run_spec_json,
    encode_test_spec_json, validate_target_entry,
};

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

// Limit eager allocation only. Larger lists grow as their elements are copied.
const MAX_INITIAL_ITEMS: usize = 4096;

/// Compilation execution mode for build requests.
///
/// Internally tagged with `"kind"`:
/// - `{"kind":"jit","eager":false}` (primary path: lazy JIT + PGO warm-up; `eager: true` compiles
///   all reachable `CodeRecord`s in parallel with zero AOT linking; stubs always refused)
/// - `{"kind":"experimental_aot","opt_all":false}` (standalone Mach-O/ELF export via ThinLTO +
///   native link; stubs always refused)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompileMode {
    /// Primary path: `eager: false` = lazy JIT + PGO warm-up; `eager: true` = compile all
    /// reachable `CodeRecord`s in parallel, zero AOT linking; stubs always refused.
    Jit { eager: bool },
    /// Standalone Mach-O/ELF export via ThinLTO + native link; stubs always refused.
    ExperimentalAot { opt_all: bool },
}

impl CompileMode {
    /// Canonical wire tag (`"jit"` or `"experimental_aot"`).
    pub const fn kind_str(self) -> &'static str {
        match self {
            Self::Jit { .. } => "jit",
            Self::ExperimentalAot { .. } => "experimental_aot",
        }
    }
}

/// Diagnostic and instrumentation switches for a command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DebugOpts {
    pub stats: bool,
    pub plain: bool,
}

impl DebugOpts {
    /// All debug switches off.
    pub const NONE: Self = Self { stats: false, plain: false };
}

/// Typed refusal from strict JSON decoding.
pub enum ApiDecodeError<A: Allocator> {
    /// Text was not valid RFC 8259 JSON or exceeded parser limits (e.g. duplicate key, depth,
    /// size, trailing bytes).
    Syntax(serde_json::Error),
    TooLarge { len: usize, most: usize },
    /// Parsed JSON violated the canonical ADT schema: missing required field, unknown key, invalid
    /// variant tag, wrong type, or out-of-range integer, with its exact dotted path.
    Schema(ShapeError<A>),
}

impl<A: Allocator> ApiDecodeError<A> {
    /// Dotted structural path (e.g. `"mode"`, `"mode.kind"`, `"args[0]"`)
    /// when this is a [`ApiDecodeError::Schema`] error (empty string for root-level map errors),
    /// or `None` for syntax errors.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Syntax(_) | Self::TooLarge { .. } => None,
            Self::Schema(err) => Some(err.path.as_str()),
        }
    }

    /// Underlying [`Shape`] when this is a [`ApiDecodeError::Schema`] error.
    pub fn shape(&self) -> Option<Shape> {
        match self {
            Self::Syntax(_) | Self::TooLarge { .. } => None,
            Self::Schema(err) => Some(err.shape),
        }
    }

    /// Whether the failure occurred during JSON lexing/parsing.
    pub const fn is_syntax(&self) -> bool {
        matches!(self, Self::Syntax(_) | Self::TooLarge { .. })
    }

    /// Whether the failure occurred during strict ADT schema validation.
    pub const fn is_schema(&self) -> bool {
        matches!(self, Self::Schema(_))
    }
}

impl<A: Allocator> fmt::Display for ApiDecodeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(err) => fmt::Display::fmt(err, f),
            Self::TooLarge { len, most } => write!(f, "JSON input is {len} bytes, past the {most}-byte limit"),
            Self::Schema(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl<A: Allocator> fmt::Debug for ApiDecodeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(err) => write!(f, "ApiDecodeError::Syntax({err:?})"),
            Self::TooLarge { len, most } => write!(f, "ApiDecodeError::TooLarge({len}, {most})"),
            Self::Schema(err) => write!(f, "ApiDecodeError::Schema({err:?})"),
        }
    }
}

impl<A: Allocator> core::error::Error for ApiDecodeError<A> {}

impl<A: Allocator> From<serde_json::Error> for ApiDecodeError<A> {
    fn from(err: serde_json::Error) -> Self {
        Self::Syntax(err)
    }
}

impl<A: Allocator> From<ShapeError<A>> for ApiDecodeError<A> {
    fn from(err: ShapeError<A>) -> Self {
        Self::Schema(err)
    }
}

// ---------------------------------------------------------------------------
// Strict FromValue / ToValue implementations
// ---------------------------------------------------------------------------

// Apply this after JSON unescaping. Diagnostic text and program output are
// free-form data, unlike request names, paths and selectors.
fn validate_wire_text(text: &str) -> Result<(), &'static str> {
    if text.chars().any(char::is_control) {
        return Err("control characters are not allowed");
    }
    Ok(())
}

// A selector or path is one CLI option value. A standalone separator
// would instead end option parsing before the rest of the generated argv.
fn validate_option_value(text: &str) -> Result<(), &'static str> {
    validate_wire_text(text)?;
    if text.is_empty() || text == "--" {
        return Err("expected a nonempty option value other than '--'");
    }
    Ok(())
}

fn wire_text<A: Allocator + Clone + core::alloc::AllocatorClone>(
    c: &Cursor<'_, '_, A>,
) -> Result<String<A>, ShapeError<A>> {
    let text = c.get::<String<A>>()?;
    validate_option_value(text.as_str()).map_err(|msg| c.invalid("request text", &msg))?;
    Ok(text)
}

fn take_optional_text<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
    key: &'static str,
) -> Result<Option<String<A>>, ShapeError<A>> {
    match f.cursor_opt(key)? {
        Some(c) if !c.is_null() => wire_text(&c).map(Some),
        Some(_) | None => Ok(None),
    }
}

fn take_text_list<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
    key: &'static str,
    alloc: A,
    ty: &'static str,
    validate: impl Fn(&str) -> Result<(), &'static str>,
) -> Result<Vec<String<A>, A>, ShapeError<A>> {
    let values = take_vec_or_empty::<String<A>, A>(f, key, alloc)?;
    for (index, value) in values.iter().enumerate() {
        if let Err(msg) = validate(value.as_str()) {
            return Err(f.cursor(key)?.index(index)?.invalid(ty, &msg));
        }
    }
    Ok(values)
}

// Program arguments can legitimately include tabs and newlines, but argv
// cannot represent an embedded NUL.
fn take_args<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
    alloc: A,
) -> Result<Vec<String<A>, A>, ShapeError<A>> {
    take_text_list(f, "args", alloc, "argument", |arg| {
        if arg.contains('\0') { Err("embedded NUL") } else { Ok(()) }
    })
}

/// The test harness parses the words after `--` again. A leading dash there selects
/// a harness option (for example, `--list` skips execution) instead of a name filter.
pub fn validate_test_filter(filter: &str) -> Result<(), &'static str> {
    validate_wire_text(filter)?;
    if filter.starts_with('-') {
        return Err("test filter must not start with '-' (reserved for test harness options)");
    }
    Ok(())
}

fn take_test_filter<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
) -> Result<Option<String<A>>, ShapeError<A>> {
    let filter: Option<String<A>> = f.take_opt("filter")?;
    if let Some(text) = &filter {
        if let Err(msg) = validate_test_filter(text.as_str()) {
            return Err(f.cursor("filter")?.invalid("test filter", &msg));
        }
    }
    Ok(filter)
}

// An empty selection is valid for a build spec. Only the packages target requires names.
fn validate_package_names<A: Allocator>(names: &Vec<String<A>, A>) -> Result<(), &'static str> {
    for name in names.iter() {
        validate_option_value(name.as_str())?;
    }
    validate_distinct_packages(names)
}

fn validate_distinct_packages<A: Allocator>(names: &Vec<String<A>, A>) -> Result<(), &'static str> {
    if names.len() < 2 {
        return Ok(());
    }
    // Sort borrowed names so validation leaves the requested package order intact.
    BrandedAlloc::scope(names.allocator(), |cx| {
        let scratch = cap::BrandedVec::with_capacity_in(cx, names.len().min(MAX_INITIAL_ITEMS));
        let mut sorted = scratch;
        for name in names.iter() {
            sorted.push(cx, name.as_str());
        }
        sorted.as_mut_slice().sort_unstable();
        if sorted.iter().zip(sorted.iter().skip(1)).any(|(left, right)| left == right) {
            return Err("package names must be distinct");
        }
        Ok(())
    })
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for CompileMode {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        c.fields(|f| match f.cursor("kind")?.one_of(&["jit", "experimental_aot"])? {
            0 => Ok(CompileMode::Jit { eager: take_bool_or_false(f, "eager")? }),
            1 => Ok(CompileMode::ExperimentalAot { opt_all: take_bool_or_false(f, "opt_all")? }),
            index => Err(c.invalid("CompileMode variant index", &index)),
        })
    }
}

impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for CompileMode {
    fn to_value(&self, alloc: B) -> Value {
        let mut map = Map::new();
        match *self {
            Self::Jit { eager } => {
                put(&mut map, "kind", "jit", &alloc);
                put(&mut map, "eager", &eager, &alloc);
            }
            Self::ExperimentalAot { opt_all } => {
                put(&mut map, "kind", "experimental_aot", &alloc);
                put(&mut map, "opt_all", &opt_all, &alloc);
            }
        }
        object(map)
    }
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for DebugOpts {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        c.fields(|f| {
            Ok(DebugOpts {
                stats: take_bool_or_false(f, "stats")?,
                plain: take_bool_or_false(f, "plain")?,
            })
        })
    }
}

impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for DebugOpts {
    fn to_value(&self, alloc: B) -> Value {
        let mut map = Map::new();
        put(&mut map, "stats", &self.stats, &alloc);
        put(&mut map, "plain", &self.plain, &alloc);
        object(map)
    }
}

fn decode_input_json<A: Allocator + Clone + core::alloc::AllocatorClone, T: FromValue<A>>(
    json: &str,
    alloc: A,
) -> Result<T, ApiDecodeError<A>> {
    decode_json_with_limit(json.as_bytes(), MAX_REQUEST_BYTES, alloc)
}

fn decode_json_with_limit<A: Allocator + Clone + core::alloc::AllocatorClone, T: FromValue<A>>(
    bytes: &[u8],
    most: usize,
    alloc: A,
) -> Result<T, ApiDecodeError<A>> {
    if bytes.len() > most {
        return Err(ApiDecodeError::TooLarge { len: bytes.len(), most });
    }
    serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(bytes).map_err(ApiDecodeError::Syntax)?;
    let raw: serde_json::Value = serde_json::from_slice(bytes).map_err(ApiDecodeError::Syntax)?;
    Cursor::root(&raw, alloc).get().map_err(ApiDecodeError::Schema)
}

/// Strictly decode a [`CompileMode`] from JSON (used by `blaze build --opts '<json>'`).
///
/// Refuses unknown keys (e.g. `"opt_all"` on `"jit"`, `"eager"` on `"experimental_aot"`), invalid
/// `"kind"` variants, and wrong field types with exact dotted-path errors.
pub fn decode_compile_mode_json<A: Allocator + Clone + core::alloc::AllocatorClone>(
    json: &str,
    alloc: A,
) -> Result<CompileMode, ApiDecodeError<A>> {
    decode_input_json(json, alloc)
}

/// Encode `mode` as deterministic compact JSON (sorted keys) in `alloc`.
pub fn encode_compile_mode_json(mode: CompileMode, alloc: Alloc<'_>) -> JsonEncoding {
    encode_json(&mode, alloc)
}

/// Encoding can fail either in the wire codec or when copying its output into capability storage.
#[derive(Debug)]
pub enum ApiEncodeError<E> {
    Write(E),
    Alloc(AllocFailure),
}

impl<E: fmt::Display> fmt::Display for ApiEncodeError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Write(error) => write!(f, "cannot encode API value: {error}"),
            Self::Alloc(error) => write!(f, "cannot allocate encoded API text: {error}"),
        }
    }
}

impl<E: core::error::Error> core::error::Error for ApiEncodeError<E> {}

pub type JsonEncoding = Result<cap::String, ApiEncodeError<serde_json::Error>>;

fn encode_json<'a, T: ToValue<Alloc<'a>>>(value: &T, alloc: Alloc<'a>) -> JsonEncoding {
    if !value.representable() {
        return Err(ApiEncodeError::Write(<serde_json::Error as serde::ser::Error>::custom(
            "non-finite float is not JSON",
        )));
    }
    let data = value.to_value(alloc);
    let text = serde_json::to_string(&data).map_err(ApiEncodeError::Write)?;
    blaze_own::cap::try_to_owned(&text).map_err(ApiEncodeError::Alloc)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

pub(crate) fn opt_str_eq<A: Allocator, B: Allocator>(a: &Option<String<A>>, b: &Option<String<B>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.as_str() == y.as_str(),
        (None, None) => true,
        (Some(_), None) | (None, Some(_)) => false,
    }
}

pub(crate) fn put<B: Allocator + Clone + core::alloc::AllocatorClone, T: ToValue<B> + ?Sized>(
    map: &mut Map<alloc::string::String, Value>,
    key: &str,
    value: &T,
    alloc: &B,
) {
    map.insert(key.into(), value.to_value(alloc.clone()));
}

pub(crate) fn take_bool_or_false<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
    key: &'static str,
) -> Result<bool, ShapeError<A>> {
    match f.cursor_opt(key)? {
        Some(c) => c.bool(),
        None => Ok(false),
    }
}

pub(crate) fn take_vec_or_empty<T: FromValue<A>, A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
    key: &'static str,
    alloc: A,
) -> Result<Vec<T, A>, ShapeError<A>> {
    match f.cursor_opt(key)? {
        Some(c) => c.get::<Vec<T, A>>(),
        None => Ok(Vec::new_in(alloc)),
    }
}

pub(crate) fn take_debug_or_none<A: Allocator + Clone + core::alloc::AllocatorClone>(
    f: &Fields<'_, '_, '_, A>,
) -> Result<DebugOpts, ShapeError<A>> {
    match f.cursor_opt("debug")? {
        Some(c) => c.get::<DebugOpts>(),
        None => Ok(DebugOpts::NONE),
    }
}
