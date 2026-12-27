//! Shared package overlay for the run picker and interactive shell completions.

use blaze_fetch::pkg_index::{MAX_INDEX_BYTES, PkgIndexView};
use std::fs::{self, File};
use std::io::Read;

/// Filename of the optional live `BZIX01` package index under the resolved Blaze home.
pub const PKG_INDEX_NAME: &str = "pkg-index.bzix";

/// Extracts the package query from a `blaze run` target when it has the `~<query>` form.
///
/// Returns `None` for OS home-directory paths (`"~"`, `"~/foo"`, `"~\\foo"`) and for all
/// non-tilde targets (`"./foo"`, `"github:owner/repo"`, etc.).
#[must_use]
pub fn parse_tilde_query(raw_dir: &str) -> Option<&str> {
    let rest = raw_dir.strip_prefix('~')?;
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
        return None;
    }
    Some(rest)
}

/// Loads optional `pkg-index.bzix` from the resolved Blaze home if present and within
/// [`MAX_INDEX_BYTES`]. Returns `None` when absent or unreadable so callers transparently serve
/// the curated built-in seed.
pub fn load_home_pkg_index_bytes() -> Option<Vec<u8>> {
    let blaze = crate::cli_util::blaze_home().ok()?;
    let user = crate::cli_util::user_home().ok()?;
    let home = crate::home::HomeRoot::resolve(blaze.as_deref(), user.as_deref())?;
    let path = home.store_dir().join(PKG_INDEX_NAME);
    let stamp = fs::symlink_metadata(&path).ok()?;
    if !stamp.is_file() {
        return None;
    }
    let len = match usize::try_from(stamp.len()) {
        Ok(len) if len <= MAX_INDEX_BYTES => len,
        Ok(_) | Err(_) => return None,
    };
    let mut raw = Vec::new();
    File::open(&path).ok()?.take((len + 1) as u64).read_to_end(&mut raw).ok()?;
    let after = fs::symlink_metadata(&path).ok()?;
    (raw.len() == len && after.len() == stamp.len() && after.modified().ok() == stamp.modified().ok()).then_some(raw)
}

/// Verifies `bytes` as a `BZIX01` package index view once (Rule 74), logging and ignoring any
/// corrupt local overlay so interactive completions and the picker never break on a stale file.
pub fn open_home_pkg_index(bytes: &[u8]) -> Option<PkgIndexView<'_>> {
    match PkgIndexView::open(bytes) {
        Ok(view) => Some(view),
        Err(err) => {
            drop(err);
            None
        }
    }
}
