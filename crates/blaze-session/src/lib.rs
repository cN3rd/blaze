//! `blaze`, on the execution engine (blaze-engine): `blaze check [dir]` (check_command.rs over
//! engine_check.rs), `blaze run [dir]` and `blaze test [dir]` (engine_start.rs: the engine's
//! check, then the program or the tests over what it stored), `blaze clean`, `blaze explain`.
//! `[dir]` is the checkout relative to where blaze was started, in any spelling a person
//! writes ([`checkout`]); `.` or no argument is the start directory itself. The old request machine
//! (blaze-drive's `Request` and its effect loop here) is gone (2026-11-19).
//!
//! | module | what |
//! |---|---|
//! | [`engine_check`] | the check: the engine's stages, its answer and what it printed |
//! | [`engine_start`] | `run` and `test` from the engine's answer |
//! | [`store`] | records by key, behind the `Store` trait |
//! | [`print`] | findings drawn by blaze-report, the closing line, and the profile |
//!
//! After the command: `--color=auto|always|never` (auto: frames on a terminal or under
//! `CLICOLOR_FORCE`, lines otherwise; blaze_report::frame::detect), `--stats` (the profile's
//! summary line on stderr).

#![feature(macro_attr, allocator_api, alloc_error_hook, const_type_name, default_field_values)]
// Names owns borrowed world columns across a scoped pool join. Its lifetime
// extensions are checked at the construction and dispatch boundaries.
#![deny(unsafe_code)]
#![feature(allocator_ext)]
#![feature(box_into_inner)]
#![feature(btreemap_alloc)]

#[cfg(test)]
extern crate self as blaze_cli_spec;
extern crate self as blaze_cli_core;
#[cfg(test)]
mod legacy_spec;
#[cfg(test)]
pub(crate) use legacy_spec::{blaze_app, clap_app, FLAG_WORKSPACE};
mod env;
pub mod cpu_slots;
pub mod reserve;
pub mod cores;
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "pthread_get_qos_class_np and pthread_set_qos_class_self_np of the calling thread")]
mod qos;
pub(crate) use blaze_cli_source::item_name;
pub(crate) use blaze_cli_records::list_name;
pub(crate) mod proc_callers;
pub(crate) mod proc_env;
#[cfg(test)]
mod proc_env_pkg_meta_tests;
#[cfg(test)]
mod proc_env_unknown_tests;
pub(crate) use blaze_cli_store_ops::{store_consts, util};
pub(crate) mod status;
pub(crate) mod telemetry;
pub(crate) mod jit_progress;
pub(crate) mod failure;
pub(crate) mod compile_stats;
pub(crate) mod engine_times;
mod fast_run_core;

use blaze_own::cap::VecCompat;
mod bin_shelf;
mod body_types;
mod boot_image;
mod code_pool;
pub(crate) use blaze_cli_source::{launcher_stub, source_io, toolchain};
pub(crate) use blaze_tool_rt::checkout;
mod clean;
pub use clean::CleanOpts;
#[cfg(any(
    target_os = "macos",
    all(target_os = "linux", any(target_arch = "aarch64", target_arch = "x86_64"))
))]
pub(crate) use blaze_cli_inputs::data_include;
mod fast_run;
mod fetch;
mod fix;
mod front_load;
mod gc;
pub use gc::GcOpts;
mod grant_spec;
pub(crate) use blaze_tool_rt::guarded;
mod home;
mod jit_exec;
pub use jit_exec::JitExecOpts;
mod job_texts;
mod lints;
mod macro_files;
mod macros;
mod multi_target;
mod probe_checker;
mod proc_runner;
mod names;
mod native_image;
mod native_cc_cache;
mod native_runner_c;
mod native_sysroot;
mod script_modules;
mod scripts;
mod sdk;
mod not_checked;
mod par_split;
mod pgo_store;
mod phases;
mod print;
mod producers;
mod program;
mod pkg_picker;
mod pkg_selector;
// Live incremental hot-reload watcher & atomic slot-patching driver (`blaze run --live` / `--hot`).
mod hot_reload;
mod fs_watch;
// `blaze run` of a Rust-edition program: in its own process, under the run parent (D103).
mod own_process;
// The local std shard image the global check maps (engine_check/global.rs).
mod std_image;
// The run parent's sans-IO half.
#[expect(dead_code, reason = "called once the driver loop lands (run_parent.rs head, NOT HERE 1 to 3)")]
mod run_parent;
// A run's records sent inline over descriptor 3 (run wire `Bytes`), chosen at each caller's seam
// line beside the records folder (files stay the default until its tests pass).
mod run_bytes;
// Every folder blaze writes under a home's and a checkout's `.blaze`, and which clean removes it.
mod layout;
// The run parent's child driver loop; `run_program` is called from program.rs `run` next.
#[expect(dead_code, reason = "program.rs `run` calls run_program in the next step (wiring run-parent-io-1, 'Not wired')")]
mod run_loop;
// What a run that died on a fault or a trap says by name: the function's path, the trap's reason.
mod run_fault {
    pub(crate) use blaze_cli_fault::run_fault::{Places, report};

    pub(crate) type Named = blaze_cli_fault::run_fault::Named<Box<str>>;
    pub(crate) type SiteShown = blaze_cli_fault::run_fault::SiteShown<Box<str>>;
}
mod run_ids;
// `blaze run`'s human-readable progress on stderr.
mod run_line;
mod run_names;
// `blaze run`'s program: `-p`, `--bin` and the workspace's defaults.
mod run_package;
pub(crate) use blaze_cli_journal::roster;
mod seal;
mod seal_impl;
mod session;
pub use session::{Outcome, Output, Session, SessionConfig, Stream, VersionInfo, version_info};
// `blaze run`'s start list (run.md stage 7): one mutable root a (program, request shape).
mod start_list;
/// A head as a drive task (D114): its name, source and out.
pub(crate) use blaze_cli_inputs::signature;
mod single_file;
mod source_tree;
mod store;
mod sweep;
// The sweep's change detection from the system's journal of changes (plan row S1).
mod journal_sweep;
mod graph;
pub(crate) use blaze_cli_inputs::graph_payload;
mod doctest;
mod test_args;
mod jit_test_runner;
mod test_bins;
mod test_cache;
mod test_drive;
mod test_loop;
mod test_run;
pub(crate) use blaze_cli_fault::unbuilt_stub;
mod units;
mod unused_deps;
mod native_module_compile;
mod work;
#[cfg(test)]
mod check_command;
mod doctor_command;
pub use doctor_command::DoctorOpts;
mod engine_answer;
mod engine_answer_rows;
mod engine_check;
#[cfg(test)]
mod engine_kept_tests;
mod build;
mod engine_ready_edit;
mod engine_ready_check;
mod engine_bodies;
mod engine_body_facts;
mod engine_body_plan;
mod engine_plan_cfg;
mod engine_heads;
mod engine_heads_once;
mod engine_head_consts;
mod engine_head_notes;
mod engine_lines;
mod engine_lints;
mod engine_memory;
mod engine_status;
mod engine_names;
mod engine_pool;
mod engine_phase_mem;
mod engine_records;
mod engine_body_record;
mod engine_listing_record;
mod engine_member_rows;
mod engine_members_record;
mod engine_native;
mod engine_run_answer;
mod engine_scope_reads;
mod engine_start;
mod engine_scripts;
mod engine_script_reads;
mod engine_seeds;
mod engine_shelf_pages;
mod engine_store;
mod engine_tasks;
mod engine_units;

use core::fmt;

use blaze_drive::WireError;
use blaze_report::frame::Choice;
use blaze_report::frame::plain::View;
use blaze_mem::Frame;

pub(crate) use util::{adjacent_runs, metric};

pub(crate) use blaze_cli_core::env::ManifestRefused;
use blaze_cli_core::env::SwarmWorkerLease;
use env::push_shell_arg;
#[cfg(any(windows, test))]
pub(crate) use blaze_cli_core::env::{WINDOWS_EXPERIMENTAL_BANNER, show_windows_banner};

/// The variable `name` of the command's environment as read at its edge (rule 75): `None`
/// when there is no environment grant or the variable is unset. A name that is no variable's,
/// or an `Env` narrowed so it may not read it, is the error naming it, never read as unset
/// (rule 3). The one reader of an edge variable (rule 30).
pub(crate) fn env_var(name: &str) -> Result<Option<String>, CliError> {
    blaze_tool_rt::cli_util::env_var(name).map_err(CliError::Env)
}

/// Resolves the explicit `BLAZE_HOME` override from the command's environment (rule 75, rule 30):
/// `Some(path)` when set and non-empty (used directly as the `.blaze` root directory, matching
/// `docs/plan/design/caches.md` and `site/install.sh`), else `None` (callers fall back to
/// `<user_home>/.blaze`).
pub(crate) fn blaze_home() -> Result<Option<String>, CliError> {
    blaze_tool_rt::cli_util::blaze_home().map_err(CliError::Env)
}

