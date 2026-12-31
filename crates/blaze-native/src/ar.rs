//! Bounded archive input for native resolution, with `object` providing format decoding.

extern crate alloc;

use alloc::vec::Vec;
use object::read::archive::ArchiveFile;

pub const MOST_MEMBERS: usize = 1 << 16;

pub struct Archive<'a> {
    pub members: Vec<Member<'a>>,
}

pub struct Member<'a> {
    pub name: &'a [u8],
    pub offset: u32,
    pub bytes: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArError {
    NotAnArchive,
    Thin,
    Malformed { at: usize, why: &'static str },
    Parse(object::read::Error),
    TooMany,
}

fn decimal(field: &[u8]) -> Option<usize> {
    let digits = field.strip_suffix(b" ").unwrap_or(field);
    let digits = digits.split(|&b| b == b' ').next()?;
    if digits.is_empty() || field[digits.len()..].iter().any(|&b| b != b' ') {
        return None;
    }
    digits.iter().try_fold(0usize, |n, &b| {
        if !b.is_ascii_digit() {
            return None;
        }
        n.checked_mul(10)?.checked_add(usize::from(b - b'0'))
    })
}

/// The upstream reader checks member bounds and format; enforce the record's
/// byte-contained and canonical-padding requirements before passing it bytes.
fn validate(bytes: &[u8]) -> Result<(), ArError> {
    if bytes.starts_with(b"!<thin>\n") {
        return Err(ArError::Thin);
    }
    if !bytes.starts_with(b"!<arch>\n") {
        return Err(ArError::NotAnArchive);
    }
    if u32::try_from(bytes.len()).is_err() {
        return Err(ArError::Malformed { at: 0, why: "archive exceeds 32-bit member offsets" });
    }
    let mut at = 8;
    let mut long_names: Option<&[u8]> = None;
    while at < bytes.len() {
        let header = bytes
            .get(at..at + 60)
            .ok_or(ArError::Malformed { at, why: "truncated member header" })?;
        if header.get(58..60) != Some(&b"`\n"[..]) {
            return Err(ArError::Malformed { at, why: "invalid member terminator" });
        }
        let size = decimal(&header[48..58])
            .ok_or(ArError::Malformed { at, why: "invalid member size" })?;
        let end = at
            .checked_add(60)
            .and_then(|n| n.checked_add(size))
            .ok_or(ArError::Malformed { at, why: "member size overflow" })?;
        if bytes.get(at + 60..end).is_none() {
            return Err(ArError::Malformed { at, why: "truncated member" });
        }
        let mut raw = &header[..16];
        while let Some(rest) = raw.strip_suffix(b" ") {
            raw = rest;
        }
        let data = &bytes[at + 60..end];
        if raw == b"//" {
            if long_names.is_some() {
                return Err(ArError::Malformed { at, why: "duplicate GNU name table" });
            }
            let table = if data.len() & 1 == 0 && data.ends_with(b"\n\n") {
                &data[..data.len() - 1]
            } else {
                data
            };
            if table
                .split_inclusive(|&b| b == b'\n')
                .any(|entry| entry.len() <= 2 || !entry.ends_with(b"/\n") || entry.contains(&0))
            {
                return Err(ArError::Malformed { at, why: "invalid GNU name table" });
            }
            long_names = Some(table);
        } else if let Some(digits) = raw.strip_prefix(b"#1/") {
            let len =
                decimal(digits).ok_or(ArError::Malformed { at, why: "invalid BSD name length" })?;
            let name =
                data.get(..len).ok_or(ArError::Malformed { at, why: "BSD name exceeds member" })?;
            if name.first() == Some(&0)
                || name
                    .iter()
                    .position(|&b| b == 0)
                    .is_some_and(|first| name[first..].iter().any(|&b| b != 0))
            {
                return Err(ArError::Malformed { at, why: "invalid BSD name padding" });
            }
        } else if raw != b"/" && raw != b"/SYM64/" && raw != b"/<ECSYMBOLS>/" {
            if let Some(digits) = raw.strip_prefix(b"/") {
                let index = decimal(digits)
                    .ok_or(ArError::Malformed { at, why: "invalid GNU name offset" })?;
                let names =
                    long_names.ok_or(ArError::Malformed { at, why: "GNU name without table" })?;
                if (index != 0 && names.get(index - 1) != Some(&b'\n'))
                    || names.get(index..).is_none()
                {
                    return Err(ArError::Malformed {
                        at,
                        why: "GNU name offset is not an entry start",
                    });
                }
            } else if raw.contains(&0) {
                return Err(ArError::Malformed { at, why: "NUL in short name" });
            }
        }
        if size & 1 != 0 && bytes.get(end) != Some(&b'\n') {
            return Err(ArError::Malformed { at, why: "invalid member padding" });
        }
        at = end
            .checked_add(size & 1)
            .ok_or(ArError::Malformed { at, why: "member offset overflow" })?;
    }
    Ok(())
}

pub fn read(bytes: &[u8]) -> Result<Archive<'_>, ArError> {
    validate(bytes)?;
    let archive = ArchiveFile::parse(bytes).map_err(ArError::Parse)?;
    if archive.is_thin() {
        return Err(ArError::Thin);
    }
    let mut members = Vec::new();
    for item in archive.members() {
        let member = item.map_err(ArError::Parse)?;
        let header = member
            .header()
            .ok_or(ArError::Malformed { at: 0, why: "unsupported archive member" })?;
        let mut raw = &header.name[..];
        while let Some(rest) = raw.strip_suffix(b" ") {
            raw = rest;
        }
        let name = if !raw.starts_with(b"#1/") && !raw.starts_with(b"/") && !raw.ends_with(b"/") {
            raw
        } else {
            member.name()
        };
        if [
            b"/".as_slice(),
            b"/SYM64/",
            b"//",
            b"__.SYMDEF",
            b"__.SYMDEF SORTED",
            b"__.SYMDEF_64",
            b"__.SYMDEF_64 SORTED",
        ]
        .contains(&name)
        {
            continue;
        }
        if members.len() >= MOST_MEMBERS {
            return Err(ArError::TooMany);
        }
        let (data_offset, _) = member.file_range();
        let extended_name = if header.name.starts_with(b"#1/") {
            decimal(&header.name[3..])
                .ok_or(ArError::Malformed { at: 0, why: "invalid BSD name length" })?
        } else {
            0
        };
        let offset = data_offset
            .checked_sub(60 + extended_name as u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ArError::Malformed { at: 0, why: "member header offset overflow" })?;
        if name.is_empty() || name.contains(&0) {
            return Err(ArError::Malformed { at: offset as usize, why: "invalid member name" });
        }
        members.push(Member { name, offset, bytes: member.data(bytes).map_err(ArError::Parse)? });
    }
    Ok(Archive { members })
}
