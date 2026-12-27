//! CLI diagnostics for last-answer record writes.

pub(crate) use crate::seal_impl::{Plant, SEAL_MAGIC, Torn, open};
use blaze_run::guarded::GuardedVec;
use blaze_mem::Frame;

use crate::CliError;

pub(crate) fn seal<'f>(last: &[u8], leaves: &[u8], frame: &'f Frame) -> Result<GuardedVec<u8>, CliError> {
    crate::seal_impl::seal(last, leaves, frame).map_err(|err| CliError::Text { what: err.summary() })
}
