// adapted from makepad/relax (MIT), libs/relax/base/src/git/unpack.rs
//! Checked pack entry headers, zlib streams, and deltas for local git object reads.

use crate::git_store::oid::Oid;
use std::collections::TryReserveError;
use std::io::Read as _;

/// Why a pack was refused.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PackWhy {
    /// Shorter than a header and a trailer.
    Short,
    Magic,
    Version {
        version: u32,
    },
    /// The entry count cannot fit, or an entry header is truncated or too large.
    Header,
    Type {
        number: u8,
    },
    ObjectOver {
        size: u64,
        most: u64,
    },
    Inflate(InflateFailure),
    /// An entry inflated to other than the size its header says.
    Size {
        declared: u64,
        got: u64,
    },
    /// An offset delta's base is not the start of an earlier entry.
    BaseOffset {
        back: u64,
    },
    Delta(DeltaWhy),
    /// A reference delta's base is not in the pack (a thin pack, never asked for).
    MissingBase {
        base: Oid,
    },
    Alloc(TryReserveError),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InflateFailure {
    Invalid,
    Dictionary { adler32: u32 },
    Truncated,
    OutputOver { most: u64 },
}

impl core::fmt::Display for InflateFailure {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid => f.write_str("invalid zlib stream"),
            Self::Dictionary { adler32 } => {
                write!(f, "zlib stream requires dictionary {adler32:08x}")
            }
            Self::Truncated => f.write_str("truncated zlib stream"),
            Self::OutputOver { most } => write!(f, "zlib stream inflated beyond {most} bytes"),
        }
    }
}

fn inflate_failure(error: &flate2::DecompressError) -> InflateFailure {
    match error.needs_dictionary() {
        Some(adler32) => InflateFailure::Dictionary { adler32 },
        None => InflateFailure::Invalid,
    }
}

pub(crate) fn inflate_io_failure(error: &std::io::Error) -> InflateFailure {
    error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<flate2::DecompressError>())
        .map(inflate_failure)
        .unwrap_or_else(|| match error.kind() {
            std::io::ErrorKind::UnexpectedEof => InflateFailure::Truncated,
            _ => InflateFailure::Invalid,
        })
}

/// Why a delta did not apply.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeltaWhy {
    Truncated,
    /// The delta's base size is not its base's.
    BaseSize {
        declared: u64,
        base: u64,
    },
    /// A copy reaches past its base.
    CopyPast {
        end: u64,
        base: u64,
    },
    /// Opcode 0, reserved.
    Reserved,
    /// The result is not the size the delta declares.
    Result {
        declared: u64,
        got: u64,
    },
}

fn object_len(size: u64) -> Result<usize, PackWhy> {
    match usize::try_from(size) {
        Ok(len) => Ok(len),
        Err(_) => Err(PackWhy::ObjectOver { size, most: (usize::MAX as u64) }),
    }
}

/// Validate the declared size before either caller allocates an output buffer.
pub(crate) fn inflated_len(input: &[u8], raw: u64) -> Result<usize, PackWhy> {
    if raw > (input.len() as u64).saturating_mul(1032) {
        return Err(PackWhy::Header);
    }
    object_len(raw)
}

/// The zlib stream at the start of `input` inflated into all of `out`, no byte more or fewer:
/// returns the stream's length.
pub(super) fn inflate_into(input: &[u8], out: &mut [u8]) -> Result<usize, PackWhy> {
    let declared = out.len() as u64;
    let mut zlib = flate2::bufread::ZlibDecoder::new(input);
    let mut got = 0;
    {
        let mut bounded = zlib.by_ref().take(declared.saturating_add(1));
        while got < out.len() {
            let read = bounded
                .read(&mut out[got..])
                .map_err(|e| PackWhy::Inflate(inflate_io_failure(&e)))?;
            if read == 0 {
                break;
            }
            got += read;
        }
        if got == out.len() {
            let mut extra = [0u8; 1];
            if bounded.read(&mut extra).map_err(|e| PackWhy::Inflate(inflate_io_failure(&e)))? != 0
            {
                return Err(PackWhy::Inflate(InflateFailure::OutputOver { most: declared }));
            }
        }
    }
    if got != out.len() {
        return Err(PackWhy::Size { declared, got: (got as u64) });
    }
    let used = input.len().checked_sub(zlib.into_inner().len()).ok_or(PackWhy::Header)?;
    if used == 0 || used > input.len() {
        return Err(PackWhy::Header);
    }
    Ok(used)
}

