use super::{
    View, closure_expression_start, find_loop_body_open, func_scan,
    patterns::{each_arm, top_colon},
    scope_track,
    thread_bound_cache::field_separator,
};
use crate::engine::K;

pub(super) fn conditional_let(view: &View<'_, '_>, i: usize) -> bool {
    (i > 0 && matches!(view.ident(i - 1), Some("if" | "while")))
        || (i >= 2 && view.pair(i - 2, b'&', b'&'))
}

/// Visit each control-flow pattern and its visibility interval, both half-open.
pub(super) fn control_patterns(
    view: &View<'_, '_>,
    i: usize,
    limit: usize,
    mut pattern: impl FnMut(usize, usize, usize, usize),
) {
    if view.is_ident(i, "match") {
        each_arm(view, i, limit, |from, to, end| {
            pattern(from, to, to, end);
            if view.is_ident(to, "if") {
                condition_patterns(view, to + 1, end, end, &mut pattern);
            }
        });
    } else if func_scan::is_for_loop_start(view, i)
        || (i > 0 && view.is_ident(i - 1, "inline") && view.is_ident(i, "for"))
    {
        let Some(open) = find_loop_body_open(view, i + 1) else { return };
        let Some(end) = view.closing(open) else { return };
        if let Some(to) = func_scan::find_for_in_kw(view, i, open) {
            pattern(i + 1, to, open, end);
        }
    } else if matches!(view.ident(i), Some("if" | "while")) {
        let Some(open) = find_loop_body_open(view, i + 1) else { return };
        let Some(end) = view.closing(open) else { return };
        condition_patterns(view, i + 1, open, end, pattern);
    }
}

/// Each successful let is visible in subsequent operands and the body.
/// A guard ends at its top-level arrow, even for a block-valued arm.
fn condition_patterns(
    view: &View<'_, '_>,
    mut from: usize,
    limit: usize,
    end: usize,
    mut pattern: impl FnMut(usize, usize, usize, usize),
) {
    let mut at = from;
    let mut type_end = 0;
    while at <= limit {
        let done = at == limit || view.pair(at, b'=', b'>');
        if done || (at > from && view.pair(at, b'&', b'&') && view.after_value(at, type_end)) {
            if view.is_ident(from, "let") {
                let Some(eq) = field_separator(view, from + 1, at, b'=').filter(|&eq| eq < at)
                else {
                    return;
                };
                pattern(from + 1, top_colon(view, from + 1, eq).unwrap_or(eq), at, end);
            }
            if done {
                return;
            }
            at += 2;
            from = at;
        } else if view.colons(at) && view.punct(at + 2, b'<') {
            let Some(close) = scope_track::matching_angle_close(view, at + 2) else { return };
            at = close + 1;
            type_end = at;
        } else if let Some(close) = super::cast_target_close(view, at) {
            at = close + 1;
            type_end = at;
        } else {
            at = view.closing(at).unwrap_or(at) + 1;
        }
    }
}

/// A qualified path owns its generic commas. Reject comparisons even when a
/// later argument contains a matching `>` followed by `::`.
pub(super) fn qualified_path_close(
    view: &View<'_, '_>,
    start: usize,
    open: usize,
) -> Option<usize> {
    // Operators use one token per punctuation mark. Check the final mark
    // except for ranges, where both dots must touch.
    if open != start
        && !matches!(
            view.str_at(open.checked_sub(1)?),
            "(" | ","
                | "["
                | "{"
                | ";"
                | "="
                | "&"
                | ":"
                | "|"
                | "!"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "^"
                | ">"
                | "<"
                | "mut"
                | "uniq"
                | "return"
                | "break"
                | "yield"
                | "if"
                | "match"
                | "while"
                | "in"
                | "else"
                | "move"
                | "as"
                | "box"
        )
        && !(open >= 2 && view.pair(open - 2, b'.', b'.'))
    {
        return None;
    }
    // The second '<' in 'x << y' belongs to the shift. A third can open a path.
    if open > start
        && view.pair(open - 1, b'<', b'<')
        && !(open >= 2 && view.pair(open - 2, b'<', b'<'))
    {
        return None;
    }
    scope_track::matching_angle_close(view, open).filter(|&last| view.colons(last + 1))
}

/// Exclusive end of a call or macro argument. Skip groups, generic arguments
/// and closure headers so their commas stay inside the expression.
pub(super) fn argument_end(view: &View<'_, '_>, at: usize, close: usize) -> Option<usize> {
    let mut end = at;
    while end < close && !view.punct(end, b',') {
        if matches!(view.kind(end), Some(K::P(b'(' | b'[' | b'{'))) {
            end = view.closing(end)?;
        } else if view.punct(end, b'<') {
            if end >= 2 && view.colons(end - 2) {
                end = scope_track::matching_angle_close(view, end)?;
            } else if let Some(last) =
                qualified_path_close(view, at, end).filter(|&last| last < close)
            {
                end = last;
            }
        } else if let Some(body) = closure_expression_start(view, end, close) {
            end = body;
            continue;
        }
        end += 1;
    }
    if at == end || end > close {
        return None;
    }
    Some(end)
}
