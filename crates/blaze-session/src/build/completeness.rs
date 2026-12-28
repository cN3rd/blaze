//! Coverage independent of call prediction, for JIT programs and export targets.

use blaze_ladder::front2::program::lazy::SharedLazyFront;
use blaze_ladder::front2::program::lazy::shared::{SingleflightClaim, TYPED_SINGLEFLIGHT_WAIT};
use blaze_ladder::front2::program::lazy::typed::is_local;
use blaze_ladder::front2::project::{BodyRef, ProjectWorld, Refused};
use blaze_ladder::front2::project_records::{Listing, list_crate_with};
use blaze_ladder::front2::source::NamesSource;
use blaze_ladder::run::make_one::NamesRecords;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use crate::CliError;
use crate::engine_start::StartError;
use crate::run_ids::{Checked, NotRunnable, ReadableRunIds, Runnable};
use crate::{
    body_types::TreesSeen,
    job_texts::Procs,
    run_names::{RunCrates, names_in},
};

use super::error::ErrorText;

#[derive(Default)]
pub(super) struct JitAuditReport {
    runnable: usize,
}

impl JitAuditReport {
    fn require(
        &mut self,
        item: blaze_typeck::ItemKey,
        checked: Result<Checked, NotRunnable>,
        proof: impl FnOnce() -> Result<Runnable, NotRunnable>,
    ) -> Result<(), NotRunnable> {
        // Even a coarse dependency proof cannot substitute for a workspace row.
        checked?.runs(item)?;
        proof()?;
        self.runnable += 1;
        Ok(())
    }
}

/// Enumerate functions from the program's names, independently of the RunIds
/// table. Iterating the table itself would make a missing row invisible.
/// Require a workspace check and the parent's proof for each listed function.
pub(super) fn audit_jit_runnability(
    names: NamesRecords<'_>,
    found: &crate::run_names::Found<'_>,
    ids: ReadableRunIds<'_>,
    alloc: std::alloc::Global,
) -> Result<JitAuditReport, CliError> {
    let mut report = JitAuditReport::default();
    let program = found.program().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
    let records = names.records;
    for (krate, unit) in program.closure_in(alloc).iter().enumerate() {
        if !unit.member || unit.toolchain {
            continue;
        }
        // Listing::Fns excludes declarations without a body, including
        // required trait methods, just as the whole-program walk does.
        let listed = list_crate_with(records, krate, Listing::Fns, alloc);
        for entry in listed.iter() {
            crate::check_cancelled()?;
            let Some(key) = crate::body_types::covered::body_key(records, entry.body) else {
                let shown = std::fmt::format(core::format_args!("JIT audit cannot resolve listed body {:?}", entry.body));
                return Err(CliError::Start(StartError::BodyIds { shown: shown.as_str().into() }));
            };
            let item = blaze_ladder::front2::keys::checker_of(key);
            let checked = ids.checked(item).ok_or_else(|| NotRunnable::NoRow(ids.no_row(item)));
            if let Err(why) = report.require(item, checked, || ids.runnable(item)) {
                let (owner, name) = match entry.body {
                    BodyRef::Free(key) => (key, records.name_of(key).unwrap_or("<unnamed>")),
                    BodyRef::Member { container, name, .. } => (container, name),
                };
                let module =
                    records.home_of(owner).and_then(|home| records.module_path(home)).unwrap_or("");
                let shown = std::fmt::format(core::format_args!(
                        "JIT audit after {} runnable bodies: fn `{}::{}` ({:#x}): {why}",
                        report.runnable,
                        module,
                        name,
                        item.0,
                    ));
                return Err(CliError::Start(StartError::BodyIds { shown: shown.as_str().into() }));
            }
        }
        if let Some(why) = records.errors().first() {
            let shown = std::fmt::format(core::format_args!("JIT audit could not list workspace functions: {why}"));
            return Err(CliError::Start(StartError::BodyIds { shown: shown.as_str().into() }));
        }
    }
    Ok(report)
}

#[cfg(test)]
mod jit_tests {
    use super::JitAuditReport;
    use crate::run_ids::{Checked, Missing, NotRunnable, RunIds};
    use blaze_typeck::ItemKey;

    #[test]
    fn listed_body_without_a_row_stops_the_audit() {
        let mut report = JitAuditReport::default();
        let ids = RunIds::empty_for_tests();
        let item = ItemKey(1);
        let absent = NotRunnable::NoRow(ids.no_row(item));
        assert_eq!(
            report.require(item, ids.checked(item).ok_or(absent), || Checked::Clean.runs(item)),
            Err(absent)
        );
        assert_eq!(report.runnable, 0);
    }

