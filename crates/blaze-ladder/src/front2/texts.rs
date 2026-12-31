//! The front end's one text table: every text an item of the program is read from (each
//! crate's files, each expansion the names library made), one row each, the user's files
//! first in the caller's order so a refusal's file index is the index the rungs already quote.
//! A row lends the library's text and outline; nothing is copied.
//!
//! The user's crate root is the caller's file as written (D104: nothing is appended; its
//! `fn main` is `std::main`'s input), so every position the caller's file has is the same in it.
//!
//! The table owns its rows and the index, lending the source text held by the resolver.

use blaze_ids::id::ItemKey as LibKey;
use blaze_scope::resolve::{At, Names};
use blaze_zir::file_items::Outline;

use crate::refusal::SourceFile;

/// One text.
#[derive(Clone, Copy)]
pub(crate) struct Row<'n> {
    pub(crate) krate: usize,
    pub(crate) at: At,
    /// The path a refusal prints.
    pub(crate) shown: &'n str,
    pub(crate) text: &'n str,
    pub(crate) outline: &'n Outline,
}

/// Why the table could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TextsError {
    /// A file of the caller's that the names library did not read as a file of the program's
    /// crate (a file no `mod` reaches is not read: the rungs give only reached files).
    NotRead { path: std::string::String },
    /// A file or text index would exceed the table's u32 representation.
    TooManyRows,
}

impl core::fmt::Display for TextsError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            TextsError::TooManyRows => {
                f.write_str("too many source texts for the front end's u32 file indices")
            }
            TextsError::NotRead { path } => write!(
                f,
                "the program's file `{path}` was not read by the names library: no `mod` reaches it"
            ),
        }
    }
}

/// A `(crate, At)` as an ordered key of the index: a file by its index, an expansion by its
/// call's key (`At` itself has no order).
type AtKey = (usize, Option<LibKey>, u32);

fn at_key(krate: usize, at: At) -> AtKey {
    match at {
        At::File(i) => (krate, None, i),
        At::Expansion(call) => (krate, Some(call), 0),
    }
}

/// Every text, by index; and the index of each `(crate, At)`, sorted by [`AtKey`].
pub struct Texts<'n> {
    pub(crate) rows: Vec<Row<'n>>,
}

/// A path with its leading `/` and `./` taken off, as the caller and the library each write
/// a package-relative path.
fn plain(p: &str) -> &str {
    let p = p.strip_prefix("./").unwrap_or(p);
    p.strip_prefix('/').unwrap_or(p)
}

impl<'n> Texts<'n> {
    /// A table with no row: what `Front2::from_records` starts with. A row holds its text's
    /// outline, which no crate record holds (the file's own `FileItems` record does): filling
    /// this on demand over records is owed with that record's reader.
    pub(crate) fn empty() -> Texts<'n> {
        Texts { rows: Vec::new() }
    }

    /// The table: `user` (the program's files, as the caller gave them) first, then every other
    /// file and expansion of every crate in crate order.
    pub(crate) fn new(
        names: &'n Names<'n>,
        user: &[SourceFile<'_>],
    ) -> Result<Texts<'n>, TextsError> {
        let mut rows = Vec::new();
        rows.resize(user.len(), None);
        let mut rest = Vec::new();
        for (krate, c) in names.crates().iter().enumerate() {
            for (i, f) in c.files.iter().enumerate() {
                let row = Row {
                    krate,
                    at: At::File(u32::try_from(i).map_err(|_| TextsError::TooManyRows)?),
                    shown: f.shown,
                    text: f.text,
                    outline: &f.outline,
                };
                let slot = if krate == 0 {
                    user.iter().zip(rows.iter_mut()).find(|(u, _)| plain(u.path) == plain(f.shown))
                } else {
                    None
                };
                match slot {
                    Some((_, s)) => *s = Some(row),
                    None => rest.push(row),
                }
            }
            // Expansions in key order: the table is a function of the names, not of map order.
            // The keys are a map's, so unique: the unstable sort gives the one order.
            let mut calls = Vec::new();
            calls.extend(c.expansions.iter().filter_map(|(k, e)| e.made.map(|m| (*k, m))));
            calls.sort_unstable_by_key(|(k, _)| *k);
            for &(call, made) in calls.iter() {
                rest.push(Row {
                    krate,
                    at: At::Expansion(call),
                    shown: c.name,
                    text: made.text,
                    outline: &made.outline,
                });
            }
        }
        let len = rows.len().checked_add(rest.len()).ok_or(TextsError::TooManyRows)?;
        let count = u32::try_from(len).map_err(|_| TextsError::TooManyRows)?;
        let mut out = Vec::with_capacity(len);
        for (file, r) in user.iter().zip(rows.iter().copied()) {
            out.push(r.ok_or_else(|| TextsError::NotRead { path: file.path.into() })?);
        }
        out.extend_from_slice(&rest);
        // Each `(crate, At)` is one text of the library, so the keys are unique.
        let mut by_at: Vec<_> =
            (0..count).zip(&out).map(|(i, r)| (at_key(r.krate, r.at), i)).collect();
        by_at.sort_unstable_by_key(|(k, _)| *k);
        Ok(Texts { rows: out })
    }

    #[cfg(test)]
    pub(crate) fn row(&self, i: u32) -> Option<&Row<'n>> {
        usize::try_from(i).ok().and_then(|idx| self.rows.get(idx))
    }

    #[cfg(test)]
    /// The rows as the refusal printer's files.
    pub(crate) fn files(&self) -> Vec<SourceFile<'n>> {
        let mut out = Vec::with_capacity(self.rows.len());
        out.extend(self.rows.iter().map(|r| SourceFile { path: r.shown, text: r.text }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::Texts;

    #[test]
    fn absent_text_is_not_a_file() {
        let texts = Texts::empty();
        assert!(texts.row(0).is_none());
        assert!(texts.row(u32::MAX).is_none());
        assert!(texts.files().is_empty());
    }
}
