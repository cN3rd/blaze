//! A pinned native input's archive (docs/plan/design/native-inputs.md, D232) into a record:
//! the pin's size and SHA-256 checked on the whole archive before a byte of it is decoded
//! ([`verify`], whose [`Verified`] is the only way into [`record_in`], rule 74), then decoded
//! and read as tar under [`Limits`], every entry placed by the one rule a `.crate`'s are
//! ([`crate::unpack::place`]: under the pin's `top` folder when it names one, no absolute path,
//! no `..`, no link out, no hard link), into a [`pack::Kind::Tree`] record whose source is the
//! archive's SHA-256. Last, the record's tree digest is compared to the pin's: a pin whose
//! tree is still `PENDING` is refused, saying the digest to pin.
//!
//! The record is content-addressed like every other: a caller stores it under
//! [`unit_key`], which is a function of the archive's SHA-256 alone (nothing of the machine),
//! and a script's key holds the record's tree digest. Pure: bytes in, a record or a refusal
//! out. The download is the driver's (an `Effect::Http` of [`url_in`], bounded by the pin's
//! size).
//!
//! Formats, by the archive name's suffix: `.tar`, `.tar.gz`/`.tgz` (flate2, inflated a
//! piece at a time), `.tar.bz2` (bzip2, decoded in bounded pieces)
//! and `.tar.zst` (zstd). `.tar.xz` is refused naming the decoder the tree does not have
//! yet (native-inputs.md, "Open").

// #![blaze::sans_io]

use crate::unpack::Inflate;
use alloc::alloc::Global;
use alloc::collections::TryReserveError;
use alloc::string::String;
use blaze_ids::{ContentId, Hasher};
use blaze_manifest::native::{Archive, TreePin};
use core::fmt::Write as _;

use alloc::string::ToString as _;
use std::io::{Cursor, Read as _};

use crate::pack::{self, Builder, PackRefused, PackView, Sink};
use crate::unpack::{self, Made, PIECE, UnpackError};

/// Every bound of a native input's unpacking (rule 18).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Limits {
    /// The largest archive a pin may name: past it the pin is refused before anything is
    /// fetched.
    pub most_archive: u64,
    /// The record's files (count, bytes, path length).
    pub pack: pack::Limits,
    /// Bytes of the decoded tar.
    pub most_unpacked: u64,
    /// Decoded bytes per archive byte: past it, a bomb.
    pub most_ratio: u64,
}

impl Limits {
    /// For real distributions: CEF's minimal macOS archive is 135 MB and about 400 MB unpacked,
    /// a clang/LLVM release about 1.5 GB and 8 GB unpacked; a million files, 4 KiB paths.
    pub const REAL: Limits = Limits {
        most_archive: 4 << 30,
        pack: pack::Limits { most_files: 1 << 20, most_bytes: 16 << 30, most_path: 4096 },
        most_unpacked: 16 << 30,
        most_ratio: 1032,
    };
}

/// The archive's format, by its name's suffix.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Tar,
    TarGz,
    TarBz2,
    TarZst,
}

impl Format {
    /// The format `name` is, or why it cannot be read.
    pub fn of(name: &str) -> Result<Format, NativeError> {
        match () {
            () if name.ends_with(".tar.gz") || name.ends_with(".tgz") => Ok(Format::TarGz),
            () if name.ends_with(".tar.zst") => Ok(Format::TarZst),
            () if name.ends_with(".tar") => Ok(Format::Tar),
            () if name.ends_with(".tar.bz2") => Ok(Format::TarBz2),
            () if name.ends_with(".tar.xz") => Err(NativeError::NoDecoder {
                format: "xz",
                piece: "an xz/LZMA2 decoder beside flate2",
            }),
            () => Err(NativeError::UnknownFormat),
        }
    }
}

