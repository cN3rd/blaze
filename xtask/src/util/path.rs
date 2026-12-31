//! Lexical checkout paths and deterministic glob matching.

pub(crate) fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else {
        usize::from(path.starts_with('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part != ".." || (slashes == 0 && parts.is_empty()) || parts.last() == Some(&"..") {
            parts.push(part);
        } else if !parts.is_empty() {
            parts.pop();
        }
    }
    let joined = format!("{}{}", "/".repeat(slashes), parts.join("/"));
    if joined.is_empty() { ".".to_owned() } else { joined }
}

pub(crate) fn join(a: &str, b: &str) -> String {
    if b.starts_with('/') || a.is_empty() {
        b.to_owned()
    } else if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

pub(crate) fn abspath(path: &str) -> String {
    if path.starts_with('/') {
        return normpath(path);
    }
    let here = std::env::current_dir()
        .unwrap_or_else(|e| super::fail("abspath", &format!("working directory: {e}")));
    let here =
        here.to_str().unwrap_or_else(|| super::fail("abspath", "working directory is not UTF-8"));
    normpath(&join(here, path))
}

/// `os.path.relpath(path, start)`.
pub(crate) fn relpath(path: &str, start: &str) -> String {
    let path = abspath(path);
    let start = abspath(start);
    let path: Vec<&str> = path.split('/').filter(|it| !it.is_empty()).collect();
    let start: Vec<&str> = start.split('/').filter(|it| !it.is_empty()).collect();
    let common = path.iter().zip(&start).take_while(|(a, b)| a == b).count();
    let mut out: Vec<&str> = vec![".."; start.len() - common];
    out.extend(&path[common..]);
    if out.is_empty() { ".".to_owned() } else { out.join("/") }
}

pub(crate) fn fnmatch(name: &str, pattern: &str) -> bool {
    glob::Pattern::new(pattern).map_or(name == pattern, |pattern| {
        pattern.matches_with(
            name,
            glob::MatchOptions {
                case_sensitive: true,
                require_literal_separator: false,
                require_literal_leading_dot: false,
            },
        )
    })
}

pub(crate) fn glob(pattern: &str) -> Vec<String> {
    let options = glob::MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: true,
    };
    let nonrecursive = pattern.replace("**", "*");
    let mut paths: Vec<String> = match glob::glob_with(&nonrecursive, options) {
        Ok(matches) => matches
            .filter_map(Result::ok)
            .filter_map(|path| path.to_str().map(str::to_owned))
            .collect(),
        Err(_) => Vec::new(),
    };
    if pattern.ends_with('/') {
        for path in &mut paths {
            path.push('/');
        }
    }
    paths.sort();
    paths
}

#[cfg(test)]
mod tests {
    use super::{fnmatch, normpath, relpath};

    #[test]
    fn matching_and_lexical_paths_preserve_relative_checkout_names() {
        assert_eq!(normpath("src/./a/../b"), "src/b");
        assert_eq!(relpath("/repo/a/src", "/repo"), "a/src");
        assert!(fnmatch("a/src/lib.rs", "a/*/lib.rs"));
        assert!(fnmatch(".hidden", "*"));
    }
}