/// Resolves the user's home root from the command's environment:
/// - Unix: `HOME` (exact existing behavior).
/// - Windows: `HOME` (if set and non-empty), else `USERPROFILE` (`%USERPROFILE%\.blaze`),
///   else `LOCALAPPDATA` (`%LOCALAPPDATA%\.blaze`).
pub(crate) fn user_home() -> Result<Option<String>, CliError> {
    blaze_tool_rt::cli_util::user_home().map_err(CliError::Env)
}

/// Why a command stopped: each names its thing (rule 19).
#[derive(Debug)]
pub enum CliError {
    Usage(&'static str),
    CpuSlots(crate::cpu_slots::SlotBackendError),
    /// Dynamic usage refusal from clap (unknown flag/command,
    /// invalid value, missing value, or disallowed passthrough), kept inline without heap allocation.
    UsageText(blaze_own::fixed::FixedString<160>),
    /// A word that is no command of blaze and never will be: the commands that do its work.
    NoSuchCommand { command: &'static str, instead: &'static str },
    Env(blaze_tool_rt::cli_util::EnvReadError),
    Path(std::io::Error),
    Fs(std::io::Error),
    Out(std::io::Error),
    /// Files whose bytes, read by their tasks, were not the sweep's (`Why::Changed`): the answer
    /// is refused naming them, nothing of theirs was put; checkout-relative, one a line.
    Changed { paths: std::string::String },
    /// A member proc-macro crate's files could not be read whole for its module key
    /// (macro_files.rs), named by path.
    MacroFiles(macro_files::MacroFilesError),
    /// The checkout's leaf table is not one.
    Leaves(WireError),
    /// A file the outline cannot read: not UTF-8, or past 4 GiB.
    Text { what: &'static str },
    CargoMetadata(std::string::String),
    /// The fetch state machine failed to settle `unit` after `steps` consecutive steps without
    /// any unit settling (rule 18).
    FetchStalled { unit: blaze_own::String<blaze_own::SharedAlloc<'static>>, steps: u64 },
    /// `blaze-fact-shim` beside blaze is there but could not be read to digest it, while the
    /// sweep followed a native build-script probe (sweep.rs): the OS's reason kept.
    FactShim { kind: std::io::ErrorKind },
    /// SDK resolution failed while following a saved `cc-probe` read, preserving the full
    /// `SdkRefused` diagnostic (path, xcrun status, or underlying I/O error).
    Sdk(blaze_own::String<blaze_own::SharedAlloc<'static>>),
    /// The program did not run: the stage and the function it stopped at (program.rs's form;
    /// the request names the command in [`CliError::Ran`]).
    /// Its one form: the program's manifest refused ([`ManifestRefused`]); every constructor is
    /// one (program.rs, graph.rs, run_package.rs).
    Program(ManifestRefused),
    /// The program of the command typed did not run.
    Ran { command: &'static str, error: ManifestRefused },
    /// The run parent could not start or serve the program in its own process (own_process.rs):
    /// blaze's own failure, so [`program::NOT_RUN`] (L6, D103). Boxed in the process heap
    /// ([`CliError`]'s size).
    OwnProcess(blaze_own::Box<own_process::OwnError, blaze_own::Alloc<'static>>),
    /// `blaze run` with no one program to run (run_package.rs: no such package or binary, a
    /// library, or more than one and no `-p` or `--bin`): a failure before any program starts,
    /// so [`program::NOT_RUN`] like every other one of `run` (L6).
    RunPackage(run_package::PickError),
    /// A `--grant` that cannot reach a hosted program (host_grants.rs): before it starts, so
    /// [`program::NOT_RUN`] (L6).
    /// Capability grant specification (`--grants` / `--grant`) failed to classify, load, parse,
    /// validate, or encode (grant_spec.rs).
    GrantSpec(grant_spec::GrantSpecError),
    /// Portable `.blzpgo` profile (`--pgo-profile`) failed to load, verify, or merge (`pgo_store.rs`).
    PgoProfile(blaze_own::fixed::FixedString<256>),
    /// The one store under the home refused (store.rs `StoreFailure`: no `HOME`, the open, a
    /// put, the commit).
    Store(store::StoreFailure),
    /// A drive record could not be encoded for publication.
    RecordEncode(blaze_drive::record::EncodeError),
    /// Grouping waited tasks to report what was not checked failed.
    NotRun(blaze_drive::not_run::NotRunError),
    /// The running binary carries no linker id, the tool identity every key starts from.
    BuildId(std::io::Error),
    /// The pool could not run or join a batch's tasks (its frame not made, or a wait that
    /// stopped); a task's own panic or refusal is a failed task, never this.
    Pool(std::io::Error),
    /// `blaze engine-check` stopped (engine_check.rs).
    EngineCheck(engine_check::EngineCheckError),
    /// This command's proc-macro answers could not be written (proc_runner.rs `ProcRunner::keep`).
    ProcAnswers(proc_runner::KeepError),
    /// `blaze clean` refused (clean.rs): the path that is not blaze's, named.
    Clean(clean::CleanError),
    /// `blaze gc` or store budget configuration refused (gc.rs).
    Gc(gc::GcError),
    /// A settled input a task needed could not be read (work.rs, `payload`).
    Input { name: blaze_drive::Name, why: work::InputWhy },
    /// A settled input read for the crate `krate` (its build script's run, say) could not be
    /// read (work.rs `crate_payload`): the crate named beside the input (rule 19).
    CrateInput { krate: &'static str, name: blaze_drive::Name, why: work::InputWhy },
    /// The toolchain's shelf, which gives the target's cfg to the dependency graph (graph.rs),
    /// could not be reached.
    Shelf(toolchain::ShelfError),
    /// The pinned toolchain's manifest could not be read from the shelf.
    Toolchain(blaze_toolchain::ToolchainError),
    /// The command's own code panicked outside any task (a task's panic fails that task): its
    /// message is the panic hook's, above this on the error stream; the profile is written.
    Panicked { command: &'static str },
    /// One file's findings could not be placed or drawn (print.rs `Scratch`): the file and the
    /// frames are named.
    Draw(print::DrawError),
    /// The root manifest's lints could not be read (lints.rs `lints_of`): the key, its line and
    /// an unknown rule's word are named.
    Lints(lints::StepError),
    /// `blaze run`'s names rows (run_names.rs): the program's crates, or their record at the
    /// certificate, could not be had.
    RunNames(run_names::RunNamesError),
    /// `blaze test`'s suite stopped in blaze, not in a test (test_drive.rs): its setup, a
    /// test's start, the loop or the output. Boxed in the process heap ([`CliError`]'s size).
    Test(blaze_own::Box<test_drive::DriveError, blaze_own::Alloc<'static>>),
    /// `blaze test`'s words after `--` were refused (test_args.rs): the refusal, which borrows
    /// the words, was printed on the error stream the line above (main.rs's `StartTests` arm).
    TestArgs,
    /// `blaze test`'s words asked for a pool its plan cannot be (blaze-run zygote.rs).
    TestPool(blaze_run::zygote::PoolError),
    /// Writing human-readable progress to stderr failed.
    RunLine(run_line::RunLineError),
    /// The local std shard image failed to load or publish (std_image.rs). Boxed in the
    /// process heap (`CliError`'s size cap).
    StdImage(blaze_own::Box<std_image::StdImageError, blaze_own::Alloc<'static>>),
    /// `run` or `test` could not start from the engine's answer (engine_start.rs).
    Start(engine_start::StartError),
    /// `blaze build` failed to build or write the executable (build/mod.rs).
    /// Boxed in the process heap (`CliError`'s size cap).
    Export(blaze_own::Box<build::ExportCliError, blaze_own::Alloc<'static>>),
    /// Package picker assets could not be loaded.
    PackagePicker(blaze_own::String<blaze_own::Alloc<'static>>),
    /// Pinned clang toolchain shelf fetch/verification/unpack failed (`clang_shelf.rs`).
    /// Boxed in the process heap (`CliError`'s size cap).
    ClangShelf(blaze_own::Box<blaze_proc_macro::clang_shelf::ClangShelfError, blaze_own::Alloc<'static>>),
    /// The command was stopped by `SIGINT` or `SIGTERM`.
    Interrupted(blaze_core::run_signals::By),
    /// Installing the process-wide signal guard failed.
    Signals(std::io::Error),
}

// THE ERROR IS SMALL: a debug build reserves a `Result<_, CliError>` and its `?` residual for
// every `?` of a function for its whole call, so each `?` on the check path cost ~2.4 KiB when
// `CliError` was 1200 bytes (wave-1119 t59: `Test` 1200, `OwnProcess` 1088, `Ran` 1040,
// `Program` 1024). The large payloads are boxed in the process heap (`&'static Heap`, never
// reset: the error outlives every request frame to `main`'s print), or kept in their own small
// form ([`ManifestRefused`]). Next to shrink: `CrateInput` (449), `Input` (433), `JournalHelper`
// (408) and `Store` (400). The asserts after the first hold each payload that grew past it once
// at its own type, so the next growth fails where its writer is editing: `Toolchain` was 1568
// (a 1 KiB path inline) and `EngineCheck` 816 (`ListDiffers`'s 768-byte text) until 2026-11-28;
// blaze-toolchain asserts `ToolchainError` (shelf.rs).
const _: () = assert!(core::mem::size_of::<CliError>() <= 512);
// By hand: `ListDiffers` is 88 (count 8; first: crate 24, fact 1, two values of 24 each, 80);
// every other variant <= 96, so the enum is 96 to 104.
const _: () = assert!(core::mem::size_of::<names::NamesError>() <= 128);
// Keep the checked-record diagnostic behind a box so its size does not inflate every check result.
const _: () = assert!(core::mem::size_of::<engine_check::EngineCheckError>() <= 256);
const _: () = assert!(core::mem::size_of::<Result<engine_check::Checked, CliError>>() <= core::mem::size_of::<engine_check::Checked>() + 512);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CliError::Usage(what) => {
                #[cfg(test)]
                {
                    blaze_cli_spec::blaze_app::render_usage(f)?;
                    return write!(f, ": {what}");
                }
                #[cfg(not(test))]
                f.write_str(what)
            }
            CliError::UsageText(what) => f.write_str(what.as_str()),
            CliError::NoSuchCommand { command, instead } => write!(f, "blaze has no `{command}` command: {instead}"),
            CliError::Env(error) => write!(f, "{error}"),
            CliError::Path(error) => write!(f, "{error}"),
            CliError::Fs(error) => write!(f, "{error}"),
            CliError::Out(error) => write!(f, "{error}"),
            CliError::Changed { paths } => write!(f, "changed while the command ran; run again (nothing of these was kept):\n{paths}"),
            CliError::MacroFiles(error) => write!(f, "{error}"),
            CliError::Leaves(error) => write!(f, "the checkout's leaf table (in a pointer of {}), of this build's form, is malformed: {error}", blaze_paths::checkout::AT),
            CliError::Text { what } => write!(f, "{what}"),
            CliError::CargoMetadata(error) => write!(f, "cargo metadata: {error}"),
            CliError::FetchStalled { unit, steps } => write!(
                f,
                "the fetch machine did not settle {unit} within {steps} steps without progress (rule 18)"
            ),
            CliError::FactShim { kind } => write!(f, "cannot read blaze-fact-shim beside blaze while following a native build-script probe: {kind} (sweep.rs)"),
            CliError::Sdk(why) => write!(f, "{why}"),
            CliError::Program(error) => write!(f, "the program: {error}"),
            CliError::Ran { command, error } => write!(f, "blaze {command}: {error}"),
            CliError::OwnProcess(error) => write!(f, "{error}"),
            CliError::RunPackage(why) => write!(f, "{why}"),
            CliError::GrantSpec(error) => write!(f, "{error}"),
            CliError::PgoProfile(msg) => f.write_str(msg.as_str()),
            CliError::Store(failure) => write!(f, "{failure}"),
            CliError::RecordEncode(error) => fmt::Display::fmt(error, f),
            CliError::NotRun(error) => fmt::Display::fmt(error, f),
            CliError::BuildId(error) => write!(f, "{error}: blaze keys every record by its own code and will not run without that id"),
            CliError::Pool(error) => write!(f, "{error}"),
            CliError::EngineCheck(error) => write!(f, "check: {error}"),
            CliError::ProcAnswers(error) => write!(f, "{error}"),
            CliError::Clean(error) => write!(f, "{error}"),
            CliError::Gc(error) => write!(f, "{error}"),
            CliError::Input { name, why } => write!(f, "the input {name} a task needed could not be read: {why}"),
            CliError::CrateInput { krate, name, why } => write!(f, "the input {name} the crate `{krate}` needed could not be read: {why}"),
            CliError::Shelf(error) => write!(f, "{error}"),
            CliError::Toolchain(error) => write!(f, "the pinned toolchain: {error}"),
            CliError::Panicked { command } => write!(f, "blaze {command} panicked (its message is above); what it had done is in {}", blaze_paths::checkout::PROFILE),
            CliError::Draw(error) => write!(f, "{error}"),
            CliError::Lints(error) => write!(f, "{error}"),
            CliError::RunNames(error) => write!(f, "{error}"),
            CliError::Test(error) => write!(f, "{error}"),
            CliError::TestArgs => write!(f, "`blaze test`'s words after `--` were refused (the line above, test_args.rs)"),
            CliError::TestPool(error) => write!(f, "`blaze test`'s pool: {error}"),
            CliError::Start(error) => write!(f, "{error}"),
            CliError::Export(error) => write!(f, "{error}"),
            CliError::PackagePicker(error) => write!(f, "{error}"),
            CliError::ClangShelf(error) => write!(f, "{error}"),
            CliError::RunLine(error) => write!(f, "{error}"),
            CliError::StdImage(error) => write!(f, "{error}"),
            CliError::CpuSlots(error) => write!(f, "could not reserve CPU slots: {error}"),
            CliError::Interrupted(by) => write!(f, "interrupted by {by:?}"),
            CliError::Signals(error) => write!(f, "command signal handler: {error}"),
        }
    }
}
impl core::error::Error for CliError {}

pub(crate) fn check_cancelled() -> Result<(), CliError> {
    let asked = blaze_core::run_signals::Asked::current_requests().and_then(|requests| requests.stop());
    match asked.or_else(|| blaze_core::interrupt::CancelToken::active().reason()) {
        Some(by) => Err(CliError::Interrupted(by)),
        None => Ok(()),
    }
}

blaze_own::enum_from!(CliError {
    Fs(std::io::Error),
    Lints(lints::StepError),
    GrantSpec(grant_spec::GrantSpecError),
});

/// `blaze run` and `test` fail on any finding, lints included (bottom.md 11); `check` reports.
/// A body whose types were not checked (`body_types::TYPES_NOT_CHECKED`) says what the command
/// left out, not what is wrong with the program: it is no error, and the closing line says
/// "incomplete" for it (`check_coverage`).
fn every_rule(rule: u16) -> bool {
    // A names warning (D111's include outside its package; a test marked twice) is never an
    // error.
    !names::warning(rule)
        && rule != unused_deps::UNUSED_DEPENDENCY_WARN
        && rule != body_types::TYPES_NOT_CHECKED
        && rule != body_types::BORROWS_NOT_CHECKED
        // A task that failed only because one it needs failed: its root is the failure.
        && rule != work::WAITED
        && (body_types::BORROWS_ARE_ERRORS || rule != body_types::BORROWS)
        // A lint finding's level is the step's, decided when printed (rule 81): every step's is
        // advice today, never an error, so no lint changes the exit status (lints.rs `level_of`).
        && !lints::is_lint(rule)
}

/// A check request, independent of how a caller obtained its options.
///
/// The existing engine still stores a separately keyed rendered view (BER5). Moving
/// semantic diagnostics and presentation into separate records is a later change.
pub struct CheckOpts<'a> {
    pub checkout: Option<&'a str>,
    pub home_root: Option<std::path::PathBuf>,
    pub manifest_path: Option<&'a str>,
    pub packages: std::vec::Vec<&'a str>,
    pub target: Option<&'a str>,
    pub targets: std::vec::Vec<&'a str>,
    pub view: Option<View>,
    pub color: Choice,
    pub workers: Option<core::num::NonZeroU32>,
    pub status_every: Option<core::num::NonZeroU32>,
    pub power: crate::cores::PowerMode,
    pub fix: Option<std::vec::Vec<&'a str>>,
    pub driver: Option<CheckDriver>,
    pub block_scopes: blaze_scope::surface::BlockScopes,
    pub names_oracle: bool,
    pub allow_unsafe: bool,
    pub no_reflect_patches: bool,
    pub offline: bool,
    pub stats: bool,
    pub each: bool,
    pub verbose: bool,
    pub quiet: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckDriver {
    Ready,
    Phases,
}

pub struct WarmToolchainOpts<'a> {
    pub target: Option<&'a str>,
    pub workers: Option<core::num::NonZeroU32>,
    pub power: crate::cores::PowerMode,
    pub offline: bool,
    pub stats: bool,
    pub fresh: bool,
}

impl Default for WarmToolchainOpts<'_> {
    fn default() -> Self {
        Self {
            target: None,
            workers: None,
            power: crate::cores::PowerMode::Auto,
            offline: false,
            stats: false,
            fresh: false,
        }
    }
}

impl Default for CheckOpts<'_> {
    fn default() -> Self {
        Self {
            checkout: None,
            home_root: None,
            manifest_path: None,
            packages: std::vec::Vec::new(),
            target: None,
            targets: std::vec::Vec::new(),
            view: None,
            color: Choice::Auto,
            workers: None,
            status_every: None,
            power: crate::cores::PowerMode::Auto,
            fix: None,
            driver: None,
            block_scopes: blaze_scope::surface::BlockScopes::Modules,
            names_oracle: false,
            allow_unsafe: false,
            no_reflect_patches: false,
            offline: false,
            stats: false,
            each: false,
            verbose: false,
            quiet: false,
        }
    }
}

impl<'a> CheckOpts<'a> {
    pub(crate) fn engine_flags(&self) -> Result<Flags<'a>, CliError> {
        let mut flags = Flags::empty();
        flags.dir = self.checkout;
        flags.manifest_path = self.manifest_path;
        flags.packages = self.packages.clone();
        flags.select.package = self.packages.last().copied();
        flags.target = self.target;
        for &targets in &self.targets {
            for target in targets.split(',') {
                let target = target.trim();
                if target.is_empty() {
                    return Err(CliError::Usage("--target contains an empty triple"));
                }
                let triple = graph::TargetTriple::resolve(Some(target))?;
                if !flags.targets.as_slice().contains(&triple) {
                    flags.targets.push(triple);
                }
            }
        }
        flags.view = self.view;
        flags.color = self.color;
        flags.workers = self.workers;
        flags.status_every = self.status_every;
        flags.power = self.power;
        flags.fix = self.fix.as_ref().map(|words| (0, words.len()));
        flags.fix_words = self.fix.clone().unwrap_or_default();
        flags.driver = self.driver.map(|driver| match driver {
            CheckDriver::Ready => engine_ready_edit::Driver::Ready,
            CheckDriver::Phases => engine_ready_edit::Driver::Phases,
        });
        flags.block_scopes = self.block_scopes;
        flags.names_oracle = if !self.names_oracle {
            engine_names::NamesOracle::Off
        } else if self.block_scopes == blaze_scope::surface::BlockScopes::Bodies {
            engine_names::NamesOracle::Blocks
        } else {
            engine_names::NamesOracle::On
        };
        flags.allow_unsafe = self.allow_unsafe;
        flags.no_reflect_patches = self.no_reflect_patches;
        flags.offline = self.offline;
        flags.stats = self.stats;
        flags.each = self.each;
        flags.verbose = self.verbose;
        flags.quiet = self.quiet;
        Ok(flags)
    }
}

pub struct RunOpts<'a> {
    pub check: CheckOpts<'a>,
    pub package: Option<&'a str>,
    pub bin: Option<&'a str>,
    pub args: std::vec::Vec<&'a str>,
    pub grants: std::vec::Vec<(&'a str, &'a str)>,
    pub grants_specs: std::vec::Vec<&'a str>,
    pub raw_grants: std::vec::Vec<&'a str>,
    pub pgo_profile: Option<&'a str>,
    pub open: bool,
    pub live: bool,
    pub quiet: bool,
}

impl Default for RunOpts<'_> {
    fn default() -> Self {
        Self {
            check: CheckOpts::default(),
            package: None,
            bin: None,
            args: std::vec::Vec::new(),
            grants: std::vec::Vec::new(),
            grants_specs: std::vec::Vec::new(),
            raw_grants: std::vec::Vec::new(),
            pgo_profile: None,
            open: false,
            live: false,
            quiet: false,
        }
    }
}

impl<'a> RunOpts<'a> {
    pub(crate) fn engine_flags(&self) -> Result<Flags<'a>, CliError> {
        let mut flags = self.check.engine_flags()?;
        flags.subcommand = "run";
        flags.select.package = self.package.or_else(|| self.check.packages.last().copied());
        flags.select.bin = self.bin;
        flags.program = self.args.clone();
        flags.grants = self.grants.clone();
        flags.grants_specs = self.grants_specs.clone();
        flags.raw_grants = self.raw_grants.clone();
        flags.pgo_profile = self.pgo_profile;
        flags.open = if self.open {
            blaze_run::viewer::OpenExplore::Open
        } else {
            blaze_run::viewer::OpenExplore::No
        };
        flags.live = self.live;
        flags.quiet = self.quiet;
        Ok(flags)
    }
}

pub struct TestOpts<'a> {
    pub run: RunOpts<'a>,
    pub lib: bool,
    pub doc: bool,
    pub targets: std::vec::Vec<&'a str>,
    pub bins: std::vec::Vec<&'a str>,
    pub fail_fast: Option<bool>,
    pub failure_policy: Option<TestFailurePolicy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestFailurePolicy {
    KeepGoing,
    FailFast,
}

impl Default for TestOpts<'_> {
    fn default() -> Self {
        Self {
            run: RunOpts::default(),
            lib: false,
            doc: false,
            targets: std::vec::Vec::new(),
            bins: std::vec::Vec::new(),
            fail_fast: None,
            failure_policy: None,
        }
    }
}

impl<'a> TestOpts<'a> {
    pub(crate) fn engine_flags(&self) -> Result<Flags<'a>, CliError> {
        let mut flags = self.run.engine_flags()?;
        flags.subcommand = "test";
        flags.test_lib = self.lib;
        flags.test_doc = self.doc;
        flags.test_targets = self.targets.clone();
        flags.test_bins = self.bins.clone();
        flags.test_fail_fast = self.fail_fast.map(|on| if on {
            blaze_run::plan::FailFast::On
        } else {
            blaze_run::plan::FailFast::Off
        });
        flags.failure_policy = self.failure_policy.map(|policy| match policy {
            TestFailurePolicy::KeepGoing => code_pool::FailurePolicy::KeepGoing,
            TestFailurePolicy::FailFast => code_pool::FailurePolicy::FailFast,
        });
        Ok(flags)
    }
}

pub struct BuildOpts<'a> {
    pub run: RunOpts<'a>,
    pub output: Option<&'a str>,
    pub out_dir: Option<&'a str>,
    pub emit: Option<blaze_api::EmitMode>,
    pub bundle: Option<BuildBundle>,
    pub failure_policy: Option<TestFailurePolicy>,
    pub link_mode: Option<blaze_api::LinkMode>,
    pub lto_mode: Option<blaze_api::LtoMode>,
    pub jit: bool,
    pub aot_experimental: bool,
    pub compile_all: bool,
    pub release: bool,
    pub incremental_link: bool,
    pub opt_all: bool,
    pub fast_dev: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildBundle {
    Hot,
    All,
}

impl Default for BuildOpts<'_> {
    fn default() -> Self {
        Self {
            run: RunOpts::default(),
            output: None,
            out_dir: None,
            emit: None,
            bundle: None,
            failure_policy: None,
            link_mode: None,
            lto_mode: None,
            jit: false,
            aot_experimental: false,
            compile_all: false,
            release: false,
            incremental_link: false,
            opt_all: false,
            fast_dev: false,
        }
    }
}

