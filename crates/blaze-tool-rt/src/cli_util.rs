//! Shared CLI edge helpers.

use core::fmt;

use arrayvec::ArrayString;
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

pub fn format_usage_text(display: &dyn fmt::Display) -> ArrayString<160> {
    struct Head {
        text: ArrayString<160>,
        cut: bool,
    }

    impl fmt::Write for Head {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            if self.cut {
                return Ok(());
            }
            let mut end = text.len().min(160 - self.text.len());
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            self.text.push_str(&text[..end]);
            self.cut = end < text.len();
            Ok(())
        }
    }

    let mut head = Head { text: ArrayString::new(), cut: false };
    if fmt::write(&mut head, format_args!("{display}")).is_err() {
        head.cut = true;
    }
    if head.cut {
        let mut end = head.text.len().min(157);
        while !head.text.is_char_boundary(end) {
            end -= 1;
        }
        head.text.truncate(end);
        head.text.push_str("...");
    }
    head.text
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
        let boundary = format_usage_text(&format_args!("{}𐐀", "a".repeat(157)));
        assert_eq!(boundary.as_str(), format!("{}...", "a".repeat(157)));
    }
}
