//! Stored-answer inspection used by incremental checker tests.

use blaze_drive::{Kind, Name};
use blaze_engine::pages::Kept;
use blaze_engine::{Cause, CellId};
#[cfg(not(test))]
use std::io::Write as _;
use std::path::Path;

use crate::engine_check::Opts;
use crate::sweep::Leaves;
use crate::{CliError, work};

/// The explanation of `target` from the checkout's stored answer, printed to `out`.
#[expect(clippy::too_many_arguments, reason = "the command's edge: each argument one handle of it")]
pub(crate) fn explain(
    root: &Path,
    opts: &Opts<'_>,
    target: &str,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Result<u8, CliError> {
    let place = &opts.place;
    let opened = crate::store::open_for_command(
        place.home_root(),
        place.max_store_bytes,
        root,
        place.checkout,
        err,
    )?;
    let mut store = crate::store::CommandStore::new(&opened.lent, false, opened.open_ns)?;
    let answer_root = crate::engine_answer::root_name(place.checkout);
    let mut text = String::new();
    let status = match crate::engine_answer::load_pointer(&mut store, &answer_root)? {
        None => {
            line(&mut text, format_args!("no stored answer here: run `blaze engine-check` first"));
            1
        }
        Some(Err(why)) => {
            line(&mut text, format_args!("{why}"));
            1
        }
        Some(Ok(pointer)) => match crate::engine_answer::load_answer(&mut store, pointer.root)? {
            Err(why) => {
                line(&mut text, format_args!("{why}"));
                1
            }
            // A file is outlined under its crate's edition, from the stored unit graph (plan row
            // D2): a graph that does not read is said where an edition is needed, never an
            // edition chosen in its place.
            Ok((kept, _)) => {
                let editions = crate::engine_units::stored_editions(&mut store, &kept.records)?;
                let mut names = Names {
                    root,
                    leaves: &pointer.leaves,
                    kept: &kept,
                    editions,
                    paths: hashbrown::HashMap::with_hasher(foldhash::fast::FixedState::default()),
                    next_leaf: 0,
                    outlined: hashbrown::HashSet::with_hasher(foldhash::fast::FixedState::default()),
                    chains: hashbrown::HashMap::with_hasher(foldhash::fast::FixedState::default()),
                };
                let storage = crate::engine_lines::LineStorage::new();
                walk(&mut names, target, &mut text, || {
                    crate::engine_answer::load_lines(&mut store, pointer.lines, &storage)
                })?
            }
        },
    };
    out.write_all(text.as_bytes()).map_err(CliError::Out)?;
    crate::store::Store::after_answer(&mut store, &mut blaze_drive::profile::Profile::default())?;
    drop(store);
    crate::store::after_answer_printed(opened.lent, &opened.home, false, err)?;
    Ok(status)
}

/// Appends one line to `text`.
fn line(text: &mut String, args: core::fmt::Arguments<'_>) {
    use core::fmt::Write as _;
    let _ = text.write_fmt(args);
    text.push('\n');
}

/// What names a task as a path: the leaf table's paths, the answer's rows, the checkout's files.
struct Names<'n, 'm, 'a> {
    root: &'n Path,
    leaves: &'n Leaves<'m>,
    paths: hashbrown::HashMap<Name, &'m str, foldhash::fast::FixedState>,
    next_leaf: usize,
    outlined: hashbrown::HashSet<Name, foldhash::fast::FixedState>,
    chains: hashbrown::HashMap<Name, String, foldhash::fast::FixedState>,
    kept: &'n Kept<'a>,
    /// Each member crate's edition, from the stored unit graph, or why that graph did not read.
    editions: Result<crate::engine_units::Editions, crate::engine_units::BackRefused>,
}

