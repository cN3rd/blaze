//! Adapts checked Blaze findings to rustc's snippet renderer.

use annotate_snippets::{AnnotationKind, Level, Patch, Renderer, Snippet, renderer::DecorStyle};
use std::collections::BTreeSet;
use std::fmt::Write as _;

use super::{Caps, Colour, Finding, Fixes, Input, Output, index_of};
use crate::Severity;

pub(super) fn frames(
    out: &mut dyn Output,
    input: &Input<'_>,
    order: &[(usize, &Finding<'_>)],
    caps: Caps,
) {
    let renderer = if caps.colour == Colour::None { Renderer::plain() } else { Renderer::styled() }
        .decor_style(if caps.unicode { DecorStyle::Unicode } else { DecorStyle::Ascii })
        .term_width(index_of(caps.width()));
    let mut shown_fixes = BTreeSet::new();
    let mut previous = None;
    for &(index, finding) in order {
        let source = &input.sources[index_of(finding.file)];
        let (text, offsets) = source_text(source.text);
        let start = |byte: u32| offsets[index_of(byte)];
        let mark = |mark: super::Mark<'_>| start(mark.start)..start(mark.end);
        let line = super::line_col(source.text, finding.primary.start).0;
        if previous.is_none_or(|(file, last): (u32, u32)| {
            file != finding.file || line > last.saturating_add(2)
        }) {
            shown_fixes.clear();
        }
        previous = Some((finding.file, line));
        let level = match finding.severity {
            Severity::Error => Level::ERROR,
            Severity::Warning => Level::WARNING,
            Severity::Note => Level::NOTE,
        };
        let message = crate::render::safe(finding.message);
        let rule = crate::render::safe(finding.rule);
        let primary_label = crate::render::safe(finding.primary.label);
        let labels: Vec<_> = finding
            .secondary
            .iter()
            .map(|secondary| crate::render::safe(secondary.label))
            .collect();
        let shown = crate::render::safe(source.shown);
        let mut title = level.primary_title(message.as_ref());
        if !finding.rule.is_empty() {
            title = title.id(rule.as_ref());
        }
        let mut snippet = Snippet::source(text.as_str())
            .line_start(index_of(source.first_line.saturating_add(1)))
            .path(shown.as_ref())
            .annotation(
                AnnotationKind::Primary.span(mark(finding.primary)).label(primary_label.as_ref()),
            );
        for (secondary, label) in finding.secondary.iter().zip(&labels) {
            snippet = snippet
                .annotation(AnnotationKind::Context.span(mark(*secondary)).label(label.as_ref()));
        }
        if let Some(item) = finding.item {
            snippet = snippet.annotation(AnnotationKind::Visible.span(start(item)..start(item)));
        }
        let mut group = title.element(snippet);
        if input.fixes == Fixes::Command && !finding.fix.is_empty() {
            if let Some(id) = input.ids.get(index).filter(|id| !id.is_empty()) {
                let id = crate::render::safe(id);
                group = group.element(Level::HELP.message(format!("blaze check --fix {id}")));
            }
        }
        let mut text_out = renderer.render(&[group]);
        if caps.hyperlinks && caps.colour != Colour::None && !source.absolute.is_empty() {
            link_location(
                &mut text_out,
                shown.as_ref(),
                source.absolute,
                input.link,
                source.first_line.saturating_add(line),
                super::line_col(source.text, finding.primary.start).1,
            );
        }
        append(out, &text_out, caps);
        if !finding.fix.is_empty() {
            let snippet = finding.fix.iter().fold(
                Snippet::source(text.as_str())
                    .line_start(index_of(source.first_line.saturating_add(1)))
                    .path(shown.as_ref()),
                |snippet, edit| {
                    snippet.patch(Patch::new(
                        mark_edit(edit, &offsets),
                        crate::render::safe(edit.insert).into_owned(),
                    ))
                },
            );
            let fix = Level::HELP.secondary_title("suggested fix").element(snippet);
            let text_out = renderer.render(&[fix]);
            append(out, &text_out, caps);
        }
        if let Some(fix) = super::lint_fix_box(finding.rule) {
            if shown_fixes.insert(finding.rule) {
                super::callout::fix_callout(out, &fix, caps);
            }
        }
    }
}

fn link_location(
    text: &mut String,
    shown: &str,
    absolute: &str,
    template: &str,
    line: u32,
    col: u32,
) {
    let Some(location) = text.find("╭▸").or_else(|| text.find("-->")) else { return };
    let Some(start) = text[location..].find(shown).map(|at| location + at) else { return };
    let mut url = String::new();
    let mut rest = template.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if let Some(after) = rest.strip_prefix(b"{path}") {
            for &byte in absolute.as_bytes() {
                super::text::encoded(byte, super::text::PATH_PUNCTUATION, |c| url.push(c));
            }
            rest = after;
        } else if let Some(after) = rest.strip_prefix(b"{line}") {
            write!(url, "{line}").unwrap();
            rest = after;
        } else if let Some(after) = rest.strip_prefix(b"{col}") {
            write!(url, "{col}").unwrap();
            rest = after;
        } else {
            super::text::encoded(byte, b"/-._~:?#[]@!$&'()*+,;=%{}", |c| url.push(c));
            rest = tail;
        }
    }
    let linked = format!("\x1b]8;;{url}\x1b\\{shown}\x1b]8;;\x1b\\");
    text.replace_range(start..start + shown.len(), &linked);
}

fn append(out: &mut dyn Output, text: &str, caps: Caps) {
    for line in text.lines() {
        if super::text::columns(line) <= index_of(caps.width())
            || line.contains("╭▸")
            || line.contains("-->")
        {
            out.write_str(line).unwrap();
            out.write_str("\n").unwrap();
            continue;
        }
        super::text::wrap_preserving_spaces(line, index_of(caps.width()), |row, _| {
            out.write_str(row.trim_end_matches(' ')).unwrap();
            out.write_str("\n").unwrap();
        });
    }
}

fn mark_edit(edit: &super::Edit<'_>, offsets: &[usize]) -> core::ops::Range<usize> {
    offsets[index_of(edit.start)]..offsets[index_of(edit.end)]
}

fn source_text(bytes: &[u8]) -> (String, Vec<usize>) {
    let mut out = String::from_utf8_lossy(bytes).into_owned();
    let mut offsets = Vec::with_capacity(bytes.len() + 1);
    if out.len() == bytes.len() {
        offsets.extend(0..=bytes.len());
        return (out, offsets);
    }
    out.clear();
    let mut at = 0;
    while at < bytes.len() {
        let len = match core::str::from_utf8(&bytes[at..]) {
            Ok(valid) => valid.len(),
            Err(error) if error.valid_up_to() > 0 => error.valid_up_to(),
            Err(error) => error.error_len().unwrap_or(1),
        };
        let end = at + len;
        let first = out.len();
        if let Ok(valid) = core::str::from_utf8(&bytes[at..end]) {
            out.push_str(valid);
        } else {
            out.push('\u{fffd}');
        }
        offsets.extend(core::iter::repeat_n(first, len));
        at = end;
    }
    offsets.push(out.len());
    (out, offsets)
}
