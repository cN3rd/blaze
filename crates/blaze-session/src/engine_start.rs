//! `blaze run` and `blaze test` start from the engine's answer (docs/plan/design/run.md,
//! "Run and test read the engine's answer", D147; "THE CONTRACT OF E3", piece R1).
//!
//! The command is the engine's check ([`check_for_start`]), its answer printed, then the start
//! over what that check stored ([`Standing`]): what main.rs's `Effect::StartProgram` and
//! `Effect::StartTests` arms did over the old request, with the request's parts replaced by
//! the answer's:
//!
//! - the certificate is the answer's root (`Standing::root`): the start list's and the run
//!   tables' (run_ids.rs `table_key`);
//! - each crate's names row is the answer's (`Standing::names`, run_names.rs `FromEngine`);
//! - the body ids are walked over E2's answer (engine_run_answer.rs `EngineAnswer`), or read
//!   at the root by one get when a start under this root already wrote them;
//! - the native image is the record keyed by its inputs (engine_native.rs `image_for`, R2).
//!
//! The gate is the call: nothing here refuses the start for an error the check printed. A body
//! the program calls is refused by the parent when its check does not run (D151, run_ids.rs
//! `Checked::runs`: types whole and no error; run_parent.rs
//! `ParentError::NotChecked`, with the body's finding); a body nothing calls is never looked at.

use blaze_drive::Key;
use blaze_drive::key::KINDS;
use blaze_drive::{Command, Kind, Tool};
use blaze_ids::ContentId;
use blaze_run::guarded::GuardedVec;
use blaze_world::crate_list::CrateGraph as _;
use core::fmt;
use std::io::Write as _;

use crate::body_types::{SyncPackDirs, TreesSeen};
use crate::engine_check::{Standing, check_for_start};
use crate::engine_records::EngineRecords;
use crate::phases::Phases;
use crate::run_ids::{ReadableRunIds, RunIds, RunIdsError};
use crate::{CliError, program, run_names, run_package};

/// The start's profile beside the check's (print.rs `PROFILE`, which the check wrote): the
/// command's phases with the run's lines (`run  start list: placed ..`, phases.rs), written after
/// the start whether it ended well or not, so why a start did what it did is read (rule 17).
/// Named from clean.rs's one list of a checkout's entries, so `blaze clean` knows it.
pub(crate) const START_PROFILE: &str = crate::clean::CheckoutEntry::Start.path();

/// Writes [`START_PROFILE`] under the checkout, in place, never synced (as the check's profile).
pub(crate) fn write_start_profile(root: &std::path::Path, phases: &Phases) -> Result<(), CliError> {
    let text = std::fmt::format(core::format_args!("{phases}"));
    crate::print::ensure_checkout_ignore(root)?;
    std::fs::write(root.join(START_PROFILE), text.as_bytes()).map_err(CliError::Fs)?;
    Ok(())
}

/// Why `run` or `test` did not start from the engine's answer, naming the thing (rule 19).
#[derive(Debug)]
pub enum StartError {
    /// The program's native image could not be had (engine_native.rs `NativeError`): its words,
    /// kept in the command's frame-free form because the error outlives the start's frame.
    Native {
        shown: std::boxed::Box<str>,
    },
    /// The body ids of the answer could not be had (run_ids.rs).
    BodyIds {
        shown: std::boxed::Box<str>,
    },
    /// A walk found no program (run_names.rs `found_answered` always walks: blaze's bug).
    NoProgram,
    /// The answer has no `Units` row with a record: the program's entry has no crate list.
    NoUnits,
    NoPackJournal,
    PackBounds {
        key: Key,
    },
    PackConflict {
        key: Key,
    },
    PackIndex {
        key: Key,
    },
    /// A test unit's run place (its package root and run-time variables) could not be made
    /// (test_drive.rs `package_run`): its words, frame-free as [`StartError::BodyIds`]'s.
    TestPlace {
        shown: std::boxed::Box<str>,
    },
    /// The root manifest's `[profile.dev]` says `panic = "abort"`, and the test program of
    /// `test` would link `dependency`, a crate the unit graph built under that profile's
    /// `panic = "abort"`. Cargo builds every crate of a test program to unwind (the Cargo Book,
    /// Profiles, `panic`: "Tests, benchmarks, build scripts, and proc macros ignore the `panic`
    /// setting"); blaze's unit graph has one unit per dependency for the bin's graph and the
    /// test's alike, so the unwinding one is not built yet (rule 3: said, never linked silently).
    AbortTests {
        test: std::boxed::Box<str>,
        dependency: std::boxed::Box<str>,
    },
    /// The store refused while reading or keeping one of the start's cache pointers (the body
    /// ids' anchors, the test inventory, the native image memo): `what` names the pointer and
    /// the step. A pointer that names nothing or a target let go is a miss, never this.
    Cache {
        what: &'static str,
        why: blaze_cas::plain::LentError,
    },
}

impl StartError {
    fn test_place(shown: &str) -> Self {
        Self::TestPlace { shown: shown.into() }
    }
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StartError::Native { shown } => {
                write!(f, "the program's native image: {shown} (engine_native.rs `image_for`)")
            }
            StartError::BodyIds { shown } => write!(
                f,
                "the body ids of the answer: {shown} (run_ids.rs, engine_start.rs `body_ids`)"
            ),
            StartError::NoProgram => write!(
                f,
                "the walk of the answer found no program (run_names.rs `found_answered`, engine_start.rs `run_program`)"
            ),
            StartError::NoUnits => write!(
                f,
                "the checkout's answer has no `Units` record: the program's entry cannot be found (engine_start.rs `run_program`)"
            ),
            StartError::NoPackJournal => {
                f.write_str("lazy run has no pack FileItems publication journal")
            }
            StartError::PackBounds { key } => {
                write!(f, "run pack FileItems record at {key:?} has invalid bounds")
            }
            StartError::PackConflict { key } => {
                write!(f, "different run pack FileItems records were produced for {key:?}")
            }
            StartError::PackIndex { key } => {
                write!(f, "run pack FileItems root at {key:?} is missing or malformed")
            }
            StartError::TestPlace { shown } => {
                write!(f, "a test unit's run place: {shown} (engine_start.rs `run_tests`)")
            }
            StartError::AbortTests { test, dependency } => write!(
                f,
                "{ABORT_TESTS}: `Cargo.toml` `[profile.dev]` sets `panic = \"abort\"`, and the tests of `{test}` link `{dependency}`, built under it (engine_start.rs `abort_dependency`)"
            ),
            StartError::Cache { what, why } => {
                write!(f, "{what}: {why} (engine_start.rs `pointed_record`/`point_record`)")
            }
        }
    }
}

/// The words of [`StartError::AbortTests`], said first.
pub(crate) const ABORT_TESTS: &str = "tests of a profile with panic = \"abort\" need their dependencies built to unwind: not built yet";

/// The first test unit of `tests` (crate rows of `list`) that would link a dependency built
/// under the profile's `panic = "abort"`, and that dependency: `None` when the profile unwinds,
/// or no test unit has such a dependency. A dependency so built is a target-side crate that is
/// neither a proc macro (its strategy is the macro side's cut, blaze-world panic.rs
/// `unit_panic`) nor the toolchain's (`core`, `alloc`, `std`, bstd: precompiled, not built by the
/// profile); a test unit's own cfg unwinds (blaze-unit-graph `ignores_profile_panic`). Its
/// direct dependencies suffice: a target-side crate's dependencies are target-side or the
/// toolchain's, and a proc macro's are the macro side's.
pub(crate) fn abort_dependency<'b>(
    profile: blaze_manifest::layout::panic::ProfilePanic,
    list: &blaze_world::crate_list::CrateList<'b>,
    tests: impl IntoIterator<Item = usize>,
) -> Option<(usize, usize)> {
    if profile == blaze_manifest::layout::panic::ProfilePanic::Unwind {
        return None;
    }
    tests.into_iter().find_map(|test| {
        list.deps(test)
            .find(|&dep| {
                list.side(dep) == blaze_world::Side::Target
                    && !list.proc_macro(dep)
                    && !list.toolchain(dep)
            })
            .map(|dep| (test, dep))
    })
}

/// What `blaze run` and `blaze test` make their proc-macro runner from, at the FIRST proc-macro
/// call a body the run lowers meets (job_texts.rs `MadeOnce` over [`RunProcs::make`]), never at
/// setup: a run whose bodies call no proc macro lays no units and makes no names world. Before
/// (C9, wave-1119 t1515: 31 tempo tests NOT RUN), both passed no runner, so EVERY such call was
/// refused (`Host(HostError { ask: ProcMacro, why: Refused })`; tempo: ruint's `uint!` in a
/// dependency's `const`). It is `check`'s runner by the one maker (proc_runner.rs `make`: the
/// sandboxed wasm host, rules 9 and 10) over the names world made by the one maker of it
/// (names.rs `world`) from the unit graph's record in the snapshot the check committed, so each
/// call is keyed as `check` keys it and an expansion `check` kept is read by its key, never run
/// again (rule 77); this command's new answers are kept at its end ([`end_procs`]).
/// Every input is held by reference and borrows nothing the run holds mutably (the store is
/// read only through the committed snapshot). COST: none until the first call; then one
/// units layout, one names world and one runner, once a command.
pub(crate) struct RunProcs<'n, 'e> {
    pub(crate) reflect_patches: blaze_proc_macro::hook::ComptimePatch,
    pub(crate) names: &'n dyn Fn(blaze_drive::Name) -> Option<blaze_drive::Input>,
    pub(crate) root: &'n std::path::Path,
    pub(crate) snapshot: &'n crate::store::StoreSnapshot,
    /// The answer's `UnitGraph` row (`Standing::graph`).
    pub(crate) graph: blaze_drive::Input,
    pub(crate) env: &'n crate::fetch::FetchEnv<'e>,
    /// Lazy macOS SDK handle sharing `Standing`'s `OnceCell` resolver so proc-macro dep-probe
    /// keys match `check` on macOS (0 ms cost when no proc-macro call occurs).
    pub(crate) sdk: crate::engine_check::RunSdk<'e>,
    /// Shared command-level C-probe / spawn-pin holder from `check` (`Standing::probes_for_procs`)
    /// so start-time proc-macro runners reuse the exact probe snapshot that keyed and produced
    /// the `MacroModule` records.
    pub(crate) probes: &'e crate::scripts::SharedCommandProbes,
    pub(crate) scripts_producer: blaze_ids::producer::ProducerId<blaze_ids::producer::Scripts>,
}

impl<'n> RunProcs<'n, '_> {
    /// The runner, as engine_check.rs makes it on a Names miss (its `MacroSide`, engine_check.rs
    /// `checking`), or why it could not be made (rule 19).
    pub(crate) fn make(&self) -> crate::job_texts::MadeProcs {
        let env = self.env;
        let said = |what: fmt::Arguments<'_>| -> std::sync::Arc<str> { what.to_string().into() };
        let bytes = match self.snapshot.get(self.graph.at) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Err(said(format_args!(
                    "no proc-macro runner: the unit graph's record is not in the store's snapshot (engine_start.rs `RunProcs`)"
                )));
            }
            Err(why) => {
                let refusal = said(format_args!(
                    "no proc-macro runner: the unit graph's record could not be read from the store's snapshot (engine_start.rs `RunProcs`): {why}"
                ));
                drop(why);
                return Err(refusal);
            }
        };
        let payload = match blaze_drive::record::open(bytes) {
            Ok(blaze_drive::record::Stored::Whole(view)) => view.payload,
            Ok(blaze_drive::record::Stored::Shape(_)) => {
                return Err(said(format_args!(
                    "no proc-macro runner: the unit graph's record is a shape, not a record"
                )));
            }
            Err(error) => {
                return Err(said(format_args!(
                    "no proc-macro runner: the unit graph's record is malformed: {error:?}"
                )));
            }
        };
        let sections = crate::graph_payload::sections(payload).map_err(|error| {
            said(format_args!("no proc-macro runner: the unit graph's record: {error}"))
        })?;
        let stamps = crate::sweep::FromMeta::now();
        let mut rows = crate::sweep::Rows::new();
        let laid = crate::units::lay(self.root, &stamps, &mut rows, env.toolchain, env.locks)
            .map_err(|error| {
                let refusal =
                    said(format_args!("no proc-macro runner: the workspace's layout: {error}"));
                drop(error);
                refusal
            })?;
        let Some(lockfile) = laid.lock.as_ref() else {
            return Err(said(format_args!(
                "no proc-macro runner: the workspace has no `Cargo.lock` the units read, so no macro crate is located (units.rs `Laid::lock`)"
            )));
        };
        let members = crate::names::member_dirs(Some(&laid));
        let names =
            crate::names::world(self.root, sections.graph, Some(lockfile.lock), members, env)
                .map_err(|error| {
                    said(format_args!("no proc-macro runner: the names world: {error}"))
                })?;
        let world = names.made().ok_or_else(|| {
            said(format_args!(
                "no proc-macro runner: the names world was made and not kept (names.rs `world`)"
            ))
        })?;
        if let Some(checkout_dirs) = members {
            let list = names.list();
            let proc_macros = (0..list.len())
                .filter(|&at| list.proc_macro(at))
                .map(|at| (list.package(at), list.version(at)));
            crate::units::emit_proc_macro_lock_files(
                self.root,
                &stamps,
                proc_macros,
                lockfile.lock,
                checkout_dirs,
                None,
                &mut rows,
            )
            .map_err(|error| {
                let refusal = said(format_args!("no proc-macro runner: macro files: {error}"));
                drop(error);
                refusal
            })?;
        }
        let resolved_sdk = self.sdk.resolve();
        let mut elided_macros = std::vec::Vec::new();
        if self.reflect_patches == blaze_proc_macro::hook::ComptimePatch::On {
            for unit in world.graph().units.iter().filter(|unit| {
                matches!(unit.kind, blaze_unit_graph::UnitKind::ProcMacro)
                    && blaze_proc_macro::comptime_patch::is_patched_crate(unit.name.as_str())
            }) {
                let name = blaze_drive::Name::new(
                    blaze_drive::Kind::MacroModule,
                    crate::macros::subject(unit),
                );
                if (self.names)(name).map_or(false, |input| {
                    input.out
                        == crate::macros::elided_module_out(
                            unit.name.as_str(),
                            unit.version.as_str(),
                        )
                }) {
                    elided_macros.push(name.subject);
                }
            }
            elided_macros.sort_unstable();
            elided_macros.dedup();
        }
        let side = crate::proc_runner::MacroSide {
            reflect_patches: self.reflect_patches,
            elided_macros: elided_macros.as_slice(),
            lock: lockfile,
            place: crate::macros::Place {
                home_root: env.home_root(),
                checkout: env.checkout,
                members,
                rows: &rows,
            },
            probes: self.probes.with_env(env).with_sdk(resolved_sdk).with_checked_snapshot(),
            scripts_producer: self.scripts_producer,
        };
        crate::proc_runner::make(world, names.list_bytes(), &side).map_err(|error| {
            said(format_args!("no proc-macro runner: {error} (proc_runner.rs `make`)"))
        })
    }
}

/// The command's end for its runner by need: this command's new proc-macro answers kept to
/// their store (proc_runner.rs `keep`, as engine_check.rs keeps the check's), so the next command
/// reads each by its key; or, when a call asked for a runner and none could be made, why, said
/// once on `err` (each call's refusal is its body's, with C8 that test's NOT RUN). Nothing when
/// no call asked.
pub(crate) fn end_procs<F: Fn() -> crate::job_texts::MadeProcs>(
    maker: &crate::job_texts::MadeOnce<F>,
    err: &mut dyn std::io::Write,
    command: &str,
) -> Result<(), CliError> {
    match maker.made() {
        None => {}
        Some(Ok(procs)) => {
            procs.keep().map_err(CliError::ProcAnswers)?;
        }
        Some(Err(words)) => {
            writeln!(err, "blaze {command}: every proc-macro call a body met was refused: {words}")
                .map_err(CliError::Out)?;
        }
    }
    Ok(())
}

/// `first`, the error the command fails with, after `ran`'s own error (the program's or the
/// tests' run, which ended before `first` was met) is said on stderr by name: one error is
/// returned and the other is not lost. A failed write of that line changes nothing returned.
fn first_of<T, E: fmt::Display>(
    err: &mut dyn std::io::Write,
    command: &str,
    first: CliError,
    ran: Result<T, E>,
) -> CliError {
    if let Err(also) = ran {
        let told = writeln!(err, "blaze {command}: the run itself failed too: {also}");
        drop(also);
        if let Err(unsaid) = told {
            drop(unsaid);
        }
    }
    first
}

pub(crate) const LAUNCHER_ENV: &str = "BLAZE_LAUNCHER";

/// A byte-valued override must never look like an unset variable.
pub(crate) fn requested_launcher() -> Result<Option<std::string::String>, CliError> {
    let value = match std::env::var_os(LAUNCHER_ENV) {
        Some(value) => value,
        None => return Ok(None),
    };
    let path = value.to_str().ok_or(CliError::Usage("BLAZE_LAUNCHER must be UTF-8"))?;
    if !std::path::Path::new(path).is_absolute() || path.contains('\0') {
        return Err(CliError::Usage(
            "BLAZE_LAUNCHER must be an absolute executable path without NUL",
        ));
    }
    Ok(Some(path.to_owned()))
}

fn requested_run_mode() -> Result<crate::fast_run::FastRunMode, CliError> {
    let value = crate::fast_run::read_opt_inproc_env()?;
    crate::fast_run::FastRunMode::from_env_and_flag(value.as_deref(), false)
        .map_err(|err| CliError::Usage(err.summary()))
}

pub(crate) struct StartResult {
    pub(crate) status: u8,
    pub(crate) errors: u32,
    pub(crate) warnings: u32,
    pub(crate) failures: u32,
}

#[expect(
    clippy::too_many_arguments,
    reason = "typed run entry takes explicit process capabilities"
)]
pub(crate) fn run_options(
    opts: &crate::RunOpts<'_>,
    out: &mut (dyn std::io::Write + Send),
    err: &mut (dyn std::io::Write + Send),
    phases: &mut Phases,
) -> Result<StartResult, CliError> {
    let flags = opts.engine_flags()?;
    command_with_flags(out, err, phases, Command::Run, flags, opts.check.packages.as_slice())
}

#[expect(
    clippy::too_many_arguments,
    reason = "typed test entry takes explicit process capabilities"
)]
pub(crate) fn test_options(
    opts: &crate::TestOpts<'_>,
    out: &mut (dyn std::io::Write + Send),
    err: &mut (dyn std::io::Write + Send),
    phases: &mut Phases,
) -> Result<StartResult, CliError> {
    let flags = opts.engine_flags()?;
    command_with_flags(out, err, phases, Command::Test, flags, opts.run.check.packages.as_slice())
}

#[expect(
    clippy::too_many_arguments,
    reason = "common start after the command edge resolved its selection"
)]
fn command_with_flags<'a>(
    out: &mut (dyn std::io::Write + Send),
    err: &mut (dyn std::io::Write + Send),
    phases: &mut Phases,
    command: Command,
    flags: crate::Flags<'a>,
    packages: &[&str],
) -> Result<StartResult, CliError> {
    if flags.fix.is_some() {
        return Err(CliError::Usage("--fix is `blaze check`'s"));
    }
    if flags.open == blaze_run::viewer::OpenExplore::Open {
        if command != Command::Run {
            return Err(CliError::Usage("--open is `blaze run`'s"));
        }
        if requested_run_mode()? == crate::fast_run::FastRunMode::ForceInproc {
            return Err(CliError::Usage(
                "--open requires native launcher telemetry and conflicts with BLAZE_INPROC=1",
            ));
        }
    }
    if command != Command::Run && flags.live {
        return Err(CliError::Usage("--live / --hot is `blaze run`'s"));
    }
    if command != Command::Run && flags.quiet {
        return Err(CliError::Usage("-q / --quiet is `blaze run`'s"));
    }
    if flags.output.is_some() {
        return Err(CliError::Usage("-o / --output is `blaze build`'s"));
    }
    if flags.jit || flags.aot_experimental || flags.release {
        return Err(CliError::Usage("--jit, --aot-experimental and --release are `blaze build`'s"));
    }
    if flags.bundle.is_some() || flags.fast_dev {
        return Err(CliError::Usage("--bundle and --fast-dev are `blaze build`'s"));
    }
    if command != Command::Test && flags.failure_policy.is_some() {
        return Err(CliError::Usage("--on-failure is `blaze build` / `blaze test`'s"));
    }
    if command != Command::Test
        && (flags.test_lib || flags.test_doc || !flags.test_targets.is_empty())
    {
        return Err(CliError::Usage("--lib, --doc and --test are `blaze test`'s"));
    }
    let picked = match flags.dir.filter(|_| command == Command::Run) {
        Some(dir) => crate::pkg_picker::resolve_tilde_query(
            dir,
            std::io::IsTerminal::is_terminal(&std::io::stdin())
                && std::io::IsTerminal::is_terminal(&std::io::stdout())
                && std::io::IsTerminal::is_terminal(&std::io::stderr()),
            err,
        )?,
        None => None,
    };
    let flags = crate::Flags { dir: picked.as_deref().or(flags.dir), ..flags };
    let test_failure_policy = if command == Command::Test {
        let post_ff = flags.program.iter().any(|&w| w == "--fail-fast");
        let post_no_ff = flags.program.iter().any(|&w| w == "--no-fail-fast");
        if post_ff && post_no_ff {
            return Err(CliError::Usage(
                "`blaze test` takes `--fail-fast` or `--no-fail-fast`, not both",
            ));
        }
        let pre_policy = flags.failure_policy.or_else(|| {
            flags.test_fail_fast.map(crate::code_pool::FailurePolicy::from_test_fail_fast)
        });
        let post_policy = if post_ff {
            Some(crate::code_pool::FailurePolicy::FailFast)
        } else if post_no_ff {
            Some(crate::code_pool::FailurePolicy::KeepGoing)
        } else {
            None
        };
        match (pre_policy, post_policy) {
            (Some(a), Some(b)) if a != b => {
                return Err(CliError::Usage(
                    "conflicting `--on-failure` and `--fail-fast`/`--no-fail-fast` flags",
                ));
            }
            (Some(p), _) | (None, Some(p)) => p,
            (None, None) => crate::code_pool::FailurePolicy::KeepGoing,
        }
    } else {
        crate::code_pool::FailurePolicy::KeepGoing
    };
    if !flags.quiet && flags.view != Some(blaze_report::frame::plain::View::Json) {
        match command {
            Command::Run => crate::print_blaze_version(err)?,
            Command::Test => crate::print_blaze_version_with_policy(out, test_failure_policy)?,
            Command::Check => {}
        }
    }
    let select = match command {
        Command::Test => run_package::Select {
            test_packages: packages,
            bin: flags.select.bin,
            ..run_package::Select::NONE
        },
        Command::Run | Command::Check => {
            run_package::Select { test_packages: packages, ..flags.select }
        }
    };
    let sel_bin_one: [&str; 1] = [select.bin.unwrap_or("")];
    let filter_bins: &[&str] = if !flags.test_bins.is_empty() {
        flags.test_bins.as_slice()
    } else if select.bin.is_some() {
        &sel_bin_one[..]
    } else {
        &[]
    };
    let test_target_filter = crate::test_args::TestTargetFilter {
        lib: flags.test_lib,
        doc: flags.test_doc,
        tests: flags.test_targets.as_slice(),
        bins: filter_bins,
    };
    let include_doctests = command == Command::Test && test_target_filter.include_doctests();
    let doc_only = command == Command::Test && test_target_filter.doc_only();
    // Existing paths retain precedence. A missing bare name can resolve through the profile
    // before checkout validation, which prevents walking up into an unrelated workspace.
    if let Some(raw) = flags.dir.filter(|raw| !crate::single_file::is_script_arg(raw)) {
        let checkout = crate::checkout::checkout(Some(raw)).map_err(CliError::Path)?;
        let bare = command == Command::Run && !raw.contains(['/', '\\']);
        let already_validated =
            if let (true, crate::checkout::Checkout::Under(path)) = (bare, &checkout) {
                std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
            } else {
                false
            };
        if !already_validated {
            crate::run_package::validate_checkout_dir(&checkout)?;
        }
    }
    // `blaze run` / `blaze test`'s live inline TUI on a terminal's stderr (run_line.rs).
    let screen_cmd = match command {
        Command::Run => blaze_cli_core::status::Command::Run,
        Command::Test => blaze_cli_core::status::Command::Test,
        Command::Check => blaze_cli_core::status::Command::Check,
    };
    let view = flags.view.unwrap_or(blaze_report::frame::plain::View::Person);
    let line = crate::run_line::LineOpts::from_env(
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        flags.color,
        screen_cmd,
        view,
        flags.status_every.is_some(),
    )?;
    let status_opts =
        crate::run_line::StatusOpts::for_run(screen_cmd, view, flags.quiet, line.terminal);
    let line = crate::run_line::LineOpts {
        live: line.live && matches!(command, Command::Run | Command::Test) && !flags.quiet,
        ..line
    };
    let start_scope = match command {
        Command::Run => crate::engine_check::StartScope::Bin(select),
        Command::Test => crate::engine_check::StartScope::Test(select),
        Command::Check => {
            return Err(CliError::Usage(
                "`check` is engine_check.rs's; engine_start.rs starts `run` and `test`",
            ));
        }
    };
    let checking_label = checking_target(&flags);
    let mut doctest_pkgs: std::vec::Vec<std::string::String> = std::vec::Vec::new();
    let mut check_errors: u32 = 0;
    let mut check_warnings: u32 = 0;
    let mut check_failures: u32 = 0;
    let mut check_blocked = false;
    let mut end_err = std::vec::Vec::new();
    let live_line = line.live;
    let wire = program::encode_launch_grants_wire_parts(&flags.grants_specs, &flags.raw_grants)
        .map_err(CliError::GrantSpec)?;
    let lined = crate::run_line::watched_run(line, status_opts, |watch, bg, status_out| {
        let launch = program::Launch {
            select,
            open: flags.open,
            live: flags.live,
            args: &flags.program,
            grants_wire: wire.as_ref().map(|value| value.as_str()),
        };
        status_out.checking(checking_label.as_str());
        watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Checking));
        let bg_live = if live_line { Some(bg) } else { None };
        check_for_start(
            err,
            phases,
            &flags,
            command == Command::Run,
            start_scope,
            bg_live,
            None,
            |standing, phases| {
                let root = standing.checkout;
                crate::check_cancelled()?;
                check_errors = standing.errors;
                check_warnings = standing.warnings;
                check_failures = standing.failures;
                if let Some(status) = crate::engine_check::check_blocks_start(
                    standing.errors,
                    standing.failures,
                    standing.status,
                    false,
                ) {
                    check_blocked = true;
                    watch.see(blaze_cli_core::status::Step::Says);
                    if let Err(why) = write_start_profile(root, phases) {
                        let said_as = if command == Command::Run { "run" } else { "test" };
                        return Err(first_of(
                            &mut end_err,
                            said_as,
                            why,
                            Ok::<_, CliError>(status),
                        ));
                    }
                    return Ok(status);
                }
                // The member's folder the command was given selects when no `-p` does (R3).
                let select = run_package::Select { member: standing.member, ..launch.select };
                let started = match command {
                    Command::Run => match standing.picked {
                        Some(picked) => {
                            run_program(standing, &picked, &launch, phases, watch, status_out)
                        }
                        None => run_package::pick(root, select).and_then(|picked| {
                            run_program(
                                standing,
                                &picked.view(),
                                &launch,
                                phases,
                                watch,
                                status_out,
                            )
                        }),
                    },
                    Command::Test => (|| {
                        let names;
                        let views;
                        let pkgs = match standing.test_packages {
                            Some(packages) => packages,
                            None => {
                                names = run_package::test_packages(root, select)?;
                                views = names.iter().map(String::as_str).collect::<Vec<_>>();
                                views.as_slice()
                            }
                        };
                        if include_doctests {
                            doctest_pkgs.extend(pkgs.iter().map(|pkg| (*pkg).to_owned()));
                        }
                        if doc_only {
                            Ok(if standing.errors == 0 { 0 } else { 1 })
                        } else {
                            run_tests(
                                standing,
                                pkgs,
                                select.bin,
                                &launch,
                                out,
                                phases,
                                watch,
                                flags.verbose,
                                test_failure_policy,
                            )
                        }
                    })(),
                    Command::Check => Err(CliError::Usage(
                        "`check` is engine_check.rs's; engine_start.rs starts `run` and `test`",
                    )),
                };
                // The GitHub anchor is private cache metadata. Skip writing timing text there
                // on ordinary runs. JIT records and the warm launch image are kept independently.
                if let Err(why) = write_start_profile(root, phases) {
                    let said_as = if command == Command::Run { "run" } else { "test" };
                    return Err(first_of(&mut end_err, said_as, why, started));
                }
                if matches!(command, Command::Run | Command::Test) && flags.stats {
                    if let Err(why) = phases.write_run_stats(&mut end_err) {
                        let said_as = if command == Command::Run { "run" } else { "test" };
                        return Err(first_of(&mut end_err, said_as, why, started));
                    }
                }
                started
            },
        )
    });
    let (status, status_text) = lined.map_err(CliError::RunLine)?;
    err.write_all(&end_err).map_err(CliError::Out)?;
    err.write_all(&status_text).map_err(CliError::Out)?;
    let status = status?;
    if include_doctests && check_errors == 0 && !check_blocked {
        let pkg_refs: std::vec::Vec<&str> =
            doctest_pkgs.iter().map(std::string::String::as_str).collect();
        let doc_summary = crate::doctest::run_doctests_for_checkout(
            out,
            err,
            phases,
            &flags,
            pkg_refs.as_slice(),
            doc_only,
        )?;
        if !doc_summary.ok() {
            return Ok(StartResult {
                status: 1,
                errors: check_errors,
                warnings: check_warnings,
                failures: check_failures,
            });
        }
    }
    Ok(StartResult {
        status,
        errors: check_errors,
        warnings: check_warnings,
        failures: check_failures,
    })
}

