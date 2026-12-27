//! OS-enforced policy for native children. Prepare all descriptors and BPF before fork.

use std::{io, process::Command, time::Duration};

pub(crate) struct Policy<'a> {
    pub reads: &'a [&'a str],
    pub list_roots: &'a [&'a str],
    pub writes: &'a [&'a str],
    pub executable: &'a str,
    pub sealed: bool,
    pub helpers: &'a [&'a str],
    pub helper_folders: &'a [&'a str],
    pub channels: &'a [&'a str],
    pub memory: u64,
    pub cpu: Duration,
}

#[cfg(target_os = "linux")]
pub(crate) fn sealed_clang(path: &str) -> io::Result<std::fs::File> {
    use std::io::{Read as _, Write as _};
    let host = match (std::env::consts::ARCH, std::env::consts::OS) {
        ("x86_64", "linux") => "x86_64-unknown-linux-gnu",
        ("aarch64", "linux") => "aarch64-unknown-linux-gnu",
        _ => return Err(io::Error::other("no pinned clang for this host")),
    };
    let pin =
        blaze_build_script::shelf_pins::shelf_program(blaze_pins::CLANG_JSON, host, "clang-23")
            .map_err(|e| io::Error::other(e.to_string()))?;
    let mut source = std::fs::File::open(path)?;
    let before = source.metadata()?;
    let flags = match rustix::fs::memfd_create(
        c"blaze-memfd-exec-check",
        rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::EXEC,
    ) {
        Ok(_) => {
            rustix::fs::MemfdFlags::CLOEXEC
                | rustix::fs::MemfdFlags::ALLOW_SEALING
                | rustix::fs::MemfdFlags::EXEC
        }
        Err(rustix::io::Errno::INVAL) => {
            rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING
        }
        Err(e) => return Err(io::Error::other(format!("sealed clang execution unavailable: {e}"))),
    };
    let mut exec = std::fs::File::from(rustix::fs::memfd_create(c"blaze-verified-clang", flags)?);
    let mut hasher = crate::Sha256::new();
    let mut bytes = [0; 64 << 10];
    let mut count = 0u64;
    loop {
        let n = source.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        hasher.update(&bytes[..n]);
        exec.write_all(&bytes[..n])?;
        count += n as u64;
    }
    if count != before.len() || source.metadata()?.modified()? != before.modified()? {
        return Err(io::Error::other("clang changed while being verified"));
    }
    blaze_build_script::shelf_pins::check_member(host, pin, hasher.finish())
        .map_err(|e| io::Error::other(e.to_string()))?;
    rustix::fs::fcntl_add_seals(
        &exec,
        rustix::fs::SealFlags::WRITE
            | rustix::fs::SealFlags::SHRINK
            | rustix::fs::SealFlags::GROW
            | rustix::fs::SealFlags::SEAL,
    )?;
    Ok(exec)
}

pub(crate) fn attach(command: &mut Command, policy: &Policy<'_>) -> io::Result<Prepared> {
    #[cfg(target_os = "linux")]
    return linux::attach(command, policy);
    #[cfg(target_os = "macos")]
    return macos::attach(command, policy);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (command, policy);
        Err(io::Error::other("native process confinement is unavailable on this host"))
    }
}

