//! Runs a native build script with an explicit environment (cargo's, with the
//! real folders in place of the key's, and the pinned C toolchain's from
//! [`blaze_build_script::toolchain::c_env`]), bounded output and a deadline.
//! What it leaves becomes the same outputs record a wasm script's run gives ([`Outputs`]):
//!
//! - its standard output with the real `OUT_DIR` and package folder written as the key's
//!   (`/target/debug/build/<name>-<config>/out`, `/package` or `/workspace/<dir>`), so every run of one key gives
//!   the same bytes (rule 25);
//! - every file it left under `OUT_DIR`, but clang's `-MD` dependency files, as a stored file
//!   of the record (name, length, mode, SHA-256), its bytes streamed into private staging
//!   and hashed in the same pass, never held ([`store_out_dir`]: librocksdb-sys leaves an
//!   810 MB archive);
//! - the `-MD` dependency files read into the headers read (each sysroot file's path under the
//!   sysroot and the SHA-256 of its bytes, [`headers_digest`]) and removed: they hold real
//!   paths.
//!
//! Output publication pins native folders and files by handle. A non-zero exit is
//! a typed failure with the end of its standard error; it is never tried again as wasm (rule 3).

use core::time::Duration;
use std::{path::Path, time::Instant};

use blaze_build_script::{
    Env, fact_shim,
    host_tools::{self, HostTool},
    instr::OutputLimits,
    key::RunLimits,
    outputs::{FileLimits, FileMode, Outputs},
    toolchain::{CInputs, Sysroot, c_env, depfile_reads, headers_digest, map_paths},
};
use blaze_core::linked::Exit;
use blaze_ids::ContentId;
use std::{string::String as CapString, vec::Vec as CapVec};

use blaze_roots::{Digest, Mount, Root, RootId, RootKind};

#[derive(Debug)]
pub(crate) struct Captured {
    pub exit: blaze_core::linked::Exit,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug)]
pub enum CaptureError {
    Io(std::io::Error),
    Stream { stdout: bool, most: usize },
    Deadline,
}

impl core::fmt::Display for CaptureError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "{e}"),
            Self::Stream { stdout, most } => {
                write!(f, "{} exceeds {most} bytes", if *stdout { "stdout" } else { "stderr" })
            }
            Self::Deadline => f.write_str("child exceeded its deadline"),
        }
    }
}

pub(crate) fn run_captured(
    command: &mut std::process::Command,
    deadline: Duration,
    stdout_max: usize,
    stderr_max: usize,
) -> Result<Captured, CaptureError> {
    run_captured_with(command, deadline, stdout_max, stderr_max, None)
}

pub(crate) fn run_confined(
    command: &mut std::process::Command,
    deadline: Duration,
    stdout_max: usize,
    stderr_max: usize,
    policy: &crate::confinement::Policy<'_>,
) -> Result<Captured, CaptureError> {
    run_captured_with(command, deadline, stdout_max, stderr_max, Some(policy))
}

fn run_captured_with(
    command: &mut std::process::Command,
    deadline: Duration,
    stdout_max: usize,
    stderr_max: usize,
    policy: Option<&crate::confinement::Policy<'_>>,
) -> Result<Captured, CaptureError> {
    use std::{
        io::Read as _,
        process::Stdio,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    let prepared = policy
        .map(|p| crate::confinement::attach(command, p))
        .transpose()
        .map_err(CaptureError::Io)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(CaptureError::Io)?;
    drop(prepared);
    let read = |pipe: Box<dyn std::io::Read + Send>, most: usize| {
        let overflow = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&overflow);
        let task = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.take(most.saturating_add(1) as u64).read_to_end(&mut bytes)?;
            flag.store(bytes.len() > most, Ordering::Release);
            Ok::<_, std::io::Error>(bytes)
        });
        (overflow, task)
    };
    let stdout = read(Box::new(child.stdout.take().expect("piped stdout")), stdout_max);
    let stderr = read(Box::new(child.stderr.take().expect("piped stderr")), stderr_max);
    let started = Instant::now();
    let kill = |child: &mut std::process::Child| {
        #[cfg(unix)]
        let _ = rustix::process::kill_process_group(
            rustix::process::Pid::from_child(&*child),
            rustix::process::Signal::KILL,
        );
        let _ = child.kill();
        let _ = child.wait();
    };
    let status = loop {
        if stdout.0.load(Ordering::Acquire) || stderr.0.load(Ordering::Acquire) {
            let over_stdout = stdout.0.load(Ordering::Acquire);
            kill(&mut child);
            return Err(CaptureError::Stream {
                stdout: over_stdout,
                most: if over_stdout { stdout_max } else { stderr_max },
            });
        }
        let status = match child.try_wait() {
            Ok(status) => status,
            Err(e) => {
                kill(&mut child);
                return Err(CaptureError::Io(e));
            }
        };
        if status.is_some() && stdout.1.is_finished() && stderr.1.is_finished() {
            break status.expect("checked status");
        }
        if started.elapsed() >= deadline {
            kill(&mut child);
            return Err(CaptureError::Deadline);
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let stdout = stdout
        .1
        .join()
        .map_err(|_| CaptureError::Io(std::io::Error::other("stdout reader panicked")))?
        .map_err(CaptureError::Io)?;
    let stderr = stderr
        .1
        .join()
        .map_err(|_| CaptureError::Io(std::io::Error::other("stderr reader panicked")))?
        .map_err(CaptureError::Io)?;
    if stdout.len() > stdout_max {
        return Err(CaptureError::Stream { stdout: true, most: stdout_max });
    }
    if stderr.len() > stderr_max {
        return Err(CaptureError::Stream { stdout: false, most: stderr_max });
    }
    #[cfg(unix)]
    let exit = {
        use std::os::unix::process::ExitStatusExt as _;
        match status.signal() {
            Some(sig) => blaze_core::linked::Exit::Signaled(sig),
            None => blaze_core::linked::Exit::Exited(status.code().unwrap_or(1)),
        }
    };
    #[cfg(not(unix))]
    let exit = blaze_core::linked::Exit::Exited(status.code().unwrap_or(1));
    Ok(Captured { exit, stdout, stderr })
}

/// A confined workspace file list for certifying a native build script's reads: instead of
/// granting the whole package or workspace subtree, `workspace` is mounted as a
/// [`RootKind::Package`] whose only admitted paths are `files` (relative to `workspace`),
/// enforced file-by-file by the OS confinement (macOS Seatbelt literal rules / Linux Landlock).
#[derive(Clone, Copy, Debug)]
pub struct ConfinedFiles<'s> {
    pub workspace: &'s str,
    pub files: &'s [&'s str],
}

/// One script to run.
#[derive(Clone, Copy, Debug)]
pub struct NativeScript<'s> {
    /// The run's key (`native_unit`'s base key: the script, its package, its producers' views,
    /// the pins). While it is the same, nothing beneath a folder the run reads changes, so it
    /// names each read folder as a tree root and the program (D177: `RootKind::Tree`).
    pub key: ContentId,
    /// The script's host binary, canonical.
    pub program: &'s str,
    /// The C toolchain and folders: `c.package` is the copied package folder, `c.out_dir` an
    /// empty `OUT_DIR`, both canonical.
    pub c: CInputs<'s>,
    /// cargo's environment as the key holds it ([`blaze_build_script::env`]).
    pub env: &'s Env,
    /// More folders it reads, read-only: its `links` dependencies' trees as laid for this run
    /// ([`crate::script_sandbox::dep_mount::native::lay`], brief N8).
    pub reads: &'s [&'s str],
    /// More real folders its output may name, each with the text its record keeps instead (the
    /// laid trees, written as the wasm sight names them, brief N8): no path of this run is kept.
    pub shown: &'s [(&'s str, &'s str)],
    /// The host tools it is granted (D71, [`blaze_build_script::host_tools::granted`]), each
    /// `path` the resolved real path: started by a `PATH` of exactly their folders, read and
    /// executed, their `reads` read-only. Empty for nearly every script.
    pub host_tools: &'s [HostTool<'s>],
    /// D112 interim (brief N7): the run's fact shim folder ([`crate::native_facts::prepare`]):
    /// its `bin/` first on `PATH` (so `sw_vers` and `pkg-config` are answered from the pins and
    /// never reach the machine's tools), the shim granted execute, the folder read, its `log/`
    /// the one part written. `None` only in an example whose script asks no fact; a spawned
    /// probe then finds no program, as before.
    pub facts: Option<&'s crate::native_facts::ShimRun>,
    /// The command's jobserver ([`crate::jobserver`]): the run is told `NUM_JOBS` the workers
    /// and `CARGO_MAKEFLAGS` naming its fifo, granted read and write, and lent it for the run.
    /// `None` only in an example or test of something else: `NUM_JOBS` `1`, no jobserver. A
    /// command always gives one (`NativeSetting::jobs`).
    pub jobs: Option<&'s crate::jobserver::Jobserver>,
    /// When `Some`, omits `c.package` from tree-root grants and instead mounts `workspace` as a
    /// [`RootKind::Package`] admitting only `files` (used to certify exact workspace reads).
    pub confined: Option<ConfinedFiles<'s>>,
    pub limits: RunLimits,
    pub deadline: Duration,
    /// The home's file area (`<store>/build-script/files`, canonical, made): where each file
    /// the script leaves in `OUT_DIR` goes, by digest ([`store_out_dir`]).
    pub files: &'s str,
    /// Reusable filesystem-root capability opened once per command (`record::open_fs_root`),
    /// shared across all build scripts so no nested `Io::native` / `io_uring` ring is created.
    pub fs_root: &'s Path,
}

/// What one run made.
#[derive(Debug)]
pub struct NativeScriptRun {
    pub outputs: Outputs,
    /// The raw `cargo:rerun-if-changed=` / `cargo::rerun-if-changed=` paths printed by the
    /// script (before path remapping), used only as candidate hints for confined certification.
    pub rerun_if_changed: Vec<String>,
    /// Environment variables explicitly watched by Cargo's build-script contract.
    pub rerun_if_env_changed: Vec<String>,
    /// The digest of the sysroot headers its compiles read, and how many.
    pub headers: ContentId,
    pub headers_read: usize,
    /// Files its compiles read outside the sysroot and the package (the toolchain's own
    /// headers are not listed by `-MD`): none expected.
    pub other_reads: usize,
    pub stderr: Vec<u8>,
    pub wall: Duration,
}

/// Why a native run gave no record; each names the script.
#[derive(Debug)]
pub enum NativeScriptError {
    Refused {
        program: std::string::String,
        fault: CaptureError,
    },
    /// The world the run is started from offers no `capability` (a host, its spawner, a clock).
    NoHost {
        program: std::string::String,
        capability: &'static str,
    },
    /// The script ran to an end that was not exit 0. `exit` is how it ended (a status, or the
    /// signal that killed it); `stderr` and `stdout` the ends of its streams.
    Failed {
        program: std::string::String,
        exit: Exit,
        stderr: std::string::String,
        stdout: std::string::String,
    },
    Output {
        program: std::string::String,
        why: std::string::String,
    },
    Files {
        folder: std::string::String,
        why: std::string::String,
    },
    /// The script's environment lacks a variable cargo always sets for a build script (D96 P5:
    /// never shown as a default root).
    MissingVar {
        program: std::string::String,
        name: &'static str,
    },
    /// The command's jobserver could not lend the run or take its tokens back.
    Jobs {
        program: std::string::String,
        error: crate::jobserver::JobserverError,
    },
    /// The script left something in `OUT_DIR` that is not a plain file or a folder (a link, a
    /// socket): the record holds files only, and a link's target is not the script's output.
    NotAFile {
        folder: std::string::String,
        name: std::string::String,
        kind: std::fs::FileType,
    },
    /// A kept file in `OUT_DIR` embeds a host sysroot or linker path (e.g. a Nix store `RPATH` or
    /// `PT_INTERP`), which would violate key/output path-independence (Rule 25).
    HostPath {
        file: std::string::String,
        host: std::string::String,
    },
}

impl core::fmt::Display for NativeScriptError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            NativeScriptError::Refused { program, fault } => {
                write!(f, "{program}: the native build script could not run: {fault}")
            }
            NativeScriptError::NoHost { program, capability } => {
                write!(
                    f,
                    "{program}: the world a native build script is started from offers no `{capability}` (rule 9: nothing runs then)"
                )
            }
            NativeScriptError::Failed { program, exit, stderr, stdout } => {
                write!(f, "{program}: the native build script ")?;
                match *exit {
                    Exit::Exited(code) => write!(f, "exited with status {code}")?,
                    Exit::Signaled(signal) => {
                        write!(f, "was killed by signal {signal} ({})", signal_name(signal))?
                    }
                }
                write!(f, " (not retried as wasm, rule 3)")?;
                if stderr.is_empty() {
                    write!(f, "; its standard error is empty")?;
                } else {
                    write!(f, "; its standard error ends:\n{stderr}")?;
                }
                if !stdout.is_empty() {
                    write!(f, "\nits standard output ends:\n{stdout}")?;
                }
                Ok(())
            }
            NativeScriptError::Output { program, why } => {
                write!(f, "{program}: its outputs: {why}")
            }
            NativeScriptError::Files { folder, why } => write!(f, "{folder}: {why}"),
            NativeScriptError::MissingVar { program, name } => {
                write!(
                    f,
                    "{program}: the build script's environment has no `{name}`, which cargo always sets for a build script (decision D96: no default root is shown)"
                )
            }
            NativeScriptError::Jobs { program, error } => write!(f, "{program}: {error}"),
            NativeScriptError::NotAFile { folder, name, kind } => write!(
                f,
                "{folder}/{name}: the build script left a {kind:?} in OUT_DIR, not a file or a folder; its outputs record holds files only (a link's target is not its output), so it is refused (rule 3)"
            ),
            NativeScriptError::HostPath { file, host } => {
                f.write_str("kept output `")?;
                f.write_str(file)?;
                f.write_str("` in OUT_DIR embeds host path `")?;
                f.write_str(host)?;
                f.write_str("` (rule 25: equal inputs, equal bytes)")
            }
        }
    }
}

impl core::error::Error for NativeScriptError {}

