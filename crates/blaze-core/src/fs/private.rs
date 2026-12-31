//! [`crate::Effect::Private`]: a directory made the user's alone, and checked to be with
//! everything under it.
//!
//! On Unix that is each file's owner and mode. The directory is made 0o700 and kept so, so what
//! blaze writes in it is reached by no one else whatever the umask gave each file; a file under
//! it is refused for being another user's or anyone's to write, and for its group's to write
//! while the directory lets its group in. On Windows it is the owner and the access list: a
//! directory made under the user's profile inherits one that lets in the user, the system and
//! the administrators, and one that lets anyone else write is refused.

use std::{io, path::Path};

use crate::{Access, FileName};

/// Checks that a single directory `dir` (without walking its children or mutating its mode)
/// belongs to the current user, is not writable by group or others, and on macOS has no extended
/// ACL entries (`ACL_TYPE_EXTENDED`, issue #1617). Returns `Err(NotFound)` if `dir` does not
/// exist yet.
pub fn check_dir_private(dir: &Path) -> io::Result<Access> {
    os::check_single(dir)
}

/// `#![no_std]`-friendly wrapper around [`check_dir_private`] for `bstd::fs::Fs::home`: checks
/// `<home>/<folder>` on the host filesystem, returning `None` when absent or `Access::Alone`,
/// or `Some((full_path, access))` when the directory is not private to this user (wrong owner,
/// group/other write bits, macOS extended ACL, or unreadable metadata).
pub fn check_home_dir_private(home: &str, folder: &str) -> Option<(std::string::String, Access)> {
    let full = Path::new(home).join(folder);
    match check_dir_private(&full) {
        Ok(Access::Alone) => None,
        Ok(access) => Some((full.to_string_lossy().into_owned(), access)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(_) => Some((full.to_string_lossy().into_owned(), Access::Unknown)),
    }
}

pub(crate) fn private(dir: &Path, name: &FileName) -> io::Result<Option<(FileName, Access)>> {
    os::make(dir)?;
    let (access, gate) = os::top(dir)?;
    if access != Access::Alone {
        return Ok(Some((name.clone(), access)));
    }
    os::close(dir)?;
    fn walk(
        path: &Path,
        name: &FileName,
        gate: &os::Gate,
    ) -> io::Result<Option<(FileName, Access)>> {
        let mut entries = std::fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let child = entry
                .file_name()
                .to_str()
                .and_then(|child| FileName::new(&format!("{name}/{child}")))
                .ok_or_else(|| io::Error::other("a name that is not a file name"))?;
            let path = entry.path();
            match os::under(&path, gate) {
                Ok(Access::Alone) => {}
                Ok(access) => return Ok(Some((child, access))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
            if entry.file_type()?.is_dir() {
                if let Some(found) = walk(&path, &child, gate)? {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    }
    walk(dir, name, &gate)
}

#[cfg(unix)]
#[cfg_attr(
    target_os = "macos",
    expect(unsafe_code, reason = "macOS ACL queries use the native C ABI")
)]
mod os {
    use std::{
        io,
        os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _},
        path::Path,
    };

    use crate::Access;
    use libc::uid_t;

    /// What the bits of a file under the directory must not have, and whose it must be.
    pub(super) struct Gate {
        user: uid_t,
        refused: u32,
    }

    pub(super) fn make(dir: &Path) -> io::Result<()> {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
    }

    /// Checks `dir` alone (owner, group/other write bits, and on macOS extended ACL) without
    /// mutating permissions or recursing into children.
    pub(super) fn check_single(dir: &Path) -> io::Result<Access> {
        let meta = std::fs::metadata(dir)?;
        let user = crate::raw::euid();
        let access = of(&meta, user, 0o022);
        if access != Access::Alone {
            return Ok(access);
        }
        check_acl(dir)
    }

    /// The directory's access, and what of a file's bits under it lets someone else write it:
    /// others' always, the group's while the directory lets its group through. Also takes the
    /// group's and others' bits off the directory in one `metadata` call when already needed.
    pub(super) fn top(dir: &Path) -> io::Result<(Access, Gate)> {
        let meta = std::fs::metadata(dir)?;
        let user = crate::raw::euid();
        let mode = meta.mode();
        let refused = if mode & 0o010 != 0 { 0o022 } else { 0o002 };
        let mut access = of(&meta, user, 0o022);
        if access == Access::Alone {
            access = check_acl(dir)?;
        }
        if access == Access::Alone && mode & 0o077 != 0 {
            let mut permissions = meta.permissions();
            permissions.set_mode(mode & !0o077);
            std::fs::set_permissions(dir, permissions)?;
        }
        Ok((access, Gate { user, refused }))
    }

    /// Already closed in [`top`] when `Access::Alone`.
    pub(super) fn close(_dir: &Path) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn under(path: &Path, gate: &Gate) -> io::Result<Access> {
        let access = of(&std::fs::metadata(path)?, gate.user, gate.refused);
        if access != Access::Alone {
            return Ok(access);
        }
        check_acl(path)
    }

    /// On macOS, refuses any path carrying an extended ACL (`ACL_TYPE_EXTENDED`, issue #1617)
    /// because an inherited ACL can grant read/write/connect access that POSIX `0700` hides.
    #[cfg(target_os = "macos")]
    fn check_acl(path: &Path) -> io::Result<Access> {
        unsafe extern "C" {
            fn acl_get_file(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
            fn acl_get_entry(
                acl: *mut libc::c_void,
                index: libc::c_int,
                entry: *mut *mut libc::c_void,
            ) -> libc::c_int;
            fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
        }
        let Ok(cpath) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
            return Ok(Access::Unknown);
        };
        // SAFETY: cpath is NUL-terminated; a successful ACL lookup transfers one allocation.
        let acl = unsafe { acl_get_file(cpath.as_ptr(), 0x100) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(libc::ENOENT) {
                Ok(Access::Alone)
            } else {
                Err(error)
            };
        }
        let mut entry = core::ptr::null_mut();
        // SAFETY: acl remains owned and live until acl_free below.
        let found = unsafe { acl_get_entry(acl, 0, &mut entry) };
        let result = if found == 0 {
            Ok(Access::ExtendedAcl)
        } else {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINVAL) { Ok(Access::Alone) } else { Err(error) }
        };
        // SAFETY: exactly one successful acl_get_file allocation is freed.
        if unsafe { acl_free(acl) } != 0 {
            result.and(Err(io::Error::last_os_error()))
        } else {
            result
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn check_acl(_path: &Path) -> io::Result<Access> {
        Ok(Access::Alone)
    }

    fn of(meta: &std::fs::Metadata, user: uid_t, refused: u32) -> Access {
        if meta.uid() != user {
            Access::OtherUser
        } else if meta.mode() & refused != 0 {
            Access::OthersWrite
        } else {
            Access::Alone
        }
    }
}

#[cfg(windows)]
#[expect(unsafe_code, reason = "GetSecurityInfo, the token's user and the access list's entries")]
mod os {
    use std::{
        ffi::c_void,
        fs::OpenOptions,
        io,
        os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _},
        path::Path,
        ptr,
    };

    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, LocalFree},
        Security::{
            ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetTokenInformation, IsWellKnownSid,
            OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinLocalSystemSid,
        },
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, READ_CONTROL},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use crate::Access;

    /// The kinds of entry that let someone in and that keep someone out. Any other kind lets in
    /// on a condition this does not evaluate, and is taken to let in.
    const ALLOWED: u8 = 0;
    const DENIED: u8 = 1;
    /// An entry with this is for what is made in a directory and not for the directory.
    const INHERIT_ONLY: u8 = 0x8;

    /// What changes a file or what is in a directory, or who may: writing and appending (in a
    /// directory, adding a file and adding a directory), deleting it or what is in it, changing
    /// its list or its owner, and the generic rights that stand for those.
    const WRITES: u32 =
        0x2 | 0x4 | 0x40 | 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x4000_0000 | 0x1000_0000;

    /// The identifier of the user the process runs as, in the buffer that holds it: a
    /// `TOKEN_USER` at its start, in words so that it is aligned.
    pub(super) struct Gate(Vec<u64>);

    impl Gate {
        fn user(&self) -> PSID {
            // SAFETY: the buffer holds what `GetTokenInformation` wrote, which starts with a
            // `TOKEN_USER`; its `Sid` points into the buffer, which lives as long as `self`.
            unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
        }
    }

    /// A handle that is closed when this is dropped.
    struct Token(HANDLE);

    impl Drop for Token {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `OpenProcessToken` and is closed once, here.
            unsafe { CloseHandle(self.0) };
        }
    }

    /// What `GetSecurityInfo` allocated, freed when this is dropped.
    struct Descriptor(*mut c_void);

    impl Drop for Descriptor {
        fn drop(&mut self) {
            // SAFETY: the pointer came from `GetSecurityInfo`, which says to free it so; once.
            unsafe { LocalFree(self.0) };
        }
    }

    pub(super) fn make(dir: &Path) -> io::Result<()> {
        std::fs::create_dir_all(dir)
    }

    pub(super) fn check_single(dir: &Path) -> io::Result<Access> {
        let gate = Gate(user()?);
        of(dir, &gate)
    }

    pub(super) fn top(dir: &Path) -> io::Result<(Access, Gate)> {
        let gate = Gate(user()?);
        Ok((of(dir, &gate)?, gate))
    }

    /// Nothing: a directory's list is what it inherited, and one that lets others in is refused.
    pub(super) fn close(_: &Path) -> io::Result<()> {
        Ok(())
    }

    pub(super) fn under(path: &Path, gate: &Gate) -> io::Result<Access> {
        of(path, gate)
    }

    fn user() -> io::Result<Vec<u64>> {
        let mut token = ptr::null_mut();
        // SAFETY: `GetCurrentProcess` takes nothing and returns the process's pseudo-handle,
        // which needs no closing; `token` is where the token's handle goes.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Token(token);
        let mut len = 0;
        // SAFETY: with no buffer the call only says how long one has to be, in `len`.
        let probe =
            unsafe { GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut len) };
        if probe != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "TokenUser probe returned no user",
            ));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error()
            != Some(i32::try_from(ERROR_INSUFFICIENT_BUFFER).map_err(io::Error::other)?)
        {
            return Err(error);
        }
        let room = len;
        let bytes = usize::try_from(room).map_err(io::Error::other)?;
        if bytes < size_of::<TOKEN_USER>() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "short TOKEN_USER buffer"));
        }
        // alloc: once per check, the token's user
        let words = crate::chunks_for(bytes, size_of::<u64>());
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(words).map_err(io::Error::other)?;
        buffer.resize(words, 0u64);
        // SAFETY: the aligned buffer holds at least the original `room` bytes.
        let got = unsafe {
            GetTokenInformation(token.0, TokenUser, buffer.as_mut_ptr().cast(), room, &mut len)
        };
        if got == 0 {
            return Err(io::Error::last_os_error());
        }
        if len > room || usize::try_from(len).map_err(io::Error::other)? < size_of::<TOKEN_USER>() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid TOKEN_USER length"));
        }
        Ok(buffer)
    }

    /// Whether `sid` is the user, the system or the administrators.
    ///
    /// # Safety
    ///
    /// `sid` and `user` point at valid identifiers.
    unsafe fn trusted(sid: PSID, user: PSID) -> bool {
        // SAFETY: both are valid identifiers, by the caller.
        unsafe {
            EqualSid(sid, user) != 0
                || IsWellKnownSid(sid, WinLocalSystemSid) != 0
                || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
        }
    }

    fn of(path: &Path, gate: &Gate) -> io::Result<Access> {
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let user = gate.user();
        let (mut owner, mut list): (PSID, *mut ACL) = (ptr::null_mut(), ptr::null_mut());
        let mut descriptor = ptr::null_mut();
        // SAFETY: the handle is of an open file, opened with `READ_CONTROL`; the three pointers
        // are where the owner, the list and the descriptor that holds both are put.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                &mut list,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != ERROR_SUCCESS {
            return Ok(Access::Unknown);
        }
        let _descriptor = Descriptor(descriptor);
        // SAFETY: `owner` is in the descriptor, which is alive, and `user` in the gate's buffer.
        if owner.is_null() || !unsafe { trusted(owner, user) } {
            return Ok(Access::OtherUser);
        }
        // No list at all lets everyone do everything.
        if list.is_null() {
            return Ok(Access::OthersWrite);
        }
        // SAFETY: `list` is in the descriptor, which is alive.
        let entries = unsafe { (*list).AceCount };
        for at in 0..u32::from(entries) {
            let mut entry: *mut c_void = ptr::null_mut();
            // SAFETY: `list` is a valid list and `at` is below its count of entries.
            if unsafe { GetAce(list, at, &mut entry) } == 0 {
                return Ok(Access::Unknown);
            }
            if entry.is_null() {
                return Ok(Access::Unknown);
            }
            // SAFETY: GetAce returns a live ACE_HEADER. Only its four bytes are common.
            let [kind, flags, lo, hi] = unsafe { entry.cast::<[u8; 4]>().read_unaligned() };
            let size = usize::from(u16::from_le_bytes([lo, hi]));
            if kind == DENIED || flags & INHERIT_ONLY != 0 {
                continue;
            }
            if size < 8 {
                return Ok(Access::Unknown);
            }
            // SAFETY: the checked entry contains four mask bytes after the header.
            let mask = unsafe { entry.byte_add(4).cast::<u32>().read_unaligned() };
            if mask & WRITES == 0 {
                continue;
            }
            if kind != ALLOWED || size < 16 {
                return Ok(Access::Unknown);
            }
            // SAFETY: ACCESS_ALLOWED_ACE has its SID at byte 8. The eight-byte SID
            // header fits, including its subauthority count at byte 1.
            let sid: PSID = unsafe { entry.byte_add(8) };
            // SAFETY: the SID header is in the live entry as checked above.
            let count = unsafe { sid.cast::<u8>().add(1).read() };
            if 16 + usize::from(count) * size_of::<u32>() > size {
                return Ok(Access::Unknown);
            }
            // SAFETY: `sid` is in the list, which the descriptor keeps alive, and `user` in the
            // gate's buffer; the owner's own rights are the owner's, who was found trusted.
            let known =
                unsafe { trusted(sid, user) || IsWellKnownSid(sid, WinCreatorOwnerRightsSid) != 0 };
            if !known {
                return Ok(Access::OthersWrite);
            }
        }
        Ok(Access::Alone)
    }
}

#[cfg(test)]
mod tests;
