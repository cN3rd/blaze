//! Permute expected types, never the argument expressions or their evaluation order.

use blaze_own::{Alloc, AllocFailure, DropWith, LinearGuard, cap::Vec};
use crate::diag::{About, At, DiagCode};
use crate::error::Stop;
#[cfg(test)]
use crate::error::{CheckError, Malformed};
use crate::ids::{ExprId, ItemKey, List, Name};
use crate::machine::Machine;
use crate::ty::{Ty, TyList, TypeCtx};
use crate::world::World;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CallArgSpec {
    pub expr: ExprId,
    pub label: Option<Name>,
    /// An explicit source offset, including zero, or no usable source span.
    pub span_start: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgBindingError {
    DuplicateLabel(Name),
    UnknownLabel(Name),
    MissingRequiredParam(Name),
    PositionalAfterNamed(ExprId),
    ArityMismatch,
    Alloc(AllocFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArgSlotMapping {
    pub source_index: usize,
    pub param_index: usize,
    pub expr: ExprId,
    pub labeled: bool,
}

/// Release both columns with `drop_with(alloc)`.
#[blaze::linear]
pub struct ArgBindingPlan {
    pub source_order: Vec<ArgSlotMapping>,
    /// A defaulted parameter has no source expression and maps to `usize::MAX`.
    pub param_to_source: Vec<usize>,
}

impl ArgBindingPlan {
    pub(crate) fn source_to_param(plan: Option<&Self>, source: usize) -> usize {
        plan.and_then(|p| p.source_order.get(source)).map_or(source, |slot| slot.param_index)
    }

    pub(crate) fn param_to_source(plan: Option<&Self>, param: usize) -> usize {
        plan.and_then(|p| p.param_to_source.get(param)).copied().unwrap_or(param)
    }
}

impl DropWith<Alloc<'_>> for ArgBindingPlan {
    #[blaze::consumes]
    fn drop_with(self, alloc: Alloc<'_>) {
        self.source_order.drop_with(alloc);
        self.param_to_source.drop_with(alloc);
    }
}

/// Some worlds retain a wildcard key in the parameter name column.
fn param_label(name: Option<Name>) -> Option<Name> {
    name.filter(|&name| name != Name::of("_"))
}

/// Replay an already checked call after removing the receiver and capabilities.
/// Supply the full name column through the last bound parameter. A label can
/// skip earlier defaults. Checking a fresh call requires the declaration flags.
pub fn bind_named_call_args(
    params: &[Option<Name>], args: &[CallArgSpec],
    alloc: Alloc<'_>,
) -> Result<ArgBindingPlan, ArgBindingError> {
    bind_explicit_args(params.len(), params, Defaults::Replay, args, alloc)
}

enum Defaults<'a> {
    Replay,
    Declared(&'a [bool]),
}

fn bind_explicit_args(
    arity: usize, params: &[Option<Name>], defaults: Defaults<'_>, args: &[CallArgSpec],
    alloc: Alloc<'_>,
) -> Result<ArgBindingPlan, ArgBindingError> {
    use ArgBindingError::{ArityMismatch, DuplicateLabel, MissingRequiredParam, PositionalAfterNamed, UnknownLabel};
    let mut by_name = crate::zir::Guarded::new(blaze_hash::cap::Map::<Name, usize>::new(), alloc);
    if args.iter().any(|arg| arg.label.is_some()) {
        for (slot, &name) in params.iter().enumerate() {
            if let Some(name) = param_label(name) {
                let previous = by_name.value_mut().try_insert(name, slot, alloc).map_err(|r| ArgBindingError::Alloc(r.why))?;
                if previous.is_some() {
                    return Err(DuplicateLabel(name));
                }
            }
        }
    }
    let mut inverse = crate::scratch_vec(alloc);
    inverse.try_resize(arity, usize::MAX, alloc).map_err(ArgBindingError::Alloc)?;
    let mut slots = crate::scratch_vec(alloc);
    let mut named = false;
    for (source_index, arg) in args.iter().enumerate() {
        let param_index = if let Some(label) = arg.label {
            named = true;
            *by_name.get(&label).ok_or(UnknownLabel(label))?
        } else {
            if named {
                return Err(PositionalAfterNamed(arg.expr));
            }
            source_index
        };
        let previous = inverse.get_mut(param_index).ok_or(ArityMismatch)?;
        if *previous != usize::MAX {
            return Err(DuplicateLabel(arg.label.ok_or(ArityMismatch)?));
        }
        *previous = source_index;
        slots.try_push(ArgSlotMapping { source_index, param_index, expr: arg.expr, labeled: arg.label.is_some() }, alloc)
            .map_err(|r| ArgBindingError::Alloc(r.why))?;
    }
    let missing = match defaults {
        Defaults::Replay => {
            let first_trailing = inverse.iter().rposition(|&source| source != usize::MAX)
                .map_or(0, |slot| slot + 1);
            (first_trailing < arity).then_some(first_trailing)
        }
        Defaults::Declared(flags) => inverse.iter().enumerate().position(|(slot, &source)| {
            source == usize::MAX && flags.get(slot) != Some(&true)
        }),
    };
    if let Some(index) = missing {
        return Err(params.get(index).copied().and_then(param_label).map_or(ArityMismatch, MissingRequiredParam));
    }
    Ok(ArgBindingPlan {
        source_order: LinearGuard::dismiss(slots),
        param_to_source: LinearGuard::dismiss(inverse),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NamedArgFix {
    pub expr: ExprId,
    pub span_start: u32,
    pub name: Name,
}

impl NamedArgFix {
    /// Check the supplied spelling against the interned key before rendering
    /// a zero-width insertion at `span_start`.
    pub fn insertion<'s>(&self, spelling: &'s str) -> Option<impl core::fmt::Display + 's> {
        struct Insertion<'a>(&'a str);
        impl core::fmt::Display for Insertion<'_> {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "{}: ", self.0)
            }
        }
        (Name::of(parameter_text(spelling)) == self.name).then_some(Insertion(spelling))
    }
}

