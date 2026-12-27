//! Engine record codecs, borrowed views and body coverage shared by Blaze CLI drivers.

#![no_std]
// #![deny(blaze::std_use)]
#![forbid(unsafe_code)]
extern crate alloc;

#[cfg(test)]
extern crate std;

pub mod covered;
pub mod engine_listing_record;
pub mod engine_member_rows;
pub mod engine_members_record;
pub mod expansion_texts;
pub mod sections;
pub mod unit;
pub mod list_name;
