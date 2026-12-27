//! `front2` integration for item/module-level `comptime for T in [...] { <items>* }`.
//!
//! Delegates 100% of extraction, validation, hygienic type-binding substitution, and ZIR slab
//! lowering to [`blaze_zir::comptime_item_for`] (Rule 30: zero duplicate expansion mechanism).
//!
//! Wired live into both [`super::inspect::inspect_source_detailed`] and
//! [`super::inspect_view::inspect_file_view`] so every inspected Blaze source file shares one
//! consistent expanded coordinate space and solves all expanded trait/inherent `impl`s.

use blaze_own::Alloc;
use blaze_zir::{
    ExpandedFileItemFors, ItemComptimeForError, ZirSlab, expand_file_item_comptime_fors,
};
use edition::PackageEdition;

use crate::guarded::Covariant;

/// Owned result of expanding item-level `comptime for` blocks in one source text.
///
/// Compact wrapper over [`ExpandedFileItemFors`] (zero allocations when unchanged; owns the
/// expanded UTF-8 text and validated [`ZirSlab`] when one or more blocks expanded).
pub(crate) struct ExpandedSource<'a> {
    inner: Covariant<'a, ExpandedFileItemFors>,
}

impl<'a> ExpandedSource<'a> {
    #[cfg(test)]
    /// Returns `true` when at least one item-level `comptime for` block was expanded.
    #[inline]
    pub(crate) fn is_expanded(&self) -> bool {
        matches!(&*self.inner, ExpandedFileItemFors::Expanded(_))
    }

    #[cfg(test)]
    /// Borrows the expanded source text when expansion occurred, or `None` when unchanged.
    #[inline]
    pub(crate) fn expanded_text(&self) -> Option<&str> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(payload.source.as_str()),
        }
    }

    #[cfg(test)]
    /// Borrows the validated expanded [`ZirSlab`] when expansion occurred, or `None` when unchanged.
    #[inline]
    pub(crate) fn slab(&self) -> Option<&ZirSlab> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(&payload.slab),
        }
    }

    #[cfg(test)]
    /// Number of item-level `comptime for` blocks expanded (0 when unchanged).
    #[inline]
    pub(crate) fn expanded_block_count(&self) -> usize {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => 0,
            ExpandedFileItemFors::Expanded(payload) => payload.expanded_block_count,
        }
    }

    #[cfg(test)]
    /// Number of top-level items emitted by the expanded `comptime for` blocks (0 when unchanged).
    #[inline]
    pub(crate) fn expanded_item_count(&self) -> usize {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => 0,
            ExpandedFileItemFors::Expanded(payload) => payload.expanded_item_count,
        }
    }

    #[cfg(test)]
    /// Deterministic 32-byte item-relative expansion digest when expansion occurred.
    #[inline]
    pub(crate) fn digest(&self) -> Option<[u8; 32]> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(payload.digest),
        }
    }
}

#[cfg(test)]
/// Expands all item/module-level `comptime for` blocks in `source` for `edition`, using the
/// edition's default syntax extensions combined with any written `#![blaze::...]` attributes in
/// `source`.
pub(crate) fn expand_source_item_comptime_fors<'a>(
    source: &str,
    edition: PackageEdition,
    alloc: Alloc<'a>,
) -> Result<ExpandedSource<'a>, ItemComptimeForError> {
    let extensions = edition::Extensions::NONE;
    let expanded = {
        expand_file_item_comptime_fors(source, edition.syntax, extensions, alloc)
    }?;
    Ok(ExpandedSource {
        inner: Covariant::new(expanded, alloc),
    })
}

#[cfg(test)]
mod tests {






    #[cfg(not(test))]
    const NO_CORE_HEAD: &str = r#"#![feature(no_core, lang_items)]
#![no_core]

#[lang = "sized"]
trait Sized {}

#[lang = "copy"]
trait Copy {}
"#;

}