/// Maximal range of identical resolved explicit input types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdjacentSameTypeRun {
    pub start_param: usize,
    pub end_param_exclusive: usize,
}

/// Ordered pairs whose conventional roles permit a two-slot positional run.
pub const CANONICAL_SYMMETRIC_PAIRS: [(Name, Name); 9] = [
    (Name::of("a"), Name::of("b")),
    (Name::of("lhs"), Name::of("rhs")),
    (Name::of("left"), Name::of("right")),
    (Name::of("x"), Name::of("y")),
    (Name::of("lo"), Name::of("hi")),
    (Name::of("min"), Name::of("max")),
    (Name::of("first"), Name::of("second")),
    (Name::of("p"), Name::of("q")),
    (Name::of("u"), Name::of("v")),
];

pub fn is_canonical_symmetric_pair(first: Name, second: Name) -> bool {
    CANONICAL_SYMMETRIC_PAIRS.contains(&(first, second))
}

pub(crate) fn parameter_text(spelling: &str) -> &str {
    spelling.strip_prefix("r#").unwrap_or(spelling)
}

pub fn is_positional_opt_out_name(name: &str) -> bool {
    parameter_text(name).starts_with('_')
}

/// Only the positional prefix is in canonical parameter order. Unresolved
/// inputs, unlabelable slots and explicit opt-outs interrupt runs. A named or defaulted suffix
/// cannot turn the first two slots of a longer run into a symmetric pair.
fn positional_runs<'s>(
    types: &'s [Option<Ty>], params: &'s [Option<Name>], opt_outs: &'s [bool], args: &[CallArgSpec],
) -> impl Iterator<Item = AdjacentSameTypeRun> + 's {
    let positional = args.iter().take_while(|arg| arg.label.is_none()).count().min(types.len());
    let eligible_type = move |i: usize| {
        param_label(*params.get(i)?)?;
        if opt_outs.get(i) == Some(&true) {
            None
        } else {
            types.get(i).copied().flatten()
        }
    };
    let mut start = 0;
    core::iter::from_fn(move || {
        while start < positional {
            let first = start;
            start += 1;
            if let Some(ty) = eligible_type(first) {
                while start < positional && eligible_type(start) == Some(ty) {
                    start += 1;
                }
                let pair = start - first == 2 && eligible_type(start) != Some(ty)
                    && matches!((params.get(first), params.get(first + 1)),
                        (Some(&Some(a)), Some(&Some(b))) if is_canonical_symmetric_pair(a, b));
                if start - first >= 2 && !pair {
                    return Some(AdjacentSameTypeRun { start_param: first, end_param_exclusive: start });
                }
            }
        }
        None
    })
}

