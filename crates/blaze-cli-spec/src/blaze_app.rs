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

const CI_FORMAT_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "auto", help: "Detect CI environment automatically", .. },
    PossibleValue { name: "plain", help: "Plain text CI report", .. },
    PossibleValue { name: "github", help: "GitHub Actions workflow annotations", .. },
];

const TODO_FORMAT_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "btab", help: "Blaze tabular format", .. },
    PossibleValue { name: "tab", help: "Tab-separated values", .. },
    PossibleValue { name: "json", help: "JSON todo artifact", .. },
];

const DRIVER_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "ready", help: "Incremental forward-wake ready driver", .. },
    PossibleValue { name: "phases", help: "Full phase-ordered check driver", .. },
];

const BLOCK_SCOPES_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "bodies", help: "Per-body block scopes", .. },
    PossibleValue { name: "modules", help: "Crate-level module block scopes", .. },
];

const SHELL_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "fish", help: "Fish shell completions", .. },
    PossibleValue { name: "nushell", help: "Nushell completions", .. },
    PossibleValue { name: "nu", help: "Nushell alias", hidden: true },
    PossibleValue { name: "bash", help: "GNU Bash completions", .. },
    PossibleValue { name: "zsh", help: "Zsh completions", .. },
];

const STORE_ACTION_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "usage", help: "Visualize Blaze home and store disk usage (default)", .. },
];

const STORE_BY_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "hybrid", help: "Top-level $BLAZE_HOME buckets + store/ by record kind (default)", .. },
    PossibleValue { name: "kind", help: "Aggregate store records and home buckets by semantic kind", .. },
    PossibleValue { name: "path", help: "Filesystem directory hierarchy under $BLAZE_HOME", .. },
    PossibleValue { name: "crate", help: "Group store, source, and PGO usage by crate or shelf bucket", .. },
];







const TARGET_TRIPLE_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "aarch64-apple-darwin", help: "Apple Silicon macOS (Mach-O)", .. },
    PossibleValue { name: "aarch64-unknown-linux-gnu", help: "ARM64 Linux glibc (ELF64)", .. },
    PossibleValue { name: "x86_64-unknown-linux-gnu", help: "x86-64 Linux glibc (ELF64)", .. },
    PossibleValue { name: "aarch64-pc-windows-msvc", help: "ARM64 Windows MSVC (COFF-PE32+)", .. },
    PossibleValue { name: "x86_64-pc-windows-msvc", help: "x86-64 Windows MSVC (COFF-PE32+)", .. },
    PossibleValue { name: "native", help: "Host target triple alias", hidden: true },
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
    possible_values: TARGET_TRIPLE_VALUES,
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
    FlagSpec {
        long: "verify",
        help: "Run in-process CIC formal verification on #[blaze::theorem] and requires/ensures contracts after check",
        ..
    },
    FlagSpec {
        long: "no-verify",
        help: "Skip automatic proof-carrying verification during `blaze check` (verification is on by default for files with contracts/refinements/proofs)",
        ..
    },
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

const PATCH_FLAGS: &[FlagSpec<'static>] = &[
    NO_REFLECT_PATCHES,
    FlagSpec {
        long: "quiet",
        short: Some('q'),
        help: "Do not print patch summary lines",
        ..
    },
    FlagSpec {
        long: "emit-only",
        help: "Write the `BZOV01` overlay file without executing `<TARGET_BIN>`",
        ..
    },
    FlagSpec {
        long: "no-activate-got",
        help: "Do not activate GOT trampoline stubs in `<TARGET_BIN>` for functions still in-slot",
        ..
    },
    FlagSpec {
        long: "opt-all",
        help: "Optimize dirty functions with the optimizing backend before emitting the overlay",
        ..
    },
    FlagSpec { long: "allow-unsafe", help: "Allow `unsafe` code in the workspace", .. },
    FlagSpec { long: "stats", help: "Print telemetry summary at exit", .. },
    FlagSpec { long: "offline", help: "Run without accessing the network", .. },
];

