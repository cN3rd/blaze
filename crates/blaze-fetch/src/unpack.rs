//! A verified archive into a record ([`crate::pack`]): pure functions, bytes in and bytes
//! out, each held to [`Limits`] before it writes a byte past them, each writing every file's
//! bytes once, straight into the record.
//!
//! - [`crate_record`]: a `.crate` whose SHA-256 is compared to the lock's before decoding.
//!   It is inflated a piece at a time (flate2 gzip, bounded in output and ratio) and
//!   bounded inflation is buffered before `tar::Archive` checks headers, paths, links and
//!   entry sizes and writes the record. Every entry
//!   must lie under `name-version/`, which is stripped. A hard link is refused; a symbolic link
//!   is kept when its target stays inside the folder.
//! - [`git_record_in`]: the tar `git archive` wrote for one pinned commit, placed as a crate's
//!   entries are, the record keyed by the commit id.

// #![blaze::sans_io]

use alloc::alloc::Global;
use alloc::collections::TryReserveError;
use alloc::string::ToString as _;
use alloc::{string::String as CapString, vec::Vec as CapVec};
use core::fmt::Write as _;
use std::io::Read as _;

use alloc::vec::Vec;

use crate::pack::{self, Builder, Mode, PackRefused, Sink};
use crate::{Plant, planted};

/// Compressed bytes of a `.crate` inflated at once: the piece they make is held only until the
/// tar reader has taken it (at most this times the ratio limit; about four times this in
/// practice).
pub const PIECE: usize = 16 << 10;

#[derive(Clone, Copy)]
pub(crate) struct Inflate {
    pub most_out: u64,
    pub most_ratio: u64,
    pub most_header: u32,
}

/// Every bound of an unpacking (rule 18).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// The record's files (count, bytes, path length).
    pub pack: pack::Limits,
    /// Bytes of a crate's inflated tar.
    pub most_inflated: u64,
    /// Inflated bytes per compressed byte: past it, a bomb.
    pub most_ratio: u64,
}

impl Limits {
    /// For real crates and repositories: a crate at most 512 MiB of files (crates.io refuses
    /// uploads past 10 MiB compressed unless raised), 200,000 files, 4 KiB paths .
    pub const REAL: Limits = Limits {
        pack: pack::Limits { most_files: 200_000, most_bytes: 2 << 30, most_path: 4096 },
        most_inflated: 512 << 20,
        most_ratio: 1032,
    };

    // Callers may tighten the shipped budgets, including when estimating a reservation.
    fn bounded(mut self) -> Self {
        let max = Self::REAL;
        self.most_inflated = self.most_inflated.min(max.most_inflated);
        self.most_ratio = self.most_ratio.min(max.most_ratio);
        self.pack.most_files = self.pack.most_files.min(max.pack.most_files);
        self.pack.most_path = self.pack.most_path.min(max.pack.most_path);
        self.pack.most_bytes = self.pack.most_bytes.min(max.pack.most_bytes);
        self
    }
}

pub use blaze_pack::Cut;

/// Why an archive made no record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum UnpackError {
    Gzip(std::io::ErrorKind),
    /// Bytes after the gzip member: a `.crate` is exactly one.
    AfterGzip {
        extra: u64,
    },
    Tar(alloc::string::String),
    /// An entry that is not under the crate's `name-version/` folder.
    Outside {
        path: Cut,
    },
    HardLink {
        path: Cut,
    },
    Pack(PackRefused),
    Alloc(TryReserveError),
}

impl UnpackError {
    /// Whether this refusal was caused by heap allocation exhaustion rather than malformed or
    /// missing archive/repository data.
    pub fn is_alloc(&self) -> bool {
        match self {
            UnpackError::Alloc(_) => true,
            UnpackError::Gzip(_) => false,
            UnpackError::Tar(_) => false,
            UnpackError::AfterGzip { .. }
            | UnpackError::Outside { .. }
            | UnpackError::HardLink { .. }
            | UnpackError::Pack(_) => false,
        }
    }
}

