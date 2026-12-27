//! Starting a process from what the parent prepared in full, so nothing in the child allocates
//! or locks. On Linux a `clone` that shares the parent's memory and stops the calling thread
//! until the child runs its program (`CLONE_VM | CLONE_VFORK`, as `posix_spawn` does), so a
//! spawn costs the same however large the warm daemon is, where a `fork` copies its page
//! tables; the child joins its cgroup before its program runs, and the pidfd comes back with
//! the pid. On macOS `posix_spawn`, so no code of blaze's runs in the child.
//! What the Linux child may call, and why each is safe there, is on `run`.
//!
//! Why unsafe: nothing safe makes a `clone` whose child runs code, and std's `Command` forks
//! (or `posix_spawn`s with no cgroup join and no pidfd from the same call): a page-table copy
//! per spawn of a large daemon, or a second step that races the child.
//!
//! A spawn whose exec meets `ETXTBSY` is made again, from the parent, of the same program
//! ([`while_busy`], waiting as [`crate::busy`] says). Past its bound the spawn fails, naming the
//! error; never another path, never a copy of the file.

use std::{
    ffi::{CStr, OsStr, OsString},
    io,
    os::{
        fd::{OwnedFd, RawFd},
        unix::{ffi::OsStrExt as _, fs::PermissionsExt as _},
    },
    path::Path,
    ptr,
};

#[cfg(target_os = "linux")]
use std::os::fd::FromRawFd as _;

use crate::busy::while_busy;

// A linked child's spawn: its streams as chosen, its argv[0], its kill at the parent's death.
pub(super) mod streams;

#[cfg(test)]
mod tests;

/// What to start, borrowed: a command's program, arguments, environment and directory.
pub(super) struct Program<'a> {
    pub(super) program: &'a Path,
    pub(super) args: &'a [OsString],
    pub(super) env: &'a [(OsString, OsString)],
    pub(super) dir: &'a Path,
}

/// What the child of a `clone` is asked besides its program and streams.
#[cfg(target_os = "linux")]
pub(super) struct ChildAsk<'a> {
    /// `cgroup.procs` of its cgroup, or -1.
    pub(super) procs: RawFd,
    pub(super) extra: &'a [(RawFd, RawFd)],
    pub(super) group: bool,
    /// Whether it leads a new session (`setsid()` before exec), detached from the parent's group
    /// and controlling terminal.
    pub(super) session: bool,
    /// This process's pid where the child arms `PR_SET_PDEATHSIG(SIGKILL)`; 0: not armed.
    pub(super) parent: libc::pid_t,
}

/// A child started by the Linux clone/vfork path.
#[cfg(target_os = "linux")]
pub(super) struct Cloned { pub(super) pid: libc::pid_t, pub(super) pidfd: OwnedFd }

pub(super) struct Spawned {
    pub(super) pid: libc::pid_t,
    #[cfg(target_os = "linux")]
    pub(super) pidfd: OwnedFd,
    pub(super) stdin: Option<OwnedFd>,
    pub(super) stdout: OwnedFd,
    pub(super) stderr: OwnedFd,
}

/// `program` started with its output piped, its input piped where it has `input` (else
/// `/dev/null`), joining the cgroup whose `cgroup.procs` is `procs` before its program runs.
pub(super) fn spawn(
    program: &Program<'_>,
    input: bool,
    procs: Option<&CStr>,
) -> io::Result<Spawned> {
    spawn_with(program, input, procs, &[], false)
}

