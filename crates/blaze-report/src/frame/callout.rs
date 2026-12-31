//! Standalone fix-option boxes; source snippets are rendered by annotate-snippets.

use std::{string::String, vec::Vec};

use super::text::{Pen, Style};
use super::{Background, Caps, Colour, FixBox, Output, frame_size};

struct CalloutBox {
    tl: &'static str,
    tr: &'static str,
    bl: &'static str,
    br: &'static str,
    h: &'static str,
    v: &'static str,
    dot: &'static str,
}

const UNICODE: CalloutBox =
    CalloutBox { tl: "╭", tr: "╮", bl: "╰", br: "╯", h: "─", v: "│", dot: " · " };
const ASCII: CalloutBox =
    CalloutBox { tl: "+", tr: "+", bl: "+", br: "+", h: "-", v: "|", dot: " - " };

fn styles(caps: Caps) -> (Style, Style, Style, Style, Style) {
    let dark = caps.background != Background::Light;
    let border = match caps.colour {
        Colour::True => Style {
            rgb: Some(if dark { [63, 185, 80] } else { [17, 99, 41] }),
            dim: true,
            ..Style::PLAIN
        },
        Colour::Ansi256 | Colour::Ansi16 => Style { fg: Some(2), dim: true, ..Style::PLAIN },
        Colour::None => Style::PLAIN,
    };
    let title = match caps.colour {
        Colour::True => Style {
            rgb: Some(if dark { [63, 185, 80] } else { [17, 99, 41] }),
            bold: true,
            ..Style::PLAIN
        },
        Colour::Ansi256 | Colour::Ansi16 => Style { fg: Some(2), bold: true, ..Style::PLAIN },
        Colour::None => Style::PLAIN,
    };
    let accent = match caps.colour {
        Colour::True => {
            Style { rgb: Some(if dark { [126, 224, 210] } else { [15, 107, 98] }), ..Style::PLAIN }
        }
        Colour::Ansi256 | Colour::Ansi16 => Style::fg(6),
        Colour::None => Style::PLAIN,
    };
    (border, title, accent, Style::BOLD, Style::DIM)
}

pub(crate) fn fix_callout(out: &mut dyn Output, fix: &FixBox<'_>, caps: Caps) {
    if fix.options.is_empty() {
        return;
    }
    let box_ch = if caps.unicode { &UNICODE } else { &ASCII };
    let (border, title_style, accent, cmd_style, label_style) = styles(caps);
    let title = if fix.title.is_empty() { "fix" } else { fix.title };
    let width = usize::from(caps.width.max(1));
    let boxed = width >= 5;
    let indent = if width >= 16 { 2 } else { 0 };
    let max_inner = if boxed { width - indent - 2 } else { width };
    let pad = if width >= 20 {
        2
    } else if width >= 10 {
        1
    } else {
        0
    };
    let mut heading = String::new();
    let mut head = Pen::new(&mut heading, caps);
    head.field(title, title_style, Some(title_style));
    head.style(Style::PLAIN);
    let heading_width = super::text::columns(heading.as_str());
    let on_border = boxed && heading_width + 4 <= max_inner;
    let mut inner = if on_border { heading_width + 4 } else { 0 };

    let mut body = String::new();
    let mut rows = Vec::new();
    let mut add = |lead: usize, text: &str| {
        let room = super::text::word_room(text, max_inner.saturating_sub(lead + pad), max_inner);
        super::text::styled_rows(text, room, room, |line, cols| {
            let start = body.len();
            body.push_str(line);
            let lead = lead.min(max_inner.saturating_sub(cols));
            rows.push((start..body.len(), lead, cols));
            inner = inner.max((lead + cols + pad).min(max_inner));
        });
    };
    if !on_border {
        add(pad, heading.as_str());
    }
    let mut scratch = String::new();
    for (idx, opt) in fix.options.iter().enumerate() {
        if idx > 0 {
            add(0, "");
        }
        let has_header = !opt.label.is_empty() || !opt.file_hint.is_empty();
        if has_header {
            scratch.clear();
            let mut header = Pen::new(&mut scratch, caps);
            header.field(opt.label, label_style, Some(cmd_style));
            if !opt.label.is_empty() && !opt.file_hint.is_empty() {
                header.put(label_style, box_ch.dot, 3);
            }
            header.field(opt.file_hint, accent, None);
            add(pad, scratch.as_str());
        }
        let lead = if has_header && width >= 20 { pad + 2 } else { pad };
        let command = (!opt.command.is_empty()).then_some(opt.command);
        for line in command.into_iter().chain(opt.code_lines.iter().copied()) {
            scratch.clear();
            let trimmed = line.trim();
            let section = trimmed.starts_with('[') && trimmed.ends_with(']');
            Pen::new(&mut scratch, caps).field(
                line,
                if section { accent } else { cmd_style },
                None,
            );
            add(lead, scratch.as_str());
        }
    }

    let mut pen = Pen::new(out, caps);
    let rule = |pen: &mut Pen<'_>, left, right, title: bool| {
        pen.spaces(frame_size(indent));
        pen.put(border, left, 1);
        let mut fill = inner;
        if title {
            pen.put(border, box_ch.h, 1);
            pen.spaces(1);
            pen.put(Style::PLAIN, heading.as_str(), frame_size(heading_width));
            pen.spaces(1);
            fill -= heading_width + 3;
        }
        for _ in 0..fill {
            pen.put(border, box_ch.h, 1);
        }
        pen.put(border, right, 1);
        pen.end();
    };
    if boxed {
        rule(&mut pen, box_ch.tl, box_ch.tr, on_border);
    }
    for (range, lead, cols) in rows.iter().cloned() {
        if boxed {
            pen.spaces(frame_size(indent));
            pen.put(border, box_ch.v, 1);
        }
        pen.spaces(frame_size(lead));
        if let Some(line) = body.get(range) {
            pen.put(Style::PLAIN, line, frame_size(cols));
        }
        if boxed {
            pen.spaces(frame_size(inner.saturating_sub(lead + cols)));
            pen.put(border, box_ch.v, 1);
        }
        pen.end();
    }
    if boxed {
        rule(&mut pen, box_ch.bl, box_ch.br, false);
    }
}