    #[test]
    fn a_deferred_check_cannot_count_as_runnable() {
        let mut report = JitAuditReport::default();
        let proof = || Checked::Clean.runs(ItemKey(1));
        assert_eq!(report.require(ItemKey(1), Ok(Checked::Clean), proof), Ok(()));
        let deferred = Checked::Absent(Missing::NoRecord);
        assert_eq!(
            report.require(ItemKey(1), Ok(deferred), proof),
            Err(NotRunnable::Checked(deferred))
        );
        assert_eq!(report.runnable, 1);
    }
}

#[derive(Default)]
pub(super) struct Stats {
    pub(crate) target_bodies_total: usize,
    pub(crate) claimed_and_typed: usize,
    pub(crate) reused: usize,
    pub(crate) timed_out: usize,
    pub(crate) errors: usize,
}

pub(super) struct Drain<'a> {
    pub(crate) root: &'a Path,
    pub(crate) crates: RunCrates<'a>,
    pub(crate) package: &'a str,
    pub(crate) shared: &'a SharedLazyFront,
    pub impl_shelf: Option<&'a dyn blaze_ladder::front2::buckets::ShelfSource>,
    pub(crate) err: &'a mut (dyn std::io::Write + Send),
}

struct Claim<'a> {
    shared: &'a SharedLazyFront,
    key: blaze_typeck::ItemKey,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.shared.abandon_typed_claim(self.key);
    }
}

impl<'a> Drain<'a> {
    pub(super) fn run<'c>(&'c mut self, procs: Procs<'c>) -> Result<Stats, ErrorText>
    where
        'a: 'c,
    {
        let alloc = std::alloc::Global;
        let seen = TreesSeen::default();
        let names_storage = crate::run_names::NamesStorage::default();
        let names = match names_in(self.root, self.crates, procs, &seen, self.impl_shelf, &names_storage) {
            Ok(names) => names,
            Err(why) => {
                return Err(ErrorText(format!("opening names: {why}")));
            }
        };
        let target_crates = {
            let mut targets = std::vec::Vec::new();
            targets.extend(self.crates.package_crates(self.package));
            targets
        };
        let stats = drain_records(
            names.records,
            names.lang_crates,
            names.body_sources,
            names.frame,
            target_crates.as_slice(),
            self.shared,
            self.err,
            alloc,
        )?;
        let errors = names.records.errors();
        if !errors.is_empty() {
            let mut shown = String::from("reading the target's body sources:");
            for error in errors.iter() {
                write!(shown, "\n  {error}").expect("writing to String");
            }
            return Err(ErrorText(shown));
        }
        Ok(stats)
    }
}

fn drain_records<'n>(
    records: &'n blaze_ladder::front2::source::Records<'n>,
    lang_crates: &[usize],
    body_sources: Option<&'n dyn blaze_ladder::front2::body_host::BodySources>,
    local_sources: &'n blaze_ladder::front2::locals::LocalSources,
    target_crates: &[usize],
    shared: &SharedLazyFront,
    err: &mut dyn std::io::Write,
    alloc: std::alloc::Global,
) -> Result<Stats, ErrorText> {
    let mut stats = Stats::default();
    let mut world = match ProjectWorld::from_records(records, local_sources, lang_crates, alloc) {
        Ok(world) => world,
        Err(why) => {
            return Err(ErrorText(format!("opening the body world: {why}")));
        }
    };
    if let Some(sources) = body_sources {
        world.set_body_sources(sources);
    }
    for &krate in target_crates {
        let roots = list_crate_with(records, krate, Listing::FnsAndInitializers, alloc);
        for root in roots.iter() {
            if let Err(why) = crate::check_cancelled() {
                return Err(ErrorText(why.to_string()));
            }
            let reached = world.each_from(core::slice::from_ref(root), alloc, |world, body| {
                check_one_body(world, body, shared, alloc, &mut stats)
            });
            for one in reached.iter() {
                let (types, borrows) = one.got.as_ref().map_err(|(key, why)| {
                    ErrorText::format(
                        format_args!("decoding shared typed body {key:?}: {why}"),
                        alloc,
                    )
                })?;
                report_verdicts(err, one.listed, types, borrows, &mut stats)?;
            }
        }
    }
    Ok(stats)
}

