//! Data includes, signature identities and unit graph payloads shared by Blaze CLI tasks.

#![no_std]
// #![deny(blaze::std_use)]
#![forbid(unsafe_code)]
extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod data_include;
pub mod graph_payload;
pub mod signature;
