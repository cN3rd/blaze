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
pub struct ExpandedSource<'a> {
    inner: Covariant<'a, ExpandedFileItemFors>,
}

impl<'a> ExpandedSource<'a> {
    /// Returns `true` when at least one item-level `comptime for` block was expanded.
    #[inline]
    pub fn is_expanded(&self) -> bool {
        matches!(&*self.inner, ExpandedFileItemFors::Expanded(_))
    }

    /// Borrows the expanded source text when expansion occurred, or `None` when unchanged.
    #[inline]
    pub fn expanded_text(&self) -> Option<&str> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(payload.source.as_str()),
        }
    }

    /// Borrows the validated expanded [`ZirSlab`] when expansion occurred, or `None` when unchanged.
    #[inline]
    pub fn slab(&self) -> Option<&ZirSlab> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(&payload.slab),
        }
    }

    /// Number of item-level `comptime for` blocks expanded (0 when unchanged).
    #[inline]
    pub fn expanded_block_count(&self) -> usize {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => 0,
            ExpandedFileItemFors::Expanded(payload) => payload.expanded_block_count,
        }
    }

    /// Number of top-level items emitted by the expanded `comptime for` blocks (0 when unchanged).
    #[inline]
    pub fn expanded_item_count(&self) -> usize {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => 0,
            ExpandedFileItemFors::Expanded(payload) => payload.expanded_item_count,
        }
    }

    /// Deterministic 32-byte item-relative expansion digest when expansion occurred.
    #[inline]
    pub fn digest(&self) -> Option<[u8; 32]> {
        match &*self.inner {
            ExpandedFileItemFors::Unchanged => None,
            ExpandedFileItemFors::Expanded(payload) => Some(payload.digest),
        }
    }
}

/// Expands all item/module-level `comptime for` blocks in `source` for `edition`, using the
/// edition's default syntax extensions combined with any written `#![blaze::...]` attributes in
/// `source`.
pub fn expand_source_item_comptime_fors<'a>(
    source: &str,
    edition: PackageEdition,
    alloc: Alloc<'a>,
) -> Result<ExpandedSource<'a>, ItemComptimeForError> {
    let extensions = edition::Extensions::NONE
        .with(blaze_zir::detect_blaze_extensions(source));
    let expanded = {
        expand_file_item_comptime_fors(source, edition.syntax, extensions, alloc)
    }?;
    Ok(ExpandedSource {
        inner: Covariant::new(expanded, alloc),
    })
}

#[cfg(test)]
mod tests {
    use blaze_own::TextHead;
    use blaze_zir::{ItemIdx, ItemKind, extract_impl_receiver_name};

    use super::{ItemComptimeForError, ZirSlab, expand_source_item_comptime_fors};
    use crate::front2::inspect::{
        InspectError, InspectOpts, RUST_2024, inspect_source,
    };

    const NO_CORE_HEAD: &str = r#"#![feature(no_core, lang_items)]
#![no_core]

#[lang = "sized"]
trait Sized {}

#[lang = "copy"]
trait Copy {}
"#;

    fn collect_impl_receivers<'s>(slab: &'s ZirSlab) -> std::vec::Vec<(&'s str, [u8; 32])> {
        let view = slab.view();
        let mut out = std::vec::Vec::new();
        for i in 0..view.item_kind.len() {
            if view.item_kind[i] != ItemKind::Impl.byte() {
                continue;
            }
            if let Ok(idx_u32) = u32::try_from(i) {
                if let Some(receiver) = extract_impl_receiver_name(view, ItemIdx(idx_u32)) {
                    out.push((receiver, view.item_sig_hash[i]));
                }
            }
        }
        out
    }

}