const PATCH_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "manifest-path",
        value_name: "PATH",
        help: "Path to Cargo.toml relative to repository root",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "package",
        short: Some('p'),
        value_name: "SPEC",
        multiple: true,
        help: "Package to compile dirty functions from",
        ..
    },
    OptSpec {
        long: "bin",
        value_name: "NAME",
        help: "Binary target matching `<TARGET_BIN>`",
        ..
    },
    OptSpec {
        long: "slots",
        value_name: "PATH",
        help: "Explicit baseline `.blaze-slots` sidecar path (defaults to `<TARGET_BIN>.blaze-slots`)",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "overlay-out",
        value_name: "PATH",
        help: "Output `.bzov` overlay path (defaults to `<TARGET_BIN>.bzov`)",
        value_hint: ValueHint::FilePath,
        ..
    },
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
    OptSpec { long: "workers", value_name: "N", help: "Maximum concurrent workers", .. },
];

const PATCH_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "TARGET_BIN",
    help: "Baseline incremental AOT executable to patch and launch with `BLAZE_OVERLAY`",
    value_hint: ValueHint::FilePath,
    required: true,
    ..
}];

const PATCH_CMD: CommandSpec<'static> = CommandSpec {
    name: "patch",
    about: "Compile dirty workspace functions into a `BZOV01` GOT-overlay against an existing AOT binary and launch it",
    usage_args: "<target-bin> [options] [-- <args>...]",
    flags: PATCH_FLAGS,
    opts: PATCH_OPTS,
    positionals: PATCH_POSITIONALS,
    accepts_passthrough: true,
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
    FlagSpec { long: "affected", help: "Run only tests transitively affected by changed items (default smart mode)", .. },
    FlagSpec { long: "all", help: "Force rerun of all selected tests regardless of affected cone or cached passes", .. },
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

const CI_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "no-test", help: "Skip running tests after check", .. },
    FlagSpec { long: "no-todo", help: "Do not write a CI todo file", .. },
    FlagSpec { long: "fix", help: "Apply automatic fixes before checking", .. },
    FlagSpec { long: "allow-incomplete", help: "Allow unchecked/incomplete items", .. },
];

const CI_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "format",
        value_name: "FORMAT",
        help: "Output format",
        possible_values: CI_FORMAT_VALUES,
        ..
    },
    OptSpec {
        long: "todo",
        value_name: "PATH",
        help: "Path for generated CI todo artifact",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "todo-format",
        value_name: "FORMAT",
        help: "CI todo artifact format",
        possible_values: TODO_FORMAT_VALUES,
        ..
    },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize output",
        possible_values: COLOR_VALUES,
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
];

const CI_CMD: CommandSpec<'static> = CommandSpec {
    name: "ci",
    about: "Run CI checks with structured reporting",
    usage_args: "[dir] [options]",
    flags: CI_FLAGS,
    opts: CI_OPTS,
    positionals: DIR_POSITIONAL,
    accepts_passthrough: false,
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

const PROVE_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec {
        long: "validate-lir",
        help: "Run proof-carrying symbolic LIR translation validation on Blaze's optimizer passes",
        ..
    },
    FlagSpec {
        long: "validate-worlds",
        help: "Run self-certifying sans-IO world/state-machine all-runs induction proofs",
        ..
    },
    FlagSpec {
        long: "synthesize",
        help: "Synthesize provably-correct implementations from inline specs via Proof-Carrying CEGIS",
        ..
    },
    FlagSpec {
        long: "verify-language",
        help: "Verify Blaze's 6 machine-checked language safety metatheorems and 3 planted-soundness-hole controls",
        ..
    },
    FlagSpec {
        long: "verify-all",
        help: "Verify Blaze's full stack: language safety, blaze-flow soundness, ARM64/store/scheduler, QF_ABV arrays, self-certifying LIR optimizer, worlds, and CEGIS",
        ..
    },
    FlagSpec {
        long: "tcb-audit",
        help: "Emit a deterministic TCB audit table (blaze-tab/JSON) of every #[blaze::trust], unproven unsafe, extern FFI boundary, and proof coverage summary",
        ..
    },
    FlagSpec {
        long: "no-round-trip",
        help: "Skip fresh-kernel .export re-verification (default: round-trip ON)",
        ..
    },
    FlagSpec { long: "stats", help: "Print summary statistics", .. },
];

