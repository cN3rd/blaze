//! Resolve a checkout and pin its optional comparison commit before reading any tables.
use std::path::{Path, PathBuf};

use super::fail;
use std::process::Command;

/// Keep Git paths and blobs exact. Lossy decoding can turn distinct file names
/// into the same path or silently change a ratchet row.
pub(crate) fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let ran = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| format!("git did not start in {}: {error}", root.display()))?;
    if !ran.status.success() {
        return Err(format!(
            "`git {}` in {} exited {}: {}",
            args.join(" "),
            root.display(),
            ran.status,
            String::from_utf8_lossy(&ran.stderr).trim(),
        ));
    }
    String::from_utf8(ran.stdout).map_err(|error| {
        format!("`git {}` in {} returned non-UTF-8 output: {error}", args.join(" "), root.display())
    })
}

pub(crate) fn resolve(script: &str, root: &str, base: Option<&str>) -> (PathBuf, Option<String>) {
    let root =
        std::fs::canonicalize(root).unwrap_or_else(|e| fail(script, &format!("{root}: {e}")));
    if !root.is_dir() {
        fail(script, &format!("{} is not a directory", root.display()));
    }
    let base = base.map(|name| {
        if name.trim().is_empty() || name.starts_with('-') {
            fail(script, &format!("invalid comparison base {name:?}"));
        }
        let spec = format!("{name}^{{commit}}");
        let output = git(&root, &["rev-parse", "--verify", "--end-of-options", &spec])
            .unwrap_or_else(|e| fail(script, &format!("cannot resolve base {name:?}: {e}")));
        let id = output.trim();
        if !matches!(id.len(), 40 | 64) || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            fail(script, &format!("unexpected commit id for {name:?}: {output:?}"));
        }
        id.to_owned()
    });
    (root, base)
}
