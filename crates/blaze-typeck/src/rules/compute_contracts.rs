//! Compute Contract Checking: `Blaze2027` Closed Effects, GPU Device Eligibility,
//! Lexical `with numeric(...)` Refinement, and Convergent Reduction Uniformity
//! (`blaze-typeck::rules::compute_contracts`).
//!
//! Enforces Blaze's compute contracts in a bounded, fixed-stack, `#![no_std]` sans-IO checker
//! with zero heap allocation (Rule 18, Rule 74, Rule 75):
//!
//! 1. **Edition-gated closed effects**: under [`BlazeEdition::Blaze2027`]
//!    (`closed_effects_by_default() == true`), every effect performed by a body must be declared
//!    in its `/ { ... }` row. Runtime capabilities belong in `using`.
//!    Under [`BlazeEdition::Blaze2026_11`] or plain Rust editions
//!    (`None`), unmarked host bodies remain open.
//! 2. **GPU/compute device eligibility**: inside a device body (`device_mode: Some(mode)`),
//!    verifies effects via [`check_device_eligible`] and mints a sealed [`DeviceProof`] token
//!    (Rule 74), rejecting host-only effects (`block`, `diverge`, `state`, `suspend`,
//!    and `panic` in [`DeviceMode::StrictNoPanic`]).
//! 3. **Lexical `with numeric(...)` scope stack**: tracks active [`NumericContract`] scopes up
//!    to [`MAX_NUMERIC_SCOPE_DEPTH`] (`32`) starting at [`NumericContract::STRICT`], verifies
//!    callee refinement via [`check_numeric_refinement`] to mint a zero-sized [`NumericProof`],
//!    and gates online/tree reductions (`allows_online_reduction`) and tensor-core lowering
//!    (`allows_tensor_core`).
//! 4. **Convergent reduction uniformity**: rejects workgroup- or subgroup-convergent reductions
//!    invoked under divergent control flow ([`Uniformity`]).

#![blaze::sans_io]
#![forbid(unsafe_code)]

use core::fmt;

use blaze_ty::effect_ty::{
    DeviceIneligibleReason, DeviceMode, DeviceProof, EffectSet, check_device_eligible,
};
use blaze_ty::numeric_contract::{
    NumericContract, NumericContractError, NumericProof, check_numeric_refinement,
};
use edition::BlazeEdition;

use crate::rules::uniformity::Uniformity;

/// Maximum lexical nesting depth for `with numeric(...)` scopes (Rule 18: bounded stack).
///
/// Depth `1` is the implicit root [`NumericContract::STRICT`] frame; up to
/// `MAX_NUMERIC_SCOPE_DEPTH - 1` nested `with numeric(...)` blocks may be active at once.
pub(crate) const MAX_NUMERIC_SCOPE_DEPTH: u8 = 32;

const MAX_NUMERIC_STACK: usize = blaze_own::blaze_int::Cast::<u8, usize>::widen(MAX_NUMERIC_SCOPE_DEPTH) - 1;

/// Typed diagnostic emitted by [`ComputeContractChecker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ComputeContractDiag {
    /// Under [`BlazeEdition::Blaze2027`] (`closed_effects_by_default`), the body performed
    /// intrinsic effects missing from its declared `/ { ... }` row.
    UndeclaredEffectInBlaze2027 { missing: EffectSet },
    /// A GPU/compute device body performed effects forbidden under its [`DeviceMode`].
    DeviceIneligible(DeviceIneligibleReason),
    /// A callee's [`NumericContract`] failed to refine the active lexical `with numeric(...)`
    /// scope contract.
    NumericRefinementViolation(NumericContractError),
    /// Nesting of `with numeric(...)` scopes exceeded [`MAX_NUMERIC_SCOPE_DEPTH`].
    NumericStackOverflow { max_depth: u8 },
    /// A workgroup- or subgroup-convergent reduction was attempted under insufficiently uniform
    /// control flow (e.g. [`Uniformity::Varying`]).
    DivergentReduction { required: Uniformity, found: Uniformity },
}

blaze_own::enum_from!(ComputeContractDiag {
    DeviceIneligible(DeviceIneligibleReason),
    NumericRefinementViolation(NumericContractError),
});

impl fmt::Display for ComputeContractDiag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            ComputeContractDiag::UndeclaredEffectInBlaze2027 { missing } => {
                write!(
                    f,
                    "undeclared effects in `2024` closed-effect body: add {missing} to the signature"
                )
            }
            ComputeContractDiag::DeviceIneligible(reason) => fmt::Display::fmt(&reason, f),
            ComputeContractDiag::NumericRefinementViolation(err) => fmt::Display::fmt(&err, f),
            ComputeContractDiag::NumericStackOverflow { max_depth } => {
                write!(
                    f,
                    "lexical `with numeric(...)` nesting exceeded maximum depth of {max_depth}"
                )
            }
            ComputeContractDiag::DivergentReduction { required, found } => {
                write!(
                    f,
                    "convergent reduction requires '{}' control flow, but enclosing control flow is '{}'",
                    required.as_str(),
                    found.as_str()
                )
            }
        }
    }
}