/// As [`spawn`], and besides: each `(source, target)` of `extra` is the child's descriptor
/// `target`, a copy of the parent's `source` (`dup2` in the child, after its standard ones),
/// and with `group` the child leads a process group of its own (`setpgid(0, 0)` before its
/// program runs), whose id is its pid, so that one signal reaches it and all it starts.
///
/// The caller ([`super::linked`]) makes every `source` distinct from every `target` and past
/// all of them and 2, and every `target` past 2 and distinct: then no copy lands on a
/// descriptor a later copy still reads, and none on a standard one. Both are true when this
/// returns: the group is made before the program runs (Linux: in the child, which the parent
/// waits for, CLONE_VFORK; macOS: by `posix_spawn` itself, `POSIX_SPAWN_SETPGROUP`).
pub(super) fn spawn_with(
    program: &Program<'_>,
    input: bool,
    procs: Option<&CStr>,
    extra: &[(RawFd, RawFd)],
    group: bool,
) -> io::Result<Spawned> {
    let plan = Plan::new(program)?;
    let (stdin_child, stdin) = match input {
        true => {
            let (read, write) = pipe()?;
            (read, Some(write.into_parent()))
        }
        false => (open(c"/dev/null", rustix::fs::OFlags::RDONLY)?, None),
    };
    let (stdout, stdout_child) = pipe()?;
    let (stderr, stderr_child) = pipe()?;
    let fds = [&stdin_child, &stdout_child, &stderr_child];
    let (stdout, stderr) = (stdout.into_parent(), stderr.into_parent());
    // The child's ends close when this returns: by then the child has its own copies.
    #[cfg(target_os = "linux")]
    {
        let procs = procs.map(|path| open(path, rustix::fs::OFlags::WRONLY)).transpose()?;
        let joins = procs.as_ref().map_or(-1, |it| it.raw());
        let child = ChildAsk { procs: joins, extra, group, session: false, parent: 0 };
        let Cloned { pid, pidfd } = while_busy(|| clone(&plan, fds, &child))?;
        Ok(Spawned { pid, pidfd, stdin, stdout, stderr })
    }
    #[cfg(target_os = "macos")]
    {
        debug_assert!(procs.is_none(), "no cgroups on macOS");
        let pid = posix_spawn(&plan, fds, extra, group, false)?;
        Ok(Spawned { pid, stdin, stdout, stderr })
    }
}

/// The program, its arguments, environment and directory as the system calls take them.
struct Plan {
    program: *const core::ffi::c_char,
    argv: Vec<*const core::ffi::c_char>,
    envp: Vec<*const core::ffi::c_char>,
    dir: *const core::ffi::c_char,
    /// What every pointer above points into: each string NUL-terminated, one after another,
    /// in the thread's byte buffer. A `Vec`'s bytes stay put when it moves, and nothing writes
    /// them once the plan is made.
    _bytes: blaze_mem::scratch::Lent<Vec<u8>>,
}

impl Plan {
    /// [`Plan::named`] with `argv[0]` the program as named.
    fn new(program: &Program<'_>) -> io::Result<Plan> {
        Plan::named(program, None)
    }

    /// As std's spawn makes them: `argv[0]` `arg0` where given, else the program as named; the
    /// environment with a later value of a name replacing an earlier one, in order of name. Its
    /// strings go in the thread's byte buffer, so only the two arrays of pointers are made per
    /// spawn.
    fn named(program: &Program<'_>, arg0: Option<&OsStr>) -> io::Result<Plan> {
        let nul = |what: &str| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                // alloc: an error path.
                format!("{}: {what} has a NUL byte", program.program.display()),
            )
        };
        let mut bytes = blaze_mem::scratch::lend_bytes();
        let push = |bytes: &mut Vec<u8>, parts: &[&[u8]], what: &str| -> io::Result<usize> {
            if parts.iter().any(|it| it.contains(&0)) {
                return Err(nul(what));
            }
            let at = bytes.len();
            for part in parts {
                bytes.extend_from_slice(part);
            }
            bytes.push(0);
            Ok(at)
        };
        let resolved = bytes.len();
        resolve(program.program, program.env, program.dir, &mut bytes)?;
        if bytes.iter().skip(resolved).any(|&byte| byte == 0) {
            return Err(nul("its path"));
        }
        bytes.push(0);
        // Offsets into `bytes` until it is whole, then pointers.
        let offset = |at: usize| ptr::null::<core::ffi::c_char>().wrapping_add(at);
        // alloc: once per spawn, the arguments as the system takes them.
        let mut argv = Vec::with_capacity(program.args.len().min(4096) + 2);
        let name = arg0.unwrap_or(program.program.as_os_str());
        argv.push(offset(push(&mut bytes, &[name.as_bytes()], "its name")?));
        for arg in program.args {
            argv.push(offset(push(&mut bytes, &[arg.as_bytes()], "an argument")?));
        }
        let env = program.env;
        let count = u32::try_from(env.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "too many environment entries"))?;
        // alloc: once per spawn, the environment as the system takes it.
        let mut envp = Vec::with_capacity(env.len().min(4096) + 1);
        // The indices come from 0..count, where count was converted from env.len().
        let entry = |at: u32| {
            let index = usize::try_from(at).map_err(io::Error::other)?;
            env.get(index).ok_or_else(|| io::Error::other("invalid environment index"))
        };
        let name = |at| entry(at).map_or(None, |(key, _)| Some(key.as_bytes()));
        blaze_mem::scratch::with_u32s(|order| {
            order.extend(0..count);
            order.sort_unstable_by(|&a, &b| name(a).cmp(&name(b)).then(a.cmp(&b)));
            let mut entries = order.iter().copied().peekable();
            while let Some(at) = entries.next() {
                let (key, value) = entry(at)?;
                if matches!(entries.peek(), Some(&next) if name(next) == Some(key.as_bytes())) {
                    continue;
                }
                let pair = [key.as_bytes(), b"=", value.as_bytes()];
                envp.push(offset(push(&mut bytes, &pair, "its environment")?));
            }
            Ok::<(), io::Error>(())
        })?;
        let dir = push(&mut bytes, &[program.dir.as_os_str().as_bytes()], "its directory")?;
        let base = bytes.as_ptr().cast::<core::ffi::c_char>();
        for pointer in argv.iter_mut().chain(envp.iter_mut()) {
            *pointer = base.wrapping_add((*pointer).addr());
        }
        argv.push(ptr::null());
        envp.push(ptr::null());
        Ok(Plan {
            program: base.wrapping_add(resolved),
            argv,
            envp,
            dir: base.wrapping_add(dir),
            _bytes: bytes,
        })
    }
}

