#![cfg_attr(all(target_os = "macos", not(test)), no_main)]

use blaze_session::Output as _;
use clap::{CommandFactory, Parser, Subcommand};
use std::ffi::OsString;
use std::io::{IsTerminal, Write};

mod json_spec;

#[derive(Parser)]
#[command(name = "blaze", disable_help_subcommand = true, allow_external_subcommands = true)]
struct CheckCli {
    #[command(subcommand)]
    command: CheckCommand,
}

#[derive(Subcommand)]
enum CheckCommand {
    Check(CheckArgs),
    Run(RunArgs),
    Test(TestArgs),
    Build(BuildArgs),
    Doctor(DoctorArgs),
    Explain(ExplainArgs),
    Clean(CleanArgs),
    Gc(GcArgs),
    Toolchain,
    WarmToolchain(WarmArgs),
    Version,
    Help {
        command: Option<String>,
    },
    #[command(hide = true)]
    JitExec(JitArgs),
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(clap::Args)]
struct GcArgs {
    #[arg(long, conflicts_with = "max_gb")]
    max_bytes: Option<u64>,
    #[arg(long)]
    max_gb: Option<u64>,
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    all_formats: bool,
    #[arg(long)]
    background: bool,
}

#[derive(clap::Args)]
struct CleanArgs {
    checkout: Option<String>,
    #[arg(long)]
    store: bool,
    #[arg(long)]
    all: bool,
}

#[derive(clap::Args)]
struct DoctorArgs {
    #[arg(long)]
    verify_store: bool,
    #[arg(long)]
    json: bool,
}

#[derive(clap::Args)]
struct ExplainArgs {
    status: Option<u8>,
}

#[derive(clap::Args)]
struct WarmArgs {
    #[arg(long)]
    target: Option<String>,
    #[arg(long)]
    workers: Option<std::num::NonZeroU32>,
    #[arg(long, value_parser = ["auto", "eco", "max"])]
    power: Option<String>,
    #[arg(long)]
    offline: bool,
    #[arg(long)]
    stats: bool,
    #[arg(long)]
    fresh: bool,
}

#[derive(clap::Args)]
struct JitArgs {
    #[arg(long)]
    exe: String,
    #[arg(long)]
    arg0: String,
    #[arg(long)]
    manifest: String,
    #[arg(long)]
    stats: bool,
    #[arg(last = true)]
    guest: Vec<String>,
}

#[derive(clap::Args)]
struct CheckArgs {
    checkout: Option<String>,
    #[arg(short, long)]
    package: Vec<String>,
    #[arg(long)]
    manifest_path: Option<String>,
    #[arg(long)]
    target: Vec<String>,
    #[arg(long, value_parser = ["person", "agent", "json"])]
    view: Option<String>,
    #[arg(long, value_parser = ["auto", "always", "never"])]
    color: Option<String>,
    #[arg(long)]
    workers: Option<std::num::NonZeroU32>,
    #[arg(long)]
    status_every: Option<std::num::NonZeroU32>,
    #[arg(long, value_parser = ["auto", "eco", "max"])]
    power: Option<String>,
    #[arg(long, num_args = 0..)]
    fix: Option<Vec<String>>,
    #[arg(long, value_parser = ["ready", "phases"])]
    driver: Option<String>,
    #[arg(long, value_parser = ["bodies", "modules"])]
    block_scopes: Option<String>,
    #[arg(long)]
    names_oracle: bool,
    #[arg(long)]
    allow_unsafe: bool,
    #[arg(long)]
    no_reflect_patches: bool,
    #[arg(long)]
    offline: bool,
    #[arg(long)]
    stats: bool,
    #[arg(long)]
    each: bool,
    #[arg(short, long)]
    verbose: bool,
    #[arg(short, long)]
    quiet: bool,
}

#[derive(clap::Args)]
struct RunArgs {
    #[command(flatten)]
    common: CheckArgs,
    #[arg(long)]
    bin: Option<String>,
    #[arg(long)]
    grant: Vec<String>,
    #[arg(long)]
    grants: Vec<String>,
    #[arg(long)]
    pgo_profile: Option<String>,
    #[arg(long)]
    open: bool,
    #[arg(long, alias = "hot")]
    live: bool,
    #[arg(last = true)]
    guest: Vec<String>,
}

