//! Command declarations for the clap tree in [`crate::clap_app`].

use core::fmt;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum ValueHint {
    #[default]
    Any,
    FilePath,
    DirPath,
    AnyPath,
    ExecutablePath,
    CommandName,
    Url,
    Email,
    Host,
    Username,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PossibleValue<'a> {
    pub name: &'a str,
    pub help: &'a str = "",
    pub hidden: bool = false,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RenamedSpec<'a> {
    pub old: &'a str,
    pub new_cmd: &'a str,
    pub message: &'a str,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FlagSpec<'a> {
    pub long: &'a str,
    pub short: Option<char> = None,
    pub help: &'a str = "",
    pub hidden: bool = false,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OptSpec<'a> {
    pub long: &'a str,
    pub short: Option<char> = None,
    pub value_name: &'a str = "VALUE",
    pub required: bool = false,
    pub multiple: bool = false,
    pub value_delimiter: Option<char> = None,
    pub default: Option<&'a str> = None,
    pub default_missing_value: Option<&'a str> = None,
    pub help: &'a str = "",
    pub hidden: bool = false,
    pub possible_values: &'a [PossibleValue<'a>] = &[],
    pub value_hint: ValueHint = ValueHint::Any,
    pub env: Option<&'a str> = None,
    pub rest_until_flag: bool = false,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PositionalSpec<'a> {
    pub name: &'a str,
    pub required: bool = false,
    pub multiple: bool = false,
    pub help: &'a str = "",
    pub possible_values: &'a [PossibleValue<'a>] = &[],
    pub value_hint: ValueHint = ValueHint::Any,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SubcommandSpec<'a> {
    pub name: &'a str,
    pub aliases: &'a [&'a str] = &[],
    pub about: &'a str = "",
    pub spec: &'a CommandSpec<'a>,
    pub hidden: bool = false,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CommandSpec<'a> {
    pub name: &'a str,
    pub about: &'a str = "",
    pub version: Option<&'a str> = None,
    pub flags: &'a [FlagSpec<'a>] = &[],
    pub opts: &'a [OptSpec<'a>] = &[],
    pub positionals: &'a [PositionalSpec<'a>] = &[],
    pub subcommands: &'a [SubcommandSpec<'a>] = &[],
    pub long_about: &'a str = "",
    pub after_help: &'a str = "",
    pub usage_args: &'a str = "",
    pub examples: &'a [&'a str] = &[],
    pub renamed: &'a [RenamedSpec<'a>] = &[],
    pub accepts_passthrough: bool = true,
}

// ---------------------------------------------------------------------------
// Shared static value sets & dynamic completers
// ---------------------------------------------------------------------------

const COLOR_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "auto", help: "Colorize when writing to a terminal", .. },
    PossibleValue { name: "always", help: "Always emit ANSI colors", .. },
    PossibleValue { name: "never", help: "Disable ANSI colors", .. },
];

const VIEW_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "person", help: "Human-readable diagnostic frames", .. },
    PossibleValue { name: "agent", help: "Compact structured lines for agents", .. },
    PossibleValue { name: "json", help: "Machine-readable JSON output", .. },
];

const POWER_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "auto", help: "Automatic power and QoS policy", .. },
    PossibleValue { name: "eco", help: "Energy-saving power and QoS policy", .. },
    PossibleValue { name: "max", help: "Maximum-performance power and QoS policy", .. },
];

const DRIVER_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "ready", help: "Incremental forward-wake ready driver", .. },
    PossibleValue { name: "phases", help: "Full phase-ordered check driver", .. },
];

const BLOCK_SCOPES_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "bodies", help: "Per-body block scopes", .. },
    PossibleValue { name: "modules", help: "Crate-level module block scopes", .. },
];

const EMIT_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "jit", help: "Lazy JIT CodeRecords in store + persisted PGO (default)", .. },
    PossibleValue { name: "precompiled", help: "Eager parallel CodeRecords in store, zero AOT linking", .. },
    PossibleValue { name: "bundle", help: "Self-contained portable CodeRecord bundle + PGO hot tier", .. },
    PossibleValue {
        name: "standalone",
        help: "Standalone native Mach-O/ELF executable (full link on --release, incremental on dev)",
        ..
    },
    PossibleValue {
        name: "standalone:full",
        help: "Standalone native executable with forced full link",
        hidden: true,
        ..
    },
    PossibleValue {
        name: "standalone:incremental",
        help: "Standalone native executable with incremental delta patch link",
        hidden: true,
        ..
    },
];

