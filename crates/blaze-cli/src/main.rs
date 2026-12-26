#![cfg_attr(all(target_os = "macos", not(test)), no_main)]

use clap::{CommandFactory, Parser, Subcommand};
use blaze_session::Output as _;
use std::io::{IsTerminal, Write};

#[derive(Parser)]
#[command(name = "blaze", disable_help_subcommand = true)]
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
    Help { command: Option<String> },
    #[command(hide = true)]
    JitExec(JitArgs),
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
    fn write(&mut self, stream: bstd::out::Stream, rendered: &[u8]) -> std::io::Result<()> {
        match stream {
            bstd::out::Stream::Out => std::io::stdout().lock().write_all(rendered),
            bstd::out::Stream::Err => std::io::stderr().lock().write_all(rendered),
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
    TerminalOutput.write(bstd::out::Stream::Out, text.as_bytes())
        .map_err(|error| blaze_session::CliError::Out(bstd::out::OutError {
            stream: bstd::out::Stream::Out,
            why: bstd::out::OutWhy::Host(error.to_string()),
        }))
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
        Some("eco") => blaze_core::cores::PowerMode::Eco,
        Some("max") => blaze_core::cores::PowerMode::Max,
        Some("auto") | Some(_) | None => blaze_core::cores::PowerMode::Auto,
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

fn check(args: CheckArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let net = io.net();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let options = check_opts(&args);
        if !options.quiet {
            check_banner()?;
        }
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: net.as_ref(),
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.check(&options, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn run(args: RunArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let net = io.net();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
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
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: net.as_ref(),
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.run(&options, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn test(args: TestArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let net = io.net();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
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
            (true, true) => return Err(blaze_session::CliError::Usage("conflicting test failure policies").into()),
        };
        options.failure_policy = match args.on_failure.as_deref() {
            Some("keep-going") => Some(blaze_session::TestFailurePolicy::KeepGoing),
            Some("fail-fast") => Some(blaze_session::TestFailurePolicy::FailFast),
            Some(_) | None => None,
        };
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: net.as_ref(),
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.test(&options, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn build(args: BuildArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let net = io.net();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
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
        options.emit = args.emit.as_deref().map(|emit| {
            blaze_api::EmitMode::parse_cli_shorthand(
                emit,
                if args.release { blaze_api::Profile::Release } else { blaze_api::Profile::Dev },
            ).map_err(blaze_session::CliError::Usage)
        }).transpose()?;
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
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: net.as_ref(),
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.build(&options, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn jit_exec(args: JitArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let guest: Vec<&str> = args.guest.iter().map(String::as_str).collect();
        let options = blaze_session::JitExecOpts {
            exe: &args.exe, arg0: &args.arg0, manifest: &args.manifest,
            args: &guest, stats: args.stats,
        };
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: None,
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.jit_exec(&options, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn gc(args: GcArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let mut opts = blaze_session::GcOpts {
            max_store_bytes: args.max_bytes,
            dry_run: args.dry_run,
            all_formats: args.all_formats,
            background: args.background,
        };
        if let Some(gb) = args.max_gb {
            opts = opts.with_max_gb(gb);
        }
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: None,
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.gc(opts, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn clean(args: CleanArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let opts = blaze_session::CleanOpts {
            checkout: args.checkout.as_deref(),
            store: args.store,
            all: args.all,
        };
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: None,
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.clean(opts, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn doctor(args: DoctorArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: None,
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.doctor(blaze_session::DoctorOpts {
            verify_store: args.verify_store, json: args.json,
        }, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

fn explain(args: ExplainArgs) -> bstd::entry::Exit {
    let mut found = false;
    for (status, words) in blaze_session::STATUS_EXPLANATIONS {
        if args.status.is_some_and(|wanted| wanted != status) {
            continue;
        }
        if let Err(error) = writeln!(std::io::stdout().lock(), "exit status {status}: {words}") {
            eprintln!("blaze explain: {error}");
            return bstd::entry::Exit(bstd::entry::Status::FAILED);
        }
        found = true;
    }
    if !found {
        eprintln!("blaze explain: blaze returns no such exit status");
    }
    bstd::entry::Exit(if found { bstd::entry::Status::OK } else { bstd::entry::Status::FAILED })
}

fn warm_toolchain(args: WarmArgs) -> bstd::entry::Exit {
    let os = bstd::entry::Os::process();
    bstd::entry::run_with_heap_at(os, blaze_tool_rt::entry::telemetry_level, |cx, io, heap| {
        let _signals = bstd::procs::CommandInterrupt::install().map_err(blaze_session::CliError::Signals)?;
        let fs = io.need_fs()?;
        let env = io.env();
        let net = io.net();
        let host = io.need_host()?;
        let clock = io.need_clock()?;
        let mut rng = io.need_rng()?;
        drop(io);
        let mut opts = blaze_session::WarmToolchainOpts::default();
        opts.target = args.target.as_deref();
        opts.workers = args.workers;
        opts.power = match args.power.as_deref() {
            Some("eco") => blaze_core::cores::PowerMode::Eco,
            Some("max") => blaze_core::cores::PowerMode::Max,
            Some("auto") | Some(_) | None => blaze_core::cores::PowerMode::Auto,
        };
        opts.offline = args.offline;
        opts.stats = args.stats;
        opts.fresh = args.fresh;
        let tty = |yes| if yes { bstd::term::Tty::Terminal(None) } else { bstd::term::Tty::NotTerminal };
        let config = blaze_session::SessionConfig {
            cx: &cx, fs: &fs, env: env.as_ref(), net: net.as_ref(),
            host: &host, clock: &clock, rng: &mut rng, heap: heap.root(),
            out_tty: tty(std::io::stdout().is_terminal()),
            err_tty: tty(std::io::stderr().is_terminal()),
        };
        let mut session = blaze_session::Session::open(config);
        let result = session.warm_toolchain(&opts, &mut TerminalOutput)?;
        Ok::<_, bstd::entry::Error>(result.status)
    })
}

#[cfg(any(not(target_os = "macos"), test))]
fn main() -> bstd::entry::Exit {
    blaze_proc_macro::host::maybe_run_worker_and_exit();
    dispatch(CheckCli::parse().command)
}

fn dispatch(command: CheckCommand) -> bstd::entry::Exit {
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
        CheckCommand::Toolchain => {
            println!("Rust {}", include_str!("../../../pins/toolchain").trim());
            bstd::entry::Exit(bstd::entry::Status::OK)
        }
        CheckCommand::Version => {
            let status = match check_banner() {
                Ok(()) => bstd::entry::Status::OK,
                Err(error) => {
                    eprintln!("{error}");
                    bstd::entry::Status::FAILED
                }
            };
            bstd::entry::Exit(status)
        }
        CheckCommand::Help { command } => {
            let mut app = CheckCli::command();
            if let Some(command) = command {
                if let Some(sub) = app.find_subcommand_mut(&command) {
                    let _ = sub.print_help();
                } else {
                    eprintln!("unknown command: {command}");
                    return bstd::entry::Exit(bstd::entry::Status::FAILED);
                }
            } else {
                let _ = app.print_help();
            }
            bstd::entry::Exit(bstd::entry::Status::OK)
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
    match CheckCli::try_parse_from(words) {
        Ok(cli) => i32::from(dispatch(cli.command).0.0),
        Err(error) => {
            let code = error.exit_code();
            let _ = error.print();
            code
        }
    }
}