#[derive(clap::Args)]
struct TestArgs {
    #[command(flatten)]
    common: CheckArgs,
    #[arg(long)]
    lib: bool,
    #[arg(long)]
    doc: bool,
    #[arg(long)]
    test: Vec<String>,
    #[arg(long)]
    bin: Vec<String>,
    #[arg(long, conflicts_with = "no_fail_fast")]
    fail_fast: bool,
    #[arg(long)]
    no_fail_fast: bool,
    #[arg(long, value_parser = ["keep-going", "fail-fast"])]
    on_failure: Option<String>,
    #[arg(long)]
    grant: Vec<String>,
    #[arg(long)]
    grants: Vec<String>,
    #[arg(last = true)]
    guest: Vec<String>,
}

#[derive(clap::Args)]
struct BuildArgs {
    #[command(flatten)]
    common: CheckArgs,
    #[arg(long)]
    bin: Option<String>,
    #[arg(short = 'o', long = "output", alias = "out")]
    output: Option<String>,
    #[arg(long)]
    out_dir: Option<String>,
    #[arg(long, value_parser = ["jit", "precompiled", "bundle", "standalone", "standalone:full", "standalone:incremental"])]
    emit: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "hot", require_equals = true, value_parser = ["hot", "all"])]
    bundle: Option<String>,
    #[arg(long, value_parser = ["keep-going", "fail-fast"])]
    on_failure: Option<String>,
    #[arg(long, value_parser = ["thin", "full"])]
    lto: Option<String>,
    #[arg(long)]
    jit: bool,
    #[arg(long)]
    aot_experimental: bool,
    #[arg(long)]
    compile_all: bool,
    #[arg(short, long)]
    release: bool,
    #[arg(long)]
    incremental_link: bool,
    #[arg(long)]
    opt_all: bool,
    #[arg(long)]
    fast_dev: bool,
    #[arg(long)]
    pgo_profile: Option<String>,
    #[arg(long)]
    grant: Vec<String>,
    #[arg(long)]
    grants: Vec<String>,
}

struct TerminalOutput;

impl blaze_session::Output for TerminalOutput {
    fn write(&mut self, stream: blaze_session::Stream, rendered: &[u8]) -> std::io::Result<()> {
        match stream {
            blaze_session::Stream::Out => std::io::stdout().lock().write_all(rendered),
            blaze_session::Stream::Err => std::io::stderr().lock().write_all(rendered),
        }
    }
}

fn check_banner() -> Result<(), blaze_session::CliError> {
    let info = blaze_session::version_info();
    let [b0, b1, b2, b3] = info.source_tag;
    let mut details = String::new();
    if let Some(date) = info.date {
        details.push_str(date);
        details.push_str(", ");
    }
    if let Some(revision) = info.revision {
        details.push_str(revision);
        details.push_str(", ");
    }
    let text = format!(
        "blaze {} ({}src-{b0:02x}{b1:02x}{b2:02x}{b3:02x}, {})\n",
        info.version, details, info.toolchain,
    );
    TerminalOutput
        .write(blaze_session::Stream::Out, text.as_bytes())
        .map_err(blaze_session::CliError::Out)
}

fn program_error(
    words: &str,
    view: Option<blaze_report::frame::plain::View>,
    color: blaze_report::frame::Choice,
    terminal: bool,
) -> String {
    use blaze_report::frame::{self, plain};
    let alloc = blaze_own::Heap::process().alloc();
    let mut rendered = blaze_own::cap::String::new();
    match plain::view(view, terminal) {
        plain::View::Json => plain::json_refused(&mut rendered, words, alloc),
        mode @ (plain::View::Person | plain::View::Agent) => {
            let vars: std::collections::HashMap<_, _> = std::env::vars().collect();
            let caps = if mode == plain::View::Person
                && std::env::var("BLAZE_UI").as_deref() != Ok("plain")
                && !std::env::var("TF_BUILD")
                    .is_ok_and(|value| !matches!(value.as_str(), "" | "false" | "0"))
            {
                frame::detect(&|name| vars.get(name).map(String::as_str), terminal, None, color)
            } else {
                frame::Caps::LINES
            };
            let mut lines = words.lines();
            frame::message(
                &mut rendered,
                blaze_report::Severity::Error,
                lines.next().unwrap_or(""),
                &lines.collect::<Vec<_>>(),
                caps,
                alloc,
            );
        }
    }
    rendered.as_str().to_owned()
}