const PROVE_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        long: "fuel",
        value_name: "N",
        help: "Deterministic LCF proof search step budget (default 8000)",
        ..
    },
    OptSpec {
        long: "seed",
        value_name: "S",
        help: "Deterministic SplitMix64 seed (default 0)",
        ..
    },
    OptSpec {
        long: "verify-pcc",
        value_name: "FILE",
        help: "Audit a BLAZE-PCC-V1 proof-carrying code file through the zero-trust load-time verifier",
        value_hint: ValueHint::FilePath,
        ..
    },
    OptSpec {
        long: "export-certs",
        value_name: "DIR",
        help: "Write portable Lean 4 .export proof certificates for every proved obligation",
        value_hint: ValueHint::DirPath,
        ..
    },
    OptSpec {
        long: "emit-pcc",
        value_name: "DIR",
        help: "Write canonical BLAZE-PCC-V1 proof-carrying code envelopes into DIR and audit each through the load-time verifier",
        value_hint: ValueHint::DirPath,
        ..
    },
    OptSpec {
        long: "view",
        value_name: "MODE",
        help: "Structured output format",
        possible_values: VIEW_VALUES,
        ..
    },
    OptSpec {
        long: "color",
        value_name: "WHEN",
        help: "Colorize output",
        possible_values: COLOR_VALUES,
        ..
    },
];

const PROVE_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "PATH",
    multiple: true,
    help: "Source file(s) or directory to verify (defaults to current directory)",
    value_hint: ValueHint::AnyPath,
    ..
}];

const PROVE_CMD: CommandSpec<'static> = CommandSpec {
    name: "prove",
    about: "Formally prove #[blaze::theorem], requires/ensures contracts, and LIR passes in-process via Blaze's CIC kernel",
    usage_args: "[path...] [options]",
    flags: PROVE_FLAGS,
    opts: PROVE_OPTS,
    positionals: PROVE_POSITIONALS,
    accepts_passthrough: false,
    ..
};

const WHY_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "TARGET",
    help: "File or item to explain (`<file[::item]>`)",
    value_hint: ValueHint::AnyPath,
    ..
}];

const WHY_CMD: CommandSpec<'static> = CommandSpec {
    name: "why",
    about: "Explain why a file or item was rechecked",
    usage_args: "<file[::item]> [options]",
    flags: CHECK_FLAGS,
    opts: CHECK_OPTS,
    positionals: WHY_POSITIONALS,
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

const STORE_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "json", help: "Emit deterministic JSON storage usage report", .. },
    FlagSpec { long: "tab", help: "Emit compact blaze-tab rows (non-TTY default)", .. },
];

const STORE_OPTS: &[OptSpec<'static>] = &[
    OptSpec {
        short: Some('d'),
        long: "depth",
        value_name: "N",
        help: "Maximum tree depth to expand (default: 2)",
        ..
    },
    OptSpec {
        long: "top",
        value_name: "N",
        help: "Maximum visible rows before folding small entries into (other) (default: 24)",
        ..
    },
    OptSpec {
        long: "by",
        value_name: "MODE",
        help: "Grouping mode: hybrid (default), kind, path, crate",
        possible_values: STORE_BY_VALUES,
        ..
    },
];

const STORE_POSITIONALS: &[PositionalSpec<'static>] = &[
    PositionalSpec {
        name: "ACTION",
        help: "Store operation (`usage` default)",
        possible_values: STORE_ACTION_VALUES,
        ..
    },
];

const STORE_CMD: CommandSpec<'static> = CommandSpec {
    name: "store",
    about: "Visualize Blaze home/store disk usage",
    usage_args: "[-d <N>] [--top <N>] [--by hybrid|kind|path|crate] [--json]",
    flags: STORE_FLAGS,
    opts: STORE_OPTS,
    positionals: STORE_POSITIONALS,
    examples: &[
        "blaze store",
        "blaze store -d 2 --by kind",
        "blaze store --by path --top 20",
        "blaze store --json",
    ],
    accepts_passthrough: false,
    ..
};





























const COMPLETIONS_FLAGS: &[FlagSpec<'static>] = &[FlagSpec {
    long: "install",
    help: "Install completions into standard autoload directories (all shells if <shell> omitted)",
    ..
}];

const COMPLETIONS_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "SHELL",
    help: "Target shell (`fish`, `nushell`, `bash`, `zsh`)",
    possible_values: SHELL_VALUES,
    ..
}];

const COMPLETIONS_CMD: CommandSpec<'static> = CommandSpec {
    name: "completions",
    about: "Generate or install shell completion scripts (fish, nushell, bash, zsh)",
    usage_args: "<fish|nushell|bash|zsh> [--install]",
    flags: COMPLETIONS_FLAGS,
    positionals: COMPLETIONS_POSITIONALS,
    examples: &[
        "blaze completions fish",
        "blaze completions nushell",
        "blaze completions --install",
    ],
    accepts_passthrough: false,
    ..
};

