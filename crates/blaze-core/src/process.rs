//! Linked child process helpers.

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[expect(unsafe_code, reason = "adopt descriptors and pass live argument buffers to vfork or posix_spawn")]
mod spawn;

pub mod linked;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{io, path::{Path, PathBuf}, sync::{atomic::AtomicU64, Mutex}, thread::ThreadId, time::Instant};

#[cfg(any(target_os = "linux", target_os = "macos"))]
static RUNS: AtomicU64 = AtomicU64::new(0);
#[cfg(any(target_os = "linux", target_os = "macos"))]
static CHILDREN: Mutex<Vec<Child>> = Mutex::new(Vec::new());

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Child {
    pid: libc::pid_t,
    run: u64,
    _program: PathBuf,
    _waiter: ThreadId,
    _started: Instant,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Listed { run: u64 }

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Listed {
    fn new(pid: libc::pid_t, run: u64, program: &Path) -> Self {
        CHILDREN.lock().unwrap_or_else(|error| error.into_inner()).push(Child {
            pid, run, _program: program.to_path_buf(), _waiter: std::thread::current().id(), _started: Instant::now(),
        });
        Self { run }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for Listed {
    fn drop(&mut self) {
        _ = self.run;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn reap(pid: libc::pid_t) -> io::Result<(core::ffi::c_int, libc::rusage)> {
    #[cfg(target_os = "linux")]
    let reaped = {
        let clock = crate::wait::Monotonic::new();
        match crate::wait::reap("a child's exit, to reap it", pid, None, &clock) {
            Ok(crate::wait::Waited::Ready(reaped)) => Ok(reaped),
            Ok(crate::wait::Waited::Deadline) => Err(io::Error::other("a reap with no deadline ended at one")),
            Err(error) => Err(io::Error::from(error)),
        }

    };
    #[cfg(target_os = "macos")]
    let reaped = loop {
        match crate::raw::wait4(pid) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            reaped => break reaped,
        }
    };
    if reaped.is_ok() || reaped.as_ref().err().and_then(io::Error::raw_os_error) == Some(rustix::io::Errno::CHILD.raw_os_error()) {
        CHILDREN.lock().unwrap_or_else(|error| error.into_inner()).retain(|child| child.pid != pid);
    }
    reaped
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill(pid: libc::pid_t) {
    crate::raw::kill(pid);
}

