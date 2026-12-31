//! `poll`, the wait on descriptors of every Unix.

use crate::raw::PollFd;
use rustix::io::Errno;
use std::{io, time::Duration};

use super::{Clock, Deadline, Once, WaitError, Waited, until};

/// Waits for one of `fds` to be ready for its `events`, until `deadline` on `clock` (forever
/// for `None`): how many are ready, their `revents` set. With [`Deadline::PASSED`] it makes
/// exactly one `poll` with a timeout of 0, which looks and never blocks.
pub(crate) fn readable(
    what: &'static str,
    fds: &mut [PollFd],
    deadline: Option<Deadline>,
    clock: &impl Clock,
) -> Result<Waited<usize>, WaitError> {
    libc::nfds_t::try_from(fds.len()).map_err(|_| {
        WaitError::io(what, io::Error::new(io::ErrorKind::InvalidInput, "too many descriptors"))
    })?;
    until(what, clock, deadline, |left| {
        let timeout = left.map(|left| {
            // Rounded up, so a wait shorter than a millisecond is not a spin.
            let rounded = left.as_millis() + u128::from(left.subsec_nanos() % 1_000_000 != 0);
            let ms = core::ffi::c_int::try_from(rounded).unwrap_or(core::ffi::c_int::MAX);
            Duration::from_millis(u64::from(ms.unsigned_abs()))
        });
        let ms =
            timeout.map_or(-1, |duration| i32::try_from(duration.as_millis()).unwrap_or(i32::MAX));
        match crate::raw::unix::poll_once(fds, ms) {
            Ok(0) => Ok(Once::TimedOut),
            Ok(ready) => Ok(Once::Ready(ready)),
            Err(error) if error.raw_os_error() == Some(Errno::INTR.raw_os_error()) => {
                Ok(Once::Interrupted)
            }
            // The kernel could not allocate for the call this time.
            Err(error) if error.raw_os_error() == Some(Errno::AGAIN.raw_os_error()) => {
                Ok(Once::Spurious)
            }
            Err(error) => Err(error),
        }
    })
}
