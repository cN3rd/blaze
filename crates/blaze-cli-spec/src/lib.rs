//! Shared command declarations and their clap command tree.

#![feature(default_field_values)]
#![forbid(unsafe_code)]

pub mod blaze_app;
pub mod clap_app;

pub const FLAG_WORKSPACE: &str = "--workspace";
