//! Effect rows on intrinsic operations and settled calls. Each formal tail joins
//! the rows of callbacks that bind it, including any variables they forward.

use blaze_air::const_eval_seam::ConstUsingCaps;
use blaze_ty::CallableCapture;
use blaze_ty::effect_ty::{EffectPolyError, EffectRow, EffectRowSet, EffectSet, EffectVar};
use blaze_zir::body::{BadRow, EffectEntryKind, EffectRowRef, NameIdx, TextAt};

use crate::machine::Machine;
use crate::ty::TypeCtx;
use crate::world::World;

/// Preserve legacy packed authority alongside explicit `using` inputs when
/// CTFE projects the effect row onto its intrinsic bits.
pub fn const_using_caps(row: EffectSet, mut caps: ConstUsingCaps) -> ConstUsingCaps {
    for (bit, cap) in [
        (EffectSet::ALLOC, ConstUsingCaps::ALLOC),
        (EffectSet::FS, ConstUsingCaps::FS),
        (EffectSet::NET, ConstUsingCaps::NET),
    ] {
        if row.contains(bit) {
            caps = caps.union(cap);
        }
    }
    caps
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectRowViolation {
    pub required: EffectRowSet,
    pub allowed: EffectRowSet,
}

fn subset(required: EffectRowSet, allowed: EffectRowSet) -> Result<(), EffectRowViolation> {
    if required.base().is_subset_of(allowed.base())
        && (allowed.base() == EffectSet::ALL_HOST_AND_DEVICE
            || required.vars().iter().all(|v| allowed.vars().contains(v)))
    {
        Ok(())
    } else {
        Err(EffectRowViolation { required, allowed })
    }
}

/// An unbound variable requires the same variable or a base covering every effect.
pub fn check_effect_subset(required: EffectRow, allowed: EffectRow) -> Result<(), EffectRowViolation> {
    subset(required.into(), allowed.into())
}

/// The least binding for callbacks sharing the given tail. No callback leaves the tail free,
/// whereas a known pure callback binds it to the empty set.
pub fn unify_callback_row_vars(
    callee_row: EffectRow,
    callback_arg_rows: &[EffectRow],
) -> Result<Option<(EffectVar, EffectRowSet)>, EffectPolyError> {
    let EffectRow::Poly { var, .. } = callee_row else { return Ok(None) };
    if callback_arg_rows.is_empty() {
        return Ok(None);
    }
    let mut binding = EffectRowSet::PURE;
    for &row in callback_arg_rows {
        binding = binding.union(row.into())?;
    }
    Ok(Some((var, binding)))
}

/// Substitute only the bound variable. The callee's fixed effects are unconditional.
pub fn instantiate_effect_row(
    callee_row: EffectRow,
    subst: Option<(EffectVar, EffectRowSet)>,
) -> Result<EffectRowSet, EffectPolyError> {
    if let (EffectRow::Poly { base, var }, Some((key, binding))) = (callee_row, subst)
        && var == key
    {
        return binding.union(base.into());
    }
    Ok(callee_row.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectRowDecodeError {
    InvalidZir(TextAt),
    UnknownEffect(NameIdx),
    RepeatedEffect(NameIdx),
    InvalidVariable(NameIdx),
    VariableIndex { name: NameIdx, cause: blaze_own::blaze_int::Narrowed },
    MissingVariable,
    Row(EffectPolyError),
}

impl From<BadRow> for EffectRowDecodeError {
    fn from(row: BadRow) -> Self {
        Self::InvalidZir(TextAt::Row(row))
    }
}

// The function's declared tail owns slot zero, as in the driver's FnHeader.
// Number other tails by first use among row variables only. Repeated references
// to a name can have different NameIdx values in the same signature.
fn binder_var(
    view: &blaze_zir::ZirBodyView<'_>, name: NameIdx,
) -> Result<EffectVar, EffectRowDecodeError> {
    let wanted = view.name(name)?;
    let mut owner = None;
    if let Some(row) = view.fn_effect_row()?
        && let Some(&last) = view.rows(row.entries)?.last()
    {
        let entry = view.effect_entry(last)?;
        if entry.kind == EffectEntryKind::RowVar {
            owner = Some(view.name(entry.name)?);
        }
    }
    if owner == Some(wanted) {
        return Ok(EffectVar(0));
    }
    let tails = view.rows.iter().filter_map(|&node| {
        let Ok(entry) = view.effect_entry(node) else { return None };
        (entry.kind == EffectEntryKind::RowVar).then_some(entry.name)
    });
    // Four inline slots cover a typical signature without an allocator.
    // Unlike a single union, the signature can have arbitrarily many tails.
    let mut seen = [None; 4];
    let mut distinct = 0usize;
    for (index, var) in tails.clone().enumerate() {
        let key = view.name(var)?;
        if key == wanted {
            let slot = distinct + usize::from(owner.is_some());
            return blaze_own::blaze_int::len32(slot).map(EffectVar)
                .map_err(|cause| EffectRowDecodeError::VariableIndex { name, cause });
        }
        let [a, b, c, d] = seen;
        let candidate = Some(key);
        if candidate == owner || candidate == a || candidate == b || candidate == c || candidate == d {
            continue;
        }
        if let Some(next) = seen.get_mut(distinct) {
            *next = Some(key);
        } else if tails.clone().take(index).any(|prev| view.name(prev) == Ok(key)) {
            continue;
        }
        distinct += 1;
    }
    Err(EffectRowDecodeError::InvalidVariable(name))
}

/// Decode each row in the enclosing signature's binder.
pub fn decode_zir_effect_row(
    view: &blaze_zir::ZirBodyView<'_>,
    row: EffectRowRef,
) -> Result<EffectRowSet, EffectRowDecodeError> {
    use EffectRowDecodeError as Error;
    let mut result = EffectRowSet::PURE;
    for &node in view.rows(row.entries)? {
        let entry = view.effect_entry(node)?;
        let part = match entry.kind {
            EffectEntryKind::Concrete => {
                let word = view.name_text(entry.name).map_err(Error::InvalidZir)?.trim();
                let bit = EffectSet::from_intrinsic_word(word).ok_or(Error::UnknownEffect(entry.name))?;
                if result.base().contains(bit) {
                    return Err(Error::RepeatedEffect(entry.name));
                }
                EffectRowSet::concrete(bit)
            }
            EffectEntryKind::RowVar => {
                EffectRowSet::poly(EffectSet::PURE, binder_var(view, entry.name)?)
            }
        };
        result = result.union(part).map_err(Error::Row)?;
    }
    if row.is_var && result.vars().is_empty() {
        return Err(Error::MissingVariable);
    }
    Ok(result)
}

/// A written callable may have several free effect variables. Keep those
/// variables until invocation instead of projecting onto a packed FnHeader.
pub type Callable = (CallableCapture, EffectRowSet);

fn capture_from_zir(capture: blaze_zir::CallableCapture) -> CallableCapture {
    match capture {
        blaze_zir::CallableCapture::None => CallableCapture::None,
        blaze_zir::CallableCapture::Ref => CallableCapture::Ref,
        blaze_zir::CallableCapture::RefMut => CallableCapture::RefMut,
        blaze_zir::CallableCapture::Move => CallableCapture::Move,
    }
}

/// Decode one written signature slot or local annotation before type interning.
/// An omitted row on a Blaze function pointer is pure. A path without a
/// callable row retains the existing trait-bound semantics.
pub fn decode_zir_callable(
    view: &blaze_zir::ZirBodyView<'_>, ty: blaze_zir::body::TypeId,
) -> Result<Option<Callable>, EffectRowDecodeError> {
    use blaze_zir::body::{Segment, TypeRef};
    // References preserve the pointee's contract. A valid chain visits each
    // type at most once, even when decoding untrusted ZIR.
    let mut ty = ty;
    let mut node = view.ty(ty)?;
    let mut remaining = view.types.iter();
    while let TypeRef::Ref { inner, .. } = node {
        remaining.next().ok_or(BadRow { column: "cyclic callable reference", tag: 0 })?;
        ty = inner;
        node = view.ty(ty)?;
    }
    if let TypeRef::FnPtr { effects, .. } = node {
        let capture = view.fn_ptr_capture(ty)
            .ok_or(BadRow { column: "fn pointer capture", tag: 0 })?;
        let effects = match effects {
            Some(index) => decode_zir_effect_row(view, view.effect_row(index)?)?,
            None => EffectRowSet::PURE,
        };
        return Ok(Some((capture_from_zir(capture), effects)));
    }
    let TypeRef::Path(path) = node else { return Ok(None) };
    let Some(&last) = view.segments(view.path(path)?)?.last() else { return Ok(None) };
    let Some(row) = view.callable_path_effect_row(last)? else { return Ok(None) };
    let name = Segment::decode(last)?.name.ok_or(BadRow { column: "callable path name", tag: last.tag })?;
    let word = view.name_text(name).map_err(EffectRowDecodeError::InvalidZir)?;
    let capture = if word == "Fn" {
        CallableCapture::Ref
    } else if word == "FnMut" {
        CallableCapture::RefMut
    } else if word == "FnOnce" {
        CallableCapture::Move
    } else {
        return Err(BadRow { column: "callable path", tag: last.tag }.into());
    };
    Ok(Some((capture, decode_zir_effect_row(view, row)?)))
}

pub(crate) fn contract<K: Copy + Ord>(slots: &[(K, Callable)], key: K) -> Option<Callable> {
    let Ok(index) = slots.binary_search_by_key(&key, |slot| slot.0) else { return None };
    slots.get(index).map(|slot| slot.1)
}

impl<W: World, C: TypeCtx> Machine<'_, '_, '_, '_, W, C> {
    pub(super) fn captures_fit(&self, closure: crate::ExprId, allowed: CallableCapture) -> bool {
        use crate::columns::CaptureKind;
        let first = self.captures.partition_point(|row| row.0 < closure);
        self.captures.iter().skip(first).take_while(|row| row.0 == closure).all(|row| {
            let actual = match row.2 {
                CaptureKind::ByRef => CallableCapture::Ref,
                CaptureKind::ByMutRef => CallableCapture::RefMut,
                CaptureKind::ByValue => CallableCapture::Move,
            };
            actual.compatible_with(allowed)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EffectPolyError, EffectRow, EffectRowDecodeError, EffectRowSet, EffectSet, EffectVar,
        check_effect_subset, decode_zir_effect_row, instantiate_effect_row, subset, unify_callback_row_vars,
    };

    #[test]
    fn subset_preserves_fixed_effects_and_free_variables() -> Result<(), EffectPolyError> {
        let state = EffectSet::STATE;
        let block = EffectSet::BLOCK;
        let both = EffectRow::concrete(state.union(block));
        assert_eq!(check_effect_subset(EffectRow::concrete(state), both), Ok(()));
        assert!(check_effect_subset(EffectRow::concrete(state.union(EffectSet::SUSPEND)), both).is_err());
        let e = EffectVar(1);
        let other = EffectVar(2);
        let open = EffectRow::poly(state, e);
        for base in [EffectSet::HOST_ALL, EffectSet::ALL_HOST_AND_DEVICE] {
            for allowed in [EffectRow::concrete(base), EffectRow::poly(base, other)] {
                assert_eq!(check_effect_subset(open, allowed).is_ok(), open.is_subrow_of(allowed));
            }
        }
        assert!(check_effect_subset(EffectRow::poly(state, other), open).is_err());
        assert!(check_effect_subset(open, both).is_err());
        assert!(check_effect_subset(EffectRow::poly(EffectSet::SUSPEND, e), open).is_err());
        assert_eq!(check_effect_subset(EffectRow::poly(EffectSet::PURE, e), open), Ok(()));
        for base in [EffectSet::PURE, state] {
            let row = EffectRow::poly(base, e);
            assert_eq!(unify_callback_row_vars(row, &[])?, None);
            let subst = unify_callback_row_vars(row, &[EffectRow::concrete(block)])?;
            let required = instantiate_effect_row(row, subst)?;
            assert_eq!(required.as_concrete(), Some(base.union(block)));
            assert_eq!(subset(required, both.into()), Ok(()));
            assert!(subset(required, state.into()).is_err());
            let subst = unify_callback_row_vars(row, &[EffectRow::poly(block, other), EffectRow::PURE])?;
            assert_eq!(instantiate_effect_row(row, subst)?, EffectRowSet::poly(base.union(block), other));
            let callbacks = [EffectRow::poly(block, other), EffectRow::poly(state, EffectVar(3))];
            let subst = unify_callback_row_vars(row, &callbacks)?;
            let combined = instantiate_effect_row(row, subst)?;
            assert_eq!(combined.base(), state.union(block));
            assert_eq!(combined.vars(), &[other, EffectVar(3)]);
        }
        Ok(())
    }

    struct Cfg;
    impl blaze_zir::body::Cfg for Cfg {
        fn atom(&mut self, _: &str, _: Option<&str>) -> blaze_zir::body::CfgAnswer {
            blaze_zir::body::CfgAnswer::Yes
        }
    }

    #[test]
    fn written_callable_rows_preserve_capture_and_tail() -> Result<(), &'static str> {
        use blaze_ty::CallableCapture::{Move, None, Ref, RefMut};
        use blaze_zir::body::{TypeId, head};
        for (src, capture) in [
            ("type F = fn() -> B / e;", None),
            ("type F = &mut &fn() -> B / e;", None),
            ("type F = fn[&]() -> B / e;", Ref),
            ("type F = fn[&mut]() -> B / e;", RefMut),
            ("type F = fn[move]() -> B / e;", Move),
            ("type F = Fn() -> B / e;", Ref),
            ("type F = FnMut() -> B / e;", RefMut),
            ("type F = FnOnce() -> B / e;", Move),
        ] {
            let lowered = blaze_zir::body::lower_signature_with_extensions(
                src, blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
                &mut Cfg, blaze_own::testing::heap().alloc(),
            ).map_err(|_| "signature lowering")?;
            let view = lowered.view();
            let id = TypeId(view.head_opt(head::TY).ok_or("missing alias")?);
            let (mode, row) = super::decode_zir_callable(&view, id)
                .map_err(|_| "bad callable")?.ok_or("missing callable")?;
            assert_eq!(mode, capture, "{src}");
            assert_eq!(row.var_count(), 1);
            assert!(subset(row, row).is_ok());
            assert!(subset(row, EffectRowSet::PURE).is_err());
            assert!(subset(EffectSet::BLOCK.into(), row).is_err());
        }
        Ok(())
    }

    #[test]
    fn repeated_tail_names_share_slots_and_distinct_tails_stay_separate() -> Result<(), &'static str> {
        let lowered = blaze_zir::body::lower_signature_with_extensions(
            "fn run(a: fn() / x, b: fn() / x, c: fn() / y, d: fn() / e) / e {}",
            blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
            &mut Cfg, blaze_own::testing::heap().alloc(),
        ).map_err(|_| "signature lowering")?;
        let view = lowered.view();
        let params = view.rows(view.fn_param_rows().ok_or("parameters")?).map_err(|_| "parameter rows")?;
        assert_eq!(params.len(), 4);
        for (&param, slot) in params.iter().zip([1, 1, 2, 0]) {
            let ty = blaze_zir::body::Param::decode(param).map_err(|_| "parameter")?.ty.ok_or("type")?;
            let cb = super::decode_zir_callable(&view, ty).map_err(|_| "callable")?.ok_or("callback")?;
            assert_eq!(cb.1.vars(), &[EffectVar(slot)]);
        }
        Ok(())
    }

    #[test]
    fn borrowed_pointer_preserves_omitted_pure_row() -> Result<(), &'static str> {
        use blaze_zir::body::{TypeId, head};
        let lowered = blaze_zir::body::lower_signature_with_extensions(
            "type F = &fn();", blaze_surface::Edition::E2024, blaze_zir::Extensions::ALL_BLAZE,
            &mut Cfg, blaze_own::testing::heap().alloc(),
        ).map_err(|_| "signature lowering")?;
        let view = lowered.view();
        let id = TypeId(view.head_opt(head::TY).ok_or("missing alias")?);
        let contract = super::decode_zir_callable(&view, id).map_err(|_| "bad callable")?;
        assert_eq!(contract, Some((blaze_ty::CallableCapture::None, EffectRowSet::PURE)));
        Ok(())
    }

    #[test]
    fn decode_retains_intrinsics_and_tail_and_rejects_capabilities() -> Result<(), EffectRowDecodeError> {
        let decode = |source: &str| {
            let lowered = match blaze_zir::body::lower_signature_with_extensions(
                source,
                blaze_surface::Edition::E2024,
                blaze_zir::Extensions::ALL_BLAZE,
                &mut Cfg,
                blaze_own::testing::heap().alloc(),
            ) {
                Ok(lowered) => lowered,
                Err(need) => panic!("cannot lower fixture {source}: {need:?}"),
            };
            let view = lowered.view();
            let row = view.fn_effect_row()?.ok_or(EffectRowDecodeError::MissingVariable)?;
            decode_zir_effect_row(&view, row)
        };
        let decoded = decode("fn open<E>() / {state, block | E} {}")?;
        assert_eq!(decoded.base(), EffectSet::STATE.union(EffectSet::BLOCK));
        assert_eq!(decoded.var_count(), 1);
        for source in ["fn f() / {alloc} {}", "fn f() / {fs} {}", "fn f() / {net} {}"] {
            assert!(matches!(decode(source), Err(EffectRowDecodeError::UnknownEffect(_))));
        }
        Ok(())
    }

}

