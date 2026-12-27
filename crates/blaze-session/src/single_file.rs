//! Single-file Rust & Blaze script runner (`blaze run script.rs [-- args...]`,
//! `blaze check script.rs`, `blaze test script.rs`).
//!
//! Supports:
//! - Optional `#!...` shebang (e.g. `#!/usr/bin/env -S blaze run`), replaced with a blank line
//!   so diagnostic line numbers match the original `.rs` file 1-to-1.
//! - Optional RFC 3424 frontmatter (`---` ... `---` TOML block), also blanked in `src/main.rs`
//!   for exact line-number preservation.
//! - Automatic Rust 2024 edition when frontmatter does not declare `edition`.
//! - Deterministic content-addressed workspace under `<home>/.blaze/scripts/<stem>-<hash16>/`,
//!   written only on content change so warm runs hit Blaze's cache immediately.

use blaze_ids::Hasher;
pub(crate) use blaze_driver::single_file::is_script_arg;
use blaze_mem::Frame;
use std::path::{Component, Path};

use crate::CliError;
use crate::run_package::Located;
use crate::store::Home;

/// Identity of a script workspace and both files materialized there.
const SCRIPT_PATH_DOMAIN: &str = "blaze-cli single-file workspace 2";

/// Write `bytes` to `dir/path` only if the existing file is missing or differs in content.
fn write_if_changed(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    match std::fs::read(path) {
        Ok(existing) if existing == bytes => return Ok(()),
        Ok(_) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(CliError::Fs(error)),
    }
    std::fs::create_dir_all(path.parent().ok_or(CliError::Text { what: "script workspace has no parent" })?)
        .map_err(CliError::Fs)?;
    blaze_tool_rt::env_files::replace_synced(path, bytes).map_err(CliError::Fs)?;
    Ok(())
}

/// Materialize a single `.rs` script into `<home>/.blaze/scripts/<stem>-<hash16>/` and return
/// its `Located` workspace root so `blaze run`, `blaze check`, and `blaze test` execute it directly.
pub(crate) fn prepare<'f>(
    checkout: &Path,
    home_root: Option<crate::store::HomeRoot<'_>>,
    raw: &str,
    frame: &'f Frame,
) -> Result<Located<'f>, CliError> {
    let path = Path::new(raw);
    let script = if path.is_absolute() {
        path.to_path_buf()
    } else {
        if path.components().any(|part| !matches!(part, Component::Normal(_) | Component::CurDir)) {
            return Err(CliError::Text { what: "script path must stay inside checkout" });
        }
        let script = checkout.join(path);
        if !script.canonicalize().map_err(CliError::Fs)?
            .starts_with(checkout.canonicalize().map_err(CliError::Fs)?) {
            return Err(CliError::Text { what: "script path must stay inside checkout" });
        }
        script
    };
    let raw_bytes = std::fs::read(&script).map_err(CliError::Fs)?;
    let raw_text = core::str::from_utf8(&raw_bytes).map_err(|_| CliError::Text {
        what: "single-file script is not valid UTF-8",
    })?;

    let synth = blaze_driver::single_file::synthesize(raw, raw_text, blaze_own::Alloc::of(frame));

    // Concurrent invocations may use the same relative path from different checkouts.
    // Only identical workspace contents can share the two independently published files.
    let mut workspace = Hasher::new(SCRIPT_PATH_DOMAIN);
    for field in [raw.as_bytes(), synth.manifest.as_bytes(), synth.source.as_bytes()] {
        workspace.update(&(field.len() as u64).to_le_bytes()).update(field);
    }
    let id = workspace.finish();
    let rel_ws = blaze_own::text::format(frame, core::format_args!("scripts/{}-{}", synth.package_name.as_str(), const_hex::display(&id.0[..8])));
    let manifest_rel = blaze_own::text::format(frame, core::format_args!("{}/Cargo.toml", rel_ws.as_str()));
    let main_rel = blaze_own::text::format(frame, core::format_args!("{}/src/main.{}", rel_ws.as_str(), synth.extension));

    let home = Home::of(home_root)?;
    write_if_changed(&home.dir().join(manifest_rel.as_str()), synth.manifest.as_bytes())?;
    write_if_changed(&home.dir().join(main_rel.as_str()), synth.source.as_bytes())?;
    let ws_dir = home.dir().join(rel_ws.as_str());

    let abs_at = match home_root {
        Some(root) => root.format_subpath(rel_ws.as_str()).map_err(CliError::Fs)?.to_string_lossy().into_owned(),
        None => format!(".blaze/{}", rel_ws.as_str()),
    };
    let at = crate::work::held_str(&abs_at, frame.arena());
    Ok(Located { root: ws_dir, at, member: "", manifest: None })
}
