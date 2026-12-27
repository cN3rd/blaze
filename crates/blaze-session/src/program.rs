//! `blaze run`'s program, after its check: the package's source files read from the checkout and
//! handed to the program's own process (own_process.rs `run_own`; run.md "Every program runs
//! in the child"), whose functions run_parent.rs's `CommandFront` makes from records as they
//! are reached. A reached function this build cannot make is a stub: the program runs, and
//! stops by name only if it calls one. Which process the program runs in is decided first,
//! before anything is built (`blaze_ladder::run::entry_start`, the program's start as the
//! launcher's form); the program is never built or run in this process.

use blaze_ladder::run::OverflowChecks;
use blaze_manifest::layout::panic;
use blaze_manifest::layout::profile::{self, BuiltinProfile};
use blaze_manifest::layout::ManifestId;
use blaze_mem::Frame;
use std::path::Path;

use crate::CliError;

/// What `blaze run` hands the program: the specific capabilities the launcher uses (`fs`, `env`,
/// `host`, `clock`, `out`, `err`), which program (`-p`, `--bin`: run_package.rs), whether `--open`
/// asked to open the Explore web page, and the words after `--`.
pub struct Launch<'a> {
    pub select: crate::run_package::Select<'a>,
    pub open: blaze_run::viewer::OpenExplore,
    pub live: bool,
    pub pgo_profile: Option<&'a str>,
    pub args: &'a [&'a str],
    pub grants_wire: Option<&'a str>,
}

pub(crate) fn encode_launch_grants_wire_parts(
    grants_specs: &[&str],
    raw_grants: &[&str],
    alloc: blaze_own::Alloc<'_>,
) -> Result<Option<blaze_own::cap::String>, crate::grant_spec::GrantSpecError> {
    if grants_specs.is_empty() && raw_grants.is_empty() {
        return Ok(None);
    }
    let mut spec = crate::grant_spec::GrantSpec::new_in(alloc);
    for raw in grants_specs {
        let loaded = crate::grant_spec::load_grants_spec(raw, alloc)?;
        spec.try_merge(&loaded)?;
    }
    for raw in raw_grants {
        spec.parse_shorthand(raw)?;
    }
    spec.encode_wire(alloc).map(Some)
}

