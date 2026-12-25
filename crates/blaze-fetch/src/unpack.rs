//! A verified archive into a record ([`crate::pack`]): pure functions, bytes in and bytes
//! out, each held to [`Limits`] before it writes a byte past them, each writing every file's
//! bytes once, straight into the record.
//!
//! - [`crate_record`]: a `.crate` whose SHA-256 is compared to the lock's before decoding.
//!   It is inflated a piece at a time (flate2 gzip, bounded in output and ratio) and
//!   each piece read as tar (blaze-tar: checksums, no absolute path or `..`, no device, links
//!   only inside, sizes bounded) into the record, so no whole tar is ever held. Every entry
//!   must lie under `name-version/`, which is stripped. A hard link is refused; a symbolic link
//!   is kept when its target stays inside the folder.
//! - [`git_record_in`]: the tar `git archive` wrote for one pinned commit, placed as a crate's
//!   entries are, the record keyed by the commit id.

#![blaze::sans_io]

use blaze_own::cap::BTreeMapCompat;
use blaze_own::cap::VecCompat;
use std::io::Read as _;
use blaze_own::cap::{String as CapString, Vec as CapVec};
use blaze_own::{Alloc, AllocFailure, DropWith, Int as _, LinearGuard, Vec};
use blaze_tar::{Event, Kind as TarKind, Links, Reader};
use blaze_text::{Put, PutDisplay as _, Show, Writes as _};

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
    AfterGzip { extra: u64 },
    Tar(blaze_tar::Error),
    /// An entry that is not under the crate's `name-version/` folder.
    Outside { path: Cut },
    HardLink { path: Cut },
    Pack(PackRefused),
    Alloc(AllocFailure),
}

impl UnpackError {
    /// Whether this refusal was caused by heap allocation exhaustion rather than malformed or
    /// missing archive/repository data.
    pub fn is_alloc(&self) -> bool {
        match self {
            UnpackError::Alloc(_)
            | UnpackError::Pack(PackRefused::Alloc(_))
            => true,
            UnpackError::Gzip(_) => false,
            UnpackError::Tar(e) => matches!(e.why, blaze_tar::Why::Reserve { .. }),
            UnpackError::AfterGzip { .. }
            | UnpackError::Outside { .. }
            | UnpackError::HardLink { .. }
            | UnpackError::Pack(_)
            => false,
        }
    }
}

impl Show for UnpackError {
    fn show<P: Put + ?Sized>(&self, out: &mut P) {
        match self {
            UnpackError::Gzip(e) => out.str("gzip: ").put_display(e),
            UnpackError::AfterGzip { extra } => out.int(*extra).str(" bytes after the gzip member"),
            UnpackError::Tar(e) => out.str("tar: ").put_display(e),
            UnpackError::Outside { path } => out.str("the entry ").show(path).str(" is outside the crate's folder"),
            UnpackError::HardLink { path } => out.str("the entry ").show(path).str(" is a hard link, which a crate does not hold"),
            UnpackError::Pack(why) => out.str("the record: ").show(why),
            UnpackError::Alloc(e) => out.put_display(e),
        };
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
    let inflated = limits.most_inflated.min(archive.len().widen_to::<u64>().saturating_mul(limits.most_ratio));
    let most = inflated.saturating_mul(2).saturating_add((pack::HEADER + pack::FOOTER).widen_to());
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
    alloc: Alloc<'a>,
) -> Result<(Vec<u8, Alloc<'a>>, Made), UnpackError> {
    crate_record_in(name, version, sha256, archive, limits, Vec::new_in(alloc), alloc)
}

/// [`crate_record`], written into `out`: a reservation's bytes ([`pack::Fixed`]) or the heap.
pub fn crate_record_in<'a, S: Sink>(
    name: &str,
    version: &str,
    sha256: [u8; 32],
    archive: &[u8],
    limits: &Limits,
    out: S,
    alloc: Alloc<'a>,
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
        if got != sha256 && !planted(Plant::StoreBeforeChecksum)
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
    alloc: Alloc<'a>,
) -> Result<(S, Made), UnpackError> {
    let VerifiedCrate { archive, sha256 } = verified;
    let limits = &limits.bounded();
    let planted_size = planted(Plant::SizeFromWire);
    let inflate = Inflate { most_out: limits.most_inflated, most_ratio: limits.most_ratio, most_header: 4096 };
    let most_entry = if planted_size { u64::MAX } else { limits.pack.most_bytes };
    let tar_limits = tar_limits(limits.pack, most_entry, most_entry);
    // The tar's size as the gzip trailer states it (ISIZE, mod 2^32), untrusted: only a hint
    // for the record's room, held before anything is reserved to the inflate's own bounds (the
    // limit, and the ratio times the archive's length), so a lie costs no more than a true
    // archive at those bounds could. A trailer that disagrees with the length inflated is
    // refused by the gzip reader (`Why::Size`) before the record is finished, so nothing is
    // stored; a short lie only costs a regrowth.
    let room = if planted_size {
        gzip_stated_size(archive)
    } else {
        crate_room(archive, limits).stated
    };
    let builder =
        Builder::with_sink_planted(pack::Kind::Crate, sha256, limits.pack, room, out, alloc, planted_size)
            .map_err(UnpackError::Pack)?;
    let reader = Reader::new(tar_limits);
    // The folder every entry is under: `name-version/`.
    let capacity = [name.len(), version.len()].into_iter().try_fold(1usize, |len, additional| {
        len.checked_add(additional).ok_or(UnpackError::Alloc(AllocFailure::CapacityOverflow {
            what: "crate folder", len, additional,
        }))
    })?;
    if capacity > usize::from(limits.pack.most_path) || name.contains('/') || version.contains('/') {
        return Err(UnpackError::Outside { path: Cut::of(name.as_bytes()) });
    }
    let mut top = { <CapString as blaze_own::cap::TryAlloc>::try_reserved(capacity) }.map_err(blaze_own::AllocFailure::from).map_err(UnpackError::Alloc)?;
    Ok::<_, blaze_own::AllocFailure>(top.push_str(name)).map_err(UnpackError::Alloc)?;
    top.push('-');
    Ok::<_, blaze_own::AllocFailure>(top.push_str(version)).map_err(UnpackError::Alloc)?;
    let mut into = TarInto::new(reader, builder, Some(top.as_str()));
    gzip_member(archive, inflate, |piece| into.take(piece), |why| why)?;
    into.finish()
}