/// The name of `signal` on this host, for a killed script's message.
#[cfg(unix)]
fn signal_name(signal: i32) -> &'static str {
    use libc::{
        SIGABRT, SIGBUS, SIGILL, SIGKILL, SIGPIPE, SIGSEGV, SIGSYS, SIGTERM, SIGTRAP, SIGXCPU,
    };
    match signal {
        SIGABRT => "SIGABRT: it aborted, or the loader did",
        SIGKILL => "SIGKILL: the kernel or a sandbox killed it, or its group's kill",
        SIGSEGV => "SIGSEGV",
        SIGBUS => "SIGBUS",
        SIGILL => "SIGILL",
        SIGTRAP => "SIGTRAP",
        SIGSYS => "SIGSYS: a system call the confinement refuses",
        SIGXCPU => "SIGXCPU: its CPU limit",
        SIGTERM => "SIGTERM",
        SIGPIPE => "SIGPIPE",
        _ => "another signal",
    }
}

/// The name of `signal` on non-Unix hosts.
#[cfg(not(unix))]
fn signal_name(_signal: i32) -> &'static str {
    "signal"
}

/// The primary sysroot directory granted read-only to the sandbox: on `Sysroot::LinuxHost` this
/// is narrowed to `<sysroot>/include` (never blanket `/usr` or unhashed sibling directories) so
/// Landlock read grants match `resolve_linux_sysroot`'s `sdk_digest` 1:1 (Rule 21).
fn sysroot_primary_read(c: &CInputs<'_>) -> CapString {
    let mut out = CapString::from(c.sysroot);
    if c.sysroot_kind == Sysroot::LinuxHost {
        out.push_str("/include");
    }
    out
}

/// The `OUT_DIR` and `CARGO_MANIFEST_DIR` the script is shown (what its outputs' real folders
/// are mapped back to), each from its environment; a missing one is refused by name (rule 3).
fn shown_folders<'e>(env: &'e Env, program: &str) -> Result<(&'e str, &'e str), NativeScriptError> {
    let missing =
        |name: &'static str| NativeScriptError::MissingVar { program: program.to_owned(), name };
    let out = env.get("OUT_DIR").ok_or_else(|| missing("OUT_DIR"))?;
    let package = env.get("CARGO_MANIFEST_DIR").ok_or_else(|| missing("CARGO_MANIFEST_DIR"))?;
    Ok((out, package))
}

#[cfg(test)]
mod d96_tests {
    use blaze_build_script::Env;
    use blaze_build_script::toolchain::{CInputs, Shelf, Sysroot};

    use super::{NativeScriptError, shown_folders};

    fn env(pairs: &[(&str, &str)]) -> Env {
        let mut vars = Vec::new();
        for &(n, v) in pairs {
            vars.push((String::from(n), String::from(v)));
        }
        vars.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        Env { vars }
    }

    /// D96 P5: cargo always sets `OUT_DIR` and `CARGO_MANIFEST_DIR` for a build script (the
    /// cargo book, "Environment variables Cargo sets for build scripts"); an environment
    /// without one is refused naming it and the script, never shown `/out` or `/workspace`.
    /// Prints nothing; passes.
    #[test]
    fn a_missing_manifest_dir_or_out_dir_is_refused_by_name() {
        let full =
            env(&[("CARGO_MANIFEST_DIR", "/package"), ("OUT_DIR", "/target/debug/build/x-0/out")]);
        assert_eq!(
            shown_folders(&full, "build-script-build").map_err(|e| e.to_string()),
            Ok(("/target/debug/build/x-0/out", "/package"))
        );
        let no_dir = env(&[("OUT_DIR", "/o")]);
        assert!(matches!(
            shown_folders(&no_dir, "s"),
            Err(NativeScriptError::MissingVar { name: "CARGO_MANIFEST_DIR", .. })
        ));
        let no_out = env(&[("CARGO_MANIFEST_DIR", "/package")]);
        assert!(matches!(
            shown_folders(&no_out, "s"),
            Err(NativeScriptError::MissingVar { name: "OUT_DIR", .. })
        ));
    }

    #[test]
    fn linux_sysroot_primary_read_narrows_fhs_and_nixos_to_include() {
        let make = |sysroot_kind, sysroot| CInputs {
            shelf: Shelf { dir: "/h/shelf", clang_major: "23" },
            sysroot_kind,
            sysroot,
            sysroot_extra_reads: &[],
            linux_clang_cfg: None,
            out_dir: "/h/out",
            package: "/h/pkg",
            seen: blaze_expand::seen::SeenRoot::Package,
            macos_min: "11.0",
        };
        let primary = |kind, sdk| super::sysroot_primary_read(&make(kind, sdk));
        assert_eq!(primary(Sysroot::LinuxHost, "/usr").as_str(), "/usr/include");
        assert_eq!(
            primary(Sysroot::LinuxHost, "/nix/store/abc-glibc-dev").as_str(),
            "/nix/store/abc-glibc-dev/include"
        );
        assert_eq!(
            primary(Sysroot::MacosSdk, "/Applications/Xcode.app/SDKs/MacOSX.sdk").as_str(),
            "/Applications/Xcode.app/SDKs/MacOSX.sdk"
        );
    }
}

/// One entry under a folder as its walk listed it (name, kind, length, execute bit): nothing
/// of it read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    /// Relative to the folder, `/`-separated.
    pub name: std::string::String,
    pub kind: std::fs::FileType,
    pub len: u64,
    pub executable: bool,
}

/// Per-script scratch directory created inside `OUT_DIR` and exported as `TMPDIR` (and
/// `TMPPREFIX=<OUT_DIR>/.blaze-tmp/zsh` for zsh heredocs, Issue #723). Skipped by output walks
/// and removed after the script exits so temp files never pollute stored build-script outputs.
pub(crate) const BLAZE_TMP_DIR: &str = ".blaze-tmp";
const TREE_ENTRY_BITS: u32 = 18;
const MAX_TREE_ENTRIES: usize = 1 << TREE_ENTRY_BITS;
const MAX_TREE_FOLDERS: usize = 32768;
const MAX_TREE_DEPTH: usize = 64;

/// Workspace walk. Skip generated trees and VCS metadata at every level.
pub fn listed_under(root: &Path, folder: &str) -> Result<Vec<Listed>, NativeScriptError> {
    list_files(root, folder, false, |path| {
        !matches!(path.rsplit('/').next(), Some("target" | ".blaze" | ".git" | BLAZE_TMP_DIR))
    })
}

/// Include empty directories and every subtree in the checkout's served root listing.
/// Only the root hides .blaze and a cargo-tagged target. Nested names are ordinary inputs.
pub(crate) fn listed_workspace_with_dirs(
    root: &Path,
    folder: &str,
    tree: &crate::script_sandbox::Tree,
) -> Result<Vec<Listed>, NativeScriptError> {
    let failed = |why| NativeScriptError::Files { folder: folder.to_owned(), why };
    let Some(crate::script_sandbox::Node::Folder(names)) =
        tree.node("").map_err(|e| failed(e.to_string()))?
    else {
        return Err(failed("missing workspace directory".to_owned()));
    };
    let entries = list_files(root, folder, true, |path| {
        path.contains('/')
            || names.binary_search_by(|(name, _)| name.as_slice().cmp(path.as_bytes())).is_ok()
    })?;
    // A native process can read a link's spelling or descend through a directory
    // link. Neither observation is represented by a file digest at the link name.
    for entry in &entries {
        if !entry.kind.is_dir() && !entry.kind.is_file() {
            return Err(failed(format!(
                "cannot certify workspace entry {} ({:?})",
                entry.name, entry.kind
            )));
        }
    }
    Ok(entries)
}

/// Only the run's own scratch directory is reserved. A script owns every other subtree.
pub(crate) fn listed_under_out_dir(
    root: &Path,
    folder: &str,
) -> Result<Vec<Listed>, NativeScriptError> {
    list_files(root, folder, false, |path| path != BLAZE_TMP_DIR)
}

pub(crate) fn list_files(
    root: &Path,
    folder: &str,
    include_dirs: bool,
    descend: impl Fn(&str) -> bool,
) -> Result<Vec<Listed>, NativeScriptError> {
    use std::os::fd::AsFd as _;
    let failed =
        |why: std::string::String| NativeScriptError::Files { folder: folder.to_owned(), why };
    let mut out = Vec::new();
    let pinned = crate::include_reads::open_root(root).map_err(|e| failed(e.to_string()))?;
    let mut pending = vec![(pinned, std::string::String::new(), 0)];
    let mut folders = 0usize;
    let mut entries = 0usize;
    while let Some((directory, prefix, depth)) = pending.pop() {
        folders += 1;
        if folders > MAX_TREE_FOLDERS || depth > MAX_TREE_DEPTH {
            return Err(failed("directory walk exceeds folder or depth limit".to_owned()));
        }
        for entry in
            rustix::fs::Dir::read_from(directory.as_fd()).map_err(|e| failed(e.to_string()))?
        {
            let entry = entry.map_err(|e| failed(e.to_string()))?;
            let raw_name = entry.file_name().to_bytes();
            if raw_name == b"." || raw_name == b".." {
                continue;
            }
            entries += 1;
            if entries > MAX_TREE_ENTRIES {
                return Err(failed("directory walk exceeds entry limit".to_owned()));
            }
            let name = std::str::from_utf8(raw_name)
                .map_err(|_| failed("non-UTF-8 directory entry".to_owned()))?;
            let rel = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
            let stat = rustix::fs::statat(
                &directory,
                entry.file_name(),
                rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
            )
            .map_err(|e| failed(format!("{rel}: {e}")))?;
            let kind = rustix::fs::FileType::from_raw_mode(stat.st_mode);
            if kind == rustix::fs::FileType::Directory {
                if descend(&rel) {
                    let child = rustix::fs::openat(
                        &directory,
                        entry.file_name(),
                        rustix::fs::OFlags::RDONLY
                            | rustix::fs::OFlags::DIRECTORY
                            | rustix::fs::OFlags::NOFOLLOW
                            | rustix::fs::OFlags::CLOEXEC,
                        rustix::fs::Mode::empty(),
                    )
                    .map_err(|e| failed(format!("{rel}: {e}")))?;
                    let child = std::fs::File::from(child);
                    if include_dirs {
                        out.push(Listed {
                            name: rel.clone(),
                            kind: child.metadata().map_err(|e| failed(e.to_string()))?.file_type(),
                            len: 0,
                            executable: false,
                        });
                    }
                    pending.push((child, rel, depth + 1));
                }
            } else if !include_dirs || descend(&rel) {
                let path = root.join(&rel);
                let meta =
                    std::fs::symlink_metadata(&path).map_err(|e| failed(format!("{rel}: {e}")))?;
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt as _;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                out.push(Listed { name: rel, kind: meta.file_type(), len: meta.len(), executable });
            }
        }
    }
    // Sorted by the paths' bytes, as the outputs record has them (the walk's own order
    // compares part by part).
    out.sort_unstable_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

pub(crate) type TreeWalkError = NativeScriptError;

/// Lists every entry under `root` for cleanup or certification of a whole directory grant.
/// A workspace ignore rule cannot exclude files that a granted directory lets a script read.
pub(crate) fn walk_tree(root: &Path) -> Result<(Vec<CapString>, Vec<CapString>), TreeWalkError> {
    let (mut dirs, mut files) = { (Vec::new(), Vec::new()) };
    for entry in list_files(root, &root.display().to_string(), true, |_| true)? {
        if entry.kind.is_dir() {
            dirs.push(CapString::from(entry.name.as_str()));
        } else {
            files.push(CapString::from(entry.name.as_str()));
        }
    }
    dirs.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
    files.sort_unstable_by(|a, b| a.as_str().cmp(b.as_str()));
    Ok((dirs, files))
}

/// The bytes one read of a stored file's digest takes: one buffer, reused for every chunk of
/// every file.
const CHUNK: usize = 256 << 10;

/// The limit of the arena the digests are streamed through: one chunk with room. A read that
/// needed more stops, naming the arena; nothing grows it.
const DIGEST_ARENA: usize = 1 << 20;

/// What [`store_out_dir`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoredOutputs {
    /// The digest arena's high-water mark, in bytes: the most of the command's memory any
    /// file's bytes took (never more than [`DIGEST_ARENA`]).
    pub peak: usize,
    pub files: usize,
    pub bytes: u64,
    /// Files whose digest the area held already (left where they were).
    pub present: usize,
}

/// Detect a nonempty host path in generated output.
pub(super) fn slice_contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// Scans a streamed chunk (plus the overlap tail from previous chunks) for any forbidden host path
/// needle without buffering the whole file in memory.
fn scan_stream_chunk<'n>(
    data: &[u8],
    forbidden_hosts: &[&'n str],
    max_needle: usize,
    tail: &mut CapVec<u8>,
    bridge: &mut CapVec<u8>,
) -> Option<&'n str> {
    if max_needle == 0 || data.is_empty() {
        return None;
    }
    for &host in forbidden_hosts {
        if slice_contains(data, host.as_bytes()) {
            return Some(host);
        }
    }
    let keep = max_needle.saturating_sub(1);
    if keep > 0 && !tail.is_empty() {
        bridge.clear();
        bridge.extend_from_slice(tail.as_slice());
        let take = data.len().min(keep);
        if let Some(prefix) = data.get(..take) {
            bridge.extend_from_slice(prefix);
        }
        for &host in forbidden_hosts {
            if slice_contains(bridge.as_slice(), host.as_bytes()) {
                return Some(host);
            }
        }
    }
    if keep > 0 {
        if data.len() >= keep {
            tail.clear();
            if let Some(suffix) = data.get(data.len() - keep..) {
                tail.extend_from_slice(suffix);
            }
        } else {
            tail.extend_from_slice(data);
            if tail.len() > keep {
                let drop = tail.len() - keep;
                tail.as_mut_slice().copy_within(drop.., 0);
                tail.truncate(keep);
            }
        }
    }
    None
}

