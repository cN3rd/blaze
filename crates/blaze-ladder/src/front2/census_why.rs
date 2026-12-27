//! WHY a census row is left out: the evidence under a `SPLIT` row of the build census
//! (blaze-real examples/tempo_build.rs), read from the row's typed refusal ([`LeftOut`]) and
//! the names library's public tables, so a lane reads the cause instead of guessing it.
//!
//! One block a row, at most [`MOST_LINES`] lines and then `... N more` (rule 18), each line cut
//! at [`MOST_CHARS`] characters. Every list is sorted (by place, then key) before it is
//! printed: no map order reaches the output (rule 25). The four cases:
//!
//! - (a) a refused impl header whose path did not resolve (`Gap::RefusedImpl`, `Resolve(Path(
//!   PathError { .. why: NotFound }))`, "the header's path as written: `X`"): the modules the
//!   path was read in; every macro call filed there that was refused or made no text, with what
//!   its path resolves to; every call of the crate whose output declares the missing name, and
//!   every attribute or derive call on an item of that name; every unresolved `use` there; every
//!   item of that name in the crate's files and whether a `cfg` removed it.
//! - (b) a chain of constants and the bodies they need (`ConstPath`, `a body it needs`,
//!   `Nested`): one link a line, innermost first, each key it names shown by its path.
//! - (c) a member whose head was refused as `Unsupported(..)` (`lower: Head`): the member's
//!   line with the refused range marked `[[..]]`, and the mark of the token there.
//! - (d) any other: the innermost refusal and the item's `file:line`.
//!
//! What the public tables do not hold is printed as `not recorded: <what>`, naming the record
//! that would answer it.

use core::fmt::{self, Write as _};

use blaze_own::cap::{String, Vec};
use blaze_own::Alloc;

use crate::guarded::Covariant;

/// The most lines a block prints before `... N more`.
pub(crate) const MOST_LINES: usize = 20;
/// The most characters a line keeps; a longer one ends in `...`.
pub(crate) const MOST_CHARS: usize = 400;

/// The markers a refusal's text joins one link of a chain to the next by, as the front end
/// writes them (consts.rs, const_at.rs): the text before a marker needed what comes after it.
const LINKS: [&str; 3] = [": a body it needs: ", " an array length names: ", ": its head was refused: "];

/// One row's evidence: at most [`MOST_LINES`] lines, and how many more were found.
pub(crate) struct WhyBlock<'a> {
    lines: Vec<String>,
    more: usize,
    alloc: Alloc<'a>,
}

impl<'a> WhyBlock<'a> {
    #[cfg(test)]
    pub(crate) fn new_in(alloc: Alloc<'a>) -> WhyBlock<'a> {
        let lines = {
            Vec::with_capacity(MOST_LINES)
        };
        WhyBlock { lines, more: 0, alloc }
    }

    #[cfg(test)]
    /// Adds one line (a newline in it written as a space, cut at [`MOST_CHARS`]), or counts it
    /// past [`MOST_LINES`].
    pub(crate) fn line(&mut self, args: fmt::Arguments<'_>) {
        if self.lines.len() >= MOST_LINES {
            self.more += 1;
            return;
        }
        { let alloc = self.alloc;
            let mut said = String::new();
            if TextWriter(&mut said, alloc).write_fmt(args).is_err() {
                said.clear();
                said.push_str("(a line of this block did not format)");
            }
            self.lines.push(flat_cut(said.as_str(), MOST_CHARS, alloc));
        }
    }

    #[cfg(test)]
    pub(crate) fn lines(&self) -> &[String] {
        self.lines.as_slice()
    }

    #[cfg(test)]
    /// The lines found past [`MOST_LINES`].
    pub(crate) fn more(&self) -> usize {
        self.more
    }

    #[cfg(test)]
    /// `WHY` and the lines under it, each after `indent`; then `... N more` when some were cut.
    pub(crate) fn write_to(&self, out: &mut dyn fmt::Write, indent: &str) -> fmt::Result {
        writeln!(out, "{indent}WHY")?;
        for l in self.lines.iter() {
            writeln!(out, "{indent}  {}", l.as_str())?;
        }
        if self.more > 0 {
            writeln!(out, "{indent}  ... {} more", self.more)?;
        }
        Ok(())
    }
}

// Preserve the formatting result for callers that report or inspect `fmt::Error`.
struct TextWriter<'s, 'a>(&'s mut String, Alloc<'a>);

impl fmt::Write for TextWriter<'_, '_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        { 
            self.0.push_str(text);
        }
        Ok(())
    }
}