/// All insertions for one call form a single edit. Label the entire positional
/// suffix starting at the first run. Rebind the complete proposed call before
/// offering even the first insertion, including any existing named suffix.
pub fn check_adjacent_same_type_positional<'s>(
    types: &'s [Option<Ty>], params: &'s [Option<Name>], args: &'s [CallArgSpec],
    alloc: Alloc<'_>,
) -> Result<impl Iterator<Item = (AdjacentSameTypeRun, NamedArgFix)> + 's, AllocFailure>
{
    check_adjacent_same_type_positional_with_opt_outs(types, params, &[], args, alloc)
}

/// As above, with explicit positional opt-outs aligned to the parameter slots.
pub fn check_adjacent_same_type_positional_with_opt_outs<'s>(
    types: &'s [Option<Ty>], params: &'s [Option<Name>], opt_outs: &'s [bool], args: &'s [CallArgSpec],
    alloc: Alloc<'_>,
) -> Result<impl Iterator<Item = (AdjacentSameTypeRun, NamedArgFix)> + 's, AllocFailure>
{
    positional_edits(types, params, opt_outs, args, &[], alloc)
}

fn positional_edits<'s>(
    types: &'s [Option<Ty>], params: &'s [Option<Name>], opt_outs: &'s [bool], args: &'s [CallArgSpec],
    defaults: &[bool],
    alloc: Alloc<'_>,
) -> Result<impl Iterator<Item = (AdjacentSameTypeRun, NamedArgFix)> + 's, AllocFailure>
{
    let mut runs = positional_runs(types, params, opt_outs, args).peekable();
    let mut current = runs.next().filter(|run| {
        // Macro expansion can map several arguments to one insertion point.
        // Check the unedited prefix and any existing labels as well.
        let mut previous = None;
        args.iter().enumerate().all(|(i, arg)| {
            let Some(start) = arg.span_start else { return false };
            if previous.is_some_and(|prior| start <= prior) {
                return false;
            }
            previous = Some(start);
            i < run.start_param || arg.label.is_some() || params.get(i).copied().and_then(param_label).is_some()
        })
    });
    if let Some(first) = current {
        let mut post_fix_specs = crate::scratch_vec(alloc);
        post_fix_specs.try_extend_from_slice(args, alloc)?;
        for (index, spec) in post_fix_specs.iter_mut().enumerate().skip(first.start_param) {
            if spec.label.is_none() {
                spec.label = params.get(index).copied().and_then(param_label);
            }
        }
        match bind_explicit_args(params.len(), params, Defaults::Declared(defaults), &post_fix_specs, alloc) {
            Ok(plan) => plan.drop_with(alloc),
            Err(ArgBindingError::Alloc(cause)) => return Err(cause),
            Err(ArgBindingError::DuplicateLabel(_) | ArgBindingError::UnknownLabel(_)
                | ArgBindingError::MissingRequiredParam(_) | ArgBindingError::PositionalAfterNamed(_)
                | ArgBindingError::ArityMismatch) => current = None,
        }
    }
    let mut slot = current.map_or(args.len(), |run| run.start_param);
    Ok(core::iter::from_fn(move || {
        let &CallArgSpec { expr, label: None, span_start: Some(span_start) } = args.get(slot)? else { return None };
        if runs.peek().is_some_and(|run| run.start_param == slot) {
            current = runs.next();
        }
        let name = param_label(*params.get(slot)?)?;
        slot += 1;
        Some((current?, NamedArgFix { expr, span_start, name }))
    }))
}