impl core::error::Error for ComputeContractDiag {}

/// Bounded, fixed-stack, zero-allocation sans-IO compute contract checker for one function body.
///
/// Combines:
/// - [`BlazeEdition::closed_effects_by_default`] closed-effect enforcement,
/// - GPU [`DeviceMode`] eligibility verification returning [`DeviceProof`],
/// - a bounded lexical stack of [`NumericContract`] scopes (`[NumericContract; 32]`) returning
///   [`NumericProof`] on callee refinement checks, and
/// - current control-flow [`Uniformity`] verification for convergent reductions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ComputeContractChecker {
    edition: Option<BlazeEdition>,
    closed_effects_default: bool,
    declared_effects: EffectSet,
    device_mode: Option<DeviceMode>,
    current_numeric: NumericContract,
    numeric_stack: [NumericContract; MAX_NUMERIC_STACK],
    numeric_depth: u8,
    ctrl_uniformity: Uniformity,
}

impl ComputeContractChecker {
    /// Creates a checker configured for `edition`, `declared_effects` (`/ { ... }`), and
    /// optional GPU `device_mode`.
    ///
    /// Starts with a single root [`NumericContract::STRICT`] scope (`numeric_depth == 1`) and
    /// [`Uniformity::Uniform`] control flow.
    #[inline]
    pub(crate) const fn for_edition(
        edition: Option<BlazeEdition>,
        declared_effects: EffectSet,
        device_mode: Option<DeviceMode>,
    ) -> Self {
        let closed_effects_default = match edition {
            Some(ed) => ed.closed_effects_by_default(),
            None => false,
        };
        Self {
            edition,
            closed_effects_default,
            declared_effects,
            device_mode,
            current_numeric: NumericContract::STRICT,
            numeric_stack: [NumericContract::STRICT; MAX_NUMERIC_STACK],
            numeric_depth: 1,
            ctrl_uniformity: Uniformity::Uniform,
        }
    }

    /// Blaze edition governing this body (`None` for plain Rust editions).
    #[inline]
    pub(crate) const fn edition(&self) -> Option<BlazeEdition> {
        self.edition
    }

    /// Whether undeclared effects are rejected by default for this body (`true` on `Blaze2027`).
    #[inline]
    pub(crate) const fn closed_effects_by_default(&self) -> bool {
        self.closed_effects_default
    }

    /// Declared intrinsic effects on the function signature.
    #[inline]
    pub(crate) const fn declared_effects(&self) -> EffectSet {
        self.declared_effects
    }

    /// Active GPU/compute device mode, if this body executes on a device.
    #[inline]
    pub(crate) const fn device_mode(&self) -> Option<DeviceMode> {
        self.device_mode
    }

    /// Current control-flow uniformity level tracked for convergent reductions.
    #[inline]
    pub(crate) const fn ctrl_uniformity(&self) -> Uniformity {
        self.ctrl_uniformity
    }

    /// Sets the active control-flow uniformity level (for syncing with `UniformityTracker` or
    /// restoring uniformity after exiting a branch).
    #[inline]
    pub(crate) fn set_ctrl_uniformity(&mut self, uniformity: Uniformity) {
        self.ctrl_uniformity = uniformity;
    }

    /// Joins `branch` into the active control-flow uniformity and returns the new joined level.
    #[inline]
    pub(crate) fn join_ctrl_uniformity(&mut self, branch: Uniformity) -> Uniformity {
        self.ctrl_uniformity = self.ctrl_uniformity.join(branch);
        self.ctrl_uniformity
    }

    /// Current active depth of the lexical `with numeric(...)` stack (`1..=32`).
    #[inline]
    pub(crate) const fn numeric_depth(&self) -> u8 {
        self.numeric_depth
    }

    /// Active [`NumericContract`] at the top of the lexical scope stack.
    #[inline]
    pub(crate) const fn current_numeric(&self) -> NumericContract {
        self.current_numeric
    }

    /// Enters a nested lexical `with numeric(inner)` scope.
    ///
    /// Returns [`ComputeContractDiag::NumericStackOverflow`] if nesting would exceed
    /// [`MAX_NUMERIC_SCOPE_DEPTH`].
    #[inline]
    pub(crate) fn push_numeric_scope(
        &mut self,
        inner: NumericContract,
    ) -> Result<(), ComputeContractDiag> {
        let slot = self.numeric_depth.checked_sub(1)
            .and_then(|idx| self.numeric_stack.get_mut(usize::from(idx)))
            .ok_or(ComputeContractDiag::NumericStackOverflow {
                max_depth: MAX_NUMERIC_SCOPE_DEPTH,
            })?;
        *slot = core::mem::replace(&mut self.current_numeric, inner);
        self.numeric_depth += 1;
        Ok(())
    }