impl<'a> BuildOpts<'a> {
    pub(crate) fn engine_flags(&self) -> Result<Flags<'a>, CliError> {
        if self.emit.is_some() && (self.jit || self.aot_experimental || self.compile_all || self.bundle.is_some()) {
            return Err(CliError::Usage("pass either --emit or the legacy build mode flags, not both"));
        }
        let mut flags = self.run.engine_flags()?;
        flags.subcommand = "build";
        flags.output = self.output;
        flags.out_dir = self.out_dir;
        flags.bundle = self.bundle.map(|scope| match scope {
            BuildBundle::Hot => build::BundleScope::Hot,
            BuildBundle::All => build::BundleScope::All,
        });
        flags.failure_policy = self.failure_policy.map(|policy| match policy {
            TestFailurePolicy::KeepGoing => code_pool::FailurePolicy::KeepGoing,
            TestFailurePolicy::FailFast => code_pool::FailurePolicy::FailFast,
        });
        flags.link_mode = self.link_mode;
        flags.lto_mode = self.lto_mode;
        flags.jit = self.jit;
        flags.aot_experimental = self.aot_experimental;
        flags.compile_all = self.compile_all;
        flags.release = self.release;
        flags.incremental_link = self.incremental_link;
        flags.opt_all = self.opt_all;
        flags.fast_dev = self.fast_dev;
        if let Some(emit) = self.emit {
            match emit {
                blaze_api::EmitMode::Jit => flags.jit = true,
                blaze_api::EmitMode::Precompiled => {
                    flags.jit = true;
                    flags.compile_all = true;
                }
                blaze_api::EmitMode::Bundle => {
                    flags.jit = true;
                    flags.bundle = Some(build::BundleScope::All);
                }
                blaze_api::EmitMode::Standalone { link, lto } => {
                    flags.aot_experimental = true;
                    flags.link_mode = Some(self.link_mode.unwrap_or(link));
                    flags.lto_mode = Some(self.lto_mode.unwrap_or(lto));
                }
            }
            flags.emit = Some(emit);
        }
        Ok(flags)
    }
}

