//! Host boundary for sibling commands. Only the tool's domain error varies across drivers.

// #![blaze::host_glue]

use core::convert::Infallible;
use core::fmt;

use blaze_own::fixed::FixedString;
use blaze_report::frame::{Caps, Choice};
use bstd::args::Args;
use bstd::env::Env;
use bstd::fs::FsError;
use bstd::io::Missing;
use bstd::out::{Out, OutError};
use bstd::path::PathError;
use bstd::Cx;

use crate::cli_util::{EnvReadError, env_var, format_usage_text};

#[derive(Debug)]
pub enum CliError<E = Infallible> {
    Usage(&'static str),
    UsageText(FixedString<160>),
    Context(FixedString<160>),
    Text { what: &'static str },
    Missing(Missing),
    Path(PathError),
    Fs(FsError),
    Out(OutError),
    Env(EnvReadError),
    Interrupted(bstd::procs::By),
    Tool(E),
}

impl<E> CliError<E> {
    /// A bounded runtime diagnostic for a cause without a dedicated CLI variant.
    pub fn context(what: &'static str, error: impl fmt::Debug) -> Self {
        Self::Context(format_usage_text(&format_args!("{what}: {error:?}")))
    }
}

impl<E: fmt::Display> fmt::Display for CliError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(what) | Self::Text { what } => f.write_str(what),
            Self::UsageText(what) | Self::Context(what) => f.write_str(what.as_str()),
            Self::Missing(err) => fmt::Display::fmt(err, f),
            Self::Path(err) => fmt::Display::fmt(err, f),
            Self::Fs(err) => fmt::Display::fmt(err, f),
            Self::Out(err) => fmt::Display::fmt(err, f),
            Self::Env(err) => fmt::Display::fmt(err, f),
            Self::Interrupted(by) => f.write_fmt(format_args!("interrupted by {}", by.name())),
            Self::Tool(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> core::error::Error for CliError<E> {}

impl<E> From<Missing> for CliError<E> {
    #[inline]
    fn from(value: Missing) -> Self {
        Self::Missing(value)
    }
}

impl<E> From<PathError> for CliError<E> {
    #[inline]
    fn from(value: PathError) -> Self {
        Self::Path(value)
    }
}

impl<E> From<FsError> for CliError<E> {
    #[inline]
    fn from(value: FsError) -> Self {
        Self::Fs(value)
    }
}

impl<E> From<OutError> for CliError<E> {
    #[inline]
    fn from(value: OutError) -> Self {
        Self::Out(value)
    }
}

impl<E> From<EnvReadError> for CliError<E> {
    #[inline]
    fn from(value: EnvReadError) -> Self {
        Self::Env(value)
    }
}

const MAX_ARGS: usize = 4096;
const MAX_ARG_BYTES: usize = 128 * 1024;
const MAX_ARGV_BYTES: usize = 2 * 1024 * 1024;

/// Bound borrowed input before collecting pointers or copying text into an owned ArgList.
/// Diagnostics must not echo argument values, which can include credentials.
pub fn validate_args(args: &Args) -> Result<(), &'static str> {
    validate_words(args.each(), MAX_ARGV_BYTES)
}

fn validate_words<'a>(words: impl Iterator<Item = &'a str>, mut remaining: usize) -> Result<(), &'static str> {
    for (index, word) in words.enumerate() {
        if index >= MAX_ARGS {
            return Err("too many command-line arguments");
        }
        if word.len() > MAX_ARG_BYTES {
            return Err("command-line argument exceeds 128 KiB");
        }
        remaining = remaining.checked_sub(word.len()).ok_or("command line exceeds byte limit")?;
        if word.contains('\0') {
            return Err("command-line argument contains NUL");
        }
    }
    Ok(())
}

pub fn check_cancelled<E>() -> Result<(), CliError<E>> {
    match bstd::procs::CancelToken::active().reason() {
        Some(by) => Err(CliError::Interrupted(by)),
        None => Ok(()),
    }
}

pub fn report_caps<E>(env: Option<&Env>, out: &Out, color: Choice) -> Result<Caps, CliError<E>> {
    detect_caps(env, out, color, env_var).map_err(CliError::Env)
}

pub fn detect_caps<'e, E>(
    env: Option<&'e Env>,
    out: &Out,
    color: Choice,
    read: impl Fn(Option<&'e Env>, &str) -> Result<Option<&'e str>, E>,
) -> Result<Caps, E> {
    const NAMES: [&str; 15] = [
        "TERM", "TERM_PROGRAM", "CLICOLOR_FORCE", "CI", "TF_BUILD", "NO_COLOR", "COLORTERM", "TMUX",
        "STY", "KITTY_WINDOW_ID", "LC_ALL", "LC_CTYPE", "LANG", "WT_SESSION", "COLORFGBG",
    ];
    let mut values = [None; NAMES.len()];
    for (value, name) in values.iter_mut().zip(NAMES) {
        *value = read(env, name)?;
    }
    let var = |name: &str| NAMES.iter().zip(values.iter())
        .find_map(|(&n, &value)| if n == name { value } else { None });
    Ok(blaze_report::frame::detect(&var, out.is_terminal(), out.size().map(|size| size.cols), color))
}

pub fn telemetry_level(args: &Args) -> bstd::telemetry::Level {
    if args.each().skip(2).take_while(|arg| *arg != "--").any(|arg| arg == "--stats") {
        bstd::telemetry::Level::Spans
    } else {
        bstd::telemetry::Level::Totals
    }
}

/// Only the root command declares a version. Handle a standalone request after
/// normalization so option values and passthrough arguments stay with the parser.
pub fn print_version_if_requested(cx: &Cx, argv: &[&str], out: &Out) -> Result<bool, OutError> {
    if let ["blaze", _, "--version" | "-V"] = argv {
        out.line(cx, format_args!("blaze {}", crate::BLAZE_VERSION.trim()))?;
        return Ok(true);
    }
    Ok(false)
}
