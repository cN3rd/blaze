//! Source syntax and stable token-place queries shared by ZIR and its consumers.

use alloc::vec::Vec;
use blaze_surface::Edition;
use parser::{Extensions, SyntaxKind, VerificationEnabled};

pub(crate) fn item_tokens<'t>(
    words: &'t [u32],
    fragments: bool,
    extensions: Extensions,
    scratch: &'t mut Vec<u32>,
) -> parser::Tokens<'t> {
    metatype_tokens(
        parser::Tokens::new(words, fragments),
        words,
        fragments,
        extensions,
        false,
        scratch,
    )
}

pub(crate) fn metatype_tokens<'t>(
    tokens: parser::Tokens<'t>,
    _words: &[u32],
    _fragments: bool,
    extensions: Extensions,
    _in_comptime: bool,
    scratch: &'t mut Vec<u32>,
) -> parser::Tokens<'t> {
    scratch.clear();
    tokens.with_extensions(extensions)
}

/// Convert a ZIR offset to a slice index without wrapping on narrower targets.
pub(crate) fn wide(at: u32) -> usize {
    usize::try_from(at).unwrap_or(usize::MAX)
}

/// Parse-wide verification syntax is independent of token-local extension bits.
pub fn detect_verification_enabled(text: &str) -> VerificationEnabled {
    syntax_settings(text).1
}

/// The file scanner and syntax detection must agree about where Rust tokens can begin.
pub(super) fn after_shebang(text: &str) -> &str {
    use rustc_lexer::{FrontmatterAllowed, TokenKind as K, tokenize};

    let source = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    // A script's shebang is absent when the first non-trivia token after #! is [.
    if let Some(tail) = source.strip_prefix("#!") {
        if !tail.starts_with('[') {
            let first = tokenize(tail, FrontmatterAllowed::No).find(|t| {
                !matches!(
                    t.kind,
                    K::Whitespace
                        | K::LineComment { doc_style: None }
                        | K::BlockComment { doc_style: None, .. }
                )
            });
            if !first.is_some_and(|t| t.kind == K::OpenBracket) {
                return tail.split_once('\n').map_or("", |(_, rest)| rest);
            }
        }
    }
    source
}

/// Read the file-level verification setting without enabling syntax extensions.
pub fn syntax_settings(text: &str) -> (Extensions, VerificationEnabled) {
    use rustc_lexer::{DocStyle, FrontmatterAllowed, TokenKind as K, tokenize};

    let mut verification = VerificationEnabled::Disabled;
    if u32::try_from(text.len()).is_err() {
        return (Extensions::NONE, verification);
    }
    let source = after_shebang(text);
    // The usual item slice starts directly with a declaration.
    if !matches!(source.trim_start().as_bytes().first(), Some(b'#' | b'/' | b'-')) {
        return (Extensions::NONE, verification);
    }

    // Brackets inside strings and commas inside comments do not delimit attributes
    // or features. Read just the leading tokens, without materializing a token list.
    let mut offset = 0usize;
    let mut words = tokenize(source, FrontmatterAllowed::Yes).filter_map(|token| {
        let start = offset;
        offset = offset.checked_add(wide(token.len))?;
        if matches!(
            token.kind,
            K::Whitespace
                | K::Frontmatter { .. }
                | K::LineComment { doc_style: None | Some(DocStyle::Inner) }
                | K::BlockComment { doc_style: None | Some(DocStyle::Inner), .. }
        ) {
            None
        } else {
            Some((token.kind, source.get(start..offset)?))
        }
    });
    while matches!(words.next(), Some((K::Pound, _)))
        && matches!(words.next(), Some((K::Bang, _)))
        && matches!(words.next(), Some((K::OpenBracket, _)))
    {
        let mut depth = 1usize;
        let mut attr = words
            .by_ref()
            .take_while(|(kind, _)| {
                if *kind == K::OpenBracket {
                    depth = depth.saturating_add(1);
                } else if *kind == K::CloseBracket {
                    depth = depth.saturating_sub(1);
                }
                depth != 0
            })
            .fuse();
        let mut enable = false;
        if let Some((K::Ident, name)) = attr.next() {
            if name == "feature" && matches!(attr.next(), Some((K::OpenParen, _))) {
                let mut found = false;
                while let Some((kind, feature)) = attr.next() {
                    if kind != K::Ident {
                        enable = found && kind == K::CloseParen;
                        break;
                    }
                    found |= feature == "blaze_verify";
                    let sep = attr.next().map(|(kind, _)| kind);
                    if sep != Some(K::Comma) {
                        enable = found && sep == Some(K::CloseParen);
                        break;
                    }
                }
            }
        }
        if attr.count() == 0 && depth == 0 {
            if enable {
                verification = VerificationEnabled::Enabled;
            }
        }
    }
    (Extensions::NONE, verification)
}

