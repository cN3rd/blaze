//! x86-64 instruction encoding into caller-provided byte buffers.

#![no_std]
#![forbid(unsafe_code)]
// #![deny(blaze::sans_io_core)]
// #![deny(blaze::std_use)]
// #![deny(blaze::implicit_allocator)]
// #![deny(blaze::process_static)]

#[cfg(test)]
extern crate alloc;

pub mod enc_x64;
