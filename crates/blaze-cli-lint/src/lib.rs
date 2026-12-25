//! Lint configuration, unit planning and finding records for the Blaze CLI.

#![no_std]
// #![deny(blaze::std_use)]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod lints;