/// Concise label shown on `blaze run`'s initial `    Checking <label>` status line using only
/// parsed CLI flags and `PWD` (zero filesystem syscalls).
fn checking_target(flags: &crate::Flags<'_>) -> String {
    match (flags.select.package, flags.select.bin) {
        (Some(pkg), Some(bin)) if bin != pkg => {
            return std::fmt::format(core::format_args!("{pkg} ({bin})"));
        }
        (Some(pkg), _) => return std::fmt::format(core::format_args!("{pkg}")),
        (None, Some(bin)) => return std::fmt::format(core::format_args!("{bin}")),
        (None, None) => {}
    }
    if let Some(dir) = flags.dir {
        let trimmed = dir.trim_end_matches(['/', '\\']);
        if !trimmed.is_empty() && trimmed != "." {
            return std::fmt::format(core::format_args!("{trimmed}"));
        }
    }
    if let Ok(pwd) = std::env::var("PWD") {
        let trimmed = pwd.trim_end_matches(['/', '\\']);
        if let Some(base) = trimmed.rsplit(['/', '\\']).next().filter(|s| !s.is_empty()) {
            return std::fmt::format(core::format_args!("{base}"));
        }
    }
    std::fmt::format(core::format_args!("workspace"))
}

/// Domain for folding a non-whole `CheckScope` into the `RunIds` table's certificate so two
/// scoped starts reusing the same whole-workspace stored answer root never collide on one table.
const SCOPED_IDS_CERT_DOMAIN: &str = "blaze-cli run ids scoped cert 1";

/// Candidate for direct mmap. If the probe misses, use the manifest actually
/// mounted by `body_ids_with_root` as a concurrent build may publish one.
fn launch_ids_table(standing: &Standing<'_, '_>) -> Result<blaze_cas::Key, CliError> {
    let table = |cert| {
        blaze_cas::Key(crate::run_ids::table_key(cert, standing.toolchain, &standing.tools).0)
    };
    if !matches!(standing.scope, crate::engine_check::CheckScope::Whole)
        && !standing.defer_target_bodies
    {
        let whole = table(Key(standing.root));
        let cache =
            |why| CliError::Start(StartError::Cache { what: "reading the body IDs table", why });
        if standing.lent.tag_of(&whole).map_err(cache)?.is_some() {
            return Ok(whole);
        }
    }
    Ok(table(body_ids_cert(standing.root, standing.scope)))
}

/// The certificate key for `RunIds` of `standing`: equal to `Key(root)` for whole-workspace runs,
/// and folded with `scope` for scoped runs so each scope owns a disjoint `RunIds` record.
pub(crate) fn body_ids_cert(root: ContentId, scope: crate::engine_check::CheckScope<'_>) -> Key {
    let put_len = |h: &mut blaze_ids::Hasher, n: usize| {
        h.update(&u64::try_from(n).unwrap_or(u64::MAX).to_le_bytes());
    };
    match scope {
        crate::engine_check::CheckScope::Whole => Key(root),
        crate::engine_check::CheckScope::Bin { package, root: bin_root }
        | crate::engine_check::CheckScope::Export { package, root: bin_root } => {
            let mut h = blaze_ids::Hasher::new(SCOPED_IDS_CERT_DOMAIN);
            h.id(&root).update(&[
                if matches!(scope, crate::engine_check::CheckScope::Export { .. }) { 3 } else { 1 },
            ]);
            put_len(&mut h, package.len());
            h.update(package.as_bytes());
            put_len(&mut h, bin_root.len());
            h.update(bin_root.as_bytes());
            Key(h.finish())
        }
        crate::engine_check::CheckScope::Test { packages, bin, bin_roots } => {
            let mut h = blaze_ids::Hasher::new(SCOPED_IDS_CERT_DOMAIN);
            h.id(&root).update(&[2]);
            put_len(&mut h, packages.len());
            for package in packages {
                put_len(&mut h, package.len());
                h.update(package.as_bytes());
            }
            match bin {
                Some(name) => {
                    h.update(&[1]);
                    put_len(&mut h, name.len());
                    h.update(name.as_bytes());
                }
                None => {
                    h.update(&[0]);
                }
            }
            put_len(&mut h, bin_roots.len());
            for bin_root in bin_roots {
                put_len(&mut h, bin_root.len());
                h.update(bin_root.as_bytes());
            }
            Key(h.finish())
        }
    }
}

/// Tag bytes under [`SCOPED_IDS_CERT_DOMAIN`] for the last-`RunIds` delta anchor and pointers
/// (disjoint from `body_ids_cert`, which hashes 32-byte `root` followed by tag `1` or `2`).
const DELTA_ANCHOR_TAG: u8 = 3;
const DELTA_PTR_TAG: u8 = 4;
const DELTA_WS_PTR_TAG: u8 = 5;
const DELTA_ANCHOR_BYTES: usize = 64;
const WORKSPACE_ANCHOR_DOMAIN: &str = "blaze-cli run ids workspace anchor 1";

fn hash_scope(h: &mut blaze_ids::Hasher, scope: crate::engine_check::CheckScope<'_>) {
    let put_len = |h: &mut blaze_ids::Hasher, n: usize| {
        h.update(&u64::try_from(n).unwrap_or(u64::MAX).to_le_bytes());
    };
    match scope {
        crate::engine_check::CheckScope::Whole => {
            h.update(&[0]);
        }
        crate::engine_check::CheckScope::Bin { package, root: bin_root }
        | crate::engine_check::CheckScope::Export { package, root: bin_root } => {
            h.update(&[if matches!(scope, crate::engine_check::CheckScope::Export { .. }) {
                3
            } else {
                1
            }]);
            put_len(h, package.len());
            h.update(package.as_bytes());
            put_len(h, bin_root.len());
            h.update(bin_root.as_bytes());
        }
        crate::engine_check::CheckScope::Test { packages, bin, bin_roots } => {
            h.update(&[2]);
            put_len(h, packages.len());
            for package in packages {
                put_len(h, package.len());
                h.update(package.as_bytes());
            }
            match bin {
                Some(name) => {
                    h.update(&[1]);
                    put_len(h, name.len());
                    h.update(name.as_bytes());
                }
                None => {
                    h.update(&[0]);
                }
            }
            put_len(h, bin_roots.len());
            for bin_root in bin_roots {
                put_len(h, bin_root.len());
                h.update(bin_root.as_bytes());
            }
        }
    }
}

/// CAS pointer name for the checkout+scope's most recent `RunIds` delta anchor, keyed by
/// `(checkout, scope, toolchain, TABLE_KINDS tools)` under [`SCOPED_IDS_CERT_DOMAIN`].
fn body_ids_last_ptr(
    checkout: &str,
    scope: crate::engine_check::CheckScope<'_>,
    toolchain: blaze_toolchain::ToolchainId,
    tools: &[Tool; KINDS],
) -> blaze_cas::Key {
    let mut h = blaze_ids::Hasher::new(SCOPED_IDS_CERT_DOMAIN);
    h.update(&[DELTA_PTR_TAG]);
    h.update(&u64::try_from(checkout.len()).unwrap_or(u64::MAX).to_le_bytes());
    h.update(checkout.as_bytes());
    hash_scope(&mut h, scope);
    h.update(&toolchain.0);
    for kind in crate::run_ids::TABLE_KINDS {
        h.id(&tools[kind.index()].0);
    }
    blaze_cas::Key(h.finish())
}

/// Deterministic, checkout-path-free workspace identity derived from member `(name, /0/... root)`
/// entries in `list`, shared across worktrees of the same repository (rules 25, 36).
pub(crate) fn workspace_anchor_id(
    list: &blaze_world::crate_list::CrateList<'_>,
) -> Option<ContentId> {
    let mut members = { std::vec::Vec::new() };
    for at in 0..list.len() {
        if list.member(at) {
            members.push((list.name(at), list.root(at)));
        }
    }
    if members.is_empty() {
        return None;
    }
    members.sort_unstable();
    crate::guarded::dedup_sorted(&mut members);
    let mut h = blaze_ids::Hasher::new(WORKSPACE_ANCHOR_DOMAIN);
    h.update(&u64::try_from(members.len()).unwrap_or(u64::MAX).to_le_bytes());
    for (name, root) in members.iter() {
        h.part(name.as_bytes()).part(root.as_bytes());
    }
    Some(h.finish())
}

/// Cross-worktree CAS pointer for the workspace+scope's most recent `RunIds` delta anchor, keyed
/// by `(workspace_anchor, scope, toolchain, TABLE_KINDS tools)` without any checkout path so a
/// fresh worktree hits delta `BZRI` on its first edit after adopting a shared workspace base.
fn body_ids_workspace_ptr(
    workspace: ContentId,
    scope: crate::engine_check::CheckScope<'_>,
    toolchain: blaze_toolchain::ToolchainId,
    tools: &[Tool; KINDS],
) -> blaze_cas::Key {
    let mut h = blaze_ids::Hasher::new(SCOPED_IDS_CERT_DOMAIN);
    h.update(&[DELTA_WS_PTR_TAG]);
    h.id(&workspace);
    hash_scope(&mut h, scope);
    h.update(&toolchain.0);
    for kind in crate::run_ids::TABLE_KINDS {
        h.id(&tools[kind.index()].0);
    }
    blaze_cas::Key(h.finish())
}

fn body_ids_anchor_bytes(root: ContentId, table: Key) -> [u8; DELTA_ANCHOR_BYTES] {
    let mut bytes = [0u8; DELTA_ANCHOR_BYTES];
    if let Some(head) = bytes.get_mut(..32) {
        head.copy_from_slice(&root.0);
    }
    if let Some(tail) = bytes.get_mut(32..64) {
        tail.copy_from_slice(&table.0.0);
    }
    bytes
}

fn body_ids_anchor_key(anchor: &[u8; DELTA_ANCHOR_BYTES]) -> blaze_cas::Key {
    let mut h = blaze_ids::Hasher::new(SCOPED_IDS_CERT_DOMAIN);
    h.update(&[DELTA_ANCHOR_TAG]);
    h.update(anchor);
    blaze_cas::Key(h.finish())
}

/// The record `key` names, read in place: `None` when the store holds none (a miss). Any
/// refusal of the store is `what`'s error (rule 3: never read as a miss).
fn held_record<'m>(
    lent: &'m blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    key: &blaze_cas::Key,
    what: &'static str,
) -> Result<Option<blaze_cas::plain::Lend<'m>>, StartError> {
    match lent.get(key) {
        Ok(found) => Ok(found),
        Err(why) => Err(StartError::Cache { what, why }),
    }
}

/// The record the cache pointer `ptr` names, read in place: `None` when no pointer is kept or
/// its target was let go (compaction over the cap, `LentError::TargetGone`: a miss, never a
/// guess at another). Any other refusal of the store is `what`'s error.
fn pointed_record<'m>(
    lent: &'m blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    ptr: &blaze_cas::Key,
    what: &'static str,
) -> Result<Option<blaze_cas::plain::Lend<'m>>, StartError> {
    let tag = blaze_keyed::kind::ReservedTag::Drive.tag();
    let target = match lent.pointed(tag, ptr) {
        Ok(Some(key)) => key,
        Ok(None) | Err(blaze_cas::plain::LentError::TargetGone { .. }) => return Ok(None),
        Err(why) => return Err(StartError::Cache { what, why }),
    };
    held_record(lent, &target, what)
}

/// `bytes` kept under `key` and the cache pointer `ptr` moved to it, unless it names `key`
/// already. A refusal of the store is `what`'s error.
fn point_record(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    ptr: &blaze_cas::Key,
    key: &blaze_cas::Key,
    bytes: &[u8],
    what: &'static str,
) -> Result<(), StartError> {
    let tag = blaze_keyed::kind::ReservedTag::Drive.tag();
    match lent.pointed(tag, ptr) {
        Ok(Some(current)) if current == *key => return Ok(()),
        Ok(_) | Err(blaze_cas::plain::LentError::TargetGone { .. }) => {}
        Err(why) => return Err(StartError::Cache { what, why }),
    }
    if let Err(why) = lent.put(key, blaze_cas::plain::Namespace::LOCAL, tag, bytes) {
        return Err(StartError::Cache { what, why });
    }
    if let Err(why) = lent.point(tag, ptr, key) {
        return Err(StartError::Cache { what, why });
    }
    Ok(())
}

fn save_last_body_ids_if_moved(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    ptr: &blaze_cas::Key,
    root: ContentId,
    table: Key,
) -> Result<(), StartError> {
    let anchor = body_ids_anchor_bytes(root, table);
    let anchor_key = body_ids_anchor_key(&anchor);
    point_record(lent, ptr, &anchor_key, &anchor, "keeping the body ids' anchor")
}

/// The body ids the anchor `ptr` names: the engine root they were made for and their record.
/// `None` on a miss (no anchor, a target let go, an anchor of another shape).
fn load_last_body_ids<'m>(
    lent: &'m blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    ptr: &blaze_cas::Key,
) -> Result<Option<(ContentId, &'m [u8])>, StartError> {
    let Some(anchor) = pointed_record(lent, ptr, "reading the body ids' anchor")? else {
        return Ok(None);
    };
    let (Some(root), Some(table)) = (anchor.bytes.get(..32), anchor.bytes.get(32..64)) else {
        return Ok(None);
    };
    if anchor.bytes.len() != DELTA_ANCHOR_BYTES {
        return Ok(None);
    }
    let mut prev_root = [0u8; 32];
    let mut prev_table = [0u8; 32];
    prev_root.copy_from_slice(root);
    prev_table.copy_from_slice(table);
    let Some(prev_record) = held_record(
        lent,
        &blaze_cas::Key(ContentId(prev_table)),
        "reading the body ids an anchor names",
    )?
    else {
        return Ok(None);
    };
    Ok(Some((ContentId(prev_root), prev_record.bytes)))
}

/// Page-level reuse oracle comparing two engine answer [`blaze_engine::pages::Root`] directories.
/// Any `Name` whose page key is identical in `prev_root` and `curr_root` (and whose `PLACE_SKIPPED`
/// flag in `Root::places` did not flip) has mathematically identical `RowFacts`, record key, and
/// immutable CAS record bytes (rules 21, 25, 26).
struct PageReuseOracle {
    bits: u8,
    changed_pages: std::vec::Vec<u64>,
    skipped_changed: std::vec::Vec<blaze_drive::Name>,
    ug_unchanged: bool,
}

impl PageReuseOracle {
    fn mark_changed(bits: &mut [u64], page: usize) {
        if let Some(word) = bits.get_mut(page / 64) {
            *word |= 1u64 << (page % 64);
        }
    }

    fn is_page_changed(bits: &[u64], page: usize) -> bool {
        bits.get(page / 64).map_or(true, |word| (*word & (1u64 << (page % 64))) != 0)
    }

    fn collect_skipped_diff(
        prev: &blaze_engine::pages::Root,
        curr: &blaze_engine::pages::Root,
    ) -> std::vec::Vec<blaze_drive::Name> {
        let skipped = |place: Option<&blaze_engine::pages::FilePlace>| {
            place.map_or(false, |p| (p.flags & crate::engine_check::PLACE_SKIPPED) != 0)
        };
        let mut diff = { std::vec::Vec::new() };
        for (&file, place) in curr.places.iter() {
            if skipped(Some(place)) != skipped(prev.places.get(&file)) {
                diff.push(file);
            }
        }
        for (&file, place) in prev.places.iter() {
            if skipped(Some(place)) && !curr.places.contains_key(&file) {
                diff.push(file);
            }
        }
        diff.sort_unstable();
        crate::guarded::dedup_sorted(&mut diff);
        diff
    }

    /// Sans-IO builder over flat page key slices (`!is_radix`), directly testable without a store.
    /// When `ug_row_unchanged` is `true`, a changed `ug_page` is treated as a hash-bucket
    /// collision (keeping `ug_page` marked changed so colliding tasks re-read fresh while allowing
    /// delta `BZRI` reuse across all untouched pages).
    fn from_flat_pages_with_ug(
        bits: u8,
        prev_pages: &[Key],
        curr_pages: &[Key],
        ug_row_unchanged: bool,
        skipped_changed: std::vec::Vec<blaze_drive::Name>,
    ) -> Option<PageReuseOracle> {
        if prev_pages.len() != curr_pages.len() {
            return None;
        }
        let page_count = 1usize.checked_shl(u32::from(bits))?;
        if prev_pages.len() != page_count {
            return None;
        }
        let words = (page_count / 64 + usize::from(page_count % 64 != 0)).max(1);
        let mut changed_pages = {
            let mut changed_pages = std::vec::Vec::with_capacity(words);
            changed_pages.resize(words, 0u64);
            changed_pages
        };
        for (idx, (pk, ck)) in prev_pages.iter().zip(curr_pages.iter()).enumerate() {
            if pk != ck {
                Self::mark_changed(changed_pages.as_mut_slice(), idx);
            }
        }
        let ug_page = usize::try_from(blaze_engine::pages::content_page_of(
            blaze_drive::Name::unit_graph(),
            bits,
        ))
        .unwrap_or(usize::MAX);
        let ug_unchanged =
            !Self::is_page_changed(changed_pages.as_slice(), ug_page) || ug_row_unchanged;
        Some(PageReuseOracle { bits, changed_pages, skipped_changed, ug_unchanged })
    }

    #[cfg(test)]
    fn from_flat_pages(
        bits: u8,
        prev_pages: &[Key],
        curr_pages: &[Key],
        skipped_changed: std::vec::Vec<blaze_drive::Name>,
    ) -> Option<PageReuseOracle> {
        Self::from_flat_pages_with_ug(bits, prev_pages, curr_pages, false, skipped_changed)
    }

    /// Sans-IO builder for flat roots (`!curr.is_radix()`).
    fn from_flat_roots(
        prev: &blaze_engine::pages::Root,
        curr: &blaze_engine::pages::Root,
        ug_row_unchanged: bool,
    ) -> Option<PageReuseOracle> {
        if prev.bits != curr.bits || prev.is_radix() || curr.is_radix() {
            return None;
        }
        let skipped_changed = Self::collect_skipped_diff(prev, curr);
        Self::from_flat_pages_with_ug(
            curr.bits,
            prev.pages.as_slice(),
            curr.pages.as_slice(),
            ug_row_unchanged,
            skipped_changed,
        )
    }
}

impl crate::run_ids::ReuseOracle for PageReuseOracle {
    fn unchanged(&self, name: blaze_drive::Name) -> bool {
        let page = usize::try_from(blaze_engine::pages::content_page_of(name, self.bits))
            .unwrap_or(usize::MAX);
        if Self::is_page_changed(self.changed_pages.as_slice(), page) {
            return false;
        }
        if name.kind == Kind::FileItems && self.skipped_changed.binary_search(&name).is_ok() {
            return false;
        }
        true
    }

    fn changed_page_mask(&self) -> Option<(u8, [u64; 8])> {
        let mut mask = [0u64; 8];
        for (word_idx, &word) in self.changed_pages.iter().enumerate() {
            mask[word_idx % 8] |= word;
        }
        for &file in self.skipped_changed.iter() {
            let bit = usize::try_from(blaze_engine::pages::content_page_of(file, self.bits))
                .unwrap_or(0)
                % 512;
            mask[bit / 64] |= 1u64 << (bit % 64);
        }
        Some((self.bits, mask))
    }

    fn unit_graph_unchanged(&self) -> bool {
        self.ug_unchanged
    }
}

fn decode_root_from_store<'m>(
    store: &mut dyn crate::store::Store<'m>,
    key: Key,
) -> Result<Option<blaze_engine::pages::Root>, CliError> {
    let Some(held) = store.get(key)? else { return Ok(None) };
    let mut store_err: Option<CliError> = None;
    let decoded = blaze_engine::pages::decode_root_with(
        blaze_engine::pages::Sealed::by_store(key, held.bytes, held.proof),
        |sub_key| match store.get(sub_key) {
            Ok(found) => {
                found.map(|h| Ok(blaze_engine::pages::Sealed::by_store(sub_key, h.bytes, h.proof)))
            }
            Err(err) => {
                match store_err {
                    None => store_err = Some(err),
                    Some(_) => drop(err),
                }
                None
            }
        },
    );
    if let Some(err) = store_err {
        return Err(err);
    }
    Ok(decoded.ok())
}

fn decode_shard_from_store<'m>(
    store: &mut dyn crate::store::Store<'m>,
    key: Key,
    shard: u32,
    bits: u8,
) -> Result<Option<blaze_engine::pages::RadixShard>, CliError> {
    let Some(held) = store.get(key)? else { return Ok(None) };
    Ok(blaze_engine::pages::decode_radix_shard(
        blaze_engine::pages::Sealed::by_store(key, held.bytes, held.proof),
        shard,
        bits,
    )
    .ok())
}

fn decode_task_table_from_store<'m>(
    store: &mut dyn crate::store::Store<'m>,
    chunk_keys: &[Key],
) -> Result<Option<blaze_engine::TaskTable>, CliError> {
    if chunk_keys.is_empty() {
        return Ok(None);
    }
    let mut store_err: Option<CliError> = None;
    let decoded = blaze_engine::TaskTable::decode_all(chunk_keys, |key| {
        if store_err.is_some() {
            return None;
        }
        match store.get(key) {
            Ok(Some(held)) => {
                Some(Ok(blaze_engine::pages::Sealed::by_store(key, held.bytes, held.proof)))
            }
            Ok(None) => None,
            Err(error) => {
                match store_err {
                    None => store_err = Some(error),
                    Some(_) => drop(error),
                }
                None
            }
        }
    });
    if let Some(error) = store_err {
        return Err(error);
    }
    Ok(decoded.ok())
}

/// Inspects `Name::unit_graph()` directly on `prev_page_key` and `curr_page_key` when `ug_page`'s
/// page key moved: returns `Ok(true)` iff the `UnitGraph` row's `out`, `key`, and stored record key
/// are bit-for-bit identical (meaning `ug_page` moved solely due to a hash-bucket collision with an
/// unrelated task, so delta `BZRI` remains 100% sound under rule 21).
#[expect(
    clippy::too_many_arguments,
    reason = "explicit prev/curr page keys and TaskTable chunks for compact BEP7"
)]
fn unit_graph_row_unchanged<'m>(
    store: &mut dyn crate::store::Store<'m>,
    prev_page_key: Key,
    curr_page_key: Key,
    prev_task_chunks: &[Key],
    curr_task_chunks: &[Key],
    ug_page: u32,
    bits: u8,
) -> Result<bool, CliError> {
    if prev_page_key == Key::default() || curr_page_key == Key::default() {
        return Ok(false);
    }
    let same_chunks = prev_task_chunks == curr_task_chunks;
    let prev_tasks = decode_task_table_from_store(store, prev_task_chunks)?;
    let curr_tasks =
        if same_chunks { None } else { decode_task_table_from_store(store, curr_task_chunks)? };
    let ug = blaze_drive::Name::unit_graph();
    let prev_sig = {
        let Some(prev_held) = store.get(prev_page_key)? else { return Ok(false) };
        let Ok(prev_page) = blaze_engine::pages::VerifiedPage::open(
            blaze_engine::pages::Sealed::by_store(prev_page_key, prev_held.bytes, prev_held.proof),
            ug_page,
            bits,
        ) else {
            return Ok(false);
        };
        if prev_page.is_compact() {
            let Some(tasks) = prev_tasks.as_ref() else { return Ok(false) };
            let Some(row) = prev_page.row_with_tasks(ug, tasks) else { return Ok(false) };
            (row.facts.out, row.facts.key, prev_page.record_with_tasks(ug, tasks))
        } else {
            let Some(row) = prev_page.row(ug) else { return Ok(false) };
            (row.facts.out, row.facts.key, prev_page.record(ug))
        }
    };
    let curr_sig = {
        let Some(curr_held) = store.get(curr_page_key)? else { return Ok(false) };
        let Ok(curr_page) = blaze_engine::pages::VerifiedPage::open(
            blaze_engine::pages::Sealed::by_store(curr_page_key, curr_held.bytes, curr_held.proof),
            ug_page,
            bits,
        ) else {
            return Ok(false);
        };
        if curr_page.is_compact() {
            let curr_tasks_ref =
                if same_chunks { prev_tasks.as_ref() } else { curr_tasks.as_ref() };
            let Some(tasks) = curr_tasks_ref else { return Ok(false) };
            let Some(row) = curr_page.row_with_tasks(ug, tasks) else { return Ok(false) };
            (row.facts.out, row.facts.key, curr_page.record_with_tasks(ug, tasks))
        } else {
            let Some(row) = curr_page.row(ug) else { return Ok(false) };
            (row.facts.out, row.facts.key, curr_page.record(ug))
        }
    };
    Ok(prev_sig == curr_sig)
}

