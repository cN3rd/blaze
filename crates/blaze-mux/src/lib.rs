#![forbid(unsafe_code)]
#![feature(register_tool)]
#![register_tool(blaze)]

//! Dispatch to known executables installed beside the mux. Only the first argument
//! selects the route. The sibling receives the entire original argument slice.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, fmt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CoreCommand {
    Check,
    Build,
    Patch,
    Run,
    Test,
    Ci,
    Doctor,
    Clean,
    Gc,
    Store,
    Why,
    Explain,
    Toolchain,
    WarmToolchain,
    Rpc,
    SelfCommand,
    EngineDry,
    EngineKeys,
    JournalHelper,
    JitExec,
    Version,
    Help,
    LeadingFlag,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SubcommandBin {
    Ctx,
    Lint,
    Prove,
    Env,
    Home,
    Os,
    Update,
    Completions,
    Man,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Core(CoreCommand),
    Subcommand(SubcommandBin),
}

#[derive(Debug)]
pub enum MuxError {
    InvalidSubcommand { token: String },
    UnknownSubcommand { command: String },
    NoExecutableDir { reason: String },
    SelfDispatch { binary: PathBuf },
    MissingSibling { command: String, tried: Vec<PathBuf> },
    ExecFailed { binary: PathBuf, error: io::Error },
}

impl fmt::Display for MuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSubcommand { token } => write!(f, "invalid subcommand {token:?}"),
            Self::UnknownSubcommand { command } => write!(f, "unknown subcommand {command:?}"),
            Self::NoExecutableDir { reason } => write!(f, "cannot locate mux directory: {reason}"),
            Self::SelfDispatch { binary } => write!(f, "the core binary {} is the mux itself", binary.display()),
            Self::MissingSibling { command, tried } => {
                write!(f, "no executable for {command:?}, tried")?;
                for path in tried {
                    write!(f, " {}", path.display())?;
                }
                Ok(())
            }
            Self::ExecFailed { binary, error } => {
                write!(f, "cannot execute {}: {error}", binary.display())
            }
        }
    }
}

impl std::error::Error for MuxError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ExecFailed { error, .. } => Some(error),
            Self::InvalidSubcommand { .. }
            | Self::UnknownSubcommand { .. }
            | Self::NoExecutableDir { .. }
            | Self::SelfDispatch { .. }
            | Self::MissingSibling { .. } => None,
        }
    }
}

impl MuxError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::InvalidSubcommand { .. } | Self::UnknownSubcommand { .. } => 2,
            Self::NoExecutableDir { .. } | Self::SelfDispatch { .. } | Self::ExecFailed { .. } => 126,
            Self::MissingSibling { .. } => 127,
        }
    }
}

pub fn is_valid_subcommand_token(token: &str) -> bool {
    (1..=240).contains(&token.len())
        && !token.starts_with('-')
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Classify arguments after the program name. Flags belong to the core parser.
pub fn classify_argv(argv: &[OsString]) -> Result<Route, MuxError> {
    use CoreCommand as Core;
    use SubcommandBin as Bin;

    let Some(first) = argv.first() else {
        return Ok(Route::Core(Core::Help));
    };
    let word = first.to_str().ok_or_else(|| MuxError::InvalidSubcommand {
        token: first.to_string_lossy().into_owned(),
    })?;
    Ok(match word {
        "check" | "engine-check" => Route::Core(Core::Check),
        "build" => Route::Core(Core::Build),
        "patch" => Route::Core(Core::Patch),
        "run" => Route::Core(Core::Run),
        "test" => Route::Core(Core::Test),
        "ci" => Route::Core(Core::Ci),
        "doctor" => Route::Core(Core::Doctor),
        "clean" => Route::Core(Core::Clean),
        "gc" => Route::Core(Core::Gc),
        "store" => Route::Core(Core::Store),
        "why" => Route::Core(Core::Why),
        "explain" => Route::Core(Core::Explain),
        "toolchain" => Route::Core(Core::Toolchain),
        "warm-toolchain" => Route::Core(Core::WarmToolchain),
        "rpc" => Route::Core(Core::Rpc),
        "self" => Route::Core(Core::SelfCommand),
        "engine-dry" => Route::Core(Core::EngineDry),
        "engine-keys" => Route::Core(Core::EngineKeys),
        "journal-helper" => Route::Core(Core::JournalHelper),
        "jit-exec" => Route::Core(Core::JitExec),
        "--version" | "-V" | "version" => Route::Core(Core::Version),
        "--help" | "-h" | "help" => Route::Core(Core::Help),
        "ctx" => Route::Subcommand(Bin::Ctx),
        "lint" => Route::Subcommand(Bin::Lint),
        "prove" => Route::Subcommand(Bin::Prove),
        "env" => Route::Subcommand(Bin::Env),
        "home" => Route::Subcommand(Bin::Home),
        "os" => Route::Subcommand(Bin::Os),
        "update" => Route::Subcommand(Bin::Update),
        "completions" => Route::Subcommand(Bin::Completions),
        "man" => Route::Subcommand(Bin::Man),
        flag if flag.starts_with('-') && !flag.contains('\0') => Route::Core(Core::LeadingFlag),
        other if is_valid_subcommand_token(other) => {
            return Err(MuxError::UnknownSubcommand { command: other.to_owned() });
        }
        invalid => return Err(MuxError::InvalidSubcommand { token: invalid.to_owned() }),
    })
}

impl Route {
    fn candidates(self) -> &'static [&'static str] {
        use CoreCommand as Core;
        use SubcommandBin as Bin;

        match self {
            Self::Core(
                Core::Check
                | Core::Build
                | Core::Patch
                | Core::Run
                | Core::Test
                | Core::Ci
                | Core::Doctor
                | Core::Clean
                | Core::Gc
                | Core::Store
                | Core::Why
                | Core::Explain
                | Core::Toolchain
                | Core::WarmToolchain
                | Core::Rpc
                | Core::SelfCommand
                | Core::EngineDry
                | Core::EngineKeys
                | Core::JournalHelper
                | Core::JitExec
                | Core::Version
                | Core::Help
                | Core::LeadingFlag,
            ) => &["blaze"],
            Self::Subcommand(Bin::Ctx) => &["blaze-ctx"],
            Self::Subcommand(Bin::Lint) => &["blaze-lint"],
            Self::Subcommand(Bin::Prove) => &["blaze-prove"],
            Self::Subcommand(Bin::Env) => &["blaze-env"],
            Self::Subcommand(Bin::Home) => &["blaze-home"],
            Self::Subcommand(Bin::Os) => &["blaze-os"],
            Self::Subcommand(Bin::Update) => &["blaze-update"],
            Self::Subcommand(Bin::Completions) => &["blaze-completions"],
            Self::Subcommand(Bin::Man) => &["blaze-man"],
        }
    }
}