/// Ephemeral per-run fact-shim paths handed to the build script in `RUSTC` / `CARGO` / `PATH`,
/// normalized back to their canonical keyed spellings (`"rustc"`, `"cargo"`, `"/blaze/facts"`)
/// in stdout directives so scripts echoing `RUSTC` (like `blaze-std/build.rs`) produce
/// path-independent deterministic outputs across runs and confined certification (Rule 25).
#[derive(Clone, Copy, Default)]
struct FactStdoutPaths<'a> {
    rustc: Option<&'a str>,
    cargo: Option<&'a str>,
    facts_folder: Option<&'a str>,
}

/// Builds the `(host, shown)` path-rewrite pairs applied to native build-script stdout (Rule 25).
/// Laid dependency trees come first, then `OUT_DIR`, package, and ephemeral fact-shim paths
/// (`RUSTC`/`CARGO`/fact folder), then on `Sysroot::LinuxHost` any host-specific C toolchain /
/// sysroot / staged `clang.cfg` directories (longest first) so scripts echoing `RUSTC`, `CARGO`,
/// `CC`, `CXX`, `AR`, `LIBCLANG_PATH`, `CCC_OVERRIDE_OPTIONS`, or `BINDGEN_EXTRA_CLANG_ARGS` into
/// `cargo:` directives emit stable host-independent paths.
fn build_stdout_pairs<'s>(
    shown: &[(&'s str, &'s str)],
    c: &CInputs<'s>,
    linux_cfg_dir: Option<&'s str>,
    fact_paths: FactStdoutPaths<'s>,
    shown_out: &'s str,
    shown_package: &'s str,
) -> Vec<(&'s str, &'s str)> {
    let mut pairs = Vec::new();
    pairs.extend_from_slice(shown);
    pairs.push((c.out_dir, shown_out));
    pairs.push((c.package, shown_package));
    // Rewrite specific shim executables (`<facts>/bin/rustc`, `<facts>/bin/cargo`, or staged
    // pinned-rustc) BEFORE the shorter `facts_folder` prefix so `RUSTC`/`CARGO` echo back to
    // their canonical keyed spellings (`blaze_build_script::env`: `"rustc"` / `"cargo"`).
    if let Some(rustc) = fact_paths.rustc.filter(|path| !path.is_empty()) {
        pairs.push((rustc, "rustc"));
    }
    if let Some(cargo) = fact_paths.cargo.filter(|path| !path.is_empty()) {
        pairs.push((cargo, "cargo"));
    }
    if let Some(folder) = fact_paths.facts_folder.filter(|path| !path.is_empty()) {
        pairs.push((folder, "/blaze/facts"));
    }
    if matches!(c.sysroot_kind, Sysroot::LinuxHost | Sysroot::Pinned { .. }) {
        let mut host_pairs: Vec<(&str, &str)> = Vec::new();
        if let Some(cfg_dir) = linux_cfg_dir.filter(|path| !path.is_empty()) {
            host_pairs.push((cfg_dir, "/cfg"));
        }
        if !c.shelf.dir.is_empty() {
            host_pairs.push((c.shelf.dir, "/toolchain/clang"));
        }
        if c.sysroot != "/usr" && !c.sysroot.is_empty() {
            host_pairs.push((c.sysroot, "/sdk"));
        }
        for extra in c.sysroot_extra_reads {
            if *extra != "/usr" && !extra.is_empty() && !host_pairs.iter().any(|(h, _)| h == extra)
            {
                host_pairs.push((*extra, "/sdk-extra"));
            }
        }
        pairs.extend_from_slice(host_pairs.as_slice());
    }
    // map_paths takes the first match. A workspace can contain the run's work
    // directory, including the fact shim, compiler configuration and OUT_DIR.
    pairs.as_mut_slice().sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    pairs
}

/// Host-specific path prefixes forbidden in kept `OUT_DIR` files on `Sysroot::LinuxHost` so
/// path-independent keys can never cache machine-specific C toolchain, `clang.cfg`, or Nix/host
/// sysroot paths (Rule 25).
fn build_forbidden_hosts<'s>(c: &CInputs<'s>, linux_cfg_dir: Option<&'s str>) -> Vec<&'s str> {
    let mut forbidden_hosts = Vec::new();
    if matches!(c.sysroot_kind, Sysroot::LinuxHost | Sysroot::Pinned { .. }) {
        if !c.shelf.dir.is_empty() {
            forbidden_hosts.push(c.shelf.dir);
        }
        if let Some(cfg_dir) =
            linux_cfg_dir.filter(|dir| !dir.is_empty() && !forbidden_hosts.contains(dir))
        {
            forbidden_hosts.push(cfg_dir);
        }
        if c.sysroot != "/usr" && !c.sysroot.is_empty() && !forbidden_hosts.contains(&c.sysroot) {
            forbidden_hosts.push(c.sysroot);
        }
        for extra in c.sysroot_extra_reads {
            if *extra != "/usr" && !extra.is_empty() && !forbidden_hosts.contains(extra) {
                forbidden_hosts.push(*extra);
            }
        }
    }
    forbidden_hosts
}

/// Each file of `listed` (as [`listed_under_out_dir`] gave them for `out_dir`) taken into `outputs`
/// as a stored file (name, length, mode, SHA-256), its bytes put in the home's file area
/// `area` at `<area>/<sha256 hex>` (`blaze_build_script::outputs::FILE_AREA` under the
/// store).
///
/// Native publication streams one [`CHUNK`] at a time from one confined handle into
/// exclusive staging in the area. Only the staged inode can become the digest name.
/// The original stays in the run folder for normal cleanup. A link, or
/// anything else that is not a plain file, is refused by name: its target is not an output
/// the record can hold. No length is limited; the count of files is (`limits.files`).
///
/// `out_dir` and `area` are canonical and `area` exists.
pub fn store_out_dir(
    fs_root: &Path,
    out_dir: &str,
    area: &str,
    listed: &[Listed],
    outputs: &mut Outputs,
    limits: FileLimits,
) -> Result<StoredOutputs, NativeScriptError> {
    store_out_dir_checked(fs_root, out_dir, area, listed, outputs, limits, &[])
}

fn store_out_dir_checked(
    fs_root: &Path,
    out_dir: &str,
    area: &str,
    listed: &[Listed],
    outputs: &mut Outputs,
    limits: FileLimits,
    forbidden_hosts: &[&str],
) -> Result<StoredOutputs, NativeScriptError> {
    if listed.is_empty() {
        return Ok(StoredOutputs { peak: 0, files: 0, bytes: 0, present: 0 });
    }
    let failed =
        |why: std::string::String| NativeScriptError::Files { folder: out_dir.to_owned(), why };
    if listed.len()
        > limits.files.saturating_sub(outputs.files.len()).saturating_sub(outputs.stored.len())
    {
        return Err(failed(format!("OUT_DIR exceeds the limit of {} files", limits.files)));
    }
    use crate::include_reads::{
        open_native, open_relative, open_root, stage_file, verify_unchanged,
    };
    use std::io::{Read, Write};
    let _ = fs_root;
    let pin = |dir: &str| open_root(Path::new(dir)).map_err(|e| failed(format!("{dir}: {e}")));
    let source = pin(out_dir)?;
    let dest = pin(area)?;
    let mut chunk = vec![0u8; CHUNK];
    let max_needle = forbidden_hosts.iter().map(|h| h.len()).max().unwrap_or(0);
    if max_needle > CHUNK {
        return Err(failed(format!("host path exceeds the {CHUNK}-byte scan buffer")));
    }
    let keep = max_needle.saturating_sub(1);
    let (mut tail, mut bridge) =
        { (Vec::with_capacity((keep).min(65_536)), Vec::with_capacity((keep * 2).min(65_536))) };
    let mut stored = StoredOutputs { peak: 0, files: 0, bytes: 0, present: 0 };
    for file in listed {
        if !file.kind.is_file() {
            return Err(NativeScriptError::NotAFile {
                folder: out_dir.to_owned(),
                name: file.name.clone(),
                kind: file.kind,
            });
        }
        let named = |why: std::string::String| failed(format!("{}: {why}", file.name));
        let from = Path::new(&file.name);
        if !from.components().all(|part| matches!(part, std::path::Component::Normal(_))) {
            return Err(named("not a relative output file".to_owned()));
        }
        stored.bytes = stored
            .bytes
            .checked_add(file.len)
            .ok_or_else(|| named("output byte count overflow".to_owned()))?;
        tail.clear();
        let mut scan = |data: &[u8]| -> Result<(), NativeScriptError> {
            let host =
                { scan_stream_chunk(data, forbidden_hosts, max_needle, &mut tail, &mut bridge) };
            if let Some(host) = host {
                return Err(NativeScriptError::HostPath {
                    file: file.name.as_str().into(),
                    host: host.into(),
                });
            }
            Ok(())
        };
        let corrupt =
            |leaf: &str| named(format!("{area}/{leaf}: stored bytes disagree with their digest"));
        let (sha256, present) = {
            let read_error = |e: std::io::Error| named(e.to_string());
            let write_error = |e: std::io::Error| named(format!("{area}: {e}"));
            let input = open_native(&source, from)
                .map_err(read_error)?
                .ok_or_else(|| named("output disappeared".to_owned()))?;
            let buffer = chunk.as_mut_slice();
            let mut stream = |input: std::fs::File, mut stage: Option<&mut std::fs::File>| {
                let before = input.metadata().map_err(read_error)?;
                if before.len() != file.len {
                    return Err(named(format!(
                        "expected {} bytes, found {}",
                        file.len,
                        before.len()
                    )));
                }
                let limit = file
                    .len
                    .checked_add(1)
                    .ok_or_else(|| named("output length overflow".to_owned()))?;
                let mut input = input.take(limit);
                let mut sha = crate::Sha256::new();
                loop {
                    let n = input.read(buffer).map_err(read_error)?;
                    if n == 0 {
                        break;
                    }
                    let data = buffer
                        .get(..n)
                        .ok_or_else(|| named("invalid output read length".to_owned()))?;
                    if let Some(output) = stage.as_mut() {
                        scan(data)?;
                        output.write_all(data).map_err(write_error)?;
                    }
                    sha.update(data);
                }
                verify_unchanged(&input, &before).map_err(read_error)?;
                Ok(sha.finish())
            };
            stage_file(&dest, write_error, |stage| {
                let digest = stream(input, Some(stage))?;
                let leaf = const_hex::display(&digest).to_string();
                if let Some(existing) = open_relative(&dest, &leaf).map_err(write_error)? {
                    if stream(existing, None)? != digest {
                        return Err(corrupt(&leaf));
                    }
                    return Ok((None, (digest, true)));
                }
                Ok((Some(leaf), (digest, false)))
            })?
        };
        if present {
            stored.present += 1;
        }
        let mode = if file.executable { FileMode::Executable } else { FileMode::Plain };
        outputs
            .add_stored(&file.name, file.len, mode, sha256, limits)
            .map_err(|e| named(format!("{e:?}")))?;
        stored.files += 1;
    }
    stored.peak = CHUNK;
    Ok(stored)
}

#[cfg(test)]
mod stored_tests {
    use crate::TestValue as _;
    use std::io::Write as _;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    use blaze_build_script::outputs::OutputsRef;
    use blaze_build_script::outputs::{FileLimits, FileMode, Outputs};
    use blaze_build_script::toolchain::{CInputs, Shelf, Sysroot, c_env, map_paths};
    use blaze_ids::ContentId;
    use std::string::String as CapString;

    use super::{DIGEST_ARENA, NativeScriptError, StoredOutputs, listed_under, store_out_dir};

    #[cfg(unix)]
    #[test]
    fn captured_child_enforces_stream_and_deadline_limits() {
        let mut oversized = std::process::Command::new("/bin/sh");
        oversized.args(["-c", "printf '12345'"]);
        let err = super::run_captured(&mut oversized, Duration::from_secs(5), 4, 4).unwrap_err();
        assert!(matches!(err, super::CaptureError::Stream { stdout: true, most: 4 }));

        let mut slow = std::process::Command::new("/bin/sh");
        slow.args(["-c", "while :; do :; done"]);
        let err = super::run_captured(&mut slow, Duration::from_millis(20), 64, 64).unwrap_err();
        assert!(matches!(err, super::CaptureError::Deadline));
    }

    /// A fresh `<temp>/blaze-scr-<test>-<pid>` with `out` and `files` folders, canonical (the
    /// Mac's temp folder is behind a link), removed by the caller.
    fn folders(test: &str) -> (std::path::PathBuf, std::string::String, std::string::String) {
        let root = std::env::temp_dir().join(format!("blaze-scr-{test}-{}", std::process::id()));
        _ = std::fs::remove_dir_all(&root);
        for dir in ["out", "files"] {
            std::fs::create_dir_all(root.join(dir)).required("a test folder");
        }
        let root = root.canonicalize().required("the folder's real path");
        let text = |dir: &str| root.join(dir).to_str().required("a UTF-8 temp path").to_owned();
        let (out, files) = (text("out"), text("files"));
        (root, out, files)
    }

    fn store(
        out: &str,
        files: &str,
        outputs: &mut Outputs,
    ) -> Result<StoredOutputs, NativeScriptError> {
        let (_io, fs_root) = crate::record::native_fs_root_for_test(super::Path::new(out))
            .map_err(|e| NativeScriptError::Files { folder: out.to_owned(), why: e.to_string() })?;
        let out_dir = crate::record::subdir_for_abs(&fs_root, out)
            .map_err(|e| NativeScriptError::Files { folder: out.to_owned(), why: e.to_string() })?;
        let listed = super::listed_under_out_dir(&out_dir, out)?;
        store_out_dir(&fs_root, out, files, &listed, outputs, FileLimits::DEFAULT)
    }

