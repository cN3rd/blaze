//! Retire inert rustc tool attributes without changing Rust strings, comments, or other attributes.
//! Run `cargo +nightly run -p xtask -- retire_attrs` at the repository root; `--gates`
//! separately removes unused `register_tool(blaze)` and its feature gates.

use rustc_lexer::TokenKind as K;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::{Command, ExitCode},
};

#[derive(Clone, Copy)]
struct Token {
    kind: K,
    start: usize,
    end: usize,
}

fn tokens(source: &str) -> Vec<Token> {
    let mut at = 0;
    rustc_lexer::tokenize(source, rustc_lexer::FrontmatterAllowed::No)
        .map(|t| {
            let start = at;
            at += t.len as usize;
            Token { kind: t.kind, start, end: at }
        })
        .collect()
}

fn trivia(k: K) -> bool {
    matches!(k, K::Whitespace | K::LineComment { .. } | K::BlockComment { .. })
}

fn matching(tokens: &[Token], open: usize) -> Option<usize> {
    let mut stack = Vec::new();
    for (i, t) in tokens.iter().enumerate().skip(open) {
        match t.kind {
            K::OpenBracket | K::OpenParen | K::OpenBrace => stack.push(t.kind),
            K::CloseBracket | K::CloseParen | K::CloseBrace => {
                let expected = match t.kind {
                    K::CloseBracket => K::OpenBracket,
                    K::CloseParen => K::OpenParen,
                    _ => K::OpenBrace,
                };
                if stack.pop()? != expected {
                    return None;
                }
                if stack.is_empty() {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_args<'a>(s: &'a str, ts: &[Token], first: usize, last: usize) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = ts[first].end;
    let mut i = first + 1;
    while i < last {
        if matches!(ts[i].kind, K::OpenBracket | K::OpenParen | K::OpenBrace) {
            if let Some(end) = matching(ts, i) {
                i = end + 1;
                continue;
            }
        }
        if ts[i].kind == K::Comma {
            parts.push(s[start..ts[i].start].trim());
            start = ts[i].end;
        }
        i += 1;
    }
    parts.push(s[start..ts[last].start].trim());
    parts
}

fn blaze_path(s: &str) -> bool {
    let s = s.trim_start().strip_prefix("::").unwrap_or(s.trim_start());
    s.starts_with("blaze::")
}

fn retired_attr(
    s: &str,
    ts: &[Token],
    open: usize,
    close: usize,
) -> Option<(String, Vec<String>, String)> {
    let first = (open + 1..close).find(|&i| !trivia(ts[i].kind))?;
    let head = &s[ts[first].start..ts[first].end];
    if blaze_path(&s[ts[first].start..ts[close].start]) {
        let name = s[ts[first].start..ts[close].start]
            .trim_start_matches(':')
            .trim_start_matches("blaze::")
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .next()
            .unwrap_or("unknown");
        return Some((String::new(), vec![name.to_string()], String::new()));
    }
    if !matches!(head, "deny" | "allow" | "warn" | "expect" | "cfg_attr") {
        return None;
    }
    let paren = (first + 1..close).find(|&i| !trivia(ts[i].kind))?;
    if ts[paren].kind != K::OpenParen || matching(ts, paren)? != close - 1 {
        return None;
    }
    let parts = split_args(s, ts, paren, close - 1);
    let mut kept: Vec<String> = Vec::new();
    let mut removed = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if head == "cfg_attr" && i == 0 {
            kept.push((*part).to_owned());
        } else if blaze_path(part) {
            removed.push((*part).to_string());
        } else if let Some((replacement, nested, _)) = retire_nested(part) {
            if !replacement.is_empty() {
                kept.push(replacement);
            }
            removed.extend(nested);
        } else {
            kept.push((*part).to_owned());
        }
    }
    if removed.is_empty() {
        return None;
    }
    let only_options = matches!(head, "deny" | "allow" | "warn" | "expect")
        && kept.iter().all(|p| p.starts_with("reason") || p.starts_with("priority"));
    let active = if kept.is_empty() || only_options || (head == "cfg_attr" && kept.len() == 1) {
        String::new()
    } else {
        format!("{head}({})", kept.join(", "))
    };
    let note = removed.join(", ");
    Some((active, removed, note))
}

fn retire_nested(part: &str) -> Option<(String, Vec<String>, String)> {
    let wrapped = format!("#[{part}]");
    let ts = tokens(&wrapped);
    let close = matching(&ts, 1)?;
    retired_attr(&wrapped, &ts, 1, close)
}

fn comment_attr(original: &str) -> String {
    original.split('\n').map(|line| format!("// {line}")).collect::<Vec<_>>().join("\n")
}

fn rewrite(source: &str, gates: bool) -> (String, BTreeMap<String, usize>) {
    let ts = tokens(source);
    let mut edits = Vec::new();
    let mut counts = BTreeMap::new();
    for i in 0..ts.len() {
        if ts[i].kind != K::Pound {
            continue;
        }
        let mut j = i + 1;
        let inner = ts.get(j).is_some_and(|t| t.kind == K::Bang);
        if inner {
            j += 1;
        }
        if ts.get(j).is_none_or(|t| t.kind != K::OpenBracket) {
            continue;
        }
        let Some(end) = matching(&ts, j) else { continue };
        let original = &source[ts[i].start..ts[end].end];
        let body = &source[ts[j].end..ts[end].start];
        let mut replacement = None;
        if gates && inner {
            if body.trim() == "register_tool(blaze)" {
                replacement = Some(String::new());
            } else if body.trim_start().starts_with("feature(") {
                if let Some(paren) = (j + 1..end).find(|&n| ts[n].kind == K::OpenParen) {
                    if matching(&ts, paren) == Some(end - 1) {
                        let names: Vec<_> =
                            (paren + 1..end - 1).filter(|&n| ts[n].kind == K::Ident).collect();
                        let retired: Vec<_> = names
                            .iter()
                            .copied()
                            .filter(|&n| {
                                matches!(
                                    &source[ts[n].start..ts[n].end],
                                    "register_tool" | "custom_inner_attributes"
                                )
                            })
                            .collect();
                        if !retired.is_empty() {
                            if retired.len() == names.len() {
                                replacement = Some(String::new());
                            } else {
                                let mut drop = BTreeSet::new();
                                for n in retired {
                                    drop.insert(n);
                                    if let Some(next) =
                                        (n + 1..end - 1).find(|&k| !trivia(ts[k].kind))
                                    {
                                        if ts[next].kind == K::Comma {
                                            drop.insert(next);
                                            continue;
                                        }
                                    }
                                    if let Some(prev) =
                                        (paren + 1..n).rev().find(|&k| !trivia(ts[k].kind))
                                    {
                                        if ts[prev].kind == K::Comma {
                                            drop.insert(prev);
                                        }
                                    }
                                }
                                let mut edited = original.to_owned();
                                for k in drop.into_iter().rev() {
                                    edited.replace_range(
                                        ts[k].start - ts[i].start..ts[k].end - ts[i].start,
                                        "",
                                    );
                                }
                                if original.contains('\n') {
                                    edited = edited
                                        .lines()
                                        .filter(|line| !line.trim().is_empty())
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                } else if !original.contains("/*") && !original.contains("//") {
                                    edited = format!(
                                        "#![feature({})]",
                                        names
                                            .iter()
                                            .filter(|&&n| !matches!(
                                                &source[ts[n].start..ts[n].end],
                                                "register_tool" | "custom_inner_attributes"
                                            ))
                                            .map(|&n| &source[ts[n].start..ts[n].end])
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    );
                                }
                                replacement = Some(edited);
                            }
                        }
                    }
                }
            }
        } else if !gates {
            if let Some((active, kinds, note)) = retired_attr(source, &ts, j, end) {
                for kind in kinds {
                    *counts.entry(kind).or_insert(0) += 1;
                }
                replacement = Some(if active.is_empty() {
                    comment_attr(original)
                } else {
                    format!("{}[{}] // {}", if inner { "#!" } else { "#" }, active, note)
                });
            }
        }
        if let Some(mut text) = replacement {
            let line_start = source[..ts[i].start].rfind('\n').map_or(0, |n| n + 1);
            let prefix = &source[line_start..ts[i].start];
            let indent: String = prefix.chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
            let line_end =
                source[ts[end].end..].find('\n').map_or(source.len(), |n| ts[end].end + n);
            let following = &source[ts[end].end..line_end];
            if !text.is_empty() && !prefix.trim().is_empty() {
                text = format!("\n{indent}{text}");
            }
            if !text.is_empty() && !following.trim().is_empty() {
                text.push('\n');
                if !following.starts_with([' ', '\t']) {
                    text.push_str(&indent);
                }
            }
            let whole_line =
                gates && text.is_empty() && prefix.trim().is_empty() && following.trim().is_empty();
            let start = if whole_line { line_start } else { ts[i].start };
            let end_pos =
                if whole_line && line_end < source.len() { line_end + 1 } else { ts[end].end };
            edits.push((start, end_pos, text));
        }
    }
    let mut result = source.to_owned();
    for (start, end, text) in edits.into_iter().rev() {
        result.replace_range(start..end, &text);
    }
    (result, counts)
}

pub(crate) fn run(args: &[String]) -> ExitCode {
    let gates = match args {
        [] => false,
        [arg] if arg == "--gates" => true,
        _ => {
            eprintln!("usage: cargo +nightly run -p xtask -- retire_attrs [--gates]");
            return ExitCode::FAILURE;
        }
    };
    // toolchain/ is the std overlay Blaze itself compiles (pinned by crates/blaze-toolchain/PINNED).
    let output =
        match Command::new("git").args(["ls-files", "-z", "--", "*.rs", ":!toolchain"]).output() {
            Ok(o) if o.status.success() => o.stdout,
            Err(e) => {
                eprintln!("git ls-files: {e}");
                return ExitCode::FAILURE;
            }
            _ => {
                eprintln!("git ls-files failed");
                return ExitCode::FAILURE;
            }
        };
    let mut files = 0;
    let mut counts = BTreeMap::new();
    for path in output.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        let Ok(path) = std::str::from_utf8(path) else {
            eprintln!("non-UTF8 path");
            return ExitCode::FAILURE;
        };
        let path = Path::new(path);
        let Ok(source) = fs::read_to_string(path) else {
            eprintln!("cannot read {}", path.display());
            return ExitCode::FAILURE;
        };
        let (updated, local) = rewrite(&source, gates);
        if updated != source {
            if let Err(e) = fs::write(path, updated) {
                eprintln!("{}: {e}", path.display());
                return ExitCode::FAILURE;
            }
            files += 1;
        }
        for (kind, n) in local {
            *counts.entry(kind).or_insert(0usize) += n;
        }
    }
    println!("{files} files changed");
    for (kind, n) in counts {
        println!("{kind}: {n} commented");
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_keep_text_and_code_and_ignore_literals() {
        let input = "  #[blaze::pure] fn f() {}\n#![blaze::cost(x = [1, 2], y = r#\"]\"#)]\n\
            /* #[blaze::noalloc] */ let s = \"#[blaze::noalloc]\";\n";
        let (out, _) = rewrite(input, false);
        assert!(out.contains("  // #[blaze::pure]\n fn f() {}"), "{out:?}");
        assert!(out.contains("// #![blaze::cost(x = [1, 2], y = r#\"]\"#)]"));
        assert!(out.contains("/* #[blaze::noalloc] */ let s = \"#[blaze::noalloc]\";"));
        assert_eq!(rewrite(&out, false).0, out);
    }

    #[test]
    fn mixed_lints_and_cfg_preserve_other_attributes() {
        let input = "#[deny(blaze::a, clippy::b)] fn f() {}\n\
            #[cfg_attr(any(), repr(C), blaze::pure)] struct S;\n\
            #[cfg_attr(test, blaze::noalloc)] fn g() {}\n\
            #[cfg_attr(test, expect(blaze::unwired, reason = \"only blaze\"))] fn h() {}\n";
        let (out, _) = rewrite(input, false);
        assert!(out.contains("#[deny(clippy::b)] // blaze::a\n fn f()"), "{out:?}");
        assert!(out.contains("#[cfg_attr(any(), repr(C))] // blaze::pure"));
        assert!(out.contains("// #[cfg_attr(test, blaze::noalloc)]"));
        assert!(
            out.contains("// #[cfg_attr(test, expect(blaze::unwired, reason = \"only blaze\"))]")
        );
        assert_eq!(rewrite(&out, false).0, out);
    }

    #[test]
    fn gate_removal_preserves_other_features_and_comments() {
        let input = "#![feature(\n    // retained detail\n    test,\n    custom_inner_attributes,\n    register_tool,\n    rustc_attrs\n)]\n#![register_tool(blaze)]\n";
        let (out, _) = rewrite(input, true);
        assert!(out.contains("// retained detail\n    test,"), "{out}");
        assert!(out.contains("rustc_attrs\n)]"), "{out}");
        assert!(!out.contains("register_tool"));
        assert!(!out.contains("custom_inner_attributes"));
        assert_eq!(rewrite(&out, true).0, out);
    }
}
