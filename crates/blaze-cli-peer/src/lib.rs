//! LAN cache server and verified segment client for the Blaze CLI.

#![no_std]
#![feature(register_tool)]
#![register_tool(blaze)]
#![deny(blaze::std_use)]
#![forbid(unsafe_code)]
#![feature(allocator_ext)]

#[cfg(test)]
extern crate std;

pub mod peer;
