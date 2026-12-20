//! Hardware-specific byte scanning for the lexers: newline counting and
//! iteration, JSON whitespace and string scanning, common prefixes.
//!
//! The [`simd`] module picks NEON, AVX2, SSE2, or SWAR at compile time.
//! General byte and substring search is the `memchr` crate.

#![no_std]
#![feature(register_tool, custom_inner_attributes)]
#![register_tool(blaze)]
#![blaze::sans_io]
#![deny(blaze::sans_io_core, blaze::std_use, blaze::implicit_allocator, blaze::process_static)]
#![deny(unsafe_code)]
#![cfg_attr(
    not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
    )),
    forbid(unsafe_code)
)]
#![blaze::trust(unsafe, reason = "audited NEON/SSE2/AVX2 SIMD intrinsics isolated inside simd::{neon, x86} with explicit SAFETY invariants")]

#[cfg(test)]
extern crate alloc;

pub mod simd;

#[cfg(test)]
mod tests;

pub use blaze_int;
