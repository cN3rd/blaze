//! Fault reports and unbuilt function stubs shared by Blaze CLI drivers.

#![no_std]
#![feature(allocator_ext, register_tool)]
#![register_tool(blaze)]
#![deny(blaze::std_use)]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod run_fault;
pub mod unbuilt_stub;