/// Why a native input's archive made no record.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum NativeError {
    /// The pin names an archive larger than [`Limits::most_archive`].
    TooBig {
        pinned: u64,
        most: u64,
    },
    /// The bytes fetched are not the pin's size.
    Size {
        pinned: u64,
        got: u64,
    },
    /// The bytes fetched do not hash to the pin's SHA-256.
    Digest {
        pinned: [u8; 32],
        got: [u8; 32],
    },
    /// A format the tree has no decoder for: which, and the piece that would add it.
    NoDecoder {
        format: &'static str,
        piece: &'static str,
    },
    /// The name ends in none of `.tar`, `.tar.gz`, `.tgz`, `.tar.zst`, `.tar.bz2`, `.tar.xz`.
    UnknownFormat,
    /// Bytes after the one gzip member, or the zstd frames.
    After {
        extra: u64,
    },
    Zstd(alloc::string::String),
    /// The bzip2 streams refused (bytes after the last stream among the causes).
    Bzip2(alloc::string::String),
    Unpack(UnpackError),
    /// The tree unpacked is not the one pinned.
    Tree {
        pinned: [u8; 32],
        got: [u8; 32],
    },
    /// The pin's tree is `PENDING`: the digest computed, to be pinned after a person checks it.
    TreePending {
        got: [u8; 32],
    },
    Alloc(TryReserveError),
}

impl core::fmt::Display for NativeError {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NativeError::TooBig { pinned, most } => {
                write!(
                    out,
                    "{}{}{}{}{}",
                    "the pin names an archive of ",
                    *pinned,
                    " bytes, past the most a native input may be (",
                    *most,
                    ")"
                )?;
            }
            NativeError::Size { pinned, got } => {
                write!(
                    out,
                    "{}{}{}{}{}",
                    "the archive is ",
                    *got,
                    " bytes, the pin says ",
                    *pinned,
                    ": refused before its digest or a byte of it is read"
                )?;
            }
            NativeError::Digest { pinned, got } => {
                write!(out, "{}", "the archive's SHA-256 is ")?;
                write!(out, "{}", const_hex::display(got))?;
                write!(out, "{}", ", the pin says ")?;
                write!(out, "{}", const_hex::display(pinned))?;
                write!(out, "{}", ": refused before a byte of it is unpacked")?;
            }
            NativeError::NoDecoder { format, piece } => {
                write!(
                    out,
                    "{}{}{}{}",
                    "the archive is ",
                    format,
                    "-compressed, which blaze cannot decode yet: the missing piece is ",
                    piece
                )?;
            }
            NativeError::UnknownFormat => {
                _ = write!(
                    out,
                    "{}",
                    "the archive's name ends in none of .tar, .tar.gz, .tgz, .tar.zst, .tar.bz2, .tar.xz"
                )?
            }
            NativeError::After { extra } => {
                _ = write!(out, "{}{}", *extra, " bytes after the archive's compressed stream")?
            }
            NativeError::Zstd(e) => _ = write!(out, "{}{}", "zstd: ", e)?,
            NativeError::Bzip2(e) => _ = write!(out, "{}", e.as_str())?,
            NativeError::Unpack(e) => _ = write!(out, "{}", e)?,
            NativeError::Tree { pinned, got } => {
                write!(out, "{}", "the unpacked tree's digest is ")?;
                write!(out, "{}", const_hex::display(got))?;
                write!(out, "{}", ", the pin says ")?;
                write!(out, "{}", const_hex::display(pinned))?;
            }
            NativeError::TreePending { got } => {
                write!(out, "{}", "the pin's tree is PENDING; the unpacked tree's digest is ")?;
                write!(out, "{}", const_hex::display(got))?;
                write!(out, "{}", " (check what it holds, then pin it as the archive's \"tree\")")?;
            }
            NativeError::Alloc(e) => _ = write!(out, "{}", e)?,
        };
        Ok(())
    }
}

/// The domain of [`unit_key`].
pub const NATIVE_DOMAIN: &str = "blaze-fetch: a native input's files, pack v5";

/// The record's key in the store: the archive's SHA-256 under a domain of its own, so a native
/// input is one record for anyone who pins the same bytes (rule 21: no path, host or time).
pub fn unit_key(sha256: &[u8; 32]) -> ContentId {
    Hasher::new(NATIVE_DOMAIN).part(sha256).finish()
}

/// The archive's URL: `release` then the name percent-encoded (`+` as `%2B`).
pub fn url_in(release: &str, name: &str) -> Result<String, UrlRefused> {
    let mut capacity = release.len();
    // Each name byte expands to at most three ASCII bytes.
    for _ in 0..3 {
        capacity = capacity.checked_add(name.len()).ok_or(UrlRefused::TooLong)?;
    }
    if capacity > 64 << 10 {
        return Err(UrlRefused::TooLong);
    }
    let mut url = String::new();
    url.try_reserve_exact(capacity).map_err(UrlRefused::Reserve)?;
    url.push_str(release);
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                url.push(char::from(byte))
            }
            _ => {
                url.push('%');
                let mut digits = [0u8; 2];
                const_hex::encode_to_slice_upper([byte], &mut digits)
                    .expect("one byte takes two hex digits");
                for digit in digits {
                    url.push(char::from(digit));
                }
            }
        }
    }
    Ok(url)
}

