//! The package edition controls written globs even in blocks with no other items.
use super::assertions::must_ok;
use super::check::with_names;
use blaze_scope::names::Written;
use blaze_scope::resolve::NamesNote;
use blaze_scope::task::LowerNoteKind;
use blaze_surface::{Namespace, PathKind, ScopeError};
use edition::BlazeEdition;

const MODULE: &str = "#![no_core]\nmod inner { pub fn answer() -> i32 { 42 } }";
const GLOB: &str = "inner::*";