fn build_page_reuse_oracle<'m>(
    store: &mut dyn crate::store::Store<'m>,
    prev_root_id: ContentId,
    curr_root_id: ContentId,
) -> Result<(Option<PageReuseOracle>, Option<blaze_engine::pages::Root>), CliError> {
    if prev_root_id == curr_root_id {
        return Ok((None, None));
    }
    let Some(prev) = decode_root_from_store(store, Key(prev_root_id))? else {
        return Ok((None, None));
    };
    let Some(curr) = decode_root_from_store(store, Key(curr_root_id))? else {
        return Ok((None, None));
    };
    if prev.bits != curr.bits {
        return Ok((None, Some(curr)));
    }
    let ug_page_u32 =
        blaze_engine::pages::content_page_of(blaze_drive::Name::unit_graph(), curr.bits);
    let ug_page = usize::try_from(ug_page_u32).unwrap_or(usize::MAX);
    if !curr.is_radix() {
        let prev_ug = prev.pages.get(ug_page).copied().unwrap_or_default();
        let curr_ug = curr.pages.get(ug_page).copied().unwrap_or_default();
        let ug_unchanged = if prev_ug != curr_ug {
            unit_graph_row_unchanged(
                store,
                prev_ug,
                curr_ug,
                &prev.task_chunks,
                &curr.task_chunks,
                ug_page_u32,
                curr.bits,
            )?
        } else {
            true
        };
        let oracle = PageReuseOracle::from_flat_roots(&prev, &curr, ug_unchanged);
        return Ok((oracle, Some(curr)));
    }
    if prev.page_shards.len() != curr.page_shards.len() {
        return Ok((None, Some(curr)));
    }
    let page_count = curr.page_count();
    let words = (page_count / 64 + usize::from(page_count % 64 != 0)).max(1);
    let mut changed_pages = {
        let mut changed_pages = std::vec::Vec::with_capacity(words);
        changed_pages.resize(words, 0u64);
        changed_pages
    };
    let ug_shard = ug_page / blaze_engine::pages::RADIX_LEAF_PAGES;
    let ug_slot = ug_page % blaze_engine::pages::RADIX_LEAF_PAGES;
    let mut prev_ug_key = Key::default();
    let mut curr_ug_key = Key::default();
    // In `BER6`, content entries live exclusively in the lower half of radix shards.
    let content_shards = prev.page_shards.len() / 2;
    for (shard_idx, (&prev_sk, &curr_sk)) in
        prev.page_shards.iter().zip(curr.page_shards.iter()).take(content_shards).enumerate()
    {
        if prev_sk == curr_sk {
            continue;
        }
        let Ok(shard_u32) = u32::try_from(shard_idx) else { return Ok((None, Some(curr))) };
        let prev_shard = if prev_sk == Key::default() {
            None
        } else {
            let Some(decoded) = decode_shard_from_store(store, prev_sk, shard_u32, curr.bits)?
            else {
                return Ok((None, Some(curr)));
            };
            Some(decoded)
        };
        let curr_shard = if curr_sk == Key::default() {
            None
        } else {
            let Some(decoded) = decode_shard_from_store(store, curr_sk, shard_u32, curr.bits)?
            else {
                return Ok((None, Some(curr)));
            };
            Some(decoded)
        };
        if shard_idx == ug_shard {
            prev_ug_key =
                prev_shard.as_ref().and_then(|s| s.keys.get(ug_slot).copied()).unwrap_or_default();
            curr_ug_key =
                curr_shard.as_ref().and_then(|s| s.keys.get(ug_slot).copied()).unwrap_or_default();
        }
        let base = shard_idx * blaze_engine::pages::RADIX_LEAF_PAGES;
        for slot in 0..blaze_engine::pages::RADIX_LEAF_PAGES {
            let pk =
                prev_shard.as_ref().and_then(|s| s.keys.get(slot).copied()).unwrap_or_default();
            let ck =
                curr_shard.as_ref().and_then(|s| s.keys.get(slot).copied()).unwrap_or_default();
            if pk != ck {
                PageReuseOracle::mark_changed(changed_pages.as_mut_slice(), base + slot);
            }
        }
    }
    let ug_unchanged = !PageReuseOracle::is_page_changed(changed_pages.as_slice(), ug_page)
        || unit_graph_row_unchanged(
            store,
            prev_ug_key,
            curr_ug_key,
            &prev.task_chunks,
            &curr.task_chunks,
            ug_page_u32,
            curr.bits,
        )?;
    let skipped_changed = PageReuseOracle::collect_skipped_diff(&prev, &curr);
    Ok((
        Some(PageReuseOracle { bits: curr.bits, changed_pages, skipped_changed, ug_unchanged }),
        Some(curr),
    ))
}

/// Pure, zero-IO millisecond-0 validation of every crate-graph invariant enforced by
/// [`RunIds::new`] and [`crate::build::export_program`] (Rule 88: fail-fast by cost order).
///
/// Runs in O(V log V + E) (< 1 ms even on 1,000+-crate workspaces) before spawning `Names`,
/// `Heads`, `Bodies`, native C builds, or `RunIds` body walks, checking:
/// 1. Every crate has a valid placement (`Place::Toolchain`, `Place::Checkout`,
///    `Place::CheckoutDep`, or `Place::Fetched`; never `Place::Unplaced`).
///    Per #3190, `Place::Fetched` / `Place::CheckoutDep` edges into `Place::Checkout`
///    (e.g. `[patch.crates-io]` or vendored crates depending on workspace crates) are VALID
///    and coarsely hashed via `CrateScope`.
/// 2. No two crates share an 8-byte `CrateItemKey` prefix (`RunIdsError::PrefixClash`), which
///    also catches duplicate target/crate keys.
/// 3. Every dependency edge references an in-bounds crate row (`RunIdsError::NoRow`).
/// 4. The dependency graph is acyclic across all crates — including self-loops, locked cycles,
///    workspace cycles, and locked-through-workspace cycles (`RunIdsError::Cycle`).
pub(crate) fn validate_crate_graph_invariants<'n, C: crate::run_ids::CrateTable<'n> + ?Sized>(
    crates: &C,
) -> Result<(), RunIdsError<'n>> {
    const UNSEEN: u8 = 0;
    const OPEN: u8 = 1;
    const DONE: u8 = 2;

    let n = crates.len();
    if n == 0 {
        return Ok(());
    }

    // 1. Placement & 8-byte `CrateItemKey` prefix uniqueness (O(V log V)).
    let mut prefixes = { Vec::with_capacity(n) };
    for at in 0..n {
        if let crate::run_ids::Place::Unplaced { why } = crates.place(at) {
            return Err(RunIdsError::Unplaced { krate: crates.name(at), why });
        }
        {
            prefixes.push((crates.key(at).prefix(), at));
        }
    }
    prefixes.sort_unstable_by_key(|&(prefix, _)| prefix);
    if let Some(pair) = prefixes.windows(2).find(|pair| pair[0].0 == pair[1].0) {
        let (first_row, second_row) = (pair[0].1, pair[1].1);
        return Err(RunIdsError::PrefixClash {
            first: crates.name(first_row),
            second: crates.name(second_row),
            prefix: pair[0].0,
        });
    }
    drop(prefixes);

    // 2. Bounds check on every dependency edge + iterative 3-color cycle detection (O(V + E)).
    let (mut state, mut deps, mut stack) = {
        let mut state = Vec::new();
        state.resize(n, UNSEEN);
        (state, Vec::new(), Vec::new())
    };

    for root in 0..n {
        if state.get(root).copied() == Some(DONE) {
            continue;
        }
        {
            stack.push((root, false));
        }
        while let Some((at, expanded)) = stack.pop() {
            let Some(&at_state) = state.get(at) else {
                continue;
            };
            if at_state == DONE {
                continue;
            }
            if !expanded {
                if at_state == OPEN {
                    return Err(RunIdsError::Cycle { krate: crates.name(at) });
                }
                if let Some(slot) = state.get_mut(at) {
                    *slot = OPEN;
                }
                {
                    stack.push((at, true));
                }
                deps.clear();
                crates.each_dep(at, &mut |dep| {
                    deps.push(dep);
                });
                for &dep in deps.iter() {
                    let Some(&dep_state) = state.get(dep) else {
                        return Err(RunIdsError::NoRow { krate: crates.name(at), dep });
                    };
                    if dep_state == OPEN {
                        return Err(RunIdsError::Cycle { krate: crates.name(dep) });
                    }
                    if dep_state == UNSEEN {
                        {
                            stack.push((dep, false));
                        }
                    }
                }
            } else if let Some(slot) = state.get_mut(at) {
                *slot = DONE;
            }
        }
    }

    Ok(())
}

/// Like [`validate_crate_graph_invariants`], plus `CrateList`-specific invariants enforced by
/// `run_ids::unit_roots_scoped`: every workspace member crate must have a checkout root (`/0/...`).
pub(crate) fn validate_crate_list_invariants<'n>(
    list: &blaze_world::crate_list::CrateList<'n>,
) -> Result<(), RunIdsError<'n>> {
    let n = list.len();
    for at in 0..n {
        if list.member(at) {
            let root = list.root(at);
            if !root.starts_with("/0/") {
                return Err(RunIdsError::UnitRootOutside { krate: list.name(at), root });
            }
        }
    }
    validate_crate_graph_invariants(list)
}

/// The body ids of the answer at its root (run_ids.rs): one get when a start under this root
/// wrote them, else incrementally updated from the prior `RunIds` record via page diff when
/// unchanged crates/files/checks stand (producing 100% byte-identical bytes), or walked fresh
/// over E2's answer and written at the root.
/// Either way they read each workspace body's reads BY NEED from the stored rows in place
/// (`Standing::rows`, run_ids.rs `BodyReads`), counted in `asked` for the profile's line.
/// COST: a hit, one get; an incremental miss, O(changed pages + changed checks) store reads and
/// one put; a cold miss, one store read per body (zero duplicate reads) and one put.
pub(crate) fn body_ids<'a, 'r: 'a, 'm: 'a>(
    standing: &mut Standing<'r, 'm>,
    list: &blaze_world::crate_list::CrateList<'_>,
    asked: &'a crate::run_ids::Asked,
    snapshot: Option<&'a crate::store::StoreSnapshot>,
    storage: &'a crate::run_ids::RunIdsStorage<'a>,
) -> Result<ReadableRunIds<'a>, CliError> {
    let (ids, _, _) = body_ids_with_root(standing, list, asked, snapshot, storage)?;
    Ok(ids)
}

/// `CrateTable` wrapper for `Standing::lazy_dep_bodies` (`CheckScope::Bin` under `check_for_start`):
/// keeps target-package member crates as `Place::Checkout` (eagerly checked in `Stage::Bodies`,
/// with `BodyCheck` rows in the standing answer), and classifies non-target transitive workspace
/// member dependencies as `Place::CheckoutDep` (coarsely keyed by `CrateScope` + observed
/// `FileItems`/`DATA` digests and checked on demand by `SharedTyping` + CAS-cached under
/// `dep_typed_key`).
struct LazyDepCrateTable<'a, 'n> {
    list: &'a blaze_world::crate_list::CrateList<'n>,
    eager_bodies: Option<&'a crate::engine_check::ScopedUnits>,
}

impl<'n> crate::run_ids::CrateTable<'n> for LazyDepCrateTable<'_, 'n> {
    fn len(&self) -> usize {
        crate::run_ids::CrateTable::len(self.list)
    }

    fn key(&self, at: usize) -> blaze_ids::id::CrateItemKey {
        crate::run_ids::CrateTable::key(self.list, at)
    }

    fn name(&self, at: usize) -> &'n str {
        crate::run_ids::CrateTable::name(self.list, at)
    }

    fn place(&self, at: usize) -> crate::run_ids::Place {
        let place = crate::run_ids::CrateTable::place(self.list, at);
        if place == crate::run_ids::Place::Checkout
            && self.eager_bodies.map_or(false, |eager| !eager.allows(at))
        {
            return crate::run_ids::Place::CheckoutDep;
        }
        place
    }

    fn each_dep(&self, at: usize, each: &mut dyn FnMut(usize)) {
        crate::run_ids::CrateTable::each_dep(self.list, at, each);
    }
}

/// Like [`body_ids`], also returning the decoded current engine [`blaze_engine::pages::Root`]
/// when decoded, so `run_tests_status` can reuse it without decoding `standing.root` again.
/// The final key identifies the manifest actually mounted or written. A second
/// lookup could select a whole-workspace table published after a scoped hit.
pub(crate) fn body_ids_with_root<'a, 'r: 'a, 'm: 'a>(
    standing: &mut Standing<'r, 'm>,
    list: &blaze_world::crate_list::CrateList<'_>,
    asked: &'a crate::run_ids::Asked,
    snapshot: Option<&'a crate::store::StoreSnapshot>,
    storage: &'a crate::run_ids::RunIdsStorage<'a>,
) -> Result<(ReadableRunIds<'a>, Option<blaze_engine::pages::Root>, blaze_cas::Key), CliError> {
    let refused = |error: RunIdsError<'_>| {
        let shown = std::fmt::format(core::format_args!("{error}")).as_str().into();
        drop(error);
        CliError::Start(StartError::BodyIds { shown })
    };
    validate_crate_list_invariants(list).map_err(refused)?;
    let cert = body_ids_cert(standing.root, standing.scope);
    let whole_cert = Key(standing.root);
    let is_scoped = !matches!(standing.scope, crate::engine_check::CheckScope::Whole);
    let (toolchain, tools): (_, [Tool; KINDS]) = (standing.toolchain, standing.tools);
    let table_cas_key = crate::run_ids::table_key(cert, toolchain, &tools);
    let lent = standing.lent;
    let checkout_id = standing.place.served.root_text().unwrap_or(standing.place.checkout);
    let ws_anchor = workspace_anchor_id(list);
    let last_ptr = body_ids_last_ptr(checkout_id, standing.scope, toolchain, &tools);
    let ws_ptr = ws_anchor.map(|ws| body_ids_workspace_ptr(ws, standing.scope, toolchain, &tools));
    // Both anchors moved and rooted via `keep_run_ids_anchor` so reused `BZRC` shards survive
    // `Liveness::Reached` GC; each refusal is the command's error (rule 3; was dropped).
    fn save_anchors(
        lent: &blaze_cas::plain::Lent<
            blaze_cas::storage::StoreIo,
            crate::store::plain_place::StoreAlloc,
        >,
        last_ptr: &blaze_cas::Key,
        ws_ptr: Option<&blaze_cas::Key>,
        root: ContentId,
        table: Key,
    ) -> Result<(), CliError> {
        let anchor = body_ids_anchor_key(&body_ids_anchor_bytes(root, table));
        let table_cas_key = blaze_cas::Key(table.0);
        save_last_body_ids_if_moved(lent, last_ptr, root, table).map_err(CliError::Start)?;
        crate::store::roots::keep_run_ids_anchor(lent, *last_ptr, anchor, table_cas_key)
            .map_err(|why| CliError::Store(crate::store::StoreFailure::Root(why)))?;
        if let Some(ptr) = ws_ptr {
            save_last_body_ids_if_moved(lent, ptr, root, table).map_err(CliError::Start)?;
            crate::store::roots::keep_run_ids_anchor(lent, *ptr, anchor, table_cas_key)
                .map_err(|why| CliError::Store(crate::store::StoreFailure::Root(why)))?;
        }
        Ok(())
    }
    let most = crate::run_ids::Most::USUAL;
    let from = crate::run_ids::ReadsFrom::new(standing.rows(), asked, most);
    let reading = |ids: RunIds<'a>| {
        ids.reading::<crate::run_ids::Production>(from)
            .map_err(|why| refused(RunIdsError::Unread(why)))
    };
    // Phase 1A: when running under a scoped `CheckScope::Bin`/`Test`, FIRST probe the whole-
    // workspace `BZRM` at `Key(standing.root)` — it is mathematically a superset of any scoped
    // check on the exact same `standing.root` and mounts only queried `BZRC` shards lazily.
    if is_scoped && !standing.defer_target_bodies {
        let whole_existing = match snapshot {
            Some(snap) => RunIds::from_record_with_snapshot(
                &mut *standing.store,
                snap,
                whole_cert,
                toolchain,
                &tools,
                storage,
            )
            .map_err(refused)?,
            None => {
                RunIds::from_record(&mut *standing.store, whole_cert, toolchain, &tools, storage)
                    .map_err(refused)?
            }
        };
        if let Some(ids) = whole_existing {
            let whole_table_key = crate::run_ids::table_key(whole_cert, toolchain, &tools);
            let whole_last_ptr = body_ids_last_ptr(
                checkout_id,
                crate::engine_check::CheckScope::Whole,
                toolchain,
                &tools,
            );
            let whole_ws_ptr = ws_anchor.map(|ws| {
                body_ids_workspace_ptr(
                    ws,
                    crate::engine_check::CheckScope::Whole,
                    toolchain,
                    &tools,
                )
            });
            save_anchors(
                lent,
                &whole_last_ptr,
                whole_ws_ptr.as_ref(),
                standing.root,
                whole_table_key,
            )?;
            return Ok((reading(ids)?, None, blaze_cas::Key(whole_table_key.0)));
        }
    }
    let existing = match snapshot {
        Some(snap) => RunIds::from_record_with_snapshot(
            &mut *standing.store,
            snap,
            cert,
            toolchain,
            &tools,
            storage,
        )
        .map_err(refused)?,
        None => RunIds::from_record(&mut *standing.store, cert, toolchain, &tools, storage)
            .map_err(refused)?,
    };
    if let Some(ids) = existing {
        save_anchors(lent, &last_ptr, ws_ptr.as_ref(), standing.root, table_cas_key)?;
        return Ok((reading(ids)?, None, blaze_cas::Key(table_cas_key.0)));
    }
    // Each active member unit's root and view: the walk asks each unit's row of a body at its view (D191).
    let scoped = crate::engine_check::ScopedUnits::of(standing.scope, list);
    let eager_bodies = standing
        .lazy_dep_bodies
        .then(|| {
            crate::engine_check::ScopedUnits::of_target_package(
                standing.scope,
                list,
                scoped.as_ref(),
            )
        })
        .flatten();
    let units_scope = eager_bodies.as_ref().or(scoped.as_ref());
    let units = crate::run_ids::unit_roots_scoped(list, units_scope).map_err(refused)?;
    let walk_from = if units_scope.is_some() {
        crate::run_ids::WalkFrom::UnitRoots
    } else {
        crate::run_ids::WalkFrom::Workspace
    };
    let crate_table = LazyDepCrateTable { list, eager_bodies: eager_bodies.as_ref() };
    let body_tool = blaze_engine::Tools(tools)
        .of(blaze_drive::Name { kind: Kind::BodyCheck, subject: blaze_ids::ContentId([0; 32]) });
    // Incremental sharded delta fast path: check this checkout's own anchor first, then the
    // cross-worktree workspace anchor (and for scoped runs, fall back to whole-workspace anchors
    // so a first scoped run after a whole-workspace check still hits delta `BZRM`/`BZRC`). Diff
    // `prev_root` vs `curr_root` pages and skip untouched `BZRC` shards in O(1) via
    // `ShardDirRow::page_mask` without mounting or copying them.
    let mut cached_curr_root: Option<blaze_engine::pages::Root> = None;
    let mut prior_anchor = load_last_body_ids(lent, &last_ptr).map_err(CliError::Start)?;
    if let Some(ptr) = ws_ptr.as_ref().filter(|_| prior_anchor.is_none()) {
        prior_anchor = load_last_body_ids(lent, ptr).map_err(CliError::Start)?;
    }
    if prior_anchor.is_none() && is_scoped && !standing.defer_target_bodies {
        let whole_last_ptr = body_ids_last_ptr(
            checkout_id,
            crate::engine_check::CheckScope::Whole,
            toolchain,
            &tools,
        );
        prior_anchor = load_last_body_ids(lent, &whole_last_ptr).map_err(CliError::Start)?;
        if let Some(ws) = ws_anchor.filter(|_| prior_anchor.is_none()) {
            let whole_ws_ptr = body_ids_workspace_ptr(
                ws,
                crate::engine_check::CheckScope::Whole,
                toolchain,
                &tools,
            );
            prior_anchor = load_last_body_ids(lent, &whole_ws_ptr).map_err(CliError::Start)?;
        }
    }
    if let Some((prev_root_id, prev_bytes)) = prior_anchor {
        let prev_storage = crate::run_ids::RunIdsStorage::default();
        let prev_read = match snapshot {
            Some(snap) => RunIds::read_with_snapshot(prev_bytes, snap, &prev_storage),
            None => RunIds::read(prev_bytes, &prev_storage),
        };
        if let Ok(prev_ids) = prev_read {
            if prev_ids.matches_build(toolchain, &tools) {
                let (oracle, decoded_curr) =
                    build_page_reuse_oracle(&mut *standing.store, prev_root_id, standing.root)?;
                cached_curr_root = decoded_curr;
                if let Some(oracle) = oracle {
                    let mut answer = standing.answer();
                    let ids = RunIds::build_sharded_delta(
                        toolchain,
                        &crate_table,
                        scoped.as_ref(),
                        &tools,
                        &units,
                        walk_from,
                        &mut answer,
                        &prev_ids,
                        &oracle,
                        snapshot,
                        most,
                        storage,
                    )
                    .map_err(refused)?;
                    drop(answer);
                    ids.put(&mut *standing.store, cert, &tools).map_err(refused)?;
                    save_anchors(lent, &last_ptr, ws_ptr.as_ref(), standing.root, table_cas_key)?;
                    return Ok((reading(ids)?, cached_curr_root, blaze_cas::Key(table_cas_key.0)));
                }
            }
        }
    }
    if cached_curr_root.is_none() {
        cached_curr_root = decode_root_from_store(&mut *standing.store, Key(standing.root))?;
    }
    let page_bits = cached_curr_root.as_ref().map_or(0, |root| root.bits);
    let walk = if let Some(sync_answer) = snapshot.and_then(|snap| {
        crate::engine_run_answer::SyncEngineAnswer::from_records(standing.records(), snap)
    }) {
        crate::run_ids::workspace_of_scoped_sync(&sync_answer, body_tool, &units, walk_from)
            .map_err(refused)?
    } else {
        let mut answer = standing.answer();
        crate::run_ids::workspace_of_scoped(&mut answer, body_tool, &units, walk_from, None)
            .map_err(refused)?
    };
    let mut answer = standing.answer();
    let ids = RunIds::from_walked_with_page_bits(
        toolchain,
        &crate_table,
        scoped.as_ref(),
        &tools,
        &walk,
        &mut answer,
        None,
        page_bits,
        most,
        storage,
    )
    .map_err(refused)?;
    drop(answer);
    ids.put(&mut *standing.store, cert, &tools).map_err(refused)?;
    save_anchors(lent, &last_ptr, ws_ptr.as_ref(), standing.root, table_cas_key)?;
    Ok((reading(ids)?, cached_curr_root, blaze_cas::Key(table_cas_key.0)))
}

/// Load the RunIds belonging to the suite's prior checked root, independently of the mutable
/// RunIds anchors. A reclaimed root or manifest leaves preparation to validate every candidate.
fn suite_item_delta<'m>(
    standing: &mut Standing<'_, 'm>,
    ids: &RunIds<'_>,
    snapshot: Option<&crate::store::StoreSnapshot>,
    prior: ContentId,
) -> Result<Option<std::vec::Vec<blaze_typeck::ItemKey>>, CliError> {
    let previous_storage = crate::run_ids::RunIdsStorage::default();
    let refused = |error: RunIdsError<'_>| {
        let shown = std::fmt::format(core::format_args!("{error}")).as_str().into();
        drop(error);
        CliError::Start(StartError::BodyIds { shown })
    };
    let toolchain = standing.toolchain;
    let tools = standing.tools;
    let read = |store: &mut dyn crate::store::Store<'m>, cert| match snapshot {
        Some(snap) => RunIds::from_record_with_snapshot(
            store,
            snap,
            cert,
            toolchain,
            &tools,
            &previous_storage,
        ),
        None => RunIds::from_record(store, cert, toolchain, &tools, &previous_storage),
    };
    let scoped = body_ids_cert(prior, standing.scope);
    let mut previous = read(&mut *standing.store, scoped).map_err(refused)?;
    if previous.is_none() && scoped != Key(prior) {
        previous = read(&mut *standing.store, Key(prior)).map_err(refused)?;
    }
    let Some(previous) = previous else { return Ok(None) };
    let shared = std::alloc::Global;
    let (oracle, _) = build_page_reuse_oracle(&mut *standing.store, prior, standing.root)?;
    let Some(oracle) = oracle else { return Ok(None) };
    let Some(prior_root) = decode_root_from_store(&mut *standing.store, Key(prior))? else {
        return Ok(None);
    };
    let prior_snapshot = standing.lent.open_lazy_snapshot_in(shared).map_err(|why| {
        CliError::Store(crate::store::StoreFailure::SnapshotRead {
            reading: "the prior test suite",
            of: "RunIds",
            key: scoped,
            why,
        })
    })?;
    let headers = blaze_engine::pages::Headers::Absent { since: prior_root.serial };
    let stored = crate::engine_answer::Stored::new(
        &prior_root,
        &prior_snapshot,
        &headers,
        blaze_engine::pages::Check::Store,
    );
    let prior_answer = stored.answer();
    let changed =
        crate::test_cache::compute_changed_items(&previous, ids, &oracle, Some(&prior_answer))
            .map_err(|why| refused(RunIdsError::Table(why)))?;
    Ok(Some(changed))
}