/// Only fixed candidate names and the platform executable suffix form paths.
pub fn resolve_sibling_with<F>(
    sibling_dir: &Path,
    route: Route,
    command_label: &str,
    exe_suffix: &str,
    mut is_executable: F,
) -> Result<PathBuf, MuxError>
where
    F: FnMut(&Path) -> bool,
{
    let mut tried = Vec::new();
    for name in route.candidates() {
        let candidate = sibling_dir.join(format!("{name}{exe_suffix}"));
        if is_executable(&candidate) {
            return Ok(candidate);
        }
        tried.push(candidate);
    }
    Err(MuxError::MissingSibling { command: command_label.to_owned(), tried })
}

/// `fs::metadata` follows symlinks installed by Nix, Homebrew and Blaze's `bin_shelf`.
/// Reject directories and, on Unix, files without execute bits. If metadata fails
/// for reasons other than absence, let exec report the OS error for this sibling.
pub fn is_executable_file(path: &Path) -> bool {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return !matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory);
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

fn sibling_command(binary: &Path, forwarded_args: &[OsString]) -> Command {
    let mut command = Command::new(binary);
    command.args(forwarded_args);
    command
}

pub fn exec_resolved(binary: &Path, forwarded_args: &[OsString]) -> Result<i32, MuxError> {
    let mut command = sibling_command(binary, forwarded_args);
    let failed = |error| MuxError::ExecFailed { binary: binary.to_path_buf(), error };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(failed(command.exec()))
    }
    #[cfg(not(unix))]
    {
        Ok(command.status().map_err(failed)?.code().unwrap_or(1))
    }
}

fn dispatch(argv: &[OsString]) -> Result<i32, MuxError> {
    let route = classify_argv(argv)?;
    let label = argv.first().and_then(|arg| arg.to_str()).unwrap_or("help");
    let exe = env::current_exe()
        .map_err(|error| MuxError::NoExecutableDir { reason: error.to_string() })?;
    let dir = exe.parent().ok_or_else(|| MuxError::NoExecutableDir {
        reason: format!("{} has no parent", exe.display()),
    })?;
    let binary =
        resolve_sibling_with(dir, route, label, env::consts::EXE_SUFFIX, is_executable_file)?;
    if binary == exe {
        return Err(MuxError::SelfDispatch { binary });
    }
    exec_resolved(&binary, argv)
}

