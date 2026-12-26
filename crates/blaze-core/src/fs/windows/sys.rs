//! Windows filesystem paths and owned handles shared by file and stamp operations.

use std::{
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt as _,
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    },
    path::Path,
};

use windows_sys::Win32::{
    Foundation::{GetLastError, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        CreateFileW, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetVolumeInformationByHandleW, OPEN_EXISTING,
    },
};

/// `s` as a NUL-terminated wide string, or an error where it holds a NUL of its own.
pub(super) fn wide(s: &OsStr) -> io::Result<Vec<u16>> {
    // alloc: setup and the threads' calls; the port's paths are made by `Paths`.
    let mut wide: Vec<u16> = s.encode_wide().collect();
    if wide.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            // alloc: an error path.
            format!("{}: a NUL inside a name", s.to_string_lossy()),
        ));
    }
    wide.push(0);
    Ok(wide)
}

/// `path` made absolute, `\`-separated and verbatim (`\\?\`), so no length limit or
/// reinterpretation of its names applies, NUL-terminated.
pub(super) fn path(path: &Path) -> io::Result<Vec<u16>> {
    // alloc: setup and the threads' calls; the port's paths are made by `Paths`.
    let absolute = std::path::absolute(path)?;
    let text = absolute.as_os_str().to_string_lossy();
    if absolute.as_os_str().to_str().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            // alloc: an error path.
            format!("{text}: a path that is not Unicode"),
        ));
    }
    // alloc: as above.
    let text = text.replace('/', "\\");
    let verbatim = if text.starts_with(r"\\?\") {
        text
    } else if let Some(unc) = text.strip_prefix(r"\\") {
        // alloc: as above.
        format!(r"\\?\UNC\{unc}")
    } else {
        // alloc: as above.
        format!(r"\\?\{text}")
    };
    wide(OsStr::new(&verbatim))
}

/// Every other opener may read, write, rename and remove it meanwhile, as on Unix.
pub(super) const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// Open a NUL-terminated path without restricting other openers.
pub(super) fn open_shared(
    wide: &[u16],
    rights: u32,
    disposition: u32,
    flags: u32,
) -> io::Result<OwnedHandle> {
    if wide.last() != Some(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path missing its NUL terminator"));
    }
    // SAFETY: a NUL-terminated path; no security attributes or template. The returned
    // handle is newly owned, or an invalid handle with the last error still set.
    owned(unsafe {
        CreateFileW(
            wide.as_ptr(),
            rights,
            SHARE_ALL,
            core::ptr::null(),
            disposition,
            flags,
            core::ptr::null_mut(),
        )
    })
}

pub(super) fn open_existing(wide: &[u16], rights: u32, flags: u32) -> io::Result<OwnedHandle> {
    open_shared(wide, rights, OPEN_EXISTING, flags)
}

/// The file system's name and flags of the volume `handle` is on.
pub(super) fn volume_info(handle: &OwnedHandle) -> io::Result<(String, u32)> {
    let mut name = [0u16; 64];
    let mut flags = 0;
    // SAFETY: an open handle, a buffer of the length given and a flags word to write; the rest
    // is not asked for.
    check(unsafe {
        GetVolumeInformationByHandleW(
            handle_of(handle),
            core::ptr::null_mut(),
            0,
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            &mut flags,
            name.as_mut_ptr(),
            u32::try_from(name.len()).map_err(io::Error::other)?,
        )
    })?;
    let name = name.split(|&it| it == 0).next().unwrap_or_default();
    // alloc: once per watch or clone.
    Ok((String::from_utf16_lossy(name), flags))
}

/// The handle a call returned, or the error it set where it returned none.
pub(super) fn owned(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw.is_null() || raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a handle the call just made, owned by no one else.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// The handle std's `handle` owns, as the declarations take it; it stays `handle`'s.
pub(super) fn handle_of(handle: &impl std::os::windows::io::AsRawHandle) -> HANDLE {
    handle.as_raw_handle()
}

/// Ok where a call that returns a `BOOL` returned true.
pub(super) fn check(ok: windows_sys::core::BOOL) -> io::Result<()> {
    match ok {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The error code a call just set.
pub(super) fn last() -> u32 {
    // SAFETY: no arguments.
    unsafe { GetLastError() }
}

