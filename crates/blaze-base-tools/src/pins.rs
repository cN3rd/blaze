//! `pins/base-tools.json`, form 1: the pinned base tool set of each platform (D192), read with
//! with serde_json's borrowed raw-value reader and deterministic writer.
//!
//! The schema (every key once, each required, nothing else; an unknown key is refused):
//!
//! ```text
//! {
//!   "comment": <string>,
//!   "form": 1,
//!   "release": "https://..." | "PENDING",          where the archives are fetched from
//!   "platforms": {
//!     "<triple>": {                                  one of [`Platform::ALL`]
//!       "archive": "<file name>",                    [A-Za-z0-9._+-], no folder
//!       "digest": "<64 lower-case hex>" | "PENDING", the archive's SHA-256
//!       "size": <bytes> | "PENDING",                 pending exactly when `digest` is
//!       "programs": { "<group>": ["<name>", ...] },  the archive's bin/, each name once
//!       "answers": {
//!         "hostname": "<text>",
//!         "uname": { "m": .., "o": .., "p": .., "r": .., "s": .., "v": .. }
//!       }
//!     }
//!   }
//! }
//! ```
//!
//! A group's name is `[a-z_]` words and says nothing to the reader: the set is the names of
//! every group, read sorted ([`Row::programs`]), so two files listing one set in different
//! orders give equal sets. An answer is printable ASCII (it is a line of `etc/answers`,
//! [`crate::answers_file`]). A digest still `PENDING` reads here (the file is whole); it is the
//! set ([`crate::BaseSet::from_row`]) that refuses it by name.

use blaze_own::cap::VecCompat;
use core::fmt;

use serde_json::Value as JsonValue;
use blaze_own::cap::Vec;
use blaze_own::{Alloc, AllocFailure, FixedVec};

mod serde_reader;

/// The file's path in a checkout, for messages.
pub const PATH: &str = blaze_pins::BASE_TOOLS_PATH;
/// The one form read and written here (the file's `form`).
pub const FORM: u64 = 1;
/// What a value not yet known is spelled as.
pub const PENDING: &str = "PENDING";
/// The most programs one platform's set lists (rule 18): past it the file is refused
/// ([`PinsWhy::TooMany`]). The table of D192 has 61.
pub const MOST_PROGRAMS: usize = 256;
/// The longest program, group, archive or answer text, in bytes.
pub const MOST_NAME: usize = 128;

/// A platform a base tool set is built for: the host a step runs on. Closed: a new platform is
/// a visible edit here and a row of the file.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Platform {
    Aarch64AppleDarwin,
    Aarch64UnknownLinuxGnu,
    X86_64UnknownLinuxGnu,
}

impl Platform {
    /// Every platform, sorted by triple.
    pub const ALL: [Platform; 3] = [Platform::Aarch64AppleDarwin, Platform::Aarch64UnknownLinuxGnu, Platform::X86_64UnknownLinuxGnu];

    pub const fn triple(self) -> &'static str {
        match self {
            Platform::Aarch64AppleDarwin => "aarch64-apple-darwin",
            Platform::Aarch64UnknownLinuxGnu => "aarch64-unknown-linux-gnu",
            Platform::X86_64UnknownLinuxGnu => "x86_64-unknown-linux-gnu",
        }
    }

    pub fn from_triple(triple: &str) -> Option<Platform> {
        Platform::ALL.into_iter().find(|platform| platform.triple() == triple)
    }

    /// Whether a process there loads Apple's system libraries (libSystem, dyld): then every
    /// program of the set holds [`crate::FromMachine::SystemLibraries`].
    pub const fn is_apple(self) -> bool {
        matches!(self, Platform::Aarch64AppleDarwin)
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.triple())
    }
}

/// A value the file pins, or `PENDING`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pinned<T> {
    Pending,
    Is(T),
}

/// What the set's `uname` prints for each flag (`-n` is [`Answers::hostname`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Uname<'t> {
    /// `-m`, the machine (`arm64`).
    pub m: &'t str,
    /// `-o`, the operating system (`Darwin`, `GNU/Linux`).
    pub o: &'t str,
    /// `-p`, the processor (`arm`, `unknown`).
    pub p: &'t str,
    /// `-r`, the release (`20.0.0`: the deployment minimum's kernel, never the machine's).
    pub r: &'t str,
    /// `-s`, the system's name (`Darwin`).
    pub s: &'t str,
    /// `-v`, the version.
    pub v: &'t str,
}

/// The fixed answers of the set's wrappers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Answers<'t> {
    /// What `hostname` and `uname -n` print (`localhost`).
    pub hostname: &'t str,
    pub uname: Uname<'t>,
}

/// One group of a row's programs, as the file lists it.
#[derive(PartialEq, Eq, Debug)]
pub struct Group<'t, 'a> {
    pub name: &'t str,
    pub programs: blaze_own::Vec<&'t str, Alloc<'a>>,
}

