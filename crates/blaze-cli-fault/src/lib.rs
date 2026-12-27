//! Fault reports and unbuilt function stubs shared by Blaze CLI drivers.

#![no_std]
// #![deny(blaze::std_use)]
#![forbid(unsafe_code)]
extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod run_fault;
pub mod unbuilt_stub;