/// Writes to `into` the file `program` names: itself where it has a `/`, else the first
/// executable file of that name on the command's `PATH`. Relative and empty entries are
/// relative to the command's directory, where the child will run, never the daemon's.
fn resolve(
    program: &Path,
    env: &[(OsString, OsString)],
    dir: &Path,
    into: &mut Vec<u8>,
) -> io::Result<()> {
    let named = program.as_os_str().as_bytes();
    if named.contains(&b'/') {
        into.extend_from_slice(named);
        return Ok(());
    }
    let path = env.iter().rev().find(|(name, _)| name == "PATH").map(|(_, value)| value.as_os_str()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            // alloc: an error path.
            format!("{}: PATH is not set in the command's environment; set PATH or name the program by path", program.display()),
        )
    })?;
    // A relative working directory is relative to the parent once; exec runs after chdir.
    let absolute;
    let dir = if dir.is_absolute() {
        dir
    } else {
        // alloc: a spawn whose working directory is relative.
        absolute = std::env::current_dir()?.join(dir);
        &absolute
    };
    let found = blaze_mem::scratch::with_path(|candidate| {
        for entry in path.as_bytes().split(|&it| it == b':') {
            candidate.as_mut_os_string().clear();
            candidate.push(dir);
            candidate.push(OsStr::from_bytes(entry));
            candidate.push(program);
            let runs = std::fs::metadata(&*candidate)
                .is_ok_and(|it| it.is_file() && it.permissions().mode() & 0o111 != 0);
            if runs {
                into.extend_from_slice(candidate.as_os_str().as_bytes());
                return true;
            }
        }
        false
    });
    match found {
        true => Ok(()),
        false => Err(io::Error::new(
            io::ErrorKind::NotFound,
            // alloc: an error path.
            format!("{} is in no directory of its PATH", program.display()),
        )),
    }
}

use sources::{ExecSource, open, pipe};

/// Only these constructors can supply a child stream. Each owns a close-on-exec
/// descriptor above stderr until the spawn returns, including all busy retries.
mod sources {
    use std::{
        ffi::CStr,
        io,
        os::fd::{AsRawFd as _, OwnedFd, RawFd},
    };

    use rustix::fs::{self, OFlags};

    #[must_use]
    pub(super) struct ExecSource(OwnedFd);

    impl ExecSource {
        pub(super) fn raw(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        pub(super) fn into_parent(self) -> OwnedFd {
            self.0
        }

        // Both callers supply CLOEXEC owners. A low descriptor must move
        // before any child dup2 can overwrite it. Drop the original either way.
        fn above_stdio(fd: OwnedFd) -> io::Result<Self> {
            if fd.as_raw_fd() > 2 {
                return Ok(Self(fd));
            }
            Self::inherited(fd.as_raw_fd())
        }

        pub(super) fn inherited(raw: RawFd) -> io::Result<Self> {
            // SAFETY: the caller holds this descriptor open until it is duplicated.
            let source = unsafe { std::os::fd::BorrowedFd::borrow_raw(raw) };
            let moved = crate::raw::retry_intr(|| rustix::io::fcntl_dupfd_cloexec(source, 3))
                .map_err(super::os_error)?;
            Ok(Self(moved.into()))
        }
    }