const MAX_META: u32 = 64 << 10;

pub(crate) fn tar_limits(pack: pack::Limits, most_entry: u64, most_total: u64) -> blaze_tar::Limits {
    blaze_tar::Limits {
        most_path: u32::from(pack.most_path),
        most_meta: MAX_META,
        most_entry,
        most_total,
        most_entries: pack.most_files.saturating_mul(2).saturating_add(64),
        links: Links::Inside,
    }
}

/// Consume exactly one gzip member. Even after the tar ends, verify the member's trailer.
fn bounded_gzip_header(input: &[u8], most: u32) -> bool {
    let Some(header) = input.get(..usize::try_from(most).unwrap_or(usize::MAX).min(input.len())) else {
        return false;
    };
    let Some(&flags) = header.get(3) else { return false };
    if header.len() < 10 || flags & 0xe0 != 0 {
        return false;
    }
    let mut at = 10usize;
    if flags & 4 != 0 {
        let Some(extra_len) = header.get(at..at + 2) else { return false };
        at = at.saturating_add(2).saturating_add(usize::from(u16::from_le_bytes([extra_len[0], extra_len[1]])));
        if at > header.len() { return false; }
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
        u64::try_from(archive.len()).unwrap_or(u64::MAX)
            .saturating_mul(inflate.most_ratio).saturating_add(4096),
    );
    let mut gzip = flate2::bufread::GzDecoder::new(archive);
    let mut piece = [0u8; PIECE];
    let mut written = 0u64;
    loop {
        let mut filled = 0;
        while filled < piece.len() {
            let n = gzip.by_ref().take(most.saturating_sub(written).saturating_add(1))
                .read(&mut piece[filled..]).map_err(|e| error(UnpackError::Gzip(e.kind())))?;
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

/// The tar of a crate or native input, read into a builder piece by piece.
pub(crate) struct TarInto<'a, 't, S: Sink> {
    reader: Reader,
    builder: Builder<'a, S>,
    top: Option<&'t str>,
    keeping: bool,
    ended: bool,
}

impl<'a, 't, S: Sink> TarInto<'a, 't, S> {
    pub(crate) fn new(reader: Reader, builder: Builder<'a, S>, top: Option<&'t str>) -> Self {
        Self { reader, builder, top, keeping: false, ended: false }
    }

    pub(crate) fn finish(self) -> Result<(S, Made), UnpackError> {
        self.reader.finish().map_err(UnpackError::Tar)?;
        finish_record(self.builder)
    }

    pub(crate) fn take(&mut self, mut bytes: &[u8]) -> Result<(), UnpackError> {
        while !self.ended && !bytes.is_empty() {
            let step = self.reader.step(bytes).map_err(UnpackError::Tar)?;
            bytes = bytes.get(step.consumed..).ok_or(UnpackError::Pack(PackRefused::Form {
                why: "tar reader consumed beyond input",
            }))?;
            match step.event {
                None => break,
                Some(Event::End) => self.ended = true,
                Some(Event::Data { bytes: data, .. }) => {
                    if self.keeping {
                        self.builder.append(data).map_err(UnpackError::Pack)?;
                    }
                }
                Some(Event::Entry(entry)) => self.keeping = place(&mut self.builder, &entry, self.top)?,
            }
        }
        Ok(())
    }
}

fn finish_record<S: Sink>(builder: Builder<'_, S>) -> Result<(S, Made), UnpackError> {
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

fn check_target(path: &str, bytes: &[u8]) -> Result<(), UnpackError> {
    let outside = || UnpackError::Outside { path: Cut::of(path.as_bytes()) };
    let target = core::str::from_utf8(bytes).map_err(|cause| UnpackError::Pack(PackRefused::PathEncoding(cause)))?;
    // The tar reader and pack builder resolve leading parents against the link's
    // directory. Apply filename restrictions only to named target components.
    if target.is_empty() || target.starts_with('/')
        || target.split('/').any(|part| !matches!(part, "" | "." | "..") && crate::tree::bad_path(part).is_some())
    {
        return Err(outside());
    }
    Ok(())
}

fn pax_number(bytes: &[u8], why: &'static str) -> Result<u64, UnpackError> {
    let invalid = UnpackError::Pack(PackRefused::Form { why });
    let digits = bytes.strip_prefix(b"+").unwrap_or(bytes);
    if digits.is_empty() {
        return Err(invalid);
    }
    digits.iter().try_fold(0u64, |value, &byte| {
        let digit = byte.checked_sub(b'0').filter(|&n| n < 10)?;
        value.checked_mul(10)?.checked_add(u64::from(digit))
    }).ok_or(invalid)
}

/// The tar reader removes trailing slashes before reporting entries. Follow only the
/// framing of bytes it has already checked to retain the effective name's final slash.
/// File payloads and padding are skipped, even across gzip output boundaries.
struct TarNameSuffix<'a> {
    header: [u8; 512],
    have: usize,
    skip: u64,
    meta: &'a mut CapVec<u8>,
    remaining: usize,
    long_slash: Option<bool>,
    pax_size: Option<u64>,
    slash: bool,
}

impl TarNameSuffix<'_> {
    fn take(&mut self, mut bytes: &[u8]) -> Result<(), UnpackError> {
        let bad_frame = || UnpackError::Pack(PackRefused::Form { why: "tar framing offset out of bounds" });
        while !bytes.is_empty() {
            if self.remaining != 0 {
                let n = self.remaining.min(bytes.len());
                let part = bytes.get(..n).ok_or_else(bad_frame)?;
                self.meta.try_extend_from_slice(part).map_err(UnpackError::Alloc)?;
                self.remaining -= n;
                bytes = bytes.get(n..).ok_or_else(bad_frame)?;
                if self.remaining == 0 {
                    if self.header.get(156) == Some(&b'L') {
                        self.long_slash = Some(Self::ends_in_slash(self.meta.as_slice()));
                    } else {
                        let mut data = self.meta.as_slice();
                        while !data.is_empty() {
                            let bad = || UnpackError::Outside { path: Cut::of(data) };
                            let space = data.iter().position(|&b| b == b' ').ok_or_else(bad)?;
                            let len = pax_number(data.get(..space).ok_or_else(bad)?, "invalid PAX record length")?;
                            let len = usize::try_from(len).map_err(|cause| UnpackError::Pack(
                                PackRefused::Integer { field: "PAX record length", cause },
                            ))?;
                            let record = data.get(space + 1..len.saturating_sub(1)).ok_or_else(bad)?;
                            if let Some(path) = record.strip_prefix(b"path=") {
                                self.long_slash = Some(path.ends_with(b"/"));
                            } else if let Some(size) = record.strip_prefix(b"size=") {
                                self.pax_size = Some(pax_number(size, "invalid PAX size")?);
                            }
                            data = data.get(len..).ok_or_else(bad)?;
                        }
                    }
                }
            } else if self.skip != 0 {
                let n = usize::try_from(self.skip).unwrap_or(usize::MAX).min(bytes.len());
                self.skip -= n.widen_to::<u64>();
                bytes = bytes.get(n..).ok_or_else(bad_frame)?;
            } else {
                let dest = self.header.get_mut(self.have..).ok_or_else(bad_frame)?;
                let n = dest.len().min(bytes.len());
                let part = bytes.get(..n).ok_or_else(bad_frame)?;
                dest.get_mut(..n).ok_or_else(bad_frame)?.copy_from_slice(part);
                self.have += n;
                bytes = bytes.get(n..).ok_or_else(bad_frame)?;
                if self.have == self.header.len() {
                    self.have = 0;
                    let h = &self.header;
                    let name = h.get(..100).ok_or_else(bad_frame)?;
                    let kind = *h.get(156).ok_or_else(bad_frame)?;
                    let field = h.get(124..136).ok_or_else(bad_frame)?;
                    let (&first, rest) = field.split_first().ok_or_else(bad_frame)?;
                    // The reader checked the size field (octal or positive base-256).
                    let mut size = if first & 128 != 0 {
                        rest.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b))
                    } else {
                        field.iter().filter(|b| b.is_ascii_digit())
                            .fold(0u64, |v, &b| (v << 3) | u64::from(b - b'0'))
                    };
                    if !matches!(kind, b'L' | b'K' | b'x' | b'g') {
                        self.slash = self.long_slash.take().unwrap_or_else(|| {
                            Self::ends_in_slash(name)
                                || (name.first() == Some(&0) && h.get(257..263) == Some(b"ustar\0".as_slice())
                                    && h.get(345).is_some_and(|&byte| byte != 0))
                        });
                        size = self.pax_size.take().unwrap_or(size);
                    }
                    self.skip = (512 - size % 512) % 512;
                    if matches!(kind, b'L' | b'x') {
                        if size > u64::from(MAX_META) {
                            return Err(UnpackError::Outside { path: Cut::of(name) });
                        }
                        self.meta.clear();
                        self.remaining = usize::try_from(size).map_err(|cause| UnpackError::Pack(
                            PackRefused::Integer { field: "tar metadata length", cause },
                        ))?;
                        if self.remaining == 0 && kind == b'L' {
                            self.long_slash = Some(false);
                        }
                    } else {
                        self.skip = self.skip.saturating_add(size);
                    }
                }
            }
        }
        Ok(())
    }

    fn ends_in_slash(name: &[u8]) -> bool {
        let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
        name.get(..end).is_some_and(|path| path.ends_with(b"/"))
    }
}

