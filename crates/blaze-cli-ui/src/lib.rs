#![no_std]
#![feature(allocator_ext, register_tool)]
#![register_tool(blaze)]
#![deny(blaze::std_use)]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod compile_stats;
pub mod engine_times;
pub mod util;