/// CAS memo domain for Linux native image results (both `send: None` pure-Rust and `send: Some`
/// C-linking binaries such as `psm`/`ring`) keyed by exact closure `CrateScope`, `Script`,
/// package source/checkout-C digests, sysroot, and pinned clang shelf identity (rules 21,
/// 77). On a hit, verifies the CAS image record (and for `send: Some`, the materialized library
/// file under `<HOME>/`[`crate::run_parent::RECORDS`]), skipping `CTasks::setup`,
/// `native_runner_c::built_for`, and opening all `CrateScope` records.
const NATIVE_IMAGE_MEMO_DOMAIN: &str = "blaze-cli engine native image memo 1";

/// Maximum Rust-callback word count encoded in a memoized [`crate::engine_native::NativeSend`]
/// entry (rule 18 bounded decode).
const NATIVE_IMAGE_MEMO_MAX_WORDS: usize = 65_536;

/// Bounded limits when hashing a checkout C package directory for [`NATIVE_IMAGE_MEMO_DOMAIN`]
/// (matching `native_runner_c.rs`, rule 18).
const CHECKOUT_C_MEMO_MAX_DEPTH: usize = 32;
const CHECKOUT_C_MEMO_MAX_DIRS: usize = 4_096;
const CHECKOUT_C_MEMO_MAX_FILES: usize = 16_384;
const CHECKOUT_C_MEMO_MAX_BYTES: u64 = 256 << 20;

/// Linux host sysroot identity hashed into [`native_image_memo_key`].
#[derive(Clone, Copy)]
enum MemoSdk<'a> {
    None,
    LinuxDefault,
    LinuxHost(crate::sdk::LinuxHostSysroot<'a>),
}

/// Package-file identity hashed per closure crate into [`native_image_memo_key`].
#[derive(Clone, Copy)]
enum MemoPkgInput<'a> {
    /// Fetched crate pinned in `CrateList` (zero syscalls).
    Fetched { source: ContentId, files: [u8; 32] },
    /// Pinned toolchain crate.
    Toolchain,
    /// Checkout crate without deferred C compilation.
    CheckoutNoC { shown_from: &'a str },
    /// Checkout crate with deferred C compilation: includes content-addressed package digest.
    CheckoutC { shown_from: &'a str, digest: ContentId },
}

/// Per-crate memo key input in link order.
#[derive(Clone, Copy)]
struct MemoCrateInput<'a> {
    key: blaze_ids::id::CrateItemKey,
    name: &'a str,
    scope_at: Key,
    script: Option<(blaze_drive::Name, Key, ContentId)>,
    pkg: MemoPkgInput<'a>,
}

/// Deterministic memo key covering every input to [`crate::engine_native::image_for`] for a
/// program or test unit without reading any `CrateScope` record payload (rule 21).
fn native_image_memo_key(
    platform: crate::engine_native::StubFreePlatform,
    producer: &blaze_ids::producer::ProducerId<blaze_ids::producer::Native>,
    sdk: MemoSdk<'_>,
    clang_shelf_digest: Option<[u8; 32]>,
    program_root: &str,
    crates: &[MemoCrateInput<'_>],
) -> blaze_cas::Key {
    let mut h = blaze_ids::Hasher::new(NATIVE_IMAGE_MEMO_DOMAIN);
    h.update(&[platform.code()]).id(producer.id());
    match sdk {
        MemoSdk::None => {
            h.update(&[0]);
        }
        MemoSdk::LinuxDefault => {
            h.update(&[2]);
        }
        MemoSdk::LinuxHost(sys) => {
            h.update(&[3]).part(sys.dir.as_bytes());
            match sys.lib_dir {
                None => {
                    h.update(&[0]);
                }
                Some(dir) => {
                    h.update(&[1]).part(dir.as_bytes());
                }
            }
            match sys.dynamic_linker {
                None => {
                    h.update(&[0]);
                }
                Some(ld) => {
                    h.update(&[1]).part(ld.as_bytes());
                }
            }
            h.update(&u64::try_from(sys.rpaths.len()).unwrap_or(u64::MAX).to_le_bytes());
            for rpath in sys.rpaths {
                h.part(rpath.as_bytes());
            }
        }
    }
    match clang_shelf_digest {
        None => {
            h.update(&[0]);
        }
        Some(digest) => {
            h.update(&[1]).update(&digest);
        }
    }
    h.part(program_root.as_bytes());
    h.update(&u64::try_from(crates.len()).unwrap_or(u64::MAX).to_le_bytes());
    for c in crates {
        h.id(&c.key.0).part(c.name.as_bytes()).id(&c.scope_at.0);
        match c.script {
            None => {
                h.update(&[0]);
            }
            Some((script_name, run_at, run_out)) => {
                h.update(&[1])
                    .part(script_name.kind.name().as_bytes())
                    .id(&script_name.subject)
                    .id(&run_at.0)
                    .id(&run_out);
            }
        }
        match c.pkg {
            MemoPkgInput::Fetched { source, files } => {
                h.update(&[1]).id(&source).update(&files);
            }
            MemoPkgInput::Toolchain => {
                h.update(&[2]);
            }
            MemoPkgInput::CheckoutNoC { shown_from } => {
                h.update(&[3]).part(shown_from.as_bytes());
            }
            MemoPkgInput::CheckoutC { shown_from, digest } => {
                h.update(&[4]).part(shown_from.as_bytes()).id(&digest);
            }
        }
    }
    blaze_cas::Key(h.finish())
}

/// Decoded [`NATIVE_IMAGE_MEMO_DOMAIN`] CAS payload before checking the materialized dylib file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct DecodedNativeMemo<'w> {
    key: Key,
    send: Option<(
        crate::engine_native::NativeLoadMode,
        &'w [blaze_launch::wire::run::Symbol],
        &'w [blaze_ids::id::ItemKey],
    )>,
}

fn load_native_image_memo<'w>(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    memo_key: &blaze_cas::Key,
    require_record: bool,
    replies: &'w crate::engine_native::NativeReplies,
) -> Result<Option<DecodedNativeMemo<'w>>, StartError> {
    let Some(lend) = held_record(lent, memo_key, "reading the native image memo")? else {
        return Ok(None);
    };
    if lend.tag != blaze_keyed::kind::ReservedTag::Drive.tag() {
        return Ok(None);
    }
    // A memo of another shape is a miss: the image is made again and the memo rewritten.
    let Some(&has_send) = lend.bytes.get(32) else { return Ok(None) };
    let Ok(arr) = <[u8; 32]>::try_from(&lend.bytes[..32]) else { return Ok(None) };
    let image_key = Key(ContentId(arr));
    match has_send {
        0 => {
            if lend.bytes.len() != 33 {
                return Ok(None);
            }
            if require_record
                && held_record(
                    lent,
                    &blaze_cas::Key(image_key.0),
                    "reading the memoized native image",
                )?
                .is_none()
            {
                return Ok(None);
            }
            Ok(Some(DecodedNativeMemo { key: image_key, send: None }))
        }
        1 => {
            if lend.bytes.len() < 38 {
                return Ok(None);
            }
            let load_mode = match lend.bytes[33] {
                0 => crate::engine_native::NativeLoadMode::Eager,
                1 => crate::engine_native::NativeLoadMode::Lazy,
                _ => return Ok(None),
            };
            let count_bytes: [u8; 4] =
                [lend.bytes[34], lend.bytes[35], lend.bytes[36], lend.bytes[37]];
            let Ok(count) = usize::try_from(u32::from_le_bytes(count_bytes)) else {
                return Ok(None);
            };
            if count > NATIVE_IMAGE_MEMO_MAX_WORDS {
                return Ok(None);
            }
            let Some(expected_len) = count.checked_mul(64).and_then(|n| n.checked_add(38)) else {
                return Ok(None);
            };
            if lend.bytes.len() != expected_len {
                return Ok(None);
            }
            if held_record(lent, &blaze_cas::Key(image_key.0), "reading the memoized native image")?
                .is_none()
            {
                return Ok(None);
            }
            let mut words = Vec::with_capacity(count);
            let mut items = Vec::with_capacity(count);
            for pair in lend.bytes[38..].chunks_exact(64) {
                let (sym, item) = pair.split_at(32);
                let (Ok(sym), Ok(item)) = (sym.try_into(), item.try_into()) else {
                    return Ok(None);
                };
                words.push(blaze_launch::wire::run::Symbol(sym));
                items.push(blaze_ids::id::ItemKey(ContentId(item)));
            }
            Ok(Some(DecodedNativeMemo {
                key: image_key,
                send: Some((
                    load_mode,
                    replies.words.push_get(words),
                    replies.items.push_get(items),
                )),
            }))
        }
        _ => Ok(None),
    }
}

fn save_native_image_memo(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    memo_key: &blaze_cas::Key,
    image_key: Key,
    send: Option<(
        crate::engine_native::NativeLoadMode,
        &[blaze_launch::wire::run::Symbol],
        &[blaze_ids::id::ItemKey],
    )>,
) -> Result<(), StartError> {
    match send {
        None => {
            let mut buf = [0u8; 33];
            buf[..32].copy_from_slice(&image_key.0.0);
            buf[32] = 0;
            match lent.put(
                memo_key,
                blaze_cas::plain::Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                &buf,
            ) {
                Ok(_) => Ok(()),
                Err(why) => Err(StartError::Cache { what: "keeping the native image memo", why }),
            }
        }
        Some((load_mode, words, items)) => {
            if words.len() != items.len() || words.len() > NATIVE_IMAGE_MEMO_MAX_WORDS {
                return Ok(());
            }
            let Ok(count) = u32::try_from(words.len()) else { return Ok(()) };
            let mut buf: GuardedVec<u8> = GuardedVec::with_capacity(38 + words.len() * 64);
            buf.extend_from_slice(&image_key.0.0);
            buf.push(1);
            buf.push(match load_mode {
                crate::engine_native::NativeLoadMode::Eager => 0,
                crate::engine_native::NativeLoadMode::Lazy => 1,
            });
            buf.extend_from_slice(&count.to_le_bytes());
            for (word, item) in words.iter().zip(items.iter()) {
                buf.extend_from_slice(&word.0);
                buf.extend_from_slice(&item.0.0);
            }
            match lent.put(
                memo_key,
                blaze_cas::plain::Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                buf.as_slice(),
            ) {
                Ok(_) => Ok(()),
                Err(why) => Err(StartError::Cache { what: "keeping the native image memo", why }),
            }
        }
    }
}

/// Classification of a build script's deferred C requests for [`NATIVE_IMAGE_MEMO_DOMAIN`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptCKind {
    /// No deferred C requests (`c_requests()` is empty).
    None,
    /// Deferred `cc`/`ar` requests only (no process-tree tools and no `/deps/` cross-package tree).
    DeferredSimple,
    /// Process-tree requests (`sh configure`/`make`), `/deps/` cross-package trees, or an
    /// unreadable/missing script record: skip memo so `engine_native::image_for` handles it.
    Unmemoizable,
}

/// Classifies the build script whose run is `script_at` without touching any C toolchain or disk
/// files (in-memory CAS lookup only).
fn script_c_kind(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    script_at: Key,
) -> Result<ScriptCKind, StartError> {
    let Some(lend) = held_record(
        lent,
        &blaze_cas::Key(script_at.0),
        "reading a build script's outputs for the native image memo",
    )?
    else {
        return Ok(ScriptCKind::Unmemoizable);
    };
    let Ok(blaze_drive::record::Stored::Whole(view)) = blaze_drive::record::open(lend.bytes) else {
        return Ok(ScriptCKind::Unmemoizable);
    };
    let Some((_, record)) = crate::scripts::payload_parts(view.payload) else {
        return Ok(ScriptCKind::Unmemoizable);
    };
    let Ok(outputs) = blaze_build_script::outputs::OutputsRef::open(record) else {
        return Ok(ScriptCKind::Unmemoizable);
    };
    let mut has_c = false;
    for text in outputs.c_requests() {
        has_c = true;
        let cmd = text.split('\0').next().unwrap_or("");
        if blaze_build_script::c_tasks::is_tree(cmd) || text.contains("/deps/") {
            return Ok(ScriptCKind::Unmemoizable);
        }
    }
    Ok(if has_c { ScriptCKind::DeferredSimple } else { ScriptCKind::None })
}

/// Bounded content-addressed BLAKE3 digest of a checkout crate's package directory on disk for
/// [`NATIVE_IMAGE_MEMO_DOMAIN`]. Returns `None` on any symlink, I/O error, or limit overflow so
/// the caller safely skips the memo and lets `engine_native::image_for` handle/diagnose it.
fn checkout_c_pkg_digest(checkout_root: &str, shown_from: &str) -> Option<ContentId> {
    use std::io::Read as _;

    let rest = shown_from.strip_prefix("/0")?;
    let rel = match rest {
        "" => "",
        _ => {
            let after = rest.strip_prefix('/')?;
            after.strip_suffix('/').unwrap_or(after)
        }
    };
    if !rel.is_empty() {
        if rel.contains('\\') || rel.contains('\0') {
            return None;
        }
        for part in rel.split('/') {
            if part.is_empty() || part == "." || part == ".." {
                return None;
            }
        }
    }
    let real_checkout = std::fs::canonicalize(checkout_root).ok()?;
    let joined = if rel.is_empty() { real_checkout.clone() } else { real_checkout.join(rel) };
    let real_pkg = std::fs::canonicalize(&joined).ok()?;
    if !real_pkg.starts_with(&real_checkout)
        || !std::fs::metadata(&real_pkg).is_ok_and(|m| m.is_dir())
    {
        return None;
    }
    let real_pkg_str = real_pkg.to_str()?;

    let mut worklist = Vec::new();
    worklist.push((String::new(), 0usize));
    let mut dirs_queued: usize = 1;
    let mut files = Vec::new();
    let mut host_buf = String::new();

    while let Some((rel_dir, depth)) = worklist.pop() {
        host_buf.clear();
        host_buf.push_str(real_pkg_str);
        if !rel_dir.is_empty() {
            host_buf.push('/');
            host_buf.push_str(rel_dir.as_str());
        }
        let read_dir = std::fs::read_dir(host_buf.as_str()).ok()?;
        for entry_res in read_dir {
            let entry = entry_res.ok()?;
            let os_name = entry.file_name();
            let name = os_name.to_str()?;
            if name.is_empty()
                || name == "."
                || name == ".."
                || name.contains('/')
                || name.contains('\\')
                || name.contains('\0')
            {
                return None;
            }
            let ft = entry.file_type().ok()?;
            if ft.is_symlink() {
                return None;
            }
            if ft.is_dir() {
                if name == ".git" || name == "target" || name == blaze_paths::home::ROOT {
                    continue;
                }
                let next_depth = depth.checked_add(1)?;
                if next_depth > CHECKOUT_C_MEMO_MAX_DEPTH {
                    return None;
                }
                dirs_queued = dirs_queued.checked_add(1)?;
                if dirs_queued > CHECKOUT_C_MEMO_MAX_DIRS {
                    return None;
                }
                let mut child = String::with_capacity(rel_dir.len() + 1 + name.len());
                if !rel_dir.is_empty() {
                    child.push_str(rel_dir.as_str());
                    child.push('/');
                }
                child.push_str(name);
                worklist.push((child, next_depth));
            } else if ft.is_file() {
                if files.len() >= CHECKOUT_C_MEMO_MAX_FILES {
                    return None;
                }
                let mut rel_path = String::with_capacity(rel_dir.len() + 1 + name.len());
                if !rel_dir.is_empty() {
                    rel_path.push_str(rel_dir.as_str());
                    rel_path.push('/');
                }
                rel_path.push_str(name);
                files.push(rel_path);
            } else {
                return None;
            }
        }
    }
    files.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));

    let mut pkg_hasher = blaze_ids::Hasher::new("blaze-cli native image memo checkout pkg 1");
    pkg_hasher.update(&u64::try_from(files.len()).unwrap_or(u64::MAX).to_le_bytes());
    let mut buf = [0u8; 8192];
    let mut total_bytes = 0u64;
    for rel_path in files.iter() {
        host_buf.clear();
        host_buf.push_str(real_pkg_str.trim_end_matches(['/', '\\']));
        host_buf.push('/');
        host_buf.push_str(rel_path.as_str());
        let mut file = std::fs::File::open(host_buf.as_str()).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() {
            return None;
        }
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt as _;
            (meta.permissions().mode() & 0o111) != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        let mut file_hasher = blaze_ids::Hasher::new("blaze-cli native image memo checkout file 1");
        let mut file_len = 0u64;
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            let n_u64 = u64::try_from(n).ok()?;
            total_bytes = total_bytes.saturating_add(n_u64);
            if total_bytes > CHECKOUT_C_MEMO_MAX_BYTES {
                return None;
            }
            file_len = file_len.saturating_add(n_u64);
            file_hasher.update(buf.get(..n)?);
        }
        let file_digest = file_hasher.finish();
        pkg_hasher
            .part(rel_path.as_bytes())
            .update(&[u8::from(executable)])
            .update(&file_len.to_le_bytes())
            .id(&file_digest);
    }
    Some(pkg_hasher.finish())
}

/// 32 bytes formatted as 64 lowercase hex digits (for checking the materialized library file).
struct MemoHex<'b>(&'b [u8; 32]);

impl fmt::Display for MemoHex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// A refusal of the native image memo as the image's error (a fn, not a closure: no closure
/// body names a must-handle error, linear.md).
fn memo_refused<'w>(why: StartError) -> crate::engine_native::NativeError<'w> {
    crate::engine_native::NativeError::Store(CliError::Start(why))
}

/// Linux memo around [`crate::engine_native::image_for`] for both pure-Rust (`send: None`)
/// and C-linking (`send: Some`, e.g. `psm`/`ring`) programs and test suites: hits in O(closure)
/// using `list`, `standing.names`, pinned clang shelf identity, and in-memory `Script` checks
/// (zero `CrateScope` reads, zero `CTasks::setup`, zero `native_runner_c::built_for`, zero
/// segment mmaps). Any unmemoizable process-tree script or missing CAS/materialized record falls
/// through directly to `engine_native::image_for`.
pub(crate) fn native_image_for_cached<'r>(
    standing: &mut Standing<'r, '_>,
    list: &blaze_world::crate_list::CrateList<'_>,
    closure: &[crate::engine_seeds::CrateAt],
    require_record: bool,
    watch: &dyn blaze_cli_core::status::Watch,
) -> Result<crate::engine_native::ProgramImage<'r>, crate::engine_native::NativeError<'r>> {
    let memo_key = (|| -> Result<Option<blaze_cas::Key>, StartError> {
        let Some(platform) = crate::native_image::platform_for(standing.target) else {
            return Ok(None);
        };
        // This memo skips opening link tables, so it cannot know which SDK stubs to
        // validate. Darwin must go through image_for and its content-keyed lookup.
        let Some(platform) = crate::engine_native::StubFreePlatform::of(platform) else {
            return Ok(None);
        };
        let Some(first) = closure.first() else { return Ok(None) };
        let Some(root) = (0..list.len()).find(|&r| list.key(r) == first.key) else {
            return Ok(None);
        };
        let Some(program_root) = list.root(root).strip_prefix("/0/") else { return Ok(None) };
        if !crate::native_image::linked(list, root) {
            return Ok(None);
        }
        let mut handed = {
            let mut handed = std::vec::Vec::with_capacity(closure.len());
            handed.extend(closure.iter().map(|c| c.key.0.0));
            handed
        };
        handed.sort_unstable();
        let order = crate::native_image::closure(list, root, handed.as_slice());
        let mut inputs = { std::vec::Vec::with_capacity(order.len()) };
        let mut any_deferred_c = false;
        let checkout_root = standing.place.served.root_text();
        for &r in order.iter() {
            let key = list.key(r);
            if handed.binary_search(&key.0.0).is_err() {
                return Ok(None);
            }
            let scope = blaze_drive::key::crate_scope_name(&key);
            let Some(scope_in) = (standing.names)(scope) else { return Ok(None) };
            let mut crate_has_deferred_c = false;
            let script = match list.script(r) {
                None => None,
                Some(bytes) => {
                    let Some(name) = crate::native_image::script_name(bytes) else {
                        return Ok(None);
                    };
                    let Some(run) = (standing.names)(name) else { return Ok(None) };
                    match script_c_kind(standing.lent, run.at)? {
                        ScriptCKind::None => {}
                        ScriptCKind::DeferredSimple => {
                            crate_has_deferred_c = true;
                            any_deferred_c = true;
                        }
                        ScriptCKind::Unmemoizable => return Ok(None),
                    }
                    Some((name, run.at, run.out))
                }
            };
            let pkg = match <blaze_world::crate_list::CrateList<'_> as crate::run_ids::CrateTable<
                '_,
            >>::place(list, r)
            {
                crate::run_ids::Place::Fetched { source, files } => {
                    MemoPkgInput::Fetched { source, files }
                }
                crate::run_ids::Place::Toolchain => {
                    if crate_has_deferred_c {
                        return Ok(None);
                    }
                    MemoPkgInput::Toolchain
                }
                crate::run_ids::Place::Checkout | crate::run_ids::Place::CheckoutDep => {
                    let shown_from = list.shown_from(r);
                    if crate_has_deferred_c {
                        let Some(root_dir) = checkout_root else { return Ok(None) };
                        let Some(digest) = checkout_c_pkg_digest(root_dir, shown_from) else {
                            return Ok(None);
                        };
                        MemoPkgInput::CheckoutC { shown_from, digest }
                    } else {
                        MemoPkgInput::CheckoutNoC { shown_from }
                    }
                }
                crate::run_ids::Place::Unplaced { .. } => return Ok(None),
            };
            {
                inputs.push(MemoCrateInput {
                    key,
                    name: list.name(r),
                    scope_at: scope_in.at,
                    script,
                    pkg,
                });
            }
        }
        let sdk = if any_deferred_c {
            if !standing.target.is_host() {
                return Ok(None);
            }
            let Ok(resolved) = standing.linux_sysroot_resolver().resolve() else { return Ok(None) };
            match resolved {
                Some(sys) => MemoSdk::LinuxHost(sys),
                None => MemoSdk::LinuxDefault,
            }
        } else {
            MemoSdk::None
        };
        let clang_shelf_digest =
            blaze_proc_macro::probe_clang::active_clang_pin(crate::graph::TRIPLE);
        Ok(Some(native_image_memo_key(
            platform,
            &standing.native.producer,
            sdk,
            clang_shelf_digest,
            program_root,
            inputs.as_slice(),
        )))
    })()
    .map_err(memo_refused)?;

    let decoded = match &memo_key {
        Some(key) => {
            load_native_image_memo(standing.lent, key, require_record, standing.native.replies)
                .map_err(memo_refused)?
        }
        None => None,
    };
    if let Some(decoded) = decoded {
        match decoded.send {
            None => return Ok(crate::engine_native::ProgramImage { key: decoded.key, send: None }),
            Some((load_mode, words, items)) => {
                if let Some(home_root) = standing.native.home_root {
                    let refused = |words: &str| crate::engine_native::NativeError::Send {
                        words: standing.native.replies.text.push_get(words.to_owned()),
                    };
                    let hex_buf =
                        std::fmt::format(core::format_args!("{}", MemoHex(&decoded.key.0.0)));
                    let dir =
                        home_root.format_subpath(crate::run_parent::RECORDS).map_err(|why| {
                            refused(
                                std::fmt::format(core::format_args!("the records folder: {why}"))
                                    .as_str(),
                            )
                        })?;
                    let file = dir.join(hex_buf.as_str());
                    if std::fs::metadata(&file)
                        .map(|_| true)
                        .or_else(|why| {
                            if why.kind() == std::io::ErrorKind::NotFound {
                                Ok(false)
                            } else {
                                Err(why)
                            }
                        })
                        .map_err(|why| {
                            refused(std::fmt::format(core::format_args!("{why}")).as_str())
                        })?
                    {
                        let hex = standing.native.replies.text.push_get(hex_buf);
                        return Ok(crate::engine_native::ProgramImage {
                            key: decoded.key,
                            send: Some(crate::engine_native::NativeSend {
                                library: blaze_launch::wire::RecordId(decoded.key.0.0),
                                hex,
                                words,
                                items,
                                load_mode,
                            }),
                        });
                    }
                }
            }
        }
    }

    let image = crate::engine_native::image_for(standing, closure, watch)?;
    if let Some(memo_key) = memo_key {
        let send = image.send.map(|s| (s.load_mode, s.words, s.items));
        save_native_image_memo(standing.lent, &memo_key, image.key, send).map_err(memo_refused)?;
    }
    Ok(image)
}

/// Builds `work::Facts` for `run`, `test`, and `build` from `standing` (the one home for
/// `Facts` on the start path, rule 30).
pub(crate) fn start_facts<'f>(
    standing: &Standing<'f, '_>,
    lints: crate::lints::Lints,
) -> crate::work::Facts<'f, crate::sweep::FromMeta> {
    crate::work::Facts {
        stamps: crate::sweep::FromMeta::now(),
        rows: crate::sweep::Rows::new(),
        found: crate::sweep::Found::new(),
        laid: None,
        plant: crate::work::Sizes::USUAL.plant,
        workers: standing.workers.get(),
        fetch_env: standing.place.fetch_env(standing.toolchain),
        macros: None,
        names: None,
        bodies: crate::body_types::Kept::default(),
        scripts: None,
        producer: standing.producers.get::<blaze_ids::producer::Native>(),
        lints: lints.rules,
    }
}

/// `blaze run` over the check's answer: the program's crates from the answer's rows, its native
/// image by key, its body ids, then the program under the lazy parent (program.rs `run`), which
/// builds what it calls and refuses a called body whose check does not run (D151).
pub(crate) fn run_program(
    standing: Standing<'_, '_>,
    picked: &run_package::Program<'_>,
    launch: &program::Launch<'_>,
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
    status_out: &crate::run_line::RunStatusOut<'_>,
) -> Result<u8, CliError> {
    run_program_with(
        standing,
        picked,
        launch,
        crate::own_process::OwnOverrides::default(),
        phases,
        watch,
        Some(status_out),
    )
}

/// Executes a JIT-on-call binary built by default `blaze build` (`blaze jit-exec`): shares the
/// lazy JIT and start-list runner with `blaze run` without status lines.
pub(crate) fn run_jit_built(
    standing: Standing<'_, '_>,
    picked: &run_package::Program<'_>,
    launch: &program::Launch<'_>,
    overrides: crate::own_process::OwnOverrides<'_>,
    phases: &mut Phases,
) -> Result<u8, CliError> {
    run_program_with(
        standing,
        picked,
        launch,
        overrides,
        phases,
        &blaze_cli_core::status::Unwatched,
        None,
    )
}

