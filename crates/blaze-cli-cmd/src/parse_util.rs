//! Command routing and workspace selection before command-specific flag parsing.

use blaze_own::cap::VecCompat;
use blaze_tool_rt::guarded;
use bstd::args::Args;
use bstd::mem::Frame;

/// Returns whether a sibling tool can own this command name.
pub fn external_candidate(name: &str) -> bool {
    use blaze_cli_spec::blaze_app::{BLAZE_APP, find_subcommand};
    blaze_tool_rt::sibling::valid_subcommand(name)
        && !matches!(name, "help" | "daemon" | "status")
        && find_subcommand(name).is_none()
        && !BLAZE_APP.renamed.iter().any(|renamed| renamed.old == name)
}

/// Extracts `--manifest-path <PATH>` or `--manifest-path=<PATH>` from `args` before any `--`
/// passthrough separator so child program arguments are never misinterpreted.
pub fn extract_manifest_path(args: &Args) -> Result<Option<&str>, &'static str> {
    let mut iter = args.each().skip(2).take_while(|a| *a != "--");
    let mut found = None;
    while let Some(arg) = iter.next() {
        if arg == "--manifest-path" {
            let val = iter.next().ok_or("--manifest-path requires a path to a `Cargo.toml` file")?;
            found = Some(val);
        } else if let Some(val) = arg.strip_prefix("--manifest-path=") {
            found = Some(val);
        }
    }
    Ok(found)
}

/// Extracts explicit `-p` / `--package` values from `args` before any `--` passthrough
/// separator so `units::lay` and `Graph::new` prune unreachable workspace proc-macros and
/// external crate fetches. Returns empty when `--workspace` / `--all` is present.
pub fn extract_packages<'a, 'f>(args: &'a Args, frame: &'f Frame) -> guarded::Scratch<&'a str> {
    { let alloc = frame.arena().alloc();
        let mut out = guarded::Scratch::new(alloc);
        let mut iter = args.each().skip(2).take_while(|a| *a != "--");
        while let Some(arg) = iter.next() {
            if arg == blaze_cli_spec::FLAG_WORKSPACE || arg == "--all" {
                out.clear();
                return out;
            }
            if matches!(arg, "-p" | "--package") {
                if let Some(val) = iter.next().filter(|val| !val.is_empty()).filter(|val| !val.starts_with('-')) {
                    out.push(val);
                }
            } else if let Some(val) = arg.strip_prefix("--package=").or_else(|| arg.strip_prefix("-p=")) {
                if !val.is_empty() {
                    out.push(val);
                }
            }
        }
        out
    }
}
