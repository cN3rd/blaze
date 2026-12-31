//! Linked child process helpers.

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[expect(
    unsafe_code,
    reason = "adopt descriptors and pass live argument buffers to vfork or posix_spawn"
)]
mod spawn;

pub mod linked;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::io;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn reap(pid: libc::pid_t) -> io::Result<(core::ffi::c_int, libc::rusage)> {
    #[cfg(target_os = "linux")]
    let reaped = {
        let clock = crate::wait::Monotonic::new();
        match crate::wait::reap("a child's exit, to reap it", pid, None, &clock) {
            Ok(crate::wait::Waited::Ready(reaped)) => Ok(reaped),
            Ok(crate::wait::Waited::Deadline) => {
                Err(io::Error::other("a reap with no deadline ended at one"))
            }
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
    reaped
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kill(pid: libc::pid_t) {
    crate::raw::kill(pid);
}
