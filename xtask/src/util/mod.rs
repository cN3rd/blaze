pub(crate) mod atomic;
pub(crate) mod base_list;
pub(crate) mod checkout;
pub(crate) mod child;
pub(crate) mod file_chunks;
pub(crate) mod finding;
pub(crate) mod input;
pub(crate) mod json;
pub(crate) mod lock;
pub(crate) mod path;
pub(crate) mod process;
pub(crate) mod pyrepr;
pub(crate) mod slicer;
pub(crate) mod sources;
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

pub(crate) fn read_text_lossy(path: &std::path::Path) -> std::io::Result<String> {
    std::fs::read(path)
        .map(|bytes| universal_newlines(String::from_utf8_lossy(&bytes).into_owned()))
}

/// Find the workspace root from a path within it.
pub(crate) fn repo_root_from(start: &std::path::Path) -> Option<std::path::PathBuf> {
    start
        .ancestors()
        .find(|dir| dir.join("Cargo.toml").is_file() && dir.join("crates").is_dir())
        .map(std::path::Path::to_path_buf)
}

pub(crate) fn repo_root() -> std::path::PathBuf {
    let root = repo_root_from(std::path::Path::new(env!("CARGO_MANIFEST_DIR")))
        .unwrap_or_else(|| fail("xtask", "workspace root has no Cargo.toml and crates/"));
    std::fs::canonicalize(&root).unwrap_or(root)
}

pub(crate) fn os_error(error: &std::io::Error, path: &str) -> String {
    let description = error.to_string();
    let message = description.split(" (os error").next().unwrap_or(&description);
    match error.raw_os_error() {
        Some(code) => format!("[Errno {code}] {message}: '{path}'"),
        None => format!("{message}: '{path}'"),
    }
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

pub(crate) fn fan_out<T: Sync, R: Send>(
    jobs: usize,
    items: &[T],
    f: impl Fn(&T) -> R + Sync,
    mut emit: impl FnMut(R),
) {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let f = &f;
    let next = &next;
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::channel::<(usize, R)>();
        for n in 0..jobs.clamp(1, items.len().max(1)) {
            let tx = tx.clone();
            let worker = move || {
                // Only index ownership is shared here. The channel publishes each result.
                while let Ok(i) = next.try_update(
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                    |i| (i < items.len()).then(|| i + 1),
                ) {
                    if tx.send((i, f(&items[i]))).is_err() {
                        break;
                    }
                }
            };
            std::thread::Builder::new()
                .name(format!("fan-out-{n}"))
                .spawn_scoped(scope, worker)
                .unwrap_or_else(|e| fail("fan_out", &format!("a thread could not start: {e}")));
        }
        drop(tx);
        let mut held: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
        let mut at = 0;
        // Ends when every worker has ended and dropped its sender.
        for (i, result) in rx {
            held[i] = Some(result);
            while held.get(at).is_some_and(Option::is_some) {
                if let Some(result) = held[at].take() {
                    emit(result);
                }
                at += 1;
            }
        }
    });
}

pub(crate) fn utc_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |it| it.as_secs());
    utc_of(secs)
}

/// The UTC time `secs` after the epoch as `%Y-%m-%dT%H:%M:%SZ`.
pub(crate) fn utc_of(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}