impl<'n, 'm> Names<'n, 'm, '_> {
    /// The edition `path` is outlined under: its crate's, from the stored unit graph. `Err`
    /// says why there is none (rule 3).
    fn edition_of(&self, path: &str) -> Result<blaze_surface::Edition, String> {
        let mut why = String::new();
        match &self.editions {
            Ok(editions) => match editions.of(path) {
                Some(edition) => return Ok(edition),
                None => line_into(
                    &mut why,
                    format_args!(
                        "`{path}` is a file of no member crate of the stored unit graph, so no edition reads it"
                    ),
                ),
            },
            Err(refused) => line_into(
                &mut why,
                format_args!("`{path}` has no edition to be read under: {refused}"),
            ),
        }
        Err(why)
    }

    /// Index the leaf table lazily. A long cause chain hashes each path at most once.
    fn path_of(&mut self, file: Name) -> Option<&'m str> {
        if let Some(&path) = self.paths.get(&file) {
            return Some(path);
        }
        while self.next_leaf < self.leaves.len() {
            let path = self.leaves.path(self.next_leaf);
            self.next_leaf += 1;
            let name = Name::file(path.as_bytes());
            self.paths.entry(name).or_insert(path);
            if name == file {
                return Some(path);
            }
        }
        None
    }

    /// Index names once per source file. The initial target lookup also needs the
    /// first body in source order matching the requested chain.
    fn index_bodies(
        &mut self,
        path: &str,
        edition: blaze_surface::Edition,
        target: Option<&str>,
    ) -> Result<Option<Name>, CliError> {
        let file = Name::file(path.as_bytes());
        if target.is_none() && self.outlined.contains(&file) {
            return Ok(None);
        }
        let mut bytes = std::vec::Vec::new();
        crate::sweep::read_checkout_file(self.root, path, &mut bytes)?;
        let text = core::str::from_utf8(bytes.as_slice())
            .map_err(|_| CliError::Text { what: "a source file is not UTF-8" })?;
        let outline = blaze_zir::file_items::outline(text, edition);
        let mut found = None;
        for item in outline.items().iter() {
            let mut chain = String::new();
            let mut at = Some(item);
            let mut names = { std::vec::Vec::new() };
            while let Some(entry) = at {
                {
                    names.push(entry.name.map_or("_", |range| entry.text(text, range)));
                }
                at = entry.parent.map(|up| outline.item(up));
            }
            for (i, name) in names.iter().rev().enumerate() {
                if i > 0 {
                    chain.push_str("::");
                }
                chain.push_str(name);
            }
            let name = work::body_name(file, &outline, item, text);
            if found.is_none() && target == Some(chain.as_str()) {
                found = Some(name);
            }
            self.chains.entry(name).or_insert(chain);
        }
        self.outlined.insert(file);
        Ok(found)
    }

    /// `name` as a path: a file's, a body's `file::item`, or its kind and subject.
    fn label(&mut self, name: Name) -> Result<String, CliError> {
        let mut shown = String::new();
        let file = self.kept.answer.rows.get(&name).map_or(name, |row| row.file);
        let path = match name.kind {
            Kind::FileItems | Kind::BodyCheck => {
                self.path_of(if name.kind == Kind::FileItems { name } else { file })
            }
            Kind::Units
            | Kind::UnitGraph
            | Kind::Fetch
            | Kind::ModuleScope
            | Kind::Group
            | Kind::Expansion
            | Kind::Signature
            | Kind::ImplBucket
            | Kind::Code
            | Kind::Test
            | Kind::CrateScope
            | Kind::MacroModule
            | Kind::Surface
            | Kind::Owners
            | Kind::Script
            | Kind::Links
            | Kind::Native
            | Kind::Given
            | Kind::Lint => None,
        };
        match (name.kind, path) {
            (Kind::FileItems, Some(path)) => {
                line_into(&mut shown, format_args!("`{path}`'s outline"))
            }
            (Kind::BodyCheck, Some(path)) => match self.edition_of(path) {
                Ok(edition) => {
                    let _target = self.index_bodies(path, edition, None)?;
                    match self.chains.get(&name) {
                        Some(chain) => line_into(
                            &mut shown,
                            format_args!(
                                "the body of `{path}::{chain}` (read as edition {edition}, its crate's in the stored unit graph)"
                            ),
                        ),
                        None => line_into(
                            &mut shown,
                            format_args!(
                                "a body in `{path}` no item of its text names today (read as edition {edition})"
                            ),
                        ),
                    }
                }
                Err(why) => line_into(&mut shown, format_args!("a body in `{path}` ({why})")),
            },
            (kind, _) => {
                line_into(&mut shown, format_args!("{} ", kind.name()));
                for byte in &name.subject.0[..4] {
                    line_into(&mut shown, format_args!("{byte:02x}"));
                }
            }
        }
        Ok(shown)
    }
}

fn line_into(text: &mut String, args: core::fmt::Arguments<'_>) {
    use core::fmt::Write as _;
    let _ = text.write_fmt(args);
}

/// The cell's words: an outline's whole record or its surface, or its first bytes.
fn cell_words(id: &CellId, into: &mut String) {
    if id.cell == crate::engine_tasks::WHOLE {
        into.push_str("whole record");
    } else if id.cell == crate::engine_tasks::SURFACE {
        into.push_str("surface (what names read of the file)");
    } else {
        into.push_str("cell ");
        for byte in &id.cell.0[..4] {
            line_into(into, format_args!("{byte:02x}"));
        }
    }
}

