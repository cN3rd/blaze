//! Bounded full-string regex analysis and byte-DFA dispatch over regex-automata.
//!
//! The DFA alphabet includes invalid UTF-8. The product walk below intersects it
//! with the UTF-8 language before making any exhaustiveness or shadowing claim.
extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use regex_automata::dfa::{Automaton, StartKind, dense};
use regex_automata::nfa::thompson::{self, NFA};
use regex_automata::{Anchored, Input, MatchKind};
use regex_syntax::ast::{
    AssertionKind, Ast, ClassPerl, ClassPerlKind, ClassSet, ClassSetItem, Flag, FlagsItemKind,
    GroupKind, RepetitionKind, RepetitionRange,
};
use regex_syntax::hir::{Hir, HirKind, Look};

#[derive(Clone, Copy)]
pub struct RegexArm<'a> {
    pub pattern: &'a str,
}

#[derive(Clone, Copy)]
pub struct RegexDfaLimits {
    pub max_dfa_states: usize,
    pub max_pattern_bytes: usize,
    pub max_nfa_bytes: usize,
    pub max_dfa_bytes: usize,
    pub max_witness_bytes: usize,
}

impl RegexDfaLimits {
    pub const SHIPPED: Self = Self {
        max_dfa_states: 4096,
        max_pattern_bytes: 1 << 20,
        max_nfa_bytes: 2 << 20,
        max_dfa_bytes: 32 << 20,
        max_witness_bytes: 1 << 20,
    };
}

#[derive(Clone, Copy, Debug)]
pub enum RegexDfaErrorKind {
    Parse { arm: usize },
    UnsupportedAnchor { arm: usize },
    TooManyArms,
    NfaStateBudgetExceeded,
    DfaStateBudgetExceeded,
}

#[derive(Clone, Copy, Debug)]
pub struct RegexDfaError {
    pub kind: RegexDfaErrorKind,
}

fn error(kind: RegexDfaErrorKind) -> RegexDfaError {
    RegexDfaError { kind }
}

pub struct DeadArm {
    pub arm_index: usize,
    pub witness: Option<String>,
}

pub struct RegexMatchReport {
    pub dead_arms: Vec<DeadArm>,
    pub exhaustive: bool,
    pub missing_witness: Option<String>,
    pub named_captures: bool,
    pub compiled: CompiledMultiDfa,
}

pub struct CompiledMultiDfa {
    pub start: u32,
    pub classes: [u8; 256],
    pub states: Vec<DfaState>,
}

pub struct DfaState {
    pub transitions: Vec<u32>,
    pub winning_arm: Option<usize>,
    pub dead: bool,
}