const LTO_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue {
        name: "thin",
        help: "Item-incremental ThinLTO reusing cached optimized CodeRecords for unchanged functions (default)",
        ..
    },
    PossibleValue {
        name: "full",
        help: "Whole-program LTO + ICF across all reachable functions (for explicit releases/benchmarks)",
        ..
    },
];

const BUNDLE_SCOPE_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue {
        name: "hot",
        help: "Embed PGO-hot functions and entry roots in a standalone executable (default when `--bundle` has no value). Calling an omitted function exits 127.",
        ..
    },
    PossibleValue {
        name: "all",
        help: "Embed all reachable JIT code in a self-contained portable executable",
        ..
    },
];

const ON_FAILURE_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue {
        name: "keep-going",
        help: "Keep scanning all remaining reachable symbols/tests after a failure or panic and emit a deduplicated crash report (default)",
        ..
    },
    PossibleValue {
        name: "fail-fast",
        help: "Abort immediately on the first failing or panicking symbol/test",
        ..
    },
];

const ON_FAILURE_OPT: OptSpec<'static> = OptSpec {
    long: "on-failure",
    value_name: "POLICY",
    help: "Explicit abort policy on failure/panic (`keep-going` default, `fail-fast`)",
    possible_values: ON_FAILURE_VALUES,
    ..
};



const TARGET_TRIPLES: OptSpec<'static> = OptSpec {
    long: "target",
    value_name: "TRIPLE",
    multiple: true,
    value_delimiter: Some(','),
    help: "Target triple (repeat or separate with commas; defaults to host)",
    ..
};

// ---------------------------------------------------------------------------
// Shared positional specs
// ---------------------------------------------------------------------------

const TARGET_DIR_POSITIONAL: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "TARGET",
    help: "Checkout directory, local `.rs` file, or `~<query>` package",
    value_hint: ValueHint::DirPath,
    ..
}];

const DIR_POSITIONAL: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "DIR",
    help: "Workspace or package directory (defaults to current directory)",
    value_hint: ValueHint::DirPath,
    ..
}];

// ---------------------------------------------------------------------------
// Subcommand specifications
// ---------------------------------------------------------------------------

const CHECK_FLAGS: &[FlagSpec<'static>] = &[
    NO_REFLECT_PATCHES,
    NO_PATCHES,
    FlagSpec { long: "each", help: "Report each body individually", .. },
    FlagSpec {
        long: "allow-unsafe",
        help: "Allow `unsafe` code without failing capability checks",
        ..
    },
    FlagSpec {
        long: "verbose",
        short: Some('v'),
        help: "Print verbose diagnostic notes (including cfg-excluded files)",
        ..
    },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
    FlagSpec {
        long: "names-oracle",
        help: "Run differential names verification oracle",
        hidden: true,
        ..
    },
];

const CHECK_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "manifest-path",
        value_name: "PATH",
        help: "Path to Cargo.toml relative to repository root (keeps `..` path deps inside anchor)",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "SPEC",
        multiple: true,
        help: "Package or query selector to check (e.g. `blaze-*`, `deps(foo)`, `changed()`)",
        ..
    },
    TARGET_TRIPLES,
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize diagnostics",
        possible_values: COLOR_VALUES,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Diagnostic output format",
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "fix",
        value_name: "SELECTOR",
        help: "Apply fixes (id, code, path, or all)",
        rest_until_flag: true,
        ..
    },
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
    OptSpec {
        long: "power",
        value_name: "MODE",
        help: "Power and QoS policy (auto, eco, max)",
        possible_values: POWER_VALUES,
        ..
    },
    OptSpec {
        long: "status-every",
        value_name: "SECS",
        help: "Emit periodic progress lines",
        ..
    },
    OptSpec {
        long: "driver",
        value_name: "DRIVER",
        help: "Force the check driver; an error if it cannot serve the edit",
        hidden: true,
        possible_values: DRIVER_VALUES,
        ..
    },
    OptSpec {
        long: "block-scopes",
        value_name: "SCOPE",
        help: "Block scope resolution strategy",
        hidden: true,
        possible_values: BLOCK_SCOPES_VALUES,
        ..
    },
];