const MAN_FLAGS: &[FlagSpec<'static>] = &[FlagSpec {
    long: "install",
    help: "Install all man pages into ${XDG_DATA_HOME:-$HOME/.local/share}/man/man1",
    ..
}];

const MAN_OPTS: &[OptSpec<'static>] = &[OptSpec {
    long: "out-dir",
    value_name: "DIR",
    help: "Write all generated man pages (`blaze.1`, `blaze-<cmd>.1`, ...) into DIR",
    value_hint: ValueHint::DirPath,
    ..
}];

const MAN_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "COMMAND",
    help: "Subcommand to render (omit for top-level `blaze.1`)",
    ..
}];

const MAN_CMD: CommandSpec<'static> = CommandSpec {
    name: "man",
    about: "Generate or install groff/mandoc manual pages",
    usage_args: "[command] [--out-dir <dir>] [--install]",
    flags: MAN_FLAGS,
    opts: MAN_OPTS,
    positionals: MAN_POSITIONALS,
    examples: &[
        "blaze man | mandoc | less",
        "blaze man build",
        "blaze man --install",
    ],
    accepts_passthrough: false,
    ..
};











const RPC_POSITIONALS: &[PositionalSpec<'static>] = &[PositionalSpec {
    name: "REQUEST_JSON",
    help: "Canonical `blaze_api::Request` JSON object (reads from stdin when omitted)",
    ..
}];

const RPC_CMD: CommandSpec<'static> = CommandSpec {
    name: "rpc",
    about: "Execute a typed JSON `blaze_api::Request` and emit canonical `blaze_api::Response` JSON on stdout",
    usage_args: "[request-json]",
    positionals: RPC_POSITIONALS,
    examples: &[
        "blaze rpc '{\"cmd\":\"check\",\"target\":{\"kind\":\"workspace\"}}'",
        "echo '{\"cmd\":\"why\",\"query\":{\"kind\":\"summary\",\"limit\":10}}' | blaze rpc",
    ],
    accepts_passthrough: false,
    ..
};























const ENV_ACTION_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "init", help: "Create a starter pure `blaze.rs` environment file", .. },
    PossibleValue { name: "lock", help: "Evaluate `blaze.rs` and write a verified `BLZENV01` `blaze.lock`", .. },
    PossibleValue { name: "update", help: "Re-pin `blaze.lock` (or `~/.blaze/env.lock`) from verified artifacts", .. },
    PossibleValue { name: "status", help: "Validate `blaze.rs` + `blaze.lock` and report active toolchain/env pins", .. },
    PossibleValue { name: "hook", help: "Emit sub-ms built-in `direnv` shell hook (`bash`, `zsh`, or `fish`)", .. },
    PossibleValue { name: "apply", help: "Emit exact minimal shell delta commands for the current directory", .. },
];

const ENV_SHELL_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "bash", help: "GNU Bash hook / delta", .. },
    PossibleValue { name: "zsh", help: "Zsh hook / delta", .. },
    PossibleValue { name: "fish", help: "Fish shell hook / delta", .. },
];

const HOME_ACTION_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "init", help: "Create a starter `~/.blaze/home.rs` standalone HomeSpec", .. },
    PossibleValue { name: "lock", help: "Evaluate `~/.blaze/home.rs` and seal `~/.blaze/home.lock`", .. },
    PossibleValue { name: "update", help: "Update `~/.blaze/home.lock` from verified artifacts", .. },
    PossibleValue { name: "diff", help: "Show minimal declarative dotfile/package/service diff without applying", .. },
    PossibleValue { name: "switch", help: "Atomically commit a verified `HomeSpec` generation", .. },
    PossibleValue { name: "rollback", help: "Instant O(1) rollback to a previous `HomeSpec` generation", .. },
    PossibleValue { name: "status", help: "Show active standalone `HomeSpec` generation and lock digest", .. },
];

