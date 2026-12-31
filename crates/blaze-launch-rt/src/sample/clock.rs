//! The clock the macOS control thread paces its passes by, passed in (rule 75): the driver asks
//! it the time and sleeps through it, never through an ambient call. Tests give a model clock.

use rustix::thread::{NanosleepRelativeResult, nanosleep};
use rustix::time::{ClockId, Timespec, clock_gettime};

use super::SampleError;

/// A monotonic clock in nanoseconds, and a sleep until a time on it.
pub trait Clock {
    fn now_ns(&self) -> Result<u64, SampleError>;
    /// Returns at or after `until_ns`, or early with nothing lost (the caller asks the time
    /// again).
    fn sleep_until_ns(&self, until_ns: u64) -> Result<(), SampleError>;
}

/// The system's monotonic clock (`clock_gettime(CLOCK_MONOTONIC)`) and `nanosleep`.
pub struct Monotonic;

impl Clock for Monotonic {
    fn now_ns(&self) -> Result<u64, SampleError> {
        let now = clock_gettime(ClockId::Monotonic);
        // A monotonic clock is never negative.
        let secs = u64::try_from(now.tv_sec).unwrap_or(0);
        let nanos = u64::try_from(now.tv_nsec).unwrap_or(0);
        Ok(secs.saturating_mul(1_000_000_000).saturating_add(nanos))
    }

    fn sleep_until_ns(&self, until_ns: u64) -> Result<(), SampleError> {
        let now = self.now_ns()?;
        let Some(wait) = until_ns.checked_sub(now) else { return Ok(()) };
        let span = Timespec::try_from(core::time::Duration::from_nanos(wait)).map_err(|_| {
            SampleError::Kernel {
                call: "nanosleep",
                code: rustix::io::Errno::INVAL.raw_os_error(),
                thread: u32::MAX,
            }
        })?;
        match nanosleep(&span) {
            NanosleepRelativeResult::Ok | NanosleepRelativeResult::Interrupted(_) => Ok(()),
            NanosleepRelativeResult::Err(error) => Err(SampleError::Kernel {
                call: "nanosleep",
                code: error.raw_os_error(),
                thread: u32::MAX,
            }),
        }
    }
}