#[cfg(test)]
/// `text` on one line (each newline a space), cut at `most` characters with `...` after.
pub(crate) fn flat_cut<'a>(text: &str, most: usize, _alloc: Alloc<'a>) -> String {
    {
        let mut out = String::with_capacity(text.len().min(most.saturating_add(3)));
        for (n, c) in text.chars().enumerate() {
            if n == most {
                out.push_str("...");
                break;
            }
            out.push(if c == '\n' { ' ' } else { c });
        }
        out
    }
}

#[cfg(test)]
/// The links of a refusal's chain (`text` cut at each of [`LINKS`]), INNERMOST FIRST: the
/// last thing needed leads. A text with no marker is one link.
pub(crate) fn chain_links<'t, 'a>(text: &'t str, _alloc: Alloc<'a>) -> Vec<&'t str> {
    {
        let mut links = Vec::with_capacity(4);
        links.extend(chain_parts(text));
        links.reverse();
        links
    }
}

#[cfg(test)]
fn chain_parts(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    core::iter::from_fn(move || {
        let text = rest.take()?;
        if let Some((at, len)) = LINKS.iter().filter_map(|m| text.find(m).map(|at| (at, m.len()))).min() {
            rest = text.get(at + len..);
            text.get(..at)
        } else {
            Some(text)
        }
    })
}

#[cfg(test)]
/// The line of `text` that holds `start`, the bytes `start..end` (cut at the line's end)
/// between `[[` and `]]`, and that line's number (1-based); `None` when the range is not in
/// `text` on character boundaries.
pub(crate) fn marked_line<'a>(text: &str, start: usize, end: usize, _alloc: Alloc<'a>) -> Option<(usize, String)> {
    let (number, parts) = marked_parts(text, start, end)?;
    {
        let mut out = String::with_capacity(parts.iter().map(|part| part.len()).sum());
        for part in parts {
            out.push_str(part);
        }
        Some((number, out))
    }
}

#[cfg(test)]
fn marked_parts(text: &str, start: usize, end: usize) -> Option<(usize, [&str; 5])> {
    if start > end || end > text.len() || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
        return None;
    }
    let line_start = text.get(..start)?.rfind('\n').map_or(0, |at| at + 1);
    let line_end = text.get(start..)?.find('\n').map_or(text.len(), |at| start + at);
    let end = end.min(line_end);
    let number = 1 + text.get(..start)?.matches('\n').count();
    Some((number, [text.get(line_start..start)?.trim_start(), "[[", text.get(start..end)?, "]]", text.get(end..line_end)?]))
}

#[cfg(test)]
/// The path written in a refused header's why: what follows "the header's path as written: `"
/// (header_written.rs `WRITTEN`) up to its closing back-quote.
pub(crate) fn written_path(why: &str) -> Option<&str> {
    let at = why.find(crate::front2::header_written::WRITTEN)? + crate::front2::header_written::WRITTEN.len();
    let rest = why.get(at..)?.strip_prefix('`')?;
    rest.get(..rest.rfind('`')?)
}

#[cfg(test)]
/// The failing segment of a `PathError`'s `Debug` text (`.., at: 2, ..`).
pub(crate) fn failed_segment(why: &str) -> Option<usize> {
    let at = why.find("PathError {")?;
    let rest = why.get(at..)?;
    let n = rest.split_once(" at: ")?.1;
    let digits = n.find(|c: char| !c.is_ascii_digit()).unwrap_or(n.len());
    n.get(..digits)?.parse().ok()
}

