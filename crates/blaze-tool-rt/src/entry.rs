//! Host boundary for sibling commands.

use core::convert::Infallible;
use core::fmt;
use std::io::{self, IsTerminal};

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