    /// Exits the innermost lexical `with numeric(...)` scope, returning the popped contract.
    ///
    /// Returns `None` when already at the root [`NumericContract::STRICT`] frame (depth `1`).
    #[inline]
    pub(crate) fn pop_numeric_scope(&mut self) -> Option<NumericContract> {
        let idx = usize::from(self.numeric_depth.checked_sub(2)?);
        let slot = self.numeric_stack.get_mut(idx)?;
        let parent = core::mem::replace(slot, NumericContract::STRICT);
        self.numeric_depth -= 1;
        Some(core::mem::replace(&mut self.current_numeric, parent))
    }

    /// Verifies the body's observed `actual` [`EffectSet`] against both GPU device eligibility
    /// (when `device_mode` is `Some`) and [`BlazeEdition::Blaze2027`] closed-effect defaults.
    ///
    /// Returns:
    /// - `Ok(Some(proof))` with a sealed [`DeviceProof`] (Rule 74) for a valid device body,
    /// - `Ok(None)` for a valid host body, or
    /// - `Err(ComputeContractDiag::DeviceIneligible(..))` /
    ///   `Err(ComputeContractDiag::UndeclaredEffectInBlaze2027 { .. })` on contract violation.
    #[inline]
    pub(crate) const fn check_body_effects(
        &self,
        actual: EffectSet,
    ) -> Result<Option<DeviceProof>, ComputeContractDiag> {
        let proof = match self.device_mode {
            Some(mode) => match check_device_eligible(actual, mode) {
                Ok(p) => Some(p),
                Err(reason) => return Err(ComputeContractDiag::DeviceIneligible(reason)),
            },
            None => None,
        };

        if self.closed_effects_default {
            let allowed_declared = if self.device_mode.is_some() {
                self.declared_effects.union(EffectSet::DEVICE)
            } else {
                self.declared_effects
            };
            let missing = actual.difference(allowed_declared);
            if !missing.is_pure() {
                return Err(ComputeContractDiag::UndeclaredEffectInBlaze2027 { missing });
            }
        }

        Ok(proof)
    }

    /// Verifies that calling a callee with `callee_contract` refines the active lexical
    /// [`NumericContract`] (`callee_contract ⊑ self.current_numeric()`), minting a zero-sized
    /// [`NumericProof`] witness (Rule 74) on success.
    #[inline]
    pub(crate) const fn check_callee_numeric(
        &self,
        callee_contract: NumericContract,
    ) -> Result<NumericProof, ComputeContractDiag> {
        match check_numeric_refinement(callee_contract, self.current_numeric()) {
            Ok(proof) => Ok(proof),
            Err(err) => Err(ComputeContractDiag::NumericRefinementViolation(err)),
        }
    }

    /// Verifies that a workgroup- or subgroup-convergent reduction requiring `required`
    /// uniformity executes under sufficiently uniform control flow (`ctrl_uniformity <= required`).
    #[inline]
    pub(crate) const fn check_convergent_reduction(
        &self,
        required: Uniformity,
    ) -> Result<(), ComputeContractDiag> {
        if self.ctrl_uniformity.satisfies(required) {
            Ok(())
        } else {
            Err(ComputeContractDiag::DivergentReduction {
                required,
                found: self.ctrl_uniformity,
            })
        }
    }

    /// Returns `true` iff the active lexical [`NumericContract`] permits non-fixed-order
    /// online/tree reductions (`REASSOCIATE` without `DETERMINISTIC`).
    #[inline]
    pub(crate) const fn allows_online_reduction(&self) -> bool {
        self.current_numeric().allows_online_reduction()
    }

    /// Returns `true` iff the active lexical [`NumericContract`] permits hardware tensor-core
    /// matrix-multiply-accumulate lowering (`CONTRACT_FMA` + `REASSOCIATE` + widened accumulator).
    #[inline]
    pub(crate) const fn allows_tensor_core(&self) -> bool {
        self.current_numeric().allows_tensor_core()
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::{failure, present, success};
    use core::fmt::Write as _;

    use blaze_own::FixedString;
    use blaze_ty::effect_ty::{DeviceMode, EffectSet};
    use blaze_ty::numeric_contract::{
        AccumTy, NumericContract, NumericContractError, NumericFlags, NumericProof,
    };
    use edition::BlazeEdition;

    use super::{ComputeContractChecker, ComputeContractDiag, MAX_NUMERIC_SCOPE_DEPTH};
    use crate::rules::uniformity::Uniformity;

    fn fmt_diag(diag: ComputeContractDiag) -> FixedString<256> {
        let mut out = FixedString::new();
        assert_eq!(write!(&mut out, "{diag}"), Ok(()));
        out
    }

}