#[derive(Clone, Copy)]
pub(crate) struct CallSite {
    pub(crate) call: ExprId,
    pub(crate) callee: ItemKey,
    pub(crate) args: List,
    pub(crate) has_self: bool,
    pub(crate) inputs: TyList,
    pub(crate) enclosing_closure: Option<ExprId>,
    invalid: bool,
    omitted_defaults: bool,
}

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, '_, W, C> {
    pub(crate) fn arg_spec(&self, expr: ExprId) -> CallArgSpec {
        if let Ok(i) = self.arg_specs.binary_search_by_key(&expr, |arg| arg.expr)
            && let Some(&spec) = self.arg_specs.get(i)
        {
            return spec;
        }
        let range = self.body.expr_range(expr);
        CallArgSpec { expr, label: None, span_start: (range.start < range.end).then_some(range.start) }
    }

    pub(super) fn reject_arg_labels(&mut self, call: ExprId, args: List) -> Result<(), Stop> {
        if !self.arg_specs.is_empty()
            && let Some(label) = self.body.expr_list(args)?.iter().find_map(|&id| self.arg_spec(id).label)
        {
            self.diag(DiagCode::UnknownArgLabel, At::Expr(call), About::name(label));
        }
        Ok(())
    }

}

#[cfg(test)]
mod tests {
    use super::{
        ArgBindingError, ArgSlotMapping, CallArgSpec, CheckError, DiagCode, DropWith,
        ExprId, LinearGuard, Malformed, Name, NamedArgFix, bind_named_call_args,
    };
    use crate::body::IntSuffix;
    use crate::fixture::{Bb, Fx};
    use crate::ids::{Edition, UintTy};
    use crate::portable::PNode;
    use crate::world::{Needs, Question, Reads};

    

    #[test]
    fn raw_identifier_opt_out_uses_the_binding_name() {
        assert!(super::is_positional_opt_out_name("r#_offset"));
        assert!(!super::is_positional_opt_out_name("r#offset"));
    }

    #[test]
    fn raw_label_insertion_preserves_the_source_spelling() {
        let fix = NamedArgFix { expr: ExprId(1), span_start: 1, name: Name::of("type") };
        let rendered = fix.insertion("r#type").map(|edit| std::format!("{edit}"));
        assert_eq!(rendered.as_deref(), Some("r#type: "));
        assert!(fix.insertion("r#other").is_none());
    }

    #[test]
    fn replacing_parameter_names_clears_positional_opt_outs() {
        let alloc = blaze_own::testing::heap().alloc();
        let mut fx = Fx::new();
        let unit = fx.unit();
        let item = fx.func("f", 0, &[unit, unit], unit, [].into());
        fx.set_param_name_texts(item, &[Some("r#_offset"), Some("len")]);
        fx.finish();
        {
            let mut reads = Reads::new_in(&fx, alloc);
            assert_eq!(reads.fn_param_positional_opt_out(item), Ok(Some([true, false].as_slice())));
        }
        fx.set_param_names(item, &[Some(Name::of("offset")), Some(Name::of("len"))]);
        let mut reads = Reads::new_in(&fx, alloc);
        assert_eq!(reads.fn_param_positional_opt_out(item), Ok(None));
    }

    #[test]
    fn changing_only_a_positional_or_default_flag_invalidates_the_signature_digest() {
        let alloc = blaze_own::testing::heap().alloc();
        let mut fx = Fx::new();
        let unit = fx.unit();
        let item = fx.func("f", 0, &[unit, unit], unit, [].into());
        fx.set_param_name_texts(item, &[Some("offset"), Some("len")]);
        fx.finish();
        let digest = |world: &Fx| {
            let mut reads = Reads::new_in(world, alloc);
            assert!(matches!(reads.fn_sig(item), Ok(Some(_))));
            let (kept, _) = reads.finish(alloc);
            kept.hash_of(&Question::FnSig(item))
        };
        let original = digest(&fx);
        assert!(original.is_some());
        fx.set_param_positional_opt_out(item, &[true, false]);
        let positional = digest(&fx);
        assert_ne!(positional, original);
        fx.set_param_defaults(item, &[false, true]);
        assert_ne!(digest(&fx), positional);
    }