#[derive(Debug)]
pub enum UrlRefused {
    TooLong,
    Reserve(TryReserveError),
}

impl core::fmt::Display for UrlRefused {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooLong => f.write_str("native archive URL exceeds 64 KiB"),
            Self::Reserve(error) => write!(f, "reserving native archive URL: {error}"),
        }
    }
}

impl core::error::Error for UrlRefused {}

/// A pin's archive checked against `limits` before anything is fetched: the most a download of
/// it may take is its pinned size.
pub fn admit(archive: &Archive, limits: &Limits) -> Result<Format, NativeError> {
    let most = limits.most_archive.min(Limits::REAL.most_archive);
    if archive.size > most {
        return Err(NativeError::TooBig { pinned: archive.size, most });
    }
    Format::of(archive.name.as_str())
}

/// Bytes whose size and SHA-256 are the pin's: made only by [`verify`].
pub struct Verified<'b> {
    bytes: &'b [u8],
    sha256: [u8; 32],
}

impl Verified<'_> {
    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }
}

fn check_size(bytes: &[u8], pinned: u64) -> Result<(), NativeError> {
    let got = (bytes.len() as u64);
    if got != pinned {
        return Err(NativeError::Size { pinned, got });
    }
    Ok(())
}

/// `bytes` checked against `archive`'s pin: its format and limit ([`admit`]), then its exact
/// length, then its SHA-256. Nothing of it is decoded here.
pub fn verify<'b>(
    bytes: &'b [u8],
    archive: &Archive,
    limits: &Limits,
) -> Result<Verified<'b>, NativeError> {
    admit(archive, limits)?;
    check_size(bytes, archive.size)?;
    let sha256 = <[u8; 32]>::from(<sha2::Sha256 as sha2::Digest>::digest(bytes));
    if sha256 != archive.sha256 {
        return Err(NativeError::Digest { pinned: archive.sha256, got: sha256 });
    }
    Ok(Verified { bytes, sha256 })
}

