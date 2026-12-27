//! Host boundary for sibling commands.

use core::convert::Infallible;
use core::fmt;
use std::io::{self, IsTerminal, Write};

use arrayvec::ArrayString;
use blaze_report::frame::{Caps, Choice};

use crate::cli_util::{EnvReadError, env_var, format_usage_text};

#[derive(Debug)]
pub enum CliError<E = Infallible> {
    Usage(&'static str),
    UsageText(ArrayString<160>),
    Context(ArrayString<160>),
    Text { what: &'static str },
    Path(io::Error),
    Fs(io::Error),
    Out(io::Error),
    Env(EnvReadError),
    Tool(E),
}

impl<E> CliError<E> {
    pub fn context(what: &'static str, error: impl fmt::Debug) -> Self {
        Self::Context(format_usage_text(&format_args!("{what}: {error:?}")))
    }
}

impl<E: fmt::Display> fmt::Display for CliError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(what) | Self::Text { what } => f.write_str(what),
            Self::UsageText(what) | Self::Context(what) => f.write_str(what.as_str()),
            Self::Path(err) | Self::Fs(err) | Self::Out(err) => fmt::Display::fmt(err, f),
            Self::Env(err) => fmt::Display::fmt(err, f),
            Self::Tool(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl<E: fmt::Debug + fmt::Display> std::error::Error for CliError<E> {}

impl<E> From<io::Error> for CliError<E> {
    fn from(value: io::Error) -> Self {
        Self::Fs(value)
    }
}

impl<E> From<EnvReadError> for CliError<E> {
    fn from(value: EnvReadError) -> Self {
        Self::Env(value)
    }
}

const MAX_ARGS: usize = 4096;
const MAX_ARG_BYTES: usize = 128 * 1024;
const MAX_ARGV_BYTES: usize = 2 * 1024 * 1024;

pub fn validate_args(args: &[String]) -> Result<(), &'static str> {
    validate_words(args.iter().map(String::as_str), MAX_ARGV_BYTES)
}

fn validate_words<'a>(
    words: impl Iterator<Item = &'a str>,
    mut remaining: usize,
) -> Result<(), &'static str> {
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

pub fn report_caps<E>(color: Choice) -> Result<Caps, CliError<E>> {
    detect_caps(color, env_var).map_err(CliError::Env)
}

pub fn detect_caps<E>(
    color: Choice,
    read: impl Fn(&str) -> Result<Option<String>, E>,
) -> Result<Caps, E> {
    const NAMES: [&str; 15] = [
        "TERM",
        "TERM_PROGRAM",
        "CLICOLOR_FORCE",
        "CI",
        "TF_BUILD",
        "NO_COLOR",
        "COLORTERM",
        "TMUX",
        "STY",
        "KITTY_WINDOW_ID",
        "LC_ALL",
        "LC_CTYPE",
        "LANG",
        "WT_SESSION",
        "COLORFGBG",
    ];
    let values = NAMES.map(|name| read(name)).into_iter().collect::<Result<Vec<_>, E>>()?;
    let var = |name: &str| {
        NAMES
            .iter()
            .zip(values.iter())
            .find_map(|(&n, value)| (n == name).then_some(value.as_deref()).flatten())
    };
    Ok(blaze_report::frame::detect(&var, io::stdout().is_terminal(), None, color))
}

pub fn print_version_if_requested(argv: &[&str], out: &mut impl Write) -> io::Result<bool> {
    if let ["blaze", _, "--version" | "-V"] = argv {
        writeln!(out, "blaze {}", crate::BLAZE_VERSION.trim())?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::validate_args;

    #[test]
    fn arguments_reject_nul_and_oversize() {
        assert!(validate_args(&["hello\0world".into()]).is_err());
        assert!(validate_args(&["x".repeat(128 * 1024 + 1)]).is_err());
        assert!(validate_args(&["hello".into()]).is_ok());
    }
}
