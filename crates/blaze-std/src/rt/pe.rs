use core::mem::size_of;

fn u32_to_usize(value: u32) -> usize { usize::try_from(value).unwrap_or(usize::MAX) }

pub const PE_DOS_SIGNATURE: u16 = 0x5A4D;
/// `IMAGE_NT_SIGNATURE` (`"PE\0\0"`, winnt.h).
pub const PE_NT_SIGNATURE: u32 = 0x0000_4550;
/// `IMAGE_NT_OPTIONAL_HDR32_MAGIC` (PE32, winnt.h).
pub const PE32_OPT_SIGNATURE: u16 = 0x010B;
/// `IMAGE_NT_OPTIONAL_HDR64_MAGIC` (PE32+, winnt.h).
pub const PE32PLUS_OPT_SIGNATURE: u16 = 0x020B;
/// `IMAGE_DIRECTORY_ENTRY_DEBUG` (6, winnt.h).
pub const IMAGE_DIRECTORY_ENTRY_DEBUG: usize = 6;
/// `IMAGE_DEBUG_TYPE_CODEVIEW` (2, winnt.h).
pub const IMAGE_DEBUG_TYPE_CODEVIEW: u32 = 2;
/// CodeView PDB 7.0 signature (`"RSDS"` in little-endian).
pub const CODEVIEW_RSDS_SIGNATURE: u32 = 0x5344_5352;
/// `IMAGE_SCN_MEM_READ` (`0x40000000`, winnt.h): section pages are mapped readable.
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;

/// Size of `IMAGE_DOS_HEADER` in bytes.
pub const PE_DOS_HEADER_SIZE: usize = 64;
/// Size of `IMAGE_FILE_HEADER` (COFF header) in bytes.
pub const PE_COFF_HEADER_SIZE: usize = 20;
/// Fixed prefix of `IMAGE_OPTIONAL_HEADER32`/`64` through `CheckSum` (offset 64..68).
pub const PE_OPT_HEADER_COMMON_PREFIX: usize = 68;
/// Size of `IMAGE_SECTION_HEADER` in bytes.
pub const PE_SECTION_HEADER_SIZE: usize = 40;
/// Size of `IMAGE_DEBUG_DIRECTORY` in bytes.
pub const PE_DEBUG_DIRECTORY_SIZE: usize = 28;
/// Size of a CodeView `RSDS` prefix (`b"RSDS"` + 16-byte GUID + 4-byte Age).
pub const PE_RSDS_PREFIX_SIZE: usize = 24;
/// Byte length of the extracted CodeView `RSDS` build identity (16-byte GUID + 4-byte Age).
pub const PE_RSDS_ID_LEN: usize = 20;
/// Byte length of the deterministic stripped-PE header identity.
pub const PE_HEADER_ID_LEN: usize = 32;
/// Upper bound on `e_lfanew` accepted when probing a PE image (64 KiB).
pub const PE_MAX_HEADER_OFFSET: usize = 64 * 1024;
/// Upper bound on `SizeOfHeaders` accepted when probing a PE image (4 MiB).
pub const PE_MAX_HEADER_SIZE: u32 = 4 * 1024 * 1024;
/// Upper bound on `SizeOfImage` accepted when probing a PE image (1 GiB).
pub const PE_MAX_IMAGE_SIZE: u32 = 1024 * 1024 * 1024;
/// Bounded maximum number of `IMAGE_DEBUG_DIRECTORY` entries walked (Rule 18).
pub const PE_MAX_DEBUG_ENTRIES: usize = 1024;

/// Deterministic build identity extracted from a Windows PE32 or PE32+ image.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PeBuildId {
    /// Linker CodeView `RSDS` record: 16-byte PDB GUID followed by 4-byte little-endian PDB Age.
    CodeViewRsds([u8; PE_RSDS_ID_LEN]),
    /// Deterministic COFF + Optional + Section header identity for a valid stripped PE carrying
    /// no `RSDS` CodeView debug entry.
    HeaderIdentity([u8; PE_HEADER_ID_LEN]),
}

impl PeBuildId {
    /// Raw identity bytes (20 bytes for [`PeBuildId::CodeViewRsds`], 32 bytes for
    /// [`PeBuildId::HeaderIdentity`]).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub const fn as_bytes(&self) -> &[u8] {
        match self {
            PeBuildId::CodeViewRsds(bytes) => bytes,
            PeBuildId::HeaderIdentity(bytes) => bytes,
        }
    }
}