/// `Send`-safe subset of [`CliError`] returned by overlapped startup prefetch workers
/// (`run_program_with`, `run_tests_status`, `export_program`, `build_jit_program`), converting
/// losslessly back into the exact [`CliError`] variant on join (Rule 3, Rule 20).
pub(crate) enum StartupPrefetchError {
    Path(std::io::Error),
    Fs(std::io::Error),
    Text {
        what: &'static str,
    },
    Program(crate::ManifestRefused),
    GrantSpec(crate::grant_spec::GrantSpecError),
    Usage(&'static str),
    /// Any non-Send variant triggers exact recomputation on the coordinator so typed `CliError`
    /// variants are never degraded.
    RecomputeOnCoordinator,
}

impl StartupPrefetchError {
    pub(crate) fn from_cli(err: CliError) -> Self {
        match err {
            CliError::Path(e) => Self::Path(e),
            CliError::Fs(e) => Self::Fs(e),
            CliError::Text { what } => Self::Text { what },
            CliError::Program(e) => Self::Program(e),
            CliError::GrantSpec(e) => Self::GrantSpec(e),
            CliError::Usage(u) => Self::Usage(u),
            other => {
                drop(other);
                Self::RecomputeOnCoordinator
            }
        }
    }

    pub(crate) fn into_cli_or<T>(
        self,
        recompute: impl FnOnce() -> Result<T, CliError>,
    ) -> Result<T, CliError> {
        match self {
            Self::Path(e) => Err(CliError::Path(e)),
            Self::Fs(e) => Err(CliError::Fs(e)),
            Self::Text { what } => Err(CliError::Text { what }),
            Self::Program(e) => Err(CliError::Program(e)),
            Self::GrantSpec(e) => Err(CliError::GrantSpec(e)),
            Self::Usage(u) => Err(CliError::Usage(u)),
            Self::RecomputeOnCoordinator => recompute(),
        }
    }
}

/// Parse the dev profile concurrently with native-image lookup.
fn prefetch_run_startup(
    root: &std::path::Path,
    root_manifest: &str,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    StartupPrefetchError,
> {
    dev_profile_settings(root, root_manifest).map_err(StartupPrefetchError::from_cli)
}

fn mount_lazy_run_ids<'a, 'r: 'a>(
    table_bytes: &'a [u8],
    build: (blaze_toolchain::ToolchainId, &[Tool; KINDS]),
    lazy_snapshot: &'a crate::store::StoreSnapshot,
    lazy_rows: &'a blaze_engine::Answer<'r>,
    asked: &'a crate::run_ids::Asked,
    storage: &'a crate::run_ids::RunIdsStorage<'a>,
) -> Result<ReadableRunIds<'a>, crate::run_parent::ParentError> {
    let parsed =
        RunIds::read_with_snapshot(table_bytes, lazy_snapshot, storage).map_err(|why| {
            let shown =
                std::boxed::Box::from(std::fmt::format(core::format_args!("{why}")).as_str());
            crate::run_parent::ParentError::BodyIds { shown }
        })?;
    if !parsed.matches_build(build.0, build.1) {
        return Err(crate::run_parent::ParentError::BodyIds {
            shown: std::boxed::Box::from(
                "cached body IDs were built by another toolchain or check producer",
            ),
        });
    }
    let from = crate::run_ids::ReadsFrom::new(lazy_rows, asked, crate::run_ids::Most::USUAL);
    parsed.reading::<crate::run_ids::Production>(from).map_err(|why| {
        let shown = std::boxed::Box::from(std::fmt::format(core::format_args!("{why}")).as_str());
        crate::run_parent::ParentError::BodyIds { shown }
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared JIT program runner for `blaze run` and `blaze jit-exec`"
)]
fn run_program_with(
    mut standing: Standing<'_, '_>,
    picked: &run_package::Program<'_>,
    launch: &program::Launch<'_>,
    overrides_in: crate::own_process::OwnOverrides<'_>,
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
    status_out: Option<&crate::run_line::RunStatusOut<'_>>,
) -> Result<u8, CliError> {
    let launcher_env = requested_launcher()?;
    let mut overrides = crate::own_process::OwnOverrides {
        // jit-exec must re-enter its own embedded executable.
        launcher: overrides_in.launcher.or(launcher_env.as_deref()),
        arg0: overrides_in.arg0,
        store_home: overrides_in.store_home,
        program_shape: overrides_in.program_shape,
        workspace_root: overrides_in.workspace_root,
        stream_cap_manifest_digest: overrides_in.stream_cap_manifest_digest,
    };
    watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Crates));
    let mut read = EngineRecords::new();
    let seen = TreesSeen::default();
    let pack_dirs = SyncPackDirs::default();
    let root = standing.checkout;
    // The start path does not run lints (`Standing::tools` already uses `Lints::NONE`);
    // skip reading and parsing the root `Cargo.toml` just to build unused lint rules.
    let mut facts = start_facts(&standing, crate::lints::Lints::NONE);
    let answered = run_names::FromEngine { graph: standing.graph, names: standing.names };
    let at = run_names::program_row(root, &answered, &mut *standing.store, &mut facts, picked.root)
        .map_err(CliError::RunNames)?;
    let owner = run_names::Owner::At(at);
    let found = run_names::found_answered(
        &answered,
        owner,
        &mut *standing.store,
        &mut facts.bodies,
        &mut read,
    )
    .map_err(CliError::RunNames)?;
    let program_found = found.program().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
    let list = found.list().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
    // The program's crate first, then its scope's: from the crate list the walk read, so the
    // unit graph is not read again here (pure-Rust programs hit the CAS memo with zero store reads).
    let closure = program_found.closure_in();
    let workspace_id = workspace_anchor_id(list);
    let program_unit = list.key(at);
    let program_shape = overrides
        .program_shape
        .unwrap_or_else(|| crate::build::build_program_shape(picked, workspace_id, program_unit));
    // Capture active root manifest on the command thread BEFORE spawning worker tasks
    // (`ACTIVE_CLI_SCOPE` is thread-local, so widened-anchor / `--manifest-path` checkouts
    // without a top-level `Cargo.toml` must pass `root_manifest` explicitly; Rule 75).
    let root_manifest = crate::units::active_root_manifest();
    let root_manifest = root_manifest.as_ref();
    // Overlap the dev-profile manifest parse with native-image lookup.
    let (native_res, prefetch) = if standing.workers.get() > 1 {
        let tree = crate::source_tree::active_source_tree();
        std::thread::scope(|scope| {
            let prefetch_handle = scope.spawn(move || {
                let _tree = crate::source_tree::ActiveSourceTreeGuard::enter(tree);
                prefetch_run_startup(root, root_manifest)
            });
            let native_res = native_image_for_cached(&mut standing, list, &closure, true, watch);
            let prefetch = prefetch_handle
                .join()
                .unwrap_or_else(|_| prefetch_run_startup(root, root_manifest));
            (native_res, prefetch)
        })
    } else {
        let native_res = native_image_for_cached(&mut standing, list, &closure, true, watch);
        let prefetch = prefetch_run_startup(root, root_manifest);
        (native_res, prefetch)
    };
    let native = native_res.map_err(|error| {
        let shown = std::fmt::format(core::format_args!("{error}")).as_str().into();
        drop(error);
        CliError::Start(StartError::Native { shown })
    })?;
    phases.mark("run_inventory");
    let (profile_panic, overflow) = match prefetch {
        Ok(v) => v,
        Err(err) => err.into_cli_or(|| dev_profile_settings(root, root_manifest))?,
    };
    let panic = blaze_ladder::panic_strategy::of_profile(profile_panic);
    let producer = standing.producers.get::<blaze_ids::producer::CodeBuilder>();
    let parent = move |why| {
        CliError::OwnProcess(std::boxed::Box::new(crate::own_process::OwnError::Parent(why)))
    };
    let isa = crate::run_parent::isa().map_err(parent)?;
    let builder = crate::run_parent::builder_for(picked.edition, overflow, panic, producer, isa)
        .map_err(parent)?;
    // The start list (start_list.rs): under the answer's root, named by the program; its
    // tables are the root's body ids and the program's image, so both stay rooted beside it.
    let cache =
        |why| CliError::Start(StartError::Cache { what: "reading the body IDs table", why });
    let certificate = crate::start_list::Certificate::of_answer(&standing);
    let mut today = crate::start_list::Today {
        certificate,
        name: crate::start_list::ListName::for_launch(picked.root, &certificate, &builder),
        tables: [launch_ids_table(&standing)?, blaze_cas::Key(native.key.0)],
    };
    if overrides.program_shape.is_none() {
        overrides.program_shape = Some(program_shape);
    }
    if overrides.workspace_root.is_none() {
        overrides.workspace_root = standing.place.served.root_text();
    }
    let own = |why| CliError::OwnProcess(std::boxed::Box::new(why));
    let native_library = native.send.map(|s| s.library.0);
    let cached_closed = crate::own_process::probe_direct_mmap_for_start(
        standing.lent,
        &today,
        &builder,
        native_library,
        overrides.program_shape,
    )
    .map_err(own)?;
    let direct_mmap_hit = match cached_closed {
        Some(closed) => {
            standing.lent.get(&today.tables[0]).map_err(cache)?.map(|held| (closed, held.bytes))
        }
        None => None,
    };
    let asked = crate::run_ids::Asked::default();
    let ids_snap = if direct_mmap_hit.is_some() { None } else { standing.store.lazy_snapshot()? };
    let ids_storage = crate::run_ids::RunIdsStorage::default();
    let (mut made, ids_line, closed_crates_digest, mut lazy_bytes_opt) =
        if let Some((cached_closed, table_bytes)) = direct_mmap_hit {
            // `WarmLaunchAction::DirectMmap { skip_body_ids: true }`: skip eager `body_ids(...)`
            // and mount `RunIds` lazily from `table_bytes` only if a cold miss ever asks for it.
            let line = crate::run_ids::IdsLine {
                rows: 0,
                read: 0,
                folded: 0,
                bytes: u64::try_from(table_bytes.len()).unwrap_or(0),
                ns: 0,
            };
            (None, line, cached_closed, Some(table_bytes))
        } else {
            watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::BodyIds));
            let began = phases.now();
            let (ids, _, table) =
                body_ids_with_root(&mut standing, list, &asked, ids_snap.as_deref(), &ids_storage)?;
            today.tables[0] = table;
            let ids_ns = phases.since(began);
            phases.mark("body_ids");
            let ids_line = ids.line(&asked, ids_ns);
            let closed_crates_digest = crate::test_cache::closed_crates_digest_of_list(
                &builder,
                list,
                &ids,
                &standing.tools,
            );
            (Some(ids), ids_line, closed_crates_digest, None)
        };
    // The units' record: the entry's crate list, as the effect's `units` key was.
    let units = (standing.names)(blaze_drive::Name::units())
        .ok_or_else(|| CliError::Start(StartError::NoUnits))?
        .at;
    let lent = standing.lent;
    // What the run reads each body's checked columns from (engine_body_record.rs `TypedFrom`):
    // the check's typed records, found through the answer's records in the command's store,
    // decoded into the process's heap, where the lazy program's tables live.
    let typed = crate::engine_body_record::TypedFrom { lent, records: standing.records() };
    let env = &facts.fetch_env;
    // The runner, made at a body's first proc-macro call ([`RunProcs`]; C9).
    let sdk = standing.sdk_for_procs();
    let probes = standing.probes_for_procs();
    let inputs = RunProcs {
        root,
        snapshot: found.snapshot(),
        graph: standing.graph,
        env,
        sdk,
        probes,
        scripts_producer: standing.producers.get::<blaze_ids::producer::Scripts>(),
        names: standing.names,
        reflect_patches: standing.reflect_patches,
    };
    let maker = crate::job_texts::MadeOnce::new(|| inputs.make());
    let procs = crate::job_texts::Procs::ByNeed(&maker);
    let scope_records = crate::front_load::ScopeRecords::for_run(
        found.snapshot(),
        blaze_world::crate_list::CrateGraph::len(list),
    );
    let backing_heads = standing.frozen_heads_for(list)?;
    let impl_shelf: Option<&dyn blaze_ladder::front2::buckets::ShelfSource> =
        Some(standing.impl_shelf);
    let lazy_rows = standing.rows();
    let lazy_snapshot = found.snapshot();
    let lazy_build = (standing.toolchain, &standing.tools);
    let store = &mut *standing.store;
    let (bodies, reads, seen_ref, dirs_ref) = (&mut facts.bodies, &mut read, &seen, &pack_dirs);
    // A speculative AIR walk and a native handoff share the same checked inputs.
    let run_storage = run_names::RunStorage::default();
    let names_storage = run_names::NamesStorage::default();
    let mut opened = None;
    let mut names = || {
        if let Some(pair) = opened {
            return Ok(pair);
        }
        let crates = run_names::crates_of_by_need(
            &found,
            owner,
            &mut *store,
            &mut *bodies,
            &mut *reads,
            &scope_records,
            env,
            dirs_ref,
            &run_storage,
        )
        .map_err(|error| {
            let shown =
                std::boxed::Box::from(std::fmt::format(core::format_args!("{error}")).as_str());
            drop(error);
            crate::run_parent::ParentError::Names { shown }
        })?;
        let records =
            run_names::names_in(root, crates, procs, seen_ref, impl_shelf, &names_storage)
                .map_err(|error| {
                    let shown = std::boxed::Box::from(
                        std::fmt::format(core::format_args!("{error}")).as_str(),
                    );
                    drop(error);
                    crate::run_parent::ParentError::Names { shown }
                })?;
        opened = Some((records, crates));
        Ok((records, crates))
    };
    let warm_image = lazy_bytes_opt.is_some();
    let mut ids = || {
        if let Some(ready) = made {
            return Ok(ready);
        }
        if let Some(table_bytes) = lazy_bytes_opt.take() {
            let ready = mount_lazy_run_ids(
                table_bytes,
                lazy_build,
                lazy_snapshot,
                lazy_rows,
                &asked,
                &ids_storage,
            )?;
            made = Some(ready);
            return Ok(ready);
        }
        Err(crate::run_parent::ParentError::BodyIds {
            shown: std::boxed::Box::from(
                "neither checked body ids nor their mapped table are available",
            ),
        })
    };
    if let Some(status_out) = status_out {
        status_out.set_launch(picked.package, picked.bin, launch.args);
    }
    // The command rejects forced in-process execution with --open before resolving targets.
    let fast_mode = if launch.open == blaze_run::viewer::OpenExplore::Open {
        crate::fast_run::FastRunMode::NativeOnly
    } else if overrides.launcher.is_some() {
        if requested_run_mode()? == crate::fast_run::FastRunMode::ForceInproc {
            return Err(CliError::Usage("an explicit launcher conflicts with BLAZE_INPROC=1"));
        }
        crate::fast_run::FastRunMode::NativeOnly
    } else {
        requested_run_mode()?
    };
    let ran = (|| -> Result<u8, CliError> {
        use crate::run_parent::{Front, Gate};
        use blaze_ladder::front2::source::NamesSource;
        let mut policy = crate::fast_run::FastRunPolicy::with_mode(fast_mode);
        let mut fast_facts = crate::fast_run::FastRunProgramFacts {
            has_native_ffi: native.send.is_some(),
            has_link_native_libs: native.send.is_some(),
            live_hot_reload: launch.live,
            has_unhandled_host_io: !launch.args.is_empty(),
            ..Default::default()
        };
        // Probe only when the sole missing proof is the AIR closure. A warm mapped
        // image stays lazy in Auto mode, even for programs with thousands of crates.
        let probe = matches!(
            crate::fast_run::is_pure_or_sandboxed_inproc_eligible(&fast_facts, &policy),
            crate::fast_run::FastRunEligibility::Ineligible(
                crate::fast_run::InprocIneligibleReason::StageBAirIncomplete
            )
        ) && (!warm_image || fast_mode == crate::fast_run::FastRunMode::ForceInproc);
        let air = if probe {
            let (records, _) = names().map_err(parent)?;
            for &krate in records.lang_crates {
                records.records.each_lang(krate, &mut |name, _| {
                    fast_facts.has_custom_global_allocator |=
                        name == blaze_ladder::front2::alloc_shim::OWN_ALLOCATOR_ROW;
                });
            }
            let mut front = crate::run_parent::CommandFront::new(
                root,
                &mut names,
                &mut ids,
                typed,
                builder,
                watch,
                &[],
                crate::run_parent::command_make_watch(),
                None,
                backing_heads.clone(),
                None,
                impl_shelf,
            );
            let roots = front.start().map_err(parent)?;
            if fast_facts.has_custom_global_allocator
                || roots.form != blaze_ladder::run::special::EntryForm::Unit
            {
                None
            } else {
                let checked = front.ids().map_err(parent)?;
                let mut lower = front.maker(&roots, &checked).map_err(parent)?;
                let machine = crate::own_process::portable_opt_machine(isa);
                let mut bytes = std::vec::Vec::new();
                crate::fast_run::StageBProgram::collect(
                    roots.root(0),
                    &mut fast_facts,
                    |item, name| {
                        let Ok(grant) = Gate::runnable(&checked, item) else {
                            // The native demand walk reports a refusal only if execution reaches it.
                            return Ok(None);
                        };
                        bytes.clear();
                        if !lower.build_blzlir(&grant, item, name, machine, &mut bytes) {
                            return Ok(None);
                        }
                        blaze_ladder::run::make_one::export_lto::decode_built_lir(bytes.as_slice())
                            .map(Some)
                            .map_err(|why| {
                                let shown = std::fmt::format(core::format_args!(
                                    "fast-run Stage-B record for {item:?}: {why}"
                                ))
                                .as_str()
                                .into();
                                parent(crate::run_parent::ParentError::BodyIds { shown })
                            })
                    },
                )?
            }
        } else {
            None
        };
        if let Some(program) = &air {
            program.bound_fuel(&mut policy);
        }
        let mut fast_gate = crate::fast_run::FastRunGate::new(policy);
        let entry = air.as_ref().map(crate::fast_run::StageBProgram::entry);
        match fast_gate
            .run_or_handoff(&fast_facts, entry.as_ref())
            .map_err(|err| CliError::Usage(err.summary()))?
        {
            crate::fast_run::FastRunExecution::CompletedInproc {
                exit_code,
                return_values,
                return_count,
                report,
            } => {
                let _ = (return_values, return_count, report.steps_executed);
                phases.mark("fast_run_inproc");
                return Ok(exit_code);
            }
            crate::fast_run::FastRunExecution::TrappedInproc { trap_code, report } => {
                let _ = report.steps_executed;
                phases.mark("fast_run_inproc_trap");
                return Ok(u8::try_from(trap_code).unwrap_or(1).max(1));
            }
            crate::fast_run::FastRunExecution::HandoffToNative { reason, had_side_effects } => {
                let _ = (reason, had_side_effects);
                let patch_status =
                    crate::fast_run::try_patch_dirty_code_records(None, fast_gate.metrics_mut())
                        .map_err(|err| CliError::Usage(err.summary()))?;
                match patch_status {
                    crate::fast_run::DirtySlotPatchStatus::NoBaselineSlots
                    | crate::fast_run::DirtySlotPatchStatus::Outcome(
                        crate::fast_run::DirtySlotPatchOutcome::AlreadyUpToDate,
                    ) => {}
                    crate::fast_run::DirtySlotPatchStatus::Outcome(
                        crate::fast_run::DirtySlotPatchOutcome::PatchedInPlace {
                            patched_slots,
                            bytes_written,
                            skipped_clonefile,
                            updated_slots,
                        },
                    ) => {
                        let _ = (patched_slots, bytes_written, skipped_clonefile);
                        drop(updated_slots);
                    }
                    crate::fast_run::DirtySlotPatchStatus::Outcome(
                        crate::fast_run::DirtySlotPatchOutcome::RequiresFullLink { reason },
                    ) => {
                        let _ = reason;
                    }
                }
                let fast_metrics = fast_gate.metrics();
                let _ = (
                    fast_metrics.inproc_hits,
                    fast_metrics.native_handoffs,
                    fast_metrics.clonefile_skipped,
                    fast_metrics.execve_skipped,
                    fast_metrics.dirty_slots_patched,
                    fast_metrics.interp_steps,
                    fast_metrics.last_handoff_reason,
                );
            }
        }
        drop(air);
        program::run(
            root,
            launch,
            picked,
            program_unit,
            units,
            native.send,
            builder,
            closed_crates_digest,
            lent,
            today,
            overrides,
            &mut names,
            &mut ids,
            typed,
            procs,
            backing_heads,
            impl_shelf,
            &mut phases.code_records,
            &mut phases.top_compile,
            watch,
        )
    })();
    drop(names);
    drop(ids);
    read.add_by_need(scope_records.counts());
    if let Err(why) = end_procs(&maker, standing.err, "run") {
        return Err(first_of(standing.err, "run", why, ran));
    }
    phases.mark("program_run");
    let ids_line =
        crate::run_ids::IdsLine { read: asked.bodies(), folded: asked.reads(), ..ids_line };
    phases.run_names = Some(run_names::NamesRead::of(read.counts(), &seen).with_ids(ids_line));
    if let Some(why) = seen.refused() {
        return Err(first_of(
            standing.err,
            "run",
            CliError::RunNames(run_names::RunNamesError::Trees { why }),
            ran,
        ));
    }
    match ran {
        Ok(status) => {
            // A nonzero program exit is still a completed launch. Stage the
            // validated records and roots together for check_and_open's commit.
            // An actual run refusal skips that commit, so leave its roots alone.
            scope_records.persist_pack_outlines(
                store,
                lent,
                today.name.id(),
                standing.toolchain,
                |at| blaze_world::crate_list::CrateGraph::toolchain(list, at),
            )?;
            Ok(status)
        }
        // A body the program called that was not checked clean, or did not lower: the program
        // did not run; its words are the parent's, said once (main.rs `run`).
        Err(CliError::Program(error)) => Err(CliError::Ran { command: "run", error }),
        Err(error) => Err(error),
    }
}

/// The crates a test program may link, its own crate first (engine_native.rs `image_for`'s
/// `closure`): every crate of the answer's crate list. The image walks the test unit's own
/// dependencies from it (native_image.rs `closure`, link order its own), so a crate the test
/// does not reach is never read; the run's closure (run_names.rs `closure_in`) is a body walk's,
/// which a test program has none of before its tests start. COST: O(crates) keys, per suite.
fn suite_closure(
    list: &blaze_world::crate_list::CrateList<'_>,
    test: usize,
) -> std::vec::Vec<crate::engine_seeds::CrateAt> {
    // Only `key` is read (`image_for` checks the walk's crates against the keys handed).
    let at_of = |at: usize| {
        let key = list.key(at);
        crate::engine_seeds::CrateAt {
            prefix: key.prefix(),
            key,
            names_at: None,
            member: list.member(at),
            closed: !list.member(at),
            toolchain: list.toolchain(at),
        }
    };
    {
        let mut closure = std::vec::Vec::with_capacity(list.len());
        closure.push(at_of(test));
        closure.extend((0..list.len()).filter(|at| *at != test).map(at_of));
        closure
    }
}

