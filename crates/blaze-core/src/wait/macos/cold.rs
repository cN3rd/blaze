//! Resolve the macOS 14.4 address-wait functions on first use rather than at load time.

use core::ffi::{c_int, c_void};
use std::sync::OnceLock;

fn symbol(name: &'static core::ffi::CStr) -> usize {
    // SAFETY: RTLD_DEFAULT searches libraries already loaded into this process.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    assert!(!found.is_null(), "required macOS address-wait symbol {name:?} is unavailable");
    found as usize
}

pub(super) unsafe fn os_sync_wait_on_address(
    addr: *mut c_void,
    value: u64,
    size: usize,
    flags: u32,
) -> c_int {
    static CALL: OnceLock<usize> = OnceLock::new();
    // SAFETY: this symbol's C signature is defined in os/os_sync_wait_on_address.h.
    let call: unsafe extern "C" fn(*mut c_void, u64, usize, u32) -> c_int =
        unsafe { core::mem::transmute(*CALL.get_or_init(|| symbol(c"os_sync_wait_on_address"))) };
    unsafe { call(addr, value, size, flags) }
}

pub(super) unsafe fn os_sync_wait_on_address_with_deadline(
    addr: *mut c_void,
    value: u64,
    size: usize,
    flags: u32,
    clockid: u32,
    deadline: u64,
) -> c_int {
    static CALL: OnceLock<usize> = OnceLock::new();
    // SAFETY: this symbol's C signature is defined in os/os_sync_wait_on_address.h.
    let call: unsafe extern "C" fn(*mut c_void, u64, usize, u32, u32, u64) -> c_int = unsafe {
        core::mem::transmute(*CALL.get_or_init(|| symbol(c"os_sync_wait_on_address_with_deadline")))
    };
    unsafe { call(addr, value, size, flags, clockid, deadline) }
}

pub(super) unsafe fn os_sync_wake_by_address_any(
    addr: *mut c_void,
    size: usize,
    flags: u32,
) -> c_int {
    static CALL: OnceLock<usize> = OnceLock::new();
    // SAFETY: this symbol's C signature is defined in os/os_sync_wait_on_address.h.
    let call: unsafe extern "C" fn(*mut c_void, usize, u32) -> c_int = unsafe {
        core::mem::transmute(*CALL.get_or_init(|| symbol(c"os_sync_wake_by_address_any")))
    };
    unsafe { call(addr, size, flags) }
}

pub(super) unsafe fn os_sync_wake_by_address_all(
    addr: *mut c_void,
    size: usize,
    flags: u32,
) -> c_int {
    static CALL: OnceLock<usize> = OnceLock::new();
    // SAFETY: this symbol's C signature is defined in os/os_sync_wait_on_address.h.
    let call: unsafe extern "C" fn(*mut c_void, usize, u32) -> c_int = unsafe {
        core::mem::transmute(*CALL.get_or_init(|| symbol(c"os_sync_wake_by_address_all")))
    };
    unsafe { call(addr, size, flags) }
}
