pub(crate) mod atomic;
pub(crate) mod checkout;
pub(crate) mod pyrepr;
pub(crate) mod walk;

/// Report a maintenance-command failure with its command name.
pub(crate) fn fail(script: &str, message: &str) -> ! {
    eprintln!("{script}: {message}");
    std::process::exit(1)
}

/// Check a self-test invariant and name the failing command.
pub(crate) fn expect(script: &str, holds: bool, what: &str) {
    if !holds {
        fail(&format!("{script} selftest"), what);
    }
}

/// Parse one bounded JSON input from an inline argument, file, or stdin.
pub(crate) fn json_input<T: serde::de::DeserializeOwned>(raw: &str, script: &str) -> T {
    use std::io::Read as _;
    const MAX_INPUT: usize = 256 << 20;
    let mut bytes = Vec::new();
    if raw.trim_start().starts_with(['{', '[']) {
        bytes.extend_from_slice(raw.as_bytes());
    } else {
        let source: Box<dyn std::io::Read> = if raw == "-" {
            Box::new(std::io::stdin())
        } else {
            Box::new(
                std::fs::File::open(raw)
                    .unwrap_or_else(|error| fail(script, &format!("{raw}: {error}"))),
            )
        };
        source
            .take((MAX_INPUT + 1) as u64)
            .read_to_end(&mut bytes)
            .unwrap_or_else(|error| fail(script, &format!("input read: {error}")));
    }
    if bytes.len() > MAX_INPUT {
        fail(script, "the input exceeds the JSON limit of 268435456 bytes");
    }
    serde_json::from_slice::<blaze_json_check::UniqueObjectKeys>(&bytes)
        .unwrap_or_else(|error| fail(script, &format!("the input is not JSON: {error}")));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| fail(script, &format!("invalid input: {error}")))
}

/// Normalize file and subprocess text newlines to their text-mode form.
pub(crate) fn universal_newlines(text: String) -> String {
    if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text }
}

pub(crate) fn read_text(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(universal_newlines)
}

/// Preserve Python-compatible whitespace and word boundaries in migrated ratchets.
pub(crate) fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}
pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
pub(crate) fn strip(text: &str) -> &str {
    text.trim_matches(is_space)
}
pub(crate) fn lstrip(text: &str) -> &str {
    text.trim_start_matches(is_space)
}