impl core::fmt::Display for UnpackError {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            UnpackError::Gzip(e) => write!(out, "{}{}", "gzip: ", e)?,
            UnpackError::AfterGzip { extra } => {
                write!(out, "{}{}", *extra, " bytes after the gzip member")?
            }
            UnpackError::Tar(e) => write!(out, "{}{}", "tar: ", e)?,
            UnpackError::Outside { path } => {
                write!(out, "{}{}{}", "the entry ", path, " is outside the crate's folder")?
            }
            UnpackError::HardLink { path } => write!(
                out,
                "{}{}{}",
                "the entry ", path, " is a hard link, which a crate does not hold"
            )?,
            UnpackError::Pack(why) => write!(out, "{}{}", "the record: ", why)?,
            UnpackError::Alloc(e) => write!(out, "{}", e)?,
        };
        Ok(())
    }
}

/// What a record holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Made {
    pub files: u32,
    pub bytes: u64,
}

/// The room a `.crate`'s record takes, known before a byte is inflated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CrateRoom {
    /// The tar's size as the gzip trailer states it, held to the inflate's bounds: a hint, by
    /// which a task chooses a `Put` or a reservation.
    pub stated: u64,
    /// The record's largest possible length, which a reservation is made at: the header, then
    /// at most the inflated bound of data, and of rows and paths (each file's row and path come
    /// from its tar header of 512 bytes or more, or from long-name blocks at least as long),
    /// then the footer. A reservation's unwritten room is a hole, cut off when it is finished.
    pub most: u64,
}

fn gzip_stated_size(archive: &[u8]) -> u64 {
    match archive {
        &[.., a, b, c, d] => u64::from(u32::from_le_bytes([a, b, c, d])),
        _ => 0,
    }
}

/// The room of the record of `archive`, under `limits`.
pub fn crate_room(archive: &[u8], limits: &Limits) -> CrateRoom {
    let limits = &limits.bounded();
    let stated = gzip_stated_size(archive);
    let inflated =
        limits.most_inflated.min((archive.len() as u64).saturating_mul(limits.most_ratio));
    let most = inflated.saturating_mul(2).saturating_add((pack::HEADER + pack::FOOTER) as u64);
    CrateRoom { stated: stated.min(inflated), most }
}

/// The largest record of a git commit under `limits`, which a reservation is made at: its
/// size is known only once the pack is indexed and the tree listed.
pub fn git_room(limits: &Limits) -> u64 {
    let limits = &limits.bounded();
    let per_file = u64::try_from(pack::ROW)
        .unwrap_or(u64::MAX)
        .saturating_add(u64::from(limits.pack.most_path));
    u64::try_from(pack::HEADER)
        .unwrap_or(u64::MAX)
        .saturating_add(u64::try_from(pack::FOOTER).unwrap_or(u64::MAX))
        .saturating_add(limits.pack.most_bytes)
        .saturating_add(u64::from(limits.pack.most_files).saturating_mul(per_file))
}

/// The record of a `.crate` of `name` at `version` checked against the pinned `sha256`.
pub fn crate_record<'a>(
    name: &str,
    version: &str,
    sha256: [u8; 32],
    archive: &[u8],
    limits: &Limits,
    alloc: Global,
) -> Result<(Vec<u8>, Made), UnpackError> {
    crate_record_in(name, version, sha256, archive, limits, Vec::new(), alloc)
}

/// [`crate_record`], written into `out`: a reservation's bytes ([`pack::Fixed`]) or the heap.
pub fn crate_record_in<'a, S: Sink>(
    name: &str,
    version: &str,
    sha256: [u8; 32],
    archive: &[u8],
    limits: &Limits,
    out: S,
    alloc: Global,
) -> Result<(S, Made), UnpackError> {
    // The public unpack error carries a static reason. Fetch callers needing the
    // observed digest call verify directly before entering verified_record_in.
    let Ok(verified) = VerifiedCrate::verify(archive, sha256) else {
        return Err(UnpackError::Pack(PackRefused::Form { why: "crate archive SHA-256 mismatch" }));
    };
    verified_record_in(name, version, verified, limits, out, alloc)
}

/// The pin and the immutable bytes checked against it travel together until decoding.
pub(crate) struct VerifiedCrate<'b> {
    archive: &'b [u8],
    sha256: [u8; 32],
}

