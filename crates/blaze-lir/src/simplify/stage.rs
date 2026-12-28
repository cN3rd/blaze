//! The linear simplify stage, run whole (docs/plan/design/backend-next.md, D100 point 1):
//! what the Fast tier takes is a body after the trivial inliner ([`inline_trivial`]), scalar
//! replacement ([`scalar_replace`]), copy and constant propagation ([`propagate`]) and dead
//! code and trivial branch removal ([`dead`]), in that order, each once.


use super::{
    AegraphOpts, AlgebraicLawTable, SimplifyError, aegraph_optimize_with_laws, coalesce_cfg, dead,
    propagate, scalar_replace,
};
use crate::{
    Func, Op, View,
    body::{Bodies, BodyId},
    inline::{Bound, InlineError, Inlined, inline_trivial},
};

/// Only Unreachable consumes a source ordinal. Explicit trap codes occupy
/// the full u32 domain, so they too must be interned while rewriting LIR.
#[derive(Clone, Copy)]
pub enum TrapOrigin {
    Unreachable(u32),
    Explicit(u32),
}

/// Bind each input body before inlining or simplification. The inliner copies
/// Trap's immediate verbatim, even across nested frames. Use one identity
/// space for all inputs and keep it live through any cloning or pruning.
/// Returns the number of local Unreachables, or None on mismatched columns or identity overflow.
pub fn bind_traps(
    ops: &mut [u8],
    data: &mut [u32],
    mut intern: impl FnMut(TrapOrigin) -> Option<u32>,
) -> Option<u32> {
    if ops.len() != data.len() {
        return None;
    }
    let mut count = 0u32;
    for (op, word) in ops.iter_mut().zip(data) {
        let origin = if *op == Op::Unreachable.to_byte() {
            let ordinal = count;
            count = count.checked_add(1)?;
            TrapOrigin::Unreachable(ordinal)
        } else if *op == Op::Trap.to_byte() {
            TrapOrigin::Explicit(*word)
        } else {
            continue;
        };
        *word = intern(origin)?;
        *op = Op::Trap.to_byte();
    }
    Some(count)
}

/// Restore before selection. Visit every output Unreachable in layout order
/// with its instruction index, new ordinal and original source index (None
/// for a new sink). Reject mismatched columns, foreign identities and overflowing output counts.
pub fn restore_traps(
    ops: &mut [u8],
    data: &mut [u32],
    origins: &[TrapOrigin],
    mut visit: impl FnMut(usize, u32, Option<u32>),
) -> Option<()> {
    if ops.len() != data.len() {
        return None;
    }
    let mut count = 0u32;
    for (i, (op, word)) in ops.iter_mut().zip(data).enumerate() {
        let source = if *op == Op::Unreachable.to_byte() {
            None
        } else if *op == Op::Trap.to_byte() {
            match *origins.get(usize::try_from(*word).ok()?)? {
                TrapOrigin::Explicit(code) => {
                    *word = code;
                    continue;
                }
                TrapOrigin::Unreachable(ordinal) => {
                    *op = Op::Unreachable.to_byte();
                    *word = 0;
                    Some(ordinal)
                }
            }
        } else {
            continue;
        };
        let ordinal = count;
        count = count.checked_add(1)?;
        visit(i, ordinal, source);
    }
    Some(())
}

/// Linear intra-procedural simplification (`scalar_replace -> propagate -> dead -> coalesce_cfg`),
/// without inlining or quadratic CFG transforms. Shrinks straight-line `ColdFast` helpers and
/// `InlineBody`s before emission and persistence.
pub fn simplify_linear(
    view: View<'_>,
) -> Result<Func, SimplifyError> {
    let replaced = scalar_replace(view)?;
    let propagated = propagate(replaced.view())?;
    let dced = dead(propagated.view())?;
    coalesce_cfg(dced.view())
}

/// The body `view` (whose identity is `root`; its callees from `bodies`) through the whole
/// stage, in `alloc`, verified. Retain the inliner's sorted, unique read list.
pub fn simplify(
    view: View<'_>,
    root: BodyId,
    bodies: &dyn Bodies,
    bound: Bound,
) -> Result<Inlined, SimplifyError> {
    simplify_with_laws(view, root, bodies, bound, AlgebraicLawTable::EMPTY)
}

/// Consume proofs while references still belong to the root body. Inlining
/// can remove a call or import references from a different namespace.
pub fn simplify_with_laws(
    view: View<'_>,
    root: BodyId,
    bodies: &dyn Bodies,
    bound: Bound,
    laws: AlgebraicLawTable<'_>,
) -> Result<Inlined, SimplifyError> {

    let laws = laws.for_body(view, root, bodies);
    let optimized;
    let input = if !laws.is_empty() && (0..view.len()).any(|i| laws.binary(&view, i).is_some()) {
        optimized =
            aegraph_optimize_with_laws(view, AegraphOpts::new(false), laws)?;
        optimized.func.view()
    } else {
        view
    };
    let mut inlined = inline_trivial(input, root, bodies, bound).map_err(from_inline)?;
    let replaced = scalar_replace(inlined.func().view())?;
    let propagated = propagate(replaced.view())?;
    inlined.replace_func(dead(propagated.view())?);
    Ok(inlined)
}

/// The inliner's refusal as the stage's: the same three kinds, unchanged.
fn from_inline(error: InlineError) -> SimplifyError {
    match error {
        InlineError::Build(error) => SimplifyError::Build(error),
        InlineError::Verify(error) => SimplifyError::Verify(error),
        InlineError::Refused { inst, what } => SimplifyError::Refused { inst, what },
    }
}
