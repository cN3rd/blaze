#[allow(dead_code)]
pub(crate) fn pinned_library(workspace: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let pin = std::fs::read_to_string(workspace.join("toolchain/UPSTREAM"))
        .map_err(|err| format!("reading pinned rust-src: {err}"))?;
    let nightly = pin
        .lines()
        .find_map(|line| line.strip_prefix("nightly "))
        .ok_or("toolchain/UPSTREAM has no nightly")?;
    let home = std::env::var_os("HOME").ok_or("HOME is missing")?;
    let sources = std::path::PathBuf::from(&home).join(".blaze/store/sources");
    if let Ok(entries) = std::fs::read_dir(&sources) {
        for entry in entries {
            let entry = entry.map_err(|err| format!("listing {}: {err}", sources.display()))?;
            if entry.file_name().to_string_lossy().starts_with(&format!("patched-{nightly}-"))
                && entry.path().join("core/src/lib.rs").is_file()
            {
                return Ok(entry.path());
            }
        }
    }
    let rustup = std::env::var_os("RUSTUP_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(home).join(".rustup"));
    let toolchains = rustup.join("toolchains");
    let entries = std::fs::read_dir(&toolchains).map_err(|err| {
        format!("{}: {err}; install rust-src for {nightly}", toolchains.display())
    })?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("{}: {err}", toolchains.display()))?;
        if entry.file_name().to_string_lossy().starts_with(&format!("{nightly}-")) {
            let library = entry.path().join("lib/rustlib/src/rust/library");
            if library.join("core/src/lib.rs").is_file() {
                return Ok(library);
            }
        }
    }
    Err(format!("no cached or installed rust-src for {nightly}"))
}

#[allow(dead_code)]
pub(crate) fn assert_oracle_failure<O: blaze_sim::Outcome>(
    config: blaze_sim::Config,
    run: impl FnMut(&blaze_sim::Tape) -> O,
    expected: &str,
) {
    use blaze_sim::{Origin, Verdict};
    let verdict = blaze_sim::search(config, run);
    assert!(
        matches!(&verdict, Verdict::Failed(f)
        if f.failure.origin == Origin::Oracle && f.failure.text.starts_with(expected)),
        "{verdict:?}"
    );
}
