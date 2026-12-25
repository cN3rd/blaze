#![no_std]
#![feature(register_tool)]
#![register_tool(blaze)]
#![deny(blaze::std_use)]
#![forbid(unsafe_code)]
#![feature(allocator_ext)]

#[cfg(test)]
extern crate std;

pub mod journal_wire;
pub mod roster;