#[cfg(test)]
mod tests {
    #[test]
    fn encode_grants_wire_encodes_capabilities() {
        let alloc = blaze_own::testing::heap().alloc();
        assert_eq!(super::encode_launch_grants_wire_parts(&[], &[], alloc).unwrap(), None);
        let cap = super::encode_launch_grants_wire_parts(&[], &["fs=ro:.", "net=example.com:443"], alloc)
            .unwrap().expect("capability wire");
        assert_eq!(cap.as_str(), "1:fs-read=.,net=example.com:443");
        let combined = super::encode_launch_grants_wire_parts(
            &[r#"{"fs":{"ro":["."]},"env":["PATH"]}"#], &["time"], alloc,
        ).unwrap().expect("merged capability wire");
        assert_eq!(combined.as_str(), "1:fs-read=.,env=PATH,time");
    }
}

/// Runs the package at `root`: the status `main` ended with, in its own process.
///
/// Its files are the root package's `src/` folder, listed: the program starts beside its check
/// (`Gate::Beside`), before the walk has opened a file, so the walk's rows are
/// not there yet on a first run. Only `src/` is listed, never the checkout: a `target/` of a
/// million entries beside it costs nothing (it filled the command's frame when the whole
/// checkout was listed). Owed (drive.md): the runner walks forward from the
/// program's root (run_package.rs `Program::root`) through a loader, so a file no `mod` reaches
/// is never read.
///
/// `picked` is the program `request` picked once (run_package.rs `pick`, main.rs): never picked
/// again here, so the manifests are read once a command (rule 77).
///
/// `units` is the key `Effect::StartProgram` carried: the units' record that names the entry,
/// taken here so the runner never reads it back from the request (today's straight line does
/// not read it). `native` is what the start is sent of the program's native image
/// (engine_native.rs [`crate::engine_native::NativeSend`]): `Some` exactly when the image holds
/// native code, and then the child loads it before `main` (blaze-launch wire/run.rs
/// `Down::Native`); a program whose image holds C never starts without it.
///
/// `producer` is the code builder's identity from the command's producer table (D105): the
/// record walk's code keys hold it.
/// Domain separator for persisted `BZTV` verified-entry cache pointers on `blaze run`.
const RUN_VERIFIED_DOMAIN: &str = "blaze run verified cache 1";

/// Builds the `dev`-profile code [`blaze_ladder::code_records::Builder`] for `picked` on this host.
pub(crate) fn run_builder(
    root: &Path,
    edition: &str,
    producer: blaze_ids::producer::ProducerId<blaze_ids::producer::CodeBuilder>,
    heap: &'static blaze_own::Heap,
    frame: &Frame,
) -> Result<blaze_ladder::code_records::Builder, CliError> {
    let overflow = dev_overflow(root, frame)?;
    let panic = dev_panic(root, frame)?;
    let parent = move |why| CliError::OwnProcess(blaze_own::Box::new_in(crate::own_process::OwnError::Parent(why), heap.alloc()));
    let isa = crate::run_parent::isa().map_err(parent)?;
    crate::run_parent::builder_for(edition, overflow, panic, producer, isa).map_err(parent)
}

#[expect(unused_variables, reason = "`units` waits for the image path that loads the program from its records")]
#[expect(clippy::too_many_arguments, reason = "the run's edge: each argument one handle or fact of it")]
pub(crate) fn run<'h>(
    root: &'h Path,
    launch: &Launch<'_>,
    picked: &crate::run_package::Program<'_>,
    program_unit: blaze_id::CrateItemKey,
    units: blaze_drive::Key,
    native: Option<crate::engine_native::NativeSend<'_>>,
    builder: blaze_ladder::code_records::Builder,
    closed_crates_digest: [u8; 32],
    // The command's one store: a Rust program's code entries are found and kept there (own_process.rs).
    lent: &crate::store::CommandLent,
    // The request's certificate and the start list's name (start_list.rs): own_process.rs reads
    // and writes the list under them.
    today: crate::start_list::Today,
    // Canonical witness-specialization-aware `(CodeBuilder, ListName)` pair (Rule 30, Rule 54).
    pgo_keys: &crate::pgo_store::PgoKeyBundle,
    // Optional overrides (`blaze jit-exec` launcher/arg0/store_home + PGO pointer key).
    overrides: crate::own_process::OwnOverrides<'_>,
    // The names records the roots and the maker read, opened on the first need of them, and
    // the body ids (run_ids.rs) made on the first function stepped: main.rs's, each called at
    // most once (run_parent.rs `CommandFront`).
    names: &mut dyn FnMut() -> Result<(blaze_ladder::run::make_one::NamesRecords<'h>, crate::run_names::RunCrates<'h>), crate::run_parent::ParentError>,
    ids: &mut dyn FnMut() -> Result<crate::run_ids::ReadableRunIds<'h>, crate::run_parent::ParentError>,
    // What the run reads each body's checked columns from, besides the ids: the check's typed
    // records, by kind (engine_body_record.rs `TypedFrom`, run_parent.rs `RunMaker`).
    typed: crate::engine_body_record::TypedFrom<'h>,
    // Proc-macro runner maker relayed to parallel Tier-0 / Tier-1 workers so proc-macro bodies
    // compile on worker threads with zero serial fallback (Rule 3).
    procs: crate::job_texts::Procs<'_>,
    // Check's standing frozen `BZFZ` dependency head store (zero dep re-lowering on lazy JIT).
    backing_heads: Option<blaze_ladder::front2::program::lazy::BackingHeadsHandle>,
    // Paged pre-built impl tables over check's stored `CrateImpls` rows.
    impl_shelf: Option<&'h dyn blaze_ladder::front2::buckets::ShelfSource>,
    // The run's closing count, for the profile (own_process.rs `run_own`).
    counted: &mut Option<crate::run_parent::RunTally>,
    // Bounded top-N per-function compilation stats for `blaze run --stats`.
    top_compile: &mut Option<crate::compile_stats::CompileTopStats>,
    // The sink the run's events go to: main.rs's progress renderer on a
    // terminal, else `Unwatched`.
    watch: &dyn blaze_cli_core::status::Watch,
    heap: &'static blaze_own::Heap,
    frame: &Frame,
) -> Result<u8, CliError> {
    let run_verified_id = blaze_ids::ContentId::of(RUN_VERIFIED_DOMAIN, &pgo_keys.start_list().id().0);
    let mut verified = crate::test_cache::VerifiedCache::new(heap.alloc());
    if let Err(why) = verified.load_split(lent, run_verified_id, *today.certificate.bytes(), closed_crates_digest) {
        return Err(CliError::OwnProcess(blaze_own::Box::new_in(
            crate::own_process::OwnError::Parent(crate::run_parent::ParentError::VerifiedCache(why)),
            heap.alloc(),
        )));
    }
    // EVERY program runs in its own process under the lazy parent (own_process.rs, D103, D124;
    // run.md "Every program runs in the child"), and nothing of it is built here: its start
    // (the roots: a C `main`, the shim of a Rust program with std, or `main` called directly)
    // is read from the names records only when today's start list does
    // not give it, and each function is found or made at its first call. Its status is the
    // program's, unchanged; a failure of the parent's own is `CliError::OwnProcess`, which
    // `run` ends with `NOT_RUN` (main.rs).
    let roots = blaze_own::Erased::new(frame);
    // The Rust fns the program's C calls are roots of its walk (run_parent.rs `CommandFront`).
    let exports = native.map_or(&[][..], |send| send.items);
    // The make watch's clock starts here, at the command's edge (rule 75).
    let make_watch = crate::run_parent::command_make_watch();
    let snapshot = crate::store::StoreSnapshot::from_lent_lazy(lent).map_err(crate::store::plain_place::PlaceError::Snapshot)?;
    let backing_poly_code = crate::engine_seeds::StandingPolyCodeBacking::handle(snapshot, heap.shared());
    let mut front_builder = builder;
    front_builder.producer = pgo_keys.producer();
    let front = crate::run_parent::CommandFront::new(root, names, ids, typed, front_builder, heap, roots.handle(), watch, exports, make_watch, Some(verified), backing_heads, Some(backing_poly_code), impl_shelf);
    crate::own_process::run_own(
        launch,
        picked,
        program_unit,
        builder,
        front,
        procs,
        native,
        lent,
        today,
        pgo_keys,
        overrides,
        run_verified_id,
        closed_crates_digest,
        counted,
        top_compile,
        heap,
        frame,
    )
    .map_err(move |error| CliError::OwnProcess(blaze_own::Box::new_in(error, heap.alloc())))
}

