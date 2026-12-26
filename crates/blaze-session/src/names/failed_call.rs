//! A macro call of the project's own code whose expansion FAILED (no `macro_rules!` rule took
//! its input, `compile_error!`, or a proc macro's error): an ERROR finding of the crate's names
//! record at the call, with the matcher's own reason (rules 19 and 81). Before it,
//! `blaze check` said nothing: the call was noted and counted, never shown, and a `main` it
//! did not write was silence on `check` (only `run` failed, later, with "no `main`").
//!
//! The finding is placed item-relative (rule 71) like an unresolved path (names.rs
//! [`super::UNRESOLVED`]'s message form: file, item chain, edition, then the words), so a body
//! edit elsewhere moves no byte of it and the printer turns it into `file:line` only when it
//! prints. The range is the macro's last path segment from the call's place.
//! The words are two pieces: the call (`the call of `make``) and the reason, [`blaze_expand::Failed`]'s own words through
//! blaze-scope's note ("no rule of the macro's 1 matched; the closest, rule 1 of 1, expected ..
//! and found .. (token N of the call's input)").
//!
//! A dependency's failed calls are not the project's to fix and are not listed (as with
//! unresolved paths); the crate's names record still carries every one (blaze-scope
//! names_record.rs, the failed-calls section) for a reader that looks a name up behind it.

use blaze_own::cap::VecCompat;
use blaze_scope::resolve::CrateNames;

use super::{Unresolved, find_word};

/// The rule of a macro call in the project's own code whose expansion failed. An error:
/// blaze-report's words, number 22, "macro-call-failed".
pub(crate) const FAILED_CALL: u16 = 22;

/// The findings of crate `c`'s failed and refused calls in its own files, sorted by (message,
/// range): one per call the solve stored refused, whatever refused it (its row in the names
/// record, blaze-scope names_record.rs `refused_row`, the one join of the two). A call whose
/// file or item is not found is placed at the crate (an empty file piece), never dropped.
///
/// Before 2026-11-17 only a call whose expansion RAN and failed was listed: a call refused
/// before or around its run (a proc macro's read the host could not answer, its module
/// absent, an expansion that does not read as items) said nothing, and what it would have
/// written was only "no `X` in `m`" further on (tempo: 28 "no `XApiServer`" behind
/// jsonrpsee's `#[rpc]`, whose `proc-macro-crate` read of `CARGO` was refused).
pub(super) fn findings<'n, 'b>(c: &CrateNames<'n>, bump: blaze_own::Bump<'b>) -> std::vec::Vec<Unresolved>
where
    'n: 'b,
{
    let mut own = std::vec::Vec::new();
    if !c.files.iter().any(|file| file.path.starts_with("/0/")) {
        return own;
    }
    let alloc = bump.alloc();
    let mut calls = { crate::guarded::Scratch::new(alloc) };
    calls.extend(c.expansions.iter().filter(|(_, e)| e.refused().is_some()).map(|(call, _)| *call));
    calls.sort_unstable();
    for call in calls.iter() {
        let Some(row) = blaze_scope::names_record::refused_row(c, *call, bump) else { continue };
        let (path, failed) = (row.path, row.why);
        let at = c.tables.calls.get(call).map(|src| src.loc);
        let mut message = std::vec::Vec::new();
        let mut range = (0u32, 0u32);
        let file = at.and_then(|loc| c.files.get(usize::try_from(loc.file).unwrap_or(usize::MAX)).map(|file| (loc, *file)));
        match file.and_then(|(loc, file)| Some((loc, file, crate::work::item_holding(&file.outline, loc.offset)?))) {
            Some((loc, file, item)) => {
                let text = file.text;
                let entry = item.range.of(text);
                let from = loc.offset.saturating_sub(item.range.start);
                let (word, search_from) = (path.rsplit("::").next().unwrap_or(path), from);
                range = find_word(entry, word, usize::try_from(search_from).unwrap_or(usize::MAX)).unwrap_or((from, from));
                message.extend_from_slice(file.path.trim_start_matches("/0/").as_bytes());
                message.push(0x1F);
                let chain = crate::work::item_chain(&file.outline, item, text);
                message.extend_from_slice(&super::chain_hex(chain));
            }
            None => message.push(0x1F),
        }
        message.push(0x1F);
        message.push(b'0' + c.edition.byte());
        message.push(0x1F);
        let what = match row.shape {
            blaze_surface::CallShape::FnLike => std::format!("the call of `{path}`"),
            shape => std::format!("the {} call of `{path}`", shape.name()),
        };
        message.extend_from_slice(what.as_bytes());
        message.push(0x1F);
        message.extend_from_slice(std::format!("{failed}").as_bytes());
        own.push(Unresolved { at: range, message });
    }
    // The record holds them sorted by their words (rule 25).
    own.sort_unstable_by(|a, b| (&a.message[..], a.at).cmp(&(&b.message[..], b.at)));
    own
}