/// Validated PE32 / PE32+ header metadata parsed from the image headers slice (`0..SizeOfHeaders`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PeHeaderInfo {
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub sections_offset: usize,
    pub num_sections: u16,
    pub debug_rva: u32,
    pub debug_size: u32,
    pub header_identity: [u8; PE_HEADER_ID_LEN],
}

/// One decoded `IMAGE_DEBUG_DIRECTORY` entry (28 bytes, `winnt.h`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PeDebugEntry {
    pub kind: u32,
    pub size_of_data: u32,
    pub address_of_raw_data: u32,
    pub pointer_to_raw_data: u32,
}

// #[blaze::noalloc]
// #[blaze::nopanic]
fn pe_u8_at(bytes: &[u8], at: usize) -> Option<u8> {
    bytes.get(at).copied()
}

// #[blaze::noalloc]
// #[blaze::nopanic]
fn pe_le_u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(size_of::<u16>())?;
    let slice = bytes.get(at..end)?;
    let &[b0, b1] = slice else { return None };
    Some(u16::from_le_bytes([b0, b1]))
}

// #[blaze::noalloc]
// #[blaze::nopanic]
fn pe_le_u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(size_of::<u32>())?;
    let slice = bytes.get(at..end)?;
    let &[b0, b1, b2, b3] = slice else { return None };
    Some(u32::from_le_bytes([b0, b1, b2, b3]))
}

// #[blaze::noalloc]
// #[blaze::nopanic]
fn pe_le_u64_at(bytes: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(size_of::<u64>())?;
    let slice = bytes.get(at..end)?;
    let &[b0, b1, b2, b3, b4, b5, b6, b7] = slice else { return None };
    Some(u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]))
}

/// Validates the 64-byte DOS header (`MZ` magic and bounded `e_lfanew`) and returns `e_lfanew`.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_dos_lfanew(dos: &[u8]) -> Option<usize> {
    if dos.len() < PE_DOS_HEADER_SIZE {
        return None;
    }
    if pe_le_u16_at(dos, 0)? != PE_DOS_SIGNATURE {
        return None;
    }
    let lfanew = u32_to_usize(pe_le_u32_at(dos, 0x3C)?);
    if lfanew < PE_DOS_HEADER_SIZE || lfanew > PE_MAX_HEADER_OFFSET {
        return None;
    }
    Some(lfanew)
}

/// Validates a PE image's DOS + COFF + Optional header common prefix and returns
/// `(e_lfanew, size_of_headers, size_of_image)` before mapping the full header region.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_header_bounds(prefix: &[u8]) -> Option<(usize, u32, u32)> {
    let pe_off = parse_pe_dos_lfanew(prefix)?;
    if pe_le_u32_at(prefix, pe_off)? != PE_NT_SIGNATURE {
        return None;
    }
    let coff_off = pe_off.checked_add(4)?;
    let num_sections = pe_le_u16_at(prefix, coff_off.checked_add(2)?)?;
    let size_of_opt = usize::from(pe_le_u16_at(prefix, coff_off.checked_add(16)?)?);
    if size_of_opt < PE_OPT_HEADER_COMMON_PREFIX {
        return None;
    }
    let opt_off = coff_off.checked_add(PE_COFF_HEADER_SIZE)?;
    let magic = pe_le_u16_at(prefix, opt_off)?;
    if magic != PE32_OPT_SIGNATURE && magic != PE32PLUS_OPT_SIGNATURE {
        return None;
    }
    let size_of_image = pe_le_u32_at(prefix, opt_off.checked_add(56)?)?;
    let size_of_headers = pe_le_u32_at(prefix, opt_off.checked_add(60)?)?;
    if size_of_image == 0 || size_of_image > PE_MAX_IMAGE_SIZE {
        return None;
    }
    if size_of_headers == 0
        || size_of_headers > PE_MAX_HEADER_SIZE
        || size_of_headers > size_of_image
    {
        return None;
    }
    let sec_bytes = usize::from(num_sections).checked_mul(PE_SECTION_HEADER_SIZE)?;
    let min_headers = opt_off.checked_add(size_of_opt)?.checked_add(sec_bytes)?;
    if u32_to_usize(size_of_headers) < min_headers {
        return None;
    }
    Some((pe_off, size_of_headers, size_of_image))
}