/// One platform's row.
#[derive(PartialEq, Eq, Debug)]
pub struct Row<'t, 'a> {
    pub platform: Platform,
    pub archive: &'t str,
    /// The archive's SHA-256.
    pub digest: Pinned<[u8; 32]>,
    /// The archive's size in bytes: pending exactly when the digest is.
    pub size: Pinned<u64>,
    /// In the file's order.
    pub groups: blaze_own::Vec<Group<'t, 'a>, Alloc<'a>>,
    pub answers: Answers<'t>,
}

impl<'t> Row<'t, '_> {
    /// Every program of every group, sorted (each is once: the reader refuses a second).
    pub fn programs(&self, alloc: Alloc<'_>) -> Result<Vec<&'t str>, AllocFailure> {
        // Public rows can be constructed without the reader's program limit.
        let capacity = self.groups.iter().fold(0usize, |count, group| {
            count.saturating_add(group.programs.len()).min(MOST_PROGRAMS)
        });
        let mut out = <Vec::<&str> as blaze_own::cap::TryAlloc>::try_reserved(capacity)?;
        for group in self.groups.iter() {
            out.try_extend_from_slice(group.programs.as_slice())?;
        }
        out.sort_unstable();
        Ok(out)
    }
}

/// The whole file, read.
#[derive(PartialEq, Eq, Debug)]
pub struct PinsFile<'t, 'a> {
    /// The raw contents of the JSON string, escapes and all, without its quotes.
    pub comment: &'t str,
    pub release: Pinned<&'t str>,
    /// In file order, with at most one row for each platform.
    pub rows: FixedVec<Row<'t, 'a>, { Platform::ALL.len() }>,
}

/// Why the file was refused: where in it, what was found there, and what was wrong.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PinsError<'t> {
    /// 1-based.
    pub line: usize,
    pub column: usize,
    /// The key or name at fault, as written; empty where there is none.
    pub found: &'t str,
    pub why: PinsWhy,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PinsWhy {
    /// A program or group, or the index of names, could not grow.
    Memory(AllocFailure),
    /// The text is no JSON.
    Json(alloc::string::String),
    /// `form` is not [`FORM`].
    Form,
    /// Not the schema's shape: what was wanted.
    Shape(&'static str),
    /// A key the object already has.
    TwoKeys,
    /// A key the object does not take.
    UnknownKey,
    /// A required key the object lacks.
    Missing(&'static str),
    /// A platform key that is not one of [`Platform::ALL`].
    UnknownPlatform,
    /// A program, group, archive or answer outside its form.
    BadName,
    /// A program a row lists twice.
    TwoPrograms,
    /// More than [`MOST_PROGRAMS`] programs in a row.
    TooMany,
    /// A digest neither `PENDING` nor 64 lower-case hex digits.
    Digest(const_hex::FromHexError),
    /// `digest` and `size` not both pending or both pinned.
    HalfPinned,
}

impl fmt::Display for PinsError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PATH}:{}:{}: ", self.line, self.column)?;
        let found = self.found.escape_debug();
        match &self.why {
            PinsWhy::Memory(why) => write!(f, "could not store `{found}`: {why}")?,
            PinsWhy::Json(what) => write!(f, "{what}")?,
            PinsWhy::Form => write!(f, "`form` is not {FORM}")?,
            PinsWhy::Shape(wanted) => write!(f, "{wanted} was wanted")?,
            PinsWhy::TwoKeys => write!(f, "`{found}` is given twice")?,
            PinsWhy::UnknownKey => write!(f, "`{found}` is no key of the schema (form {FORM})")?,
            PinsWhy::Missing(key) => write!(f, "`{key}` is missing")?,
            PinsWhy::UnknownPlatform => write!(f, "`{found}` is no platform a base tool set is built for")?,
            PinsWhy::BadName => write!(f, "`{found}` is not of a name's form")?,
            PinsWhy::TwoPrograms => write!(f, "`{found}` is listed twice in one platform's programs")?,
            PinsWhy::TooMany => write!(f, "more than {MOST_PROGRAMS} programs in one platform")?,
            PinsWhy::Digest(why) => write!(f, "`{found}` is neither {PENDING} nor 64 lower-case hex digits: {why}")?,
            PinsWhy::HalfPinned => write!(f, "`digest` and `size` must be both {PENDING} or both pinned")?,
        }
        f.write_str(" (D192)")
    }
}

impl core::error::Error for PinsError<'_> {}