const OS_ACTION_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "init", help: "Create a starter pure `system.rs` (`DarwinAarch64` / `LinuxAarch64` / `blazeOS`)", .. },
    PossibleValue { name: "diff", help: "Show minimal declarative system + embedded home state diff", .. },
    PossibleValue { name: "switch", help: "Verify `system.lock` and atomically switch to a new `blazeOS` generation", .. },
    PossibleValue { name: "rollback", help: "Instant O(1) rollback to parent or specified generation ID", .. },
    PossibleValue { name: "generations", help: "List all immutable generations in the `BLZGEN01` ledger", .. },
    PossibleValue { name: "status", help: "Show active `blazeOS` generation, platform, and closure digest", .. },
];

const OS_PLATFORM_VALUES: &[PossibleValue<'static>] = &[
    PossibleValue { name: "darwin", help: "Apple Silicon macOS (`DarwinAarch64`, replaces nix-darwin)", .. },
    PossibleValue { name: "linux", help: "ARM64 Linux (`LinuxAarch64`, replaces NixOS)", .. },
    PossibleValue { name: "bare-metal", help: "Bare-metal content-addressed `blazeOS` AArch64 image", .. },
];

const UPDATE_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "check", help: "Check Blaze and lockfile freshness without modifying files", .. },
    FlagSpec { long: "offline", help: "Validate against local store and lockfiles only without network access", .. },
];

const UPDATE_CMD: CommandSpec<'static> = CommandSpec {
    name: "update",
    about: "Update Blaze binary and re-pin repo `blaze.lock` or global `~/.blaze/env.lock` with SLSA verification",
    usage_args: "[--check] [--offline]",
    flags: UPDATE_FLAGS,
    examples: &[
        "blaze update",
        "blaze update --check",
        "blaze update --offline",
    ],
    accepts_passthrough: false,
    ..
};

const ENV_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "home", help: "Target `~/.blaze/home.rs` + `~/.blaze/home.lock` instead of repo `blaze.rs`", .. },
    FlagSpec { long: "json", help: "Emit deterministic machine-readable status output", .. },
];

const ENV_POSITIONALS: &[PositionalSpec<'static>] = &[
    PositionalSpec {
        name: "ACTION",
        required: true,
        possible_values: ENV_ACTION_VALUES,
        help: "Environment action (`init`, `lock`, `update`, `status`, `hook`, `apply`)",
        ..
    },
    PositionalSpec {
        name: "SHELL",
        possible_values: ENV_SHELL_VALUES,
        help: "Target shell for `hook` or `apply` (`bash`, `zsh`, `fish`)",
        ..
    },
];

const ENV_CMD: CommandSpec<'static> = CommandSpec {
    name: "env",
    about: "Deterministic pure-Blaze repo environments (`blaze.rs` + required `blaze.lock`) and sub-ms built-in direnv",
    usage_args: "<init|lock|update|status|hook|apply> [bash|zsh|fish] [--home] [--json]",
    flags: ENV_FLAGS,
    positionals: ENV_POSITIONALS,
    examples: &[
        "blaze env init",
        "blaze env lock",
        "blaze env status",
        "eval \"$(blaze env hook zsh)\"",
        "blaze env apply zsh",
    ],
    accepts_passthrough: false,
    ..
};

const HOME_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "dry-run", help: "Compute minimal declarative diff without modifying generation ledger", .. },
];

const HOME_POSITIONALS: &[PositionalSpec<'static>] = &[
    PositionalSpec {
        name: "ACTION",
        required: true,
        possible_values: HOME_ACTION_VALUES,
        help: "Home environment action (`init`, `lock`, `update`, `diff`, `switch`, `rollback`, `status`)",
        ..
    },
    PositionalSpec {
        name: "GEN_ID",
        help: "Optional target generation ID for `rollback`",
        ..
    },
];

const HOME_CMD: CommandSpec<'static> = CommandSpec {
    name: "home",
    about: "Standalone declarative user environment (`~/.blaze/home.rs`, replaces Home Manager on macOS & Linux)",
    usage_args: "<init|lock|update|diff|switch|rollback|status> [gen-id] [--dry-run]",
    flags: HOME_FLAGS,
    positionals: HOME_POSITIONALS,
    examples: &[
        "blaze home init",
        "blaze home diff",
        "blaze home switch",
        "blaze home rollback",
    ],
    accepts_passthrough: false,
    ..
};

const OS_FLAGS: &[FlagSpec<'static>] = &[
    FlagSpec { long: "dry-run", help: "Compute minimal declarative switch plan without flipping active generation", .. },
];

