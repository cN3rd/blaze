//! Synthesize the manifest and source of a standalone script in the caller's allocator.
//! Removing a shebang or frontmatter must preserve the original line numbers.

use crate::source_scan::{MainScan, significant_tokens, unraw};
use blaze_own::{Alloc, String};
use bstd::toml::{Document, Edit, Limits, Origin};

/// Returns `true` when `raw` names a single Blaze or Rust source file (`*.bl` or `*.rs`).
pub fn is_script_arg(raw: &str) -> bool {
    edition::is_source_path(raw) && raw.len() > 3
}

/// Parsed single-file script: synthesized `Cargo.toml` text and line-preserving `src/main.rs` text.
#[derive(Debug, PartialEq, Eq)]
pub struct Synthesized<'f> {
    pub extension: &'static str,
    pub package_name: String<Alloc<'f>>,
    pub manifest: String<Alloc<'f>>,
    pub source: String<Alloc<'f>>,
}

/// Extract the file stem of a slash-separated script path.
fn file_stem(raw: &str) -> &str {
    let base = match raw.rsplit_once('/') {
        Some((_, tail)) => tail,
        None => raw,
    };
    edition::strip_source_ext(base).map_or(base, |(stem, _)| stem)
}

/// Sanitize a file stem into a valid Cargo package name (`[a-z0-9_-]`, starting with ASCII letter).
fn sanitize_package_name<'f>(stem: &str, alloc: Alloc<'f>) -> String<Alloc<'f>> {
    let mut raw = String::with_capacity_in(stem.len().max(6), alloc);
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            raw.push(ch.to_ascii_lowercase());
        } else {
            raw.push('-');
        }
    }
    let trimmed = raw.as_str().trim_matches(|c| c == '-' || c == '_');
    let mut out = String::with_capacity_in(trimmed.len() + 7, alloc);
    if !trimmed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
        out.push_str("script-");
        if trimmed.is_empty() {
            out.push_str("main");
        } else {
            out.push_str(trimmed);
        }
    } else {
        out.push_str(trimmed);
    }
    out
}

/// Mirror the parser's `using_brace` lookahead just after the opening brace.
fn using_brace(tail: &str) -> bool {
    use blaze_lex::TokenKind;

    let mut tokens = significant_tokens(tail).peekable();
    if tokens.next_if(|next| next.3 == "}").is_some() {
        // An empty list is unambiguous only when a separate body follows.
        return tokens.next().is_some_and(|next| next.3 == "{");
    }
    let _ = tokens.next_if(|next| next.3 == "mut");
    tokens.next().is_some_and(|name| matches!(name.0, TokenKind::Ident | TokenKind::RawIdent))
        && tokens.next().is_some_and(|(_, start, _, word)| {
            word == ":" && !tail.get(start..).is_some_and(|rest| rest.starts_with("::"))
        })
}

/// A script's edition: Rust 2024 (the blaze editions were retired).
fn detect_edition() -> &'static str {
    "2024"
}