impl<'t, 'a> PinsFile<'t, 'a> {
    /// The file in `text`, every row checked against the schema; held in `alloc`.
    pub fn parse(text: &'t str, alloc: Alloc<'a>) -> Result<PinsFile<'t, 'a>, PinsError<'t>> {
        serde_reader::read(text, alloc)
    }

    /// The row of `platform`, if the file has one.
    pub fn row(&self, platform: Platform) -> Option<&Row<'t, 'a>> {
        self.rows.iter().find(|row| row.platform == platform)
    }

    /// The file as compact JSON in the schema's key order: what [`PinsFile::parse`] reads back
    /// equal (the round trip), and what a tool that pins a built archive writes.
    pub fn write<'b>(&self, alloc: Alloc<'b>) -> Result<blaze_own::String<Alloc<'b>>, serde_json::Error> {
        use serde::ser::{SerializeMap, Serializer};

        fn object<const N: usize>(fields: [(&str, JsonValue); N]) -> JsonValue {
            let mut map = serde_json::Map::new();
            for (name, value) in fields {
                map.insert(alloc::string::String::from(name), value);
            }
            JsonValue::Object(map)
        }

        let mut platforms = serde_json::Map::new();
        for row in self.rows.iter() {
            let mut groups = serde_json::Map::new();
            for group in row.groups.iter() {
                groups.insert(alloc::string::String::from(group.name), JsonValue::Array(
                    group.programs.iter().map(|program| JsonValue::from(*program)).collect()
                ));
            }
            let mut hex = [0u8; 64];
            let digest = match row.digest {
                Pinned::Pending => PENDING,
                Pinned::Is(bytes) => const_hex::encode_to_str(bytes, &mut hex).expect("32 bytes take 64 hex digits"),
            };
            let size = match row.size {
                Pinned::Pending => JsonValue::from(PENDING),
                Pinned::Is(bytes) => JsonValue::from(bytes),
            };
            let uname = &row.answers.uname;
            let answers = object([
                ("hostname", JsonValue::from(row.answers.hostname)),
                ("uname", object([
                    ("m", JsonValue::from(uname.m)), ("o", JsonValue::from(uname.o)),
                    ("p", JsonValue::from(uname.p)), ("r", JsonValue::from(uname.r)),
                    ("s", JsonValue::from(uname.s)), ("v", JsonValue::from(uname.v)),
                ])),
            ]);
            platforms.insert(alloc::string::String::from(row.platform.triple()), object([
                ("archive", JsonValue::from(row.archive)),
                ("digest", JsonValue::from(digest)),
                ("size", size),
                ("programs", JsonValue::Object(groups)),
                ("answers", answers),
            ]));
        }
        let release = match self.release {
            Pinned::Pending => PENDING,
            Pinned::Is(url) => url,
        };
        let raw_comment = serde_json::value::RawValue::from_string(alloc::format!("\"{}\"", self.comment))?;
        let mut bytes = alloc::vec::Vec::new();
        let mut serializer = serde_json::Serializer::new(&mut bytes);
        let mut root = serializer.serialize_map(Some(4))?;
        root.serialize_entry("comment", &raw_comment)?;
        root.serialize_entry("form", &FORM)?;
        root.serialize_entry("release", release)?;
        root.serialize_entry("platforms", &JsonValue::Object(platforms))?;
        root.end()?;
        let text = alloc::string::String::from_utf8(bytes)
            .map_err(|error| <serde_json::Error as serde::ser::Error>::custom(error))?;
        Ok(blaze_own::String::from_str_in(&text, alloc))
    }
}


/// A program's, group's or archive's name: `[A-Za-z0-9._+-]`, not `.` or `..`, at most
/// [`MOST_NAME`] bytes. A group's is lower-case words (`[a-z_]`).
pub(crate) fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MOST_NAME
        && name != "."
        && name != ".."
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

fn group_ok(name: &str) -> bool {
    !name.is_empty() && name.len() <= MOST_NAME && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

/// An answer: printable ASCII, a line of `etc/answers`.
pub(crate) fn answer_ok(text: &str) -> bool {
    !text.is_empty() && text.len() <= MOST_NAME && !text.ends_with(' ') && text.bytes().all(|b| (0x20..0x7f).contains(&b))
}

fn release_ok(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    if !answer_ok(url) || url.contains([' ', '\\']) {
        return false;
    }
    for escape in rest.split('%').skip(1) {
        if !escape.as_bytes().get(..2).map_or(false, |digits| digits.iter().all(u8::is_ascii_hexdigit)) {
            return false;
        }
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let server = match authority.split_once('@') {
        None => authority,
        Some((user, host)) if !user.is_empty() && !host.contains('@') && !user.contains(['[', ']']) => host,
        Some(_) => return false,
    };
    let tail = if let Some(literal) = server.strip_prefix('[') {
        let Some((ip, tail)) = literal.split_once(']') else { return false };
        if ip.parse::<core::net::Ipv6Addr>().is_err() {
            return false;
        }
        tail
    } else {
        let host = server.split(':').next().unwrap_or("");
        if host.is_empty()
            || host.starts_with('.')
            || host.contains("..")
            || !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return false;
        }
        let Some(tail) = server.strip_prefix(host) else { return false };
        tail
    };
    match tail.strip_prefix(':') {
        None => tail.is_empty(),
        Some(port) => port.bytes().all(|b| b.is_ascii_digit()) && matches!(port.parse::<u16>(), Ok(1..=u16::MAX)),
    }
}

fn error_at<'t>(text: &'t str, at: usize, found: &'t str, why: PinsWhy) -> PinsError<'t> {
    let prefix = text.get(..at).unwrap_or(text);
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix.rsplit('\n').next().map_or(1, |tail| tail.chars().count() + 1);
    PinsError { line, column, found, why }
}