const OS_OPTS: &[OptSpec<'static>] = &[OptSpec {
    long: "platform",
    value_name: "PLATFORM",
    possible_values: OS_PLATFORM_VALUES,
    help: "Target host platform (`darwin`, `linux`, or `bare-metal`)",
    ..
}];

const OS_POSITIONALS: &[PositionalSpec<'static>] = &[
    PositionalSpec {
        name: "ACTION",
        required: true,
        possible_values: OS_ACTION_VALUES,
        help: "System generation action (`init`, `diff`, `switch`, `rollback`, `generations`, `status`)",
        ..
    },
    PositionalSpec {
        name: "GEN_ID",
        help: "Optional target generation ID for `rollback`",
        ..
    },
];

const OS_CMD: CommandSpec<'static> = CommandSpec {
    name: "os",
    about: "Unified `blazeOS` declarative system generations & O(1) rollback (macOS, Linux, bare-metal)",
    usage_args: "<init|diff|switch|rollback|generations|status> [gen-id] [--dry-run] [--platform <darwin|linux|bare-metal>]",
    flags: OS_FLAGS,
    opts: OS_OPTS,
    positionals: OS_POSITIONALS,
    examples: &[
        "blaze os init --platform darwin",
        "blaze os diff",
        "blaze os switch",
        "blaze os rollback",
        "blaze os generations",
    ],
    accepts_passthrough: false,
    ..
};

const JSON_FLAG: FlagSpec<'static> =
    FlagSpec { long: "json", help: "Emit machine-readable JSON output", .. };

const SELF_PROMOTE_CMD: CommandSpec<'static> = CommandSpec {
    name: "promote",
    about: "Install a Blaze binary as a new generation and activate it",
    usage_args: "<BLAZE_BIN> [--launcher <PATH>] [--fact-shim <PATH>] [--version <VER>] [--src-rev <REV>] [--store-format <N>] [--verified] [--pin] [--json]",
    flags: &[
        FlagSpec { long: "verified", help: "Record that the binary's provenance was verified", .. },
        FlagSpec { long: "pin", help: "Pin the promoted binary against garbage collection", .. },
        FlagSpec { long: "json", help: "Emit machine-readable JSON output", .. },
    ],
    opts: &[
        OptSpec { long: "launcher", value_name: "PATH", value_hint: ValueHint::FilePath, help: "Companion blaze-launcher binary", .. },
        OptSpec { long: "fact-shim", value_name: "PATH", value_hint: ValueHint::FilePath, help: "Companion blaze-fact-shim binary", .. },
        OptSpec { long: "version", value_name: "VER", help: "Release version of the binary", .. },
        OptSpec { long: "src-rev", value_name: "REV", help: "Source revision of the binary", .. },
        OptSpec { long: "store-format", value_name: "N", help: "Store format supported by the binary", .. },
    ],
    positionals: &[
        PositionalSpec { name: "BLAZE_BIN", required: true, value_hint: ValueHint::FilePath, help: "Blaze binary to promote", .. },
    ],
    accepts_passthrough: false,
    ..
};

const SELF_LIST_CMD: CommandSpec<'static> = CommandSpec {
    name: "list",
    about: "List installed Blaze binary generations",
    usage_args: "[--json]",
    flags: &[JSON_FLAG],
    accepts_passthrough: false,
    ..
};

const SELF_USE_CMD: CommandSpec<'static> = CommandSpec {
    name: "use",
    about: "Activate an installed Blaze binary generation",
    usage_args: "<TARGET> [--json]",
    flags: &[JSON_FLAG],
    positionals: &[
        PositionalSpec {
            name: "TARGET",
            required: true,
            help: "Generation number (1 or #1), binary hash prefix, or source revision prefix",
            ..
        },
    ],
    accepts_passthrough: false,
    ..
};

const SELF_ROLLBACK_CMD: CommandSpec<'static> = CommandSpec {
    name: "rollback",
    about: "Activate the previous Blaze binary generation",
    usage_args: "[--json]",
    flags: &[JSON_FLAG],
    accepts_passthrough: false,
    ..
};

const SELF_GC_CMD: CommandSpec<'static> = CommandSpec {
    name: "gc",
    about: "Remove old unpinned Blaze binary generations",
    usage_args: "[--keep <N>] [--dry-run] [--json]",
    flags: &[
        FlagSpec { long: "dry-run", help: "Show what would be removed without deleting binaries", .. },
        FlagSpec { long: "json", help: "Emit machine-readable JSON output", .. },
    ],
    opts: &[
        OptSpec { long: "keep", value_name: "N", default: Some("5"), help: "Number of recent generations to retain", .. },
    ],
    accepts_passthrough: false,
    ..
};