/// Parses and validates PE32 / PE32+ COFF, Optional, Debug DataDirectory, and Section headers
/// from `headers` (at least `SizeOfHeaders` bytes, or a full image/file slice).
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_header_info(headers: &[u8]) -> Option<PeHeaderInfo> {
    let (pe_off, size_of_headers, size_of_image) = parse_pe_header_bounds(headers)?;
    if headers.len() < u32_to_usize(size_of_headers) {
        return None;
    }

    let coff_off = pe_off.checked_add(4)?;
    let machine = pe_le_u16_at(headers, coff_off)?;
    let num_sections = pe_le_u16_at(headers, coff_off.checked_add(2)?)?;
    let time_date_stamp = pe_le_u32_at(headers, coff_off.checked_add(4)?)?;
    let size_of_opt = usize::from(pe_le_u16_at(headers, coff_off.checked_add(16)?)?);
    let characteristics = pe_le_u16_at(headers, coff_off.checked_add(18)?)?;

    let opt_off = coff_off.checked_add(PE_COFF_HEADER_SIZE)?;
    let opt_end = opt_off.checked_add(size_of_opt)?;
    if opt_end > headers.len() {
        return None;
    }
    let magic = pe_le_u16_at(headers, opt_off)?;
    let (num_rva_off, data_dir_off): (usize, usize) = if magic == PE32_OPT_SIGNATURE {
        (92, 96)
    } else if magic == PE32PLUS_OPT_SIGNATURE {
        (108, 112)
    } else {
        return None;
    };

    let major_linker = pe_u8_at(headers, opt_off.checked_add(2)?)?;
    let minor_linker = pe_u8_at(headers, opt_off.checked_add(3)?)?;
    let entry_point = pe_le_u32_at(headers, opt_off.checked_add(16)?)?;
    let checksum = pe_le_u32_at(headers, opt_off.checked_add(64)?)?;

    // Extract IMAGE_DIRECTORY_ENTRY_DEBUG (index 6) when present in the optional header.
    let debug_entry_rel = data_dir_off.checked_add(IMAGE_DIRECTORY_ENTRY_DEBUG.checked_mul(8)?)?;
    let debug_entry_end = debug_entry_rel.checked_add(8)?;
    let (debug_rva, debug_size) = if size_of_opt >= debug_entry_end {
        let num_dirs = pe_le_u32_at(headers, opt_off.checked_add(num_rva_off)?)?;
        if u32_to_usize(num_dirs) > IMAGE_DIRECTORY_ENTRY_DEBUG {
            let dir_off = opt_off.checked_add(debug_entry_rel)?;
            (pe_le_u32_at(headers, dir_off)?, pe_le_u32_at(headers, dir_off.checked_add(4)?)?)
        } else {
            (0, 0)
        }
    } else {
        (0, 0)
    };

    // Fold every 40-byte IMAGE_SECTION_HEADER deterministically into an 8-byte summary.
    let sections_offset = opt_end;
    let mut fold: u64 = u64::from(magic)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ u64::from(size_of_headers).rotate_left(17);
    for idx in 0..usize::from(num_sections) {
        let sec = sections_offset.checked_add(idx.checked_mul(PE_SECTION_HEADER_SIZE)?)?;
        for word_idx in 0..5usize {
            let word = pe_le_u64_at(headers, sec.checked_add(word_idx.checked_mul(8)?)?)?;
            fold = fold
                .wrapping_add(word)
                .rotate_left(27)
                .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }

    let [t0, t1, t2, t3] = time_date_stamp.to_le_bytes();
    let [s0, s1, s2, s3] = size_of_image.to_le_bytes();
    let [c0, c1, c2, c3] = checksum.to_le_bytes();
    let [e0, e1, e2, e3] = entry_point.to_le_bytes();
    let [m0, m1] = machine.to_le_bytes();
    let [n0, n1] = num_sections.to_le_bytes();
    let [ch0, ch1] = characteristics.to_le_bytes();
    let [f0, f1, f2, f3, f4, f5, f6, f7] = fold.to_le_bytes();
    let header_identity = [
        t0, t1, t2, t3, s0, s1, s2, s3, c0, c1, c2, c3, e0, e1, e2, e3, m0, m1, n0, n1,
        major_linker, minor_linker, ch0, ch1, f0, f1, f2, f3, f4, f5, f6, f7,
    ];

    Some(PeHeaderInfo {
        size_of_image,
        size_of_headers,
        sections_offset,
        num_sections,
        debug_rva,
        debug_size,
        header_identity,
    })
}

impl PeHeaderInfo {
    /// Returns `true` when `[rva .. rva + len)` lies strictly within `size_of_image` AND within
    /// either the read-only PE headers (`[0..SizeOfHeaders)`) or a section marked
    /// [`IMAGE_SCN_MEM_READ`].
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn is_readable_rva_range(&self, headers: &[u8], rva: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        let Some(end) = rva.checked_add(len) else {
            return false;
        };
        if end > self.size_of_image {
            return false;
        }
        if end <= self.size_of_headers {
            return true;
        }
        for idx in 0..usize::from(self.num_sections) {
            let Some(sec_mul) = idx.checked_mul(PE_SECTION_HEADER_SIZE) else {
                return false;
            };
            let Some(sec) = self.sections_offset.checked_add(sec_mul) else {
                return false;
            };
            let (Some(vsize), Some(vaddr), Some(rsize), Some(chars)) = (
                sec.checked_add(8).and_then(|o| pe_le_u32_at(headers, o)),
                sec.checked_add(12).and_then(|o| pe_le_u32_at(headers, o)),
                sec.checked_add(16).and_then(|o| pe_le_u32_at(headers, o)),
                sec.checked_add(36).and_then(|o| pe_le_u32_at(headers, o)),
            ) else {
                return false;
            };
            if (chars & IMAGE_SCN_MEM_READ) == 0 {
                continue;
            }
            let mapped_len = if vsize > rsize { vsize } else { rsize };
            let Some(sec_end) = vaddr.checked_add(mapped_len) else {
                continue;
            };
            if rva >= vaddr && end <= sec_end {
                return true;
            }
        }
        false
    }

    /// Translates an in-image RVA range `[rva .. rva + len)` into a raw file offset using the
    /// section table (`PointerToRawData` / `SizeOfRawData`).
    // #[blaze::noalloc]
    // #[blaze::nopanic]
    pub fn rva_to_file_offset(&self, headers: &[u8], rva: u32, len: u32) -> Option<usize> {
        if len == 0 {
            return None;
        }
        let end = rva.checked_add(len)?;
        if end > self.size_of_image {
            return None;
        }
        if end <= self.size_of_headers {
            return Some(u32_to_usize(rva));
        }
        for idx in 0..usize::from(self.num_sections) {
            let sec = self.sections_offset.checked_add(idx.checked_mul(PE_SECTION_HEADER_SIZE)?)?;
            let vaddr = pe_le_u32_at(headers, sec.checked_add(12)?)?;
            let rsize = pe_le_u32_at(headers, sec.checked_add(16)?)?;
            let rptr = pe_le_u32_at(headers, sec.checked_add(20)?)?;
            if rsize == 0 {
                continue;
            }
            let sec_end = vaddr.checked_add(rsize)?;
            if rva >= vaddr && end <= sec_end {
                let delta = rva.checked_sub(vaddr)?;
                return Some(u32_to_usize(rptr.checked_add(delta)?));
            }
        }
        None
    }
}

/// Decodes entry `index` from a slice of `IMAGE_DEBUG_DIRECTORY` records (28 bytes each).
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_debug_entry(debug_dir: &[u8], index: usize) -> Option<PeDebugEntry> {
    let off = index.checked_mul(PE_DEBUG_DIRECTORY_SIZE)?;
    let kind = pe_le_u32_at(debug_dir, off.checked_add(12)?)?;
    let size_of_data = pe_le_u32_at(debug_dir, off.checked_add(16)?)?;
    let address_of_raw_data = pe_le_u32_at(debug_dir, off.checked_add(20)?)?;
    let pointer_to_raw_data = pe_le_u32_at(debug_dir, off.checked_add(24)?)?;
    Some(PeDebugEntry { kind, size_of_data, address_of_raw_data, pointer_to_raw_data })
}

/// Extracts the 20-byte CodeView `RSDS` identity (16-byte GUID + 4-byte Age) from the start of
/// a CodeView debug record.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_codeview_rsds(cv: &[u8]) -> Option<[u8; PE_RSDS_ID_LEN]> {
    if cv.len() < PE_RSDS_PREFIX_SIZE {
        return None;
    }
    if pe_le_u32_at(cv, 0)? != CODEVIEW_RSDS_SIGNATURE {
        return None;
    }
    let end = 4usize.checked_add(PE_RSDS_ID_LEN)?;
    let body = cv.get(4..end)?;
    let mut out = [0u8; PE_RSDS_ID_LEN];
    let mut i = 0usize;
    while i < PE_RSDS_ID_LEN {
        if let (Some(dst), Some(&src)) = (out.get_mut(i), body.get(i)) {
            *dst = src;
        }
        i = i.wrapping_add(1);
    }
    Some(out)
}