/// Where a range of an item's text is as its tokens count it (`parser::token_key::TokenPlace`):
/// `range` of `item`, the item's text from its first token, read in `edition`. What a record
/// keyed by the item's tokens holds in place of bytes (rule 71): the key stands across a trivia
/// edit, and so does this place, where a byte range would point at stale text. Refused, never
/// clamped (rule 3): a range that starts or ends in trivia, or cuts a token it does not lie in.
pub fn token_place(
    item: &str,
    edition: Edition,
    range: core::ops::Range<usize>,
) -> Result<parser::token_key::TokenPlace, parser::token_key::PlaceError> {
    parser::token_key::TokenPlace::from_bytes(item, parser_edition(edition), range)
}

/// The bytes of `item` (an item's text today, from its first token, in `edition`) that `place`
/// ([`token_place`]) covers: where a finding stored as tokens is printed.
pub fn place_bytes(
    place: parser::token_key::TokenPlace,
    item: &str,
    edition: Edition,
) -> Result<core::ops::Range<usize>, parser::token_key::PlaceError> {
    place.to_bytes(item, parser_edition(edition))
}

/// Literal forms recognized at token boundaries and inside skipped bodies.
pub const fn skip_options(edition: Edition) -> crate::SkipOptions {
    use crate::SkipOptions;
    match edition {
        Edition::E2015 | Edition::E2018 => SkipOptions::RUST_2015,
        Edition::E2021 => SkipOptions::RUST_2021,
        Edition::E2024 => SkipOptions::CURRENT,
    }
}

/// The edition as one byte of a hash, by name, so a reordering of `Edition` changes no hash.
pub(crate) fn edition_byte(edition: parser::Edition) -> u8 {
    match edition {
        parser::Edition::Edition2015 => 0,
        parser::Edition::Edition2018 => 1,
        parser::Edition::Edition2021 => 2,
        parser::Edition::Edition2024 => 3,
    }
}

/// The schema's edition as the parser's.
pub fn parser_edition(edition: Edition) -> parser::Edition {
    match edition {
        Edition::E2015 => parser::Edition::Edition2015,
        Edition::E2018 => parser::Edition::Edition2018,
        Edition::E2021 => parser::Edition::Edition2021,
        Edition::E2024 => parser::Edition::Edition2024,
    }
}

/// The parser's `SyntaxKind` of an [`ItemDetail::Unhandled`](blaze_surface::ItemDetail::Unhandled)
/// entry, whose number is this crate's parser's. Unknown discriminants denote a syntax error.
pub fn syntax_kind(syntax: u16) -> SyntaxKind {
    if syntax >= u16::from(SyntaxKind::__LAST) {
        return SyntaxKind::ERROR;
    }
    SyntaxKind::from(syntax)
}

#[cfg(test)]
mod tests {
    use super::{Extensions, syntax_settings};
    use parser::VerificationEnabled::{Disabled, Enabled};

    #[test]
    fn only_bracket_tokens_delimit_inner_attributes() {
        for source in [
            "#![doc = \"]\"]\n#![blaze::uniq]",
            "#![doc = \"[\"]\n#![blaze::records]",
            "#![doc = r#\"]\"#]\n#![blaze::compute]",
            "#![cfg_attr(a, doc = \"]\")]\n#![blaze::error_unions]",
            "#![attr([']', '['])]\n#![blaze::numeric]",
            "#[doc = \"]\"]\n#![blaze::uniq]\n#![feature(blaze_verify)]",
            "/// outer doc\n#![blaze::uniq]\n#![feature(blaze_verify)]",
            "//! inner doc\n#![blaze::uniq]",
        ] {
            assert_eq!(syntax_settings(source), (Extensions::NONE, Disabled), "{source}");
        }
    }

    #[test]
    fn verification_after_doc_with_closing_bracket() {
        assert_eq!(
            syntax_settings("#![doc = \"]\"]\n#![feature(blaze_verify)]"),
            (Extensions::NONE, Enabled),
        );
        assert_eq!(
            syntax_settings("#![feature(\"]\", blaze_verify)]"),
            (Extensions::NONE, Disabled),
        );
    }
}