#[cfg(test)]
/// The segments of a written path, each without its generic arguments (`a::B<T>` is `a`, `B`).
pub(crate) fn plain_segments<'t, 'a>(written: &'t str, alloc: Alloc<'a>) -> Vec<&'t str> {
    segment_scratch(written, alloc)
}

#[cfg(test)]
fn each_plain_segment<'t>(written: &'t str, mut each: impl FnMut(&'t str)) {
    let mut depth = 0usize;
    let mut start = 0usize;
    let mut cut: Option<usize> = None;
    let b = written.as_bytes();
    let mut i = 0;
    while let Some(&byte) = b.get(i) {
        match byte {
            b'<' => {
                if depth == 0 && cut.is_none() {
                    cut = Some(i);
                }
                depth += 1;
            }
            b'>' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && b.get(i + 1) == Some(&b':') => {
                let Some(seg) = written.get(start..cut.unwrap_or(i)).map(str::trim) else { return };
                if !seg.is_empty() {
                    each(seg);
                }
                i += 2;
                start = i;
                cut = None;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    let Some(seg) = written.get(start..cut.unwrap_or(b.len())).map(str::trim) else { return };
    if !seg.is_empty() {
        each(seg);
    }
}

#[cfg(test)]
fn segment_scratch<'t, 'a>(written: &'t str, _alloc: Alloc<'a>) -> Vec<&'t str> {
    let mut out = Vec::with_capacity(4);
    each_plain_segment(written, |segment| {
        out.push(segment);
    });
    out
}

#[cfg(test)]
/// Each `ItemKey(..)` token of `text`, in order, each once.
pub(crate) fn key_tokens<'t, 'a>(text: &'t str, alloc: Alloc<'a>) -> Vec<&'t str> {
    {
        let mut out = Vec::with_capacity(4);
        let mut seen = Covariant::new(hashbrown::HashSet::with_hasher(foldhash::fast::FixedState::with_seed(0)), alloc);
        for token in key_parts(text) {
            if seen.insert(token) {
                out.push(token);
            }
        }
        out
    }
}

#[cfg(test)]
fn key_parts(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    core::iter::from_fn(move || {
        let at = rest.find("ItemKey(")?;
        let end = at + rest.get(at..)?.find(')')? + 1;
        let token = rest.get(at..end)?;
        rest = rest.get(end..)?;
        Some(token)
    })
}

#[cfg(test)]
/// Whether an item text (a derive's or an attribute's input) declares an item named `name`.
pub(crate) fn declares_named(input: &str, name: &str) -> bool {
    const KEYWORDS: [&str; 9] = ["struct ", "enum ", "union ", "trait ", "type ", "fn ", "mod ", "const ", "static "];
    KEYWORDS.iter().any(|k| {
        let mut rest = input;
        while let Some((_, tail)) = rest.split_once(*k) {
            rest = tail;
            let after = rest.trim_start();
            if let Some(tail) = after.strip_prefix(name) {
                if !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
                    return true;
                }
            }
        }
        false
    })
}

// ---------------------------------------------------------------------------------------------
// The evidence, over the names.

// ---------------------------------------------------------------------------------------------
// Small readers.

