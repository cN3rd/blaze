//! Binary liveness roster, stored beside the home store.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

use object::Object;

use crate::journal_wire::helper::Version;

pub const ROSTER: &str = "roster";
pub const WINDOW_DAYS: u32 = 30;
pub const EXE_HEAD: usize = 64 << 10;
pub const PATH_MAX: usize = 4096;
pub const MAX_ENTRIES: usize = 256;

const MAGIC: &[u8; 4] = b"BZRO";
const VERSION: u8 = 1;
const HEAD: usize = 12;
const ENTRY_MAX: usize = HEAD + 32 + PATH_MAX;
const MAX_EXE: u64 = 512 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Live,
    Stale,
    Gone,
    Replaced,
    NoId,
}

impl State {
    pub fn is_live(self) -> bool {
        self == Self::Live
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Row {
    pub name: [u8; 16],
    pub build_id: Version,
    pub day: u32,
    pub state: State,
}

pub struct Live {
    path_bytes: Vec<u8>,
    path_ends: Vec<u32>,
    rows: Vec<Row>,
}

impl Live {
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    pub fn row(&self, i: usize) -> Option<&Row> {
        self.rows.get(i)
    }
    pub fn path(&self, i: usize) -> Option<&str> {
        let start = if i == 0 { 0 } else { usize::try_from(*self.path_ends.get(i - 1)?).ok()? };
        let end = usize::try_from(*self.path_ends.get(i)?).ok()?;
        std::str::from_utf8(self.path_bytes.get(start..end)?).ok()
    }
    pub fn live_ids(&self) -> impl Iterator<Item = &Version> + '_ {
        self.rows.iter().filter(|row| row.state.is_live()).map(|row| &row.build_id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Form {
    Cut,
    Magic,
    Version(u8),
    IdLength(u8),
    PathLength(u16),
    Utf8(std::str::Utf8Error),
    NotAPath,
    Trailing,
}

#[derive(Debug)]
pub enum RosterError {
    NoBuildId,
    Length { field: &'static str, len: usize, why: std::num::TryFromIntError },
    PathTooLong { len: usize },
    Form { entry: [u8; 16], why: Form },
    NotAnEntry,
    TooMany { found: usize },
    Io(io::Error),
    OutOfMemory(std::collections::TryReserveError),
}

impl std::fmt::Display for RosterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the binary roster: {self:?}")
    }
}
impl std::error::Error for RosterError {}
impl From<io::Error> for RosterError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The executable's linker build id; reject oversized files before reading them.
fn build_id_in(exe: &Path) -> io::Result<Option<Version>> {
    let file = fs::File::open(exe)?;
    if file.metadata()?.len() > MAX_EXE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "executable exceeds roster size limit",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_EXE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_EXE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "executable exceeds roster size limit",
        ));
    }
    let Ok(obj) = object::File::parse(bytes.as_slice()) else { return Ok(None) };
    if let Ok(Some(id)) = obj.build_id() {
        return Ok(Version::of(id));
    }
    Ok(obj.mach_uuid().ok().flatten().and_then(|uuid| Version::of(&uuid)))
}

pub fn write_own(home: &Path, today: u32) -> Result<(), RosterError> {
    let exe = std::env::current_exe()?;
    let id = build_id_in(&exe)?.ok_or(RosterError::NoBuildId)?;
    write_entry(
        home,
        exe.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 executable path")
        })?,
        &id,
        today,
    )
}

fn write_entry(home: &Path, exe: &str, id: &Version, today: u32) -> Result<(), RosterError> {
    let name = entry_name(exe);
    let dir = home.join(ROSTER);
    fs::create_dir_all(&dir)?;
    let file = dir.join(std::str::from_utf8(&name).expect("ASCII hex"));
    if let Ok(bytes) = fs::read(&file)
        && let Ok(old) = decode(&bytes)
        && old.path == exe
        && old.id == *id
        && old.day >= today
    {
        return Ok(());
    }
    let mut bytes = [0u8; ENTRY_MAX];
    let len = encode(exe, id, today, &mut bytes)?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    use std::io::Write;
    temp.write_all(&bytes[..len])?;
    temp.persist(&file).map_err(|error| RosterError::Io(error.error))?;
    Ok(())
}