    pub(super) fn pipe() -> io::Result<(ExecSource, ExecSource)> {
        let (read, write) = crate::raw::pipe()?;
        Ok((ExecSource::above_stdio(read)?, ExecSource::above_stdio(write)?))
    }

    pub(super) fn open(path: &CStr, access: OFlags) -> io::Result<ExecSource> {
        let flags = access | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let fd = crate::raw::retry_intr(|| fs::open(path, flags, fs::Mode::empty()))
            .map_err(super::os_error)?;
        ExecSource::above_stdio(fd.into())
    }
}

fn os_error(errno: rustix::io::Errno) -> io::Error {
    io::Error::from(errno)
}

#[cfg(target_os = "linux")]
fn os_errno() -> rustix::io::Errno {
    rustix::io::Errno::from_raw_os_error(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO))
}

/// The child's stack: what `run` and the calls it makes need, with room to spare.
#[cfg(target_os = "linux")]
const STACK: usize = 64 << 10;

/// What the child reads, and where it says what failed.
#[cfg(target_os = "linux")]
struct Child<'a> {
    plan: &'a Plan,
    fds: [RawFd; 3],
    /// `cgroup.procs` of its cgroup, or -1.
    procs: RawFd,
    /// Each `(source, target)`: the parent's `source` copied onto the child's `target`
    /// ([`spawn_with`] says why no copy overwrites a later one's source).
    extra: &'a [(RawFd, RawFd)],
    /// Whether it leads a process group of its own.
    group: bool,
    /// Whether it leads a new session (`setsid()` before exec).
    session: bool,
    /// This process's pid where the child arms `PR_SET_PDEATHSIG(SIGKILL)`; 0: not armed.
    parent: libc::pid_t,
    /// The error slot, the one memory of the parent's the child writes, read by the parent only
    /// after the child has exec'd or exited: the step that failed (0: none) and its errno, and
    /// before an error is returned to the parent.
    step: u8,
    failed: core::ffi::c_int,
}

#[cfg(target_os = "linux")]
fn clone(plan: &Plan, fds: [&ExecSource; 3], ask: &ChildAsk<'_>) -> io::Result<Cloned> {
    blaze_mem::scratch::with_bytes(|stack| {
        // alloc: once per thread that spawns, kept: the child's stack, its room unwritten.
        stack.clear();
        stack.reserve(STACK);
        let stack = stack.spare_capacity_mut().get_mut(..STACK)
            .ok_or_else(|| io::Error::other("insufficient child stack"))?;
        clone_on(stack, plan, fds, ask)
    })
}