/// What follows the command word.
pub(crate) struct Flags<'a> {
    dir: Option<&'a str>,
    /// `--manifest-path <path>`: path to `Cargo.toml` relative to the checkout anchor
    /// (e.g. `apps/Cargo.toml`), keeping sibling `../crates/*` path deps inside the anchor.
    pub(crate) manifest_path: Option<&'a str>,
    color: Choice,
    stats: bool,
    /// `--offline`: forbid network access (e.g. on-demand clang shelf fetch fails loudly naming
    /// `blaze warm-toolchain` and the expected shelf path).
    pub(crate) offline: bool,
    /// `--each`: every consequence finding (a task waiting on a failed one, an item not
    /// checked) drawn one by one as well as counted under its cause (print.rs `Shown::each`).
    each: bool,
    /// `--verbose` / `-v`: print verbose diagnostic notes (including per-file notes for
    /// cfg-excluded modules, `engine_body_plan.rs`).
    verbose: bool,
    /// `--grant name=value` pairs for backward-compatible `bstd` hosted grants (run.md).
    grants: std::vec::Vec<(&'a str, &'a str)>,
    /// Raw `--grants <spec>` arguments (inline `{...}`, `@file.json`, or `@-`).
    pub(crate) grants_specs: std::vec::Vec<&'a str>,
    /// Raw `--grant <spec>` arguments in command-line order (supports bare shorthands like
    /// `all`, `net`, `time`, `env-write`, `fs=ro:.`, as well as `<param>=whole`).
    pub(crate) raw_grants: std::vec::Vec<&'a str>,
    /// The words after `--`: the program's own arguments.
    program: std::vec::Vec<&'a str>,
    /// `--workers N`: at most N of a batch's tasks at once, within the power and CPU slot budget.
    /// It never changes a record.
    workers: Option<core::num::NonZeroU32>,
    pub(crate) power: crate::cores::PowerMode,
    /// `--status-every <seconds>`: `engine-check` writes one line of where it stands to stderr
    /// each interval (engine_status.rs `line`).
    status_every: Option<core::num::NonZeroU32>,
    /// `--view person|agent|json` (D70); none asked: by whether the output is a terminal.
    view: Option<View>,
    /// `--fix <selector>...`: the arguments that are its selectors, `start..end` of the list.
    fix: Option<(usize, usize)>,
    fix_words: std::vec::Vec<&'a str>,
    pub(crate) no_reflect_patches: bool,
    /// Canonical subcommand parsed from argv (`"check"`, `"build"`, `"run"`, `"test"`, ...).
    pub(crate) subcommand: &'a str,
    /// All `-p <pkg>` values in CLI order (for reconstructing invoked commands in fix hints).
    pub(crate) packages: std::vec::Vec<&'a str>,
    /// `-p <package>` and `--bin <name>`: which program `blaze run` or `blaze build` picks (run_package.rs).
    select: run_package::Select<'a>,
    /// `--lib`: check and run only library unit tests (`blaze test`).
    pub(crate) test_lib: bool,
    /// `--doc`: check and run only library documentation tests (`blaze test`).
    pub(crate) test_doc: bool,
    /// `--test <name>`: integration test target(s) to check and run (`blaze test`, repeatable).
    pub(crate) test_targets: std::vec::Vec<&'a str>,
    /// `--bin <name>`: binary target(s) to check and run (`blaze test`, repeatable).
    pub(crate) test_bins: std::vec::Vec<&'a str>,
    /// `--fail-fast` / `--no-fail-fast`: whether `blaze test` stops starting queued tests after the first failure.
    pub(crate) test_fail_fast: Option<blaze_run::plan::FailFast>,
    /// `--open`: opt-in to opening the Explore web page in the browser on `blaze run` (default: off).
    open: blaze_run::viewer::OpenExplore,
    /// `--live` (alias `--hot`): watch workspace sources and atomically hot-patch edited functions
    /// in the already-running child process without restarting it.
    pub(crate) live: bool,
    /// `-q` / `--quiet`: suppress `blaze run`'s persistent status lines and live TUI on stderr.
    quiet: bool,
    /// `-o <path>` / `--output <path>`: where `blaze build` writes the executable.
    output: Option<&'a str>,
    /// `--out-dir <dir>`: the root for `blaze build` outputs.
    out_dir: Option<&'a str>,
    /// The first target's spelling, also used by single-target tools and remedy hints.
    target: Option<&'a str>,
    /// Canonical build/check targets, deduplicated in encounter order.
    targets: blaze_own::FixedVec<graph::TargetTriple, { graph::TargetTriple::ALL.len() }>,
    /// The target selected by the native build/check driver for the current pass.
    pub(crate) active_target: Option<graph::TargetTriple>,
    /// `--release` / `-r`: deprecated alias on `blaze build` (warn and guide toward `--jit` / `--aot-experimental`).
    release: bool,
    /// `--jit`: build a fast slot-based JIT + persisted PGO executable (`blaze build`, primary path).
    pub(crate) jit: bool,
    /// `--aot-experimental`: opt-in experimental standalone AOT native executable export (`blaze build`).
    pub(crate) aot_experimental: bool,
    /// `--incremental-link`: enable padded-slot + GOT incremental AOT linking even with `--release`.
    pub(crate) incremental_link: bool,
    /// `--opt-all`: optimize all functions with the optimizing backend in `blaze build --aot-experimental` (default optimizes hot/PGO paths only).
    pub(crate) opt_all: bool,
    /// `--compile-all`: eagerly compile all reachable functions to CodeRecords in parallel (JIT, no AOT linking).
    pub(crate) compile_all: bool,
    /// `--bundle=<hot|all>`: embed hot functions and entry roots or the full reachable closure.
    pub(crate) bundle: Option<crate::build::BundleScope>,
    /// `--fast-dev`: skip expensive multi-pass optimization on cold/dev functions (`OptTier::FastDev`).
    pub(crate) fast_dev: bool,
    /// `--on-failure=<keep-going|fail-fast>`: explicit abort policy for `blaze build` and `blaze test`.
    pub(crate) failure_policy: Option<crate::code_pool::FailurePolicy>,
    /// `--emit=jit|precompiled|bundle|standalone`: canonical build output mode ADT.
    pub(crate) emit: Option<blaze_api::EmitMode>,
    /// Link mode for `EmitMode::Standalone` (`Full` default on `--release`, `Incremental` on dev).
    pub(crate) link_mode: Option<blaze_api::LinkMode>,
    /// `--lto=thin|full`: LTO mode for `EmitMode::Standalone` (`Thin` default item-incremental,
    /// `Full` whole-program LTO + ICF).
    pub(crate) lto_mode: Option<blaze_api::LtoMode>,
    /// `--allow-unsafe`: allow `unsafe` code in capability-checked builds/runs/tests/checks.
    pub(crate) allow_unsafe: bool,
    /// `--pgo-profile <path.blzpgo>`: external portable `.blzpgo` profile to lattice-merge (`pgo_store.rs`).
    pub(crate) pgo_profile: Option<&'a str>,
    /// `--names-oracle`: `check` decides every crate's names twice and compares them (D158 step
    /// 1, engine_names.rs `NamesOracle`).
    names_oracle: engine_names::NamesOracle,
    /// `--driver=ready|phases`: the driver `check` is forced to run an edit on (D187;
    /// engine_ready_edit.rs `Driver`), an error when it cannot serve the edit. `None` (the
    /// default): chosen once, up front, by engine_ready_edit.rs `choose_driver` and named on the
    /// profile's `driver:` line.
    driver: Option<engine_ready_edit::Driver>,
    /// `--block-scopes=bodies|modules` (D189 step 4, rule 78): whether a body's blocks are
    /// modules of the crate solve (`modules`, the default) or each body's own `BodyScope`
    /// (`bodies`). Step 4: `bodies` runs the whole-crate differential inside `--names-oracle`
    /// (engine_names.rs `NamesOracle::Blocks`); the engine's records stay `modules`.
    block_scopes: blaze_scope::surface::BlockScopes,
}