/// The exit status of `blaze run` and `blaze test` for every failure before the program starts
/// (the manifest, a finding, the build, the start; main.rs `main` and `close`), and when blaze
/// stopped it at a function that is not built ([`CliError::Ran`]): the tool's own failure (D86,
/// the ladder's L6), as `env`, `timeout` and `xargs` say it. The program's own status passes
/// through unchanged, and 101 stays a Rust program's panic.
pub(crate) const NOT_RUN: u8 = 125;

/// The `dev` profile's `overflow-checks` (decision D101), which `blaze run` builds the program
/// with and `blaze check` finds what that build refuses with: on, unless the workspace root's
/// manifest (`Cargo.toml` at `root`, the checkout's root, where the layout reads the workspace
/// from; a member's own `[profile]` is not read, as cargo reads only the root's) says otherwise
/// under `[profile.dev]` (blaze-manifest `layout::profile`).
pub fn dev_overflow(root: &Path, frame: &Frame) -> Result<OverflowChecks, CliError> {
    profile_overflow(root, BuiltinProfile::Dev, frame)
}

/// The `release` profile's `overflow-checks` (decision D101), which `blaze export` builds the
/// program with: off, unless the workspace root's manifest explicitly enables it under
/// `[profile.release]`.
pub fn release_overflow(root: &Path, frame: &Frame) -> Result<OverflowChecks, CliError> {
    profile_overflow(root, BuiltinProfile::Release, frame)
}