/// Parses a mapped in-memory PE32 / PE32+ image slice (where RVAs are byte offsets from 0) and
/// extracts its deterministic build identity:
/// - Prefers the 20-byte CodeView `RSDS` (GUID + Age) entry from `IMAGE_DEBUG_DIRECTORY`.
/// - Deterministically returns the 32-byte COFF + Optional + Section header identity for a valid
///   stripped PE carrying no `RSDS` entry.
/// - Returns `None` on corrupt, truncated, or out-of-bounds RVA headers/debug tables.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_build_id(image: &[u8]) -> Option<PeBuildId> {
    let info = parse_pe_header_info(image)?;
    if info.debug_size == 0 {
        return Some(PeBuildId::HeaderIdentity(info.header_identity));
    }
    if info.debug_rva == 0 {
        return None;
    }
    let debug_end_rva = info.debug_rva.checked_add(info.debug_size)?;
    if debug_end_rva > info.size_of_image {
        return None;
    }
    let debug_start = u32_to_usize(info.debug_rva);
    let debug_end = u32_to_usize(debug_end_rva);
    let debug_dir = image.get(debug_start..debug_end)?;

    let count = (debug_dir.len() / PE_DEBUG_DIRECTORY_SIZE).min(PE_MAX_DEBUG_ENTRIES);
    for idx in 0..count {
        let entry = parse_pe_debug_entry(debug_dir, idx)?;
        if entry.kind != IMAGE_DEBUG_TYPE_CODEVIEW {
            continue;
        }
        if entry.address_of_raw_data == 0 {
            continue;
        }
        let cv_end_rva = entry.address_of_raw_data.checked_add(entry.size_of_data)?;
        if cv_end_rva > info.size_of_image {
            return None;
        }
        let cv_start = u32_to_usize(entry.address_of_raw_data);
        let cv_end = u32_to_usize(cv_end_rva);
        let cv = image.get(cv_start..cv_end)?;
        if let Some(rsds) = parse_codeview_rsds(cv) {
            return Some(PeBuildId::CodeViewRsds(rsds));
        }
    }
    Some(PeBuildId::HeaderIdentity(info.header_identity))
}

