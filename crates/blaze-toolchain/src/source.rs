//! Resolve the pinned, unmodified rust-src library.
//! Used by the cutter and tests that exercise the pinned library.

use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
#[cfg(feature = "fetch")]
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::{format, string::String, vec, vec::Vec};

const PIN: &str = include_str!("../../../toolchain/UPSTREAM");
const FILES: &str = include_str!("../../../toolchain/rust-src.sha256");
const VENDOR_FILES: &str = include_str!("../../../toolchain/vendor.sha256");
const BRIDGE_FILES: &str = include_str!("../../../toolchain/bridge.sha256");
const PRISTINE_EXEC: &str = include_str!("../../../toolchain/executable-files.txt");
const VENDOR_CONFIG: &str = include_str!("../../../toolchain/vendor-config.toml");
#[cfg(feature = "fetch")]
const MAX_ARCHIVE: u64 = 128 << 20;
#[cfg(feature = "fetch")]
const MAX_UNPACKED: usize = 1 << 30;
#[cfg(feature = "fetch")]
const ARCHIVE_PREFIX: &str = "rust-src-nightly/rust-src/lib/rustlib/src/rust/library";

#[cfg(feature = "fetch")]
struct BoundedArchive(Vec<u8>);

#[cfg(feature = "fetch")]
impl Write for BoundedArchive {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > MAX_UNPACKED.saturating_sub(self.0.len()) {
            return Err(std::io::Error::other("rust-src expanded beyond 1 GiB"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn error(path: &Path, err: impl std::fmt::Display) -> String {
    format!("{}: {err}", path.display())
}

fn pinned(field: &str) -> Result<&str, String> {
    PIN.lines()
        .find_map(|line| line.strip_prefix(field).and_then(|rest| rest.strip_prefix(' ')))
        .ok_or_else(|| format!("toolchain/UPSTREAM lacks {field}"))
}

fn checked_relative(path: &Path) -> Result<(), String> {
    if !path.as_os_str().is_empty()
        && path.components().all(|component| matches!(component, Component::Normal(_)))
    {
        Ok(())
    } else {
        Err(format!("rust-src contains an unsafe path: {}", path.display()))
    }
}

fn files_under(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut pending = vec![PathBuf::new()];
    let mut files = Vec::new();
    while let Some(rel) = pending.pop() {
        let dir = root.join(&rel);
        for entry in fs::read_dir(&dir).map_err(|err| error(&dir, err))? {
            let entry = entry.map_err(|err| error(&dir, err))?;
            let path = rel.join(entry.file_name());
            checked_relative(&path)?;
            let ty = entry.file_type().map_err(|err| error(&entry.path(), err))?;
            if ty.is_dir() {
                pending.push(path);
            } else if ty.is_file() {
                files.push(path);
            } else {
                return Err(format!("{}: unexpected rust-src file type", entry.path().display()));
            }
        }
    }
    files.sort();
    Ok(files)
}

fn verify_inventory(root: &Path, manifest: &str, ignored: &[&str]) -> Result<(), String> {
    let actual = files_under(root)?;
    let mut expected = Vec::new();
    for line in manifest.lines() {
        let (digest, rel) = line
            .split_once("  ./")
            .ok_or_else(|| format!("bad rust-src manifest entry: {line}"))?;
        let path = Path::new(rel);
        checked_relative(path)?;
        let hex = hex_digest(&root.join(path))?;
        if hex != digest {
            return Err(format!("{}: pinned source sha256 differs", root.join(path).display()));
        }
        expected.push(path.to_path_buf());
    }
    expected.sort();
    let actual: Vec<_> = actual
        .into_iter()
        .filter(|path| !ignored.iter().any(|skip| path.starts_with(skip)))
        .collect();
    if actual != expected {
        return Err(format!("{}: pinned source file inventory differs", root.display()));
    }
    Ok(())
}

fn verify_pristine(root: &Path) -> Result<(), String> {
    verify_inventory(root, FILES, &["vendor", ".cargo"])?;
    verify_modes(root, PRISTINE_EXEC)?;
    verify_inventory(&root.join("vendor"), VENDOR_FILES, &[])?;
    let config = root.join(".cargo/config.toml");
    if fs::read_to_string(&config).map_err(|err| error(&config, err))? != VENDOR_CONFIG {
        return Err(format!("{}: pinned vendor config differs", config.display()));
    }
    Ok(())
}

pub fn pinned_executable(path: &str) -> bool {
    PRISTINE_EXEC.lines().any(|entry| entry == path)
}

fn verify_modes(root: &Path, expected: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut actual = Vec::new();
        for rel in files_under(root)? {
            let path = root.join(&rel);
            let mode = fs::metadata(&path).map_err(|err| error(&path, err))?.permissions().mode();
            if mode & 0o111 != 0 {
                let rel = rel.to_str().ok_or_else(|| error(&path, "non-UTF-8 file name"))?;
                actual.push(String::from(rel));
            }
        }
        let want: Vec<&str> = expected.lines().collect();
        if actual.iter().map(String::as_str).ne(want.iter().copied()) {
            return Err(format!(
                "{}: executable file inventory differs from the pinned nightly",
                root.display()
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = (root, expected);
    Ok(())
}

fn hex_digest(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|err| error(path, err))?;
    let mut hash = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|err| error(path, err))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn verify_checkout(tree: &Path, library: &Path) -> Result<(), String> {
    for (name, compiled) in [
        ("UPSTREAM", PIN),
        ("rust-src.sha256", FILES),
        ("vendor.sha256", VENDOR_FILES),
        ("vendor-config.toml", VENDOR_CONFIG),
        ("bridge.sha256", BRIDGE_FILES),
        ("executable-files.txt", PRISTINE_EXEC),
    ] {
        let path = tree.join("toolchain").join(name);
        let disk = fs::read_to_string(&path).map_err(|err| error(&path, err))?;
        if disk != compiled {
            return Err(format!("{} changed since this Blaze binary was built", path.display()));
        }
    }
    let bridge = tree.join("toolchain/bridge");
    verify_inventory(&bridge, BRIDGE_FILES, &[])?;
    for rel in files_under(&bridge)? {
        let source = bridge.join(&rel);
        let destination = library.join("proc_macro/src/bridge").join(&rel);
        if hex_digest(&source)? != hex_digest(&destination)? {
            return Err(format!(
                "{}: compile-time proc-macro bridge differs from the pinned rust-src",
                source.display()
            ));
        }
    }
    Ok(())
}

fn rustup_library(nightly: &str) -> Result<Option<PathBuf>, String> {
    if std::env::var_os("BLAZE_RUST_SRC_DOWNLOAD_ONLY").as_deref()
        == Some(std::ffi::OsStr::new("1"))
    {
        return Ok(None);
    }
    let home = match std::env::var_os("RUSTUP_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = std::env::var_os("HOME")
                .ok_or_else(|| String::from("HOME is missing; cannot locate rustup"))?;
            PathBuf::from(home).join(".rustup")
        }
    };
    let toolchains = home.join("toolchains");
    let entries = match fs::read_dir(&toolchains) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(error(&toolchains, err)),
    };
    for entry in entries {
        let entry = entry.map_err(|err| error(&toolchains, err))?;
        if !entry.file_name().to_string_lossy().starts_with(&format!("{nightly}-")) {
            continue;
        }
        let dir = entry.path().join("lib/rustlib/src/rust/library");
        if dir.is_dir() {
            verify_pristine(&dir)?;
            return Ok(Some(dir));
        }
    }
    Ok(None)
}

#[cfg(feature = "fetch")]
fn download(url: &str, checksum: &str, dest: &Path) -> Result<(), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .user_agent("blaze-rust-src")
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .build()
        .into();
    let mut reply = agent.get(url).call().map_err(|err| format!("GET {url}: {err}"))?;
    let mut compressed = Vec::new();
    reply
        .body_mut()
        .with_config()
        .limit(MAX_ARCHIVE)
        .reader()
        .read_to_end(&mut compressed)
        .map_err(|err| format!("GET {url}: {err}"))?;
    let hash = format!("{:x}", Sha256::digest(&compressed));
    if hash != checksum {
        return Err(format!("GET {url}: sha256 {hash} does not match pinned {checksum}"));
    }
    let mut unpacked = BoundedArchive(Vec::new());
    lzma_rs::xz_decompress(&mut compressed.as_slice(), &mut unpacked)
        .map_err(|err| format!("decoding {url}: {err}"))?;
    let mut archive = tar::Archive::new(unpacked.0.as_slice());
    for entry in archive.entries().map_err(|err| format!("reading {url}: {err}"))? {
        let mut entry = entry.map_err(|err| format!("reading {url}: {err}"))?;
        let path = entry.path().map_err(|err| format!("reading {url}: {err}"))?.into_owned();
        let Ok(rel) = path.strip_prefix(ARCHIVE_PREFIX) else { continue };
        if rel.as_os_str().is_empty() {
            continue;
        }
        checked_relative(rel)?;
        let output = dest.join(rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&output).map_err(|err| error(&output, err))?;
        } else if entry.header().entry_type().is_file() {
            let parent = output.parent().ok_or_else(|| error(&output, "missing parent"))?;
            fs::create_dir_all(parent).map_err(|err| error(parent, err))?;
            let mut file = fs::File::create(&output).map_err(|err| error(&output, err))?;
            std::io::copy(&mut entry, &mut file).map_err(|err| error(&output, err))?;
            file.flush().map_err(|err| error(&output, err))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = entry.header().mode().map_err(|err| error(&output, err))?;
                let safe_mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                file.set_permissions(fs::Permissions::from_mode(safe_mode))
                    .map_err(|err| error(&output, err))?;
            }
        } else {
            return Err(format!("{}: unsupported rust-src archive entry type", path.display()));
        }
    }
    verify_pristine(dest)
}

#[cfg(not(feature = "fetch"))]
fn download(_url: &str, _checksum: &str, _dest: &Path) -> Result<(), String> {
    Err(String::from(
        "rust-src unavailable locally and this binary was built without the fetch feature",
    ))
}

/// Resolve one verified pristine source without modifying rust-src.
/// Tests of the pinned library use this same entry point as the cutter.
pub fn materialize(tree: &Path, sources: &Path, offline: bool) -> Result<PathBuf, String> {
    let nightly = pinned("nightly")?;
    let pin = pinned("rust-src")?;
    let (url, checksum) =
        pin.split_once(' ').ok_or_else(|| String::from("invalid rust-src pin"))?;
    let cache = sources.join(format!("rust-src-{nightly}-{checksum}"));
    fs::create_dir_all(sources).map_err(|err| error(sources, err))?;
    let base = if cache.is_dir() {
        verify_pristine(&cache)?;
        cache.clone()
    } else if let Some(local) = rustup_library(nightly)? {
        local
    } else {
        if offline {
            return Err(format!("{nightly}: verified rust-src unavailable locally (offline mode)"));
        }
        let staging = sources.join(format!(".rust-src-{nightly}-{}", std::process::id()));
        if staging.exists() {
            fs::remove_dir_all(&staging).map_err(|err| error(&staging, err))?;
        }
        fs::create_dir_all(&staging).map_err(|err| error(&staging, err))?;
        if let Err(err) = download(url, checksum, &staging) {
            fs::remove_dir_all(&staging)
                .map_err(|cleanup| format!("{err}; {}", error(&staging, cleanup)))?;
            return Err(err);
        }
        match fs::rename(&staging, &cache) {
            Ok(()) => {}
            Err(_) if cache.is_dir() => {
                fs::remove_dir_all(&staging).map_err(|err| error(&staging, err))?;
                verify_pristine(&cache)?;
            }
            Err(err) => {
                let failure = error(&cache, &err);
                fs::remove_dir_all(&staging)
                    .map_err(|cleanup| format!("{failure}; {}", error(&staging, cleanup)))?;
                return Err(failure);
            }
        }
        cache.clone()
    };
    verify_checkout(tree, &base)?;
    Ok(base)
}

#[cfg(test)]
mod tests {
    use super::checked_relative;
    use std::path::Path;

    #[test]
    fn rejects_escaping_source_paths() {
        for path in ["", "../outside", "/absolute", "core/../outside", "./core"] {
            assert!(checked_relative(Path::new(path)).is_err(), "{path}");
        }
        assert!(checked_relative(Path::new("core/src/lib.rs")).is_ok());
    }
}