/// Streams a single-member `.tar.gz` archive (such as a GitHub codeload commit tarball), stripping
/// its shared top-level directory component (`<repo>-<sha>/`), enforcing [`Limits`], and rejecting
/// path traversal (`..`, absolute paths, inconsistent top-level folders, hard links, and symlinks
/// escaping the stripped root).
pub fn stream_tar_gz_strip_first<'a, E, F>(
    archive: &[u8],
    limits: &Limits,
    alloc: Alloc<'a>,
    on_event: &mut F,
) -> Result<Made, TarGzError<E>>
where
    F: FnMut(TarGzEvent<'_>) -> Result<(), E>,
{
    let limits = &limits.bounded();
    let inflate = Inflate { most_out: limits.most_inflated, most_ratio: limits.most_ratio, most_header: 4096 };
    let tar_limits = tar_limits(limits.pack, limits.pack.most_bytes, limits.pack.most_bytes);
    let mut reader = Reader::new(tar_limits);
    let mut top_folder = CapVec::new();
    let mut meta = CapVec::new();
    let mut suffix = TarNameSuffix {
        header: [0; 512], have: 0, skip: 0, meta: &mut meta, remaining: 0,
        long_slash: None, pax_size: None, slash: false,
    };
    // The tar reader checks exact duplicates. Also reject aliases before the callback
    // can materialize them on a case- or normalization-insensitive volume.
    let mut spellings = CapVec::new();
    let mut components: blaze_own::BTreeMap<_, (usize, core::ops::Range<usize>), _> =
        blaze_own::BTreeMap::new_in(alloc);
    let mut path_bytes = 0usize;
    let mut in_file = false;
    let mut ended = false;
    let mut files = 0u32;
    let mut total_bytes = 0u64;

    gzip_member(archive, inflate, |piece| {
        let mut remaining = piece;
        while !ended && !remaining.is_empty() {
            let step = reader.step(remaining).map_err(|e| TarGzError::Unpack(UnpackError::Tar(e)))?;
            let bad_length = || TarGzError::Unpack(UnpackError::Pack(PackRefused::Form {
                why: "tar reader consumed beyond input",
            }));
            let consumed = remaining.get(..step.consumed).ok_or_else(bad_length)?;
            remaining = remaining.get(step.consumed..).ok_or_else(bad_length)?;
            ({ suffix.take(consumed) }).map_err(TarGzError::Unpack)?;
            match step.event {
                None => break,
                Some(Event::End) => {
                    if in_file {
                        on_event(TarGzEvent::FileEnd).map_err(TarGzError::Callback)?;
                        in_file = false;
                    }
                    ended = true;
                }
                Some(Event::Data { bytes, .. }) => {
                    if in_file && !bytes.is_empty() {
                        on_event(TarGzEvent::FileData { bytes }).map_err(TarGzError::Callback)?;
                    }
                }
                Some(Event::Entry(entry)) => {
                    if in_file {
                        on_event(TarGzEvent::FileEnd).map_err(TarGzError::Callback)?;
                        in_file = false;
                    }
                    let outside = || TarGzError::Unpack(UnpackError::Outside { path: Cut::of(entry.path.as_bytes()) });
                    if suffix.slash && matches!(entry.kind, TarKind::File | TarKind::Symlink { .. }) {
                        return Err(outside());
                    }
                    if crate::tree::bad_path(entry.path).is_some() {
                        return Err(outside());
                    }
                    let (first, rest) = match entry.path.split_once('/') {
                        Some((head, tail)) => (head, tail),
                        None => (entry.path, ""),
                    };
                    if first.is_empty() || first == "." || first == ".." {
                        return Err(outside());
                    }
                    // The first component was checked nonempty above.
                    if top_folder.is_empty() {
                        ({ top_folder.try_extend_from_slice(first.as_bytes()) })
                            .map_err(|e| TarGzError::Unpack(UnpackError::Alloc(e)))?;
                    } else if top_folder.as_slice() != first.as_bytes() {
                        return Err(outside());
                    }
                    let rel = match entry.kind {
                        TarKind::Dir => rest.strip_suffix('/').unwrap_or(rest),
                        TarKind::File | TarKind::Symlink { .. } | TarKind::HardLink { .. } => rest,
                    };
                    path_bytes = path_bytes.saturating_add(rel.len());
                    if path_bytes > crate::tree::MAX_PATH_BYTES {
                        return Err(outside());
                    }
                    let mut parent = 0usize;
                    for part in rel.split('/').filter(|part| !part.is_empty()) {
                        let folded = blaze_pack::tree::fold_in(part, alloc)
                            .map_err(|e| TarGzError::Unpack(UnpackError::Alloc(e)))?;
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
                            ({ spellings.try_extend_from_slice(part.as_bytes()) })
                                .map_err(|e| TarGzError::Unpack(UnpackError::Alloc(e)))?;
                            components.insert(key, (parent, start..spellings.len()));
                        }
                    }
                    let mut count_file = || {
                        files = files.checked_add(1).filter(|&n| n <= limits.pack.most_files)
                            .ok_or(TarGzError::Unpack(UnpackError::Pack(PackRefused::FilesOver {
                                most: limits.pack.most_files,
                            })))?;
                        Ok::<(), TarGzError<E>>(())
                    };
                    match entry.kind {
                        TarKind::Dir => {
                            if !rel.is_empty() {
                                on_event(TarGzEvent::Dir { path: rel }).map_err(TarGzError::Callback)?;
                            }
                        }
                        TarKind::File => {
                            if rel.is_empty() {
                                return Err(outside());
                            }
                            count_file()?;
                            total_bytes = total_bytes
                                .checked_add(entry.size)
                                .filter(|&n| n <= limits.pack.most_bytes)
                                .ok_or(TarGzError::Unpack(UnpackError::Pack(PackRefused::BytesOver {
                                    most: limits.pack.most_bytes,
                                })))?;
                            on_event(TarGzEvent::FileStart { path: rel, mode: entry.mode, size: entry.size })
                                .map_err(TarGzError::Callback)?;
                            in_file = true;
                        }
                        TarKind::Symlink { target, resolved } => {
                            check_target(rel, target.as_bytes()).map_err(TarGzError::Unpack)?;
                            let stays = resolved == first
                                || resolved.strip_prefix(first).is_some_and(|r| r.starts_with('/'));
                            if !stays || rel.is_empty() {
                                return Err(outside());
                            }
                            count_file()?;
                            on_event(TarGzEvent::Symlink { path: rel, target }).map_err(TarGzError::Callback)?;
                        }
                        TarKind::HardLink { .. } => {
                            return Err(TarGzError::Unpack(UnpackError::HardLink {
                                path: Cut::of(entry.path.as_bytes()),
                            }));
                        }
                    }
                }
            }
        }
        Ok(())
    }, TarGzError::Unpack)?;
    reader.finish().map_err(|e| TarGzError::Unpack(UnpackError::Tar(e)))?;
    if in_file {
        on_event(TarGzEvent::FileEnd).map_err(TarGzError::Callback)?;
    }
    Ok(Made { files, bytes: total_bytes })
}

