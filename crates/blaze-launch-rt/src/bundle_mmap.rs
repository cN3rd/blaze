//! Read-only bundle payload snapshots and boot-scoped verification for standalone executables.
//!
//! - [`MmapBundleSlice`] snapshots ordinary files in anonymous memory. A private file
//!   mapping alone would still permit writes or truncation underneath borrowed slices.
//!   Linux sealed images can be mapped directly.
//! - [`VerifiedBundleProof`] reports boot marker reuse. The run-mode proof separately
//!   owns and authenticates the bytes that will be executed, even on marker hits.

use blaze_export::bundle::{BundleError, Trailer};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs,
    io::Errno,
};
use std::{
    ffi::OsStr,
    os::{fd::AsRawFd, unix::ffi::OsStrExt},
};

const MARKER_MAGIC: [u8; 8] = *b"BZBV01\0\0";
const MARKER_MAC_DOMAIN: &str = "blaze bundle verified marker mac 1";
const MARKER_NAME_DOMAIN: &str = "blaze bundle verified marker name 1";
/// 8 (magic) + 16 (boot_id) + 8*6 (dev, ino, size, mtime_sec, mtime_nsec, payload_offset)
/// + 8 (payload_len) + 8 (digest_prefix) + 16 (MAC) = 104 bytes.
const MARKER_LEN: usize = 8 + 16 + 8 * 7 + 8 + 16;

/// Owned read-only bundle bytes, unmapped on drop.
pub struct MmapBundleSlice {
    map: memmap2::Mmap,
}

fn map_error(error: std::io::Error) -> Errno {
    error.raw_os_error().map_or(Errno::IO, Errno::from_raw_os_error)
}