/// As [`clone`], the child on `stack`.
#[cfg(target_os = "linux")]
fn clone_on(
    stack: &mut [core::mem::MaybeUninit<u8>],
    plan: &Plan,
    fds: [&ExecSource; 3],
    ask: &ChildAsk<'_>,
) -> io::Result<Cloned> {
    
    

    let mut child = Child {
        plan,
        fds: fds.map(ExecSource::raw),
        procs: ask.procs,
        extra: ask.extra,
        group: ask.group,
        session: ask.session,
        parent: ask.parent,
        step: 0,
        failed: 0,
    };
    // The glibc clone trampoline enters the callback on this separate, aligned stack. With
    // CLONE_VFORK this thread remains suspended until the callback execs or exits.
    let top = (stack.as_mut_ptr() as usize + stack.len()) & !15;
    let mut blocked = unsafe { core::mem::zeroed::<libc::sigset_t>() };
    let mut before = unsafe { core::mem::zeroed::<libc::sigset_t>() };
    // SAFETY: both masks live across the call; blocking signals prevents a handler running
    // against shared parent memory in the vfork child.
    if unsafe { libc::sigfillset(&mut blocked) } != 0
        || unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &blocked, &mut before) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut pidfd_raw = -1;
    // SAFETY: the stack has STACK bytes and is used only by the child while the parent is
    // suspended; the child callback uses only syscalls, its stack and its borrowed plan.
    let pid = unsafe {
        libc::clone(
            child_entry,
            top as *mut core::ffi::c_void,
            libc::CLONE_VM | libc::CLONE_VFORK | libc::CLONE_PIDFD | libc::SIGCHLD,
            (&raw mut child).cast(),
            &mut pidfd_raw,
        )
    };
    let clone_error = (pid == -1).then(io::Error::last_os_error);
    // SAFETY: this is the mask returned from the successful pthread_sigmask above.
    let restore = unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &before, ptr::null_mut()) };
    if let Some(error) = clone_error {
        return Err(error);
    }
    if restore != 0 || pidfd_raw < 0 {
        super::kill(pid);
        _ = super::reap(pid);
        return Err(if restore != 0 {
            io::Error::from_raw_os_error(restore)
        } else {
            io::Error::other("clone did not return a pidfd")
        });
    }
    // SAFETY: CLONE_PIDFD returned a new descriptor, owned only by this parent.
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd_raw) };
    // SAFETY: written by the child, which has run its program or exited; volatile because the
    // compiler cannot see a write made through the pointer given to `start_on_stack`.
    let step = unsafe { ptr::read_volatile(&raw const child.step) };
    // SAFETY: as above.
    let failed = unsafe { ptr::read_volatile(&raw const child.failed) };
    // SAFETY: as above.
    if step == 0 {
        return Ok(Cloned { pid, pidfd });
    }

    #[cfg(target_os = "linux")]
    extern "C" fn child_entry(arg: *mut core::ffi::c_void) -> core::ffi::c_int {
        // SAFETY: clone_on lends this child exclusively while CLONE_VFORK suspends its parent.
        run(unsafe { &mut *arg.cast::<Child<'_>>() })
    }
    _ = super::reap(pid);
    if step == 4 && failed != 0 {
        // Preserve `raw_os_error()` (e.g. ENOENT, ETXTBSY) for `while_busy` and `LinkError.os`,
        // matching macOS `posix_spawn`.
        return Err(io::Error::from_raw_os_error(failed));
    }
    let what = match step {
        1 => "giving it its input and output",
        2 => "putting it in its cgroup",
        3 => "changing to its directory",
        5 => "making it the leader of a process group of its own",
        6 => "giving it its inherited descriptors",
        7 => "arming its kill at its parent's death (PR_SET_PDEATHSIG)",
        8 => "finding its parent alive after arming its kill at the parent's death",
        10 => "making it the leader of a session of its own (setsid)",
        _ => "running its program",
    };
    let error = io::Error::from_raw_os_error(failed);
    // alloc: an error path.
    Err(io::Error::new(error.kind(), format!("{what}: {error}")))
}

/// The child, between `clone` and its program: system calls alone, nothing
/// that allocates, locks, touches TLS `errno`, or could panic. It writes only `Child`, through
/// which the parent hears what failed.
///
/// Its stack is the `STACK` bytes `start_on_stack` lends, with no guard page below them: its
/// deepest frame is this one plus inline `blaze-sys` syscall wrappers, far under `STACK`, and
/// nothing in it recurses or grows the stack by a length it is given.
#[cfg(target_os = "linux")]
fn run(child: &mut Child<'_>) -> i32 {
    use rustix::io::Errno;

    let fail = |child: &mut Child<'_>, step: u8, errno: Errno| -> ! {
        child.failed = errno.raw_os_error();
        child.step = step;
        // SAFETY: the failed child must not return into its parent's shared address space.
        // A shell's "command could not execute" status.
        unsafe { libc::_exit(127) }
    };
    for sig in 1..65 {
        // SAFETY: signal action records are plain C values valid when zeroed.
        let mut old: libc::sigaction = unsafe { core::mem::zeroed() };
        // SAFETY: SIGKILL/SIGSTOP and unrecognised signals fail without touching `old`.
        if unsafe { libc::sigaction(sig, ptr::null(), &mut old) } == -1 {
            continue;
        }
        // Ignored stays ignored across exec, but SIGPIPE, which std ignores in the daemon and
        // gives back to its children.
        if old.sa_sigaction == libc::SIG_IGN && sig != libc::SIGPIPE {
            continue;
        }
        // Signals stay blocked (the parent's mask, inherited from `start_on_stack`) until every
        // handler of the daemon's is reset.
        // SAFETY: install a default handler; the clone parent's signals are masked.
        let mut default: libc::sigaction = unsafe { core::mem::zeroed() };
        default.sa_sigaction = libc::SIG_DFL;
        _ = unsafe { libc::sigaction(sig, &default, ptr::null_mut()) };
    }
    // SAFETY: this mask is initialized before being passed to sigprocmask.
    let mut empty: libc::sigset_t = unsafe { core::mem::zeroed() };
    _ = unsafe { libc::sigemptyset(&mut empty) };
    _ = unsafe { libc::sigprocmask(libc::SIG_SETMASK, &empty, ptr::null_mut()) };
    // Killed when the thread that started it ends (prctl(2), PR_SET_PDEATHSIG: "the 'parent'
    // in this case is considered to be the thread that created this process"). A parent killed
    // before the arming has reparented the child, which `getppid` shows: then it ends now.
    if child.parent != 0 {
        // SAFETY: prctl reads only this integer argument for PR_SET_PDEATHSIG.
        if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) } == -1 {
            fail(child, 7, os_errno());
        }
        // SAFETY: getppid reads no pointers.
        if unsafe { libc::getppid() } != child.parent {
            fail(child, 8, Errno::SRCH);
        }
    }
    // A new session of its own (`setsid`, detached from parent's group and controlling terminal),
    // or a process group of its own (`setpgid(0, 0)`), made before its program runs.
    if child.session {
        // SAFETY: setsid has no pointers or arguments.
        if unsafe { libc::setsid() } == -1 {
            fail(child, 10, os_errno());
        }
    } else if child.group {
        // SAFETY: setpgid reads only process IDs.
        if unsafe { libc::setpgid(0, 0) } == -1 {
            fail(child, 5, os_errno());
        }
    }
    for (target, fd) in (0..).zip(child.fds) {
        // SAFETY: both descriptor numbers are valid in the child until duplicated.
        if unsafe { libc::dup2(fd, target) } == -1 {
            fail(child, 1, os_errno());
        }
    }
    // Join before extra targets can overwrite the cgroup descriptor.
    if child.procs >= 0 {
        // SAFETY: the descriptor and byte remain live for the duration of this write.
        match unsafe { libc::write(child.procs, b"0".as_ptr().cast(), 1) } {
            1 => {}
            -1 => fail(child, 2, os_errno()),
            _ => fail(child, 2, Errno::IO),
        }
    }
    // After the standard three, so none of these lands on a descriptor they still read; each
    // source is past every target (`spawn_with`), so none lands on a later one's source.
    for &(source, target) in child.extra {
        // SAFETY: both descriptor numbers are valid until the child's exec.
        if unsafe { libc::dup2(source, target) } == -1 {
            fail(child, 6, os_errno());
        }
    }
    // SAFETY: `child.plan.dir` is a live NUL-terminated path kept by the parent until `clone_on` returns.
    if unsafe { libc::chdir(child.plan.dir) } == -1 {
        fail(child, 3, os_errno());
    }
    // SAFETY: `plan.program` is a live NUL-terminated path and `plan.argv`/`plan.envp`
    // are NULL-terminated arrays kept alive by the parent until exec replaces the child.
    // SAFETY: all NUL-terminated argument strings and both NULL-terminated arrays remain
    // valid until exec replaces this address space or this child exits.
    _ = unsafe { libc::execve(child.plan.program, child.plan.argv.as_ptr(), child.plan.envp.as_ptr()) };
    fail(child, 4, os_errno())
}

