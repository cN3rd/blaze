//! Platform sandbox confinement and pure kernel authority policy.

#![no_std]

#[cfg(target_os = "linux")]
extern crate std;

pub mod effects;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod test_sandbox;

#[cfg(target_os = "linux")]
const fn cstr_from_nul(bytes: &[u8]) -> &core::ffi::CStr {
    match core::ffi::CStr::from_bytes_with_nul(bytes) {
        Ok(path) => path,
        Err(_) => panic!("invalid confinement path"),
    }
}

const fn u32_to_usize(value: u32) -> usize {
    let [a, b, c, d] = value.to_le_bytes();
    #[cfg(target_pointer_width = "64")]
    {
        usize::from_le_bytes([a, b, c, d, 0, 0, 0, 0])
    }
    #[cfg(target_pointer_width = "32")]
    {
        usize::from_le_bytes([a, b, c, d])
    }
}

#[cfg(test)]
mod test_support {
    #[track_caller]
    pub(crate) fn ok<T, E: core::fmt::Debug>(result: Result<T, E>) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("expected Ok, got Err({error:?})"),
        }
    }

    #[track_caller]
    pub(crate) fn some<T>(option: Option<T>) -> T {
        match option {
            Some(value) => value,
            None => panic!("expected Some, got None"),
        }
    }
}