/// One tar entry into `builder`, the one rule of every archive a record is made from (a
/// `.crate`, a native input's tar): with `folder`, every entry must lie under it and it is
/// stripped; without, the entries' own paths are kept (blaze-tar has already refused absolute
/// paths, `..` and links leaving the archive). A file is begun (its bytes follow, so `true`
/// is returned: keep the data events), a symbolic link kept when its target stays inside, a
/// folder passed over, and a hard link refused.
pub(crate) fn place<S: Sink>(builder: &mut Builder<'_, S>, entry: &blaze_tar::Entry<'_>, folder: Option<&str>) -> Result<bool, UnpackError> {
    let outside = || UnpackError::Outside { path: Cut::of(entry.path.as_bytes()) };
    if !entry.path.is_empty() && crate::tree::bad_path(entry.path).is_some() {
        return Err(outside());
    }
    let inside = match folder {
        None => Some(entry.path),
        Some(folder) if entry.path == folder => Some(""),
        Some(folder) => entry.path.strip_prefix(folder).and_then(|rest| rest.strip_prefix('/')),
    };
    let path = match inside {
        Some(path) => path,
        None if planted(Plant::EntryOutside) => entry.path,
        None => return Err(outside()),
    };
    match entry.kind {
        TarKind::Dir => Ok(false),
        TarKind::File => {
            if path.is_empty() {
                return Err(outside());
            }
            let mode = if entry.mode & 0o111 != 0 { Mode::Exec } else { Mode::File };
            builder.begin(path, mode, entry.size).map_err(UnpackError::Pack)?;
            Ok(true)
        }
        TarKind::Symlink { target, resolved } => {
            let stays = match folder {
                None => true,
                Some(folder) => resolved == folder || resolved.strip_prefix(folder).is_some_and(|r| r.starts_with('/')),
            };
            if !stays || path.is_empty() {
                return Err(outside());
            }
            check_target(path, target.as_bytes())?;
            builder.file(path, Mode::Link, target.as_bytes()).map_err(UnpackError::Pack)?;
            Ok(false)
        }
        TarKind::HardLink { .. } => Err(UnpackError::HardLink { path: Cut::of(entry.path.as_bytes()) }),
    }
}

/// The record of git commit `commit` from `tar`, the tree `git archive <commit>` wrote: every
/// entry placed as a crate's is (no absolute path or `..`, links only inside, sizes bounded),
/// keyed by the commit. The local `git` that fetched the commit checked its objects' ids.
pub fn git_record_in<'a, S: Sink>(
    commit: crate::Oid,
    tar: &[u8],
    limits: &Limits,
    out: S,
    alloc: Alloc<'a>,
) -> Result<(S, Made), UnpackError> {
    let limits = &limits.bounded();
    let most = limits.pack.most_bytes;
    let mut source = [0u8; 32];
    for (dst, byte) in source.iter_mut().zip(commit.0.iter()) {
        *dst = *byte;
    }
    let room = u64::try_from(tar.len()).unwrap_or(u64::MAX).min(most);
    let builder = Builder::with_sink(pack::Kind::Git, source, limits.pack, room, out, alloc).map_err(UnpackError::Pack)?;
    let mut into = TarInto::new(Reader::new(tar_limits(limits.pack, most, most)), builder, None);
    into.take(tar)?;
    into.finish()
}