/// `extra`, `group` and `session` as [`spawn_with`] says: one `posix_spawn_file_actions_adddup2`
/// per extra, after the standard three (under `CLOEXEC_DEFAULT` a descriptor a file action gives
/// is the one kept open), `POSIX_SPAWN_SETSID` when `session` is set, else `POSIX_SPAWN_SETPGROUP`
/// with group 0, the child's own pid.
#[cfg(target_os = "macos")]
fn posix_spawn(
    plan: &Plan,
    fds: [&ExecSource; 3],
    extra: &[(RawFd, RawFd)],
    group: bool,
    session: bool,
) -> io::Result<libc::pid_t> {
    unsafe extern "C" {
        fn posix_spawn_file_actions_addchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            path: *const core::ffi::c_char,
        ) -> core::ffi::c_int;
        // Declared here: POSIX's symbol in libSystem (spawn.h).
        fn posix_spawnattr_setpgroup(
            attr: *mut libc::posix_spawnattr_t,
            pgroup: libc::pid_t,
        ) -> core::ffi::c_int;
    }
    /// Every descriptor not given by a file action is closed in the child (Apple's).
    const CLOEXEC_DEFAULT: i16 = 0x4000;
    /// The group of `posix_spawnattr_setpgroup` is set before the program runs (spawn.h).
    const SETPGROUP: i16 = 0x0002;
    /// The child starts a new session (`setsid`) before the program runs (Apple `<sys/spawn.h>`).
    const SETSID: i16 = 0x0400;
    struct Actions(libc::posix_spawn_file_actions_t);
    impl Drop for Actions {
        fn drop(&mut self) {
            // SAFETY: constructed only after successful initialization, owned once.
            unsafe { libc::posix_spawn_file_actions_destroy(&mut self.0) };
        }
    }
    struct Attr(libc::posix_spawnattr_t);
    impl Drop for Attr {
        fn drop(&mut self) {
            // SAFETY: constructed only after successful initialization, owned once.
            unsafe { libc::posix_spawnattr_destroy(&mut self.0) };
        }
    }
    let check = |code: core::ffi::c_int| match code {
        0 => Ok(()),
        _ => Err(io::Error::from_raw_os_error(code)),
    };
    let mut actions: libc::posix_spawn_file_actions_t = ptr::null_mut();
    // SAFETY: a `posix_spawn_file_actions_t` to make.
    check(unsafe { libc::posix_spawn_file_actions_init(&mut actions) })?;
    let mut actions = Actions(actions);
    let mut attr: libc::posix_spawnattr_t = ptr::null_mut();
    // SAFETY: a `posix_spawnattr_t` to make.
    check(unsafe { libc::posix_spawnattr_init(&mut attr) })?;
    let mut attr = Attr(attr);
    for (target, fd) in (0..).zip(fds.map(ExecSource::raw)) {
        // SAFETY: made above; an open descriptor onto one of 0, 1 and 2.
        check(unsafe { libc::posix_spawn_file_actions_adddup2(&mut actions.0, fd, target) })?;
    }
    for &(source, target) in extra {
        // SAFETY: made above; an open descriptor onto a target past 2 that no later action
        // reads (`spawn_with`).
        check(unsafe { libc::posix_spawn_file_actions_adddup2(&mut actions.0, source, target) })?;
    }
    if group && !session {
        // SAFETY: made above; group 0 is the child's own pid.
        check(unsafe { posix_spawnattr_setpgroup(&mut attr.0, 0) })?;
    }
    // SAFETY: made above; a NUL-terminated path kept until the spawn.
    check(unsafe { posix_spawn_file_actions_addchdir_np(&mut actions.0, plan.dir) })?;
    // SIGPIPE, which std ignores in the daemon, back to its default in the child, and the
    // child's mask empty, as std's spawn makes them. On macOS `sigset_t` is an integer.
    let mut defaults: libc::sigset_t = 0;
    // SAFETY: defaults is writable and SIGPIPE is a valid signal.
    if unsafe { libc::sigaddset(&mut defaults, libc::SIGPIPE) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: made above; a `sigset_t` to read.
    check(unsafe { libc::posix_spawnattr_setsigdefault(&mut attr.0, &defaults) })?;
    let none: libc::sigset_t = 0;
    // SAFETY: as above.
    check(unsafe { libc::posix_spawnattr_setsigmask(&mut attr.0, &none) })?;
    let signals = core::ffi::c_short::try_from(libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;
    let flags = CLOEXEC_DEFAULT | signals
        | if session {
            SETSID
        } else if group {
            SETPGROUP
        } else {
            0
        };
    // SAFETY: made above.
    check(unsafe { libc::posix_spawnattr_setflags(&mut attr.0, flags) })?;
    let mut pid = 0;
    while_busy(|| {
        loop {
            // SAFETY: a NUL-terminated path, the actions and attributes made above, and two
            // NULL-terminated arrays of NUL-terminated strings kept by `plan`.
            let result = check(unsafe {
                libc::posix_spawn(
                    &mut pid,
                    plan.program,
                    &actions.0,
                    &attr.0,
                    plan.argv.as_ptr().cast(),
                    plan.envp.as_ptr().cast(),
                )
            });
            if result.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::Interrupted) {
                continue;
            }
            return result;
        }
    })?;
    Ok(pid)
}
