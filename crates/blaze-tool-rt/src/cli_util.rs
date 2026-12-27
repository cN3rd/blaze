//! Shared CLI edge helpers.

use core::fmt;

use blaze_own::fixed::{FixedString, TextHead};
use blaze_report::frame::Choice;

#[derive(Debug)]
pub enum EnvReadError {
    Name(&'static str),
    Var(std::env::VarError),
}

impl fmt::Display for EnvReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(message) => f.write_str(message),
            Self::Var(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for EnvReadError {}

pub fn env_var(name: &str) -> Result<Option<String>, EnvReadError> {
    if name.is_empty() || name.contains(['=', '\0']) {
        return Err(EnvReadError::Name("invalid environment variable name"));
    }
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(EnvReadError::Var(error)),
    }
}

pub fn blaze_home() -> Result<Option<String>, EnvReadError> {
    Ok(env_var(blaze_paths::env_vars::BLAZE_HOME)?.filter(|value| !value.is_empty()))
}

pub fn user_home() -> Result<Option<String>, EnvReadError> {
    #[cfg(not(windows))]
    {
        env_var(blaze_paths::env_vars::HOME)
    }
    #[cfg(windows)]
    {
        for name in [
            blaze_paths::env_vars::HOME,
            blaze_paths::env_vars::USERPROFILE,
            blaze_paths::env_vars::LOCALAPPDATA,
        ] {
            if let Some(value) = env_var(name)?.filter(|value| !value.is_empty()) {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }
}

pub fn choice(word: &str) -> Result<Choice, &'static str> {
    match word {
        "auto" => Ok(Choice::Auto),
        "always" => Ok(Choice::Always),
        "never" => Ok(Choice::Never),
        _ => Err("--color is auto, always or never"),
    }
}

pub fn format_usage_text(display: &dyn fmt::Display) -> FixedString<160> {
    let head = TextHead::<160>::shown(&display);
    let mut out = FixedString::new();
    let prefix = TextHead::<157>::of(head.kept());
    let parts = if head.is_cut() { [prefix.kept(), "..."] } else { [head.kept(), ""] };
    for part in parts {
        if out.try_push_str(part).is_err() {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::format_usage_text;

    #[test]
    fn truncation_reserves_the_ellipsis_across_writes() {
        let prefix = "a".repeat(156);
        let exact = format_usage_text(&format_args!("{prefix}𐐀"));
        assert_eq!(exact.len(), 160);
        assert!(exact.as_str().ends_with('𐐀'));
        let cut = format_usage_text(&format_args!("{prefix}𐐀{}", 1));
        assert_eq!(cut.as_str().strip_suffix("..."), Some(prefix.as_str()));
    }
}