impl<'b> VerifiedCrate<'b> {
    pub(crate) fn verify(archive: &'b [u8], sha256: [u8; 32]) -> Result<Self, [u8; 32]> {
        let got = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(archive));
        if got != sha256
            && !planted(Plant::StoreBeforeChecksum)
            && !crate::fetch::local_planted(crate::fetch::LocalPlant::AdoptBeforeChecksum)
        {
            return Err(got);
        }
        Ok(Self { archive, sha256 })
    }

    pub(crate) fn bytes(&self) -> &'b [u8] {
        self.archive
    }
}

pub(crate) fn verified_record_in<'a, S: Sink>(
    name: &str,
    version: &str,
    verified: VerifiedCrate<'_>,
    limits: &Limits,
    out: S,
    alloc: Global,
) -> Result<(S, Made), UnpackError> {
    let VerifiedCrate { archive, sha256 } = verified;
    let limits = &limits.bounded();
    let inflate = Inflate {
        most_out: limits.most_inflated,
        most_ratio: limits.most_ratio,
        most_header: 4096,
    };
    let most_entry = limits.pack.most_bytes;
    let tar_limits = tar_limits(limits.pack, most_entry, most_entry);
    // The tar's size as the gzip trailer states it (ISIZE, mod 2^32), untrusted: only a hint
    // for the record's room, held before anything is reserved to the inflate's own bounds (the
    // limit, and the ratio times the archive's length), so a lie costs no more than a true
    // archive at those bounds could. A trailer that disagrees with the length inflated is
    // refused by the gzip reader (`Why::Size`) before the record is finished, so nothing is
    // stored; a short lie only costs a regrowth.
    let room = crate_room(archive, limits).stated;
    let builder = Builder::with_sink(pack::Kind::Crate, sha256, limits.pack, room, out)
        .map_err(UnpackError::Pack)?;
    // The folder every entry is under: `name-version/`.
    let capacity = name
        .len()
        .checked_add(version.len())
        .and_then(|n| n.checked_add(1))
        .ok_or(UnpackError::Outside { path: Cut::of(name.as_bytes()) })?;
    if capacity > usize::from(limits.pack.most_path) || name.contains('/') || version.contains('/')
    {
        return Err(UnpackError::Outside { path: Cut::of(name.as_bytes()) });
    }
    let mut top = CapString::new();
    top.try_reserve_exact(capacity).map_err(UnpackError::Alloc)?;
    top.push_str(name);
    top.push('-');
    top.push_str(version);
    let mut into = TarInto::new(tar_limits, builder, Some(top.as_str()), alloc);
    gzip_member(archive, inflate, |piece| into.take(piece), |why| why)?;
    into.finish()
}

const MAX_META: u32 = 64 << 10;

#[derive(Clone, Copy)]
pub(crate) struct TarLimits {
    most_path: u32,
    most_meta: u32,
    most_entry: u64,
    most_total: u64,
    most_entries: u32,
    most_files: u32,
}

pub(crate) fn tar_limits(pack: pack::Limits, most_entry: u64, most_total: u64) -> TarLimits {
    TarLimits {
        most_path: u32::from(pack.most_path),
        most_meta: MAX_META,
        most_entry,
        most_total,
        most_entries: pack.most_files.saturating_mul(2).saturating_add(64),
        most_files: pack.most_files,
    }
}

/// Consume exactly one gzip member. Even after the tar ends, verify the member's trailer.
fn bounded_gzip_header(input: &[u8], most: u32) -> bool {
    let Some(header) = input.get(..usize::try_from(most).unwrap_or(usize::MAX).min(input.len()))
    else {
        return false;
    };
    let Some(&flags) = header.get(3) else { return false };
    if header.len() < 10 || flags & 0xe0 != 0 {
        return false;
    }
    let mut at = 10usize;
    if flags & 4 != 0 {
        let Some(extra_len) = header.get(at..at + 2) else { return false };
        at = at
            .saturating_add(2)
            .saturating_add(usize::from(u16::from_le_bytes([extra_len[0], extra_len[1]])));
        if at > header.len() {
            return false;
        }
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            let Some(rest) = header.get(at..) else { return false };
            let Some(nul) = rest.iter().position(|&byte| byte == 0) else { return false };
            at = at.saturating_add(nul).saturating_add(1);
        }
    }
    if flags & 2 != 0 {
        at = at.saturating_add(2);
    }
    at <= header.len()
}