    #[test]
    fn script_outputs_keep_workspace_names_and_nested_scratch_names() {
        let (root, out, _) = folders("output-walk");
        let expected = [
            ".blaze/gen",
            ".git/metadata",
            "sub/.blaze-tmp/file",
            "sub/target/out.h",
            "target/gen.rs",
        ];
        for name in expected.into_iter().chain([".blaze-tmp/scratch.txt"]) {
            let path = root.join("out").join(name);
            std::fs::create_dir_all(path.parent().required("parent")).required("mkdir");
            std::fs::write(path, b"bytes").required("output");
        }
        let (_io, fs_root) = crate::record::native_fs_root_for_test(&root).required("fs root");
        let dir = crate::record::subdir_for_abs(&fs_root, &out).required("out dir");
        let entries = super::listed_under_out_dir(&dir, &out).required("outputs");
        assert!(entries.iter().map(|file| file.name.as_str()).eq(expected));
        assert!(listed_under(&dir, &out).required("workspace").is_empty());
        std::fs::remove_dir_all(root).required("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn coarse_workspace_reads_refuse_directory_links() {
        use crate::script_sandbox::{RealRoot, Tree};
        let (root, out, _) = folders("workspace-link");
        let checkout = root.join("out");
        std::fs::create_dir(checkout.join("nested")).required("directory");
        let tree = Tree::Dir(RealRoot::resolve(&checkout).required("workspace"));
        let (_io, fs_root) = crate::record::native_fs_root_for_test(&root).required("fs root");
        let dir = crate::record::subdir_for_abs(&fs_root, &out).required("workspace dir");
        let entries =
            super::listed_workspace_with_dirs(&dir, &out, &tree).required("direct subtree");
        assert_eq!(entries[0].name, "nested");
        std::os::unix::fs::symlink("nested", checkout.join("alias")).required("link");
        assert!(super::listed_workspace_with_dirs(&dir, &out, &tree).is_err());
        std::fs::remove_dir_all(root).required("cleanup");
    }

    #[test]
    fn dependency_names_stay_portable_after_normalization() {
        let name = |path: &str| super::dependency_under(std::path::Path::new(path), "/sdk");
        assert_eq!(name("/sdk/lib/../include/a.h").as_deref(), Some("include/a.h"));
        for path in ["/sdk/../a.h", "/sdk/c:foo", "/sdk/a\0.h", "/sdk/a\n.h", "/sdk/a\u{85}.h"] {
            assert_eq!(name(path), None, "{path:?}");
        }
    }

    #[test]
    fn only_injected_clang_depfiles_are_consumed() {
        let (root, out, _) = folders("clang-deps");
        let script = crate::script_sandbox::ScriptRoot::package();
        let c = CInputs {
            shelf: Shelf { dir: "/tools", clang_major: "23" },
            sysroot_kind: Sysroot::LinuxHost,
            sysroot: "/sysroot",
            sysroot_extra_reads: &[],
            linux_clang_cfg: None,
            out_dir: &out,
            package: "/pkg",
            seen: script.seen(),
            macos_min: "14.0",
        };
        let (_io, fs_root) = crate::record::native_fs_root_for_test(&root).required("fs root");
        let dir = crate::record::subdir_for_abs(&fs_root, &out).required("out dir");
        let user: [(&str, &[u8]); 8] = [
            ("binary.d", b"binary.o: /pkg/\xff"),
            ("custom.d", b"other.o: /pkg/foo.c"),
            ("data.d", b"data.o: /pkg-other/foo.c"),
            ("escape.d", b"escape.o: /pkg/../elsewhere/a.c"),
            ("extra.d", b"extra.o: /pkg/foo.c /pkg/a.h\n/pkg/b.h:\n"),
            ("malformed.d", b"malformed.o: /pkg/foo.c /pkg/a.h\n/pkg/a.h::\n"),
            ("second.d", b"second.o: /pkg/foo.c /pkg/a.h\n/pkg/a.h: /pkg/b.h\n"),
            ("user.d", b"module user;"),
        ];
        let path = |name: &str| root.join("out").join(name);
        for (name, bytes) in user {
            std::fs::write(path(name), bytes).required("user file");
        }
        assert!(super::clang_reads(&c, "foo.d", b"./foo.o: /pkg/foo.c\n").is_some());
        let mp = b"foo.o: /pkg/foo.c \\\n /pkg/a.h /pkg/b\\ b.h\n\n/pkg/a.h:\n/pkg/b\\ b.h:\n";
        let reads = super::clang_reads(&c, "foo.d", mp).required("clang -MP rule");
        assert!(reads.iter().map(|word| word.as_str()).eq([
            "/pkg/foo.c",
            "/pkg/a.h",
            "/pkg/b b.h"
        ]));
        std::fs::write(
            path("foo.d"),
            b"foo.o: /pkg/foo.c \\\n  /sysroot/include/stdio.h /elsewhere/x.h\n",
        )
        .required("clang rule");
        let off = super::collect_outputs(&dir, &c, false).required("no -MD");
        assert_eq!(off.kept.len(), user.len() + 1);
        assert!(off.headers.is_empty());
        assert!(path("foo.d").exists());
        let on = super::collect_outputs(&dir, &c, true).required("-MD");
        assert_eq!(on.headers.as_slice(), &[("include/stdio.h".to_owned(), [0; 32])]);
        assert_eq!(on.other_reads, 1);
        assert!(!path("foo.d").exists());
        assert!(on.kept.iter().map(|file| file.name.as_str()).eq(user.map(|(name, _)| name)));
        for (name, bytes) in user {
            assert_eq!(std::fs::read(path(name)).required("preserved"), bytes);
        }
        // A valid-looking rule over the inspection limit must survive too.
        {
            let mut large = std::fs::File::create(path("large.d")).required("large output");
            let rule = b"large.o: /pkg/foo.c";
            large.write_all(rule).required("rule");
            let padding = [b' '; 65536];
            for _ in 0..255 {
                large.write_all(&padding).required("padding");
            }
            large.write_all(&padding[rule.len() - 1..]).required("one byte over");
        }
        let large = super::collect_outputs(&dir, &c, true).required("oversized output");
        assert!(
            large
                .kept
                .iter()
                .any(|file| file.name == "large.d" && file.len == 16 * 1024 * 1024 + 1)
        );
        assert!(path("large.d").exists());
        std::fs::remove_dir_all(root).required("cleanup");
    }

    /// The librocksdb.a stop (an 810 MB archive read whole into a 1 GiB arena): a 64 MiB file,
    /// written here in 1 MiB chunks, is recorded with its length and streamed digest while the
    /// digest arena's HIGH-WATER MARK (`StoredOutputs::peak`, the arena's `used()` after the
    /// last file: the most it ever held) stays under 1 MiB, within 240 s; only the private copy
    /// enters the area. Expected line:
    /// `test native_script::stored_tests::a_64_mib_file_is_stored_through_under_1_mib ... ok`.
    #[test]
    fn a_64_mib_file_is_stored_through_under_1_mib() {
        const MIB: usize = 1 << 20;
        let started = Instant::now();
        let (root, out, files) = folders("big");
        let mut expected = crate::Sha256::new();
        {
            let mut file =
                std::fs::File::create(format!("{out}/librocksdb.a")).required("the big file");
            let mut chunk = vec![0u8; MIB];
            for i in 0..64u32 {
                let salt = i.wrapping_mul(2_654_435_761).to_le_bytes()[0];
                for (at, byte) in chunk.iter_mut().enumerate() {
                    *byte = at.to_le_bytes()[0] ^ salt;
                }
                expected.update(&chunk);
                file.write_all(&chunk).required("a chunk");
            }
        }
        let expected = expected.finish();
        let mut outputs = Outputs::new_in("/target/debug/build/librocksdb-sys-0/out");
        let stored = store(&out, &files, &mut outputs);
        let in_area = std::fs::metadata(format!("{files}/{}", const_hex::display(&expected)))
            .map(|m| m.len());
        let left = std::path::Path::new(&format!("{out}/librocksdb.a")).exists();
        _ = std::fs::remove_dir_all(&root);
        let stored = stored.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(stored.files, 1);
        let expected_len = 64 * u64::try_from(MIB).required("MiB fits a file length");
        assert_eq!(stored.bytes, expected_len);
        assert!(stored.peak > 0, "the digest went through the arena (the check ran)");
        assert!(stored.peak < MIB, "the digest arena's high-water mark is {} bytes", stored.peak);
        assert!(stored.peak <= DIGEST_ARENA);
        let file = outputs.stored_file("librocksdb.a").required("the archive is a stored file");
        assert_eq!((file.len, file.mode, file.sha256), (expected_len, FileMode::Plain, expected));
        assert!(outputs.files.is_empty(), "nothing of it is held inline");
        assert_eq!(in_area.ok(), Some(expected_len), "its bytes are in the area under its digest");
        assert!(left, "the run retains its own inode until cleanup");
        assert!(started.elapsed() < Duration::from_secs(240), "took {:?}", started.elapsed());
    }

    /// Rule 26 and rule 25: a small file and one in a folder are recorded, the record encodes,
    /// opens and lists them back equal, the area holds their bytes equal under their digests,
    /// and a second run from another folder writes the same record bytes (the area already
    /// holding both digests, it leaves them in place). An executable file keeps its bit.
    #[cfg(unix)]
    #[test]
    fn small_files_round_trip_through_the_area() {
        let (root, out, files) = folders("small");
        std::fs::create_dir_all(format!("{out}/sub")).required("a sub folder");
        std::fs::write(format!("{out}/bindings.rs"), b"pub const X: u32 = 1;\n").required("a file");
        std::fs::write(format!("{out}/sub/tool"), b"#!/bin/sh\n").required("a file");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                format!("{out}/sub/tool"),
                std::fs::Permissions::from_mode(0o755),
            )
            .required("its mode");
        }
        let record = |out: &str| {
            let mut outputs = Outputs::new_in("/target/debug/build/x-0/out");
            let stored = store(out, &files, &mut outputs).unwrap_or_else(|e| panic!("{e}"));
            let mut bytes = Vec::new();
            outputs.encode_into(&mut bytes);
            (stored, bytes)
        };
        let (first, bytes) = record(&out);
        let opened = OutputsRef::open(&bytes).required("the record opens");
        let listed: std::vec::Vec<(std::string::String, u64, FileMode, [u8; 32])> =
            opened.stored().map(|f| (f.name.to_owned(), f.len, f.mode, *f.sha256)).collect();
        let area = |sha: &[u8; 32]| {
            std::fs::read(format!("{files}/{}", const_hex::display(sha)))
                .required("the stored file in the area")
        };
        let read_back: std::vec::Vec<std::vec::Vec<u8>> =
            listed.iter().map(|f| area(&f.3)).collect();