fn profile_overflow(root: &Path, which: BuiltinProfile, frame: &Frame) -> Result<OverflowChecks, CliError> {
    let refused = |why: &dyn core::fmt::Display| CliError::Program(crate::ManifestRefused::of(why, frame));
    let root_manifest = crate::units::active_root_manifest(frame);
    let mut bytes = std::vec::Vec::new();
    crate::sweep::read_checkout_file(root, root_manifest, &mut bytes)?;
    let text = core::str::from_utf8(bytes.as_slice())
        .map_err(|why| refused(&format_args!("the root manifest {root_manifest} is not UTF-8: {why}")))?;
    let erased = blaze_own::Erased::new(frame);
    let on = profile::overflow_checks(text, ManifestId(0), root_manifest, which, erased.handle()).map_err(|e| refused(&e))?;
    Ok(if on { OverflowChecks::On } else { OverflowChecks::Off })
}

/// The `dev` profile's `panic` (UNWIND.md 3.1), the program's profile fact, from which every
/// unit's strategy is derived (blaze-world `panic::unit_panic`): `unwind` unless the workspace
/// root's manifest says `[profile.dev] panic = "abort"` (Rust's rule: no `panic` key unwinds;
/// blaze-manifest `layout::panic`, which refuses any other value naming the manifest, the
/// profile and the value). Not read for a test build (blaze-world `panic::TEST_PROFILE`).
pub fn dev_profile_panic(root: &Path, frame: &Frame) -> Result<panic::ProfilePanic, CliError> {
    profile_panic(root, BuiltinProfile::Dev, frame)
}

/// The `release` profile's `panic` (UNWIND.md 3.1), which `blaze export` reads from
/// `[profile.release]` in the workspace root's manifest (`unwind` unless `panic = "abort"`).
pub fn release_profile_panic(root: &Path, frame: &Frame) -> Result<panic::ProfilePanic, CliError> {
    profile_panic(root, BuiltinProfile::Release, frame)
}

fn profile_panic(root: &Path, which: BuiltinProfile, frame: &Frame) -> Result<panic::ProfilePanic, CliError> {
    let refused = |why: &dyn core::fmt::Display| CliError::Program(crate::ManifestRefused::of(why, frame));
    let root_manifest = crate::units::active_root_manifest(frame);
    let mut bytes = std::vec::Vec::new();
    crate::sweep::read_checkout_file(root, root_manifest, &mut bytes)?;
    let text = core::str::from_utf8(bytes.as_slice())
        .map_err(|why| refused(&format_args!("the root manifest {root_manifest} is not UTF-8: {why}")))?;
    let erased = blaze_own::Erased::new(frame);
    panic::panic_strategy(text, ManifestId(0), root_manifest, which, erased.handle()).map_err(|e| refused(&e))
}

/// The program's strategy for the record run of `blaze run` (`own_process::run_own`'s caller
/// passes it): the target-side program unit's, a binary, by blaze-world's one function.
pub fn dev_panic(root: &Path, frame: &Frame) -> Result<blaze_ladder::run::Panic, CliError> {
    Ok(blaze_ladder::panic_strategy::of_profile(dev_profile_panic(root, frame)?))
}