/// Resolve keys in the parsed document so quoted keys, comments, nested tables and
/// multiline values cannot change which section receives the edition.
fn script_manifest<'f>(
    fm: &str,
    name: &str,
    edition: impl Fn() -> &'static str,
    alloc: Alloc<'f>,
) -> String<Alloc<'f>> {
    let new_package = || {
        // Append after any root keys so they cannot become package fields.
        let mut manifest = String::with_capacity_in(fm.len() + name.len() + 96, alloc);
        if !fm.is_empty() {
            manifest.push_str(fm);
            manifest.push('\n');
        }
        manifest.push_str("[package]\nname = \"");
        manifest.push_str(name);
        manifest.push_str("\"\nversion = \"0.1.0\"\nedition = \"");
        manifest.push_str(edition());
        manifest.push_str("\"\n");
        manifest
    };
    if fm.is_empty() {
        return new_package();
    }
    let parsed = Document::with_parsed(fm, Limits::CARGO, alloc, |doc| {
        let Some(table) = doc.root().get("package") else { return Ok(new_package()) };
        if table.get("edition").is_some() {
            return Ok(String::from_str_in(fm, alloc));
        }
        match table.origin() {
            Origin::Header if !table.is_table() => Ok(String::from_str_in(fm, alloc)),
            Origin::Header | Origin::Inline => {
                let mut edit = Edit::new_in(doc, alloc);
                let value = bstd::data::Value::Text(String::from_str_in(edition(), alloc));
                edit.set(table, "edition", &value)?;
                edit.finish()
            }
            Origin::Dotted => Ok(blaze_own::text::format(
                alloc, format_args!("package.edition = \"{}\"\n{fm}", edition()),
            )),
            Origin::Implicit => Ok(new_package()),
            Origin::Value => Ok(String::from_str_in(fm, alloc)),
        }
    });
    match parsed {
        Ok(Ok(manifest)) => manifest,
        // Preserve invalid input for the caller's manifest diagnostics.
        Err(_) => String::from_str_in(fm, alloc),
        Ok(Err(error)) => blaze_own::text::format(alloc, format_args!("# {error}\n{fm}")),
    }
}

/// Parse a single-file `.bl` or `.rs` script into its `Cargo.toml` and line-preserving source.
pub fn synthesize<'f>(path: &str, raw_text: &str, alloc: Alloc<'f>) -> Synthesized<'f> {
    let package_name = sanitize_package_name(file_stem(path), alloc);
    let is_bl = false;

    // Scan only the prefix. A missing closing fence leaves the candidate block in the source.
    let lines = raw_text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
    let mut prefix = lines.clone().enumerate();
    let has_shebang = raw_text.starts_with("#!") && !raw_text.starts_with("#![");
    if has_shebang {
        let _ = prefix.next();
    }
    let block = prefix.find(|(_, line)| !line.trim().is_empty()).and_then(|(start, first)| {
        let fence = first.trim();
        if fence.len() < 3 || !fence.bytes().all(|b| b == b'-') {
            return None;
        }
        prefix.find(|(_, line)| line.trim() == fence).map(|(end, _)| start..=end)
    });
    let mut frontmatter = String::new_in(alloc);
    let mut source = String::with_capacity_in(raw_text.len(), alloc);
    for (i, line) in lines.enumerate() {
        if i > 0 {
            source.push('\n');
        }
        if let Some(range) = block.as_ref().filter(|range| range.contains(&i)) {
            if i != *range.start() && i != *range.end() {
                frontmatter.push_str(line);
                frontmatter.push('\n');
            }
        } else if i != 0 || !has_shebang {
            source.push_str(line);
        }
    }

    let manifest = script_manifest(
        frontmatter.as_str(), package_name.as_str(), detect_edition, alloc,
    );

    Synthesized { extension: if is_bl { "bl" } else { "rs" }, package_name, manifest, source }
}

#[cfg(test)]
mod tests {
    use super::{Document, Limits, detect_edition, file_stem, is_script_arg, synthesize};

    #[test]
    fn braced_capabilities_require_a_single_colon_after_the_name() {
        assert!(super::using_brace("mut out /* gap */ : Out }"));
        assert!(!super::using_brace("out::write() }"));
    }

    #[test]
    fn shebang_and_frontmatter_preserve_line_numbers() {
        let alloc = blaze_own::testing::heap().alloc();
        let script = "#!/usr/bin/env -S blaze run\n---\nedition = \"2024\"\n---\nfn main(cx: &Cx, out: Out) -> Result<(), Error> {\n    out.line(cx, \"hi\")?;\n    Ok(())\n}\n";
        let s = synthesize("hello_script.rs", script, alloc);
        assert_eq!(s.package_name.as_str(), "hello_script");
        assert!(s.manifest.as_str().contains("edition = \"2024\""));
        let orig_line = script.lines().position(|l| l.starts_with("fn main"));
        let gen_line = s.source.as_str().lines().position(|l| l.starts_with("fn main"));
        assert!(orig_line.is_some());
        assert_eq!(orig_line, gen_line, "line numbers must match 1-to-1");
    }

}