const CHECK_CMD: CommandSpec<'static> = CommandSpec {
    name: "check",
    about: "Check and lint a workspace incrementally",
    usage_args: "[dir] [options]",
    flags: CHECK_FLAGS,
    opts: CHECK_OPTS,
    positionals: TARGET_DIR_POSITIONAL,
    accepts_passthrough: false,
    ..
};

const BUILD_FLAGS: &[FlagSpec<'static>] = &[
    NO_REFLECT_PATCHES,
    NO_PATCHES,
    FlagSpec {
        long: "fast-dev",
        help: "Fast dev codegen (-O0): skip expensive multi-pass optimization on cold/dev functions",
        ..
    },
    FlagSpec {
        long: "jit",
        help: "Build a fast slot-based JIT + persisted PGO executable (default; primary path)",
        ..
    },
    FlagSpec {
        long: "compile-all",
        help: "Eagerly compile all reachable functions to CodeRecords in parallel (JIT, no AOT linking)",
        ..
    },
    FlagSpec {
        long: "aot-experimental",
        help: "Experimental: opt-in standalone Mach-O/ELF native binary export via ThinLTO + linking (no blaze runtime needed; default is lazy slot-based JIT + persisted PGO)",
        ..
    },
    FlagSpec {
        long: "incremental-link",
        help: "Enable padded-slot + GOT incremental AOT linking even with `--release` (on by default for non-release AOT builds; `--release` alone emits compact zero-overhead direct-call binaries)",
        ..
    },
    FlagSpec {
        long: "opt-all",
        help: "Optimize all functions with the optimizing backend in `--aot-experimental` (default optimizes hot/PGO paths only)",
        ..
    },
    FlagSpec {
        long: "release",
        short: Some('r'),
        help: "With `--aot-experimental`, emit a compact zero-overhead direct-call release binary (no padding/GOT indirection unless `--incremental-link` is also passed)",
        ..
    },
    FlagSpec { long: "allow-unsafe", help: "Allow `unsafe` code in the built program", .. },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
    FlagSpec {
        long: "verbose",
        short: Some('v'),
        help: "Print verbose diagnostic notes (including cfg-excluded files)",
        hidden: true,
        ..
    },
    FlagSpec {
        long: "names-oracle",
        help: "Run differential names verification oracle",
        hidden: true,
        ..
    },
];

const STACK_PROTECTOR: OptSpec<'static> = OptSpec {
    long: "stack-protector",
    value_name: "MODE",
    default: Some("none"),
    help: "Stack protection mode (only none is currently available for this command)",
    possible_values: &[
        PossibleValue { name: "none", .. },
        PossibleValue { name: "strong", hidden: true, .. },
        PossibleValue { name: "all", hidden: true, .. },
    ],
    ..
};