        // The same files from a second folder: the same record.
        let again = root.join("out2");
        std::fs::create_dir_all(again.join("sub")).required("a second folder");
        std::fs::write(again.join("bindings.rs"), b"pub const X: u32 = 1;\n").required("a file");
        std::fs::write(again.join("sub/tool"), b"#!/bin/sh\n").required("a file");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                again.join("sub/tool"),
                std::fs::Permissions::from_mode(0o755),
            )
            .required("its mode");
        }
        let (second, bytes_again) = record(again.to_str().required("a UTF-8 path"));
        _ = std::fs::remove_dir_all(&root);

        assert_eq!((first.files, first.present), (2, 0));
        assert_eq!((second.files, second.present), (2, 2), "the area held both digests already");
        assert_eq!(bytes, bytes_again, "two runs from two folders write equal record bytes");
        assert_eq!(
            listed.iter().map(|f| (f.0.as_str(), f.1, f.2)).collect::<std::vec::Vec<_>>(),
            [("bindings.rs", 22, FileMode::Plain), ("sub/tool", 10, FileMode::Executable)]
        );
        assert_eq!(read_back, [b"pub const X: u32 = 1;\n".to_vec(), b"#!/bin/sh\n".to_vec()]);
        let mut sha = crate::Sha256::new();
        sha.update(b"pub const X: u32 = 1;\n");
        assert_eq!(listed[0].3, sha.finish());
    }

    #[cfg(unix)]
    #[test]
    fn area_refuses_equal_length_corruption_and_links_to_the_right_bytes() {
        let (root, out, files) = folders("corrupt-area");
        let source = root.join("out/input");
        std::fs::write(&source, b"abc").required("input");
        let target = std::path::Path::new(&files)
            .join(format!("{}", const_hex::display(&crate::sha256(b"abc"))));
        let try_store = || store(&out, &files, &mut Outputs::new_in("/out"));
        std::fs::write(&target, b"xyz").required("corruption");
        assert!(try_store().is_err());
        std::fs::remove_file(&target).required("remove");
        std::os::unix::fs::symlink(&source, &target).required("link");
        assert!(try_store().is_err());
        std::fs::remove_dir_all(root).required("cleanup");
    }

    /// A link left in `OUT_DIR` is refused naming it (its target is not the script's output);
    /// a folder is walked (the round-trip test stores `sub/tool`).
    #[cfg(unix)]
    #[test]
    fn a_link_in_out_dir_is_refused_by_name() {
        let (root, out, files) = folders("link");
        std::fs::write(format!("{out}/real.h"), b"int x;\n").required("a file");
        std::os::unix::fs::symlink(format!("{out}/real.h"), format!("{out}/alias.h"))
            .required("a link");
        let mut outputs = Outputs::new_in("/target/debug/build/x-0/out");
        let refused = store(&out, &files, &mut outputs);
        _ = std::fs::remove_dir_all(&root);
        let error = refused.expect_err("a link is refused");
        assert!(error.to_string().contains("alias.h"), "the refusal names the link: {error}");
        assert!(
            matches!(&error, NativeScriptError::NotAFile { name, .. } if name == "alias.h"),
            "{error:?}"
        );
    }

    #[test]
    fn an_open_writer_cannot_change_published_bytes() {
        let (root, out, files) = folders("open-writer");
        let mut writer = std::fs::File::create(root.join("out/input")).required("create");
        writer.write_all(b"abc").required("write");
        store(&out, &files, &mut Outputs::new_in("/out")).required("store");
        writer.write_all(b"def").required("append after publication");
        drop(writer);
        let leaf = const_hex::display(&<[u8; 32]>::from(crate::sha256(b"abc"))).to_string();
        assert_eq!(std::fs::read(root.join("files").join(leaf)).required("stored bytes"), b"abc");
        std::fs::remove_dir_all(root).required("cleanup");
    }

    /// Streaming host-path scan rejects any kept `OUT_DIR` file embedding a forbidden host
    /// sysroot/linker path — including a path split across `CHUNK` boundaries — without buffering
    /// the whole file, while clean files pass through unchanged.
    #[test]
    fn store_out_dir_checked_rejects_host_path_across_chunk_boundary() {
        let (root, out, files) = folders("hostpath");
        let needle = "/nix/store/0123456789abcdef-glibc-2.44/lib";
        let split_at = super::CHUNK - 10;
        let mut payload = vec![b'A'; super::CHUNK + 128];
        payload[split_at..split_at + needle.len()].copy_from_slice(needle.as_bytes());
        std::fs::write(format!("{out}/leaked.so"), &payload).required("write leaked.so");

        let (_io, fs_root) = crate::record::native_fs_root_for_test(&root).required("fs root");
        let out_dir = crate::record::subdir_for_abs(&fs_root, &out).required("out dir");
        let listed = listed_under(&out_dir, &out).required("listed");
        let mut outputs = Outputs::new_in("/target/debug/build/x-0/out");
        let err = super::store_out_dir_checked(
            &fs_root,
            &out,
            &files,
            &listed,
            &mut outputs,
            FileLimits::DEFAULT,
            &[needle],
        )
        .expect_err("leaked host path across chunk boundary must be rejected");
        assert!(
            matches!(&err, NativeScriptError::HostPath { file, host } if file == "leaked.so" && host == needle),
            "expected HostPath(leaked.so, {needle}), got {err:?}"
        );

        assert_eq!(
            std::fs::read_dir(&files).required("area").count(),
            0,
            "failed staging cleaned up"
        );

        // Control: removing the leaked file and writing a clean file passes.
        std::fs::remove_file(format!("{out}/leaked.so")).required("rm leaked.so");
        std::fs::write(format!("{out}/clean.a"), b"!<arch>\nclean bytes\n")
            .required("write clean.a");
        let listed_clean = listed_under(&out_dir, &out).required("listed clean");
        let mut clean_out = Outputs::new_in("/target/debug/build/x-0/out");
        let stored = super::store_out_dir_checked(
            &fs_root,
            &out,
            &files,
            &listed_clean,
            &mut clean_out,
            FileLimits::DEFAULT,
            &[needle],
        )
        .unwrap_or_else(|e| panic!("clean file must pass: {e}"));
        _ = std::fs::remove_dir_all(&root);
        assert_eq!(stored.files, 1);
    }

    #[test]
    fn linux_c_env_host_paths_are_normalized_in_stdout_and_rejected_in_kept_out_dir_files() {
        let script_root = crate::script_sandbox::ScriptRoot::package();
        let render_stdout =
            |shelf_dir: &str, sysroot: &str, cfg_dir: &str, out_dir: &str, pkg_dir: &str| {
                let cfg_file = format!("{cfg_dir}/clang.cfg");
                let c = CInputs {
                    shelf: Shelf { dir: shelf_dir, clang_major: "23" },
                    sysroot_kind: Sysroot::LinuxHost,
                    sysroot,
                    sysroot_extra_reads: &[],
                    linux_clang_cfg: Some(cfg_file.as_str()),
                    out_dir,
                    package: pkg_dir,
                    seen: script_root.seen(),
                    macos_min: "14.0",
                };
                let env = c_env(&c);
                let mut raw = std::string::String::new();
                for (k, v) in env.iter() {
                    if matches!(
                        k.as_str(),
                        "CC" | "CXX"
                            | "AR"
                            | "LIBCLANG_PATH"
                            | "CCC_OVERRIDE_OPTIONS"
                            | "BINDGEN_EXTRA_CLANG_ARGS"
                    ) {
                        raw.push_str(&format!("cargo:rustc-env={}={}\n", k.as_str(), v.as_str()));
                    }
                }
                let pairs = {
                    super::build_stdout_pairs(
                        &[],
                        &c,
                        Some(cfg_dir),
                        super::FactStdoutPaths::default(),
                        "/out",
                        "/package",
                    )
                };
                let mapped = map_paths(raw.as_bytes(), &pairs);
                std::string::String::from_utf8(mapped.as_slice().to_vec()).required("utf8")
            };

        let shelf_a = format!("/home/alice/{}/clang/abc", blaze_paths::home::TOOLCHAIN);
        let shelf_b = format!("/srv/ci-runner/{}/clang/abc", blaze_paths::home::TOOLCHAIN);
        let host_a = render_stdout(
            &shelf_a,
            "/nix/store/aaaa-glibc-dev",
            "/run/user/1000/blaze-clang-cfg-1",
            "/home/alice/.blaze/work/out",
            "/home/alice/repo/pkg",
        );
        let host_b = render_stdout(
            &shelf_b,
            "/nix/store/bbbb-glibc-dev",
            "/srv/ci-runner/.blaze/cfg-tmp/blaze-clang-cfg-9",
            "/srv/ci-runner/.blaze/work/out",
            "/srv/ci-runner/checkout/pkg",
        );
        assert_eq!(
            host_a, host_b,
            "Linux C env directives must normalize identically across hosts"
        );
        assert!(!host_a.contains("/home/alice"), "stdout must not leak host home: {host_a}");
        assert!(!host_a.contains("/nix/store/"), "stdout must not leak Nix store path: {host_a}");
        assert!(!host_a.contains("/run/user/"), "stdout must not leak runtime cfg dir: {host_a}");
        assert!(host_a.contains("cargo:rustc-env=CC=/toolchain/clang/bin/clang\n"), "{host_a}");
        assert!(
            host_a.contains("cargo:rustc-env=CCC_OVERRIDE_OPTIONS=#^--config=/cfg/clang.cfg"),
            "{host_a}"
        );
        assert!(host_a.contains("cargo:rustc-env=BINDGEN_EXTRA_CLANG_ARGS=--sysroot=/sdk -resource-dir /toolchain/clang/lib/clang/23\n"), "{host_a}");

        // Kept OUT_DIR files embedding CC, CCC_OVERRIDE_OPTIONS, or BINDGEN_EXTRA_CLANG_ARGS
        // must be refused by `store_out_dir_checked` with `NativeScriptError::HostPath`.
        let (root, out, files) = folders("linux-c-env-leak");
        let cfg_dir = "/run/user/1000/blaze-clang-cfg-42";
        let cfg_file = format!("{cfg_dir}/clang.cfg");
        let c = CInputs {
            shelf: Shelf { dir: &shelf_a, clang_major: "23" },
            sysroot_kind: Sysroot::LinuxHost,
            sysroot: "/nix/store/aaaa-glibc-dev",
            sysroot_extra_reads: &[],
            linux_clang_cfg: Some(cfg_file.as_str()),
            out_dir: &out,
            package: "/home/alice/repo/pkg",
            seen: script_root.seen(),
            macos_min: "14.0",
        };
        let env = c_env(&c);
        let forbidden = { super::build_forbidden_hosts(&c, Some(cfg_dir)) };
        let (_io, fs_root) = crate::record::native_fs_root_for_test(&root).required("fs root");
        let out_dir = crate::record::subdir_for_abs(&fs_root, &out).required("out dir");
        for var in ["CC", "CCC_OVERRIDE_OPTIONS", "BINDGEN_EXTRA_CLANG_ARGS"] {
            let val = env.iter().find(|(k, _)| k.as_str() == var).required("env var").1.as_str();
            let leaked_path = format!("{out}/leaked_{var}.rs");
            std::fs::write(&leaked_path, format!("pub const {var}: &str = {val:?};\n"))
                .required("write leaked file");
            let listed = listed_under(&out_dir, &out).required("listed");
            let mut outputs = Outputs::new_in("/out");
            let err = super::store_out_dir_checked(
                &fs_root,
                &out,
                &files,
                &listed,
                &mut outputs,
                FileLimits::DEFAULT,
                forbidden.as_slice(),
            )
            .unwrap_err();
            assert!(
                matches!(&err, NativeScriptError::HostPath { file, .. } if file == &format!("leaked_{var}.rs")),
                "{var} in kept OUT_DIR file must be refused with HostPath, got {err:?}"
            );
            std::fs::remove_file(&leaked_path).required("cleanup leaked file");
        }
        _ = std::fs::remove_dir_all(&root);
    }

    /// Causal regression test (Rule 23 + Rule 25): scripts like `blaze-std/build.rs` that echo
    /// `RUSTC` or `CARGO` into `cargo::rustc-env=` must produce identical, path-independent
    /// directives across runs with different per-run ephemeral fact-shim keys (including confined
    /// `certify_member_reads` runs) so certification succeeds with narrow `rerun-if-changed` reads
    /// instead of falling back to hashing the whole workspace.
    #[test]
    fn build_stdout_pairs_normalizes_ephemeral_fact_shim_rustc_and_cargo_paths() {
        let script_root =
            crate::script_sandbox::ScriptRoot::member("crates/blaze-std").required("member root");
        let c = CInputs {
            shelf: Shelf { dir: "/home/u/shelf/clang/abc", clang_major: "23" },
            sysroot_kind: Sysroot::LinuxHost,
            sysroot: "/usr",
            sysroot_extra_reads: &[],
            linux_clang_cfg: None,
            out_dir: "/home/u/work/check/out/run-1",
            package: "/repo/crates/blaze-std",
            seen: script_root.seen(),
            macos_min: "14.0",
        };
        let render = |run_key: &str| {
            let folder = format!("/home/u/work/check/facts/{run_key}");
            let rustc = format!("{folder}/bin/rustc");
            let cargo = format!("{folder}/bin/cargo");
            let raw = format!(
                "cargo::rustc-env=BSTD_RUSTC={rustc}\ncargo::rustc-env=TOOL_CARGO={cargo}\ncargo::rustc-env=FACTS_DIR={folder}/log\ncargo::rerun-if-changed=build.rs\n"
            );
            let pairs = {
                super::build_stdout_pairs(
                    &[],
                    &c,
                    None,
                    super::FactStdoutPaths {
                        rustc: Some(rustc.as_str()),
                        cargo: Some(cargo.as_str()),
                        facts_folder: Some(folder.as_str()),
                    },
                    "/out",
                    "/workspace/crates/blaze-std",
                )
            };
            map_paths(raw.as_bytes(), &pairs)
        };

        let first_run = render("deadbeef-1001-1");
        let cert_run = render("deadbeef-cert-1001-2");
        let first_str = core::str::from_utf8(first_run.as_slice()).required("utf8");
        let cert_str = core::str::from_utf8(cert_run.as_slice()).required("utf8");
        assert_eq!(
            first_str, cert_str,
            "first run and confined certification run must emit byte-identical stdout"
        );
        assert_eq!(
            first_str,
            "cargo::rustc-env=BSTD_RUSTC=rustc\ncargo::rustc-env=TOOL_CARGO=cargo\ncargo::rustc-env=FACTS_DIR=/blaze/facts/log\ncargo::rerun-if-changed=build.rs\n"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_seatbelt_allows_heredoc_and_denies_outside_writes() {
        let (root, out, _) = folders("heredoc-723");
        let package = root.join("pkg");
        std::fs::create_dir_all(&package).required("package");
        let package = package.to_str().required("package path");
        let tmp = format!("{out}/{}", super::BLAZE_TMP_DIR);
        std::fs::create_dir_all(&tmp).required("temporary output");
        let policy = crate::confinement::Policy {
            reads: &[package, "/bin", "/usr/lib", "/System/Library"],
            list_roots: &[],
            writes: &[out.as_str()],
            executable: "/bin/sh",
            sealed: false,
            helpers: &["/bin/cat"],
            helper_folders: &[],
            channels: &[],
            memory: 1 << 32,
            cpu: Duration::from_secs(30),
        };
        let mut shell = std::process::Command::new("/bin/sh");
        shell.arg("-c").arg("cat <<EOF > \"$TMPDIR/answer\"\nhello\nEOF");
        shell.current_dir(package).env_clear().env("TMPDIR", &tmp);
        let ran =
            super::run_confined(&mut shell, Duration::from_secs(30), 1 << 16, 1 << 16, &policy)
                .required("confined shell");
        assert_eq!(ran.exit, blaze_core::linked::Exit::Exited(0), "{:?}", ran.stderr);
        assert_eq!(
            std::fs::read_to_string(format!("{tmp}/answer")).required("heredoc output"),
            "hello\n"
        );
        let forbidden = root.join("outside");
        let mut shell = std::process::Command::new("/bin/sh");
        shell.arg("-c").arg(format!("echo denied > {}", forbidden.display()));
        let ran =
            super::run_confined(&mut shell, Duration::from_secs(30), 1 << 16, 1 << 16, &policy)
                .required("confined shell");
        assert_ne!(ran.exit, blaze_core::linked::Exit::Exited(0));
        assert!(!forbidden.exists());
        std::fs::remove_dir_all(root).required("cleanup");
    }

    #[test]
    fn script_roots_and_mounts_handle_more_than_255_folders_and_enforce_cap() {
        let all_glob = [blaze_roots::Glob::new("**").required("glob")];
        let mut owned_reads = { Vec::with_capacity((300).min(65_536)) };
        for i in 0..300usize {
            let mut s = CapString::from("/usr/include/sysroot-");
            let digits = [
                b'0' + u8::try_from((i / 100) % 10).unwrap_or(0),
                b'0' + u8::try_from((i / 10) % 10).unwrap_or(0),
                b'0' + u8::try_from(i % 10).unwrap_or(0),
            ];
            if let Ok(tail) = core::str::from_utf8(&digits) {
                s.push_str(tail);
            }
            owned_reads.push(s);
        }
        let mut read_refs = { Vec::with_capacity((300).min(65_536)) };
        for s in owned_reads.iter() {
            read_refs.push(s.as_str());
        }

        // Unconfined mode with 300 distinct folders + OUT_DIR (301 total roots).
        let built = ({
            super::build_script_roots_and_mounts(
                read_refs.as_slice(),
                None,
                None,
                &all_glob,
                "/tmp/out",
                ContentId([0x11; 32]),
            )
        })
        .ok()
        .required("300 read folders + OUT_DIR must succeed");
        assert!(built.roots.len() == 301);
        assert!(built.mounts.len() == 301);
        assert!(built.output == blaze_roots::RootId(300));
        let roots =
            blaze_roots::Roots::new(&built.roots).required("Roots::new must accept 301 roots");
        let mounts = blaze_roots::Mounts::new(&built.mounts, Some(b"/tmp/out"), &roots)
            .required("Mounts::new must accept 301 mounts");
        // Mounts::resolve requires an allocator-bearing output vector.
        let mut rel = std::vec::Vec::new();
        assert!(
            mounts.resolve(b"/usr/include/sysroot-299/bits.h", 4096, &mut rel)
                == Ok(blaze_roots::RootId(299))
        );
        assert!(rel.as_slice() == b"bits.h");

        // Confined mode with 300 distinct folders + confined workspace + OUT_DIR (302 total roots).
        let confined_files = ["src/lib.rs"];
        let confined = super::ConfinedFiles { workspace: "/work/pkg", files: &confined_files };
        let built_confined = ({
            super::build_script_roots_and_mounts(
                read_refs.as_slice(),
                None,
                Some(confined),
                &all_glob,
                "/tmp/out",
                ContentId([0x22; 32]),
            )
        })
        .ok()
        .required("confined mode with 300 read folders must succeed");
        assert!(built_confined.roots.len() == 302);
        assert!(built_confined.package_root.map(|(id, _)| id) == Some(blaze_roots::RootId(300)));
        assert!(built_confined.output == blaze_roots::RootId(301));
        let roots_c =
            blaze_roots::Roots::new(&built_confined.roots).required("Roots::new confined");
        assert!(
            blaze_roots::Mounts::new(&built_confined.mounts, Some(b"/work/pkg"), &roots_c).is_ok()
        );

        // Negative control: MOST_ROOTS read folders + OUT_DIR (= MOST_ROOTS + 1) must fail cleanly.
        let mut over_owned = { Vec::with_capacity((blaze_roots::MOST_ROOTS).min(65_536)) };
        for i in 0..blaze_roots::MOST_ROOTS {
            let mut s = CapString::from("/r/d");
            let digits = [
                b'0' + u8::try_from((i / 10000) % 10).unwrap_or(0),
                b'0' + u8::try_from((i / 1000) % 10).unwrap_or(0),
                b'0' + u8::try_from((i / 100) % 10).unwrap_or(0),
                b'0' + u8::try_from((i / 10) % 10).unwrap_or(0),
                b'0' + u8::try_from(i % 10).unwrap_or(0),
            ];
            if let Ok(tail) = core::str::from_utf8(&digits) {
                s.push_str(tail);
            }
            over_owned.push(s);
        }
        let mut over_refs = { Vec::with_capacity((blaze_roots::MOST_ROOTS).min(65_536)) };
        for s in over_owned.iter() {
            over_refs.push(s.as_str());
        }

        let err = ({
            super::build_script_roots_and_mounts(
                over_refs.as_slice(),
                None,
                None,
                &all_glob,
                "/tmp/out",
                ContentId([0x33; 32]),
            )
        })
        .err()
        .required("MOST_ROOTS read folders + OUT_DIR must exceed cap");
        assert!(
            err == super::ScriptRootsError::Roots(blaze_roots::RootsError::TooMany {
                most: blaze_roots::MOST_ROOTS
            })
        );
    }
}

pub(crate) fn remove(root: &Path, folder: &str, name: &str) -> Result<(), NativeScriptError> {
    let failed =
        |why: std::string::String| NativeScriptError::Files { folder: folder.to_owned(), why };
    let rel = Path::new(name);
    if !rel.components().all(|part| matches!(part, std::path::Component::Normal(_))) {
        return Err(failed(format!("{name}: not a relative path")));
    }
    std::fs::remove_file(root.join(rel)).map_err(|e| failed(format!("{name}: {e}")))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScriptRootsError {
    ConfinedOverlap,
    Roots(blaze_roots::RootsError),
}

struct ScriptRootsMounts<'s> {
    roots: Vec<Root<'s>>,
    mounts: Vec<Mount<'s>>,
    output: RootId,
    package_root: Option<(RootId, &'s [&'s str])>,
}

