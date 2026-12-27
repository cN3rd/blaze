//! AArch64 machine SSA, verification and register allocation.

#![no_std]
#![forbid(unsafe_code)]
// #![blaze::sans_io]
// #![deny(blaze::sans_io_core)]
// #![deny(blaze::std_use)]
// #![deny(blaze::implicit_allocator)]
// #![deny(blaze::process_static)]

extern crate alloc;

pub mod mfunc;
pub mod mra;
pub mod mra_chordal;
pub use mra::mra_fast;

#[cfg(test)]
#[track_caller]
fn must_ok<T, E: core::fmt::Debug>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("expected success, got {error:?}"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_err<T: core::fmt::Debug, E>(result: Result<T, E>) -> E {
    match result {
        Err(error) => error,
        Ok(value) => panic!("expected failure, got {value:?}"),
    }
}

#[cfg(test)]
#[track_caller]
fn must_some<T>(value: Option<T>) -> T {
    match value {
        Some(inner) => inner,
        None => panic!("expected Some, got None"),
    }
}