pub(crate) struct Prepared {
    #[cfg(target_os = "linux")]
    _fd: std::os::fd::OwnedFd,
    #[cfg(target_os = "linux")]
    _bpf: seccompiler::BpfProgram,
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use landlock::{ABI, AccessFs};
    use seccompiler::{
        SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter, SeccompRule,
    };
    use std::{
        collections::BTreeMap,
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::process::CommandExt,
        },
    };

    const ABI_REQUIRED: i64 = 3;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }
    #[repr(C)]
    struct PathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    fn syscall_result(value: libc::c_long) -> io::Result<libc::c_long> {
        if value < 0 { Err(io::Error::last_os_error()) } else { Ok(value) }
    }

    fn add(fd: &OwnedFd, path: &str, access: u64) -> io::Result<()> {
        let canonical = std::fs::canonicalize(path)?;
        let access =
            if canonical.is_dir() { access } else { access & AccessFs::from_file(ABI::V3).bits() };
        let name = CString::new(std::os::unix::ffi::OsStrExt::as_bytes(canonical.as_os_str()))
            .map_err(|_| io::Error::other("NUL in confined path"))?;
        let opened = syscall_result(unsafe {
            libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) as libc::c_long
        })?;
        let opened = unsafe { OwnedFd::from_raw_fd(opened as i32) };
        let attr = PathAttr { allowed_access: access, parent_fd: opened.as_raw_fd() };
        syscall_result(unsafe {
            libc::syscall(libc::SYS_landlock_add_rule, fd.as_raw_fd(), 1, &attr, 0)
        })?;
        Ok(())
    }

    fn runtime_files(fd: &OwnedFd, path: &str, read: u64, roots: &[&str]) -> io::Result<()> {
        use std::io::Read as _;
        let mut magic = [0; 4];
        if std::fs::File::open(path)?.read_exact(&mut magic).is_err() || &magic != b"\x7fELF" {
            return Ok(());
        }
        let loader = if cfg!(target_arch = "x86_64") {
            "/lib64/ld-linux-x86-64.so.2"
        } else {
            "/lib/ld-linux-aarch64.so.1"
        };
        let mut command = Command::new(loader);
        command.arg("--list").arg(path).env_clear();
        let mut allowed = roots.to_vec();
        allowed.push(path);
        allowed.extend(
            ["/lib", "/lib64", "/usr/lib", "/nix/store"]
                .into_iter()
                .filter(|p| std::path::Path::new(p).exists()),
        );
        let probe_policy = Policy {
            reads: &allowed,
            list_roots: &[],
            writes: &[],
            executable: loader,
            sealed: false,
            helpers: &[],
            helper_folders: &[],
            channels: &[],
            memory: 1 << 30,
            cpu: Duration::from_secs(10),
        };
        let prepared = attach_inner(&mut command, &probe_policy, false)?;
        let listed = crate::native_script::run_captured(
            &mut command,
            Duration::from_secs(10),
            1 << 20,
            1 << 20,
        )
        .map_err(|e| io::Error::other(format!("resolve ELF runtime of {path}: {e}")))?;
        drop(prepared);
        if listed.exit != blaze_core::linked::Exit::Exited(0) {
            return Err(io::Error::other(format!(
                "cannot resolve ELF runtime of {path}: {}",
                String::from_utf8_lossy(&listed.stderr)
            )));
        }
        let text = std::str::from_utf8(&listed.stdout).map_err(io::Error::other)?;
        for line in text.lines() {
            let candidate = line
                .split_once("=>")
                .map_or(line, |(_, after)| after)
                .trim()
                .split_whitespace()
                .next()
                .unwrap_or("");
            if candidate.starts_with('/') {
                let real = std::fs::canonicalize(candidate)?;
                if !["/lib", "/lib64", "/usr/lib", "/nix/store"]
                    .iter()
                    .chain(roots.iter())
                    .any(|root| real.starts_with(root))
                {
                    return Err(io::Error::other(format!(
                        "ELF runtime outside declared roots: {}",
                        real.display()
                    )));
                }
                add(fd, candidate, read)?;
            }
        }
        Ok(())
    }

    pub(super) fn attach(command: &mut Command, policy: &Policy<'_>) -> io::Result<Prepared> {
        attach_inner(command, policy, true)
    }

    fn attach_inner(
        command: &mut Command,
        policy: &Policy<'_>,
        resolve_runtime: bool,
    ) -> io::Result<Prepared> {
        let abi =
            syscall_result(unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, 0, 0, 1) })
                .map_err(|e| io::Error::other(format!("Landlock is required: {e}")))?;
        if abi < ABI_REQUIRED {
            return Err(io::Error::other(format!(
                "Landlock ABI {abi} is too old (need {ABI_REQUIRED})"
            )));
        }
        let read = (AccessFs::ReadDir | AccessFs::ReadFile).bits();
        let execute = AccessFs::Execute as u64;
        let write = AccessFs::from_write(ABI::V3).bits();
        let attr = RulesetAttr { handled_access_fs: read | write | execute };
        let fd = syscall_result(unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr,
                std::mem::size_of::<RulesetAttr>(),
                0,
            )
        })?;
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        for path in policy.reads {
            add(&fd, path, read)?;
        }
        for path in policy.list_roots {
            add(&fd, path, AccessFs::ReadDir as u64)?;
        }
        for path in policy.writes {
            add(&fd, path, read | write)?;
        }
        for path in policy.channels {
            add(&fd, path, read | write)?;
        }
        for (path, is_program) in std::iter::once((&policy.executable, true))
            .chain(policy.helpers.iter().map(|path| (path, false)))
        {
            if !std::fs::metadata(path)?.is_file() {
                return Err(io::Error::other(format!("confined executable is not a file: {path}")));
            }
            // A sealed memfd can execute without granting its shelf inode execute.
            add(&fd, path, read | if is_program && policy.sealed { 0 } else { execute })?;
            if resolve_runtime {
                runtime_files(&fd, path, read, policy.reads)?;
            }
        }
        for loader in ["/lib64/ld-linux-x86-64.so.2", "/lib/ld-linux-aarch64.so.1"] {
            if std::path::Path::new(loader).exists() {
                add(&fd, loader, read | execute)?;
            }
        }
        add(&fd, "/dev/null", read | write)?;
        for path in policy.helper_folders {
            add(&fd, path, read | execute)?;
        }

        let deny = SeccompAction::Errno(libc::EPERM as u32);
        let mut rules = BTreeMap::new();
        for number in [
            libc::SYS_ptrace,
            libc::SYS_mount,
            libc::SYS_umount2,
            libc::SYS_pivot_root,
            libc::SYS_setns,
            libc::SYS_unshare,
            libc::SYS_bpf,
            libc::SYS_perf_event_open,
            libc::SYS_keyctl,
            libc::SYS_add_key,
            libc::SYS_request_key,
            libc::SYS_init_module,
            libc::SYS_finit_module,
            libc::SYS_delete_module,
            libc::SYS_io_uring_setup,
            libc::SYS_open_by_handle_at,
            libc::SYS_open_tree,
            libc::SYS_move_mount,
            libc::SYS_fsopen,
            libc::SYS_fsmount,
            libc::SYS_fsconfig,
            libc::SYS_mount_setattr,
            libc::SYS_chroot,
            libc::SYS_kexec_load,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_pidfd_getfd,
        ] {
            rules.insert(number, vec![]);
        }
        let unix = SeccompRule::new(vec![
            SeccompCondition::new(
                0,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::Ne,
                libc::AF_UNIX as u64,
            )
            .map_err(io::Error::other)?,
        ])
        .map_err(io::Error::other)?;
        rules.insert(libc::SYS_socket, vec![unix]);
        let arch = std::env::consts::ARCH.try_into().map_err(io::Error::other)?;
        let filter = SeccompFilter::new(rules, SeccompAction::Allow, deny, arch)
            .map_err(io::Error::other)?;
        let bpf: seccompiler::BpfProgram = filter.try_into().map_err(io::Error::other)?;
        let bpf_ptr = bpf.as_ptr() as usize;
        let bpf_len = bpf.len() as u16;
        let memory = libc::rlimit { rlim_cur: policy.memory, rlim_max: policy.memory };
        let cpu = policy.cpu.as_secs().saturating_add(1).max(1);
        let cpu = libc::rlimit { rlim_cur: cpu, rlim_max: cpu };
        let raw_fd = fd.as_raw_fd();
        unsafe {
            command.pre_exec(move || {
                let program =
                    libc::sock_fprog { len: bpf_len, filter: bpf_ptr as *mut libc::sock_filter };
                if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                    || libc::setrlimit(libc::RLIMIT_AS, &memory) != 0
                    || libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0
                    || libc::syscall(libc::SYS_landlock_restrict_self, raw_fd, 0) != 0
                    || libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0, &program)
                        != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Ok(Prepared { _fd: fd, _bpf: bpf })
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::{ffi::CString, os::unix::process::CommandExt};

    fn quote(path: &str) -> io::Result<String> {
        let real = std::fs::canonicalize(path)?;
        let path = real.to_str().ok_or_else(|| io::Error::other("non-UTF-8 Seatbelt path"))?;
        Ok(format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\"")))
    }
    pub(super) fn attach(command: &mut Command, policy: &Policy<'_>) -> io::Result<Prepared> {
        let mut profile = String::from(
            "(version 1) (deny default) (allow process-fork) (allow sysctl-read) (allow mach-lookup) (allow file-read-metadata) (allow file-read* file-write* (literal \"/dev/null\"))",
        );
        for path in policy.reads.iter().chain(policy.writes.iter()).chain(policy.channels.iter()) {
            let kind = if std::fs::metadata(path)?.is_dir() { "subpath" } else { "literal" };
            profile.push_str(&format!(" (allow file-read* ({kind} {}))", quote(path)?));
        }
        for path in policy.list_roots {
            profile.push_str(&format!(" (allow file-read* (literal {}))", quote(path)?));
        }
        for path in policy.writes.iter().chain(policy.channels.iter()) {
            profile.push_str(&format!(" (allow file-write* (subpath {}))", quote(path)?));
        }
        for path in std::iter::once(&policy.executable).chain(policy.helpers.iter()) {
            profile.push_str(&format!(
                " (allow process-exec (literal {})) (allow file-read* (literal {}))",
                quote(path)?,
                quote(path)?
            ));
        }
        for path in policy.helper_folders {
            profile.push_str(&format!(" (allow process-exec (subpath {}))", quote(path)?));
        }
        let profile = CString::new(profile).map_err(io::Error::other)?;
        let program = command.get_program().to_owned();
        let args: Vec<_> = command.get_args().map(ToOwned::to_owned).collect();
        let env: Vec<_> = command
            .get_envs()
            .filter_map(|(name, value)| value.map(|v| (name.to_owned(), v.to_owned())))
            .collect();
        let cwd = command.get_current_dir().map(ToOwned::to_owned);
        let mut sandbox = Command::new("/usr/bin/sandbox-exec");
        sandbox
            .arg("-p")
            .arg(profile.to_str().map_err(io::Error::other)?)
            .arg(program)
            .args(args)
            .env_clear()
            .envs(env);
        if let Some(cwd) = cwd {
            sandbox.current_dir(cwd);
        }
        let memory = libc::rlimit { rlim_cur: policy.memory, rlim_max: policy.memory };
        let cpu = policy.cpu.as_secs().saturating_add(1).max(1);
        let cpu = libc::rlimit { rlim_cur: cpu, rlim_max: cpu };
        unsafe {
            sandbox.pre_exec(move || {
                if libc::setrlimit(libc::RLIMIT_CPU, &cpu) != 0
                    || libc::setrlimit(libc::RLIMIT_AS, &memory) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        *command = sandbox;
        Ok(Prepared {})
    }
}

#[cfg(all(test, target_os = "linux", feature = "runtime"))]
mod tests {
    use super::*;
    use crate::native_script::run_confined;

    #[test]
    fn real_child_has_read_write_exec_and_memory_boundaries() {
        let base = std::env::current_dir()
            .unwrap()
            .join("target/blaze-confinement-tests")
            .join(format!("{}", std::process::id()));
        let package = base.join("package");
        let out = base.join("out");
        let outside = base.join("home/.ssh-like");
        for dir in [&package, &out, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(package.join("input"), "allowed").unwrap();
        std::fs::write(package.join("unlisted"), "not admitted").unwrap();
        std::fs::write(outside.join("secret"), "denied").unwrap();
        let package = package.to_str().unwrap();
        let out = out.to_str().unwrap();
        let outside = outside.to_str().unwrap();
        let input = format!("{package}/input");
        let policy = Policy {
            reads: &[input.as_str(), "/lib", "/usr/lib"],
            list_roots: &[package],
            writes: &[out],
            executable: "/bin/sh",
            sealed: false,
            helpers: &[],
            helper_folders: &[],
            channels: &[],
            memory: 64 << 20,
            cpu: Duration::from_secs(5),
        };
        let script = format!(
            "read v <{package}/input; test \"$v\" = allowed || exit 9; \
             read v <{package}/unlisted && exit 13; \
             read v <{outside}/secret && exit 10; \
             echo forbidden >{outside}/written && exit 11; \
             /bin/echo forbidden >{out}/unexpected && exit 12; \
             echo allowed >{out}/result; ulimit -v"
        );
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(&script);
        let ran = run_confined(&mut command, Duration::from_secs(5), 4096, 4096, &policy).unwrap();
        assert_eq!(ran.exit, blaze_core::linked::Exit::Exited(0), "{:?}", ran.stderr);
        assert_eq!(std::fs::read_to_string(format!("{out}/result")).unwrap(), "allowed\n");
        assert!(!std::path::Path::new(&format!("{outside}/written")).exists());
        assert_eq!(std::str::from_utf8(&ran.stdout).unwrap().trim(), "65536");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn clang_cannot_include_an_out_of_roots_file() {
        use std::os::{fd::AsRawFd as _, unix::process::CommandExt as _};
        if !std::path::Path::new("/usr/bin/clang").exists() {
            return;
        }
        let base = std::env::current_dir()
            .unwrap()
            .join("target/blaze-confinement-tests")
            .join(format!("clang-{}", std::process::id()));
        let package = base.join("package");
        let outside = base.join("outside");
        for dir in [&package, &outside] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(package.join("input.c"), "int answer = 42;\n").unwrap();
        std::fs::write(outside.join("secret.h"), "int leaked;\n").unwrap();
        let source = package.join("input.c");
        let secret = outside.join("secret.h");
        let package = package.to_str().unwrap();
        let resource = std::process::Command::new("/usr/bin/clang")
            .arg("-print-resource-dir")
            .output()
            .unwrap();
        let resource = std::str::from_utf8(&resource.stdout).unwrap().trim();
        let policy = Policy {
            reads: &[package, resource],
            list_roots: &[],
            writes: &[package],
            executable: "/usr/bin/clang",
            sealed: true,
            helpers: &[],
            helper_folders: &[],
            channels: &[],
            memory: 1 << 30,
            cpu: Duration::from_secs(10),
        };
        let mut exec = std::fs::File::from(
            rustix::fs::memfd_create(
                c"clang-probe-confinement",
                rustix::fs::MemfdFlags::CLOEXEC
                    | rustix::fs::MemfdFlags::ALLOW_SEALING
                    | rustix::fs::MemfdFlags::EXEC,
            )
            .unwrap(),
        );
        std::io::copy(&mut std::fs::File::open("/usr/bin/clang").unwrap(), &mut exec).unwrap();
        rustix::fs::fcntl_add_seals(
            &exec,
            rustix::fs::SealFlags::WRITE
                | rustix::fs::SealFlags::SHRINK
                | rustix::fs::SealFlags::GROW
                | rustix::fs::SealFlags::SEAL,
        )
        .unwrap();
        let binary = format!("/proc/self/fd/{}", exec.as_raw_fd());
        let mut good = Command::new(&binary);
        good.arg0("clang");
        good.args(["-x", "c", "-fsyntax-only"]).arg(&source);
        let ran = run_confined(&mut good, Duration::from_secs(10), 4096, 4096, &policy).unwrap();
        assert_eq!(ran.exit, blaze_core::linked::Exit::Exited(0), "{:?}", ran.stderr);
        let mut by_path = Command::new("/usr/bin/clang");
        by_path.arg("--version");
        assert!(run_confined(&mut by_path, Duration::from_secs(10), 4096, 4096, &policy).is_err());
        let mut bad = Command::new(&binary);
        bad.arg0("clang");
        bad.args(["-x", "c", "-fsyntax-only", "-include"]).arg(&secret).arg(&source);
        let ran = run_confined(&mut bad, Duration::from_secs(10), 4096, 4096, &policy).unwrap();
        assert_ne!(ran.exit, blaze_core::linked::Exit::Exited(0), "clang read an outside header");
        std::fs::remove_dir_all(base).unwrap();
    }
}