/// Parses an on-disk PE32 / PE32+ file slice (translating `debug_rva` via section headers and
/// reading `PointerToRawData` for CodeView `RSDS`).
///
/// If the PE advertises a debug directory whose records lie past `file.len()` (e.g., a truncated
/// prefix), returns `None` rather than substituting a mismatched header-only identity.
// #[blaze::noalloc]
// #[blaze::nopanic]
pub fn parse_pe_file_build_id(file: &[u8]) -> Option<PeBuildId> {
    let info = parse_pe_header_info(file)?;
    if info.debug_size == 0 {
        return Some(PeBuildId::HeaderIdentity(info.header_identity));
    }
    if info.debug_rva == 0 {
        return None;
    }
    let debug_file_off = info.rva_to_file_offset(file, info.debug_rva, info.debug_size)?;
    let debug_end = debug_file_off.checked_add(u32_to_usize(info.debug_size))?;
    let debug_dir = file.get(debug_file_off..debug_end)?;

    let count = (debug_dir.len() / PE_DEBUG_DIRECTORY_SIZE).min(PE_MAX_DEBUG_ENTRIES);
    for idx in 0..count {
        let entry = parse_pe_debug_entry(debug_dir, idx)?;
        if entry.kind != IMAGE_DEBUG_TYPE_CODEVIEW {
            continue;
        }
        if entry.pointer_to_raw_data == 0 {
            continue;
        }
        let cv_start = u32_to_usize(entry.pointer_to_raw_data);
        let cv_end = cv_start.checked_add(u32_to_usize(entry.size_of_data))?;
        let cv = file.get(cv_start..cv_end)?;
        if let Some(rsds) = parse_codeview_rsds(cv) {
            return Some(PeBuildId::CodeViewRsds(rsds));
        }
    }
    Some(PeBuildId::HeaderIdentity(info.header_identity))
}