impl core::fmt::Debug for Flags<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Flags")
            .field("subcommand", &self.subcommand)
            .field("manifest_path", &self.manifest_path)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl<'a> Flags<'a> {
    pub(crate) fn reflect_patches(&self) -> blaze_proc_macro::hook::ComptimePatch {
        use blaze_proc_macro::hook::ComptimePatch;
        if self.no_reflect_patches { ComptimePatch::Off } else { ComptimePatch::On }
    }

    pub(crate) fn empty() -> Flags<'a> {
        Flags {
            view: None,
            fix: None,
            fix_words: std::vec::Vec::new(),
            no_reflect_patches: false,
            dir: None,
            manifest_path: None,
            color: Choice::Auto,
            stats: false,
            offline: false,
            each: false,
            verbose: false,
            grants: std::vec::Vec::new(),
            grants_specs: std::vec::Vec::new(),
            raw_grants: std::vec::Vec::new(),
            program: std::vec::Vec::new(),
            workers: None,
            power: crate::cores::PowerMode::Auto,
            status_every: None,
            subcommand: "check",
            packages: std::vec::Vec::new(),
            select: run_package::Select::NONE,
            test_lib: false,
            test_doc: false,
            test_targets: std::vec::Vec::new(),
            test_bins: std::vec::Vec::new(),
            test_fail_fast: None,
            open: blaze_run::viewer::OpenExplore::No,
            live: false,
            quiet: false,
            output: None,
            out_dir: None,
            target: None,
            targets: blaze_own::FixedVec::new(),
            active_target: None,
            release: false,
            jit: false,
            aot_experimental: false,
            incremental_link: false,
            opt_all: false,
            compile_all: false,
            bundle: None,
            fast_dev: false,
            failure_policy: None,
            emit: None,
            link_mode: None,
            lto_mode: None,
            allow_unsafe: false,
            pgo_profile: None,
            names_oracle: engine_names::NamesOracle::Off,
            driver: None,
            block_scopes: blaze_scope::surface::BlockScopes::Modules,
        }
    }

    /// Resolves `--target <TRIPLE>` (defaulting to the host triple when omitted).
    pub(crate) fn target_triple(&self) -> Result<graph::TargetTriple, CliError> {
        match self.active_target.or_else(|| self.targets.first().copied()) {
            Some(target) => Ok(target),
            None => graph::TargetTriple::resolve(self.target),
        }
    }

    pub(crate) fn targets(&self) -> &[graph::TargetTriple] {
        self.targets.as_slice()
    }

    pub(crate) fn multi_target_count(&self) -> usize {
        self.targets.len().max(1)
    }

    /// Formats the invoked subcommand plus relevant target, safety, and passthrough arguments
    /// (without a leading `"blaze "`) for actionable remedy hints.
    pub(crate) fn rerun_command_in<'f>(&self, frame: &'f Frame) -> &'f str {
        let sub = if self.subcommand.is_empty() { "check" } else { self.subcommand };
        let has_extra = self.dir.is_some()
            || self.offline
            || self.manifest_path.is_some()
            || !self.packages.is_empty()
            || self.select.package.is_some()
            || self.test_lib
            || self.test_doc
            || self.test_fail_fast.is_some()
            || !self.test_targets.is_empty()
            || !self.test_bins.is_empty()
            || self.select.bin.is_some()
            || self.output.is_some()
            || self.out_dir.is_some()
            || self.target.is_some()
            || self.jit
            || self.aot_experimental
            || self.lto_mode.is_some()
            || self.opt_all
            || self.compile_all
            || self.bundle.is_some()
            || self.failure_policy.is_some()
            || self.live
            || self.no_reflect_patches
            || !self.program.is_empty();
        if !has_extra {
            return frame.alloc_str(sub);
        }
        let mut out = blaze_own::String::new_in(frame);
        out.push_str(sub);
        if let Some(dir) = self.dir {
            push_shell_arg(&mut out, dir);
        }
        if self.offline {
            out.push_str(" --offline");
        }
        if let Some(manifest) = self.manifest_path {
            out.push_str(" --manifest-path");
            push_shell_arg(&mut out, manifest);
        }
        if !self.packages.is_empty() {
            for &pkg in &self.packages {
                out.push_str(" -p");
                push_shell_arg(&mut out, pkg);
            }
        } else if let Some(pkg) = self.select.package {
            out.push_str(" -p");
            push_shell_arg(&mut out, pkg);
        }
        if self.test_lib {
            out.push_str(" --lib");
        }
        if self.test_doc {
            out.push_str(" --doc");
        }
        match self.test_fail_fast {
            Some(blaze_run::plan::FailFast::On) => out.push_str(" --fail-fast"),
            Some(blaze_run::plan::FailFast::Off) => out.push_str(" --no-fail-fast"),
            None => {}
        }
        for &target in &self.test_targets {
            out.push_str(" --test");
            push_shell_arg(&mut out, target);
        }
        if !self.test_bins.is_empty() {
            for &bin in &self.test_bins {
                out.push_str(" --bin");
                push_shell_arg(&mut out, bin);
            }
        } else if let Some(bin) = self.select.bin {
            out.push_str(" --bin");
            push_shell_arg(&mut out, bin);
        }
        if let Some(output) = self.output {
            out.push_str(" -o");
            push_shell_arg(&mut out, output);
        }
        if let Some(dir) = self.out_dir {
            out.push_str(" --out-dir");
            push_shell_arg(&mut out, dir);
        }
        if self.targets.len() > 1 {
            for target in &self.targets {
                out.push_str(" --target");
                push_shell_arg(&mut out, target.as_str());
            }
        } else if let Some(target) = self.target {
            out.push_str(" --target");
            push_shell_arg(&mut out, target);
        }
        if let Some(emit) = self.emit {
            out.push_str(" --emit=");
            out.push_str(emit.cli_str());
        } else {
            if self.jit {
                out.push_str(" --jit");
            }
            if self.aot_experimental {
                out.push_str(" --aot-experimental");
            }
            if self.compile_all {
                out.push_str(" --compile-all");
            }
            if let Some(scope) = self.bundle {
                out.push_str(" --bundle=");
                out.push_str(scope.as_str());
            }
        }
        if let Some(policy) = self.failure_policy {
            out.push_str(" --on-failure=");
            out.push_str(policy.as_str());
        }
        if let Some(lto) = self.lto_mode {
            out.push_str(" --lto=");
            out.push_str(lto.as_str());
        }
        if self.opt_all {
            out.push_str(" --opt-all");
        }
        if self.live {
            out.push_str(" --live");
        }
        if self.no_reflect_patches {
            out.push_str(" --no-reflect-patches");
        }
        if !self.program.is_empty() {
            out.push_str(" --");
            for &arg in &self.program {
                push_shell_arg(&mut out, arg);
            }
        }
        frame.alloc_str(out.as_str())
    }
}