fn execute_with_view(
    view: Option<blaze_report::frame::plain::View>,
    color: blaze_report::frame::Choice,
    run: impl FnOnce(&mut blaze_session::Session) -> Result<u8, blaze_session::CliError>,
) -> u8 {
    let result = (|| {
        let _signals = blaze_core::interrupt::CommandInterrupt::install()
            .map_err(|error| blaze_session::CliError::Signals(std::io::Error::other(error)))?;
        let mut session = blaze_session::Session::open(blaze_session::SessionConfig {
            heap: blaze_own::Heap::process(),
        });
        run(&mut session)
    })();
    match result {
        Ok(status) => status,
        Err(error) => {
            eprint!(
                "{}",
                program_error(&error.to_string(), view, color, std::io::stderr().is_terminal())
            );
            error_status(&error)
        }
    }
}

fn error_status(error: &blaze_session::CliError) -> u8 {
    match error {
        blaze_session::CliError::Usage(_) | blaze_session::CliError::UsageText(_) => 2,
        blaze_session::CliError::Interrupted(by) => 128 + by.number(),
        _ => 1,
    }
}

fn execute(
    run: impl FnOnce(&mut blaze_session::Session) -> Result<u8, blaze_session::CliError>,
) -> u8 {
    execute_with_view(None, blaze_report::frame::Choice::Auto, run)
}

fn check_opts<'a>(args: &'a CheckArgs) -> blaze_session::CheckOpts<'a> {
    let mut options = blaze_session::CheckOpts::default();
    options.checkout = args.checkout.as_deref();
    options.manifest_path = args.manifest_path.as_deref();
    options.packages = args.package.iter().map(String::as_str).collect();
    options.targets = args.target.iter().map(String::as_str).collect();
    options.target = options.targets.first().copied();
    options.workers = args.workers;
    options.status_every = args.status_every;
    options.view = match args.view.as_deref() {
        Some("person") => Some(blaze_report::frame::plain::View::Person),
        Some("agent") => Some(blaze_report::frame::plain::View::Agent),
        Some("json") => Some(blaze_report::frame::plain::View::Json),
        Some(_) | None => None,
    };
    options.color = match args.color.as_deref() {
        Some("always") => blaze_report::frame::Choice::Always,
        Some("never") => blaze_report::frame::Choice::Never,
        Some("auto") | Some(_) | None => blaze_report::frame::Choice::Auto,
    };
    options.power = match args.power.as_deref() {
        Some("eco") => blaze_session::cores::PowerMode::Eco,
        Some("max") => blaze_session::cores::PowerMode::Max,
        Some("auto") | Some(_) | None => blaze_session::cores::PowerMode::Auto,
    };
    options.fix = args.fix.as_ref().map(|fix| fix.iter().map(String::as_str).collect());
    options.driver = match args.driver.as_deref() {
        Some("ready") => Some(blaze_session::CheckDriver::Ready),
        Some("phases") => Some(blaze_session::CheckDriver::Phases),
        Some(_) | None => None,
    };
    options.block_scopes = match args.block_scopes.as_deref() {
        Some("bodies") => blaze_scope::surface::BlockScopes::Bodies,
        Some("modules") | Some(_) | None => blaze_scope::surface::BlockScopes::Modules,
    };
    options.names_oracle = args.names_oracle;
    options.allow_unsafe = args.allow_unsafe;
    options.no_reflect_patches = args.no_reflect_patches;
    options.offline = args.offline;
    options.stats = args.stats;
    options.each = args.each;
    options.verbose = args.verbose;
    options.quiet = args.quiet;
    options
}