/// An entry's type and inflated size.
pub(crate) fn entry_header(pack: &[u8], pos: &mut usize) -> Option<(u8, u64)> {
    let mut byte = *pack.get(*pos)?;
    *pos += 1;
    let number = (byte >> 4) & 7;
    let mut size = u64::from(byte & 15);
    let mut shift = 4u32;
    while byte & 0x80 != 0 {
        byte = *pack.get(*pos)?;
        *pos += 1;
        if shift >= 64 || u64::from(byte & 0x7f) > (u64::MAX >> shift) {
            return None;
        }
        size |= u64::from(byte & 0x7f) << shift;
        shift += 7;
    }
    Some((number, size))
}

/// An offset delta's distance back to its base.
pub(crate) fn ofs_back(pack: &[u8], pos: &mut usize) -> Option<u64> {
    let mut byte = *pack.get(*pos)?;
    *pos += 1;
    let mut back = u64::from(byte & 0x7f);
    while byte & 0x80 != 0 {
        byte = *pack.get(*pos)?;
        *pos += 1;
        back = back.checked_add(1)?.checked_mul(128)? | u64::from(byte & 0x7f);
    }
    Some(back)
}

/// A delta's size varint: unsigned LEB128. The entry header's size
/// and the offset delta's distance above are git's own forms, not LEB128.
fn delta_size(delta: &[u8], pos: &mut usize) -> Result<u64, PackWhy> {
    // DeltaWhy has one malformed-varint diagnosis. Keep the wire error stable
    // for both incomplete and overlong headers.
    let rest = delta.get(*pos..).ok_or(PackWhy::Delta(DeltaWhy::Truncated))?;
    let mut input = &rest[..rest.len().min(10)];
    let value =
        leb128::read::unsigned(&mut input).map_err(|_| PackWhy::Delta(DeltaWhy::Truncated))?;
    *pos += rest.len().min(10) - input.len();
    Ok(value)
}

/// Apply `delta` to `base`, emitting only chunks within the declared size.
pub(crate) fn apply(
    base: &[u8],
    delta: &[u8],
    most: u64,
    mut emit: impl FnMut(&[u8]) -> Result<(), TryReserveError>,
) -> Result<(), PackWhy> {
    let delta_why = PackWhy::Delta;
    let mut pos = 0;
    let declared = delta_size(delta, &mut pos)?;
    let base_len = base.len() as u64;
    if declared != base_len {
        return Err(delta_why(DeltaWhy::BaseSize { declared, base: base_len }));
    }
    let size = delta_size(delta, &mut pos)?;
    if size > most {
        return Err(PackWhy::ObjectOver { size, most });
    }
    // Grow only as validated instructions emit bytes.
    let max_len = isize::MAX.cast_unsigned() as u64;
    if size > max_len {
        return Err(PackWhy::ObjectOver { size, most: max_len });
    }
    let byte = |pos: &mut usize| -> Result<u64, PackWhy> {
        let b = *delta.get(*pos).ok_or(delta_why(DeltaWhy::Truncated))?;
        *pos += 1;
        Ok(u64::from(b))
    };
    let mut got = 0u64;
    while pos < delta.len() {
        let op = delta[pos];
        pos += 1;
        let chunk = if op & 0x80 != 0 {
            let mut offset = 0u64;
            let mut len = 0u64;
            for i in 0..4 {
                if op & (1 << i) != 0 {
                    offset |= byte(&mut pos)? << (8 * i);
                }
            }
            for i in 0..3 {
                if op & (0x10 << i) != 0 {
                    len |= byte(&mut pos)? << (8 * i);
                }
            }
            if len == 0 {
                len = 0x10000;
            }
            let end = offset + len;
            if end > base_len {
                return Err(delta_why(DeltaWhy::CopyPast { end, base: base_len }));
            }
            &base[object_len(offset)?..object_len(end)?]
        } else if op > 0 {
            let insert =
                delta.get(pos..pos + usize::from(op)).ok_or(delta_why(DeltaWhy::Truncated))?;
            pos += usize::from(op);
            insert
        } else {
            return Err(delta_why(DeltaWhy::Reserved));
        };
        got += chunk.len() as u64;
        if got > size {
            return Err(delta_why(DeltaWhy::Result { declared: size, got }));
        }
        emit(chunk).map_err(PackWhy::Alloc)?;
    }
    if got != size {
        return Err(delta_why(DeltaWhy::Result { declared: size, got }));
    }
    Ok(())
}