fn add_perl(out: &mut Vec<(usize, usize, &'static str)>, perl: &ClassPerl, inside: bool) {
    let (yes, no) = match &perl.kind {
        ClassPerlKind::Digit => ("[0-9]", "[^0-9]"),
        ClassPerlKind::Word => ("[A-Za-z0-9_]", "[^A-Za-z0-9_]"),
        ClassPerlKind::Space => (r"[\t\n\v\f\r ]", r"[^\t\n\v\f\r ]"),
    };
    let replacement = if inside {
        if perl.negated { no } else { yes }
    } else {
        if perl.negated { no } else { yes }
    };
    out.push((perl.span.start.offset, perl.span.end.offset, replacement));
}

fn ascii_shorthands(pattern: &str, syntax: &Ast) -> String {
    enum ClassNode<'a> {
        Set(&'a ClassSet),
        Item(&'a ClassSetItem),
    }
    let mut replacements = Vec::new();
    let mut stack = vec![syntax];
    let mut sets = Vec::new();
    while let Some(node) = stack.pop() {
        match node {
            Ast::ClassPerl(p) => add_perl(&mut replacements, p, false),
            Ast::ClassBracketed(c) => sets.push(ClassNode::Set(&c.kind)),
            Ast::Group(g) => stack.push(&g.ast),
            Ast::Repetition(r) => stack.push(&r.ast),
            Ast::Concat(c) => stack.extend(c.asts.iter()),
            Ast::Alternation(a) => stack.extend(a.asts.iter()),
            Ast::Empty(_)
            | Ast::Flags(_)
            | Ast::Literal(_)
            | Ast::Dot(_)
            | Ast::Assertion(_)
            | Ast::ClassUnicode(_) => {}
        }
    }
    while let Some(node) = sets.pop() {
        match node {
            ClassNode::Set(ClassSet::BinaryOp(op)) => {
                sets.push(ClassNode::Set(&op.lhs));
                sets.push(ClassNode::Set(&op.rhs));
            }
            ClassNode::Set(ClassSet::Item(item)) => sets.push(ClassNode::Item(item)),
            ClassNode::Item(ClassSetItem::Perl(p)) => add_perl(&mut replacements, p, true),
            ClassNode::Item(ClassSetItem::Bracketed(c)) => sets.push(ClassNode::Set(&c.kind)),
            ClassNode::Item(ClassSetItem::Union(u)) => {
                sets.extend(u.items.iter().map(ClassNode::Item))
            }
            ClassNode::Item(
                ClassSetItem::Empty(_)
                | ClassSetItem::Literal(_)
                | ClassSetItem::Range(_)
                | ClassSetItem::Ascii(_)
                | ClassSetItem::Unicode(_),
            ) => {}
        }
    }
    replacements.sort_by_key(|r| r.0);
    let mut converted =
        String::with_capacity(pattern.len().saturating_add(replacements.len() * 16));
    let mut end = 0;
    for (start, stop, replacement) in replacements {
        if let Some(before) = pattern.get(end..start) {
            converted.push_str(before);
            converted.push_str(replacement);
            end = stop;
        }
    }
    if let Some(rest) = pattern.get(end..) {
        converted.push_str(rest);
    }
    converted
}

fn validate_syntax(syntax: &Ast, arm: usize, max_work: usize) -> Result<(), RegexDfaError> {
    let mut stack = vec![(syntax, false)];
    let mut costs = Vec::<usize>::new();
    while let Some((node, done)) = stack.pop() {
        if !done {
            stack.push((node, true));
            match node {
                Ast::Repetition(r) => stack.push((&r.ast, false)),
                Ast::Group(g) => stack.push((&g.ast, false)),
                Ast::Concat(c) => {
                    for part in c.asts.iter().rev() {
                        stack.push((part, false));
                    }
                }
                Ast::Alternation(a) => {
                    for part in a.asts.iter().rev() {
                        stack.push((part, false));
                    }
                }
                Ast::Empty(_)
                | Ast::Flags(_)
                | Ast::Literal(_)
                | Ast::Dot(_)
                | Ast::Assertion(_)
                | Ast::ClassUnicode(_)
                | Ast::ClassPerl(_)
                | Ast::ClassBracketed(_) => {}
            }
            continue;
        }
        let invalid = || error(RegexDfaErrorKind::Parse { arm });
        let cost = match node {
            Ast::Flags(f) => {
                if f.flags.items.iter().any(|item| {
                    matches!(
                        item.kind,
                        FlagsItemKind::Flag(
                            Flag::Unicode | Flag::SwapGreed | Flag::CRLF | Flag::IgnoreWhitespace
                        )
                    )
                }) {
                    return Err(invalid());
                }
                1
            }
            Ast::ClassUnicode(_) => return Err(invalid()),
            Ast::ClassBracketed(c) => {
                let mut pending = vec![&c.kind];
                while let Some(set) = pending.pop() {
                    match set {
                        ClassSet::BinaryOp(op) => {
                            pending.push(&op.lhs);
                            pending.push(&op.rhs);
                        }
                        ClassSet::Item(ClassSetItem::Unicode(_)) => return Err(invalid()),
                        ClassSet::Item(ClassSetItem::Bracketed(b)) => pending.push(&b.kind),
                        ClassSet::Item(ClassSetItem::Union(u)) => {
                            for item in &u.items {
                                if matches!(item, ClassSetItem::Unicode(_)) {
                                    return Err(invalid());
                                }
                                if let ClassSetItem::Bracketed(b) = item {
                                    pending.push(&b.kind);
                                }
                            }
                        }
                        ClassSet::Item(_) => {}
                    }
                }
                1
            }
            Ast::Assertion(a) => {
                if !matches!(
                    a.kind,
                    AssertionKind::StartLine
                        | AssertionKind::EndLine
                        | AssertionKind::StartText
                        | AssertionKind::EndText
                ) {
                    return Err(error(RegexDfaErrorKind::UnsupportedAnchor { arm }));
                }
                1
            }
            Ast::Repetition(r) => {
                let inner = costs.pop().unwrap_or(max_work);
                let times = match r.op.kind {
                    RepetitionKind::ZeroOrOne | RepetitionKind::ZeroOrMore => 1,
                    RepetitionKind::OneOrMore => 2,
                    RepetitionKind::Range(
                        RepetitionRange::Exactly(n) | RepetitionRange::AtLeast(n),
                    ) => n as usize,
                    RepetitionKind::Range(RepetitionRange::Bounded(_, n)) => n as usize,
                };
                inner.saturating_mul(times).saturating_add(1)
            }
            Ast::Group(g) => {
                if let GroupKind::NonCapturing(flags) = &g.kind {
                    if flags.items.iter().any(|item| {
                        matches!(
                            item.kind,
                            FlagsItemKind::Flag(
                                Flag::Unicode
                                    | Flag::SwapGreed
                                    | Flag::CRLF
                                    | Flag::IgnoreWhitespace
                            )
                        )
                    }) {
                        return Err(invalid());
                    }
                }
                costs.pop().unwrap_or(max_work)
            }
            Ast::Concat(c) => {
                let from = costs.len().saturating_sub(c.asts.len());
                let total = costs[from..].iter().fold(1usize, |n, c| n.saturating_add(*c));
                costs.truncate(from);
                total
            }
            Ast::Alternation(a) => {
                let from = costs.len().saturating_sub(a.asts.len());
                let total = costs[from..].iter().fold(1usize, |n, c| n.saturating_add(*c));
                costs.truncate(from);
                total
            }
            Ast::Empty(_) | Ast::Literal(_) | Ast::Dot(_) | Ast::ClassPerl(_) => 1,
        };
        if cost > max_work {
            return Err(error(RegexDfaErrorKind::NfaStateBudgetExceeded));
        }
        costs.push(cost);
    }
    Ok(())
}

fn validate_looks(hir: &Hir, arm: usize) -> Result<(), RegexDfaError> {
    let root = match hir.kind() {
        HirKind::Concat(parts) => parts.as_slice(),
        _ => core::slice::from_ref(hir),
    };
    let mut work = vec![hir];
    while let Some(node) = work.pop() {
        match node.kind() {
            HirKind::Look(Look::Start) if core::ptr::eq(node, &root[0]) => {}
            HirKind::Look(Look::End) if core::ptr::eq(node, &root[root.len() - 1]) => {}
            HirKind::Look(_) => return Err(error(RegexDfaErrorKind::UnsupportedAnchor { arm })),
            HirKind::Repetition(r) => work.push(&r.sub),
            HirKind::Capture(c) => work.push(&c.sub),
            HirKind::Concat(parts) | HirKind::Alternation(parts) => work.extend(parts),
            HirKind::Empty | HirKind::Literal(_) | HirKind::Class(_) => {}
        }
    }
    Ok(())
}

fn parse(pattern: &str, arm: usize, limits: RegexDfaLimits) -> Result<(Hir, bool), RegexDfaError> {
    if pattern.len() > limits.max_pattern_bytes {
        return Err(error(RegexDfaErrorKind::NfaStateBudgetExceeded));
    }
    let syntax = regex_syntax::ast::parse::Parser::new()
        .parse(pattern)
        .map_err(|_| error(RegexDfaErrorKind::Parse { arm }))?;
    validate_syntax(&syntax, arm, limits.max_nfa_bytes / 32)?;
    let converted = ascii_shorthands(pattern, &syntax);
    let hir = regex_syntax::ParserBuilder::new()
        .unicode(true)
        .utf8(true)
        .dot_matches_new_line(true)
        .nest_limit(256)
        .build()
        .parse(&converted)
        .map_err(|_| error(RegexDfaErrorKind::Parse { arm }))?;
    validate_looks(&hir, arm)?;
    let mut named = false;
    let mut work = vec![&hir];
    while let Some(h) = work.pop() {
        match h.kind() {
            HirKind::Capture(c) => {
                named |= c.name.is_some();
                work.push(&c.sub);
            }
            HirKind::Repetition(r) => work.push(&r.sub),
            HirKind::Concat(parts) | HirKind::Alternation(parts) => work.extend(parts),
            HirKind::Look(_) | HirKind::Empty | HirKind::Literal(_) | HirKind::Class(_) => {}
        }
    }
    // A full-string match is an anchored search that must also end at EOI.
    Ok((Hir::concat(vec![hir, Hir::look(Look::End)]), named))
}

// UTF-8 prefix automaton: only state 0 is an end-of-string boundary.
// 1/2/3 count ordinary continuations; 4..7 restrict the first continuation.
fn utf8_next(state: u8, b: u8) -> Option<u8> {
    match state {
        0 => match b {
            0..=0x7f => Some(0),
            0xc2..=0xdf => Some(1),
            0xe0 => Some(4),
            0xe1..=0xec | 0xee..=0xef => Some(2),
            0xed => Some(5),
            0xf0 => Some(6),
            0xf1..=0xf3 => Some(3),
            0xf4 => Some(7),
            _ => None,
        },
        1..=3 if (0x80..=0xbf).contains(&b) => Some(state - 1),
        4 if (0xa0..=0xbf).contains(&b) => Some(1),
        5 if (0x80..=0x9f).contains(&b) => Some(1),
        6 if (0x90..=0xbf).contains(&b) => Some(2),
        7 if (0x80..=0x8f).contains(&b) => Some(2),
        _ => None,
    }
}

fn matching_arms(
    dfa: &dense::DFA<Vec<u32>>,
    state: regex_automata::util::primitives::StateID,
) -> Vec<usize> {
    let eoi = dfa.next_eoi_state(state);
    if !dfa.is_match_state(eoi) {
        return Vec::new();
    }
    (0..dfa.match_len(eoi)).map(|i| dfa.match_pattern(eoi, i).as_usize()).collect()
}

fn witness(
    nodes: &[(regex_automata::util::primitives::StateID, u8, usize, u8)],
    mut index: usize,
    limit: usize,
) -> Result<String, RegexDfaError> {
    let mut bytes = Vec::new();
    while index != 0 {
        let (_, _, parent, byte) = nodes[index];
        bytes.push(byte);
        if bytes.len() > limit {
            return Err(error(RegexDfaErrorKind::DfaStateBudgetExceeded));
        }
        index = parent;
    }
    bytes.reverse();
    String::from_utf8(bytes).map_err(|_| error(RegexDfaErrorKind::DfaStateBudgetExceeded))
}

fn analyze(
    dfa: &dense::DFA<Vec<u32>>,
    start: regex_automata::util::primitives::StateID,
    count: usize,
    wildcard: bool,
    limit: RegexDfaLimits,
) -> Result<(Vec<DeadArm>, Option<String>), RegexDfaError> {
    let mut nodes = vec![(start, 0u8, 0usize, 0u8)];
    let mut found = BTreeMap::new();
    found.insert((start.as_usize(), 0u8), 0usize);
    let mut winning = vec![false; count];
    let mut shadowed = vec![None; count];
    let mut missing = None;
    let mut cursor = 0usize;
    while cursor < nodes.len() {
        let (state, utf8, _, _) = nodes[cursor];
        if utf8 == 0 {
            let matching = matching_arms(dfa, state);
            if let Some(&winner) = matching.iter().min() {
                winning[winner] = true;
                for &arm in &matching {
                    if arm != winner && shadowed[arm].is_none() {
                        shadowed[arm] = Some(witness(&nodes, cursor, limit.max_witness_bytes)?);
                    }
                }
            } else if !wildcard && missing.is_none() {
                missing = Some(witness(&nodes, cursor, limit.max_witness_bytes)?);
            }
        }
        for byte in 0..=u8::MAX {
            let Some(next_utf8) = utf8_next(utf8, byte) else { continue };
            let next = dfa.next_state(state, byte);
            if found.contains_key(&(next.as_usize(), next_utf8)) {
                continue;
            }
            if nodes.len() >= limit.max_dfa_states {
                return Err(error(RegexDfaErrorKind::DfaStateBudgetExceeded));
            }
            found.insert((next.as_usize(), next_utf8), nodes.len());
            nodes.push((next, next_utf8, cursor, byte));
        }
        cursor += 1;
    }
    let dead = (0..count)
        .filter(|&i| !winning[i])
        .map(|arm_index| DeadArm { arm_index, witness: shadowed[arm_index].take() })
        .collect();
    Ok((dead, missing))
}

fn compiled(
    dfa: &dense::DFA<Vec<u32>>,
    start: regex_automata::util::primitives::StateID,
    limit: RegexDfaLimits,
) -> Result<CompiledMultiDfa, RegexDfaError> {
    let mut classes = [0u8; 256];
    for (byte, cls) in classes.iter_mut().enumerate() {
        *cls = dfa.byte_classes().get(byte as u8);
    }
    // The final alphabet entry is EOI, not a byte transition.
    let mut representatives = vec![0u8; dfa.byte_classes().alphabet_len() - 1];
    for byte in (0..=u8::MAX).rev() {
        representatives[usize::from(classes[usize::from(byte)])] = byte;
    }
    let mut ids = vec![start];
    let mut found = BTreeMap::new();
    found.insert(start.as_usize(), 0u32);
    let mut states = Vec::new();
    while states.len() < ids.len() {
        let state = ids[states.len()];
        let winning_arm = matching_arms(dfa, state).into_iter().min();
        let mut transitions = Vec::with_capacity(representatives.len());
        for &byte in &representatives {
            let next = dfa.next_state(state, byte);
            let index = match found.get(&next.as_usize()) {
                Some(&id) => id,
                None => {
                    if ids.len() >= limit.max_dfa_states {
                        return Err(error(RegexDfaErrorKind::DfaStateBudgetExceeded));
                    }
                    let id = ids.len() as u32;
                    ids.push(next);
                    found.insert(next.as_usize(), id);
                    id
                }
            };
            transitions.push(index);
        }
        states.push(DfaState { transitions, winning_arm, dead: dfa.is_dead_state(state) });
    }
    Ok(CompiledMultiDfa { start: 0, classes, states })
}

pub fn check_regex_match(
    arms: &[RegexArm<'_>],
    wildcard: bool,
    limits: RegexDfaLimits,
) -> Result<RegexMatchReport, RegexDfaError> {
    if arms.len() >= u16::MAX as usize {
        return Err(error(RegexDfaErrorKind::TooManyArms));
    }
    let limits = RegexDfaLimits {
        max_dfa_states: limits.max_dfa_states.min(RegexDfaLimits::SHIPPED.max_dfa_states),
        max_pattern_bytes: limits.max_pattern_bytes.min(RegexDfaLimits::SHIPPED.max_pattern_bytes),
        max_nfa_bytes: limits.max_nfa_bytes.min(RegexDfaLimits::SHIPPED.max_nfa_bytes),
        max_dfa_bytes: limits.max_dfa_bytes.min(RegexDfaLimits::SHIPPED.max_dfa_bytes),
        max_witness_bytes: limits.max_witness_bytes.min(RegexDfaLimits::SHIPPED.max_witness_bytes),
    };
    let mut bytes = 0usize;
    let mut hirs = Vec::with_capacity(arms.len());
    let mut named_captures = false;
    for (index, arm) in arms.iter().enumerate() {
        bytes = bytes.saturating_add(arm.pattern.len());
        if bytes > limits.max_pattern_bytes {
            return Err(error(RegexDfaErrorKind::NfaStateBudgetExceeded));
        }
        let (hir, named) = parse(arm.pattern, index, limits)?;
        named_captures |= named;
        hirs.push(hir);
    }
    if arms.is_empty() {
        let missing_witness = if wildcard { None } else { Some(String::new()) };
        return Ok(RegexMatchReport {
            dead_arms: Vec::new(),
            exhaustive: missing_witness.is_none(),
            missing_witness,
            named_captures,
            compiled: CompiledMultiDfa { start: 0, classes: [0; 256], states: Vec::new() },
        });
    }
    let nfa = NFA::compiler()
        .configure(
            thompson::Config::new()
                .nfa_size_limit(Some(limits.max_nfa_bytes))
                .which_captures(thompson::WhichCaptures::None),
        )
        .build_many_from_hir(&hirs)
        .map_err(|_| error(RegexDfaErrorKind::NfaStateBudgetExceeded))?;
    let dfa = dense::Builder::new()
        .configure(
            dense::Config::new()
                .start_kind(StartKind::Anchored)
                .match_kind(MatchKind::All)
                .dfa_size_limit(Some(limits.max_dfa_bytes))
                .determinize_size_limit(Some(limits.max_dfa_bytes)),
        )
        .build_from_nfa(&nfa)
        .map_err(|_| error(RegexDfaErrorKind::DfaStateBudgetExceeded))?;
    let start = dfa
        .start_state_forward(&Input::new("").anchored(Anchored::Yes))
        .map_err(|_| error(RegexDfaErrorKind::DfaStateBudgetExceeded))?;
    let (dead_arms, missing_witness) = analyze(&dfa, start, arms.len(), wildcard, limits)?;
    let compiled = compiled(&dfa, start, limits)?;
    Ok(RegexMatchReport {
        dead_arms,
        exhaustive: missing_witness.is_none(),
        missing_witness,
        named_captures,
        compiled,
    })
}

#[cfg(test)]
mod tests {
    use super::{RegexArm, RegexDfaLimits, check_regex_match};

    #[test]
    fn unicode_exhaustiveness_is_over_valid_utf8_only() {
        let report = check_regex_match(
            &[RegexArm { pattern: "" }, RegexArm { pattern: ".+" }],
            false,
            RegexDfaLimits::SHIPPED,
        )
        .expect("valid patterns");
        assert!(report.exhaustive);
        assert!(report.dead_arms.is_empty());
    }

    #[test]
    fn dead_arm_and_missing_witness_use_full_string_language() {
        let report = check_regex_match(
            &[RegexArm { pattern: r".*\.gz" }, RegexArm { pattern: r".*\.tar\.gz" }],
            false,
            RegexDfaLimits::SHIPPED,
        )
        .expect("valid patterns");
        assert_eq!(report.dead_arms.len(), 1);
        assert_eq!(report.dead_arms[0].arm_index, 1);
        assert_eq!(report.dead_arms[0].witness.as_deref(), Some(".tar.gz"));
        assert_eq!(report.missing_witness.as_deref(), Some(""));
    }

    #[test]
    fn byte_dispatch_keeps_unicode_and_ascii_classes_distinct() {
        let report = check_regex_match(
            &[RegexArm { pattern: r"\w+" }, RegexArm { pattern: "é" }],
            true,
            RegexDfaLimits::SHIPPED,
        )
        .expect("valid patterns");
        for (input, expected) in [("abc", Some(0)), ("é", Some(1)), ("", None)] {
            let dfa = &report.compiled;
            let mut state = dfa.start as usize;
            for &byte in input.as_bytes() {
                let class = usize::from(dfa.classes[usize::from(byte)]);
                state = dfa.states[state].transitions[class] as usize;
            }
            assert_eq!(dfa.states[state].winning_arm, expected);
        }
    }
}
