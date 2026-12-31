use rustix::io::Errno;
use std::ffi::{CStr, c_int, c_void};

fn last_error() -> Errno {
    Errno::from_raw_os_error(std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

#[link(name = "System")]
unsafe extern "C" {
    fn acl_get_file(path: *const libc::c_char, kind: c_int) -> *mut c_void;
    fn acl_get_entry(acl: *mut c_void, index: c_int, entry: *mut *mut c_void) -> c_int;
    fn acl_free(acl: *mut c_void) -> c_int;
}

pub(crate) fn has_extended_acl(path: &CStr) -> Result<bool, Errno> {
    // SAFETY: the path is NUL-terminated and the returned ACL is released below.
    let acl = unsafe { acl_get_file(path.as_ptr(), 0x100) };
    if acl.is_null() {
        let error = last_error();
        return if error == Errno::NOENT { Ok(false) } else { Err(error) };
    }
    let mut entry = std::ptr::null_mut();
    // SAFETY: acl is a live ACL and entry is writable.
    let found = unsafe { acl_get_entry(acl, 0, &mut entry) };
    let result = if found == 0 {
        Ok(true)
    } else {
        let error = last_error();
        if error == Errno::INVAL { Ok(false) } else { Err(error) }
    };
    // SAFETY: release the ACL exactly once, preserving any earlier lookup error.
    if unsafe { acl_free(acl) } != 0 {
        return result.and(Err(last_error()));
    }
    result
}

pub(crate) fn timebase() -> (u32, u32) {
    let mut info = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: info is writable and the system fills both fields.
    let status = unsafe { libc::mach_timebase_info(&mut info) };
    if status != 0 || info.numer == 0 || info.denom == 0 {
        std::process::abort();
    }
    (info.numer, info.denom)
}

pub(crate) fn child_usage(pid: i32) -> Result<libc::rusage_info_v4, Errno> {
    // SAFETY: the zeroed C struct has no invalid bit patterns and is writable.
    let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
    // SAFETY: proc_pid_rusage fills a v4 struct for the requested pid.
    let status = unsafe {
        libc::proc_pid_rusage(
            pid,
            libc::RUSAGE_INFO_V4,
            (&mut info as *mut libc::rusage_info_v4).cast(),
        )
    };
    if status != 0 { Err(last_error()) } else { Ok(info) }
}