/// The task `target` names, then each step of why it was entered, into `text`.
fn walk<'m>(
    names: &mut Names<'_, '_, '_>,
    target: &str,
    text: &mut String,
    load_lines: impl FnOnce() -> Result<
        Result<crate::engine_lines::Last<'m>, crate::engine_answer::Unreadable>,
        CliError,
    >,
) -> Result<u8, CliError> {
    let target = target.strip_prefix("./").unwrap_or(target);
    let (path, item) = match target.split_once("::") {
        Some((path, item)) => (path, Some(item)),
        None => (target, None),
    };
    let file = Name::file(path.as_bytes());
    let start = match item {
        None => file,
        Some(item) => {
            let edition = match names.edition_of(path) {
                Ok(edition) => edition,
                Err(why) => {
                    line(text, format_args!("{why}"));
                    return Ok(1);
                }
            };
            match names.index_bodies(path, edition, Some(item))? {
                Some(body) => body,
                None => {
                    line(text, format_args!("`{path}` has no item `{item}` with a body today"));
                    return Ok(1);
                }
            }
        }
    };
    let kept = names.kept;
    let Some(row) = kept.answer.rows.get(&start) else {
        line(
            text,
            format_args!(
                "{} is no task of the stored answer (request {})",
                names.label(start)?,
                kept.answer.serial.0
            ),
        );
        return Ok(1);
    };
    // A refused body that stands on its reads (FR1): its stored refusal, and the first read
    // whose move would enter it again. A failed body whose refusal is not stored is an error.
    if start.kind == Kind::BodyCheck
        && !kept.answer.owed_tasks.contains_key(&start)
        && row.reads.iter().all(|(id, saw)| kept.answer.cell(id) == *saw)
    {
        let refusal = load_lines()?.and_then(|lines| {
            lines.body_refusal(start).map_err(crate::engine_answer::Unreadable::Lines)
        });
        match refusal {
            Ok(Some(cause)) => {
                let mut trigger = String::new();
                if let Some((id, _)) = row.reads.first() {
                    line_into(&mut trigger, format_args!("{}'s ", names.label(id.of)?));
                    cell_words(id, &mut trigger);
                } else {
                    trigger.push_str("its own key");
                }
                line(
                    text,
                    format_args!(
                        "stands refused: {cause}; reads {}; would be entered if {trigger} moved",
                        row.reads.len()
                    ),
                );
            }
            Ok(None) if row.failed => {
                line(
                    text,
                    format_args!(
                        "{}: the failed body's stored refusal is missing",
                        names.label(start)?
                    ),
                );
                return Ok(1);
            }
            Ok(None) => {}
            Err(why) => {
                line(text, format_args!("{why}"));
                return Ok(1);
            }
        }
    }
    // One step a task, each task once: the chain ends at the edit, or at a task seen already.
    let mut at = start;
    let mut seen = hashbrown::HashSet::with_hasher(foldhash::fast::FixedState::default());
    loop {
        let label = names.label(at)?;
        let Some(&(request, cause)) = kept.causes.get(&at) else {
            line(
                text,
                format_args!(
                    "{label}: never entered by a request this answer holds; it stands from the first"
                ),
            );
            break;
        };
        let latest = if request == kept.answer.serial { " (the last request)" } else { "" };
        let n = request.0;
        match cause {
            Cause::New => line(
                text,
                format_args!("{label}: entered in request {n}{latest}: new (no row of it before)"),
            ),
            Cause::KeyMoved => line(
                text,
                format_args!(
                    "{label}: entered in request {n}{latest}: its key moved (its own text, or its tool)"
                ),
            ),
            Cause::Owed => line(
                text,
                format_args!(
                    "{label}: entered in request {n}{latest}: owed by an earlier request that did not run it"
                ),
            ),
            Cause::Inline => line(
                text,
                format_args!(
                    "{label}: entered in request {n}{latest}: made inline by another task"
                ),
            ),
            Cause::ReadMoved { read, was, now } => {
                let mut cell = String::new();
                cell_words(&read, &mut cell);
                let definer = names.label(read.of)?;
                line(
                    text,
                    format_args!(
                        "{label}: entered in request {n}{latest}: a read moved: {definer}'s {cell} ({was:x} to {now:x})"
                    ),
                );
            }
        }
        seen.insert(at);
        match cause {
            Cause::ReadMoved { read, .. } if !seen.contains(&read.of) => at = read.of,
            Cause::ReadMoved { .. }
            | Cause::New
            | Cause::KeyMoved
            | Cause::Owed
            | Cause::Inline => break,
        }
    }
    Ok(0)
}

/// The checkout's stored answer handed to `with`, opened as [`explain`] opens it (`None`: none
/// stored, or one that does not read): what a command-level test asks of the rows' read lists
/// and definitions (engine_check_tests.rs `names_reads_of_bodies`). Nothing is written.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "the test's edge: each argument one specific capability or handle"
)]
pub(crate) fn with_kept<R>(
    root: &Path,
    opts: &Opts<'_>,
    err: &mut dyn std::io::Write,
    with: impl FnOnce(&Kept<'_>) -> R,
) -> Result<Option<R>, CliError> {
    let place = &opts.place;
    let opened = crate::store::open_for_command(
        place.home_root(),
        place.max_store_bytes,
        root,
        place.checkout,
        err,
    )?;
    let mut store = crate::store::CommandStore::new(&opened.lent, false, opened.open_ns)?;
    let answer_root = crate::engine_answer::root_name(place.checkout);
    let got = match crate::engine_answer::load_pointer(&mut store, &answer_root)? {
        Some(Ok(pointer)) => match crate::engine_answer::load_answer(&mut store, pointer.root)? {
            Ok((kept, _)) => Some(with(&kept)),
            Err(_) => None,
        },
        Some(Err(_)) | None => None,
    };
    crate::store::Store::after_answer(&mut store, &mut blaze_drive::profile::Profile::default())?;
    drop(store);
    crate::store::after_answer_printed(opened.lent, &opened.home, false, err)?;
    Ok(got)
}