pub(crate) fn parse_power(word: &str) -> Result<crate::cores::PowerMode, CliError> {
    blaze_cli_core::env::parse_power(word).map_err(CliError::Usage)
}

pub(crate) fn acquire_swarm_workers(
    flags: &Flags<'_>,
    home: Option<&std::path::Path>,
) -> Result<SwarmWorkerLease, CliError> {
    use crate::cores;
    use core::num::{NonZeroU32, NonZeroUsize};

    let total = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN);
    let is_ci = env_var("CI")?.is_some_and(|v| !v.is_empty());
    let has_display = cfg!(target_os = "linux")
        && (env_var("DISPLAY")?.is_some_and(|v| !v.is_empty())
            || env_var("WAYLAND_DISPLAY")?.is_some_and(|v| !v.is_empty()));
    let setting = cores::parse(env_var(cores::VAR)?.as_deref().map(std::ffi::OsStr::new))
        .map_err(|_| CliError::Usage("BLAZE_CORES takes all or a positive integer"))?;
    let host_env = cores::detect_host_environment(total, is_ci, has_display);
    let plan = crate::cores::Cores::resolve_power(flags.power, host_env, setting);
    let _ = crate::cores::apply_power_plan(&plan);
    let budget = NonZeroU32::new(u32::try_from(plan.budget.get()).unwrap_or(u32::MAX))
        .unwrap_or(NonZeroU32::MIN);
    let requested = flags.workers.unwrap_or(budget).min(budget);
    if !cfg!(any(target_os = "macos", target_os = "linux", windows)) {
        return Ok(SwarmWorkerLease::unreserved(requested));
    }
    let Some(home) = home else { return Err(CliError::Store(crate::store::StoreFailure::NoHome)) };
    std::fs::create_dir_all(home).map_err(CliError::Fs)?;
    let slots = crate::cpu_slots::MachineCpuSlots::acquire_up_to(
        home,
        crate::cpu_slots::SlotLimits {
            max_slots: u32::try_from(host_env.total_cores.get()).unwrap_or(u32::MAX),
            max_poll_rounds: 100,
        },
        requested,
    )
    .map_err(CliError::CpuSlots)?;
    Ok(SwarmWorkerLease::reserved(slots))
}

/// Every byte of the command's global heap counted by blaze-mem (rule 50, one memory measure):
/// what `Global` holds is the `memory held` row's "global heap outside tags", and on macOS the
/// malloc zones' committed bytes are "global allocator committed" (blaze-mem counted.rs).
#[global_allocator]
static HEAP: blaze_mem::counted::Counted = blaze_mem::counted::Counted;

pub(crate) use blaze_tool_rt::BLAZE_VERSION;

