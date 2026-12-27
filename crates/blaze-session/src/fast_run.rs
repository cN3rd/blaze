//! Map fast-run setup failures at the CLI boundary.

use crate::fast_run_core::FastRunError;
pub(crate) use crate::fast_run_core::{
    DirtySlotPatchOutcome, DirtySlotPatchStatus, FastRunEligibility,
    FastRunExecution, FastRunGate, FastRunMode, FastRunPolicy, FastRunProgramFacts,
    InprocIneligibleReason, StageBProgram, is_pure_or_sandboxed_inproc_eligible,
    try_patch_dirty_code_records,
};
use crate::CliError;

impl From<FastRunError> for CliError {
    fn from(error: FastRunError) -> Self {
        Self::Text { what: error.summary() }
    }
}

pub(crate) fn read_opt_inproc_env() -> Result<Option<String>, CliError> {
    crate::fast_run_core::read_opt_inproc_env().map_err(CliError::from)
}
