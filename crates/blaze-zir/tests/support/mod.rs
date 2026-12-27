//! Keep test allocations tied to their original grant through assertions and unwinding.

use blaze_own::Alloc;
use blaze_own::DropWith;
use blaze_own::LinearGuard;

#[allow(dead_code)]
pub(crate) fn pinned_library(workspace: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let pin = std::fs::read_to_string(workspace.join("toolchain/UPSTREAM"))
        .map_err(|err| format!("reading pinned rust-src: {err}"))?;
    let nightly = pin.lines().find_map(|line| line.strip_prefix("nightly "))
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
    let entries = std::fs::read_dir(&toolchains)
        .map_err(|err| format!("{}: {err}; install rust-src for {nightly}", toolchains.display()))?;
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

pub(crate) fn guarded<T>(
     value: T, _alloc: Alloc<'_>,
) -> T {
    value
}
