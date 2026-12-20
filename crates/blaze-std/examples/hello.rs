//! A program in the capability style under plain rustc: `main` takes its world, and
//! `#[bstd::main]` makes the process's `main` that hands it over (bstd::entry).

#![feature(macro_attr, register_tool, custom_inner_attributes)]
#![forbid(unsafe_code)]
#![register_tool(blaze)]

use bstd::{Cx, entry::Error, out::Out};

#[bstd::main]
fn main(cx: &Cx, out: Out) -> Result<(), Error> {
    out.line(cx, "hello from bstd")?;
    Ok(())
}
