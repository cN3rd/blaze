//! Optional external `git`-style command dispatcher.
//!
//! Resolve beside the current executable, then in the Blaze home bin directory, then on PATH.
//! External commands see only their own arguments and preserve parser diagnostics on a miss.

// #![blaze::host_glue]

use std::process::Command;
#[cfg(not(unix))]
use std::process::Stdio;

use blaze_cli_core::env::{EnvError, blaze_home, env_var, format_usage_text, user_home};
use blaze_own::fixed::FixedString;
use blaze_own::Heap;
pub use blaze_tool_rt::sibling::{resolve_external_with, valid_subcommand};
use bstd::Cx;
use bstd::args::Args;
use bstd::entry::Status;
use bstd::env::Env;
use bstd::out::{Out, OutError};

#[derive(Debug)]
pub enum ToolDispatchError {
    Env(EnvError),
    Out(OutError),
    UsageText(FixedString<160>),
    Text { what: &'static str },
}

blaze_own::enum_from!(ToolDispatchError {
    Env(EnvError),
    Out(OutError),
});

#[cfg(windows)]
const EXE_SUFFIX: &str = ".exe";
#[cfg(not(windows))]
const EXE_SUFFIX: &str = "";

struct ToolSearch<'a> {
    exe: std::path::PathBuf,
    blaze_home: Option<&'a str>,
    user_home: Option<&'a str>,
    path_env: Option<&'a str>,
}

impl<'a> ToolSearch<'a> {
    fn read(env: Option<&'a Env>) -> Result<Self, ToolDispatchError> {
        let exe = std::env::current_exe().map_err(|error| {
            ToolDispatchError::UsageText(format_usage_text(&format_args!("locating blaze for sibling lookup: {error}")))
        })?;
        let blaze_home = blaze_home(env)?;
        let user_home = if blaze_home.is_none() { user_home(env)? } else { None };
        Ok(Self { exe, blaze_home, user_home, path_env: env_var(env, "PATH")? })
    }

    fn exe_path(&self) -> Result<&str, ToolDispatchError> {
        self.exe.to_str().ok_or_else(|| ToolDispatchError::Text { what: "blaze executable path is not UTF-8 during sibling lookup" })
    }
}

/// Skip directories and non-executable files. On a probe error other than absence, try the
/// exact path so exec/spawn reports the OS refusal instead of running a lower-priority tool.
fn executable(candidate: &str) -> bool {
    let metadata = match std::fs::metadata(candidate) {
        Ok(metadata) => metadata,
        Err(error) => return !matches!(error.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory),
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn dispatch_external(
    cx: &Cx,
    args: &Args,
    env: Option<&Env>,
    err: &Out,
    heap: &'static Heap,
) -> Result<Option<Status>, ToolDispatchError> {
    let Some(sub) = args.get(1).filter(|word| valid_subcommand(word)) else {
        return Ok(None);
    };
    let search = ToolSearch::read(env)?;
    let path = match resolve_external_with(
        sub,
        Some(search.exe_path()?),
        search.blaze_home,
        search.user_home,
        search.path_env,
        EXE_SUFFIX,
        executable,
        heap.alloc(),
    ) {
        Ok(path) => path,
        Err(searched) => {
            if let Err(error) = blaze_cli_spec::clap_app::command()
                .try_get_matches_from(["blaze", sub])
            {
                err.write_all(cx, error.to_string().as_bytes())?;
            }
            err.line(cx, format_args!(
                "`blaze-{sub}` was not found beside `blaze`, in the Blaze home bin directory or on PATH{searched}"
            ))?;
            return Ok(Some(Status::FAILED));
        }
    };
    let mut cmd = Command::new(path.as_str());
    cmd.args(args.each().skip(2));
    exec_or_spawn_inherited(cx, cmd, err).map(Some)
}

fn exec_or_spawn_inherited(
    cx: &Cx,
    mut cmd: Command,
    err: &Out,
) -> Result<Status, ToolDispatchError> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        let exec_err = cmd.exec();
        let bin_path = cmd.get_program().to_string_lossy();
        err.line(
            cx,
            format_args!("error: failed to exec sibling binary `{bin_path}`: {exec_err}"),
        )?;
        Ok(Status::FAILED)
    }

    #[cfg(not(unix))]
    {
        cmd.stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        match cmd.status() {
            Ok(status) => match status.code() {
                Some(code) => match u8::try_from(code) {
                    Ok(byte) => Ok(Status(byte)),
                    // Windows process codes have 32 bits, whereas bstd Status has eight.
                    Err(_) => {
                        err.line(cx, format_args!("sibling tool exited with status {code}, outside Blaze's 8-bit status range"))?;
                        Ok(Status::FAILED)
                    }
                },
                None => Err(ToolDispatchError::Text { what: "sibling process ended without an exit code" }),
            },
            Err(spawn_err) => {
                let bin_path = cmd.get_program().to_string_lossy();
                err.line(
                    cx,
                    format_args!("error: failed to launch sibling binary `{bin_path}`: {spawn_err}"),
                )?;
                Ok(Status::FAILED)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Args, resolve_external_with};
    use crate::parse_util::external_candidate;

    #[test]
    fn only_valid_unregistered_names_can_reach_external_dispatch() {
        use blaze_cli_spec::blaze_app::BLAZE_APP;
        for spec in BLAZE_APP.subcommands {
            assert!(!external_candidate(spec.name));
            for &alias in spec.aliases {
                assert!(!external_candidate(alias));
            }
        }
        for renamed in BLAZE_APP.renamed {
            assert!(!external_candidate(renamed.old));
        }
        for sub in ["", "../foo", "--foo", "help", "daemon", "status"] {
            assert!(!external_candidate(sub));
        }
        let raw = ["blaze", "third_party-2", "--", "a b"];
        assert!(external_candidate(raw[1]));
        let alloc = blaze_own::testing::heap().shared();
        let args = Args::from_list(bstd::args::ArgList::from_slices_in(&raw, alloc));
        assert!(args.each().skip(2).eq(raw[2..].iter().copied()));
    }

    #[test]
    fn external_path_miss_reports_all_candidates_and_rejects_invalid_tokens() -> Result<(), &'static str> {
        let alloc = blaze_own::testing::heap().alloc();
        for sub in ["../foo", "--foo", "", "external-ok"] {
            let Err(searched) = resolve_external_with(
                sub, Some("/out/blaze"), Some("/home"), None, Some("/bin:/out:/bin::"), "", |_| false, alloc,
            ) else {
                return Err("external command resolved despite no matching candidate");
            };
            if sub == "external-ok" {
                assert_eq!(searched.paths.len(), 3);
                assert_eq!(searched.paths[2].as_str(), "/bin/blaze-external-ok");
            } else {
                assert!(searched.paths.is_empty());
            }
        }
        Ok(())
    }

}