const BUILD_OPTS: &[OptSpec<'static>] = &[
    STACK_PROTECTOR,
    OptSpec {
        long: "emit",
        value_name: "MODE",
        help: "Build output mode (`jit`, `precompiled`, `bundle`, `standalone`)",
        possible_values: EMIT_VALUES,
        ..
    },
    OptSpec {
        long: "bundle",
        value_name: "SCOPE",
        default_missing_value: Some("hot"),
        help: "Bundle JIT code into a standalone executable (`hot` default: hot functions and entry roots; `all`: every reachable function)",
        possible_values: BUNDLE_SCOPE_VALUES,
        ..
    },
    ON_FAILURE_OPT,
    OptSpec {
        long: "lto",
        value_name: "MODE",
        help: "Standalone AOT LTO mode (`thin` default item-incremental, `full` whole-program LTO + ICF)",
        possible_values: LTO_VALUES,
        ..
    },
    OptSpec {
        long: "manifest-path",
        value_name: "PATH",
        help: "Path to Cargo.toml relative to repository root (keeps `..` path deps inside anchor)",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "SPEC",
        multiple: true,
        help: "Package or query selector to build (e.g. `blaze-*`, `deps(foo)`, `changed()`)",
        ..
    },
    OptSpec {
        long: "bin",
        value_name: "NAME",
        help: "Binary target to build",
        ..
    },
    OptSpec {
        long: "grants",
        value_name: "SPEC",
        multiple: true,
        help: "Capability grants policy (inline `{...}`, `@file.json`, or `@-`)",
        ..
    },
    OptSpec {
        long: "grant",
        value_name: "SPEC",
        multiple: true,
        help: "Grant a capability shorthand (e.g. `all`, `net`, `fs=ro:.`, `time`)",
        ..
    },
    TARGET_TRIPLES,
    OptSpec {
        long: "output",
        short: Some('o'),
        value_name: "PATH",
        help: "Destination executable path",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec { long: "out", hidden: true, value_name: "PATH", value_hint: ValueHint::FilePath, .. },
    OptSpec {
        long: "out-dir",
        value_name: "DIR",
        help: "Destination directory (multiple targets use DIR/<target>/<bin>; default: target/blaze)",
        value_hint: ValueHint::DirPath,
        ..
    },
    OptSpec {
        long: "pgo-profile",
        value_name: "PATH",
        help: "Portable join-semilattice `.blzpgo` profile to merge into build PGO weights",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
    OptSpec {
        long: "power",
        value_name: "MODE",
        help: "Power and QoS policy (auto, eco, max)",
        possible_values: POWER_VALUES,
        ..
    },
    OptSpec { long: "status-every", value_name: "SECS", help: "Emit periodic non-TTY build progress lines", .. },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize diagnostics",
        hidden: true,
        possible_values: COLOR_VALUES,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Diagnostic output format",
        hidden: true,
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "driver",
        value_name: "DRIVER",
        help: "Force the check driver; an error if it cannot serve the edit",
        hidden: true,
        possible_values: DRIVER_VALUES,
        ..
    },
    OptSpec {
        long: "block-scopes",
        value_name: "SCOPE",
        help: "Block scope resolution strategy",
        hidden: true,
        possible_values: BLOCK_SCOPES_VALUES,
        ..
    },
];

const BUILD_CMD: CommandSpec<'static> = CommandSpec {
    name: "build",
    about: "Build an executable (`--emit=jit|precompiled|bundle|standalone` or strict BuildSpec JSON `{...}`)",
    usage_args: "[dir|'{...}'] [--emit=<jit|precompiled|bundle|standalone>] [options]",
    flags: BUILD_FLAGS,
    opts: BUILD_OPTS,
    positionals: TARGET_DIR_POSITIONAL,
    examples: &[
        "blaze build --emit=precompiled -p app",
        "blaze build '{\"packages\":[\"app\"],\"emit\":\"precompiled\",\"profile\":\"release\"}'",
    ],
    accepts_passthrough: false,
    ..
};

const RUN_FLAGS: &[FlagSpec<'static>] = &[
    NO_REFLECT_PATCHES,
    NO_PATCHES,
    FlagSpec {
        long: "quiet",
        short: Some('q'),
        help: "Do not print status lines",
        ..
    },
    FlagSpec { long: "allow-unsafe", help: "Allow `unsafe` code in the run program", .. },
    FlagSpec {
        long: "allow-all",
        help: "Disable capability sandbox restrictions (allow FS, net, env, and subprocesses)",
        ..
    },
    FlagSpec {
        long: "live",
        help: "Watch workspace sources and atomically hot-patch edited functions in the running process",
        ..
    },
    FlagSpec {
        long: "hot",
        help: "Alias for --live (watch and hot-patch edited functions in place)",
        hidden: true,
        ..
    },
    FlagSpec { long: "open", help: "Open Explore viewer in browser", .. },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
    FlagSpec {
        long: "verbose",
        short: Some('v'),
        help: "Print verbose diagnostic notes (including cfg-excluded files)",
        ..
    },
    FlagSpec { long: "each", help: "Report each body individually", hidden: true, .. },
    FlagSpec {
        long: "names-oracle",
        help: "Run differential names verification oracle",
        hidden: true,
        ..
    },
];

