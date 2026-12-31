//! The digests a spawn request and answer hold, one home (rule 30): a file's bytes, a served
//! tree. The proc-macro route (blaze-proc-macro/src/spawn_route.rs) uses these digests
//! for the same bytes.
//!
//! No allocation but the scratch the caller passes; no host.

use blaze_ids::ContentId;
use std::vec::Vec;

/// The domain of a file's digest (`Input::File`, `present`, `Seen::Read`).
pub const FILE_DOMAIN: &str = "blaze v2 spawn file 1";
/// The domain of a tree's digest (`Input::Tree`).
pub const TREE_DOMAIN: &str = "blaze v2 spawn tree 1";

/// A file's digest.
pub fn file_digest(bytes: &[u8]) -> ContentId {
    ContentId::of(FILE_DOMAIN, bytes)
}

/// Why a tree digest was not made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeError {
    /// The files were not strictly sorted by path: the one at `at` is not after the one before.
    Unsorted { at: usize },
    /// A path longer than `u32::MAX` bytes (`at`).
    PathTooLong { at: usize },
    /// The scratch buffer could not reserve more room.
    NoRoom(std::collections::TryReserveError),
}

/// A tree's digest, the coarse proof covering every file under it: for each file in path
/// order, its path's length (u32, little-endian), its path (relative to the tree) and its bytes'
/// [`file_digest`]. The bytes are the proc-macro route's, so one tree has one digest whoever
/// computes it. `files` must be strictly sorted by path (refused, never sorted here);
/// `scratch` is cleared and holds the encoding.
pub fn tree_digest<'f, I>(files: I, scratch: &mut Vec<u8>) -> Result<ContentId, TreeError>
where
    I: IntoIterator<Item = (&'f [u8], &'f [u8])>,
{
    scratch.clear();
    let mut prev: Option<&[u8]> = None;
    for (at, (path, bytes)) in files.into_iter().enumerate() {
        if prev.is_some_and(|p| p >= path) {
            return Err(TreeError::Unsorted { at });
        }
        prev = Some(path);
        let Ok(len) = u32::try_from(path.len()) else { return Err(TreeError::PathTooLong { at }) };
        super::extend_bytes(scratch, &len.to_le_bytes()).map_err(TreeError::NoRoom)?;
        super::extend_bytes(scratch, path).map_err(TreeError::NoRoom)?;
        super::extend_bytes(scratch, &file_digest(bytes).0).map_err(TreeError::NoRoom)?;
    }
    Ok(ContentId::of(TREE_DOMAIN, scratch.as_slice()))
}

#[cfg(test)]
mod tests {

    use super::*;

    /// The proc-macro route's bytes, written out by hand: a refactor that changes the encoding
    /// changes every key, and this test names it.
    #[test]
    fn tree_digest_is_the_proc_macro_routes_encoding() {
        let mut scratch = Vec::new();
        let files: [(&[u8], &[u8]); 2] = [(b"a.rs", b"fn a() {}"), (b"src/b.rs", b"")];
        let got = { tree_digest(files, &mut scratch) }.unwrap();
        let mut want = Vec::new();
        for (path, bytes) in files {
            let len = u32::try_from(path.len()).expect("fixture path length fits in u32");
            want.extend_from_slice(&len.to_le_bytes());
            want.extend_from_slice(path);
            want.extend_from_slice(&ContentId::of("blaze v2 spawn file 1", bytes).0);
        }
        assert_eq!(got, ContentId::of("blaze v2 spawn tree 1", want.as_slice()));
    }

    #[test]
    fn an_unsorted_tree_is_refused() {
        let mut scratch = Vec::new();
        let files: [(&[u8], &[u8]); 2] = [(b"b", b""), (b"a", b"")];
        let result = { tree_digest(files, &mut scratch) };
        assert_eq!(result, Err(TreeError::Unsorted { at: 1 }));
    }
}