const SELF_UPGRADE_CMD: CommandSpec<'static> = CommandSpec {
    name: "upgrade",
    about: "Build Blaze from the current checkout and promote it as the active generation",
    usage_args: "[DIR] [--hot] [--fast-dev] [--pgo-profile <PATH>] [--pin] [--json]",
    flags: &[
        FlagSpec {
            long: "hot",
            help: "Fast self-iteration: build a standalone hot bundle with `--bundle=hot --fast-dev`",
            ..
        },
        FlagSpec {
            long: "fast-dev",
            help: "Skip expensive multi-pass optimization on cold/dev functions during self-build",
            ..
        },
        FlagSpec { long: "pin", help: "Pin the promoted generation against garbage collection", .. },
        FlagSpec { long: "json", help: "Emit machine-readable JSON output", .. },
    ],
    opts: &[
        OptSpec {
            long: "pgo-profile",
            value_name: "PATH",
            value_hint: ValueHint::FilePath,
            help: "Portable `.blzpgo` profile to merge into the self-build",
            ..
        },
    ],
    positionals: &[
        PositionalSpec {
            name: "DIR",
            required: false,
            value_hint: ValueHint::DirPath,
            help: "Blaze repository checkout directory (defaults to current directory)",
            ..
        },
    ],
    accepts_passthrough: false,
    ..
};

const SELF_CMD: CommandSpec<'static> = CommandSpec {
    name: "self",
    about: "Manage installed Blaze binary generations",
    usage_args: "<command> [options]",
    subcommands: &[
        SubcommandSpec { name: "upgrade", about: SELF_UPGRADE_CMD.about, spec: &SELF_UPGRADE_CMD, .. },
        SubcommandSpec { name: "promote", about: SELF_PROMOTE_CMD.about, spec: &SELF_PROMOTE_CMD, .. },
        SubcommandSpec { name: "list", about: SELF_LIST_CMD.about, spec: &SELF_LIST_CMD, .. },
        SubcommandSpec { name: "use", about: SELF_USE_CMD.about, spec: &SELF_USE_CMD, .. },
        SubcommandSpec { name: "rollback", about: SELF_ROLLBACK_CMD.about, spec: &SELF_ROLLBACK_CMD, .. },
        SubcommandSpec { name: "gc", about: SELF_GC_CMD.about, spec: &SELF_GC_CMD, .. },
    ],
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
    SubcommandSpec { name: "patch", about: PATCH_CMD.about, spec: &PATCH_CMD, .. },
    SubcommandSpec { name: "run", about: RUN_CMD.about, spec: &RUN_CMD, .. },
    SubcommandSpec { name: "test", about: TEST_CMD.about, spec: &TEST_CMD, .. },
    SubcommandSpec { name: "ci", about: CI_CMD.about, spec: &CI_CMD, .. },
    SubcommandSpec { name: "doctor", about: DOCTOR_CMD.about, spec: &DOCTOR_CMD, .. },
    SubcommandSpec { name: "prove", about: PROVE_CMD.about, spec: &PROVE_CMD, .. },
    SubcommandSpec { name: "why", about: WHY_CMD.about, spec: &WHY_CMD, .. },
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
    SubcommandSpec { name: "store", about: STORE_CMD.about, spec: &STORE_CMD, .. },
    SubcommandSpec { name: "completions", about: COMPLETIONS_CMD.about, spec: &COMPLETIONS_CMD, .. },
    SubcommandSpec { name: "man", about: MAN_CMD.about, spec: &MAN_CMD, .. },
    SubcommandSpec { name: "rpc", about: RPC_CMD.about, spec: &RPC_CMD, .. },
    SubcommandSpec { name: "update", about: UPDATE_CMD.about, spec: &UPDATE_CMD, .. },
    SubcommandSpec { name: "env", about: ENV_CMD.about, spec: &ENV_CMD, .. },
    SubcommandSpec { name: "home", about: HOME_CMD.about, spec: &HOME_CMD, .. },
    SubcommandSpec { name: "os", about: OS_CMD.about, spec: &OS_CMD, .. },
    SubcommandSpec { name: "self", about: SELF_CMD.about, spec: &SELF_CMD, .. },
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