pub(crate) fn gzip_member<E>(
    archive: &[u8],
    inflate: Inflate,
    mut take: impl FnMut(&[u8]) -> Result<(), E>,
    error: impl Fn(UnpackError) -> E,
) -> Result<(), E> {
    if !bounded_gzip_header(archive, inflate.most_header) {
        return Err(error(UnpackError::Gzip(std::io::ErrorKind::InvalidData)));
    }
    let most = inflate.most_out.min(
        u64::try_from(archive.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(inflate.most_ratio)
            .saturating_add(4096),
    );
    let mut gzip = flate2::bufread::GzDecoder::new(archive);
    let mut piece = [0u8; PIECE];
    let mut written = 0u64;
    loop {
        let mut filled = 0;
        while filled < piece.len() {
            let n = gzip
                .by_ref()
                .take(most.saturating_sub(written).saturating_add(1))
                .read(&mut piece[filled..])
                .map_err(|e| error(UnpackError::Gzip(e.kind())))?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
            if written > most {
                return Err(error(UnpackError::Gzip(std::io::ErrorKind::InvalidData)));
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        take(&piece[..filled])?;
    }
    let extra = u64::try_from(gzip.into_inner().len()).unwrap_or(u64::MAX);
    if extra != 0 {
        return Err(error(UnpackError::AfterGzip { extra }));
    }
    Ok(())
}

/// A bounded tar stream buffered until `tar::Archive` can validate and walk it.
pub(crate) struct TarInto<'t, S: Sink> {
    limits: TarLimits,
    bytes: alloc::vec::Vec<u8>,
    builder: Builder<S>,
    alloc: Global,
    top: Option<&'t str>,
}

impl<'t, S: Sink> TarInto<'t, S> {
    pub(crate) fn new(
        limits: TarLimits,
        builder: Builder<S>,
        top: Option<&'t str>,
        alloc: Global,
    ) -> Self {
        Self { limits, bytes: alloc::vec::Vec::new(), builder, alloc, top }
    }

    pub(crate) fn finish(self) -> Result<(S, Made), UnpackError> {
        let mut builder = self.builder;
        walk_tar(&self.bytes, self.limits, self.top, false, self.alloc, |event| match event {
            TarGzEvent::Dir { .. } | TarGzEvent::FileEnd => Ok(()),
            TarGzEvent::FileStart { path, mode, size } => {
                let mode = if mode & 0o111 != 0 { Mode::Exec } else { Mode::File };
                builder.begin(path, mode, size).map_err(UnpackError::Pack)
            }
            TarGzEvent::FileData { bytes } => builder.append(bytes).map_err(UnpackError::Pack),
            TarGzEvent::Symlink { path, target } => {
                builder.file(path, Mode::Link, target.as_bytes()).map_err(UnpackError::Pack)
            }
        })
        .map_err(|error| match error {
            TarGzError::Unpack(error) | TarGzError::Callback(error) => error,
        })?;
        finish_record(builder)
    }

    pub(crate) fn take(&mut self, bytes: &[u8]) -> Result<(), UnpackError> {
        let len =
            self.bytes.len().checked_add(bytes.len()).ok_or(UnpackError::Pack(
                PackRefused::Form { why: "tar buffer length overflow" },
            ))?;
        let most = self.limits.most_total.saturating_add(
            u64::from(self.limits.most_entries)
                .saturating_mul(u64::from(self.limits.most_meta) + 1024),
        );
        if u64::try_from(len).unwrap_or(u64::MAX) > most {
            return Err(UnpackError::Pack(PackRefused::BytesOver { most }));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
}

fn finish_record<S: Sink>(builder: Builder<S>) -> Result<(S, Made), UnpackError> {
    let (files, bytes) = builder.counts();
    let record = builder.finish().map_err(UnpackError::Pack)?;
    Ok((record, Made { files, bytes }))
}

/// One streaming event emitted by [`stream_tar_gz_strip_first`] after stripping the leading
/// top-level archive folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TarGzEvent<'a> {
    /// A directory relative to the stripped root.
    Dir { path: &'a str },
    /// Start of a regular file relative to the stripped root.
    FileStart { path: &'a str, mode: u32, size: u64 },
    /// A chunk of bytes belonging to the most recent [`TarGzEvent::FileStart`].
    FileData { bytes: &'a [u8] },
    /// End of the current regular file's byte stream.
    FileEnd,
    /// A symbolic link relative to the stripped root whose target stays inside the stripped tree.
    Symlink { path: &'a str, target: &'a str },
}

/// Failure returned by [`stream_tar_gz_strip_first`]: either archive/security validation failed
/// ([`TarGzError::Unpack`]) or the caller's sink returned an error ([`TarGzError::Callback`]).
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TarGzError<E> {
    Unpack(UnpackError),
    Callback(E),
}

fn tar_error(error: impl core::fmt::Display) -> UnpackError {
    UnpackError::Tar(error.to_string())
}

fn walk_tar<E>(
    input: &[u8],
    limits: TarLimits,
    folder: Option<&str>,
    strip_first: bool,
    alloc: Global,
    mut emit: impl FnMut(TarGzEvent<'_>) -> Result<(), E>,
) -> Result<Made, TarGzError<E>> {
    let unpack = TarGzError::Unpack;
    let malformed = |why: &'static str| unpack(UnpackError::Tar(alloc::string::String::from(why)));
    if input.len() < 1024 || input.len() % 512 != 0 || !input.ends_with(&[0u8; 1024]) {
        return Err(malformed("tar has no complete two-block terminator"));
    }

    let mut raw = tar::Archive::new(input);
    let raw_entries = raw.entries().map_err(|error| unpack(tar_error(error)))?.raw(true);
    let mut raw_count = 0u32;
    for entry in raw_entries {
        let mut entry = entry.map_err(|error| unpack(tar_error(error)))?;
        raw_count = raw_count
            .checked_add(1)
            .filter(|&count| count <= limits.most_entries)
            .ok_or_else(|| malformed("tar exceeds entry count limit"))?;
        let header = entry.header().as_bytes();
        if header[..100].contains(&b'\\')
            || header[157..257].contains(&b'\\')
            || header[345..500].contains(&b'\\')
        {
            return Err(unpack(UnpackError::Outside {
                path: Cut::of(entry.header().path_bytes().as_ref()),
            }));
        }
        let kind = entry.header().entry_type();
        if !kind.is_pax_global_extensions()
            && !kind.is_pax_local_extensions()
            && !kind.is_gnu_longname()
            && !kind.is_gnu_longlink()
            && entry.size() > limits.most_entry
        {
            return Err(unpack(UnpackError::Pack(PackRefused::BytesOver {
                most: limits.most_entry,
            })));
        }
        if kind.is_pax_global_extensions()
            || kind.is_pax_local_extensions()
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
        {
            if entry.size() > u64::from(limits.most_meta) {
                return Err(unpack(UnpackError::Outside {
                    path: Cut::of(entry.header().path_bytes().as_ref()),
                }));
            }
            let mut metadata = alloc::vec::Vec::new();
            entry.read_to_end(&mut metadata).map_err(|error| unpack(tar_error(error)))?;
            if metadata.contains(&b'\\') {
                return Err(unpack(UnpackError::Outside { path: Cut::of(&metadata) }));
            }
        }
    }

    let mut tar = tar::Archive::new(input);
    let entries = tar.entries().map_err(|error| unpack(tar_error(error)))?;
    let mut first_folder: Option<alloc::string::String> = None;
    let mut spellings = CapVec::new();
    let mut components: alloc::collections::BTreeMap<_, (usize, core::ops::Range<usize>), _> =
        alloc::collections::BTreeMap::new();
    let mut seen = alloc::collections::BTreeMap::<alloc::string::String, tar::EntryType>::new();
    let mut path_bytes = 0usize;
    let mut files = 0u32;
    let mut total_bytes = 0u64;
    let mut budget_bytes = 0u64;
    let mut piece = [0u8; PIECE];

    for entry in entries {
        let mut entry = entry.map_err(|error| unpack(tar_error(error)))?;
        // A pax global header (`git archive` writes one naming the commit) is metadata, not a file.
        if entry.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        let raw_path = entry.path_bytes();
        let full = core::str::from_utf8(&raw_path)
            .map_err(|_| unpack(UnpackError::Outside { path: Cut::of(&raw_path) }))?;
        let kind = entry.header().entry_type();
        let dir = kind.is_dir();
        let path = if dir { full.trim_end_matches('/') } else { full };
        let outside = || unpack(UnpackError::Outside { path: Cut::of(&raw_path) });
        if !dir && full.ends_with('/')
            || path.len() > limits.most_path as usize
            || crate::tree::bad_path(path).is_some()
        {
            return Err(outside());
        }
        let rel = if strip_first {
            let (head, tail) = path.split_once('/').unwrap_or((path, ""));
            match &first_folder {
                Some(first) if first != head => return Err(outside()),
                None => first_folder = Some(alloc::string::String::from(head)),
                Some(_) => {}
            }
            tail
        } else {
            match folder {
                None => path,
                Some(top) if path == top => "",
                Some(top) => path
                    .strip_prefix(top)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .ok_or_else(outside)?,
            }
        };
        if rel.is_empty() && !dir {
            return Err(outside());
        }
        path_bytes = path_bytes.saturating_add(rel.len());
        if path_bytes > crate::tree::MAX_PATH_BYTES {
            return Err(outside());
        }
        let mut parent = 0usize;
        for part in rel.split('/').filter(|part| !part.is_empty()) {
            let folded = blaze_pack::tree::fold_in(part);
            let key = (parent, folded.into_bytes());
            if let Some((id, spelling)) = components.get(&key) {
                if spellings.as_slice().get(spelling.clone()) != Some(part.as_bytes()) {
                    return Err(outside());
                }
                parent = *id;
            } else {
                if components.len() >= crate::tree::MAX_COMPONENTS {
                    return Err(outside());
                }
                parent = components.len() + 1;
                let start = spellings.len();
                spellings
                    .try_reserve(part.len())
                    .map_err(|error| unpack(UnpackError::Alloc(error)))?;
                spellings.extend_from_slice(part.as_bytes());
                components.insert(key, (parent, start..spellings.len()));
            }
        }
        if !rel.is_empty() {
            if seen.contains_key(rel) {
                return Err(outside());
            }
            for (at, _) in rel.match_indices('/') {
                if seen.get(&rel[..at]).is_some_and(|type_| !type_.is_dir()) {
                    return Err(outside());
                }
            }
            seen.insert(alloc::string::String::from(rel), kind);
        }
        if dir {
            if !rel.is_empty() {
                emit(TarGzEvent::Dir { path: rel }).map_err(TarGzError::Callback)?;
            }
            continue;
        }
        if kind.is_hard_link() {
            return Err(unpack(UnpackError::HardLink { path: Cut::of(&raw_path) }));
        }
        if kind.is_symlink() {
            let link = entry.link_name_bytes().ok_or_else(outside)?;
            let target = core::str::from_utf8(&link).map_err(|_| outside())?;
            check_target(rel, target.as_bytes()).map_err(unpack)?;
            files = files.checked_add(1).filter(|&count| count <= limits.most_files).ok_or_else(
                || unpack(UnpackError::Pack(PackRefused::FilesOver { most: limits.most_files })),
            )?;
            budget_bytes = budget_bytes.saturating_add(target.len() as u64);
            if budget_bytes > limits.most_total {
                return Err(unpack(UnpackError::Pack(PackRefused::BytesOver {
                    most: limits.most_total,
                })));
            }
            emit(TarGzEvent::Symlink { path: rel, target }).map_err(TarGzError::Callback)?;
            continue;
        }
        if !kind.is_file() {
            return Err(malformed("tar entry is not a file, directory or symbolic link"));
        }
        let size = entry.size();
        if size > limits.most_entry {
            return Err(unpack(UnpackError::Pack(PackRefused::BytesOver {
                most: limits.most_entry,
            })));
        }
        files =
            files.checked_add(1).filter(|&count| count <= limits.most_files).ok_or_else(|| {
                unpack(UnpackError::Pack(PackRefused::FilesOver { most: limits.most_files }))
            })?;
        total_bytes = total_bytes.checked_add(size).ok_or_else(|| {
            unpack(UnpackError::Pack(PackRefused::BytesOver { most: limits.most_total }))
        })?;
        budget_bytes =
            budget_bytes.checked_add(size).filter(|&bytes| bytes <= limits.most_total).ok_or_else(
                || unpack(UnpackError::Pack(PackRefused::BytesOver { most: limits.most_total })),
            )?;
        let mode = entry.header().mode().map_err(|error| unpack(tar_error(error)))?;
        emit(TarGzEvent::FileStart { path: rel, mode, size }).map_err(TarGzError::Callback)?;
        let mut left = size;
        while left != 0 {
            let want = usize::try_from(left).unwrap_or(usize::MAX).min(piece.len());
            let read = entry.read(&mut piece[..want]).map_err(|error| unpack(tar_error(error)))?;
            if read == 0 {
                return Err(malformed("tar file ended before its declared size"));
            }
            emit(TarGzEvent::FileData { bytes: &piece[..read] }).map_err(TarGzError::Callback)?;
            left -= read as u64;
        }
        emit(TarGzEvent::FileEnd).map_err(TarGzError::Callback)?;
    }
    Ok(Made { files, bytes: total_bytes })
}

fn check_target(path: &str, bytes: &[u8]) -> Result<(), UnpackError> {
    let outside = || UnpackError::Outside { path: Cut::of(path.as_bytes()) };
    let target = core::str::from_utf8(bytes)
        .map_err(|cause| UnpackError::Pack(PackRefused::PathEncoding(cause)))?;
    // A link is materialized only after files; parent steps could escape the stripped root.
    if target.is_empty()
        || target.starts_with('/')
        || target.split('/').any(|part| {
            part == ".." || !matches!(part, "" | ".") && crate::tree::bad_path(part).is_some()
        })
    {
        return Err(outside());
    }
    Ok(())
}

/// Inflates a bounded single-member `.tar.gz` archive (such as a GitHub codeload commit tarball), then emits entries, stripping
/// its shared top-level directory component (`<repo>-<sha>/`), enforcing [`Limits`], and rejecting
/// path traversal (`..`, absolute paths, inconsistent top-level folders, hard links, and symlinks
/// escaping the stripped root).
pub fn stream_tar_gz_strip_first<'a, E, F>(
    archive: &[u8],
    limits: &Limits,
    alloc: Global,
    on_event: &mut F,
) -> Result<Made, TarGzError<E>>
where
    F: FnMut(TarGzEvent<'_>) -> Result<(), E>,
{
    let limits = &limits.bounded();
    let inflate = Inflate {
        most_out: limits.most_inflated,
        most_ratio: limits.most_ratio,
        most_header: 4096,
    };
    let mut input = alloc::vec::Vec::new();
    gzip_member(
        archive,
        inflate,
        |part| {
            input.extend_from_slice(part);
            Ok(())
        },
        TarGzError::Unpack,
    )?;
    walk_tar(
        &input,
        tar_limits(limits.pack, limits.pack.most_bytes, limits.pack.most_bytes),
        None,
        true,
        alloc,
        on_event,
    )
}

/// The record of git commit `commit` from `tar`, the tree `git archive <commit>` wrote: every
/// entry placed as a crate's is (no absolute path or `..`, links only inside, sizes bounded),
/// keyed by the commit. The local `git` that fetched the commit checked its objects' ids.
pub fn git_record_in<'a, S: Sink>(
    commit: crate::Oid,
    tar: &[u8],
    limits: &Limits,
    out: S,
    alloc: Global,
) -> Result<(S, Made), UnpackError> {
    let limits = &limits.bounded();
    let most = limits.pack.most_bytes;
    let mut source = [0u8; 32];
    for (dst, byte) in source.iter_mut().zip(commit.0.iter()) {
        *dst = *byte;
    }
    let room = u64::try_from(tar.len()).unwrap_or(u64::MAX).min(most);
    let builder = Builder::with_sink(pack::Kind::Git, source, limits.pack, room, out)
        .map_err(UnpackError::Pack)?;
    let mut into = TarInto::new(tar_limits(limits.pack, most, most), builder, None, alloc);
    into.take(tar)?;
    into.finish()
}