fn check(args: CheckArgs) -> u8 {
    let (view, color) = (check_opts(&args).view, check_opts(&args).color);
    execute_with_view(view, color, |session| {
        let options = check_opts(&args);
        if !options.quiet {
            check_banner()?;
        }
        let result = session.check(&options, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn run(args: RunArgs) -> u8 {
    let (view, color) = (check_opts(&args.common).view, check_opts(&args.common).color);
    execute_with_view(view, color, |session| {
        let mut options = blaze_session::RunOpts::default();
        options.check = check_opts(&args.common);
        options.package = options.check.packages.last().copied();
        options.bin = args.bin.as_deref();
        options.args = args.guest.iter().map(String::as_str).collect();
        options.grants = args.grant.iter().filter_map(|grant| grant.split_once('=')).collect();
        options.raw_grants = args.grant.iter().map(String::as_str).collect();
        options.grants_specs = args.grants.iter().map(String::as_str).collect();
        options.pgo_profile = args.pgo_profile.as_deref();
        options.open = args.open;
        options.live = args.live;
        options.quiet = args.common.quiet;
        let result = session.run(&options, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn test(args: TestArgs) -> u8 {
    let (view, color) = (check_opts(&args.common).view, check_opts(&args.common).color);
    execute_with_view(view, color, |session| {
        let mut options = blaze_session::TestOpts::default();
        options.run.check = check_opts(&args.common);
        options.run.package = options.run.check.packages.last().copied();
        options.run.bin = args.bin.last().map(String::as_str);
        options.run.args = args.guest.iter().map(String::as_str).collect();
        options.run.grants = args.grant.iter().filter_map(|grant| grant.split_once('=')).collect();
        options.run.raw_grants = args.grant.iter().map(String::as_str).collect();
        options.run.grants_specs = args.grants.iter().map(String::as_str).collect();
        options.lib = args.lib;
        options.doc = args.doc;
        options.targets = args.test.iter().map(String::as_str).collect();
        options.bins = args.bin.iter().map(String::as_str).collect();
        options.fail_fast = match (args.fail_fast, args.no_fail_fast) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            (false, false) => None,
            (true, true) => {
                return Err(
                    blaze_session::CliError::Usage("conflicting test failure policies").into()
                );
            }
        };
        options.failure_policy = match args.on_failure.as_deref() {
            Some("keep-going") => Some(blaze_session::TestFailurePolicy::KeepGoing),
            Some("fail-fast") => Some(blaze_session::TestFailurePolicy::FailFast),
            Some(_) | None => None,
        };
        let result = session.test(&options, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn build(args: BuildArgs) -> u8 {
    let (view, color) = (check_opts(&args.common).view, check_opts(&args.common).color);
    execute_with_view(view, color, |session| {
        let mut options = blaze_session::BuildOpts::default();
        options.run.check = check_opts(&args.common);
        options.run.package = options.run.check.packages.last().copied();
        options.run.bin = args.bin.as_deref();
        options.run.pgo_profile = args.pgo_profile.as_deref();
        options.run.grants = args.grant.iter().filter_map(|grant| grant.split_once('=')).collect();
        options.run.raw_grants = args.grant.iter().map(String::as_str).collect();
        options.run.grants_specs = args.grants.iter().map(String::as_str).collect();
        options.output = args.output.as_deref();
        options.out_dir = args.out_dir.as_deref();
        options.emit = args
            .emit
            .as_deref()
            .map(|emit| {
                blaze_api::EmitMode::parse_cli_shorthand(
                    emit,
                    if args.release {
                        blaze_api::Profile::Release
                    } else {
                        blaze_api::Profile::Dev
                    },
                )
                .map_err(blaze_session::CliError::Usage)
            })
            .transpose()?;
        options.bundle = match args.bundle.as_deref() {
            Some("hot") => Some(blaze_session::BuildBundle::Hot),
            Some("all") => Some(blaze_session::BuildBundle::All),
            Some(_) | None => None,
        };
        options.failure_policy = match args.on_failure.as_deref() {
            Some("keep-going") => Some(blaze_session::TestFailurePolicy::KeepGoing),
            Some("fail-fast") => Some(blaze_session::TestFailurePolicy::FailFast),
            Some(_) | None => None,
        };
        options.lto_mode = args.lto.as_deref().and_then(blaze_api::LtoMode::parse);
        options.jit = args.jit;
        options.aot_experimental = args.aot_experimental;
        options.compile_all = args.compile_all;
        options.release = args.release;
        options.incremental_link = args.incremental_link;
        options.opt_all = args.opt_all;
        options.fast_dev = args.fast_dev;
        let result = session.build(&options, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn jit_exec(args: JitArgs) -> u8 {
    execute(|session| {
        let guest: Vec<&str> = args.guest.iter().map(String::as_str).collect();
        let options = blaze_session::JitExecOpts {
            exe: &args.exe,
            arg0: &args.arg0,
            manifest: &args.manifest,
            args: &guest,
            stats: args.stats,
        };
        let result = session.jit_exec(&options, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn gc(args: GcArgs) -> u8 {
    execute(|session| {
        let mut opts = blaze_session::GcOpts {
            max_store_bytes: args.max_bytes,
            dry_run: args.dry_run,
            all_formats: args.all_formats,
            background: args.background,
        };
        if let Some(gb) = args.max_gb {
            opts = opts.with_max_gb(gb);
        }
        let result = session.gc(opts, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn clean(args: CleanArgs) -> u8 {
    execute(|session| {
        let opts = blaze_session::CleanOpts {
            checkout: args.checkout.as_deref(),
            store: args.store,
            all: args.all,
        };
        let result = session.clean(opts, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

fn doctor(args: DoctorArgs) -> u8 {
    execute(|session| {
        let result = session.doctor(
            blaze_session::DoctorOpts { verify_store: args.verify_store, json: args.json },
            &mut TerminalOutput,
        )?;
        Ok(result.status)
    })
}

fn explain(args: ExplainArgs) -> u8 {
    let mut found = false;
    for (status, words) in blaze_session::STATUS_EXPLANATIONS {
        if args.status.is_some_and(|wanted| wanted != status) {
            continue;
        }
        if let Err(error) = writeln!(std::io::stdout().lock(), "exit status {status}: {words}") {
            eprintln!("blaze explain: {error}");
            return 1;
        }
        found = true;
    }
    if !found {
        eprintln!("blaze explain: blaze returns no such exit status");
    }
    if found { 0 } else { 1 }
}

fn warm_toolchain(args: WarmArgs) -> u8 {
    execute(|session| {
        let mut opts = blaze_session::WarmToolchainOpts::default();
        opts.target = args.target.as_deref();
        opts.workers = args.workers;
        opts.power = match args.power.as_deref() {
            Some("eco") => blaze_session::cores::PowerMode::Eco,
            Some("max") => blaze_session::cores::PowerMode::Max,
            Some("auto") | Some(_) | None => blaze_session::cores::PowerMode::Auto,
        };
        opts.offline = args.offline;
        opts.stats = args.stats;
        opts.fresh = args.fresh;
        let result = session.warm_toolchain(&opts, &mut TerminalOutput)?;
        Ok(result.status)
    })
}

#[cfg(any(not(target_os = "macos"), test))]
fn main() -> std::process::ExitCode {
    blaze_proc_macro::host::maybe_run_worker_and_exit();
    dispatch_args(std::env::args().collect()).into()
}

fn dispatch_args(words: Vec<String>) -> u8 {
    let words = match json_spec::expand(&words) {
        Ok(words) => words,
        Err((sub, detail)) => {
            let vars: std::collections::HashMap<_, _> = std::env::vars().collect();
            let plain = !std::io::stderr().is_terminal()
                || vars.get("BLAZE_UI").is_some_and(|value| value == "plain")
                || vars
                    .get("TF_BUILD")
                    .is_some_and(|value| !matches!(value.as_str(), "" | "false" | "0"));
            let caps = if plain {
                blaze_report::frame::Caps::LINES
            } else {
                blaze_report::frame::detect(
                    &|name| vars.get(name).map(String::as_str),
                    true,
                    None,
                    blaze_report::frame::Choice::Auto,
                )
            };
            eprint!("{}", json_spec::render_error(sub, &detail, caps));
            return if matches!(sub, "run" | "test") { 125 } else { 1 };
        }
    };
    match CheckCli::try_parse_from(words) {
        Ok(cli) => dispatch(cli.command),
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            u8::try_from(code).unwrap_or(2)
        }
    }
}

fn dispatch(command: CheckCommand) -> u8 {
    match command {
        CheckCommand::Check(args) => check(args),
        CheckCommand::Run(args) => run(args),
        CheckCommand::Test(args) => test(args),
        CheckCommand::Build(args) => build(args),
        CheckCommand::WarmToolchain(args) => warm_toolchain(args),
        CheckCommand::Explain(args) => explain(args),
        CheckCommand::Doctor(args) => doctor(args),
        CheckCommand::Clean(args) => clean(args),
        CheckCommand::Gc(args) => gc(args),
        CheckCommand::JitExec(args) => jit_exec(args),
        CheckCommand::External(words) => external_command(&words),
        CheckCommand::Toolchain => {
            println!("Rust {}", include_str!("../../../pins/toolchain").trim());
            0
        }
        CheckCommand::Version => {
            let status = match check_banner() {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("{error}");
                    1
                }
            };
            status
        }
        CheckCommand::Help { command } => {
            let mut app = CheckCli::command();
            if let Some(command) = command {
                if let Some(sub) = app.find_subcommand_mut(&command) {
                    let _ = sub.print_help();
                } else {
                    eprintln!("unknown command: {command}");
                    return 1;
                }
            } else {
                let _ = app.print_help();
            }
            0
        }
    }
}

fn external_command(words: &[std::ffi::OsString]) -> u8 {
    use blaze_tool_rt::sibling::{resolve_external_with, valid_subcommand};
    use std::process::{Command, Stdio};
    let Some(name) = words.first().and_then(|word| word.to_str()) else {
        eprintln!("blaze: external subcommand name is not UTF-8");
        return 2;
    };
    if !valid_subcommand(name) || matches!(name, "daemon" | "status") {
        eprintln!("blaze: invalid external subcommand `{name}`");
        return 2;
    }
    #[cfg(windows)]
    let suffix = ".exe";
    #[cfg(not(windows))]
    let suffix = "";
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("blaze: locating executable for external command: {error}");
            return 1;
        }
    };
    let blaze_home = std::env::var("BLAZE_HOME").ok().filter(|path| !path.is_empty());
    let home = std::env::var("HOME").ok();
    let path = std::env::var("PATH").ok();
    let executable = |path: &str| {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => return !matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory),
        };
        if !metadata.is_file() { return false; }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        { true }
    };
    let executable_path = match resolve_external_with(
        name, exe.to_str(), blaze_home.as_deref(), home.as_deref(), path.as_deref(),
        suffix, executable, blaze_own::Heap::process().alloc(),
    ) {
        Ok(path) => path,
        Err(searched) => {
            eprintln!("blaze: `blaze-{name}` was not found beside `blaze`, in the Blaze home bin directory or on PATH{searched}");
            return 1;
        }
    };
    match Command::new(executable_path.as_str()).args(&words[1..])
        .stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).status()
    {
        Ok(status) => {
            #[cfg(unix)]
            if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
                return u8::try_from(128 + signal).unwrap_or(1);
            }
            status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1)
        }
        Err(error) => {
            eprintln!("blaze: failed to launch `{}`: {error}", executable_path.as_str());
            1
        }
    }
}

#[cfg(all(target_os = "macos", not(test)))]
#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: i32, argv: *const *const core::ffi::c_char) -> i32 {
    blaze_proc_macro::host::maybe_run_worker_and_exit();
    if !(1..=4096).contains(&argc) || argv.is_null() {
        eprintln!("blaze: invalid argument vector");
        return 2;
    }

    // SAFETY: the OS entry supplies `argc` readable pointers to NUL-terminated argv
    // strings for the duration of this call. Snapshot them before libSystem substitutes
    // the host's command line.
    let raw = unsafe { core::slice::from_raw_parts(argv, usize::try_from(argc).unwrap_or(0)) };
    let mut words = Vec::with_capacity(raw.len());
    let mut bytes = 0usize;
    for &arg in raw {
        if arg.is_null() {
            eprintln!("blaze: null argument");
            return 2;
        }
        // SAFETY: each pointer in the OS-supplied argv points to a NUL-terminated C string.
        let text = match unsafe { std::ffi::CStr::from_ptr(arg) }.to_str() {
            Ok(text) => text,
            Err(_) => {
                eprintln!("blaze: argument is not UTF-8");
                return 2;
            }
        };
        bytes = match bytes.checked_add(text.len()) {
            Some(size) if size <= 2 * 1024 * 1024 => size,
            _ => {
                eprintln!("blaze: argument vector exceeds 2 MiB");
                return 2;
            }
        };
        words.push(text.to_owned());
    }
    i32::from(dispatch_args(words))
}

#[cfg(test)]
mod port_c_tests {
    use super::*;

    #[test]
    fn program_errors_use_the_stderr_view_and_ignore_guest_options() {
        use blaze_report::frame::plain::View;

        let error =
            "no attested prebuilt for `rg`\nRemove `--require-attested` to build from source.";
        let rich =
            program_error(error, Some(View::Person), blaze_report::frame::Choice::Always, true);
        assert!(rich.contains('\x1b') && !rich.contains('`'), "{rich:?}");
        let plain =
            program_error(error, Some(View::Person), blaze_report::frame::Choice::Auto, false);
        assert_eq!(
            plain,
            "error: no attested prebuilt for `rg`\n  Remove `--require-attested` to build from source.\n"
        );
        assert_eq!(
            program_error(error, Some(View::Agent), blaze_report::frame::Choice::Always, true),
            plain
        );
        let json =
            program_error(error, Some(View::Json), blaze_report::frame::Choice::Always, true);
        assert!(json.starts_with("{\"refused\":") && !json.contains('\x1b'), "{json}");
        assert_eq!(json.lines().count(), 1);
        let parsed = CheckCli::try_parse_from([
            "blaze",
            "run",
            "--view=json",
            "missing",
            "--",
            "--view=person",
        ])
        .expect("guest args");
        let CheckCommand::Run(run) = parsed.command else { panic!("run") };
        assert_eq!(check_opts(&run.common).view, Some(View::Json));
        assert_eq!(run.guest, ["--view=person"]);
    }

    #[cfg(test)]
    mod external_dispatch_tests {
        use super::*;

        #[test]
        fn only_valid_unregistered_names_can_reach_external_dispatch() {
            for name in ["check", "run", "test", "build", "help", "version", "gc"] {
                let parsed = CheckCli::try_parse_from(["blaze", name]).expect("registered command");
                assert!(!matches!(parsed.command, CheckCommand::External(_)), "{name}");
            }
            for name in ["other_2", "third-party"] {
                let parsed = CheckCli::try_parse_from(["blaze", name, "--help", "a b"]).expect("external");
                let CheckCommand::External(words) = parsed.command else { panic!("not external") };
                assert_eq!(words, [name, "--help", "a b"].map(std::ffi::OsString::from));
            }
            for invalid in ["../escape", "--not-a-name", "with/slash", "bad:name"] {
                assert!(!blaze_tool_rt::sibling::valid_subcommand(invalid));
            }
            assert_eq!(external_command(&[OsString::from("status")]), 2);
        }

        #[test]
        fn external_path_miss_reports_all_candidates_and_rejects_invalid_tokens() {
            let alloc = blaze_own::Heap::process().alloc();
            for name in ["../escape", "--flag", "", "external-ok"] {
                let result = blaze_tool_rt::sibling::resolve_external_with(
                    name, Some("/out/blaze"), Some("/home"), None, Some("/bin:/out:/bin::"),
                    "", |_| false, alloc,
                ).expect_err("no tool exists");
                if name == "external-ok" {
                    assert_eq!(result.paths.len(), 3);
                    assert_eq!(result.paths[2].as_str(), "/bin/blaze-external-ok");
                } else {
                    assert!(result.paths.is_empty());
                }
            }
        }

        #[test]
        fn interrupted_by_maps_all_command_cancel_errors_to_posix_exit_codes() {
            use blaze_core::run_signals::By;
            assert_eq!(error_status(&blaze_session::CliError::Interrupted(By::Interrupt)), 130);
            assert_eq!(error_status(&blaze_session::CliError::Interrupted(By::Terminate)), 143);
            assert_eq!(error_status(&blaze_session::CliError::Usage("invalid")), 2);
        }
    }

    #[test]
    fn invalid_inline_specs_respect_plain_terminals_and_program_exit_codes() {
        for sub in ["run", "test", "build", "check"] {
            let words = vec!["blaze".into(), sub.into(), "{".into()];
            let (command, detail) = json_spec::expand(&words).unwrap_err();
            let text = json_spec::render_error(command, &detail, blaze_report::frame::Caps::LINES);
            assert!(
                text.starts_with("error: invalid ")
                    && !text.contains('\x1b')
                    && !text.contains('╭'),
                "{text:?}"
            );
            if sub == "run" {
                assert!(text.contains("blaze run -p demo --bin app -- --help"), "{text:?}");
            }
        }
    }
}
