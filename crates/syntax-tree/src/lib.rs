//! blaze's lossless syntax trees: flat trees ([`FlatTree`]) and the cursors over them.
#![forbid(
    // missing_debug_implementations,
    unconditional_recursion,
    future_incompatible,
    // missing_docs,
)]
#![deny(unsafe_code)]
#![feature(allocator_api)]
#![feature(register_tool)]
#![register_tool(blaze)]

#[cfg(test)]
#[global_allocator]
static ALLOC: blaze_alloc_count::Counting = blaze_alloc_count::Counting;

#[expect(unsafe_code, reason = "cursor roots use intrusive reference counting")]
pub mod cursor;

pub mod api;
mod flat;
mod syntax_text;
mod utility_types;

pub mod ast;
pub mod view;

pub use blaze_bytes::Text;
pub use text_size::{TextLen, TextRange, TextSize};

fn checked_text_range(start: TextSize, end: TextSize) -> Option<TextRange> {
    (start <= end).then(|| TextRange::new(start, end))
}

fn checked_text_range_at(start: TextSize, len: TextSize) -> Option<TextRange> {
    Some(TextRange::new(start, start.checked_add(len)?))
}

fn checked_text_slice(range: TextRange, text: &str) -> Option<&str> {
    text.get(usize::from(range.start())..usize::from(range.end()))
}

pub use crate::{
    api::{
        Language, SyntaxElement, SyntaxElementChildren, SyntaxNode, SyntaxNodeChildren,
        SyntaxNodeChildrenWhere, SyntaxToken,
    },
    flat::{Expand, FlatTree, FlatTreeBuilder, FlatTreeSink, ImageError, Splice, IMAGE_LAYOUT},
    syntax_text::SyntaxText,
    utility_types::{Direction, NodeOrToken, TokenAtOffset, WalkEvent},
};

/// SyntaxKind is a type tag for each token or node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxKind(pub u16);