/// Fill the entire extent even across short reads. EOF after stat means the
/// file changed underneath us, so the zero-filled tail must never be exposed.
fn pread_exact(fd: impl AsFd, bytes: &mut [u8], offset: u64) -> Result<(), Errno> {
    let mut done = 0;
    while done < bytes.len() {
        let at = offset.checked_add(crate::wide(done)).ok_or(Errno::INVAL)?;
        // Darwin limits a single read to INT_MAX bytes.
        let count = (bytes.len() - done).min(i32::MAX.cast_unsigned() as usize);
        let chunk = bytes.get_mut(done..done + count).ok_or(Errno::INVAL)?;
        match rustix::io::pread(fd.as_fd(), chunk, at) {
            Ok(0) => return Err(Errno::IO),
            Ok(n) if n <= count => done += n,
            Ok(_) => return Err(Errno::IO),
            Err(Errno::INTR) => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

impl MmapBundleSlice {
    /// Read the requested extent into private pages before exposing any shared borrow.
    /// The offset need not be aligned. The descriptor may close after this returns.
    /// Concurrent writes may yield a mixture of versions, so verify the resulting bytes.
    pub fn map_fd(
        fd: &impl AsFd,
        payload_offset: u64,
        payload_len: usize,
        page_size: usize,
    ) -> Result<Self, Errno> {
        if payload_len == 0
            || payload_len > isize::MAX.cast_unsigned()
            || !page_size.is_power_of_two()
        {
            return Err(Errno::INVAL);
        }
        // Reject out-of-file requests before allocating anonymous pages.
        let st = fs::fstat(fd)?;
        if (st.st_mode & 0o170000) != 0o100000 {
            return Err(Errno::INVAL);
        }
        let file_size = u64::try_from(st.st_size).map_err(|_| Errno::INVAL)?;
        let payload_len_u64 = crate::wide(payload_len);
        let payload_end = payload_offset.checked_add(payload_len_u64).ok_or(Errno::INVAL)?;
        if payload_end > file_size {
            return Err(Errno::INVAL);
        }
        let mut mapped = memmap2::MmapMut::map_anon(payload_len).map_err(map_error)?;
        pread_exact(fd.as_fd(), &mut mapped, payload_offset)?;
        Ok(Self { map: mapped.make_read_only().map_err(map_error)? })
    }

    /// Map a complete sealed image without copying.
    ///
    /// # Safety
    /// The descriptor must stay open and refer to the same regular file through mmap.
    /// Its length must be at least `len`, with permanent write and shrink seals in force.
    #[cfg(target_os = "linux")]
    pub(crate) unsafe fn map_sealed(fd: &impl AsFd, len: usize) -> Result<Self, Errno> {
        if len == 0 || len > isize::MAX.cast_unsigned() {
            return Err(Errno::INVAL);
        }
        // SAFETY: the caller guarantees sealed immutable backing covering this entire extent.
        let map = unsafe { memmap2::MmapOptions::new().len(len).map(fd.as_fd().as_raw_fd()) }
            .map_err(map_error)?;
        Ok(Self { map })
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.map
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.map.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Complete boot-scoped file identity of a standalone `--bundle` executable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BundleStamp {
    pub boot_id: [u8; 16],
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub payload_offset: u64,
    pub payload_len: u64,
    pub digest_prefix: [u8; 8],
}

impl BundleStamp {
    fn encode_marker(&self) -> [u8; MARKER_LEN] {
        let mut buf = [0u8; MARKER_LEN];
        buf[0..8].copy_from_slice(&MARKER_MAGIC);
        buf[8..24].copy_from_slice(&self.boot_id);
        buf[24..32].copy_from_slice(&self.dev.to_le_bytes());
        buf[32..40].copy_from_slice(&self.ino.to_le_bytes());
        buf[40..48].copy_from_slice(&self.size.to_le_bytes());
        buf[48..56].copy_from_slice(&self.mtime_sec.to_le_bytes());
        buf[56..64].copy_from_slice(&self.mtime_nsec.to_le_bytes());
        buf[64..72].copy_from_slice(&self.payload_offset.to_le_bytes());
        buf[72..80].copy_from_slice(&self.payload_len.to_le_bytes());
        buf[80..88].copy_from_slice(&self.digest_prefix);
        let mac = blake3::derive_key(MARKER_MAC_DOMAIN, &buf[0..88]);
        buf[88..104].copy_from_slice(&mac[0..16]);
        buf
    }

    fn marker_filename(&self) -> [u8; 36] {
        let body = self.encode_marker();
        let name_hash = blake3::derive_key(MARKER_NAME_DOMAIN, &body[0..88]);
        let mut out = [0u8; 36];
        out[0..3].copy_from_slice(b"bv-");
        let mut prefix = [0u8; 16];
        prefix.copy_from_slice(&name_hash[..16]);
        const_hex::encode_to_slice(prefix, &mut out[3..35]).expect("16 bytes take 32 hex digits");
        out[35] = 0;
        out
    }
}

/// Causal outcome reported by [`VerifiedBundleProof::verify_or_reuse_boot_marker`] (Rule 23).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BundleVerifyOutcome {
    /// Matched a valid owner-private boot-scoped marker + `BZBA01` magic: 0 full-payload hashing.
    ReusedBootMarker,
    /// Ran full BLAKE3 `trailer.verify` and wrote the boot-scoped marker for subsequent runs.
    HashedAndCached,
    /// Ran full BLAKE3 `trailer.verify` without caching (e.g. `force_verify` or no boot/cache dir).
    HashedNoCache,
}

/// Marker verification result. This token does not identify or own the payload
/// and cannot replace the authenticated snapshot used by the launcher.
#[derive(Clone, Copy, Debug)]
pub struct VerifiedBundleProof(());

impl VerifiedBundleProof {
    /// Verifies `slice` unconditionally against `trailer`, ignoring any boot-scoped marker.
    pub fn verify_always(slice: &MmapBundleSlice, trailer: &Trailer) -> Result<Self, BundleError> {
        trailer.verify(slice.as_bytes())?;
        Ok(Self(()))
    }

    /// Reuses an existing owner-private boot-scoped marker in `cache_dir` when `stamp` is `Some`
    /// and `!force_verify`; otherwise runs full `trailer.verify(slice.as_bytes())` once and
    /// persists the marker atomically.
    pub fn verify_or_reuse_boot_marker(
        slice: &MmapBundleSlice,
        trailer: &Trailer,
        stamp: Option<BundleStamp>,
        cache_dir: Option<&[u8]>,
        force_verify: bool,
    ) -> Result<(Self, BundleVerifyOutcome), BundleError> {
        let bytes = slice.as_bytes();
        if crate::wide(bytes.len()) != trailer.payload_len {
            return Err(BundleError::Bounds);
        }
        let Some(stamp) = stamp else {
            trailer.verify(bytes)?;
            return Ok((Self(()), BundleVerifyOutcome::HashedNoCache));
        };
        let Some(dir_bytes) = cache_dir else {
            trailer.verify(bytes)?;
            return Ok((Self(()), BundleVerifyOutcome::HashedNoCache));
        };

        let expected_marker = stamp.encode_marker();
        let filename_z = stamp.marker_filename();
        let filename_slice = &filename_z[..35];

        if !force_verify
            && bytes.starts_with(&blaze_launch::bundle_archive::MAGIC)
            && check_boot_marker(dir_bytes, filename_slice, &expected_marker)
        {
            return Ok((Self(()), BundleVerifyOutcome::ReusedBootMarker));
        }

        // Cache miss, stale/tampered marker, or explicit `--verify-bundle` / `BLAZE_VERIFY_BUNDLE`:
        // run full BLAKE3 verification over the mapped payload once.
        trailer.verify(bytes)?;
        let cached = write_boot_marker(dir_bytes, filename_slice, &expected_marker);
        let outcome = if cached {
            BundleVerifyOutcome::HashedAndCached
        } else {
            BundleVerifyOutcome::HashedNoCache
        };
        Ok((Self(()), outcome))
    }
}

fn open_marker_dir(dir_bytes: &[u8]) -> Option<OwnedFd> {
    if dir_bytes.is_empty() || dir_bytes.len() >= 4096 || dir_bytes.contains(&0) {
        return None;
    }
    let path = OsStr::from_bytes(dir_bytes);
    let flags = fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::CLOEXEC;
    match fs::openat(fs::CWD, path, flags, fs::Mode::empty()) {
        Ok(fd) => Some(fd),
        Err(Errno::NOENT) => {
            // Try creating the leaf cache directory `0700` (e.g. `~/.blaze/bundle-verified`).
            match fs::mkdirat(fs::CWD, path, fs::Mode::from_bits_truncate(0o700)) {
                Ok(()) | Err(Errno::EXIST) => {
                    fs::openat(fs::CWD, path, flags, fs::Mode::empty()).ok()
                }
                Err(_) => None,
            }
        }
        Err(_) => None,
    }
}

fn check_boot_marker(dir_bytes: &[u8], filename: &[u8], expected: &[u8; MARKER_LEN]) -> bool {
    let Some(dir_fd) = open_marker_dir(dir_bytes) else {
        return false;
    };
    if filename.is_empty() || filename.len() >= 64 || filename.contains(&0) {
        return false;
    }
    let name_path = OsStr::from_bytes(filename);
    // A FIFO at the marker path must not wait for a writer before fstat can reject it.
    let flags =
        fs::OFlags::RDONLY | fs::OFlags::NONBLOCK | fs::OFlags::NOFOLLOW | fs::OFlags::CLOEXEC;
    let Ok(file) = fs::openat(&dir_fd, name_path, flags, fs::Mode::empty()) else {
        return false;
    };
    let Ok(st) = fs::fstat(&file) else {
        return false;
    };
    // Trust gate: must be an owner-private (`0600`) regular file owned by effective UID with exact size.
    if (st.st_mode & 0o170000) != 0o100000
        || st.st_uid != rustix::process::geteuid().as_raw()
        || (st.st_mode & 0o077) != 0
        || usize::try_from(st.st_size) != Ok(MARKER_LEN)
    {
        return false;
    }
    let mut got = [0u8; MARKER_LEN];
    pread_exact(&file, &mut got, 0).is_ok() && got == *expected
}

fn write_boot_marker(dir_bytes: &[u8], filename: &[u8], marker: &[u8; MARKER_LEN]) -> bool {
    let Some(dir_fd) = open_marker_dir(dir_bytes) else {
        return false;
    };
    if filename.is_empty() || filename.len() >= 64 || filename.contains(&0) {
        return false;
    }
    let target_path = OsStr::from_bytes(filename);
    let pid = std::process::id();
    let mut tmp_bytes = [0u8; 64];
    use std::io::Write as _;
    let mut dst = tmp_bytes.as_mut_slice();
    let mut pid_hex = [0u8; 8];
    const_hex::encode_to_slice(pid.to_be_bytes(), &mut pid_hex)
        .expect("four bytes take eight hex digits");
    for part in [b".tmp-".as_slice(), filename, b"-", &pid_hex] {
        if dst.write_all(part).is_err() {
            return false;
        }
    }
    let len = 64 - dst.len();
    let Some(tmp_name) = tmp_bytes.get(..len) else {
        return false;
    };
    if tmp_name.contains(&0) {
        return false;
    }
    let tmp_path = OsStr::from_bytes(tmp_name);
    let flags = fs::OFlags::WRONLY
        | fs::OFlags::CREATE
        | fs::OFlags::EXCL
        | fs::OFlags::NOFOLLOW
        | fs::OFlags::CLOEXEC;
    let Ok(tmp_file) = fs::openat(&dir_fd, tmp_path, flags, fs::Mode::from_bits_truncate(0o600))
    else {
        return false;
    };
    // Write and rename failures both report an uncached result, even if
    // removing the unpublished temporary marker also fails.
    let mut remaining = marker.as_slice();
    while !remaining.is_empty() {
        match rustix::io::write(&tmp_file, remaining) {
            Err(Errno::INTR) => continue,
            Ok(n) if n > 0 => {
                if let Some(tail) = remaining.get(n..) {
                    remaining = tail;
                    continue;
                }
            }
            Ok(_) | Err(_) => {}
        }
        drop(tmp_file);
        let _ = fs::unlinkat(&dir_fd, tmp_path, fs::AtFlags::empty());
        return false;
    }
    drop(tmp_file);
    if fs::renameat(&dir_fd, tmp_path, &dir_fd, target_path).is_err() {
        let _ = fs::unlinkat(&dir_fd, tmp_path, fs::AtFlags::empty());
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt as _;

    use super::*;

    fn tempdir(prefix: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .expect("temp dir")
    }

    fn make_payload() -> [u8; 8192] {
        let mut payload = [0; 8192];
        let (prefix, body) = payload.split_at_mut(blaze_launch::bundle_archive::MAGIC.len());
        prefix.copy_from_slice(&blaze_launch::bundle_archive::MAGIC);
        for (i, byte) in body.iter_mut().enumerate() {
            *byte = (i.wrapping_mul(31) ^ 0x5A) as u8;
        }
        payload
    }

    fn trailer_for(offset: u64, payload: &[u8]) -> Trailer {
        let hash = *blake3::hash(payload).as_bytes();
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&hash[0..8]);
        Trailer {
            payload_offset: offset,
            payload_len: crate::wide(payload.len()),
            digest_prefix: prefix,
        }
    }

    #[test]
    fn mmap_bundle_slice_checks_extent_through_exact_eof() {
        let dir = tempdir("blaze-bundle-extent");
        let path = dir.path().join("bundle");
        std::fs::write(&path, b"abcd").expect("write bundle");
        let file = std::fs::File::open(&path).expect("open bundle");
        let page = crate::sys::page().expect("page");

        for (offset, len) in [(1, 4), (5, 1), (u64::MAX, 2)] {
            assert!(
                matches!(MmapBundleSlice::map_fd(&file, offset, len, page), Err(Errno::INVAL)),
                "offset={offset}, len={len}"
            );
        }
        let slice = MmapBundleSlice::map_fd(&file, 1, 3, page).expect("extent ends at EOF");
        assert_eq!(slice.as_bytes(), b"bcd");
        std::fs::write(&path, b"wxyz").expect("overwrite backing file");
        assert_eq!(slice.as_bytes(), b"bcd");
        std::fs::write(&path, b"").expect("truncate backing file");
        assert_eq!(slice.as_bytes(), b"bcd");
    }

    #[test]
    fn mmap_bundle_slice_rejects_directory() {
        let dir = tempdir("blaze-bundle-directory");
        let directory = std::fs::File::open(dir.path()).expect("open directory");
        let page = crate::sys::page().expect("page");
        assert!(matches!(MmapBundleSlice::map_fd(&directory, 0, 1, page), Err(Errno::INVAL)));
    }

    #[test]
    fn mmap_bundle_slice_maps_unaligned_offset_and_reuses_boot_marker() {
        let dir = tempdir("blaze-bundle-mmap");
        let exe_path = dir.path().join("bundle-bin");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&cache_dir).expect("cache dir");

        let payload = make_payload();
        let prefix = [0xCCu8; 137];
        let unaligned_offset = crate::wide(prefix.len());
        let trailer = trailer_for(unaligned_offset, &payload);
        use std::io::Write as _;
        let mut file = std::fs::File::create(&exe_path).expect("create bundle");
        file.write_all(&prefix).expect("write prefix");
        file.write_all(&payload).expect("write payload");
        file.write_all(&trailer.encode()).expect("write trailer");
        drop(file);

        let fd = fs::openat(
            fs::CWD,
            exe_path.as_os_str(),
            fs::OFlags::RDONLY | fs::OFlags::CLOEXEC,
            fs::Mode::empty(),
        )
        .expect("open");
        let st = fs::fstat(&fd).expect("stat");
        let page = crate::sys::page().expect("page");

        let slice = MmapBundleSlice::map_fd(&fd, unaligned_offset, payload.len(), page)
            .expect("mmap slice");
        assert_eq!(
            slice.as_bytes(),
            payload.as_slice(),
            "unaligned mmap slice must match payload verbatim"
        );

        let base_stamp = BundleStamp {
            boot_id: [0x11; 16],
            #[cfg(target_os = "linux")]
            dev: st.st_dev,
            #[cfg(target_os = "macos")]
            dev: i64::from(st.st_dev).cast_unsigned(),
            ino: st.st_ino,
            size: u64::try_from(st.st_size).expect("nonnegative file length"),
            mtime_sec: st.st_mtime,
            mtime_nsec: i64::try_from(st.st_mtime_nsec).expect("file nanoseconds fit i64"),
            payload_offset: unaligned_offset,
            payload_len: crate::wide(payload.len()),
            digest_prefix: trailer.digest_prefix,
        };
        let cache_bytes = cache_dir.as_os_str().as_bytes();

        // 1. First launch this boot: runs full BLAKE3 verification and caches marker.
        let (_, first) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(base_stamp),
            Some(cache_bytes),
            false,
        )
        .expect("first verify");
        assert_eq!(first, BundleVerifyOutcome::HashedAndCached);

        // 2. Second launch same boot + same stamp: reuses marker with 0 full-payload hashing!
        let (_, second) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(base_stamp),
            Some(cache_bytes),
            false,
        )
        .expect("second verify");
        assert_eq!(second, BundleVerifyOutcome::ReusedBootMarker);

        // 3. Explicit `force_verify = true` bypasses marker and re-verifies.
        let (_, forced) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(base_stamp),
            Some(cache_bytes),
            true,
        )
        .expect("forced verify");
        assert_eq!(forced, BundleVerifyOutcome::HashedAndCached);

        // 4. Reboot (`boot_id` changes) OR file mtime change invalidates marker and re-verifies.
        let mut reboot_stamp = base_stamp;
        reboot_stamp.boot_id[0] ^= 0xFF;
        let (_, after_reboot) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(reboot_stamp),
            Some(cache_bytes),
            false,
        )
        .expect("reboot verify");
        assert_eq!(after_reboot, BundleVerifyOutcome::HashedAndCached);

        let mut modified_stamp = base_stamp;
        modified_stamp.mtime_nsec = modified_stamp.mtime_nsec.wrapping_add(1);
        let (_, after_edit) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(modified_stamp),
            Some(cache_bytes),
            false,
        )
        .expect("edit verify");
        assert_eq!(after_edit, BundleVerifyOutcome::HashedAndCached);

        // 5. Corrupting the marker file fails marker validation and re-verifies cleanly.
        let fname = base_stamp.marker_filename();
        let marker_path = cache_dir.join(core::str::from_utf8(&fname[..35]).expect("utf8"));
        let mut corrupt = std::fs::read(&marker_path).expect("read marker");
        corrupt[90] ^= 0x01;
        std::fs::write(&marker_path, &corrupt).expect("corrupt marker");
        let (_, after_corrupt) = VerifiedBundleProof::verify_or_reuse_boot_marker(
            &slice,
            &trailer,
            Some(base_stamp),
            Some(cache_bytes),
            false,
        )
        .expect("corrupt marker verify");
        assert_eq!(after_corrupt, BundleVerifyOutcome::HashedAndCached);
    }
}