pub fn live(home: &Path, today: u32) -> Result<Live, RosterError> {
    let mut out = Live { path_bytes: Vec::new(), path_ends: Vec::new(), rows: Vec::new() };
    let entries = match fs::read_dir(home.join(ROSTER)) {
        Ok(entries) => entries.collect::<io::Result<Vec<_>>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error.into()),
    };
    let mut entries = entries;
    entries.sort_by_key(|entry| entry.file_name());
    if entries.len() > MAX_ENTRIES {
        return Err(RosterError::TooMany { found: entries.len() });
    }
    out.rows.try_reserve(entries.len()).map_err(RosterError::OutOfMemory)?;
    out.path_ends.try_reserve(entries.len()).map_err(RosterError::OutOfMemory)?;
    for entry in entries {
        let file = entry.file_name();
        let file = file.to_str().ok_or(RosterError::NotAnEntry)?;
        let name = parse_name(file).ok_or(RosterError::NotAnEntry)?;
        if !entry.file_type()?.is_file() {
            return Err(RosterError::NotAnEntry);
        }
        if entry.metadata()?.len() > ENTRY_MAX as u64 {
            return Err(RosterError::Form { entry: name, why: Form::Trailing });
        }
        let bytes = fs::read(entry.path())?;
        let row = decode(&bytes).map_err(|why| RosterError::Form { entry: name, why })?;
        let state = if today.saturating_sub(row.day) > WINDOW_DAYS {
            State::Stale
        } else {
            match build_id_in(Path::new(row.path)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => State::Gone,
                Err(error) => return Err(error.into()),
                Ok(Some(found)) if found == row.id => State::Live,
                Ok(Some(_)) => State::Replaced,
                Ok(None) => State::NoId,
            }
        };
        out.path_bytes.try_reserve(row.path.len()).map_err(RosterError::OutOfMemory)?;
        out.path_bytes.extend_from_slice(row.path.as_bytes());
        let len = out.path_bytes.len();
        out.path_ends.push(u32::try_from(len).map_err(|why| RosterError::Length {
            field: "combined paths",
            len,
            why,
        })?);
        out.rows.push(Row { name, build_id: row.id, day: row.day, state });
    }
    Ok(out)
}

fn entry_name(exe: &str) -> [u8; 16] {
    let digest = blake3::hash(exe.as_bytes());
    let mut digits = [0u8; 16];
    const_hex::encode_to_slice(&digest.as_bytes()[..8], &mut digits)
        .expect("eight bytes take 16 hex digits");
    digits
}

fn parse_name(file: &str) -> Option<[u8; 16]> {
    let bytes: [u8; 16] = file.as_bytes().try_into().ok()?;
    bytes.iter().all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)).then_some(bytes)
}

struct Entry<'b> {
    path: &'b str,
    id: Version,
    day: u32,
}

fn encode(
    exe: &str,
    id: &Version,
    day: u32,
    out: &mut [u8; ENTRY_MAX],
) -> Result<usize, RosterError> {
    let path = exe.as_bytes();
    if path.len() > PATH_MAX {
        return Err(RosterError::PathTooLong { len: path.len() });
    }
    let id = id.as_bytes();
    let id_len = u8::try_from(id.len()).map_err(|why| RosterError::Length {
        field: "build id",
        len: id.len(),
        why,
    })?;
    let path_len = u16::try_from(path.len()).map_err(|why| RosterError::Length {
        field: "path",
        len: path.len(),
        why,
    })?;
    out[..4].copy_from_slice(MAGIC);
    out[4] = VERSION;
    out[5] = id_len;
    out[6..8].copy_from_slice(&path_len.to_le_bytes());
    out[8..12].copy_from_slice(&day.to_le_bytes());
    let id_end = HEAD + id.len();
    out[HEAD..id_end].copy_from_slice(id);
    let end = id_end + path.len();
    out[id_end..end].copy_from_slice(path);
    Ok(end)
}

fn decode(bytes: &[u8]) -> Result<Entry<'_>, Form> {
    let head = bytes.get(..HEAD).ok_or(Form::Cut)?;
    if &head[..4] != MAGIC {
        return Err(Form::Magic);
    }
    if head[4] != VERSION {
        return Err(Form::Version(head[4]));
    }
    let id_len = head[5];
    if id_len == 0 || id_len > 32 {
        return Err(Form::IdLength(id_len));
    }
    let path_len = u16::from_le_bytes([head[6], head[7]]);
    if path_len == 0 || usize::from(path_len) > PATH_MAX {
        return Err(Form::PathLength(path_len));
    }
    let id_end = HEAD + usize::from(id_len);
    let end = id_end + usize::from(path_len);
    let id =
        Version::of(bytes.get(HEAD..id_end).ok_or(Form::Cut)?).ok_or(Form::IdLength(id_len))?;
    let path = std::str::from_utf8(bytes.get(id_end..end).ok_or(Form::Cut)?).map_err(Form::Utf8)?;
    if !path.starts_with('/') {
        return Err(Form::NotAPath);
    }
    if bytes.len() != end {
        return Err(Form::Trailing);
    }
    Ok(Entry { path, id, day: u32::from_le_bytes([head[8], head[9], head[10], head[11]]) })
}

#[cfg(test)]
mod tests;