    #[test]
    fn wildcard_slots_bind_only_positionally() -> Result<(), ArgBindingError> {
        let alloc = blaze_own::testing::heap().alloc();
        let wildcard = Name::of("_");
        let len = Name::of("len");
        let params = [Some(wildcard), Some(wildcard), Some(len)];
        let first = CallArgSpec { expr: ExprId(1), label: None, span_start: Some(1) };
        let second = CallArgSpec { expr: ExprId(2), label: None, span_start: Some(2) };
        let last = CallArgSpec { expr: ExprId(3), label: Some(len), span_start: Some(3) };
        let plan = { bind_named_call_args(&params, &[first, second, last], alloc) }?;
        plan.drop_with(alloc);
        let labeled = CallArgSpec { label: Some(wildcard), ..second };
        let result = { bind_named_call_args(&params, &[first, labeled, last], alloc) };
        assert_eq!(result.map(|plan| plan.drop_with(alloc)), Err(ArgBindingError::UnknownLabel(wildcard)));
        Ok(())
    }

    #[test]
    fn named_argument_can_skip_a_defaulted_leading_parameter() -> Result<(), ArgBindingError> {
        let alloc = blaze_own::testing::heap().alloc();
        let a = Name::of("a");
        let b = Name::of("b");
        let params = [Some(a), Some(b)];
        let args = [CallArgSpec { expr: ExprId(3), label: Some(b), span_start: None }];
        let replay = { bind_named_call_args(&params, &args, alloc) }?;
        let replay = LinearGuard::new(replay, |p| p.drop_with(alloc));
        assert_eq!(replay.param_to_source.as_slice(), &[usize::MAX, 0]);
        let checked = {
            super::bind_explicit_args(params.len(), &params, super::Defaults::Declared(&[true, true]), &args, alloc)
        }?;
        let checked = LinearGuard::new(checked, |p| p.drop_with(alloc));
        assert_eq!(checked.source_order.as_slice(), replay.source_order.as_slice());
        let required = {
            super::bind_explicit_args(params.len(), &params, super::Defaults::Declared(&[false, true]), &args, alloc)
        };
        assert_eq!(required.map(|p| p.drop_with(alloc)), Err(ArgBindingError::MissingRequiredParam(a)));
        Ok(())
    }

    #[test]
    fn labels_bind_once_and_keep_source_order() -> Result<(), ArgBindingError> {
        let alloc = blaze_own::testing::heap().alloc();
        let offset = Name::of("offset");
        let len = Name::of("len");
        let params = [Some(offset), Some(len)];
        let y = CallArgSpec { expr: ExprId(7), label: Some(len), span_start: Some(2) };
        let x = CallArgSpec { expr: ExprId(8), label: Some(offset), span_start: Some(10) };
        let plan = { bind_named_call_args(&params, &[y, x], alloc) }?;
        let plan = LinearGuard::new(plan, |p| p.drop_with(alloc));
        assert_eq!(plan.param_to_source.as_slice(), &[1, 0]);
        assert_eq!(plan.source_order.as_slice(), &[
            ArgSlotMapping { source_index: 0, param_index: 1, expr: y.expr, labeled: true },
            ArgSlotMapping { source_index: 1, param_index: 0, expr: x.expr, labeled: true },
        ]);
        let unknown = Name::of("width");
        let check = |args: &[CallArgSpec]| {
            let result = { bind_named_call_args(&params, args, alloc) };
            result.map(|plan| plan.drop_with(alloc))
        };
        assert_eq!(check(&[x, x]), Err(ArgBindingError::DuplicateLabel(offset)));
        assert_eq!(check(&[x, CallArgSpec { label: Some(unknown), ..y }]), Err(ArgBindingError::UnknownLabel(unknown)));
        assert_eq!(check(&[x]), Err(ArgBindingError::MissingRequiredParam(len)));
        assert_eq!(check(&[x, CallArgSpec { label: None, ..y }]), Err(ArgBindingError::PositionalAfterNamed(y.expr)));
        assert_eq!(check(&[x, y, y]), Err(ArgBindingError::DuplicateLabel(len)));
        let positional = CallArgSpec { expr: ExprId(9), label: None, span_start: Some(20) };
        assert_eq!(check(&[positional, y]), Ok(()));
        let more = [Some(offset), Some(len), Some(unknown)];
        let result = { bind_named_call_args(&more, &[x, y, positional], alloc) };
        assert_eq!(result.map(|plan| plan.drop_with(alloc)), Err(ArgBindingError::PositionalAfterNamed(positional.expr)));
        Ok(())
    }

}
