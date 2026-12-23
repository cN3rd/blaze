//! Workspace files, launcher stubs, toolchain shelves and SDK discovery for Blaze.

#![feature(register_tool)]
#![register_tool(blaze)]
#![forbid(unsafe_code)]
#![feature(btreemap_alloc)]
#![feature(allocator_ext)]

pub mod launcher_stub;
pub mod sdk;
pub mod source_io;
pub mod toolchain;

#[cfg(test)]
mod test_support {
    use core::fmt::Debug;

    #[track_caller]
    pub(super) fn must_ok<#[blaze::linear] T, #[blaze::linear] E: Debug>(result: Result<T, E>, context: &str) -> T {
        match result {
            Ok(value) => value,
            Err(error) => panic!("{context}: {error:?}"),
        }
    }

    #[track_caller]
    pub(super) fn must_err<#[blaze::linear] T: Debug, #[blaze::linear] E>(result: Result<T, E>, context: &str) -> E {
        match result {
            Ok(value) => panic!("{context}: {value:?}"),
            Err(error) => error,
        }
    }

    #[track_caller]
    pub(super) fn must_some<#[blaze::linear] T>(option: Option<T>, context: &str) -> T {
        match option {
            Some(value) => value,
            None => panic!("{context}"),
        }
    }
}
