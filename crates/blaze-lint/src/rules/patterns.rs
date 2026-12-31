//! Shared token pattern walkers.

use crate::engine::K;
use crate::rules::{View, find_loop_body_open};

/// Only consume modifiers when they lead to a block. An async closure is an expression.
pub(super) fn prefixed_block_open(view: &View<'_, '_>, at: usize) -> Option<usize> {
    let mut open = at + 1;
    match view.ident(at) {
        Some("async" | "gen") => {
            if view.is_ident(at, "async") && view.is_ident(open, "gen") {
                open += 1;
            }
            if view.is_ident(open, "move") {
                open += 1;
            }
        }
        Some("unsafe" | "const" | "try") => {}
        Some(_) | None => return None,
    }
    view.punct(open, b'{').then_some(open)
}

/// Visit each pattern and its exclusive arm end, including any guard in the scope.
pub(super) fn each_arm(
    view: &View<'_, '_>,
    at: usize,
    to: usize,
    visit: impl FnMut(usize, usize, usize),
) {
    let open = if view.match_receiver_end(at).is_some() {
        at + 1
    } else {
        // In `match x.match { ... } { ... }` only the second group belongs to us.
        let Some(body) = find_loop_body_open(view, at + 1).filter(|&body| body < to) else {
            return;
        };
        body
    };
    each_arm_at_open(view, open, visit);
}

/// Visit arms from the opening brace, excluding guards from each pattern.
pub(crate) fn each_arm_at_open(
    view: &View<'_, '_>,
    open: usize,
    mut visit: impl FnMut(usize, usize, usize),
) {
    let Some(close) = view.closing(open) else { return };
    let mut k = open + 1;
    // Bounded: each turn passes one arm (its pattern, then its body).
    while k < close {
        // The pattern: to the top-level `=>`, cut at a guard's `if`.
        let mut arrow = k;
        // Bounded: each turn moves `arrow` forward; a bracket jumps to its close.
        while arrow < close && !view.pair(arrow, b'=', b'>') {
            if view.punct(arrow, b'(') || view.punct(arrow, b'[') || view.punct(arrow, b'{') {
                let Some(inner) = view.closing(arrow) else { return };
                arrow = inner;
            }
            arrow += 1;
        }
        if arrow >= close {
            return;
        }
        let pattern_end = find_word(view, k, arrow, "if").unwrap_or(arrow);
        // The body: a block (then an optional `,`) or an expression to the top-level `,`.
        let mut body = arrow + 2;
        if view.kind(body) == Some(K::Life) && view.punct(body + 1, b':') && !view.colons(body + 1)
        {
            body += 2;
        }
        let mut b = prefixed_block_open(view, body).unwrap_or(body);
        if view.punct(b, b'{')
            || matches!(view.ident(b), Some("if" | "match" | "loop" | "while" | "for"))
        {
            // Each `else if` continues the same arm. Jump over its entire header and block.
            while b < close {
                let open = if view.punct(b, b'{') {
                    b
                } else {
                    let Some(open) = find_loop_body_open(view, b + 1) else { return };
                    open
                };
                let Some(inner) = view.closing(open).filter(|&end| end < close) else { return };
                b = inner + 1;
                if !view.is_ident(b, "else") {
                    break;
                }
                b += 1;
            }
        }
        // A postfix method or try operator makes this an expression arm again.
        if b == body || view.punct(b, b'?') || (view.punct(b, b'.') && !view.pair(b, b'.', b'.')) {
            // Bounded: each turn moves `b` forward; a bracket jumps to its close.
            while b < close && !view.punct(b, b',') {
                if view.punct(b, b'(') || view.punct(b, b'[') || view.punct(b, b'{') {
                    let Some(inner) = view.closing(b) else { return };
                    b = inner;
                } else if view.colons(b) && view.punct(b + 2, b'<') {
                    let Some(inner) = super::scope_track::matching_angle_close(view, b + 2) else {
                        return;
                    };
                    b = inner;
                } else if let Some(body) = super::closure_expression_start(view, b, close) {
                    b = body - 1;
                }
                b += 1;
            }
        }
        if view.punct(b, b',') {
            b += 1;
        }
        visit(k, pattern_end, b.min(close));
        k = b;
    }
}

/// Include raw and uppercase names when an uncertain binding must withhold an edit.
pub(super) fn each_pattern_name(
    view: &View<'_, '_>,
    from: usize,
    to: usize,
    mut found: impl FnMut(usize),
) {
    for k in from..to {
        if view.tok(k).is_some_and(|tok| tok.in_attr()) {
            continue;
        }
        let Some(word) = view.path_ident(k) else { continue };
        let keyword = !view.str_at(k).starts_with("r#")
            && matches!(
                word,
                "mut"
                    | "ref"
                    | "box"
                    | "_"
                    | "true"
                    | "false"
                    | "in"
                    | "if"
                    | "let"
                    | "self"
                    | "crate"
                    | "super"
            );
        let head = k + 1 < to
            && (view.punct(k + 1, b'(')
                || view.punct(k + 1, b'{')
                || view.punct(k + 1, b'!')
                || view.colons(k + 1));
        let segment = k > from && view.colons(k.wrapping_sub(2)) && view.touching(k - 1);
        let field = k + 1 < to && view.punct(k + 1, b':') && !view.colons(k + 1);
        if !keyword && !head && !segment && !field {
            found(k);
        }
    }
}

/// Each top-level comma-separated part of `from..to` (a parameter, a generic, a bound).
pub(super) fn each_part(
    view: &View<'_, '_>,
    from: usize,
    to: usize,
    mut part: impl FnMut(usize, usize),
) {
    let mut start = from;
    let mut k = from;
    let mut angle = 0usize;
    // Bounded: each turn moves `k` forward; a bracket jumps to its close.
    while k < to {
        if view.punct(k, b'<') {
            angle += 1;
        } else if view.punct(k, b'>')
            && !view.after_pipe(k + 1)
            && !view.punct(k.wrapping_sub(1), b'-')
        {
            angle = angle.saturating_sub(1);
        } else if view.punct(k, b',') && angle == 0 {
            if start < k {
                part(start, k);
            }
            start = k + 1;
        } else if view.punct(k, b'(') || view.punct(k, b'[') || view.punct(k, b'{') {
            match view.closing(k) {
                Some(close) => k = close,
                None => return,
            }
        }
        k += 1;
    }
    if start < to {
        part(start, to);
    }
}

/// The first top-level single `:` of `from..to`.
pub(super) fn top_colon(view: &View<'_, '_>, from: usize, to: usize) -> Option<usize> {
    let mut k = from;
    // Bounded: each turn moves `k` forward; a bracket jumps to its close.
    while k < to {
        if view.colons(k) {
            k += 2;
            continue;
        }
        if view.punct(k, b':') {
            return Some(k);
        }
        if view.punct(k, b'(') || view.punct(k, b'[') || view.punct(k, b'{') {
            k = view.closing(k)?;
        }
        k += 1;
    }
    None
}

/// The first `word` among `from..to` outside brackets.
fn find_word(view: &View<'_, '_>, from: usize, to: usize, word: &str) -> Option<usize> {
    let mut k = from;
    // Bounded: each turn moves `k` forward; a bracket jumps to its close.
    while k < to {
        if view.is_ident(k, word) {
            return Some(k);
        }
        if view.punct(k, b'(') || view.punct(k, b'[') || view.punct(k, b'{') {
            k = view.closing(k)?;
        }
        k += 1;
    }
    None
}