#[cfg(test)]
/// The last `Range { start: A, end: B }` of a refusal's text.
fn last_range(text: &str) -> Option<(usize, usize)> {
    let at = text.rfind("Range { start: ")?;
    let rest = text.get(at + "Range { start: ".len()..)?;
    let comma = rest.find(',')?;
    let start = rest.get(..comma)?.trim().parse().ok()?;
    let rest = rest.get(comma..)?;
    let end_at = rest.find("end: ")? + 5;
    let rest = rest.get(end_at..)?;
    let close = rest.find(|c: char| !c.is_ascii_digit())?;
    Some((start, rest.get(..close)?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::{
        MOST_CHARS, MOST_LINES, String, TextWriter, WhyBlock, chain_links,
        declares_named, failed_segment, flat_cut, key_tokens, last_range, marked_line, plain_segments, written_path,
    };

    /// A made-up chain in the front end's words: the innermost link leads, one a line.
    #[test]
    fn census_why_chain_is_innermost_first() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        let text = "ConstPath(\"<P>::LIMBS: constant ItemKey(aaaaaaaaaaaa): a body it needs: checking ItemKey(bbbbbbbbbbbb): the constant ItemKey(cccccccccccc) (the anonymous constant `const _: usize = 4`) an array length names: Nested { item: ItemKey(dddddddddddd), shown: \"N\" }\", Range { start: 68, end: 94 })";
        let links = chain_links(text, alloc);
        assert_eq!(links.len(), 3);
        assert!(links[0].starts_with("Nested { item: ItemKey(dddddddddddd)"), "{:?}", links[0]);
        assert!(links[1].starts_with("checking ItemKey(bbbbbbbbbbbb)"), "{:?}", links[1]);
        assert!(links[2].starts_with("ConstPath(\"<P>::LIMBS"), "{:?}", links[2]);
        let keys = key_tokens(text, alloc);
        assert_eq!(keys.as_slice(), &["ItemKey(aaaaaaaaaaaa)", "ItemKey(bbbbbbbbbbbb)", "ItemKey(cccccccccccc)", "ItemKey(dddddddddddd)"]);
        assert_eq!(last_range(text), Some((68, 94)));
        assert_eq!(chain_links("one refusal", alloc).as_slice(), &["one refusal"]);
    }

    /// A block keeps [`MOST_LINES`] lines and counts the rest; a line is flat and cut.
    #[test]
    fn census_why_block_is_bounded() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        let mut block = WhyBlock::new_in(alloc);
        for i in 0..(MOST_LINES + 3) {
            block.line(format_args!("link {i}\nsecond half"));
        }
        assert_eq!(block.lines().len(), MOST_LINES);
        assert_eq!(block.more(), 3);
        assert_eq!(block.lines()[0].as_str(), "link 0 second half");
        let mut out = String::new();
        crate::must_ok(block.write_to(&mut TextWriter(&mut out, alloc), "    "), "a string takes every line");
        assert!(out.as_str().starts_with("    WHY\n      link 0 second half\n"));
        assert!(out.as_str().ends_with("      ... 3 more\n"));
        let long = flat_cut(&"x".repeat(MOST_CHARS + 10), MOST_CHARS, alloc);
        assert_eq!(long.len(), MOST_CHARS + 3);
    }

    /// The header's words: the path as written, its plain segments and the failing one.
    #[test]
    fn census_why_header_parts() {
        let heap = blaze_own::testing::heap();
        let alloc = heap.alloc();
        let why = "item ImplKey: Resolve(Path(PathError { module: ItemKey(0123456789ab), at: 1, why: NotFound }), Range { start: 5, end: 13 }); the header's path as written: `objc2::NSString<'a, T>`";
        let written = crate::must_some(written_path(why), "the written path");
        assert_eq!(written, "objc2::NSString<'a, T>");
        assert_eq!(plain_segments(written, alloc).as_slice(), &["objc2", "NSString"]);
        assert_eq!(failed_segment(why), Some(1));
        assert_eq!(plain_segments("AccountHandle<'_, '_>", alloc).as_slice(), &["AccountHandle"]);
        assert!(declares_named("#[derive(Debug)] pub struct NSString { x: u8 }", "NSString"));
        assert!(!declares_named("pub struct NSStringRef;", "NSString"));
        let (n, line) = crate::must_some(marked_line("fn eq(&self) -> bool {\n}", 16, 20, alloc), "in the text");
        assert_eq!((n, line.as_str()), (1, "fn eq(&self) -> [[bool]] {"));
    }
}