fn build_script_roots_and_mounts<'s>(
    reads: &[&'s str],
    facts_folder: Option<&str>,
    confined: Option<ConfinedFiles<'s>>,
    all_glob: &'s [blaze_roots::Glob<'s>],
    out_dir: &'s str,
    key: ContentId,
) -> Result<ScriptRootsMounts<'s>, ScriptRootsError> {
    let tree = RootKind::Tree { tree: Digest(key.0) };
    let mut roots = Vec::new();
    let mut spellings = Vec::new();
    let mut mounted = std::collections::BTreeSet::new();
    for &folder in reads {
        // One mount a spelling: a folder named twice (a tool's and the shelf's) is one root.
        // The fact shim's folder is a channel, not a root (below).
        if Some(folder) != facts_folder && mounted.insert(folder) {
            RootId::from_index(roots.len()).map_err(ScriptRootsError::Roots)?;
            roots.push(Root { name: "a folder a native build script reads", kind: tree });
            spellings.push(folder);
        }
    }
    let mut package_root: Option<(RootId, &'s [&'s str])> = None;
    if let Some(confined) = confined {
        // Directory grants include their descendants. An ancestor grant
        // would invalidate the file-by-file proof for this workspace.
        let workspace = Path::new(confined.workspace);
        if mounted
            .iter()
            .copied()
            .chain(facts_folder)
            .chain(core::iter::once(out_dir))
            .any(|folder| workspace.starts_with(folder))
        {
            return Err(ScriptRootsError::ConfinedOverlap);
        }
        let id = RootId::from_index(roots.len()).map_err(ScriptRootsError::Roots)?;
        roots.push(Root {
            name: "confined workspace files",
            kind: RootKind::Package { globs: all_glob },
        });
        spellings.push(confined.workspace);
        package_root = Some((id, confined.files));
    }
    let output = RootId::from_index(roots.len()).map_err(ScriptRootsError::Roots)?;
    roots.push(Root { name: "OUT_DIR", kind: RootKind::Output });
    spellings.push(out_dir);
    let mut mounts = Vec::with_capacity((spellings.len()).min(65_536));
    for (at, &spelling) in spellings.iter().enumerate() {
        let id = RootId::from_index(at).map_err(ScriptRootsError::Roots)?;
        mounts.push(Mount { spelling: spelling.as_bytes(), root: id });
    }
    Ok(ScriptRootsMounts { roots, mounts, output, package_root })
}

/// Resolves and caches the real macOS `dsymutil` binary (never the `/usr/bin/dsymutil` xcrun shim)
/// so `configure` scripts that compile+link `conftest.c` with `-g` succeed under hermetic confinement.
fn pinned_dsymutil_paths() -> Option<&'static (std::string::String, std::string::String)> {
    static CACHE: std::sync::OnceLock<Option<(std::string::String, std::string::String)>> =
        std::sync::OnceLock::new();
    CACHE
        .get_or_init(|| {
            let candidate = std::path::Path::new("/Applications/Xcode.app/Contents/Developer/Toolchains/XcodeDefault.xctoolchain/usr/bin/dsymutil");
            let path = if candidate.is_file() {
                Some(candidate.to_path_buf())
            } else {
                std::process::Command::new("/usr/bin/xcrun")
                    .args(["--find", "dsymutil"])
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| std::path::PathBuf::from(std::string::String::from_utf8_lossy(&o.stdout).trim()))
            }?;
            let real = std::fs::canonicalize(&path).ok()?;
            let dir = real.parent()?;
            Some((dir.to_str()?.to_owned(), real.to_str()?.to_owned()))
        })
        .as_ref()
}

struct CollectedOutputs {
    kept: Vec<Listed>,
    headers: Vec<(std::string::String, [u8; 32])>,
    other_reads: usize,
}

/// A dependency may step back inside its mount, but never through its root.
fn dependency_under(path: &Path, root: &str) -> Option<std::string::String> {
    use std::path::Component;
    if root.is_empty() {
        return None;
    }
    let Ok(relative) = path.strip_prefix(root) else { return None };
    let mut name = std::string::String::new();
    for part in relative.components() {
        match part {
            Component::Normal(part) => {
                if !name.is_empty() {
                    name.push('/');
                }
                let segment = part.to_str()?;
                if segment.contains([':', '\\']) || segment.chars().any(char::is_control) {
                    return None;
                }
                name.push_str(segment);
            }
            Component::ParentDir => {
                if name.is_empty() {
                    return None;
                }
                name.truncate(name.rfind('/').unwrap_or(0));
            }
            Component::CurDir => {}
            Component::Prefix(_) | Component::RootDir => return None,
        }
    }
    (!name.is_empty()).then_some(name)
}

/// Split off the object's Make rule. Other formats (including binary files,
/// D source and unrelated Make rules) belong to the script.
fn clang_rule<'s>(c: &CInputs<'_>, name: &str, bytes: &'s [u8]) -> Option<(&'s str, &'s str)> {
    let Ok(text) = core::str::from_utf8(bytes) else { return None };
    let mut lines = text.split_inclusive('\n');
    let mut end = 0;
    loop {
        let line = lines.next()?;
        end += line.len();
        if !line.trim_end_matches(['\r', '\n']).ends_with('\\') {
            break;
        }
    }
    let primary = text.get(..end)?;
    let (target, deps) = primary.split_once(": ")?;
    if text.contains('\0') || target.contains(['\n', '\r']) || deps.contains(':') {
        return None;
    }
    let target = target.replace("\\ ", " ");
    let target = Path::new(&target);
    let target = target.strip_prefix(".").unwrap_or(target);
    let relative = Path::new(name);
    let parent = target.parent()?;
    if !matches!(target.extension()?.to_str()?, "o" | "obj" | "bc" | "s" | "pch")
        || target.file_stem() != relative.file_stem()
        || !(parent.as_os_str().is_empty()
            || parent == relative.parent()?
            || parent == Path::new(c.out_dir).join(relative.parent()?))
    {
        return None;
    }
    Some((primary, text.get(end..)?))
}

fn clang_reads(c: &CInputs<'_>, name: &str, bytes: &[u8]) -> Option<Vec<String>> {
    let (primary, extra) = clang_rule(c, name, bytes)?;
    let mut read = Vec::new();
    depfile_reads(primary, &mut read);
    if !extra.trim().is_empty() {
        // -MP emits empty rules only for prerequisites after the source.
        let headers: std::collections::HashSet<&str> =
            read.iter().skip(1).map(|word| word.as_str()).collect();
        for line in extra.lines().map(str::trim_end).filter(|line| !line.is_empty()) {
            let header = line.strip_suffix(':')?.replace("\\ ", " ");
            if !headers.contains(header.as_str()) {
                return None;
            }
        }
    }
    let recognized = read.iter().any(|word| {
        let path = Path::new(word.as_str());
        [c.package, c.out_dir, c.sysroot, c.shelf.dir]
            .into_iter()
            .chain(c.sysroot_extra_reads.iter().copied())
            .any(|root| dependency_under(path, root).is_some())
    });
    recognized.then_some(read)
}

fn collect_outputs(
    root: &Path,
    c: &CInputs<'_>,
    injected_md: bool,
) -> Result<CollectedOutputs, NativeScriptError> {
    let listed = listed_under_out_dir(root, c.out_dir)?;
    let mut kept = crate::initial_vec(listed.len());
    let mut headers = std::collections::BTreeSet::new();
    let mut header_bytes_left: usize = 64 << 20;
    let mut other_reads = 0usize;
    for file in listed {
        // Larger .d outputs take the ordinary streamed storage path.
        if injected_md
            && file.kind.is_file()
            && file.name.ends_with(".d")
            && file.len <= 16 * 1024 * 1024
        {
            let name = file.name.as_str();
            let failed = |why: std::string::String| NativeScriptError::Files {
                folder: c.out_dir.to_owned(),
                why: format!("{name}: {why}"),
            };
            // Probe one byte past the listed length so a growing file cannot
            // bypass the inspection limit or be parsed as a truncated rule.
            let len = usize::try_from(file.len)
                .map_err(|_| failed("dependency file length overflow".to_owned()))?;
            let pinned =
                crate::include_reads::open_root(root).map_err(|e| failed(e.to_string()))?;
            let opened = crate::include_reads::open_native(&pinned, Path::new(name))
                .map_err(|e| failed(e.to_string()))?
                .ok_or_else(|| failed("dependency file disappeared".to_owned()))?;
            let before = opened.metadata().map_err(|e| failed(e.to_string()))?;
            let mut bytes = Vec::with_capacity(len.saturating_add(1));
            use std::io::Read as _;
            let mut limited = opened.take(file.len.saturating_add(1));
            limited.read_to_end(&mut bytes).map_err(|e| failed(e.to_string()))?;
            if bytes.len() != len {
                return Err(failed("dependency file changed size during collection".to_owned()));
            }
            crate::include_reads::verify_unchanged(&limited, &before)
                .map_err(|e| failed(e.to_string()))?;
            // Bound owned strings before parsing. Count prerequisites only:
            // escaped spaces stay in a word and continuations separate words.
            if len > MAX_TREE_ENTRIES * 2 {
                if let Some((_, deps)) = clang_rule(c, name, bytes.as_slice())
                    .and_then(|(rule, _)| rule.split_once(": "))
                {
                    let mut remaining = MAX_TREE_ENTRIES;
                    let mut in_word = false;
                    let mut chars = deps.chars().peekable();
                    while let Some(ch) = chars.next() {
                        if ch == '\\' && matches!(chars.peek().copied(), Some('\r' | '\n')) {
                            in_word = false;
                        } else if matches!(ch, ' ' | '\t' | '\r' | '\n') {
                            in_word = false;
                        } else {
                            if ch == '\\' && matches!(chars.peek().copied(), Some(' ' | '\t')) {
                                chars.next();
                            }
                            if !in_word {
                                remaining = remaining.checked_sub(1).ok_or_else(|| {
                                    failed("dependency file exceeds the word limit".to_owned())
                                })?;
                                in_word = true;
                            }
                        }
                    }
                }
            }
            if let Some(read) = clang_reads(c, name, bytes.as_slice()) {
                for word in read.iter() {
                    let input = Path::new(word.as_str());
                    // Match sysroot_primary_read. A script can supply its own .d
                    // file, so it cannot nominate arbitrary files below /usr.
                    let header = dependency_under(input, c.sysroot).filter(|path| {
                        c.sysroot_kind != Sysroot::LinuxHost || path.starts_with("include/")
                    });
                    if let Some(under) = header {
                        if !headers.contains(&under) {
                            if headers.len() >= MAX_TREE_ENTRIES {
                                return Err(failed("too many distinct sysroot headers".to_owned()));
                            }
                            header_bytes_left =
                                header_bytes_left.checked_sub(under.len()).ok_or_else(|| {
                                    failed("sysroot header paths exceed the task frame".to_owned())
                                })?;
                            headers.insert(under);
                        }
                    } else if input.is_absolute()
                        && ![c.package, c.out_dir, c.shelf.dir]
                            .into_iter()
                            .chain(c.sysroot_extra_reads.iter().copied())
                            .any(|root| dependency_under(input, root).is_some())
                    {
                        other_reads = other_reads
                            .checked_add(1)
                            .ok_or_else(|| failed("dependency count overflow".to_owned()))?;
                    }
                }
                remove(root, c.out_dir, name)?;
                continue;
            }
        }
        kept.push(file);
    }
    let mut ordered = crate::initial_vec(headers.len());
    ordered.extend(headers.into_iter().map(|name| (name, [0; 32])));
    Ok(CollectedOutputs { kept, headers: ordered, other_reads })
}