pub fn run_from_env() -> i32 {
    let argv: Vec<_> = env::args_os().skip(1).collect();
    match dispatch(&argv) {
        Ok(code) => code,
        Err(error) => {
            // A closed stderr must preserve the dispatch failure's exit status.
            writeln!(io::stderr(), "blaze: {error}").unwrap_or_default();
            error.exit_code()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CoreCommand, MuxError, Route, SubcommandBin, classify_argv, is_valid_subcommand_token,
        resolve_sibling_with, sibling_command,
    };
    use std::ffi::OsString;
    use std::path::Path;

    #[test]
    fn core_routes() -> Result<(), MuxError> {
        assert_eq!(classify_argv(&[])?, Route::Core(CoreCommand::Help));
        for (word, command) in [
            ("check", CoreCommand::Check),
            ("engine-check", CoreCommand::Check),
            ("build", CoreCommand::Build),
            ("patch", CoreCommand::Patch),
            ("run", CoreCommand::Run),
            ("test", CoreCommand::Test),
            ("ci", CoreCommand::Ci),
            ("doctor", CoreCommand::Doctor),
            ("clean", CoreCommand::Clean),
            ("gc", CoreCommand::Gc),
            ("store", CoreCommand::Store),
            ("why", CoreCommand::Why),
            ("explain", CoreCommand::Explain),
            ("toolchain", CoreCommand::Toolchain),
            ("warm-toolchain", CoreCommand::WarmToolchain),
            ("rpc", CoreCommand::Rpc),
            ("self", CoreCommand::SelfCommand),
            ("engine-dry", CoreCommand::EngineDry),
            ("engine-keys", CoreCommand::EngineKeys),
            ("journal-helper", CoreCommand::JournalHelper),
            ("jit-exec", CoreCommand::JitExec),
            ("version", CoreCommand::Version),
            ("--version", CoreCommand::Version),
            ("-V", CoreCommand::Version),
            ("--help", CoreCommand::Help),
            ("-h", CoreCommand::Help),
            ("help", CoreCommand::Help),
            ("-p", CoreCommand::LeadingFlag),
            ("--manifest-path", CoreCommand::LeadingFlag),
            ("--release", CoreCommand::LeadingFlag),
        ] {
            assert_eq!(classify_argv(&[word.into(), "foo".into()])?, Route::Core(command));
        }
        Ok(())
    }

    #[test]
    fn sibling_routes_and_suffixes() -> Result<(), MuxError> {
        let dir = Path::new("install");
        for (word, bin, name) in [
            ("ctx", SubcommandBin::Ctx, "blaze-ctx"),
            ("lint", SubcommandBin::Lint, "blaze-lint"),
            ("prove", SubcommandBin::Prove, "blaze-prove"),
            ("env", SubcommandBin::Env, "blaze-env"),
            ("home", SubcommandBin::Home, "blaze-home"),
            ("os", SubcommandBin::Os, "blaze-os"),
            ("update", SubcommandBin::Update, "blaze-update"),
            ("completions", SubcommandBin::Completions, "blaze-completions"),
            ("man", SubcommandBin::Man, "blaze-man"),
        ] {
            let route = classify_argv(&[word.into()])?;
            assert_eq!(route, Route::Subcommand(bin));
            let actual = resolve_sibling_with(dir, route, word, ".exe", |_| true)?;
            assert_eq!(actual, dir.join(format!("{name}.exe")));
            let missing = resolve_sibling_with(dir, route, word, "", |_| false);
            assert!(matches!(missing, Err(MuxError::MissingSibling { command, tried })
                if command == word && tried == [dir.join(name)]));
        }
        Ok(())
    }

    #[test]
    fn core_routes_to_existing_binary() -> Result<(), MuxError> {
        let dir = Path::new("install");
        let route = Route::Core(CoreCommand::Check);
        let expected = dir.join("blaze");
        let actual = resolve_sibling_with(dir, route, "check", "", |candidate| candidate == expected)?;
        assert_eq!(actual, expected);
        let missing = resolve_sibling_with(dir, route, "check", "", |_| false);
        assert!(matches!(missing, Err(MuxError::MissingSibling { command, tried })
            if command == "check" && tried == [expected]));
        Ok(())
    }

    #[test]
    fn unknown_and_invalid_commands() {
        assert!(is_valid_subcommand_token(&"a".repeat(240)));
        assert!(!is_valid_subcommand_token(&"a".repeat(241)));
        assert!(!is_valid_subcommand_token("-flag"));
        assert!(matches!(classify_argv(&["new-tool_1".into()]),
            Err(MuxError::UnknownSubcommand { command }) if command == "new-tool_1"));
        for word in [
            "../evil",
            "../../bin/sh",
            "/etc/passwd",
            "a/b",
            r"a\b",
            ".",
            "..",
            "foo\0bar",
            "foo bar",
            "",
            "--bad\0flag",
            "é",
        ] {
            assert!(matches!(classify_argv(&[word.into()]),
                Err(MuxError::InvalidSubcommand { token }) if token == word));
        }
    }

    #[test]
    fn forwards_subcommand_and_all_arguments() {
        let argv = ["fmt", "--check", "--", "a b", ""].map(OsString::from);
        let command = sibling_command(Path::new("install/blaze-fmt"), &argv);
        assert!(command.get_args().eq(argv.iter().map(OsString::as_os_str)));
    }

    #[cfg(unix)]
    #[test]
    fn only_first_argument_requires_utf8() -> Result<(), MuxError> {
        use std::os::unix::ffi::OsStringExt;

        let raw = OsString::from_vec(vec![0xff]);
        assert!(matches!(classify_argv(std::slice::from_ref(&raw)),
            Err(MuxError::InvalidSubcommand { token }) if token == "\u{fffd}"));
        let argv = ["run".into(), raw];
        assert_eq!(classify_argv(&argv)?, Route::Core(CoreCommand::Run));
        let command = sibling_command(Path::new("install/blaze-compile"), &argv);
        assert!(command.get_args().eq(argv.iter().map(OsString::as_os_str)));
        Ok(())
    }
}
