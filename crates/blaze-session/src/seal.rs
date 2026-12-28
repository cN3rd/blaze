//! CLI diagnostics for last-answer record writes.

pub(crate) use crate::seal_impl::{Plant, SEAL_MAGIC, Torn, open};
use blaze_run::guarded::GuardedVec;

use crate::CliError;

pub(crate) fn seal(last: &[u8], leaves: &[u8]) -> Result<GuardedVec<u8>, CliError> {
    crate::seal_impl::seal(last, leaves).map_err(|err| CliError::Text { what: err.summary() })
}
