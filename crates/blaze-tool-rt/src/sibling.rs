//! Resolve optional external `blaze-<command>` executables.

use core::fmt;
use std::collections::BTreeSet;
const MAX_NAME_LEN: usize = 255;

/// An external command must be a single portable token, never a path or flag.
pub fn valid_subcommand(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN - "blaze-".len()
        && !name.starts_with('-')
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Ordered candidate filesystem paths searched for a sibling binary:
/// 1. `<current_exe_dir>/<binary><exe_suffix>`
/// 2. `<BLAZE_HOME>/bin/<binary><exe_suffix>` (or `<user_home>/.blaze/bin/<binary><exe_suffix>`)
/// 3. Nonempty PATH entries in order, excluding previously tested paths.
#[derive(Debug, PartialEq, Eq)]
pub struct CandidatePaths {
    pub paths: Vec<String>,
}

/// Backslashes in Unix directory names are literal bytes.
fn parent_dir(exe_path: &str, sep: char) -> Option<&str> {
    let trimmed = exe_path.trim_end_matches(['/', sep]);
    let idx = trimmed.rfind(['/', sep])?;
    if idx == 0 { trimmed.get(..1) } else { trimmed.get(..idx) }
}

fn join_path(out: &mut String, dir: &str, parts: &[&str], sep: char, suffix: &str) {
    out.clear();
    out.push_str(dir.trim_end_matches(['/', sep]));
    if out.is_empty() && dir.starts_with(['/', sep]) {
        out.push(sep);
    }
    for part in parts {
        if !out.is_empty() && !out.as_str().ends_with(['/', sep]) {
            out.push(sep);
        }
        out.push_str(part);
    }
    out.push_str(suffix);
}

/// Computes the deterministic candidate paths for `binary_name` (plus `exe_suffix`, e.g. `""` on
/// Unix or `".exe"` on Windows), deduplicated in priority order.
pub fn candidate_paths(
    exe_path: Option<&str>,
    blaze_home_dir: Option<&str>,
    user_home_dir: Option<&str>,
    path_env: Option<&str>,
    binary_name: &str,
    exe_suffix: &str,
) -> CandidatePaths {
    // Both pieces must stay inside a single filename on either host.
    if ["", ".", ".."].contains(&binary_name)
        || binary_name.len().saturating_add(exe_suffix.len()) > MAX_NAME_LEN
        || [exe_path, blaze_home_dir, user_home_dir, path_env]
            .into_iter()
            .flatten()
            .any(|input| input.len() > 128 * 1024 || input.contains('\0'))
        || [binary_name, exe_suffix].iter().any(|part| part.contains(['/', '\\', ':', '\0']))
    {
        return CandidatePaths { paths: Vec::new() };
    }
    let sep = if exe_suffix == ".exe" { '\\' } else { '/' };
    let beside = [binary_name];
    let under_blaze = ["bin", binary_name];
    let under_user = [blaze_paths::ROOT, "bin", binary_name];
    let local = exe_path.and_then(|path| parent_dir(path, sep)).map(|dir| (dir, beside.as_slice()));
    let home = blaze_home_dir
        .filter(|dir| !dir.is_empty())
        .map(|dir| (dir, under_blaze.as_slice()))
        .or_else(|| {
            user_home_dir.filter(|dir| !dir.is_empty()).map(|dir| (dir, under_user.as_slice()))
        });

    // A semicolon inside a quoted Windows directory is part of its name.
    let mut quoted = false;
    let path_dirs = path_env
        .unwrap_or("")
        .split(|ch| {
            if sep == '/' {
                return ch == ':';
            }
            if ch == '"' {
                quoted = !quoted;
            }
            ch == ';' && !quoted
        })
        .filter_map(|dir| {
            if sep == '/' || !dir.contains('"') {
                return Some(dir);
            }
            let inner = dir.strip_prefix('"')?.strip_suffix('"')?;
            (!inner.contains('"')).then_some(inner)
        })
        .filter(|dir| !dir.is_empty())
        .map(|dir| (dir, beside.as_slice()));
    {
        let mut paths: Vec<String> = Vec::with_capacity(2);
        for (dir, parts) in [local, home].into_iter().flatten() {
            let mut path = String::new();
            join_path(&mut path, dir, parts, sep, exe_suffix);
            if !paths.as_slice().iter().any(|seen| seen.as_str() == path.as_str()) {
                paths.push(path);
            }
        }
        let preferred = paths.len();
        let mut seen = BTreeSet::new();
        for (dir, parts) in path_dirs {
            // Index borrowed directory components before appending the binary name.
            // A nonempty all-separator directory always denotes the root.
            let normalized = dir.trim_end_matches(['/', sep]);
            if seen.insert(normalized) {
                let mut path = String::new();
                join_path(&mut path, dir, parts, sep, exe_suffix);
                if !paths.as_slice().iter().take(preferred).any(|p| p.as_str() == path.as_str()) {
                    paths.push(path);
                }
            }
        }
        CandidatePaths { paths }
    }
}

impl fmt::Display for CandidatePaths {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, path) in self.paths.as_slice().iter().enumerate() {
            f.write_str(if index == 0 { "; searched: " } else { ", " })?;
            f.write_str(path.as_str())?;
        }
        Ok(())
    }
}

impl CandidatePaths {
    pub fn take_first(&mut self, mut exists: impl FnMut(&str) -> bool) -> Option<String> {
        let index = self.paths.as_slice().iter().position(|cand| exists(cand.as_str()))?;
        Some(self.paths.swap_remove(index))
    }
}

/// Probe an unregistered command without inventing a workspace package or a build hint.
pub fn resolve_external_with(
    subcommand: &str,
    exe_path: Option<&str>,
    blaze_home_dir: Option<&str>,
    user_home_dir: Option<&str>,
    path_env: Option<&str>,
    exe_suffix: &str,
    exists: impl FnMut(&str) -> bool,
) -> Result<String, CandidatePaths> {
    if !valid_subcommand(subcommand) {
        return Err(CandidatePaths { paths: Vec::new() });
    }
    let binary = format!("blaze-{subcommand}");
    let mut candidates = candidate_paths(
        exe_path,
        blaze_home_dir,
        user_home_dir,
        path_env,
        binary.as_str(),
        exe_suffix,
    );
    candidates.take_first(exists).ok_or(candidates)
}

#[cfg(test)]
mod tests {
    use super::{candidate_paths, resolve_external_with};

    #[test]
    fn external_binary_search_keeps_priority_and_rejects_paths() {
        let paths = candidate_paths(
            Some("/tools/blaze"),
            Some("/home/blaze"),
            None,
            Some("/tools:/other:/tools"),
            "blaze-build",
            "",
        );
        assert_eq!(
            paths.paths,
            ["/tools/blaze-build", "/home/blaze/bin/blaze-build", "/other/blaze-build"]
        );
        assert_eq!(
            resolve_external_with(
                "build",
                Some("/tools/blaze"),
                None,
                None,
                Some("/other"),
                "",
                |path| path == "/other/blaze-build",
            ),
            Ok("/other/blaze-build".to_owned())
        );
        assert!(
            resolve_external_with("../evil", None, None, None, None, "", |_| true)
                .unwrap_err()
                .paths
                .is_empty()
        );
    }
}