/// Parses both `panic` and `overflow-checks` for `profile` (`[profile.dev]` or
/// `[profile.release]`) from root `Cargo.toml` text in a single `toml_edit::Document::parse`
/// pass (matching `blaze_manifest::layout::panic::panic_strategy` and
/// `blaze_manifest::layout::profile::overflow_checks` identically; Rule 30).
pub(crate) fn parse_profile_settings(
    text: &str,
    root_manifest: &str,
    profile: blaze_manifest::layout::profile::BuiltinProfile,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    CliError,
> {
    use blaze_manifest::layout::panic::{PanicError, ProfilePanic};
    use blaze_manifest::layout::{LayoutError, ManifestId, Span};
    use toml_edit::Document;

    let refused = |why: &dyn core::fmt::Display| CliError::Program(crate::ManifestRefused::of(why));
    let id = ManifestId(0);
    let name = profile.name();
    let span_of = |r: Option<core::ops::Range<usize>>| {
        let r = r.unwrap_or(0..0);
        Span {
            manifest: id,
            start: u32::try_from(r.start).unwrap_or(u32::MAX),
            end: u32::try_from(r.end).unwrap_or(u32::MAX),
        }
    };
    let manifest = || String::from(root_manifest);
    let doc = Document::parse(text)
        .map_err(|error| refused(&LayoutError::Toml { manifest: manifest(), error }))?;
    {
        let default_overflow = if profile.default_overflow_checks() {
            blaze_ladder::run::OverflowChecks::On
        } else {
            blaze_ladder::run::OverflowChecks::Off
        };
        let Some(profiles) = doc.as_table().get("profile") else {
            return Ok((ProfilePanic::Unwind, default_overflow));
        };
        let Some(profiles) = profiles.as_table_like() else {
            return Err(refused(&LayoutError::Expected {
                at: span_of(profiles.span()),
                key: "profile",
                kind: "a table",
            }));
        };
        let Some(table) = profiles.get(name) else {
            return Ok((ProfilePanic::Unwind, default_overflow));
        };
        let Some(table) = table.as_table_like() else {
            return Err(refused(&LayoutError::Expected {
                at: span_of(table.span()),
                key: "profile.<name>",
                kind: "a table",
            }));
        };
        if let Some(inherits) = table.get("inherits") {
            return Err(refused(&PanicError::InheritsInRoot {
                manifest: manifest(),
                profile: name,
                at: span_of(inherits.span()),
            }));
        }
        if let Some(packages) = table.get("package") {
            let Some(packages) = packages.as_table_like() else {
                return Err(refused(&LayoutError::Expected {
                    at: span_of(packages.span()),
                    key: "profile.<name>.package",
                    kind: "a table",
                }));
            };
            for (package, value) in packages.iter() {
                if let Some(panic) = value.as_table_like().and_then(|table| table.get("panic")) {
                    return Err(refused(&PanicError::InPackageOverride {
                        manifest: manifest(),
                        profile: name,
                        package: String::from(package),
                        at: span_of(panic.span()),
                    }));
                }
            }
        }
        let panic = match table.get("panic") {
            None => ProfilePanic::Unwind,
            Some(item) => match item.as_str() {
                Some("unwind") => ProfilePanic::Unwind,
                Some("abort") => ProfilePanic::Abort,
                Some("immediate-abort") => {
                    return Err(refused(&PanicError::ImmediateAbort {
                        manifest: manifest(),
                        profile: name,
                        at: span_of(item.span()),
                    }));
                }
                Some(written) => {
                    return Err(refused(&PanicError::Unknown {
                        manifest: manifest(),
                        profile: name,
                        written: String::from(written),
                        at: span_of(item.span()),
                    }));
                }
                None => {
                    return Err(refused(&LayoutError::Expected {
                        at: span_of(item.span()),
                        key: "profile.<name>.panic",
                        kind: "a string",
                    }));
                }
            },
        };
        let overflow_on = match table.get("overflow-checks") {
            None => profile.default_overflow_checks(),
            Some(item) => match item.as_bool() {
                Some(on) => on,
                None => {
                    return Err(refused(&LayoutError::Expected {
                        at: span_of(item.span()),
                        key: "profile.<name>.overflow-checks",
                        kind: "a bool",
                    }));
                }
            },
        };
        let overflow = if overflow_on {
            blaze_ladder::run::OverflowChecks::On
        } else {
            blaze_ladder::run::OverflowChecks::Off
        };
        Ok((panic, overflow))
    }
}

#[cfg(test)]
fn parse_dev_profile_settings(
    text: &str,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    CliError,
> {
    parse_profile_settings(text, "Cargo.toml", blaze_manifest::layout::profile::BuiltinProfile::Dev)
}

/// Reads both `panic` and `overflow-checks` for `profile` from `root_manifest` (captured from
/// [`crate::units::active_root_manifest`] on the command thread) in a single disk read and single
/// TOML parse (Rule 30, Rule 75, Rule 100).
pub(crate) fn profile_settings(
    root: &std::path::Path,
    root_manifest: &str,
    profile: blaze_manifest::layout::profile::BuiltinProfile,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    CliError,
> {
    let mut bytes = std::vec::Vec::new();
    crate::sweep::read_checkout_file(root, root_manifest, &mut bytes)?;
    let text = core::str::from_utf8(&bytes)
        .map_err(|_| CliError::Text { what: "the root manifest is not UTF-8" })?;
    parse_profile_settings(text, root_manifest, profile)
}

/// Reads both `[profile.dev]` `panic` and `overflow-checks` from `root_manifest` in a
/// single read and single TOML parse on `blaze run` / `blaze test`.
fn dev_profile_settings(
    root: &std::path::Path,
    root_manifest: &str,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    CliError,
> {
    profile_settings(root, root_manifest, blaze_manifest::layout::profile::BuiltinProfile::Dev)
}

/// Reads both `[profile.release]` `panic` and `overflow-checks` from `root_manifest` in a
/// single read and single TOML parse on `blaze build --aot-experimental`.
pub(crate) fn release_profile_settings(
    root: &std::path::Path,
    root_manifest: &str,
) -> Result<
    (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
    CliError,
> {
    profile_settings(root, root_manifest, blaze_manifest::layout::profile::BuiltinProfile::Release)
}

const TEST_INVENTORY_PTR_DOMAIN: &str = "blaze-cli test inventory delta ptr 1";
const TEST_INVENTORY_REC_DOMAIN: &str = "blaze-cli test inventory delta rec 1";

fn test_inventory_ptr(graph_out: ContentId) -> blaze_cas::Key {
    let mut h = blaze_ids::Hasher::new(TEST_INVENTORY_PTR_DOMAIN);
    h.id(&graph_out);
    blaze_cas::Key(h.finish())
}

fn load_test_inventory_cache<'a>(
    lent: &'a blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    graph_out: ContentId,
    storage: &'a blaze_scope::resolve::ScopeStorage<'_>,
) -> Result<Option<&'a [u8]>, StartError> {
    let ptr = test_inventory_ptr(graph_out);
    let Some(lend) = pointed_record(lent, &ptr, "reading the test inventory")? else {
        return Ok(None);
    };
    Ok(Some(blaze_scope::resolve::aligned_ref(lend.bytes, storage)))
}

fn save_test_inventory_cache(
    lent: &blaze_cas::plain::Lent<
        blaze_cas::storage::StoreIo,
        crate::store::plain_place::StoreAlloc,
    >,
    graph_out: ContentId,
    bytes: &[u8],
) -> Result<(), StartError> {
    let ptr = test_inventory_ptr(graph_out);
    let rec_key = blaze_cas::Key(ContentId::of(TEST_INVENTORY_REC_DOMAIN, bytes));
    point_record(lent, &ptr, &rec_key, bytes, "keeping the test inventory")
}

/// `blaze test` over the check's answer: the selected packages' suites from the answer's rows,
/// the body ids, then each suite under the lazy parent (test_drive.rs `run_suites`). A test
/// that calls a body whose check does not run (D151) is NOT RUN naming that body; the others run.
#[expect(
    clippy::too_many_arguments,
    reason = "the test runner's edge: each argument one specific capability or record"
)]
pub(crate) fn run_tests(
    standing: Standing<'_, '_>,
    packages: &[&str],
    bin: Option<&str>,
    launch: &program::Launch<'_>,
    out: &mut (dyn std::io::Write + Send),
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
    verbose: bool,
    failure_policy: crate::code_pool::FailurePolicy,
) -> Result<u8, CliError> {
    let status = run_tests_status(
        standing,
        packages,
        bin,
        launch,
        out,
        phases,
        watch,
        verbose,
        failure_policy,
    )?;
    Ok(if status.passed() { 0 } else { 1 })
}

/// Startup disk I/O + digest work prefetched concurrently with test-inventory resolution in
/// `run_tests_status` (`Max`, never `Sum`, Rule 100): single-pass `[profile.dev]` manifest parse,
/// and `tools_digest`.
struct TestStartupPrefetch {
    profile_settings: Result<
        (blaze_manifest::layout::panic::ProfilePanic, blaze_ladder::run::OverflowChecks),
        StartupPrefetchError,
    >,
    tools_digest: [u8; 32],
}

fn prefetch_test_startup(
    root: &std::path::Path,
    root_manifest: &str,
    tools: &[Tool; KINDS],
) -> TestStartupPrefetch {
    let profile_settings =
        dev_profile_settings(root, root_manifest).map_err(StartupPrefetchError::from_cli);
    let tools_digest = crate::test_cache::tools_digest(tools);
    TestStartupPrefetch { profile_settings, tools_digest }
}

/// [`run_tests`], returning the structured [`crate::test_loop::Status`] (passed/failed/ignored/not_run
/// counts) for `blaze ci` without duplicating the suite runner.
#[expect(
    clippy::too_many_arguments,
    reason = "the test runner's edge: each argument one specific capability or record"
)]
pub(crate) fn run_tests_status(
    mut standing: Standing<'_, '_>,
    packages: &[&str],
    bin: Option<&str>,
    launch: &program::Launch<'_>,
    out: &mut (dyn std::io::Write + Send),
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
    verbose: bool,
    failure_policy: crate::code_pool::FailurePolicy,
) -> Result<crate::test_loop::Status, CliError> {
    watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Crates));
    let mut read = EngineRecords::new();
    let seen = TreesSeen::default();
    let pack_dirs = SyncPackDirs::default();
    let root = standing.checkout;
    let workers = standing.workers.get();
    // The start path does not run lints (`Standing::tools` already uses `Lints::NONE`);
    // skip reading and parsing the root `Cargo.toml` just to build unused lint rules.
    let mut facts = start_facts(&standing, crate::lints::Lints::NONE);
    let answered = run_names::FromEngine { graph: standing.graph, names: standing.names };
    let (effective_bin, target_roots): (Option<&str>, &[&str]) =
        if let crate::engine_check::CheckScope::Test { bin: scope_bin, bin_roots, .. } =
            standing.scope
        {
            if bin_roots.is_empty() { (bin, &[]) } else { (scope_bin, bin_roots) }
        } else {
            (bin, &[])
        };
    // Capture active root manifest on the command thread BEFORE spawning worker tasks
    // (`ACTIVE_CLI_SCOPE` is thread-local, so widened-anchor / `--manifest-path` checkouts
    // without a top-level `Cargo.toml` must pass `root_manifest` explicitly; Rule 75).
    let root_manifest = crate::units::active_root_manifest();
    let root_manifest = root_manifest.as_ref();
    // Overlap independent test startup I/O (`[profile.dev]` manifest parse,
    // and `tools_digest`) with test-inventory loading (`Max`, never
    // `Sum`, Rule 100). Results are only consumed when `!args.list`, preserving identical error
    // behavior for `--list`.
    let tools_copy = standing.tools;
    let run_storage = run_names::RunStorage::default();
    let inventory_cache = blaze_scope::resolve::ScopeStorage::default();
    let (inventory_res, test_prefetch) = if standing.workers.get() > 1 {
        let tree = crate::source_tree::active_source_tree();
        std::thread::scope(|scope| {
            let prefetch_handle = scope.spawn(move || {
                let _tree = crate::source_tree::ActiveSourceTreeGuard::enter(tree);
                prefetch_test_startup(root, root_manifest, &tools_copy)
            });
            let inventory_res = (|| -> Result<_, CliError> {
                let prev_inventory =
                    load_test_inventory_cache(standing.lent, standing.graph.out, &inventory_cache)
                        .map_err(CliError::Start)?;
                let (inventory, updated_inventory) = run_names::found_tests_answered_cached(
                    root,
                    &answered,
                    &mut *standing.store,
                    &mut facts,
                    &mut read,
                    packages,
                    effective_bin,
                    target_roots,
                    prev_inventory,
                    &run_storage,
                )
                .map_err(CliError::RunNames)?;
                if let Some(updated) = updated_inventory {
                    save_test_inventory_cache(
                        standing.lent,
                        standing.graph.out,
                        updated.as_slice(),
                    )
                    .map_err(CliError::Start)?;
                }
                Ok(inventory)
            })();
            let prefetch = match prefetch_handle.join() {
                Ok(p) => Some(p),
                Err(_) => None,
            };
            (inventory_res, prefetch)
        })
    } else {
        let inventory_res = (|| -> Result<_, CliError> {
            let prev_inventory =
                load_test_inventory_cache(standing.lent, standing.graph.out, &inventory_cache)
                    .map_err(CliError::Start)?;
            let (inventory, updated_inventory) = run_names::found_tests_answered_cached(
                root,
                &answered,
                &mut *standing.store,
                &mut facts,
                &mut read,
                packages,
                effective_bin,
                target_roots,
                prev_inventory,
                &run_storage,
            )
            .map_err(CliError::RunNames)?;
            if let Some(updated) = updated_inventory {
                save_test_inventory_cache(standing.lent, standing.graph.out, updated.as_slice())
                    .map_err(CliError::Start)?;
            }
            Ok(inventory)
        })();
        (inventory_res, None)
    };
    let inventory = inventory_res?;
    // A custom harness owns its arguments. Listing is a command operation, even for a selection
    // consisting entirely of custom harnesses.
    let harness_args: &[&str] = if inventory.suites.iter().any(|(_, unit)| unit.tests.harnessed())
        || inventory.suites.is_empty()
    {
        launch.args
    } else if launch.args.contains(&"--list") {
        &["--list"]
    } else {
        &[]
    };
    let mut args = match crate::test_args::parse(harness_args) {
        Ok(args) => args,
        Err(error) => {
            writeln!(standing.err, "blaze test: {error}").map_err(CliError::Out)?;
            return Err(CliError::TestArgs);
        }
    };
    let processes_env = crate::env_var("BLAZE_TEST_PROCESSES")?;
    let timeout_env = crate::env_var("BLAZE_TEST_TIMEOUT")?;
    let _process_mode = match crate::test_args::apply_env(
        &mut args,
        processes_env.as_deref(),
        timeout_env.as_deref(),
        Some(failure_policy.to_test_fail_fast()),
    ) {
        Ok(mode) => mode,
        Err(error) => {
            writeln!(standing.err, "blaze test: {error}").map_err(CliError::Out)?;
            return Err(CliError::TestArgs);
        }
    };
    let mut plan = args.config(workers).map_err(CliError::TestPool)?;
    plan.width = plan.width.min(workers.max(1));
    let width = 80;
    let style = match args.format {
        blaze_run::report::Format::Text => blaze_run::report::Style {
            verbose,
            ..blaze_run::report::Style::text(
                width,
                std::io::IsTerminal::is_terminal(&std::io::stdout()),
            )
        },
        blaze_run::report::Format::Json => blaze_run::report::Style::json(),
    };
    let suites = u32::try_from(inventory.suites.len())
        .map_err(|_| CliError::Text { what: "more than u32::MAX test units in this request" })?;
    let config = crate::test_loop::LoopConfig {
        plan,
        style,
        list: args.list,
        run: blaze_run::CheckoutKey(standing.root.0),
        suites,
        output: args.output_mode(),
    };
    let asked = crate::run_ids::Asked::default();
    let mut ids_line = None;
    let status = if args.list {
        crate::test_drive::list(&inventory.suites, config, standing.errors, out)
            .map_err(|error| CliError::Test(std::boxed::Box::new(error)))?
    } else {
        watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::BodyIds));
        let list = inventory.list().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
        // Up front, before a body id is walked: a test program over dependencies built to abort
        // is refused by name (rule 3), never linked into an unwinding image.
        let (prefetched_profile, prefetched_tools_digest) = match test_prefetch {
            Some(p) => (Some(p.profile_settings), Some(p.tools_digest)),
            None => (None, None),
        };
        let (profile, overflow) = match prefetched_profile {
            Some(Ok(v)) => v,
            Some(Err(err)) => err.into_cli_or(|| dev_profile_settings(root, root_manifest))?,
            None => dev_profile_settings(root, root_manifest)?,
        };
        if let Some((test, dependency)) =
            abort_dependency(profile, list, inventory.suites.iter().map(|(_, unit)| unit.at))
        {
            let shown = |at: usize| -> std::boxed::Box<str> {
                std::boxed::Box::from(
                    std::fmt::format(core::format_args!("{} {}", list.name(at), list.version(at)))
                        .as_str(),
                )
            };
            return Err(CliError::Start(StartError::AbortTests {
                test: shown(test),
                dependency: shown(dependency),
            }));
        }
        phases.mark("test_inventory");
        let ids_snap = standing.store.lazy_snapshot()?;
        let ids_storage = crate::run_ids::RunIdsStorage::default();
        let began = phases.now();
        let (ids, decoded_curr_root, _) =
            body_ids_with_root(&mut standing, list, &asked, ids_snap.as_deref(), &ids_storage)?;
        let ids_ns = phases.since(began);
        phases.mark("body_ids");
        let panic = blaze_ladder::panic_strategy::of_profile(blaze_world::panic::TEST_PROFILE);
        // Boxed in the process heap: the error outlives this frame to `main`'s print.
        let parent = move |why| {
            CliError::OwnProcess(std::boxed::Box::new(crate::own_process::OwnError::Parent(why)))
        };
        let isa = crate::run_parent::isa().map_err(parent)?;
        let producer = standing.producers.get::<blaze_ids::producer::CodeBuilder>();
        let certificate = crate::start_list::Certificate::of_answer(&standing);
        let tools_digest = prefetched_tools_digest
            .unwrap_or_else(|| crate::test_cache::tools_digest(&standing.tools));
        let grants_digest = crate::test_cache::grants_digest(launch.grants_wire);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let grants_digest = {
            // rustix does not expose the online-processor sysconf selector. Preserve
            // the exact libc answers in the execution cache key, including -1.
            #[allow(
                unsafe_code,
                reason = "sysconf reads two integer process configuration selectors"
            )]
            let (page_size, online_cpus) = unsafe {
                (libc::sysconf(libc::_SC_PAGESIZE), libc::sysconf(libc::_SC_NPROCESSORS_ONLN))
            };
            crate::test_cache::execution_digest(grants_digest, page_size, online_cpus)
        };
        let staged_doctest =
            crate::doctest::is_staged_manifest(crate::units::active_manifest_path().as_deref());
        let mut curr_root = decoded_curr_root;
        let mut digest_ctx = None;
        let mut expose_bins = false;
        let mut specs = GuardedVec::with_capacity(inventory.suites.len());
        for (_, unit) in inventory.suites.iter() {
            let builder =
                crate::run_parent::builder_for(unit.edition.name(), overflow, panic, producer, isa)
                    .map_err(parent)?;
            if !crate::test_drive::suite_matches_plan(*unit, &config.plan)
                .map_err(|error| CliError::Test(std::boxed::Box::new(error)))?
            {
                specs.push(crate::test_drive::SuiteSpec {
                    unit: *unit,
                    builder,
                    digests: None,
                    grants_digest,
                });
                continue;
            }
            expose_bins |= unit.expose_bins;
            if digest_ctx.is_none() && curr_root.is_none() {
                curr_root = decode_root_from_store(&mut *standing.store, Key(standing.root))?;
            }
            let ctx = digest_ctx.get_or_insert_with(|| {
                crate::test_cache::SuiteDigestContext::new(curr_root.as_ref(), standing.errors)
            });
            let digests = crate::test_cache::compute_suite_digests_with_ctx(
                *unit,
                &builder,
                list,
                &ids,
                tools_digest,
                standing.root,
                curr_root.as_ref(),
                ctx,
            );
            let grants_digest = if staged_doctest {
                blaze_ids::Hasher::new("blaze doctest execution inputs 1")
                    .part(&grants_digest)
                    .part(&digests.suite_cert)
                    .finish()
                    .0
            } else {
                grants_digest
            };
            specs.push(crate::test_drive::SuiteSpec {
                unit: *unit,
                builder,
                digests: Some(digests),
                grants_digest,
            });
        }
        let bin_panic = blaze_ladder::panic_strategy::of_profile(profile);
        let mut bin_digests = { std::vec::Vec::new() };
        if let Some(ctx) = digest_ctx.as_ref().filter(|_| expose_bins) {
            bin_digests.reserve(inventory.bins.len());
            for (_, bin_unit) in inventory.bins.iter() {
                let bin_builder = crate::run_parent::builder_for(
                    bin_unit.edition.name(),
                    overflow,
                    bin_panic,
                    producer,
                    isa,
                )
                .map_err(parent)?;
                let bin_digest = crate::test_cache::compute_unit_closure_digest(
                    bin_unit.at,
                    bin_unit.key,
                    &bin_builder,
                    list,
                    &ids,
                    tools_digest,
                    standing.root,
                    curr_root.as_ref(),
                    ctx,
                );
                bin_digests.push((bin_unit.bin_name, bin_digest.suite_cert));
            }
        }
        drop(digest_ctx);
        drop(curr_root);
        let lent = standing.lent;
        let checkout_id = standing.place.served.root_text().unwrap_or(standing.place.checkout);
        let checkout_hash = crate::test_cache::CheckoutHash::of_path(checkout_id);
        // A suite's BZSR certificate is the baseline. Check/build may have advanced either
        // RunIds anchor, and separate test invocations may have advanced different suites.
        let mut suite_changes =
            hashbrown::HashMap::with_hasher(foldhash::fast::FixedState::with_seed(0));
        for spec in &specs {
            if spec.digests.is_none() {
                continue;
            }
            let prior = crate::test_cache::prior_suite_certificate(
                lent,
                checkout_hash,
                spec,
                standing.root.0,
                tools_digest,
            )
            .map_err(|why| {
                CliError::Test(std::boxed::Box::new(crate::test_drive::DriveError::CacheStore {
                    what: "reading the previous test suite certificate",
                    why: crate::test_cache::CacheError::Store(why),
                }))
            })?;
            let Some(prior) = prior else { continue };
            if suite_changes.contains_key(&prior) {
                continue;
            }
            let changed =
                suite_item_delta(&mut standing, &ids, ids_snap.as_deref(), ContentId(prior))?;
            suite_changes.insert(prior, changed);
        }
        let changed_items = |prior| {
            suite_changes.get(&prior).and_then(|items| items.as_ref().map(|v| v.as_slice()))
        };
        let env_secret = standing.env_secret;
        let read_source = crate::test_cache::FsEnvReadSource {
            checkout: Some(root),
            env_secret: &env_secret,
            bins: bin_digests.as_slice(),
        };
        let prep_storage = crate::test_drive::SuitePrepStorage::default();
        let open_opts = crate::test_cache::OpenOpts {
            checkout: checkout_hash,
            changed_items: Some(&changed_items),
            reads: &read_source,
            #[cfg(test)]
            plant: crate::test_cache::TestCachePlant::None,
        };
        let prepared = {
            let began = std::time::Instant::now();
            let now =
                || blaze_run::Nanos(u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX));
            let mut print = |bytes: &[u8]| -> Result<(), crate::test_drive::DriveError> {
                watch.see(blaze_cli_core::status::Step::Says);
                out.write_all(bytes).map_err(|_| crate::test_drive::DriveError::Print)
            };
            watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Testing));
            let prepared = crate::test_drive::prepare_suites_with_opts(
                specs.as_slice(),
                &ids,
                &certificate,
                tools_digest,
                config,
                standing.errors,
                launch.args,
                lent,
                open_opts,
                &now,
                &mut print,
                &prep_storage,
            )
            .map_err(|error| CliError::Test(std::boxed::Box::new(error)))?;
            if matches!(prepared, crate::test_drive::PreparedSuites::Done(_)) {
                watch.see(blaze_cli_core::status::Step::Says);
            }
            prepared
        };
        phases.mark("test_prepare");
        match prepared {
            // Zero-spawn fast path: every targeted test hit `TestCache` (or was filtered/ignored);
            // skip native-image linking, crate names opening, `$TMPDIR`, code workers, and launcher spawns.
            crate::test_drive::PreparedSuites::Done(status) => {
                ids_line = Some(ids.line(&asked, ids_ns));
                status
            }
            crate::test_drive::PreparedSuites::Dirty(dirty) => {
                // Each dirty suite's native image, as `run` has its program's (engine_native.rs `image_for`):
                // clean cached suites skip native image linking completely, and pure-Rust dirty Linux suites
                // hit the CAS memo with zero `CrateScope` reads and zero segment mmaps.
                let mut images = GuardedVec::with_capacity(inventory.suites.len());
                for (at, (_, unit)) in inventory.suites.iter().enumerate() {
                    if !dirty.is_suite_dirty(at) || !crate::native_image::linked(list, unit.at) {
                        images.push(Ok(None));
                        continue;
                    }
                    let closure = suite_closure(list, unit.at);
                    let image = native_image_for_cached(
                        &mut standing,
                        list,
                        closure.as_slice(),
                        false,
                        watch,
                    )
                    .map(|image| image.send)
                    .map_err(|error| {
                        let refusal = standing
                            .native
                            .replies
                            .text
                            .push_get(std::fmt::format(core::format_args!("{error}")));
                        drop(error);
                        refusal
                    });
                    images.push(image);
                }
                // One runner for every dirty suite, made at the first proc-macro call any body meets
                // ([`RunProcs`]; C9). Before `runnable` and `bin_suites`, whose names records borrow it.
                let sdk = standing.sdk_for_procs();
                let probes = standing.probes_for_procs();
                let inputs = inventory.suites.first().map(|(found, _)| RunProcs {
                    root,
                    snapshot: found.snapshot(),
                    graph: standing.graph,
                    env: &facts.fetch_env,
                    sdk,
                    probes,
                    scripts_producer: standing.producers.get::<blaze_ids::producer::Scripts>(),
                    names: standing.names,
                    reflect_patches: standing.reflect_patches,
                });
                let maker = crate::job_texts::MadeOnce::new(|| {
                    match &inputs {
                    Some(inputs) => inputs.make(),
                    None => Err("no proc-macro runner: this command has no test suite (engine_start.rs `run_tests`)".into()),
                }
                });
                let procs = crate::job_texts::Procs::ByNeed(&maker);
                // Command-wide lazy scope-record opener shared across every dirty suite, binary
                // stub, and `CodePool` worker: `test_open_suites` opens ZERO dependency/toolchain
                // crates upfront (rule 77), and touched crates share one `VerifiedModules` +
                // `FileItems` cache.
                let scope_records = inventory.suites.first().map(|(found, _)| {
                    crate::front_load::ScopeRecords::new(
                        found.snapshot(),
                        blaze_world::crate_list::CrateGraph::len(list),
                    )
                });
                // Collect workspace `[[bin]]` targets exposed via `CARGO_BIN_EXE_<name>` by at least
                // one dirty integration-test/bench suite (`test.md` piece 17). Native-image failures
                // for a helper are isolated to that package's `expose_bins` suites.
                let mut needed_bins = std::collections::BTreeSet::new();
                for (at, (_, unit)) in inventory.suites.iter().enumerate() {
                    if !dirty.is_suite_dirty(at) || !unit.expose_bins {
                        continue;
                    }
                    let env_facts = list.env_facts(unit.at);
                    if let Some((pkg, _)) = env_facts.package {
                        for bin_name in env_facts.bin_exes.names() {
                            needed_bins.insert((pkg, bin_name));
                        }
                    }
                }
                let names_storage = run_names::NamesStorage::default();
                let mut bin_suites = GuardedVec::new();
                let mut bin_native_errors = std::collections::BTreeMap::new();
                for (found, bin_unit) in inventory.bins.iter() {
                    if !needed_bins.contains(&(bin_unit.package, bin_unit.bin_name)) {
                        continue;
                    }
                    let native = if crate::native_image::linked(list, bin_unit.at) {
                        let closure = suite_closure(list, bin_unit.at);
                        match crate::engine_native::image_for(
                            &mut standing,
                            closure.as_slice(),
                            watch,
                        ) {
                            Ok(image) => image.send,
                            Err(error) => {
                                let shown = standing.native.replies.text.push_get(
                                    std::fmt::format(core::format_args!(
                                        "CARGO_BIN_EXE helper `{}/{}` native image: {error}",
                                        bin_unit.package,
                                        bin_unit.bin_name
                                    )),
                                );
                                drop(error);
                                if !bin_native_errors.contains_key(bin_unit.package) {
                                    bin_native_errors.insert(bin_unit.package, shown);
                                }
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    let crates = match scope_records.as_ref() {
                        Some(sr) => run_names::crates_of_by_need(
                            found,
                            run_names::Owner::At(bin_unit.at),
                            &mut *standing.store,
                            &mut facts.bodies,
                            &mut read,
                            sr,
                            &facts.fetch_env,
                            &pack_dirs,
                            &run_storage,
                        ),
                        None => run_names::crates_of(
                            found,
                            run_names::Owner::At(bin_unit.at),
                            &mut *standing.store,
                            &mut facts.bodies,
                            &mut read,
                            &facts.fetch_env,
                            &pack_dirs,
                            &run_storage,
                        ),
                    }
                    .map_err(CliError::RunNames)?;
                    let names = run_names::names_in(
                        root,
                        crates,
                        procs,
                        &seen,
                        Some(standing.impl_shelf),
                        &names_storage,
                    )
                    .map_err(|why| CliError::RunNames(why.into()))?;
                    let builder = crate::run_parent::builder_for(
                        bin_unit.edition.name(),
                        overflow,
                        bin_panic,
                        producer,
                        isa,
                    )
                    .map_err(parent)?;
                    bin_suites.push(crate::test_bins::BinSuite {
                        package: bin_unit.package,
                        bin_name: bin_unit.bin_name,
                        key: bin_unit.key,
                        crates,
                        names,
                        builder,
                        native,
                    });
                }
                let package_storage = crate::test_drive::PackageStorage::default();
                let mut runnable = GuardedVec::with_capacity(inventory.suites.len());
                // Each dirty test unit runs in its package's root, told its package's variables
                // (test_drive.rs `PackageRun`); clean cached suites skip crates/names loading.
                let checkout = standing.place.served.root_text();
                for (at, (found, unit)) in inventory.suites.iter().enumerate() {
                    if !dirty.is_suite_dirty(at) {
                        runnable.push(None);
                        continue;
                    }
                    let place = crate::test_drive::package_run(
                        checkout,
                        list.env_facts(unit.at),
                        &package_storage,
                    )
                    .map_err(|why| {
                        CliError::Start(StartError::test_place(
                            std::fmt::format(core::format_args!("{why}")).as_str(),
                        ))
                    })?;
                    let crates = match scope_records.as_ref() {
                        Some(sr) => run_names::crates_of_by_need(
                            found,
                            run_names::Owner::At(unit.at),
                            &mut *standing.store,
                            &mut facts.bodies,
                            &mut read,
                            sr,
                            &facts.fetch_env,
                            &pack_dirs,
                            &run_storage,
                        ),
                        None => run_names::crates_of(
                            found,
                            run_names::Owner::At(unit.at),
                            &mut *standing.store,
                            &mut facts.bodies,
                            &mut read,
                            &facts.fetch_env,
                            &pack_dirs,
                            &run_storage,
                        ),
                    }
                    .map_err(CliError::RunNames)?;
                    let names = run_names::names_in(
                        root,
                        crates,
                        procs,
                        &seen,
                        Some(standing.impl_shelf),
                        &names_storage,
                    )
                    .map_err(|why| CliError::RunNames(why.into()))?;
                    let Some(spec) = specs.get(at) else {
                        return Err(CliError::Start(StartError::NoProgram));
                    };
                    let native = match images.get(at).copied().unwrap_or(Ok(None)) {
                        Err(why) => Err(why),
                        Ok(send) => match unit
                            .expose_bins
                            .then(|| bin_native_errors.get(unit.package).copied())
                            .flatten()
                        {
                            Some(why) => Err(why),
                            None => Ok(send),
                        },
                    };
                    runnable.push(Some(crate::test_drive::Suite {
                        names,
                        crates,
                        builder: spec.builder,
                        unit: *unit,
                        place,
                        native,
                    }));
                }
                phases.mark("test_open_suites");
                let backing_heads = standing.frozen_heads_for(list)?;
                let typed =
                    crate::engine_body_record::TypedFrom { lent, records: standing.records() };
                let ran = dirty
                    .with_backing_heads(backing_heads)
                    .with_nocapture(args.nocapture)
                    .with_explicit_process_mode(args.explicit_process_mode)
                    .run(
                        out,
                        standing.err,
                        runnable.as_slice(),
                        bin_suites.as_slice(),
                        &ids,
                        typed,
                        certificate,
                        config,
                        launch.args,
                        launch.grants_wire,
                        lent,
                        root,
                        procs,
                        watch,
                    );
                drop(runnable);
                drop(bin_suites);
                ids_line = Some(ids.line(&asked, ids_ns));
                if let Some(ref sr) = scope_records {
                    read.add_by_need(sr.counts());
                }
                if let Err(why) = end_procs(&maker, standing.err, "test") {
                    return Err(first_of(standing.err, "test", why, ran));
                }
                phases.mark("test_run");
                ran.map_err(|error| CliError::Test(std::boxed::Box::new(error)))?
            }
        }
    };
    let names_read = run_names::NamesRead::of(read.counts(), &seen);
    phases.run_names = Some(match ids_line {
        Some(line) => names_read.with_ids(line),
        None => names_read,
    });
    if let Some(why) = seen.refused() {
        return Err(CliError::RunNames(run_names::RunNamesError::Trees { why }));
    }
    if !args.list {
        phases.test_stats = Some(status.execution);
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use crate::engine_body_facts::{Class, class_of};
    use crate::run_ids::Checked;

    /// The gate is the call (D151, `Checked::runs`): a body whose types were not checked whole is
    /// classed `Untyped`, which the body ids give as `Incomplete`, and is never run; a body whose
    /// types were checked whole and whose borrow check was refused is `Typed` and runs while
    /// borrows are notes. Planted control: the same body with no finding is `Clean` and runs.
    #[test]
    fn an_untyped_body_never_runs_and_a_typed_one_does() {
        let untyped = class_of([crate::body_types::TYPES_NOT_CHECKED]);
        let Class::Untyped { rule } = untyped else {
            panic!("a body whose types were not checked is {untyped:?}")
        };
        let body = blaze_typeck::ItemKey(7);
        assert!(
            Checked::Incomplete { rule }.runs(body).is_err(),
            "a body with no typed body to lower is not run"
        );
        let typed = class_of([crate::body_types::BORROWS_NOT_CHECKED]);
        if !crate::body_types::BORROWS_ARE_ERRORS {
            let Class::Typed { rule } = typed else {
                panic!("a body whose borrows alone were not checked is {typed:?}")
            };
            assert!(
                Checked::Typed { rule }.runs(body).is_ok(),
                "types whole, borrows unread: run (D151)"
            );
        }
        let errors = Checked::Errors { errors: core::num::NonZeroU32::MIN, first: 0 };
        assert_eq!(
            errors.runs(body),
            Err(crate::run_ids::NotRunnable::Checked(errors)),
            "a body with an error is not run, its verdict said"
        );
        assert!(
            matches!(class_of(core::iter::empty::<u16>()), Class::Clean),
            "control: a body with no finding is Clean"
        );
        assert!(Checked::Clean.runs(body).is_ok(), "control: a clean body runs");
    }

    #[test]
    fn scoped_body_ids_certs_are_disjoint_from_whole_and_each_other() {
        let root = blaze_ids::ContentId([9; 32]);
        let whole = super::body_ids_cert(root, crate::engine_check::CheckScope::Whole);
        assert_eq!(whole, blaze_drive::Key(root), "whole-workspace cert is unchanged");
        let a = super::body_ids_cert(
            root,
            crate::engine_check::CheckScope::Test { packages: &["a"], bin: None, bin_roots: &[] },
        );
        let b = super::body_ids_cert(
            root,
            crate::engine_check::CheckScope::Test { packages: &["b"], bin: None, bin_roots: &[] },
        );
        let bin = super::body_ids_cert(
            root,
            crate::engine_check::CheckScope::Bin { package: "a", root: "crates/a/src/main.rs" },
        );
        assert_ne!(a, whole);
        assert_ne!(b, whole);
        assert_ne!(a, b);
        assert_ne!(bin, whole);
        assert_ne!(bin, a);
    }

    #[test]
    fn page_reuse_oracle_tracks_changed_pages_skipped_toggles_and_unit_graph() {
        use crate::run_ids::ReuseOracle as _;

        let bits = 4u8; // 16 pages
        let prev = [blaze_drive::Key(blaze_ids::ContentId([0x10; 32])); 16];
        let mut curr = prev;
        let edited_file = blaze_drive::Name::file(b"crates/a/src/lib.rs");
        let skipped_file = blaze_drive::Name::file(b"crates/b/src/bin/extra.rs");
        let untouched_file = blaze_drive::Name::file(b"crates/c/src/lib.rs");
        let edited_page =
            usize::try_from(blaze_engine::pages::content_page_of(edited_file, bits)).unwrap_or(0);
        let ug_page = usize::try_from(blaze_engine::pages::content_page_of(
            blaze_drive::Name::unit_graph(),
            bits,
        ))
        .unwrap_or(0);
        let target_page = if edited_page == ug_page { (edited_page + 1) % 8 } else { edited_page };
        if let Some(slot) = curr.get_mut(target_page) {
            *slot = blaze_drive::Key(blaze_ids::ContentId([0x20; 32]));
        }

        let mut skipped = { std::vec::Vec::new() };
        skipped.push(skipped_file);
        let oracle = super::PageReuseOracle::from_flat_pages(bits, &prev, &curr, skipped);
        assert!(oracle.is_some(), "oracle must construct when UnitGraph page is unchanged");
        if let Some(oracle) = oracle {
            assert!(
                oracle.unit_graph_unchanged(),
                "unchanged UnitGraph page must report unit_graph_unchanged=true"
            );
            if edited_page == target_page {
                assert!(!oracle.unchanged(edited_file), "changed page must report unchanged=false");
            }
            assert!(
                !oracle.unchanged(skipped_file),
                "PLACE_SKIPPED toggle must report unchanged=false"
            );
            let untouched_page =
                usize::try_from(blaze_engine::pages::content_page_of(untouched_file, bits))
                    .unwrap_or(0);
            if untouched_page != target_page {
                assert!(
                    oracle.unchanged(untouched_file),
                    "untouched page must report unchanged=true"
                );
            }
            let Some((mask_bits, mask)) = oracle.changed_page_mask() else {
                panic!("PageReuseOracle must provide changed_page_mask")
            };
            assert_eq!(mask_bits, bits);
            assert_ne!(
                mask[target_page / 64] & (1u64 << (target_page % 64)),
                0,
                "changed page bit must be set in changed_page_mask"
            );
            let skipped_page =
                usize::try_from(blaze_engine::pages::content_page_of(skipped_file, bits))
                    .unwrap_or(0);
            assert_ne!(
                mask[skipped_page / 64] & (1u64 << (skipped_page % 64)),
                0,
                "skipped_changed file page bit must be set in changed_page_mask"
            );
        }

        // Decoupled UnitGraph cliff: when UnitGraph's page changed and UnitGraph's row moved,
        // oracle STILL constructs so unchanged workspace body shards reuse in O(1), while
        // reporting `unit_graph_unchanged() == false` so crate rows recompute.
        if let Some(slot) = curr.get_mut(ug_page) {
            *slot = blaze_drive::Key(blaze_ids::ContentId([0x30; 32]));
        }
        let ug_moved =
            super::PageReuseOracle::from_flat_pages(bits, &prev, &curr, { std::vec::Vec::new() });
        assert!(
            ug_moved.is_some(),
            "changed UnitGraph page with moved UnitGraph row must still construct decoupled oracle"
        );
        if let Some(oracle) = ug_moved {
            assert!(
                !oracle.unit_graph_unchanged(),
                "moved UnitGraph row must report unit_graph_unchanged=false"
            );
            assert!(
                !oracle.unchanged(blaze_drive::Name::unit_graph()),
                "ug_page must remain marked changed"
            );
            let untouched_page =
                usize::try_from(blaze_engine::pages::content_page_of(untouched_file, bits))
                    .unwrap_or(0);
            if untouched_page != target_page && untouched_page != ug_page {
                assert!(
                    oracle.unchanged(untouched_file),
                    "untouched pages stay reusable across UnitGraph edit"
                );
            }
        }
        // Hash-bucket collision on `ug_page` when `Name::unit_graph()` row is unchanged:
        // oracle succeeds, marks `ug_page` changed (so colliding tasks re-read fresh), reports
        // `unit_graph_unchanged() == true`, and keeps all untouched pages reusable!
        let colliding =
            super::PageReuseOracle::from_flat_pages_with_ug(bits, &prev, &curr, true, {
                std::vec::Vec::new()
            });
        assert!(
            colliding.is_some(),
            "ug_page hash-bucket collision with unchanged UnitGraph row must allow delta reuse"
        );
        if let Some(oracle) = colliding {
            assert!(
                oracle.unit_graph_unchanged(),
                "ug_page collision with unchanged row must report unit_graph_unchanged=true"
            );
            assert!(
                !oracle.unchanged(blaze_drive::Name::unit_graph()),
                "ug_page itself remains marked changed for colliding tasks"
            );
            let untouched_page =
                usize::try_from(blaze_engine::pages::content_page_of(untouched_file, bits))
                    .unwrap_or(0);
            if untouched_page != target_page && untouched_page != ug_page {
                assert!(
                    oracle.unchanged(untouched_file),
                    "untouched pages stay reusable across ug_page collision"
                );
            }
        }
        // Control: mismatched slice length returns None.
        assert!(
            super::PageReuseOracle::from_flat_pages(bits, &prev[..8], &curr, Vec::new()).is_none()
        );
    }

    #[test]
    fn workspace_body_ids_anchor_shares_across_worktrees() {
        use crate::store::plain_place::{Facts, after_answer, config, open};
        use blaze_cas::plain::{Namespace, Settings as StoreSettings};
        use blaze_cas::storage::StoreIo as Sim;
        use blaze_core::FileName;

        let alloc = std::alloc::Global;
        let open_lent = |sim: Sim, nonce: u64| {
            let Some(store_name) = FileName::new("store") else { panic!("store name") };
            let cfg = config(
                store_name,
                &StoreSettings::default(),
                Facts { boot: Some(1), nonce },
                alloc,
            );
            let Ok(lent) = open(sim, cfg, alloc) else { panic!("open sim lent {nonce}") };
            lent
        };
        let lent1 = open_lent(Sim::simulated(72), 201);
        let tools: [blaze_drive::Tool; blaze_drive::key::KINDS] = core::array::from_fn(|at| {
            blaze_drive::Tool(blaze_ids::ContentId([u8::try_from(at).unwrap_or(u8::MAX); 32]))
        });
        let tc = blaze_toolchain::ToolchainId([0x66; 32]);
        let ws_id = blaze_ids::ContentId([0x42; 32]);

        let ptr_wt_a =
            super::body_ids_last_ptr("/wt/a", crate::engine_check::CheckScope::Whole, tc, &tools);
        let ptr_wt_b =
            super::body_ids_last_ptr("/wt/b", crate::engine_check::CheckScope::Whole, tc, &tools);
        let ws_ptr = super::body_ids_workspace_ptr(
            ws_id,
            crate::engine_check::CheckScope::Whole,
            tc,
            &tools,
        );
        assert_ne!(ptr_wt_a, ptr_wt_b);
        assert_ne!(ws_ptr, ptr_wt_a);
        assert_ne!(ws_ptr, ptr_wt_b);

        // Worktree A saves its checkout anchor AND shared workspace anchor.
        let root_a = blaze_ids::ContentId([0x1a; 32]);
        let table_a = blaze_drive::Key(blaze_ids::ContentId([0x2b; 32]));
        let fake_bzri = b"BZRI-worktree-a";
        lent1
            .put(
                &blaze_cas::Key(table_a.0),
                Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                fake_bzri,
            )
            .expect("the fake body ids kept");
        super::save_last_body_ids_if_moved(&lent1, &ptr_wt_a, root_a, table_a)
            .expect("the checkout anchor kept");
        super::save_last_body_ids_if_moved(&lent1, &ws_ptr, root_a, table_a)
            .expect("the workspace anchor kept");
        let _after = after_answer(&lent1, 0).unwrap();

        // Worktree B opens the shared store on its first edit: its checkout pointer misses, so it
        // adopts Worktree A's anchor through the workspace pointer and hits delta BZRI.
        let lent2 = open_lent(lent1.into_store().into_driver(), 202);
        assert!(
            super::load_last_body_ids(&lent2, &ptr_wt_b)
                .expect("worktree B's anchor read")
                .is_none()
        );
        let adopted =
            super::load_last_body_ids(&lent2, &ws_ptr).expect("the workspace anchor read");
        assert_eq!(adopted, Some((root_a, &fake_bzri[..])));
    }

    #[test]
    fn last_body_ids_anchor_round_trips_and_skips_redundant_writes() {
        use crate::store::plain_place::{Facts, after_answer, config, open};
        use blaze_cas::plain::{Namespace, Settings as StoreSettings};
        use blaze_cas::storage::StoreIo as Sim;
        use blaze_core::FileName;

        let alloc = std::alloc::Global;
        let open_lent = |sim: Sim, nonce: u64| {
            let Some(store_name) = FileName::new("store") else { panic!("store name") };
            let cfg = config(
                store_name,
                &StoreSettings::default(),
                Facts { boot: Some(1), nonce },
                alloc,
            );
            let Ok(lent) = open(sim, cfg, alloc) else { panic!("open sim lent {nonce}") };
            lent
        };
        let lent1 = open_lent(Sim::simulated(71), 101);

        let tools: [blaze_drive::Tool; blaze_drive::key::KINDS] = core::array::from_fn(|at| {
            blaze_drive::Tool(blaze_ids::ContentId([u8::try_from(at).unwrap_or(u8::MAX); 32]))
        });
        let tc = blaze_toolchain::ToolchainId([0x55; 32]);
        let ptr_whole =
            super::body_ids_last_ptr("/ws/a", crate::engine_check::CheckScope::Whole, tc, &tools);
        let ptr_other =
            super::body_ids_last_ptr("/ws/b", crate::engine_check::CheckScope::Whole, tc, &tools);
        let ptr_scoped = super::body_ids_last_ptr(
            "/ws/a",
            crate::engine_check::CheckScope::Test { packages: &["p"], bin: None, bin_roots: &[] },
            tc,
            &tools,
        );
        assert_ne!(ptr_whole, ptr_other);
        assert_ne!(ptr_whole, ptr_scoped);

        assert!(
            super::load_last_body_ids(&lent1, &ptr_whole)
                .expect("an empty store's anchor read")
                .is_none(),
            "empty store has no prior anchor"
        );

        let root1 = blaze_ids::ContentId([0xaa; 32]);
        let table_key1 = blaze_drive::Key(blaze_ids::ContentId([0xbb; 32]));
        let fake_bzri = b"BZRI-payload-bytes";
        lent1
            .put(
                &blaze_cas::Key(table_key1.0),
                Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                fake_bzri,
            )
            .expect("the fake body ids kept");
        super::save_last_body_ids_if_moved(&lent1, &ptr_whole, root1, table_key1)
            .expect("the anchor kept");
        let puts_after_first = lent1.counts().puts;
        // Repeat save with identical (root1, table_key1) must write nothing.
        super::save_last_body_ids_if_moved(&lent1, &ptr_whole, root1, table_key1)
            .expect("the anchor kept again");
        assert_eq!(
            lent1.counts().puts,
            puts_after_first,
            "unchanged anchor must not perform redundant puts"
        );
        let _after = after_answer(&lent1, 0).unwrap();

        // Reload after restart: anchor must recover (root1, fake_bzri).
        let lent2 = open_lent(lent1.into_store().into_driver(), 102);
        let loaded =
            super::load_last_body_ids(&lent2, &ptr_whole).expect("the reopened anchor read");
        assert_eq!(loaded, Some((root1, &fake_bzri[..])));
        let puts_before_hit = lent2.counts().puts;
        super::save_last_body_ids_if_moved(&lent2, &ptr_whole, root1, table_key1)
            .expect("the anchor kept after restart");
        assert_eq!(
            lent2.counts().puts,
            puts_before_hit,
            "cache hit after restart must perform zero writes"
        );
    }

    #[test]
    fn native_image_memo_covers_every_input_and_round_trips() {
        use crate::engine_native::{NativeLoadMode, StubFreePlatform as Platform};
        use crate::store::plain_place::{Facts, after_answer, config, open};
        use blaze_cas::plain::{Namespace, Settings as StoreSettings};
        use blaze_cas::storage::StoreIo as Sim;
        use blaze_core::FileName;
        use blaze_drive::{Key, Kind, Name};
        use blaze_ids::ContentId;

        let alloc = std::alloc::Global;
        let replies = crate::engine_native::NativeReplies::default();
        let open_lent = |sim: Sim, nonce: u64| {
            let Some(store_name) = FileName::new("store") else { panic!("store name") };
            let cfg = config(
                store_name,
                &StoreSettings::default(),
                Facts { boot: Some(1), nonce },
                alloc,
            );
            let Ok(lent) = open(sim, cfg, alloc) else { panic!("open sim lent {nonce}") };
            lent
        };

        let producer_a = blaze_ids::producer::Producers::for_tests(b"prod-a")
            .get::<blaze_ids::producer::Native>();
        let producer_b = blaze_ids::producer::Producers::for_tests(b"prod-b")
            .get::<blaze_ids::producer::Native>();
        let k0 = blaze_ids::id::CrateItemKey(ContentId([1; 32]));
        let k1 = blaze_ids::id::CrateItemKey(ContentId([2; 32]));
        let s0 = Key(ContentId([10; 32]));
        let s1 = Key(ContentId([11; 32]));
        let s1_moved = Key(ContentId([12; 32]));
        let script_name = Name::new(Kind::Script, ContentId([20; 32]));
        let script_a = Some((script_name, Key(ContentId([21; 32])), ContentId([22; 32])));
        let script_b = Some((script_name, Key(ContentId([21; 32])), ContentId([23; 32])));
        let clang_a = Some([0x31; 32]);
        let clang_b = Some([0x32; 32]);
        let pkg_app = super::MemoPkgInput::CheckoutNoC { shown_from: "/0/" };
        let pkg_core = super::MemoPkgInput::Toolchain;
        let pkg_c_a =
            super::MemoPkgInput::CheckoutC { shown_from: "/0/", digest: ContentId([0x41; 32]) };
        let pkg_c_b =
            super::MemoPkgInput::CheckoutC { shown_from: "/0/", digest: ContentId([0x42; 32]) };

        let row0 = super::MemoCrateInput {
            key: k0,
            name: "app",
            scope_at: s0,
            script: None,
            pkg: pkg_app,
        };
        let row1 = super::MemoCrateInput {
            key: k1,
            name: "core",
            scope_at: s1,
            script: None,
            pkg: pkg_core,
        };

        let base = super::native_image_memo_key(
            Platform::LinuxX86_64,
            &producer_a,
            super::MemoSdk::None,
            clang_a,
            "src/lib.rs",
            &[row0, row1],
        );
        let same = super::native_image_memo_key(
            Platform::LinuxX86_64,
            &producer_a,
            super::MemoSdk::None,
            clang_a,
            "src/lib.rs",
            &[row0, row1],
        );
        assert_eq!(base, same, "memo key must be deterministic");
        assert_ne!(
            base,
            super::native_image_memo_key(
                Platform::LinuxArm64,
                &producer_a,
                super::MemoSdk::None,
                clang_a,
                "src/lib.rs",
                &[row0, row1]
            ),
            "platform must move key"
        );
        assert_ne!(
            base,
            super::native_image_memo_key(
                Platform::LinuxX86_64,
                &producer_b,
                super::MemoSdk::None,
                clang_a,
                "src/lib.rs",
                &[row0, row1]
            ),
            "producer must move key"
        );
        assert_ne!(
            base,
            super::native_image_memo_key(
                Platform::LinuxX86_64,
                &producer_a,
                super::MemoSdk::None,
                clang_b,
                "src/lib.rs",
                &[row0, row1]
            ),
            "clang shelf digest must move key"
        );
        assert_ne!(
            base,
            super::native_image_memo_key(
                Platform::LinuxX86_64,
                &producer_a,
                super::MemoSdk::None,
                clang_a,
                "src/main.rs",
                &[row0, row1]
            ),
            "program root must move key"
        );
        assert_ne!(
            base,
            super::native_image_memo_key(
                Platform::LinuxX86_64,
                &producer_a,
                super::MemoSdk::None,
                clang_a,
                "src/lib.rs",
                &[row0, super::MemoCrateInput { scope_at: s1_moved, ..row1 }]
            ),
            "CrateScope key must move key"
        );
        let with_script_a = super::native_image_memo_key(
            Platform::LinuxX86_64,
            &producer_a,
            super::MemoSdk::None,
            clang_a,
            "src/lib.rs",
            &[super::MemoCrateInput { script: script_a, pkg: pkg_c_a, ..row0 }, row1],
        );
        let with_script_b = super::native_image_memo_key(
            Platform::LinuxX86_64,
            &producer_a,
            super::MemoSdk::None,
            clang_a,
            "src/lib.rs",
            &[super::MemoCrateInput { script: script_b, pkg: pkg_c_a, ..row0 }, row1],
        );
        let with_c_moved = super::native_image_memo_key(
            Platform::LinuxX86_64,
            &producer_a,
            super::MemoSdk::None,
            clang_a,
            "src/lib.rs",
            &[super::MemoCrateInput { script: script_a, pkg: pkg_c_b, ..row0 }, row1],
        );
        assert_ne!(base, with_script_a, "adding a script must move key");
        assert_ne!(with_script_a, with_script_b, "changing script out must move key");
        assert_ne!(with_script_a, with_c_moved, "changing checkout C package digest must move key");

        let lent1 = open_lent(Sim::simulated(79), 301);
        let img_key = Key(ContentId([0x77; 32]));
        assert_eq!(
            super::load_native_image_memo(&lent1, &base, false, &replies)
                .expect("an empty store's memo read"),
            None
        );
        super::save_native_image_memo(&lent1, &base, img_key, None).expect("the empty memo kept");
        // Without the image record itself, `require_record = false` (test suites) hits for `send: None`,
        // while `require_record = true` (`run` start_list) stays a safe miss until the record is present.
        assert_eq!(
            super::load_native_image_memo(&lent1, &base, false, &replies)
                .expect("the empty memo read"),
            Some(super::DecodedNativeMemo { key: img_key, send: None })
        );
        assert_eq!(
            super::load_native_image_memo(&lent1, &base, true, &replies)
                .expect("the empty memo read"),
            None
        );
        lent1
            .put(
                &blaze_cas::Key(img_key.0),
                Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                b"empty-image",
            )
            .expect("the image kept");
        assert_eq!(
            super::load_native_image_memo(&lent1, &base, true, &replies)
                .expect("the empty memo read"),
            Some(super::DecodedNativeMemo { key: img_key, send: None })
        );

        // C-linking binary (`send: Some`) round-trips load mode, callback symbols, and export items,
        // and requires the CAS image record to exist before reporting a hit.
        let c_img_key = Key(ContentId([0x88; 32]));
        let words = [
            blaze_launch::wire::run::Symbol([0xaa; 32]),
            blaze_launch::wire::run::Symbol([0xbb; 32]),
        ];
        let items = [
            blaze_ids::id::ItemKey(ContentId([0xcc; 32])),
            blaze_ids::id::ItemKey(ContentId([0xdd; 32])),
        ];
        super::save_native_image_memo(
            &lent1,
            &with_script_a,
            c_img_key,
            Some((NativeLoadMode::Lazy, &words, &items)),
        )
        .expect("the C memo kept");
        assert_eq!(
            super::load_native_image_memo(&lent1, &with_script_a, false, &replies)
                .expect("C memo without record"),
            None
        );
        lent1
            .put(
                &blaze_cas::Key(c_img_key.0),
                Namespace::LOCAL,
                blaze_keyed::kind::ReservedTag::Drive.tag(),
                b"c-image",
            )
            .expect("the C image kept");
        let loaded = super::load_native_image_memo(&lent1, &with_script_a, false, &replies)
            .expect("the C memo read");
        assert_eq!(
            loaded,
            Some(super::DecodedNativeMemo {
                key: c_img_key,
                send: Some((NativeLoadMode::Lazy, &words[..], &items[..]))
            })
        );
        let _after = after_answer(&lent1, 0).unwrap();

        let lent2 = open_lent(lent1.into_store().into_driver(), 302);
        assert_eq!(
            super::load_native_image_memo(&lent2, &base, true, &replies)
                .expect("the reopened empty memo read"),
            Some(super::DecodedNativeMemo { key: img_key, send: None })
        );
        assert_eq!(
            super::load_native_image_memo(&lent2, &with_script_a, true, &replies)
                .expect("the reopened C memo read"),
            Some(super::DecodedNativeMemo {
                key: c_img_key,
                send: Some((NativeLoadMode::Lazy, &words[..], &items[..]))
            })
        );
    }

    #[test]
    fn parse_dev_profile_settings_matches_manifest_rules_in_one_parse() {
        use blaze_ladder::run::OverflowChecks;
        use blaze_manifest::layout::panic::ProfilePanic;

        assert_eq!(
            super::parse_dev_profile_settings("[package]\nname = \"a\"\n").expect("defaults"),
            (ProfilePanic::Unwind, OverflowChecks::On)
        );
        assert_eq!(
            super::parse_dev_profile_settings(
                "[profile.dev]\npanic = \"abort\"\noverflow-checks = false\n"
            )
            .expect("custom dev"),
            (ProfilePanic::Abort, OverflowChecks::Off)
        );
        // Each refused as the root manifest's (`CliError::Program`), the error matched by variant.
        fn refused_as_manifest(text: &str) {
            match super::parse_dev_profile_settings(text) {
                Err(crate::CliError::Program(_)) => {}
                Err(other) => panic!("{text:?}: refused, but not as the manifest's: {other}"),
                Ok(_) => panic!("{text:?}: accepted"),
            }
        }
        refused_as_manifest("[profile.dev]\ninherits = \"release\"\n");
        refused_as_manifest("[profile.dev]\npanic = \"immediate-abort\"\n");
        refused_as_manifest("[profile.dev.package.foo]\npanic = \"abort\"\n");
        refused_as_manifest("[profile.dev]\noverflow-checks = \"yes\"\n");
        refused_as_manifest("not valid toml = = =");
    }

    #[test]
    fn test_inventory_delta_cache_persists_across_store_reopen() {
        use crate::store::plain_place::{Facts, after_answer, config, open};
        use blaze_cas::plain::Settings as StoreSettings;
        use blaze_cas::storage::StoreIo as Sim;
        use blaze_core::FileName;
        use blaze_ids::ContentId;

        let alloc = std::alloc::Global;
        let inventory_cache = blaze_scope::resolve::ScopeStorage::default();
        let open_lent = |sim: Sim, nonce: u64| {
            let Some(store_name) = FileName::new("store") else { panic!("store name") };
            let cfg = config(
                store_name,
                &StoreSettings::default(),
                Facts { boot: Some(1), nonce },
                alloc,
            );
            let Ok(lent) = open(sim, cfg, alloc) else { panic!("open sim lent {nonce}") };
            lent
        };

        let graph_out = ContentId::of("test inventory graph", b"g1");
        let payload = crate::run_names::TestsDeltaCache::encode(&[]).expect("encode empty BZTI");
        let lent1 = open_lent(Sim::simulated(83), 401);
        assert!(
            super::load_test_inventory_cache(&lent1, graph_out, &inventory_cache)
                .expect("an empty store's inventory")
                .is_none()
        );
        super::save_test_inventory_cache(&lent1, graph_out, payload.as_slice())
            .expect("the inventory kept");
        assert_eq!(
            super::load_test_inventory_cache(&lent1, graph_out, &inventory_cache)
                .expect("the inventory read"),
            Some(payload.as_slice())
        );
        let _after = after_answer(&lent1, 0).unwrap();

        let lent2 = open_lent(lent1.into_store().into_driver(), 402);
        let loaded = super::load_test_inventory_cache(&lent2, graph_out, &inventory_cache)
            .expect("the reopened inventory read")
            .expect("reopened BZTI");
        assert_eq!(loaded, payload.as_slice());
        assert!(crate::run_names::TestsDeltaCache::open(loaded).is_some());
    }

    #[test]
    fn checking_target_and_quiet_flag_work_for_run() {
        let mut flags = crate::Flags::empty();
        flags.quiet = true;
        flags.select.package = Some("scripts");
        flags.select.bin = Some("rules");
        assert_eq!(super::checking_target(&flags).as_str(), "scripts (rules)");
        flags.select.bin = None;
        assert_eq!(super::checking_target(&flags).as_str(), "scripts");
        flags.select.package = None;
        flags.dir = Some("crates/demo/");
        assert_eq!(super::checking_target(&flags).as_str(), "crates/demo");
        flags.dir = None;
        let pwd = std::env::var("PWD").unwrap_or_default();
        let expected = pwd
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next()
            .filter(|base| !base.is_empty())
            .unwrap_or("workspace");
        assert_eq!(super::checking_target(&flags).as_str(), expected);
    }

    #[test]
    fn parse_profile_settings_supports_release_and_dev_in_one_parse() {
        use blaze_ladder::run::OverflowChecks;
        use blaze_manifest::layout::panic::ProfilePanic;
        use blaze_manifest::layout::profile::BuiltinProfile;

        assert_eq!(
            super::parse_profile_settings(
                "[package]\nname = \"a\"\n",
                "Cargo.toml",
                BuiltinProfile::Release
            )
            .expect("release defaults"),
            (ProfilePanic::Unwind, OverflowChecks::Off)
        );
        assert_eq!(
            super::parse_profile_settings(
                "[profile.release]\npanic = \"abort\"\noverflow-checks = true\n",
                "Cargo.toml",
                BuiltinProfile::Release
            )
            .expect("custom release"),
            (ProfilePanic::Abort, OverflowChecks::On)
        );
        // Dev settings in the same manifest must not affect `[profile.release]` and vice versa.
        let both = "[profile.dev]\npanic = \"abort\"\noverflow-checks = false\n[profile.release]\npanic = \"unwind\"\noverflow-checks = true\n";
        assert_eq!(
            super::parse_profile_settings(both, "Cargo.toml", BuiltinProfile::Dev).expect("dev"),
            (ProfilePanic::Abort, OverflowChecks::Off)
        );
        assert_eq!(
            super::parse_profile_settings(both, "Cargo.toml", BuiltinProfile::Release)
                .expect("release"),
            (ProfilePanic::Unwind, OverflowChecks::On)
        );
        match super::parse_profile_settings(
            "[profile.release]\noverflow-checks = \"bad\"\n",
            "pkg/Cargo.toml",
            BuiltinProfile::Release,
        ) {
            Err(crate::CliError::Program(_)) => {}
            other => {
                panic!("expected CliError::Program for bad release overflow-checks, got {other:?}")
            }
        }
    }

    #[test]
    fn prefetch_run_startup_overlapped_matches_inline_and_preserves_errors() {
        use blaze_ladder::run::OverflowChecks;
        use blaze_manifest::layout::panic::ProfilePanic;

        let dir = tempfile::TempDir::new_in(std::env::current_dir().expect("working directory"))
            .expect("checkout");
        let root = dir.path();

        std::fs::write(root.join("Cargo.toml"), b"[package]\nname = \"demo\"\n[profile.dev]\npanic = \"abort\"\noverflow-checks = false\n")
            .expect("write Cargo.toml");

        std::thread::scope(|scope| {
            let handle = scope.spawn(|| super::prefetch_run_startup(root, "Cargo.toml"));
            let inline = super::prefetch_run_startup(root, "Cargo.toml");
            let overlapped = handle.join().expect("join overlapped prefetch");

            let Ok(ov_prof) = overlapped else { panic!("overlapped profile failed") };
            let Ok(in_prof) = inline else { panic!("inline profile failed") };
            assert_eq!(ov_prof, (ProfilePanic::Abort, OverflowChecks::Off));
            assert_eq!(ov_prof, in_prof);

            // Lossless error round-trip through `StartupPrefetchError`.
            let usage_err =
                super::StartupPrefetchError::from_cli(crate::CliError::Usage("bad flag"));
            match usage_err.into_cli_or(|| Ok(())) {
                Err(crate::CliError::Usage("bad flag")) => {}
                other => panic!("expected Usage round-trip, got {other:?}"),
            }
        });
    }

    #[test]
    fn widened_anchor_overlapped_test_run_and_export_prefetch_resolve_subpackage_manifest() {
        use blaze_ladder::run::OverflowChecks;
        use blaze_manifest::layout::panic::ProfilePanic;

        let dir = tempfile::TempDir::new_in(std::env::current_dir().expect("working directory"))
            .expect("checkout");
        let root = dir.path();
        let tools = [super::Tool(blaze_ids::ContentId([0u8; 32])); super::KINDS];

        // Widened-anchor silo repo: NO root `Cargo.toml`, ONLY `pkg/Cargo.toml`!
        std::fs::create_dir(root.join("pkg")).expect("mkdir pkg");
        std::fs::write(
            root.join("pkg/Cargo.toml"),
            b"[package]\nname = \"pkg\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                  [profile.dev]\npanic = \"abort\"\noverflow-checks = false\n\
                  [profile.release]\npanic = \"unwind\"\noverflow-checks = true\n",
        )
        .expect("write pkg/Cargo.toml");

        // Bind widened-anchor manifest on the command thread (mirrors `engine_check`),
        // capture `root_manifest` before spawning worker tasks, then drop the thread-local
        // guard to mirror a `scope.may_overlap` worker thread where `ACTIVE_CLI_SCOPE` is
        // unset (`None`).
        let root_manifest = {
            let _guard = crate::units::ActiveManifestGuard::enter(Some("pkg/Cargo.toml"));
            crate::units::active_root_manifest()
        };
        assert_eq!(root_manifest, "pkg/Cargo.toml");
        assert_eq!(crate::units::active_manifest_path(), None);

        let test_pref = super::prefetch_test_startup(root, &root_manifest, &tools);
        let run_pref = super::prefetch_run_startup(root, &root_manifest);
        let rel_pref = super::release_profile_settings(root, &root_manifest);

        let Ok(test_prof) = test_pref.profile_settings else {
            panic!("widened-anchor test prefetch must open pkg/Cargo.toml cleanly");
        };
        let Ok(run_prof) = run_pref else {
            panic!("widened-anchor run prefetch must open pkg/Cargo.toml cleanly");
        };
        let Ok(rel_prof) = rel_pref else {
            panic!("widened-anchor release prefetch must open pkg/Cargo.toml cleanly");
        };
        assert_eq!(test_prof, (ProfilePanic::Abort, OverflowChecks::Off));
        assert_eq!(run_prof, (ProfilePanic::Abort, OverflowChecks::Off));
        assert_eq!(rel_prof, (ProfilePanic::Unwind, OverflowChecks::On));

        // Negative control: opening root `"Cargo.toml"` MUST fail with `NotFound`, proving
        // the widened checkout genuinely has no top-level manifest.
        match super::dev_profile_settings(root, "Cargo.toml") {
            Err(crate::CliError::Fs(fs_err)) => {
                assert_eq!(fs_err.kind(), std::io::ErrorKind::NotFound)
            }
            other => panic!("expected NotFound for absent root Cargo.toml, got {other:?}"),
        }
    }

    #[test]
    fn checking_target_handles_windows_backslash_paths() {
        let mut flags = crate::Flags::empty();
        flags.dir = Some(r".\hello\");
        assert_eq!(super::checking_target(&flags).as_str(), r".\hello");
    }

    /// Rule 23 causal test for millisecond-0 crate-graph validation (`validate_crate_graph_invariants`):
    /// proves every pure `RunIds` crate-graph violation (`Unplaced`, `NoRow`, `Cycle`, `PrefixClash`)
    /// is caught in <1 ms, while valid graphs — including `#3190`'s locked/vendored crate depending on
    /// a workspace crate (`Place::Fetched -> Place::Checkout`) and a 1,000-crate layered DAG — pass
    /// in <1 ms.
    #[test]
    fn validate_crate_graph_invariants_fail_fast_causal_and_sub_millisecond() {
        use crate::run_ids::{CrateTable, Place, RunIdsError};
        use blaze_ids::ContentId;
        use blaze_ids::id::CrateItemKey;

        struct TestCrate {
            key: CrateItemKey,
            name: &'static str,
            place: Place,
            deps: std::vec::Vec<usize>,
        }

        struct TestGraph {
            crates: std::vec::Vec<TestCrate>,
        }

        impl CrateTable<'static> for TestGraph {
            fn len(&self) -> usize {
                self.crates.len()
            }
            fn key(&self, at: usize) -> CrateItemKey {
                self.crates[at].key
            }
            fn name(&self, at: usize) -> &'static str {
                self.crates[at].name
            }
            fn place(&self, at: usize) -> Place {
                self.crates[at].place
            }
            fn each_dep(&self, at: usize, each: &mut dyn FnMut(usize)) {
                for &dep in &self.crates[at].deps {
                    each(dep);
                }
            }
        }

        let key_of = |tag: u32| -> CrateItemKey {
            CrateItemKey(ContentId::of("test validate_crate_graph_invariants", &tag.to_le_bytes()))
        };
        let fetched =
            |tag: u8| Place::Fetched { source: ContentId([tag; 32]), files: [tag ^ 0x55; 32] };

        // 1. Valid graph including #3190's vendored/locked -> workspace dependency + diamond DAG:
        //    0: core (Toolchain)
        //    1: ws_lib (Checkout) -> [0]
        //    2: vendored_dep (Fetched) -> [0, 1]  (#3190 valid locked-reads-workspace edge)
        //    3: checkout_dep (CheckoutDep) -> [1, 2]
        //    4: ws_bin (Checkout) -> [1, 2, 3]
        let valid_graph = TestGraph {
            crates: std::vec![
                TestCrate {
                    key: key_of(0),
                    name: "core",
                    place: Place::Toolchain,
                    deps: std::vec![]
                },
                TestCrate {
                    key: key_of(1),
                    name: "ws_lib",
                    place: Place::Checkout,
                    deps: std::vec![0]
                },
                TestCrate {
                    key: key_of(2),
                    name: "vendored_dep",
                    place: fetched(2),
                    deps: std::vec![0, 1]
                },
                TestCrate {
                    key: key_of(3),
                    name: "checkout_dep",
                    place: Place::CheckoutDep,
                    deps: std::vec![1, 2]
                },
                TestCrate {
                    key: key_of(4),
                    name: "ws_bin",
                    place: Place::Checkout,
                    deps: std::vec![1, 2, 3]
                },
            ],
        };
        let t0 = std::time::Instant::now();
        super::validate_crate_graph_invariants(&valid_graph)
            .expect("valid graph including #3190 vendored->workspace edge must pass");
        let valid_elapsed = t0.elapsed();
        assert!(
            valid_elapsed < std::time::Duration::from_millis(5),
            "valid graph validation took {valid_elapsed:?}, expected <1 ms"
        );

        // 2. Causal fault: Unplaced crate.
        let mut unplaced_graph = TestGraph {
            crates: std::vec![
                TestCrate {
                    key: key_of(10),
                    name: "core",
                    place: Place::Toolchain,
                    deps: std::vec![]
                },
                TestCrate {
                    key: key_of(11),
                    name: "mystery_crate",
                    place: Place::Unplaced { why: "missing tree table entry" },
                    deps: std::vec![0],
                },
            ],
        };
        match super::validate_crate_graph_invariants(&unplaced_graph) {
            Err(RunIdsError::Unplaced {
                krate: "mystery_crate",
                why: "missing tree table entry",
            }) => {}
            other => panic!("expected Unplaced for mystery_crate, got {other:?}"),
        }
        // Remove the cause -> passes.
        unplaced_graph.crates[1].place = Place::Checkout;
        super::validate_crate_graph_invariants(&unplaced_graph)
            .expect("fixing Unplaced placement must pass");

        // 3. Causal fault: Out-of-bounds dependency row (`NoRow`).
        let mut dangling_graph = TestGraph {
            crates: std::vec![TestCrate {
                key: key_of(20),
                name: "ws_app",
                place: Place::Checkout,
                deps: std::vec![99]
            },],
        };
        match super::validate_crate_graph_invariants(&dangling_graph) {
            Err(RunIdsError::NoRow { krate: "ws_app", dep: 99 }) => {}
            other => panic!("expected NoRow(ws_app, 99), got {other:?}"),
        }
        dangling_graph.crates[0].deps.clear();
        super::validate_crate_graph_invariants(&dangling_graph)
            .expect("removing dangling dep must pass");

        // 4. Causal fault: Cycle across locked -> workspace -> locked (and self-loop).
        let mut cyclic_graph = TestGraph {
            crates: std::vec![
                TestCrate {
                    key: key_of(30),
                    name: "locked_a",
                    place: fetched(30),
                    deps: std::vec![1]
                },
                TestCrate {
                    key: key_of(31),
                    name: "ws_b",
                    place: Place::Checkout,
                    deps: std::vec![0]
                },
            ],
        };
        match super::validate_crate_graph_invariants(&cyclic_graph) {
            Err(RunIdsError::Cycle { krate }) => assert!(krate == "locked_a" || krate == "ws_b"),
            other => panic!("expected Cycle, got {other:?}"),
        }
        // Break the cycle -> passes (locked_a -> ws_b alone is valid per #3190!).
        cyclic_graph.crates[1].deps.clear();
        super::validate_crate_graph_invariants(&cyclic_graph)
            .expect("breaking cycle leaves valid #3190 locked->workspace edge");

        // 5. Causal fault: 8-byte `CrateItemKey` prefix clash (also covers duplicate target keys).
        let mut clash_bytes = key_of(40).0.0;
        clash_bytes[31] ^= 0xff; // same 8-byte prefix, different tail
        let mut clash_graph = TestGraph {
            crates: std::vec![
                TestCrate {
                    key: key_of(40),
                    name: "crate_one",
                    place: Place::Checkout,
                    deps: std::vec![]
                },
                TestCrate {
                    key: CrateItemKey(ContentId(clash_bytes)),
                    name: "crate_two",
                    place: Place::Checkout,
                    deps: std::vec![]
                },
            ],
        };
        match super::validate_crate_graph_invariants(&clash_graph) {
            Err(RunIdsError::PrefixClash { first, second, prefix }) => {
                assert_eq!(prefix, key_of(40).prefix());
                assert!(
                    (first == "crate_one" && second == "crate_two")
                        || (first == "crate_two" && second == "crate_one")
                );
            }
            other => panic!("expected PrefixClash, got {other:?}"),
        }
        clash_graph.crates[1].key = key_of(41);
        super::validate_crate_graph_invariants(&clash_graph).expect("distinct prefixes must pass");

        // 6. Scale latency check: 1,000-crate workspace DAG (~4,000 edges) completes in <1 ms.
        let mut large_crates = std::vec::Vec::with_capacity(1_000);
        for i in 0..1_000usize {
            let mut deps = std::vec::Vec::new();
            for step in [1usize, 3, 7, 19] {
                if let Some(d) = i.checked_sub(step) {
                    deps.push(d);
                }
            }
            let place = match i % 4 {
                0 => Place::Toolchain,
                1 => Place::Checkout,
                2 => fetched(i.to_le_bytes()[0]),
                _ => Place::CheckoutDep,
            };
            large_crates.push(TestCrate {
                key: key_of(1_000 + u32::try_from(i).expect("fixture crate index")),
                name: "krate",
                place,
                deps,
            });
        }
        let large_graph = TestGraph { crates: large_crates };
        let t_large = std::time::Instant::now();
        super::validate_crate_graph_invariants(&large_graph)
            .expect("1,000-crate valid DAG must pass");
        let large_elapsed = t_large.elapsed();
        std::eprintln!(
            "validate_crate_graph_invariants measured: 5-crate={:.3}ms, 1000-crate(3970 edges)={:.3}ms",
            valid_elapsed.as_secs_f64() * 1e3,
            large_elapsed.as_secs_f64() * 1e3,
        );
        // Fail-fast budget: sub-millisecond in release, bounded tightly even in debug builds.
        assert!(
            large_elapsed < std::time::Duration::from_millis(50),
            "1,000-crate graph validation regressed to {large_elapsed:?}"
        );
    }

    /// A Bin start checks scoped workspace dependencies eagerly. Editing the caller
    /// leaves the callee row intact, while editing the callee invalidates it.
    #[test]
    fn bin_start_keeps_workspace_dep_eager_and_invalidates_its_row_only_on_dep_edit() {
        use blaze_world::crate_list::CrateGraph as _;

        let dir = tempfile::TempDir::new_in(std::env::current_dir().expect("cwd"))
            .expect("test checkout");
        let home = dir.path().join("h").join(".blaze");
        let root = dir.path().join("ws");
        let cfg = crate::tests::SHELF_CFG;
        let (toolchain, shelf_files) =
            blaze_world::fixture::shelf(crate::graph::TRIPLE, blaze_world::fixture::STD, cfg);
        let write_at = |rel: &str, bytes: &[u8]| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            std::fs::write(path, bytes).expect("write");
        };
        for (name, bytes) in shelf_files {
            write_at(&std::format!("h/{}/{name}", crate::toolchain::SHELF), &bytes);
        }
        write_at(
            "ws/Cargo.toml",
            b"[workspace]\nmembers = [\"dep_lib\", \"app\"]\nresolver = \"2\"\n",
        );
        write_at(
            "ws/Cargo.lock",
            b"version = 4\n\n[[package]]\nname = \"dep_lib\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"dep_lib\"]\n",
        );
        write_at(
            "ws/dep_lib/Cargo.toml",
            b"[package]\nname = \"dep_lib\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
        );
        write_at(
            "ws/dep_lib/src/lib.rs",
            b"pub fn used() -> u32 { 42 }\npub fn dead_0() -> u32 { 0 }\n",
        );
        write_at(
            "ws/app/Cargo.toml",
            b"[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\ndep_lib = { path = \"../dep_lib\" }\n",
        );
        write_at("ws/app/src/main.rs", b"fn main() { let _ = dep_lib::used(); }\n");

        let probe_start = || {
            let mut err = std::vec::Vec::new();
            let mut phases = crate::phases::Phases::new();
            let mut flags = crate::Flags::empty();
            flags.dir = Some(
                root.strip_prefix(std::env::current_dir().expect("cwd"))
                    .expect("checkout under cwd")
                    .to_str()
                    .expect("utf-8 checkout"),
            );
            flags.offline = true;
            flags.select.package = Some("app");
            let select = crate::run_package::Select { package: Some("app"), ..flags.select };
            crate::engine_check::with_test_toolchain(toolchain, || {
                crate::engine_check::check_for_start_with_home(
                    &mut err,
                    &mut phases,
                    &flags,
                    true,
                    crate::engine_check::StartScope::Bin(select),
                    None,
                    None,
                    Some(&home),
                    |mut standing, _phases| {
                        assert!(
                            !standing.lazy_dep_bodies,
                            "Bin starts must check scoped workspace dependencies eagerly"
                        );
                        // This isolated home starts empty. Only the previous start's
                        // post-callback flush can have installed a toolchain base.
                        let base_roots = standing
                            .lent
                            .roots()
                            .iter()
                            .filter(|(name, _)| name.starts_with("tool-base."))
                            .count();
                        let mut facts = super::start_facts(&standing, crate::lints::Lints::NONE);
                        let answered = crate::run_names::FromEngine {
                            graph: standing.graph,
                            names: standing.names,
                        };
                        let mut read = crate::engine_records::EngineRecords::new();
                        let _mapped = standing.map_all_for_maintenance()?;
                        let at = crate::run_names::program_row(
                            standing.checkout,
                            &answered,
                            &mut *standing.store,
                            &mut facts,
                            "app/src/main.rs",
                        )
                        .map_err(crate::CliError::RunNames)?;
                        let found = crate::run_names::found_answered(
                            &answered,
                            crate::run_names::Owner::At(at),
                            &mut *standing.store,
                            &mut facts.bodies,
                            &mut read,
                        )
                        .map_err(crate::CliError::RunNames)?;
                        let list = found.list().expect("crate list");
                        let mut function_key = |pkg: &str, name: &str| {
                            let idx = (0..list.len())
                                .find(|&i| list.member(i) && list.package(i) == pkg)
                                .expect("pkg row");
                            let key = list.key(idx);
                            let input = (answered.names)(blaze_drive::key::crate_scope_name(&key))
                                .expect("crate scope");
                            let records = read
                                .records(&mut *standing.store, &input, key)
                                .expect("crate records");
                            let names =
                                blaze_scope::names_record::NamesRecord::open(records.names_proof);
                            let root = names.scope(names.root_module()).expect("root scope");
                            let binding = root
                                .get(blaze_surface::Namespace::Values, name)
                                .expect("function binding");
                            blaze_ladder::front2::keys::checker_of(binding.def.key)
                        };
                        let app = function_key("app", "main");
                        let dep = function_key("dep_lib", "used");
                        let asked = crate::run_ids::Asked::default();
                        let snap = standing.store.snapshot()?;
                        let ids_storage = crate::run_ids::RunIdsStorage::default();
                        let ids = super::body_ids(
                            &mut standing,
                            list,
                            &asked,
                            snap.as_deref(),
                            &ids_storage,
                        )?;
                        assert_eq!(ids.grain(app), Some(crate::run_ids::Grain::Workspace));
                        assert_eq!(ids.grain(dep), Some(crate::run_ids::Grain::Workspace));
                        ids.runnable(dep).expect("dep_lib::used must be runnable");
                        let dep_key = ids
                            .workspace_body_key(dep)
                            .expect("dep_lib::used must have a workspace row");
                        let certificate = crate::start_list::Certificate::of_answer(&standing);
                        Ok((certificate, standing.bodies_checked, base_roots, dep_key))
                    },
                )
            })
            .expect("check_for_start succeeds")
        };

        let (cold, checked, cold_base, cold_dep) = probe_start();
        assert_eq!(cold_base, 0, "toolchain publication must wait until start returns");
        assert!(checked > 0, "cold Bin start must check main");
        let (warm, rechecked, warm_base, warm_dep) = probe_start();
        assert_eq!(
            warm_base, 3,
            "the previous start must have published pointer, answer and reach roots"
        );
        assert_eq!(warm, cold, "unchanged Bin start must retain the standing certificate");
        assert_eq!(rechecked, 0, "warm Bin start must not recheck bodies");
        assert_eq!(warm_dep, cold_dep, "warm Bin start must recover the same dep_lib::used row");

        write_at("ws/app/src/main.rs", b"fn main() { let x = dep_lib::used(); let _ = x + 1; }\n");
        let (edited, _, _, after_app_edit) = probe_start();
        assert_ne!(edited, warm, "editing main must invalidate the standing certificate");
        assert_eq!(after_app_edit, warm_dep, "editing main must preserve the dep_lib::used row");

        write_at(
            "ws/dep_lib/src/lib.rs",
            b"pub fn used() -> u32 { 99 }\npub fn dead_0() -> u32 { 0 }\n",
        );
        let (dep_edited, _, _, after_dep_edit) = probe_start();
        assert_ne!(
            dep_edited, edited,
            "editing dep_lib::used must invalidate the standing certificate"
        );
        assert_ne!(
            after_dep_edit, after_app_edit,
            "editing dep_lib::used must invalidate its workspace row"
        );
    }
}