/// Runs `script` confined and makes its record's outputs.
pub fn run_script(script: &NativeScript<'_>) -> Result<NativeScriptRun, NativeScriptError> {
    run_script_in(script)
}

fn push_exec<'s>(out: &mut CapVec<&'s str>, path: &'s str) {
    if !out.iter().any(|existing| *existing == path) {
        out.push(path);
    }
}

fn run_script_in(script: &NativeScript<'_>) -> Result<NativeScriptRun, NativeScriptError> {
    let c = &script.c;
    let program = || script.program.to_owned();
    let (shown_out, shown_package) = shown_folders(script.env, script.program)?;
    let mut manifest = CapString::from(c.package);
    manifest.push_str("/Cargo.toml");

    // cargo's variables, the folders made real, and the job variables (`NUM_JOBS`, and
    // `CARGO_MAKEFLAGS` naming the command's jobserver: never keyed, `Env::for_run`); then the C
    // toolchain's; `PATH` empty (no program is found by searching), `TMPDIR` the `OUT_DIR` (the
    // only place it may write).
    let runs_out_dir = host_tools::runs_out_dir(script.host_tools);
    let xcode_dev_dir = if runs_out_dir
        && Path::new("/Applications/Xcode.app/Contents/Developer/usr/bin/gnumake").is_file()
    {
        Some("/Applications/Xcode.app/Contents/Developer/usr/bin")
    } else {
        None
    };
    // Apple's GNU Make 3.81 does not support GNU Make 4.4's `--jobserver-fds=fifo:...` syntax;
    // omit the fifo jobserver when Apple `make` (`gnumake`) is in play so `configure`/`make` succeed.
    let jobs = match (script.jobs, xcode_dev_dir) {
        (Some(server), None) => server.jobs(),
        (None, _) | (Some(_), Some(_)) => blaze_build_script::Jobs::One,
    };
    let run_env = script.env.for_run(jobs);
    let shim_rustc = script.facts.map(|facts| {
        let mut path = CapString::from(&facts.bin);
        path.push_str("/rustc");
        path
    });
    let shim_cargo = script.facts.map(|facts| {
        let mut path = CapString::from(&facts.bin);
        path.push_str("/cargo");
        path
    });
    // When `script.facts` is `Some` (all real runs), `RUSTC` and `CARGO` route directly through
    // `blaze-fact-shim` (`<facts.bin>/rustc`, `<facts.bin>/cargo`) without needing `/bin/sh` or a
    // shell wrapper (Rule 1 + Rule 9). Only when `script.facts` is `None` (standalone tests that
    // pass no fact shim) do we stage `pinned-rustc-<sha256>.sh`.
    let mut fallback_pinned_rustc = None;
    let mut sh_helpers = Vec::new();
    let mut sh_reads = Vec::new();
    if script.facts.is_none() {
        let shim_dir =
            Path::new(script.files).parent().ok_or_else(|| NativeScriptError::Files {
                folder: script.files.to_owned(),
                why: "the native file area has no parent directory to stage the pinned-rustc shim"
                    .to_owned(),
            })?;
        let host =
            run_env.vars.iter().find(|(k, _)| k.as_str() == "HOST").map_or("", |(_, v)| v.as_str());
        let target = run_env
            .vars
            .iter()
            .find(|(k, _)| k.as_str() == "TARGET")
            .map_or(host, |(_, v)| v.as_str());
        let pinned_rustc = crate::script::stage_pinned_rustc_shim_in(
            shim_dir,
            host,
            target,
            run_env.vars.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        )
        .map_err(|err| match err {
            crate::script::PinnedRustcStageError::OpenStore { dir, mode } => NativeScriptError::Files {
                folder: dir.display().to_string(),
                why: format!("mode {mode:o} lets group or others write it, so no pinned-rustc shim is staged there"),
            },
            crate::script::PinnedRustcStageError::Io { path, why } => NativeScriptError::Files {
                folder: path.display().to_string(),
                why,
            },
        })?;
        let pinned_rustc_str = pinned_rustc.to_str().ok_or_else(|| NativeScriptError::Files {
            folder: pinned_rustc.display().to_string(),
            why: "staged pinned-rustc shim path is not UTF-8".to_owned(),
        })?;
        crate::script::append_posix_sh_confinement(&mut sh_helpers, &mut sh_reads);
        fallback_pinned_rustc = Some(CapString::from(pinned_rustc_str));
    }

    let toolchain = c_env(c);
    let mut cleaned_flags = Vec::new();
    if runs_out_dir {
        for (name, value) in toolchain.iter() {
            if matches!(name.as_str(), "CFLAGS" | "CXXFLAGS") {
                // c_env appends the dependency flag after the path maps.
                // Preserve path components containing a similar substring.
                if let Some((before, after)) = value.as_str().rsplit_once(" -MD ") {
                    let mut s = CapString::from(before);
                    s.push(' ');
                    s.push_str(after);
                    cleaned_flags.push((name.as_str(), s));
                }
            }
        }
    }
    // nm-row: each granted tool the table names by a variable, at its real path (tikv-jemalloc-
    // sys's configure: `NM=<shelf>/bin/llvm-nm`, never the machine's /usr/bin/nm shim).
    let tool_env = host_tools::tool_env(script.host_tools, c.shelf.dir);
    // `PATH`: empty, or exactly the folders of the granted host tools found by search (D71:
    // sha3-asm starts `Command::new("perl")` and reads no variable naming it, so the search must
    // find the granted path; any other program the search finds there is not granted and the
    // sandbox refuses its start). A tool named by a variable adds no folder.
    let mut path = CapString::new();
    let folders = host_tools::path_folders(script.host_tools);
    // D112 (N7): the fact shim's links come first: a probe is answered from the pins, never
    // by a granted folder's program of the same name.
    if let Some(facts) = script.facts {
        path.push_str(&facts.bin);
    }
    let dsymutil = if runs_out_dir && c.sysroot_kind == Sysroot::MacosSdk {
        pinned_dsymutil_paths()
    } else {
        None
    };
    if let Some((dsym_dir, _)) = dsymutil {
        if !path.is_empty() {
            path.push(':');
        }
        path.push_str(dsym_dir.as_str());
    }
    for folder in folders.iter() {
        if !path.is_empty() {
            path.push(':');
        }
        path.push_str(folder);
    }
    let mut tmp_dir = CapString::from(c.out_dir);
    tmp_dir.push('/');
    tmp_dir.push_str(BLAZE_TMP_DIR);
    let mut zsh_tmp_prefix = CapString::from(tmp_dir.as_str());
    zsh_tmp_prefix.push_str("/zsh");

    let mut vars = Vec::new();
    let mut saw_rustc = false;
    let mut saw_cargo = false;
    for (name, value) in run_env.vars.iter() {
        // `RUSTC` and `CARGO` route through the keyed fact shim (never ambient host rustc/cargo, rule 1).
        let value = match name.as_str() {
            "OUT_DIR" => c.out_dir,
            "CARGO_MANIFEST_DIR" => c.package,
            "CARGO_MANIFEST_PATH" => manifest.as_str(),
            "RUSTC" => {
                saw_rustc = true;
                shim_rustc
                    .as_ref()
                    .map(|path| path.as_str())
                    .or(fallback_pinned_rustc.as_ref().map(|path| path.as_str()))
                    .unwrap_or(value.as_str())
            }
            "CARGO" => {
                saw_cargo = true;
                shim_cargo.as_ref().map(|path| path.as_str()).unwrap_or(value.as_str())
            }
            _ => value.as_str(),
        };
        vars.push((name.as_str(), value));
    }
    if !saw_rustc {
        if let Some(rustc_path) = shim_rustc.as_ref().or(fallback_pinned_rustc.as_ref()) {
            vars.push(("RUSTC", rustc_path.as_str()));
        }
    }
    if !saw_cargo {
        if let Some(cargo_path) = shim_cargo.as_ref() {
            vars.push(("CARGO", cargo_path.as_str()));
        }
    }
    let mut injected_md = false;
    for (name, value) in toolchain.iter() {
        let val = cleaned_flags
            .iter()
            .find(|(key, _)| *key == name.as_str())
            .map_or(value.as_str(), |(_, flags)| flags.as_str());
        injected_md |= !runs_out_dir
            && !c.shelf.dir.is_empty()
            && matches!(name.as_str(), "CFLAGS" | "CXXFLAGS")
            && val.split_ascii_whitespace().any(|flag| flag == "-MD");
        vars.push((name.as_str(), val));
    }
    for (name, value) in tool_env.iter() {
        vars.push((name.as_str(), value.as_str()));
    }
    vars.push(("PATH", path.as_str()));
    vars.push(("TMPDIR", tmp_dir.as_str()));
    vars.push(("TMPPREFIX", zsh_tmp_prefix.as_str()));
    // Hermetic deterministic output for `vergen` / `smolgen` build scripts (zero ambient `git`).
    vars.push(("VERGEN_IDEMPOTENT", "true"));
    if xcode_dev_dir.is_some() {
        vars.push(("DEVELOPER_DIR", "/Applications/Xcode.app/Contents/Developer"));
    }
    if let Some(facts) = script.facts {
        vars.push((fact_shim::FOLDER_VAR, facts.folder.as_str()));
    }

    // D112: a script granted a tool that runs what the script built under OUT_DIR (sh running
    // configure's test programs) or linking against a split Linux libc root needs the pinned
    // linker (`lld`/`ld.lld`/`ld64.lld`); only `runs_out_dir` may start what is under OUT_DIR.
    let linux_cfg_dir: Option<&str> = c
        .linux_clang_cfg
        .and_then(|cfg| cfg.rsplit_once('/').map(|(dir, _)| dir))
        .filter(|dir| !dir.is_empty());
    let staged_ld_lld = linux_cfg_dir
        .map(|dir| {
            let mut path = CapString::from(dir);
            path.push_str("/ld.lld");
            path
        })
        .filter(|path| Path::new(path.as_str()).exists());
    let needs_linker = runs_out_dir || c.sysroot_kind == Sysroot::LinuxHost;
    let linker: &[&str] =
        if needs_linker { &["bin/ld64.lld", "bin/ld.lld", "bin/lld"] } else { &[] };
    let mut exec = Vec::new();
    if !c.shelf.dir.is_empty() {
        for name in ["bin/clang-23", "bin/clang", "bin/clang++", "bin/llvm-ar"].iter().chain(linker)
        {
            let mut path = CapString::from(c.shelf.dir);
            path.push('/');
            path.push_str(name);
            // Linux Landlock opens every plan path (`O_PATH`) when building the ruleset; skip shelf
            // binaries absent on disk (e.g. empty test shelves or platform-specific linkers) without
            // weakening confinement.
            if Path::new(path.as_str()).exists() {
                exec.push(path);
            }
        }
    }
    // Each tool and the programs it starts itself (perl's piped `open`: /bin/sh, /bin/bash), at
    // their real paths: a shelf row's (nm-row: nm, the shelf's llvm-nm) under the shelf.
    for tool in script.host_tools {
        for program in tool.programs_in(c.shelf.dir) {
            if Path::new(program.as_str()).exists() {
                exec.push(CapString::from(program.as_str()));
            }
        }
    }
    let exec = {
        let mut out = Vec::new();
        for path in exec.iter() {
            push_exec(&mut out, path.as_str());
        }
        if let Some(ld_lld) = staged_ld_lld.as_ref().map(|path| path.as_str()) {
            push_exec(&mut out, ld_lld);
        }
        if let Some((_, dsym_bin)) = dsymutil {
            push_exec(&mut out, dsym_bin.as_str());
        }
        if xcode_dev_dir.is_some() {
            push_exec(&mut out, "/Applications/Xcode.app/Contents/Developer/usr/bin/gnumake");
        }
        if runs_out_dir && Path::new("/usr/bin/cmp").is_file() {
            push_exec(&mut out, "/usr/bin/cmp");
        }
        // The fact shim (N7), started through its links (`rustc`, `cargo`, `pkg-config`, `sw_vers`).
        if let Some(facts) = script.facts {
            push_exec(&mut out, facts.shim.as_str());
            for link in facts.links.iter() {
                push_exec(&mut out, link.as_str());
            }
        }
        // Standalone tests passing `facts: None` still get the staged pinned-rustc shell shim.
        if let Some(pinned_rustc_str) = fallback_pinned_rustc.as_ref().map(|path| path.as_str()) {
            push_exec(&mut out, pinned_rustc_str);
            for helper in sh_helpers.iter() {
                push_exec(&mut out, helper.as_str());
            }
        }
        out
    };
    let primary_sysroot_read = sysroot_primary_read(c);
    let mut reads = Vec::new();
    if script.confined.is_none() {
        reads.push(c.package);
    }
    if !c.shelf.dir.is_empty() {
        reads.push(c.shelf.dir);
    }
    reads.push(primary_sysroot_read.as_str());
    // Linux Landlock split sysroot roots (`<sdk_extra>/include`, `sdk_lib`, `sdk_rpaths`,
    // external `sdk_dynamic_linker`, keyed FHS/GCC files) and staged `clang.cfg` folder
    // (deduplicated in `spellings`).
    reads.extend_from_slice(c.sysroot_extra_reads);
    if let Some(cfg_dir) = linux_cfg_dir {
        reads.push(cfg_dir);
    }
    if let Some((dsym_dir, _)) = dsymutil {
        reads.push(dsym_dir.as_str());
    }
    if let Some(dev_bin) = xcode_dev_dir {
        reads.push(dev_bin);
    }
    reads.extend_from_slice(script.reads);
    for tool in script.host_tools {
        for folder in tool.read_folders() {
            reads.push(folder);
        }
    }
    for folder in sh_reads.iter() {
        reads.push(folder.as_str());
    }
    let out_only = [c.out_dir];
    let exec_under: &[&str] = if runs_out_dir { &out_only } else { &[] };

    // The process receives only the explicit environment assembled above.
    let out_err = |why: &str| NativeScriptError::Output { program: program(), why: why.to_owned() };
    let facts_folder = script.facts.map(|facts| facts.folder.as_str());
    // The environment in one spelling: sorted by name, a later pair of one name replacing an
    // earlier (the toolchain's and the run's own variables are pushed after cargo's, and were
    // the ones a started process saw: std's `Command::env` in native_sandbox.rs kept the last
    // too). Variable for variable what native_sandbox.rs's start was given (the same `vars`,
    // built above unchanged by the D177 move):
    // - every pair of `script.env` (cargo's: `TARGET`, `HOST`, `PROFILE`, `OPT_LEVEL`, `DEBUG`,
    //   `RUSTC`, `CARGO_PKG_*`, `CARGO_CFG_*`, `CARGO_FEATURE_*`, `DEP_*`, ...), with `OUT_DIR`,
    //   `CARGO_MANIFEST_DIR` and `CARGO_MANIFEST_PATH` made the real folders;
    // - the job variables (`Env::for_run`): `NUM_JOBS`, and `CARGO_MAKEFLAGS` with a jobserver;
    // - the C toolchain's (`c_env`: `CC`, `CXX`, `AR`, `CFLAGS`, `CXXFLAGS`, `SDKROOT`,
    //   `MACOSX_DEPLOYMENT_TARGET`, `LIBCLANG_PATH`, `BINDGEN_EXTRA_CLANG_ARGS`,
    //   `LANG=C`, `LC_ALL=C`, `SOURCE_DATE_EPOCH=0`, `TZ=UTC0`, `ZERO_AR_DATE=1`);
    // - each granted tool's variable (`host_tools::tool_env`, `NM`, ...);
    // - `PATH` (the fact shim's links, then the granted tools' folders), `TMPDIR` (`OUT_DIR`),
    //   and the fact shim's folder variable when it is used.
    // The fact-shim test (tests/native_fact_shim.rs) asserts what the confined script saw.
    vars.as_mut_slice().sort_by(|a: &(&str, &str), b| a.0.cmp(b.0));
    let mut env: Vec<(&str, &str)> = Vec::new();
    for &pair in vars.iter() {
        match env.last_mut() {
            Some(last) if last.0 == pair.0 => *last = pair,
            Some(_) | None => env.push(pair),
        }
    }
    let most_stream =
        u32::try_from(script.limits.output).map_err(|_| NativeScriptError::Output {
            program: program(),
            why: format!(
                "an output limit of {} bytes is past what a stream keeps (4 GiB)",
                script.limits.output
            ),
        })?;
    let output_limits = OutputLimits {
        line: usize::try_from(script.limits.line)
            .map_err(|_| out_err("line limit exceeds address space"))?,
        output: usize::try_from(most_stream)
            .map_err(|_| out_err("output limit exceeds address space"))?,
    };
    let file_limits = FileLimits {
        bytes: script.limits.out_dir_bytes,
        files: usize::try_from(script.limits.out_dir_files)
            .map_err(|_| out_err("file count exceeds address space"))?,
    };
    // Lent before the child starts, ended after it and its process group are gone (the run
    // kills the group): a token it kept comes back by count (jobserver.rs).
    let lent = match script.jobs {
        Some(server) => Some(
            server.lend().map_err(|error| NativeScriptError::Jobs { program: program(), error })?,
        ),
        None => None,
    };
    // Create scratch only once setup has succeeded. A failed mkdir drops the jobserver lease.
    std::fs::create_dir_all(tmp_dir.as_str()).map_err(|e| NativeScriptError::Files {
        folder: tmp_dir.as_str().to_owned(),
        why: format!("creating per-script temp dir: {e}"),
    })?;
    let started = Instant::now();
    let mut command = std::process::Command::new(script.program);
    command.current_dir(c.package).env_clear().envs(env.iter().copied());
    let confined_paths: Vec<String> = script
        .confined
        .into_iter()
        .flat_map(|confined| {
            confined.files.iter().map(move |file| {
                let relative = Path::new(file);
                if !relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
                {
                    return Err(NativeScriptError::Output {
                        program: program(),
                        why: format!("invalid confined file: {file}"),
                    });
                }
                let path = Path::new(confined.workspace).join(relative);
                let real = std::fs::canonicalize(&path).map_err(|e| NativeScriptError::Output {
                    program: program(),
                    why: format!("confined file {}: {e}", path.display()),
                })?;
                if !real.starts_with(confined.workspace) || !real.is_file() {
                    return Err(NativeScriptError::Output {
                        program: program(),
                        why: format!("confined file leaves its workspace: {file}"),
                    });
                }
                Ok(real.to_string_lossy().into_owned())
            })
        })
        .collect::<Result<_, _>>()?;
    let mut allowed_reads: Vec<&str> = reads.iter().copied().collect();
    allowed_reads.extend(confined_paths.iter().map(String::as_str));
    let mut list_paths = Vec::new();
    if let Some(confined) = script.confined {
        for file in &confined_paths {
            if let Some(parent) = Path::new(file).parent() {
                for dir in parent.ancestors().take_while(|dir| dir.starts_with(confined.workspace))
                {
                    list_paths.push(dir.to_string_lossy().into_owned());
                }
            }
        }
    }
    let mut list_roots: Vec<&str> = script.confined.iter().map(|c| c.workspace).collect();
    list_roots.extend(list_paths.iter().map(String::as_str));
    let mut channels = Vec::new();
    if let Some(facts) = script.facts {
        channels.push(facts.folder.as_str());
    }
    if let Some(server) = script.jobs {
        channels.push(server.fifo());
    }
    let policy = crate::confinement::Policy {
        reads: &allowed_reads,
        list_roots: &list_roots,
        writes: &[c.out_dir],
        executable: script.program,
        sealed: false,
        helpers: &exec,
        helper_folders: exec_under,
        channels: &channels,
        memory: 16 << 30,
        cpu: script.deadline.saturating_mul(16),
    };
    let ran = run_confined(
        &mut command,
        script.deadline,
        output_limits.output,
        output_limits.output,
        &policy,
    );
    // Attempt both teardown operations before returning any failure.
    let cleanup = std::fs::remove_dir_all(tmp_dir.as_str());
    let returned = lent.map(|loan| loan.end()).transpose();
    if let Err(error) = cleanup {
        if error.kind() != std::io::ErrorKind::NotFound {
            let mut why = format!("removing script scratch directory: {error}");
            if let Err(run) = &ran {
                why.push_str(&format!("; run failed: {run}"));
            }
            if let Err(jobs) = &returned {
                why.push_str(&format!("; returning jobserver tokens: {jobs:?}"));
            }
            return Err(NativeScriptError::Files { folder: tmp_dir.as_str().to_owned(), why });
        }
    }
    returned.map_err(|error| NativeScriptError::Jobs { program: program(), error })?;
    let ran = ran.map_err(|fault| NativeScriptError::Refused { program: program(), fault })?;
    let wall = started.elapsed();
    if ran.exit != Exit::Exited(0) {
        // `cc` passes the compiler's own messages on as `cargo:warning=` lines on standard
        // output: they come first, then standard error's end.
        let out = std::string::String::from_utf8_lossy(&ran.stdout);
        let err = std::string::String::from_utf8_lossy(&ran.stderr);
        let warned = out
            .lines()
            .filter(|l| l.contains("warning=") && (l.contains("error") || l.contains("fatal")));
        let mut warnings = crate::initial_vec(10);
        warnings.extend(warned.take(10));
        let mut tail = crate::initial_vec(30);
        tail.extend(err.lines().rev().chain(warnings.iter().rev().copied()).take(30));
        tail.reverse();
        let mut out_tail = crate::initial_vec(10);
        out_tail.extend(out.lines().rev().take(10));
        out_tail.reverse();
        return Err(NativeScriptError::Failed {
            program: program(),
            exit: ran.exit,
            stderr: tail.join("\n"),
            stdout: out_tail.join("\n"),
        });
    }

    let mut rerun_if_changed = Vec::new();
    let mut rerun_if_env_changed = Vec::new();
    // Real host paths may shrink during remapping. Outputs::read applies
    // the configured line limit to the resulting record below.
    let raw_limits = OutputLimits { line: output_limits.output, ..output_limits };
    let lines = blaze_build_script::instr::lines(&ran.stdout, raw_limits)
        .map_err(|e| NativeScriptError::Output { program: program(), why: format!("{e:?}") })?;
    for (_, line) in lines {
        match line {
            blaze_build_script::instr::Line::Instr(
                _,
                blaze_build_script::instr::Instr::RerunIfChanged(path),
            ) => rerun_if_changed.push(String::from(path)),
            blaze_build_script::instr::Line::Instr(
                _,
                blaze_build_script::instr::Instr::RerunIfEnvChanged(name),
            ) => rerun_if_env_changed.push(String::from(name)),
            _ => {}
        }
    }

    // The laid trees first (brief N8): they are the most specific folders; then `OUT_DIR`, then
    // the package, then ephemeral fact-shim paths (`RUSTC`/`CARGO`/facts folder), then on Linux
    // any host-specific C toolchain / sysroot / `clang.cfg` roots.
    let fact_paths = FactStdoutPaths {
        rustc: shim_rustc
            .as_ref()
            .map(|path| path.as_str())
            .or(fallback_pinned_rustc.as_ref().map(|path| path.as_str())),
        cargo: shim_cargo.as_ref().map(|path| path.as_str()),
        facts_folder,
    };
    let pairs = {
        build_stdout_pairs(script.shown, c, linux_cfg_dir, fact_paths, shown_out, shown_package)
    };
    // The capture bound covers the input. If a spelling can expand, account
    // for map_paths' first match at each byte before allocating its result.
    if pairs.iter().any(|(real, shown)| !real.is_empty() && shown.len() > real.len()) {
        let mut remaining = ran.stdout.as_slice();
        let mut room = output_limits.output;
        while let Some((_, tail)) = remaining.split_first() {
            let (rest, len) = pairs
                .iter()
                .find_map(|(real, shown)| {
                    if real.is_empty() {
                        return None;
                    }
                    remaining.strip_prefix(real.as_bytes()).map(|rest| (rest, shown.len()))
                })
                .unwrap_or((tail, 1));
            room = room
                .checked_sub(len)
                .ok_or_else(|| out_err("remapped stdout exceeds the output limit"))?;
            remaining = rest;
        }
    }
    let stdout = map_paths(&ran.stdout, &pairs);
    let mut outputs = Outputs::read(&stdout, shown_out, output_limits)
        .map_err(|e| NativeScriptError::Output { program: program(), why: format!("{e:?}") })?;

    let out_root = Path::new(c.out_dir);
    let CollectedOutputs { kept, mut headers, other_reads } =
        collect_outputs(out_root, c, injected_md)?;
    // On `Sysroot::LinuxHost`, reject any kept output file in `OUT_DIR` that embeds a host
    // toolchain, `clang.cfg`, or sysroot/linker path (e.g. `CC`, `CCC_OVERRIDE_OPTIONS`,
    // `BINDGEN_EXTRA_CLANG_ARGS`, or Nix store `RPATH`/`PT_INTERP`), so path-independent keys
    // can never cache machine-specific output bytes (Rule 25).
    let forbidden_hosts = { build_forbidden_hosts(c, linux_cfg_dir) };
    store_out_dir_checked(
        script.fs_root,
        c.out_dir,
        script.files,
        &kept,
        &mut outputs,
        file_limits,
        forbidden_hosts.as_slice(),
    )?;
    if !headers.is_empty() {
        for (under, digest) in headers.iter_mut() {
            let path = Path::new(c.sysroot).join(under.as_str());
            let (opened, meta) = crate::include_reads::open_artifact(&path).map_err(|e| {
                NativeScriptError::Files {
                    folder: c.sysroot.to_owned(),
                    why: format!("{under}: {e}"),
                }
            })?;
            if meta.len() > 64 << 20 {
                return Err(NativeScriptError::Files {
                    folder: c.sysroot.to_owned(),
                    why: format!("{under}: header exceeds 64 MiB"),
                });
            }
            let mut bytes = Vec::new();
            use std::io::Read as _;
            let mut limited = opened.take(meta.len().saturating_add(1));
            limited.read_to_end(&mut bytes).map_err(|e| NativeScriptError::Files {
                folder: c.sysroot.to_owned(),
                why: format!("{under}: {e}"),
            })?;
            if bytes.len() as u64 != meta.len() {
                return Err(NativeScriptError::Files {
                    folder: c.sysroot.to_owned(),
                    why: format!("{under}: header size changed"),
                });
            }
            crate::include_reads::verify_unchanged(&limited, &meta).map_err(|e| {
                NativeScriptError::Files {
                    folder: c.sysroot.to_owned(),
                    why: format!("{under}: {e}"),
                }
            })?;
            *digest = <[u8; 32]>::from(crate::sha256(&bytes));
        }
    }
    let mut keyed = crate::initial_vec(headers.len());
    keyed.extend(headers.iter().map(|(p, d)| (p.as_str(), *d)));
    let digest = headers_digest(&mut keyed);
    Ok(NativeScriptRun {
        outputs,
        rerun_if_changed,
        rerun_if_env_changed,
        headers: digest,
        headers_read: headers.len(),
        other_reads,
        stderr: <[_]>::to_vec(&ran.stderr),
        wall,
    })
}