fn check_one_body<'n>(
    world: &mut ProjectWorld<'n, &'n blaze_ladder::front2::source::Records<'n>>,
    body: blaze_ladder::front2::project::BodyRef<'n>,
    shared: &SharedLazyFront,
    alloc: std::alloc::Global,
    stats: &mut Stats,
) -> Result<
    (
        blaze_ladder::front2::project::BodyVerdict,
        blaze_ladder::front2::borrows::BorrowVerdict,
    ),
    (blaze_typeck::ItemKey, blaze_typeck::checked_record::CheckedRecordError),
> {
    let key = world.body_key(body).filter(|&key| !is_local(key));
    let mut claim = None;
    if let Some(key) = key {
        match shared.claim_or_wait_typed(key, TYPED_SINGLEFLIGHT_WAIT) {
            SingleflightClaim::Hit(bytes) | SingleflightClaim::WaitedHit(bytes) => {
                let checked = blaze_typeck::checked_record::decode(bytes.as_slice())
                    .map_err(|why| (key, why))?;
                // A valid record can still require fresh type-driven lowering.
                if let Some(pair) = world.check_borrows_from_checked(body, &checked, alloc) {
                    stats.reused += 1;
                    return Ok(pair);
                }
            }
            SingleflightClaim::Claimed => {
                claim = Some(Claim { shared, key });
            }
            SingleflightClaim::TimedOut => stats.timed_out += 1,
        }
    }
    let pair = world.check_borrows(body, alloc);
    if let Some(claim) = claim {
        if pair.0.is_clean() && pair.0.undecided.is_empty() && pair.1.is_clean() {
            if let Some(Ok(bytes)) = &pair.0.typed {
                stats.claimed_and_typed += 1;
                // A concurrent publisher may already have inserted this body.
                let _first = shared.put_typed_bytes(claim.key, bytes.as_slice());
            }
        }
    }
    Ok(pair)
}

fn emit_line(
    err: &mut dyn std::io::Write,
    message: impl std::fmt::Display,
) -> Result<(), ErrorText> {
    writeln!(err, "{message}").map_err(|why| ErrorText(why.to_string()))
}

fn report_verdicts<'n>(
    err: &mut dyn std::io::Write,
    listed: blaze_ladder::front2::project_records::Listed<'n>,
    types: &blaze_ladder::front2::project::BodyVerdict,
    borrows: &blaze_ladder::front2::borrows::BorrowVerdict,
    stats: &mut Stats,
) -> Result<(), ErrorText> {
    // The initializer listing also contains declarations such as required trait
    // constants. Lowering identifies those by their explicit NoBody result.
    if matches!(types.refused, Some(Refused::NoBody)) {
        return Ok(());
    }
    stats.target_bodies_total += 1;
    if types.is_clean() && types.undecided.is_empty() && borrows.is_clean() {
        return Ok(());
    }
    stats.errors += 1;
    let mut heading = String::from("error: target completeness check failed for ");
    match listed.body {
        BodyRef::Free(key) => write!(heading, "{key}"),
        BodyRef::Member { container, name, .. } => write!(heading, "{container}::{name}"),
    }
    .expect("writing to String");
    if let Some(at) = listed.at {
        write!(heading, " at file {}, byte {}", at.file, at.start).expect("writing to String");
    }
    emit_line(err, heading)?;
    for diag in types.diagnostics.iter() {
        emit_line(
            err,
            format_args!("  {} at {}..{} {}", diag.code, diag.start, diag.end, diag.text.as_str()),
        )?;
    }
    for diag in types.undecided.iter() {
        emit_line(
            err,
            format_args!("  {} at {}..{} {}", diag.cause, diag.start, diag.end, diag.text.as_str()),
        )?;
    }
    for diag in borrows.findings.iter() {
        emit_line(
            err,
            format_args!("  {} at {}..{} {}", diag.code, diag.start, diag.end, diag.text),
        )?;
    }
    if let Some(why) = &types.refused {
        emit_line(
            err,
            format_args!("  type check refused: {}", why.text()),
        )?;
    }
    for gap in types.gaps.iter() {
        emit_line(
            err,
            format_args!("  type check gap: {gap}"),
        )?;
    }
    if let Some(why) = &borrows.refused {
        emit_line(
            err,
            format_args!("  borrow check refused: {why}"),
        )?;
    }
    Ok(())
}