/// The record of a verified native archive, written into `out`, its tree compared to the
/// pin's.
pub fn record_in<'a, S: Sink>(
    verified: Verified<'_>,
    archive: &Archive,
    limits: &Limits,
    out: S,
    alloc: Global,
) -> Result<(S, Made), NativeError> {
    let bytes = verified.bytes;
    // The caller can supply a different pin or tighter limits after verification.
    let format = admit(archive, limits)?;
    check_size(bytes, archive.size)?;
    if archive.sha256 != verified.sha256 {
        return Err(NativeError::Digest { pinned: archive.sha256, got: verified.sha256 });
    }
    let most_ratio = limits.most_ratio.min(Limits::REAL.most_ratio);
    let most_unpacked = limits
        .most_unpacked
        .min(Limits::REAL.most_unpacked)
        .min(archive.size.saturating_mul(most_ratio));
    let pack = pack::Limits {
        most_files: limits.pack.most_files.min(Limits::REAL.pack.most_files),
        most_bytes: limits.pack.most_bytes.min(most_unpacked),
        most_path: limits.pack.most_path.min(Limits::REAL.pack.most_path),
    };
    let tar_limits = unpack::tar_limits(pack, pack.most_bytes, most_unpacked);
    let builder = Builder::with_sink(pack::Kind::Tree, verified.sha256, pack, archive.size, out)
        .map_err(|e| NativeError::Unpack(UnpackError::Pack(e)))?;
    let mut into = unpack::TarInto::new(
        tar_limits,
        builder,
        archive.top.as_ref().map(|top| top.as_str()),
        alloc,
    );
    match format {
        Format::Tar if archive.size > most_unpacked => {
            return Err(NativeError::TooBig { pinned: archive.size, most: most_unpacked });
        }
        Format::Tar => into.take(bytes).map_err(NativeError::Unpack)?,
        Format::TarGz => {
            let inflate = Inflate { most_out: most_unpacked, most_ratio, most_header: 4096 };
            unpack::gzip_member(bytes, inflate, |piece| into.take(piece), |why| why).map_err(
                |why| match why {
                    UnpackError::AfterGzip { extra } => NativeError::After { extra },
                    UnpackError::Gzip(_)
                    | UnpackError::Tar(_)
                    | UnpackError::Outside { .. }
                    | UnpackError::HardLink { .. }
                    | UnpackError::Pack(_)
                    | UnpackError::Alloc(_) => NativeError::Unpack(why),
                },
            )?;
        }
        Format::TarBz2 => {
            let mut bzip2 = bzip2::bufread::MultiBzDecoder::new(Cursor::new(bytes));
            let mut piece = [0u8; PIECE];
            let mut produced = 0u64;
            loop {
                let n = bzip2
                    .read(&mut piece)
                    .map_err(|error| NativeError::Bzip2(error.to_string()))?;
                if n == 0 {
                    break;
                }
                produced = produced.checked_add(u64::try_from(n).unwrap_or(u64::MAX)).ok_or_else(
                    || NativeError::Bzip2("bzip2 decoded length overflow".to_string()),
                )?;
                if produced > most_unpacked {
                    return Err(NativeError::Bzip2(
                        "bzip2 decoded output exceeds archive limit".to_string(),
                    ));
                }
                if let Err(error) = into.take(&piece[..n]) {
                    loop {
                        let n = bzip2
                            .read(&mut piece)
                            .map_err(|why| NativeError::Bzip2(why.to_string()))?;
                        if n == 0 {
                            break;
                        }
                        produced =
                            produced.checked_add(u64::try_from(n).unwrap_or(u64::MAX)).ok_or_else(
                                || NativeError::Bzip2("bzip2 decoded length overflow".to_string()),
                            )?;
                        if produced > most_unpacked {
                            return Err(NativeError::Bzip2(
                                "bzip2 decoded output exceeds archive limit".to_string(),
                            ));
                        }
                    }
                    return Err(NativeError::Unpack(error));
                }
            }
            if bzip2.into_inner().position() != u64::try_from(bytes.len()).unwrap_or(u64::MAX) {
                return Err(NativeError::Bzip2("bytes after the last bzip2 stream".to_string()));
            }
        }
        Format::TarZst => {
            // Whole, under the bound: a streaming zstd reader is the "Open" piece of the spec
            // for archives whose tar does not fit the task's frame.
            let most = usize::try_from(most_unpacked).unwrap_or(usize::MAX).min(512 << 20);
            let mut remaining = bytes;
            let mut frames = 0usize;
            while !remaining.is_empty() {
                frames += 1;
                if frames > 1_024 {
                    return Err(NativeError::Zstd("archive exceeds 1024 zstd frames".into()));
                }
                let len =
                    zstd::zstd_safe::find_frame_compressed_size(remaining).map_err(|error| {
                        NativeError::Zstd(zstd::zstd_safe::get_error_name(error).into())
                    })?;
                remaining = remaining
                    .get(len..)
                    .ok_or_else(|| NativeError::Zstd("zstd frame exceeds archive".into()))?;
            }
            let mut decoder = zstd::stream::read::Decoder::new(bytes)
                .map_err(|error| NativeError::Zstd(error.to_string()))?;
            decoder.window_log_max(27).map_err(|error| NativeError::Zstd(error.to_string()))?;
            let mut tar = alloc::vec::Vec::new();
            decoder
                .take(u64::try_from(most).unwrap_or(u64::MAX).saturating_add(1))
                .read_to_end(&mut tar)
                .map_err(|error| NativeError::Zstd(error.to_string()))?;
            if tar.len() > most {
                return Err(NativeError::Zstd("archive exceeds decoded size limit".into()));
            }
            into.take(&tar).map_err(NativeError::Unpack)?;
        }
    }
    let (record, made) = into.finish().map_err(NativeError::Unpack)?;
    let view = PackView::open(record.bytes())
        .map_err(|e: PackRefused| NativeError::Unpack(UnpackError::Pack(e)))?;
    let got = view.tree().0;
    match archive.tree {
        TreePin::Pending => return Err(NativeError::TreePending { got }),
        TreePin::Blake3(pinned) if pinned != got => return Err(NativeError::Tree { pinned, got }),
        TreePin::Blake3(_) => {}
    }
    Ok((record, made))
}

#[cfg(test)]
mod tests;