const RUN_OPTS: &[OptSpec<'static>] = &[
    STACK_PROTECTOR,
    OptSpec {
        long: "manifest-path",
        value_name: "PATH",
        help: "Path to Cargo.toml relative to repository root (keeps `..` path deps inside anchor)",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "SPEC",
        multiple: true,
        help: "Package or query selector to run (e.g. `blaze-*`, `deps(foo)`, `changed()`)",
        ..
    },
    OptSpec {
        long: "bin",
        value_name: "NAME",
        help: "Binary target to run",
        ..
    },
    OptSpec {
        long: "grants",
        value_name: "SPEC",
        multiple: true,
        help: "Capability grants policy (inline `{...}`, `@file.json`, or `@-`)",
        ..
    },
    OptSpec {
        long: "grant",
        value_name: "SPEC",
        multiple: true,
        help: "Grant a capability (`all`, `net`, `fs=ro:.`, or `<param>=whole`)",
        ..
    },
    OptSpec {
        long: "pgo-profile",
        value_name: "PATH",
        help: "Portable join-semilattice `.blzpgo` profile to merge into JIT PGO weights",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "allow-read",
        value_name: "PATHS",
        multiple: true,
        help: "Allow read access to comma-separated filesystem paths in the capability sandbox",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "allow-write",
        value_name: "PATHS",
        multiple: true,
        help: "Allow write access to comma-separated filesystem paths in the capability sandbox",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "allow-net",
        value_name: "HOSTS",
        multiple: true,
        help: "Allow network access to comma-separated hosts, `*.domain`, `loopback`, or CIDRs",
        ..
    },
    OptSpec {
        long: "allow-env",
        value_name: "VARS",
        multiple: true,
        help: "Allow reading comma-separated environment variable names",
        ..
    },
    OptSpec {
        long: "allow-run",
        value_name: "EXES",
        multiple: true,
        help: "Allow spawning comma-separated executable names",
        ..
    },
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
    OptSpec {
        long: "power",
        value_name: "MODE",
        help: "Power and QoS policy (auto, eco, max)",
        possible_values: POWER_VALUES,
        ..
    },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize diagnostics",
        hidden: true,
        possible_values: COLOR_VALUES,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Diagnostic output format",
        hidden: true,
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "status-every",
        value_name: "SECS",
        help: "Emit periodic progress lines",
        hidden: true,
        ..
    },
    OptSpec {
        long: "driver",
        value_name: "DRIVER",
        help: "Force the check driver; an error if it cannot serve the edit",
        hidden: true,
        possible_values: DRIVER_VALUES,
        ..
    },
    OptSpec {
        long: "block-scopes",
        value_name: "SCOPE",
        help: "Block scope resolution strategy",
        hidden: true,
        possible_values: BLOCK_SCOPES_VALUES,
        ..
    },
];

const RUN_CMD: CommandSpec<'static> = CommandSpec {
    name: "run",
    about: "Compile what is reached and run a binary (slot-based JIT + persisted PGO)",
    usage_args: "[dir] [options] [-- <program args>...]",
    flags: RUN_FLAGS,
    opts: RUN_OPTS,
    positionals: TARGET_DIR_POSITIONAL,
    accepts_passthrough: true,
    ..
};

const NO_REFLECT_PATCHES: FlagSpec<'static> = FlagSpec {
    long: "no-reflect-patches",
    help: "Disable built-in ecosystem patches for proc macros and build scripts",
    ..
};

const NO_PATCHES: FlagSpec<'static> = FlagSpec {
    long: "no-patches",
    help: "Alias for --no-reflect-patches",
    ..
};

const TEST_FLAGS: &[FlagSpec<'static>] = &[
    NO_REFLECT_PATCHES,
    NO_PATCHES,
    FlagSpec { long: "lib", help: "Test only this package's library unit tests", .. },
    FlagSpec { long: "doc", help: "Test only this package's library documentation", .. },
    FlagSpec { long: "fail-fast", help: "Stop starting new tests after the first failure", .. },
    FlagSpec { long: "no-fail-fast", help: "Run all selected tests regardless of failures (default)", .. },
    FlagSpec { long: "allow-unsafe", help: "Allow `unsafe` code in tests", .. },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
    FlagSpec {
        long: "verbose",
        short: Some('v'),
        help: "Print verbose diagnostic notes (including cfg-excluded files)",
        ..
    },
    FlagSpec { long: "each", help: "Report each body individually", hidden: true, .. },
    FlagSpec {
        long: "names-oracle",
        help: "Run differential names verification oracle",
        hidden: true,
        ..
    },
];