/// Formats `blaze-<version>` into a NUL-terminated fixed buffer fitting within `max_bytes`
/// (31 bytes for macOS XNU `pbi_name`, 15 bytes for Linux `TASK_COMM_LEN - 1`).
///
/// When `blaze-<version>` exceeds `max_bytes` (e.g. calver `0.20261128.0` on Linux's 15-byte
/// `comm` limit), compacts a leading `0.20` prefix so `0.20261128.0` becomes `blaze-261128.0`
/// (14 bytes, preserving year, month, day, and patch instead of truncating the day/patch).
#[cfg(test)]
const fn build_process_name(version: &str, max_bytes: usize) -> [u8; 64] {
    let mut out = [0u8; 64];
    let limit = if max_bytes < 63 { max_bytes } else { 63 };
    let prefix = b"blaze-";
    let bytes = version.as_bytes();
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && matches!(bytes[start], b' ' | b'\t' | b'\r' | b'\n') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b' ' | b'\t' | b'\r' | b'\n') {
        end -= 1;
    }
    // Strip leading `v` if present (`v0.2` -> `0.2`, `v0.20261128.0` -> `0.20261128.0`).
    if end - start >= 2 && bytes[start] == b'v' && bytes[start + 1].is_ascii_digit() {
        start += 1;
    }
    if prefix.len() + (end - start) > limit
        && end - start >= 5
        && bytes[start] == b'0'
        && bytes[start + 1] == b'.'
        && bytes[start + 2] == b'2'
        && bytes[start + 3] == b'0'
        && bytes[start + 4].is_ascii_digit()
    {
        start += 4;
    }
    {
        let mut written = 0usize;
        let mut i = 0usize;
        while i < prefix.len() && written < limit {
            out[written] = prefix[i];
            written += 1;
            i += 1;
        }
        let mut j = start;
        while j < end && written < limit {
            let b = bytes[j];
            j += 1;
            if b != 0 {
                out[written] = b;
                written += 1;
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
#[cfg(test)]
const PROCESS_NAME_MAX: usize = 15;
#[cfg(not(target_os = "linux"))]
#[cfg(test)]
const PROCESS_NAME_MAX: usize = 31;

#[cfg(test)]
const PROCESS_NAME_BYTES: [u8; 64] = build_process_name(BLAZE_VERSION, PROCESS_NAME_MAX);

#[cfg(test)]
#[cfg_attr(target_os = "macos", expect(unsafe_code, reason = "pthread_setname_np reads a live C string"))]
fn set_versioned_process_name() {
    if let Ok(name) = core::ffi::CStr::from_bytes_until_nul(&PROCESS_NAME_BYTES) {
        #[cfg(target_os = "linux")]
        let _ = rustix::thread::set_name(name);
        #[cfg(not(target_os = "linux"))]
        {
            #[cfg(target_os = "macos")]
            // SAFETY: name is a valid NUL-terminated process name.
            let _ = unsafe { libc::pthread_setname_np(name.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod process_name_tests {
    use super::build_process_name;

    fn as_str(buf: &[u8; 64]) -> &str {
        core::ffi::CStr::from_bytes_until_nul(buf).expect("nul-terminated").to_str().expect("utf8")
    }

    #[test]
    fn process_name_includes_full_version_on_macos_and_compacts_calver_on_linux() {
        assert_eq!(as_str(&build_process_name("0.2", 31)), "blaze-0.2");
        assert_eq!(as_str(&build_process_name("v0.2", 15)), "blaze-0.2");
        assert_eq!(as_str(&build_process_name("0.2\n", 15)), "blaze-0.2");
        assert_eq!(as_str(&build_process_name("0.2-dev\n", 31)), "blaze-0.2-dev");
        assert_eq!(as_str(&build_process_name("0.20261128.0", 31)), "blaze-0.20261128.0");
        assert_eq!(as_str(&build_process_name("v0.20261128.0", 31)), "blaze-0.20261128.0");
        assert_eq!(as_str(&build_process_name("0.20261128.0", 15)), "blaze-261128.0");
        assert_eq!(as_str(&build_process_name("0.2.0", 15)), "blaze-0.2.0");
    }
}

/// Prints the single-line `blaze <MAJOR.MINOR> (<date>, <rev>, <toolchain>)` banner to `out`.
pub(crate) fn print_blaze_version(out: &mut dyn std::io::Write) -> Result<(), CliError> {
    print_blaze_version_inner(out, None)
}

/// Prints the single-line `blaze <MAJOR.MINOR> (..., on-failure=<keep-going|fail-fast>)` banner
/// for `blaze build` and `blaze test` so the active failure-abort policy is always explicit.
pub(crate) fn print_blaze_version_with_policy(
    out: &mut dyn std::io::Write,
    policy: crate::code_pool::FailurePolicy,
) -> Result<(), CliError> {
    print_blaze_version_inner(out, Some(policy))
}

fn print_blaze_version_inner(
    out: &mut dyn std::io::Write,
    policy: Option<crate::code_pool::FailurePolicy>,
) -> Result<(), CliError> {
    let ver = BLAZE_VERSION.trim();
    let tc = include_str!("../../../pins/toolchain").trim();
    let [b0, b1, b2, b3] = crate::producers::compiler_source_tag();
    let date = option_env!("BLAZE_BUILD_DATE").filter(|s| !s.is_empty());
    let sha = option_env!("BLAZE_GIT_SHA").filter(|s| !s.is_empty());
    match (date, sha, policy) {
        (Some(d), Some(s), Some(p)) => {
            writeln!(out, "blaze {ver} ({d}, {s}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc}, on-failure={})", p.as_str())?;
        }
        (Some(d), None, Some(p)) => {
            writeln!(out, "blaze {ver} ({d}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc}, on-failure={})", p.as_str())?;
        }
        (None, Some(s), Some(p)) => {
            writeln!(out, "blaze {ver} ({s}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc}, on-failure={})", p.as_str())?;
        }
        (None, None, Some(p)) => {
            writeln!(out, "blaze {ver} (src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc}, on-failure={})", p.as_str())?;
        }
        (Some(d), Some(s), None) => {
            writeln!(out, "blaze {ver} ({d}, {s}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc})")?;
        }
        (Some(d), None, None) => {
            writeln!(out, "blaze {ver} ({d}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc})")?;
        }
        (None, Some(s), None) => {
            writeln!(out, "blaze {ver} ({s}, src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc})")?;
        }
        (None, None, None) => {
            writeln!(out, "blaze {ver} (src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {tc})")?;
        }
    }
    Ok(())
}

/// The exit status of a `check` that found nothing while a stage it is defined to run did not
/// run: not 0, which only a complete check returns (`blaze explain 3`).
pub(crate) const INCOMPLETE: u8 = 3;

/// The exit status of a `check` that found no error in the code it checked while it could not
/// check some items (not_checked/items.rs names each, by cause): a failure, but not of the
/// user's code (`blaze explain 4`). An error found wins: status 1, both summary lines printed.
pub(crate) const UNCHECKED_ITEMS: u8 = 4;

/// The exit statuses `blaze` returns, each with what it means: `blaze explain <status>` prints
/// one, `blaze explain` all.
pub const STATUS_EXPLANATIONS: [(u8, &str); 5] = [
    (0, "check: every stage `check` is defined to run ran and found nothing (run: the program's own status); clean: each folder it printed was removed, or it printed \"nothing to remove\""),
    (1, "check: an error was found, a task failed, or blaze itself failed (its message says which); run: the program's own status; test: a test failed or was not run, the check found errors, or the filters matched no test; clean: a folder was not blaze's, or the disk refused (named), and nothing after it was removed"),
    (3, "check: incomplete: the stages that ran found nothing, but a stage `check` is defined to run is not built yet or did not run whole (a body's borrow check refused, say); the closing line's \"NOT checked\" names which, and a note before it why; not a pass"),
    (4, "check: blaze could not check some items (each named by its cause in the \"not checked because ..\" lines, counted in \"the check is incomplete: blaze could not check N items\"); the code it did check had no error; not a pass"),
    (125, "run and test: blaze did not start the program (the manifest, a finding, a build or the start failed; its message says which); no program returned it; test: blaze stopped serving the suite (its own fault); the summary of outcomes so far is printed above"),
];

/// [`work::CHECK_STAGES`] split: those this command ran, and those it did not: a stage this
/// build does not run, and the names stage when the answer holds no crate's names
/// (`names_held`): never a pass printed over a stage that did not run.
/// `types_whole`: no body said its types were not checked (`print::Shown::types_unchecked`).
/// `borrows_whole`: no body said its borrows were not checked (`print::Shown::borrows_unchecked`);
/// the borrows stage also needs every body's types checked (an ill-typed body is not borrow
/// checked), and is built only with `body_types::BORROWS_ARE_ERRORS` (work.rs `CHECK_STAGES`).
fn check_coverage(names_held: bool, types_whole: bool, borrows_whole: bool, frame: &Frame) -> (guarded::Scratch<&'static str>, guarded::Scratch<&'static str>) {
    { let alloc = frame.arena().alloc();
        let mut ran = guarded::Scratch::new(alloc);
        let mut not = guarded::Scratch::new(alloc);
        for (stage, built, _) in work::CHECK_STAGES {
            match built
                && (names_held || stage != work::NAMES_STAGE)
                && (types_whole || stage != work::TYPES_STAGE)
                && ((types_whole && borrows_whole) || stage != work::BORROWS_STAGE)
            {
                true => ran.push(stage),
                false => not.push(stage),
            }
        }
        (ran, not)
    }
}

#[cfg(test)]
mod tests {
    use super::{Choice, CliError, View, engine_check, engine_store, fetch, fix, graph, home, lints, print, toolchain, work};
    use crate::phases::Phases;
    use blaze_own::cap::VecInCompat;
    use blaze_own::Vec;
    use std::fmt::Write as _;
    use std::path::Path;

    const MANIFEST: &str = "[package]\nname = \"wide\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";
    const MODULES: usize = 40;

    pub(crate) fn try_encode_fixture<'a>(
        kept: &blaze_engine::pages::Kept<'_>,
        alloc: blaze_own::SharedAlloc<'a>,
    ) -> Result<blaze_engine::pages::Encoded<'a>, blaze_engine::pages::PagesError> {
        let built = blaze_engine::pages::try_encode_par(
            kept, None, |_| None, alloc,
            |jobs| blaze_own::Vec::from_iter_in(jobs.iter().map(|job| job.run(alloc)), alloc),
            |jobs| blaze_own::Vec::from_iter_in(jobs.iter().map(|job| job.run(alloc)), alloc),
        )?;
        Ok(built.encoded)
    }

    fn functions(n: usize) -> std::string::String {
        let mut text = std::string::String::new();
        for i in 0..n {
            writeln!(text, "fn f{i:05}() {{}}").expect("format function");
        }
        text
    }

    struct Checked {
        status: Option<u8>,
        errors: u32,
        failures: u32,
        refused: bool,
        ids: std::vec::Vec<(std::string::String, std::string::String)>,
        words: std::vec::Vec<std::string::String>,
        profile: std::string::String,
        rendered: std::string::String,
        engine: Option<engine_check::Checked>,
    }

    impl Checked {
        fn engine(&self) -> &engine_check::Checked {
            self.engine.as_ref().expect("the check ran")
        }

        fn entered(&self, stage: blaze_engine::Stage) -> u32 {
            self.engine().stages[stage.index()].entered
        }

        fn stood(&self) -> bool {
            self.engine().certified && self.engine().entered == 0
        }
    }

    mod check_whole_tests;
    mod draw_tests;
    mod extra_roots_tests;
    mod failed_call_tests;
    mod failed_roots_tests;
    mod fix_tests;
    mod members_tests;
    mod names_records_tests;
    mod names_verified_once_tests;
    pub(crate) mod engine_check_tests;
    mod engine_bases_worktrees_tests;
    mod engine_ready_edit_tests;
    mod names_oracle_tests;
    mod engine_const_macro_body_tests;
    mod engine_body_memory_tests;
    mod engine_body_reads_memory_tests;
    mod engine_body_coverage_tests;
    mod engine_macro_mods_tests;
    mod engine_found_files_tests;
    mod engine_skipped_targets_tests;
    mod engine_script_reads_tests;
    mod engine_script_reads_e2e_tests;
    mod engine_script_hole_tests;
    mod host_tool_facts_tests;
    mod engine_memory_tests;
    mod engine_status_tests;
    mod engine_heads_stop_tests;
    mod engine_phase_mem_tests;
    mod engine_tail_mem_tests;
    mod engine_body_frames_tests;
    mod engine_seeds_tests;
    mod engine_answer_rows_tests;
    mod engine_module_facts_tests;
    mod engine_unnamed_calls_tests;
    mod engine_expansion_tests;
    mod engine_lazy_expansions_tests;
    mod engine_owed_listing_tests;
    mod engine_head_notes_tests;
    mod engine_refusal_causes_tests;
    mod engine_refused_reads_tests;
    mod engine_macro_scope_tests;
    mod engine_builtin_reads_tests;
    mod engine_unit_heads_tests;
    mod engine_unit_files_tests;
    mod engine_member_heads_tests;
    mod engine_body_locals_tests;
    mod engine_borrow_forms_tests;
    mod engine_expansion_heads_tests;
    mod engine_head_cells_tests;
    mod engine_scope_reads_tests;
    mod engine_scope_reads_tables_tests;
    mod engine_edit_rows_tests;
    mod engine_token_keys_tests;
    mod engine_heads_once_tests;
    mod engine_heads_cover_tests;
    mod engine_heads_failed_once_tests;
    mod engine_heads_found_tests;
    mod engine_heads_split_tests;
    mod engine_body_facts_tests;
    mod engine_run_answer_tests;
    mod world_run;
    mod world_comptime;
    mod engine_listing_record_tests;
    mod engine_owners_once_tests;
    mod engine_plan_answer_tests;
    mod engine_workers_equal_tests;
    mod engine_meter_tests;
    mod include_data_tests;
    mod include_outside_tests;
    mod lint_holes_tests;
    mod lints_tests;
    mod owners_tests;
    mod refused_targets_tests;
    mod run_records_in_place_tests;
    mod script_features_record_tests;
    mod signature_grain_tests;
    mod stale_facts_tests;
    mod port_c_tests;

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().expect("fixture file parent")).expect("fixture directory");
        std::fs::write(file, text).expect("fixture file");
    }

    pub(crate) const SHELF_CFG: &[(&str, Option<&str>)] = &[
        ("panic", Some("unwind")),
        ("target_arch", Some(match graph::TargetTriple::host() {
            Some(target) => target.target_arch(),
            None => "aarch64",
        })),
        ("target_os", Some("macos")),
        ("target_pointer_width", Some("64")),
        ("unix", None),
    ];

    fn shelf(home: &Path) -> blaze_toolchain::ToolchainId {
        install_shelf(home, blaze_world::fixture::shelf(
            graph::TRIPLE, blaze_world::fixture::STD, SHELF_CFG, blaze_own::testing::heap().alloc(),
        ))
    }

    fn lang_shelf(home: &Path) -> blaze_toolchain::ToolchainId {
        install_shelf(home, blaze_world::fixture::shelf_with_langs(
            graph::TRIPLE, blaze_world::fixture::STD, SHELF_CFG, blaze_own::testing::heap().alloc(),
        ))
    }

    fn install_shelf(home: &Path, (id, files): (blaze_toolchain::ToolchainId, std::vec::Vec<(std::string::String, std::vec::Vec<u8>)>)) -> blaze_toolchain::ToolchainId {
        for (name, bytes) in files {
            let path = home.join(toolchain::SHELF).join(name);
            std::fs::create_dir_all(path.parent().expect("shelf file parent")).expect("shelf directory");
            std::fs::write(path, bytes).expect("shelf file");
        }
        id
    }

    fn check(root: &Path) -> Checked {
        check_view::<fix::Atomic>(root, View::Person, None)
    }

    fn check_view<W: fix::Writer + Default>(root: &Path, view: View, fix: Option<&[&str]>) -> Checked {
        check_opts::<W>(root, view, fix)
    }

    fn check_opts<W: fix::Writer + Default>(
        root: &Path, view: View, fix: Option<&[&str]>,
    ) -> Checked {
        check_drawn::<W>(root, view, fix, false)
    }

    fn check_each(root: &Path, view: View) -> Checked {
        check_drawn::<fix::Atomic>(root, view, None, true)
    }

    fn check_drawn<W: fix::Writer + Default>(
        root: &Path, view: View, fix: Option<&[&str]>, each: bool,
    ) -> Checked {
        let (first, applied) = engine_check_tests::with_opts_at(root, 1, false, |opts| {
            check_once::<W>(root, opts, view, fix, each)
        });
        if !applied {
            return first;
        }
        let (mut second, _) = engine_check_tests::with_opts_at(root, 1, false, |opts| {
            check_once::<W>(root, opts, view, None, each)
        });
        second.rendered = first.rendered + &second.rendered;
        second
    }

    fn check_with_opts(root: &Path, opts: engine_check::Opts<'_>, view: View) -> Checked {
        check_once::<fix::Atomic>(root, opts, view, None, false).0
    }

    fn check_once<'f, W: fix::Writer + Default>(
        root: &Path, opts: engine_check::Opts<'f>, view: View, fix: Option<&[&str]>, each: bool,
    ) -> (Checked, bool) {
        let frame = opts.frame;
        let mut phases = engine_check_tests::boxed(crate::phases::Phases::new);
        let shown_path = frame.alloc_str(root.to_str().expect("fixture path"));
        let mut shown = print::Shown::new(blaze_report::frame::Caps::LINES, view, shown_path, frame);
        shown.each = each;
        let mut out = std::vec::Vec::new();
        let mut err = std::vec::Vec::new();
        let checked = engine_check::check(root, opts, &mut shown, &mut phases, &mut out, &mut err)
            .unwrap_or_else(|error| panic!("check: {error:?}"));
        if let Some(selectors) = fix {
            match fix::apply(root, &W::default(), &shown.listed, selectors, frame)
                .unwrap_or_else(|error| panic!("check --fix: {error:?}"))
            {
                Ok(_) => return (checked_from(root, &shown, checked, &out), true),
                Err(_) => return (Checked {
                    status: Some(1), errors: 0, failures: 0, refused: true,
                    ids: std::vec::Vec::new(), words: std::vec::Vec::new(),
                    profile: std::string::String::new(),
                    rendered: std::string::String::from_utf8_lossy(&out).into_owned(),
                    engine: None,
                }, false),
            }
        }
        (checked_from(root, &shown, checked, &out), false)
    }

    fn checked_from(
        root: &Path, shown: &print::Shown<'_>, checked: engine_check::Checked, out: &[u8],
    ) -> Checked {
        Checked {
            status: Some(checked.status),
            errors: shown.counts.errors,
            failures: shown.counts.failures,
            refused: false,
            ids: shown.listed.iter().map(|l| (l.code().to_owned(), l.id.as_str().to_owned())).collect(),
            words: shown.listed.iter().map(|l| std::string::String::from_utf8_lossy(l.words).into_owned()).collect(),
            profile: std::fs::read_to_string(root.join(print::PROFILE)).unwrap_or_default(),
            rendered: std::string::String::from_utf8_lossy(out).into_owned(),
            engine: Some(checked),
        }
    }
}