const TEST_OPTS: &[OptSpec<'static>] = &[
    STACK_PROTECTOR,
    ON_FAILURE_OPT,
    OptSpec {
        long: "manifest-path",
        value_name: "PATH",
        help: "Path to Cargo.toml relative to repository root (keeps `..` path deps inside anchor)",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "SPEC",
        multiple: true,
        help: "Package or query selector to test (e.g. `blaze-*`, `deps(foo)`, `changed()`)",
        ..
    },
    OptSpec {
        long: "bin",
        value_name: "NAME",
        multiple: true,
        help: "Test only the specified binary target",
        ..
    },
    OptSpec {
        long: "test",
        value_name: "NAME",
        multiple: true,
        help: "Test only the specified integration test target",
        ..
    },
    OptSpec {
        long: "grants",
        value_name: "SPEC",
        multiple: true,
        help: "Capability grants policy (inline `{...}`, `@file.json`, or `@-`)",
        ..
    },
    OptSpec {
        long: "grant",
        value_name: "SPEC",
        multiple: true,
        help: "Grant a capability (`all`, `net`, `fs=ro:.`, or `<param>=whole`)",
        ..
    },
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
    OptSpec {
        long: "power",
        value_name: "MODE",
        help: "Power and QoS policy (auto, eco, max)",
        possible_values: POWER_VALUES,
        ..
    },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize diagnostics",
        hidden: true,
        possible_values: COLOR_VALUES,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Diagnostic output format",
        hidden: true,
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "status-every",
        value_name: "SECS",
        help: "Emit periodic progress lines",
        hidden: true,
        ..
    },
    OptSpec {
        long: "driver",
        value_name: "DRIVER",
        help: "Force the check driver; an error if it cannot serve the edit",
        hidden: true,
        possible_values: DRIVER_VALUES,
        ..
    },
    OptSpec {
        long: "block-scopes",
        value_name: "SCOPE",
        help: "Block scope resolution strategy",
        hidden: true,
        possible_values: BLOCK_SCOPES_VALUES,
        ..
    },
];

const TEST_CMD: CommandSpec<'static> = CommandSpec {
    name: "test",
    about: "Run workspace tests incrementally (slot-based JIT + persisted PGO)",
    usage_args: "[dir] [options] [-- <test args>...]",
    flags: TEST_FLAGS,
    opts: TEST_OPTS,
    positionals: TARGET_DIR_POSITIONAL,
    accepts_passthrough: true,
    ..
};

const DOCTOR_CMD: CommandSpec<'static> = CommandSpec {
    name: "doctor",
    about: "Check store, installation, and filesystem health",
    usage_args: "[--verify-store] [--json]",
    flags: &[
        FlagSpec { long: "verify-store", help: "Verify store segment and record contents", .. },
        FlagSpec { long: "json", help: "Emit JSON", .. },
    ],
    accepts_passthrough: false,
    ..
};

const EXPLAIN_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "CODE",
    help: "Exit status or diagnostic code (omit to list all exit statuses)",
    ..
}];

const EXPLAIN_CMD: CommandSpec<'static> = CommandSpec {
    name: "explain",
    about: "Explain a diagnostic, lint, or exit status code",
    usage_args: "[code]",
    positionals: EXPLAIN_POSITIONALS,
    accepts_passthrough: false,
    ..
};

const CLEAN_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "store", help: "Also remove the home's shared store", .. },
    FlagSpec { long: "all", help: "Remove checkout state, shared store, and derived caches", .. },
];

const CLEAN_CMD: CommandSpec<'static> = CommandSpec {
    name: "clean",
    about: "Remove checkout state (and --store for home store)",
    usage_args: "[dir] [options]",
    flags: CLEAN_FLAGS,
    positionals: DIR_POSITIONAL,
    accepts_passthrough: false,
    ..
};

const GC_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec {
        long: "dry-run",
        help: "Report what would be compacted or evicted without deleting",
        ..
    },
    FlagSpec {
        long: "all-formats",
        help: "Remove all other-format store directories immediately",
        ..
    },
    FlagSpec {
        long: "background",
        help: "Run at background priority with non-blocking lock",
        ..
    },
];

const GC_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "max-gb",
        value_name: "N",
        help: "Store size budget in GiB (0 = unlimited)",
        ..
    },
    OptSpec {
        long: "max-bytes",
        value_name: "N",
        help: "Store size budget in bytes (0 = unlimited)",
        ..
    },
];

const GC_CMD: CommandSpec<'static> = CommandSpec {
    name: "gc",
    about: "Compact store and evict stale records",
    usage_args: "[options]",
    flags: GC_FLAGS,
    opts: GC_OPTS,
    accepts_passthrough: false,
    ..
};

const TOOLCHAIN_CMD: CommandSpec<'static> = CommandSpec {
    name: "toolchain",
    about: "Print the pinned Rust toolchain",
    accepts_passthrough: false,
    ..
};

const WARM_TOOLCHAIN_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "fresh", help: "Re-warm toolchain records from scratch", .. },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
];

const WARM_TOOLCHAIN_OPTS: &[OptSpec<'static>] = &[
    OptSpec { long: "target", value_name: "TRIPLE", help: "Target triple to pre-warm (defaults to host)", .. },
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
    OptSpec {
        long: "power",
        value_name: "MODE",
        help: "Power and QoS policy (auto, eco, max)",
        possible_values: POWER_VALUES,
        ..
    },
];

const WARM_TOOLCHAIN_CMD: CommandSpec<'static> = CommandSpec {
    name: "warm-toolchain",
    about: "Pre-warm toolchain records and the pinned clang shelf",
    usage_args: "[options]",
    flags: WARM_TOOLCHAIN_FLAGS,
    opts: WARM_TOOLCHAIN_OPTS,
    accepts_passthrough: false,
    ..
};

const VERSION_CMD: CommandSpec<'static> = CommandSpec {
    name: "version",
    about: "Print blaze and toolchain versions",
    accepts_passthrough: false,
    ..
};

// Hidden internal commands

const ENGINE_DRY_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "FILE",
    help: "Edited source file path inside the checkout",
    value_hint: ValueHint::FilePath,
    ..
}];

const ENGINE_DRY_CMD: CommandSpec<'static> = CommandSpec {
    name: "engine-dry",
    about: "Dry-run the edit forward wake over the stored answer",
    usage_args: "<file> [options]",
    flags: CHECK_FLAGS,
    opts: CHECK_OPTS,
    positionals: ENGINE_DRY_POSITIONALS,
    accepts_passthrough: false,
    ..
};

const ENGINE_KEYS_CMD: CommandSpec<'static> = CommandSpec {
    name: "engine-keys",
    about: "Print the stored answer's root and page keys",
    usage_args: "[options]",
    flags: CHECK_FLAGS,
    opts: CHECK_OPTS,
    positionals: DIR_POSITIONAL,
    accepts_passthrough: false,
    ..
};

const JOURNAL_HELPER_CMD: CommandSpec<'static> = CommandSpec {
    name: "journal-helper",
    about: "Run the checkout filesystem journal helper",
    usage_args: "[dir]",
    positionals: DIR_POSITIONAL,
    accepts_passthrough: false,
    ..
};

const JIT_EXEC_FLAGS: &[FlagSpec<'static>] = &[FlagSpec {
    long: "stats",
    help: "Print telemetry summary at exit",
    hidden: true,
    ..
}];

const JIT_EXEC_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "exe",
        value_name: "PATH",
        help: "Path to the built JIT launcher executable",
        hidden: true,
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "arg0",
        value_name: "NAME",
        help: "Original argv[0] passed to the built executable",
        hidden: true,
        ..
    },
    OptSpec {
        long: "manifest",
        value_name: "HEX",
        help: "Hex-encoded JIT build manifest",
        hidden: true,
        ..
    },
];

const JIT_EXEC_CMD: CommandSpec<'static> = CommandSpec {
    name: "jit-exec",
    about: "Execute a slot-based JIT + persisted PGO binary built by `blaze build`",
    usage_args: "--exe <path> --arg0 <name> --manifest <hex> [-- <args>...]",
    flags: JIT_EXEC_FLAGS,
    opts: JIT_EXEC_OPTS,
    accepts_passthrough: true,
    ..
};

// ---------------------------------------------------------------------------
// Root `BLAZE_APP` specification
// ---------------------------------------------------------------------------

const ROOT_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec {
        long: "verbose",
        short: Some('v'),
        help: "Print verbose diagnostic notes (including cfg-excluded files)",
        ..
    },
];

const ROOT_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "NAME",
        multiple: true,
        help: "Select package in workspace",
        ..
    },
    OptSpec {
        long: "bin",
        value_name: "NAME",
        help: "Select binary target",
        ..
    },
    OptSpec {
        long: "output",
        short: Some('o'),
        value_name: "PATH",
        help: "Output path for `blaze build`",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Output view: person, agent, or json",
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Color output: auto, always, or never",
        possible_values: COLOR_VALUES,
        ..
    },
    OptSpec {
        long: "fix",
        value_name: "SELECTOR",
        help: "Apply automatic fixes (`blaze check`)",
        rest_until_flag: true,
        ..
    },
    OptSpec { long: "workers", value_name: "N", help: "Limit concurrent worker threads", .. },
];





const SUBCOMMANDS: &[SubcommandSpec<'static>] = &[
    SubcommandSpec {
        name: "check",
        aliases: &["engine-check"],
        about: CHECK_CMD.about,
        spec: &CHECK_CMD,
        ..
    },
    SubcommandSpec { name: "build", about: BUILD_CMD.about, spec: &BUILD_CMD, .. },
    SubcommandSpec { name: "run", about: RUN_CMD.about, spec: &RUN_CMD, .. },
    SubcommandSpec { name: "test", about: TEST_CMD.about, spec: &TEST_CMD, .. },
    SubcommandSpec { name: "doctor", about: DOCTOR_CMD.about, spec: &DOCTOR_CMD, .. },
    SubcommandSpec { name: "explain", about: EXPLAIN_CMD.about, spec: &EXPLAIN_CMD, .. },
    SubcommandSpec { name: "clean", about: CLEAN_CMD.about, spec: &CLEAN_CMD, .. },
    SubcommandSpec { name: "gc", about: GC_CMD.about, spec: &GC_CMD, .. },
    SubcommandSpec { name: "toolchain", about: TOOLCHAIN_CMD.about, spec: &TOOLCHAIN_CMD, .. },
    SubcommandSpec {
        name: "warm-toolchain",
        about: WARM_TOOLCHAIN_CMD.about,
        spec: &WARM_TOOLCHAIN_CMD,
        ..
    },
    SubcommandSpec { name: "version", about: VERSION_CMD.about, spec: &VERSION_CMD, .. },
    // Hidden internal commands
    SubcommandSpec {
        name: "engine-dry",
        about: ENGINE_DRY_CMD.about,
        spec: &ENGINE_DRY_CMD,
        hidden: true,
        ..
    },
    SubcommandSpec {
        name: "engine-keys",
        about: ENGINE_KEYS_CMD.about,
        spec: &ENGINE_KEYS_CMD,
        hidden: true,
        ..
    },
    SubcommandSpec {
        name: "journal-helper",
        about: JOURNAL_HELPER_CMD.about,
        spec: &JOURNAL_HELPER_CMD,
        hidden: true,
        ..
    },
    SubcommandSpec {
        name: "jit-exec",
        about: JIT_EXEC_CMD.about,
        spec: &JIT_EXEC_CMD,
        hidden: true,
        ..
    },
];

const EXAMPLES: &[&str] = &[
    "blaze check",
    "blaze build --emit=precompiled -p app -o ./app",
    "blaze build '{\"packages\":[\"app\"],\"emit\":\"precompiled\",\"profile\":\"release\"}'",
    "blaze test",
];

const RENAMED: &[RenamedSpec<'static>] = &[RenamedSpec {
    old: "export",
    new_cmd: "build",
    message: "use `blaze build` (`--jit` for primary slot-based JIT + persisted PGO, or `--aot-experimental` for experimental standalone AOT export)",
}];

/// Command declarations converted to clap by [`crate::clap_app`].
pub const BLAZE_APP: CommandSpec<'static> = CommandSpec {
    name: "blaze",
    about: "incremental Rust compiler, builder, runner, and tester",
    version: Some(env!("CARGO_PKG_VERSION")),
    usage_args: "<command> [options] [dir]",
    flags: ROOT_FLAGS,
    opts: ROOT_OPTS,
    subcommands: SUBCOMMANDS,
    examples: EXAMPLES,
    renamed: RENAMED,
    accepts_passthrough: false,
    ..
};

// ---------------------------------------------------------------------------
// Thin helpers over `BLAZE_APP`
// ---------------------------------------------------------------------------

/// Look up a top-level `blaze` subcommand by canonical name or alias.
#[must_use]
pub fn find_subcommand<'a>(name: &str) -> Option<&'a SubcommandSpec<'a>> {
    BLAZE_APP
        .subcommands
        .iter()
        .find(|sub| sub.name == name || sub.aliases.iter().any(|&alias| alias == name))
}

/// Render a concise single-line usage summary for `blaze` listing all visible commands.
pub fn render_usage(out: &mut impl fmt::Write) -> fmt::Result {
    write!(out, "usage: {} <command> [options] (commands: ", BLAZE_APP.name)?;
    let mut first = true;
    for sub in BLAZE_APP.subcommands {
        if sub.hidden {
            continue;
        }
        if !first {
            out.write_str(", ")?;
        }
        out.write_str(sub.name)?;
        first = false;
    }
    out.write_char(')')
}
