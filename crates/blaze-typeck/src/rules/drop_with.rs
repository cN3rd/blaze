//! Unique-binding lexical scope resolver for `DropWith<C>` (`docs/plan/design/drop-with.md`,
//! section 1):
//!
//! When a `` type implements `DropWith<C>`, every implicit drop point in MIR
//! (scope exit, `return`, `?`, `break`, `continue`, overwrite, unwind landing pads) resolves
//! teardown against all live lexical bindings in enclosing scopes with zero hidden storage and
//! zero fallback/tie-breaking heuristics (Rule 3: `no-fallback`):
//!
//! 1. **Full lexical scan.** Scans every live binding across all enclosing scopes — never stops
//!    at an inner scope to shadow or tie-break two candidates of the same type.
//! 2. **Exact match succeeds.** If exactly one binding can produce `C`, is initialized, and has
//!    no conflicting active borrow, returns [`ResolvedContext`] naming that local and whether
//!    teardown requires an exclusive (`&mut` / `&uniq`) borrow.
//! 3. **Zero, ambiguous, uninitialized, or blocked fails cleanly.** Returns a typed
//!    [`DropWithResolveError`] naming the required [`ContextNeed`] and the offending/conflicting
//!    locals. Distinct invariant lifetime brands (`'id1` vs `'id2`) carry distinct [`TyId`]s, so
//!    multiple branded allocators, GPU devices, or slabs in the same function never collide.

#![forbid(unsafe_code)]

use core::fmt;

use crate::ids::Mutbl;
use crate::ty::{Ty, TyView, TypeCtx};

/// Opaque type identity used by the `DropWith<C>` unique-binding resolver (lowered from
/// `crate::ty::Ty` or `blaze_ty::Ty`). Distinct invariant lifetime brands (`'id1` vs `'id2`)
/// always produce distinct [`TyId`] values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TyId(pub u32);

impl TyId {
    /// Converts a settled `blaze-typeck` [`Ty`] handle into a [`TyId`].
    #[inline]
    pub const fn from_ty(ty: Ty) -> Self {
        Self(ty.0)
    }
}

/// Top-level reference form of a lexical scope binding relative to its base type [`TyId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BindingForm {
    /// Owned binding of type `X` (can supply `&X`, `&mut X`, or `X` by value).
    Owned,
    /// Shared reference binding of type `&X` (can supply `&X` via copy/reborrow `&*b`).
    SharedRef,
    /// Exclusive reference binding of type `&mut X` / `&uniq X` (can supply `&X` or `&mut X`).
    MutRef,
}

/// Result of peeling at most one top-level reference from a binding's settled type in [`TypeCtx`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClassifiedBinding {
    /// Underlying context type `X` (after peeling a single `&` / `&mut` if present).
    pub ty: TyId,
    /// Whether the binding holds `X`, `&X`, or `&mut X`.
    pub form: BindingForm,
}

/// The context parameter `C` demanded by `T: DropWith<C>` at an implicit drop site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContextNeed {
    /// Shared reference context `C = &X` (satisfied by bindings of type `X`, `&X`, or `&mut X`).
    Shared(TyId),
    /// Exclusive reference context `C = &mut X` / `&uniq X` (satisfied by `X` or `&mut X`).
    Exclusive(TyId),
    /// Value context `C = X` where `C: Copy` (satisfied only by an owned binding of type `X`).
    ByValue(TyId),
}

impl ContextNeed {
    /// The underlying context type `X` demanded by this teardown.
    #[inline]
    pub const fn ty(self) -> TyId {
        match self {
            ContextNeed::Shared(ty) | ContextNeed::Exclusive(ty) | ContextNeed::ByValue(ty) => ty,
        }
    }

    /// Returns `true` iff teardown demands an exclusive (`&mut` / `&uniq`) borrow of the binding.
    #[inline]
    pub const fn requires_exclusive(self) -> bool {
        matches!(self, ContextNeed::Exclusive(_))
    }
}

/// Active borrow state of a candidate lexical binding at the drop point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BorrowState {
    /// No active borrows conflict with this binding.
    Unborrowed,
    /// One or more shared (`&`) borrows are live (permits `&*b`, blocks `&mut *b`).
    SharedBorrowed,
    /// An exclusive (`&mut` / `&uniq`) borrow is live (blocks all implicit teardown borrows).
    MutablyBorrowed,
}

/// One live lexical binding visible at a `DropWith<C>` drop point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScopeBinding {
    /// MIR local slot index of this binding.
    pub local: u32,
    /// Underlying context type `X` of this binding (with its top-level ref peeled into `form`).
    pub ty: TyId,
    /// Whether the binding holds `X`, `&X`, or `&mut X`.
    pub form: BindingForm,
    /// Whether the binding is definitely initialized (not moved-out or uninit) at the drop point.
    pub initialized: bool,
    /// Active borrow state of this binding at the drop point.
    pub borrow: BorrowState,
    /// 0-based enclosing lexical block depth where this binding was introduced.
    pub depth: u32,
}

impl ScopeBinding {
    /// Constructs an initialized, unborrowed owned binding `local: ty` at lexical `depth`.
    #[inline]
    pub const fn owned(local: u32, ty: TyId, depth: u32) -> Self {
        Self {
            local,
            ty,
            form: BindingForm::Owned,
            initialized: true,
            borrow: BorrowState::Unborrowed,
            depth,
        }
    }

    /// Constructs an initialized, unborrowed shared-reference binding `local: &ty` at `depth`.
    #[inline]
    pub const fn shared_ref(local: u32, ty: TyId, depth: u32) -> Self {
        Self {
            local,
            ty,
            form: BindingForm::SharedRef,
            initialized: true,
            borrow: BorrowState::Unborrowed,
            depth,
        }
    }

    /// Constructs an initialized, unborrowed mutable-reference binding `local: &mut ty` at `depth`.
    #[inline]
    pub const fn mut_ref(local: u32, ty: TyId, depth: u32) -> Self {
        Self {
            local,
            ty,
            form: BindingForm::MutRef,
            initialized: true,
            borrow: BorrowState::Unborrowed,
            depth,
        }
    }

    /// Returns a copy of this binding with its active [`BorrowState`] updated.
    #[inline]
    pub const fn with_borrow(self, borrow: BorrowState) -> Self {
        Self { borrow, ..self }
    }

    /// Returns a copy of this binding marked uninitialized / moved-out at the drop point.
    #[inline]
    pub const fn uninitialized(self) -> Self {
        Self { initialized: false, ..self }
    }
}

/// Typed compile-time error emitted when unique-binding resolution for `DropWith<C>` cannot
/// uniquely and soundly supply the required context.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropWithResolveError {
    /// Zero live bindings in enclosing lexical scopes can produce `required`.
    Missing { required: ContextNeed },
    /// Two or more live bindings (`first` and `second`, possibly in nested scopes) can produce
    /// `required`; blaze never tie-breaks or shadows across scopes (Rule 3).
    Ambiguous { first: u32, second: u32, required: ContextNeed },
    /// Exactly one binding matched `required`, but an active borrow blocks taking it at the drop.
    BlockedByBorrow { local: u32, required: ContextNeed },
    /// Exactly one binding matched `required`, but it is uninitialized or moved-out at the drop.
    Uninitialized { local: u32, required: ContextNeed },
}

impl fmt::Display for DropWithResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            DropWithResolveError::Missing { required } => write!(
                f,
                "no live lexical binding in scope supplies `DropWith` context {:?} (ty#{})",
                required,
                required.ty().0
            ),
            DropWithResolveError::Ambiguous { first, second, required } => write!(
                f,
                "ambiguous `DropWith` context {:?} (ty#{}): both local #{first} and local #{second} match",
                required,
                required.ty().0
            ),
            DropWithResolveError::BlockedByBorrow { local, required } => write!(
                f,
                "sole `DropWith` candidate local #{local} for {:?} (ty#{}) is blocked by an active borrow",
                required,
                required.ty().0
            ),
            DropWithResolveError::Uninitialized { local, required } => write!(
                f,
                "sole `DropWith` candidate local #{local} for {:?} (ty#{}) is uninitialized or moved out",
                required,
                required.ty().0
            ),
        }
    }
}

impl core::error::Error for DropWithResolveError {}

/// Unique lexical binding resolved to supply `cx` for `DropWith::drop_with(place, cx)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResolvedContext {
    /// MIR local slot providing the teardown context.
    pub local: u32,
    /// `true` when elaboration must take an exclusive borrow (`&mut` / `&uniq`), `false` for
    /// shared borrow (`&`) or `Copy` by value.
    pub borrow_mut: bool,
}

/// Planted-bug selector for negative-control oracle tests (`DropWithPlant::None` in production).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DropWithPlant {
    /// No planted bug: full sound unique-binding resolution.
    None,
    /// Planted bug: silently picks the first matching binding when multiple candidates exist.
    PickFirstOnAmbiguous,
    /// Planted bug: ignores active borrows on the sole matching binding.
    IgnoreActiveBorrow,
}

/// Returns `true` iff `binding`'s declared type and reference form can supply `need` (before
/// checking initialization or active borrow conflicts).
///
/// - `ContextNeed::Shared(x)`: matches `X`, `&X`, or `&mut X`.
/// - `ContextNeed::Exclusive(x)`: matches `X` or `&mut X` (never `&X`).
/// - `ContextNeed::ByValue(x)`: matches owned `X` only.
#[inline]
pub const fn can_supply(binding: &ScopeBinding, need: ContextNeed) -> bool {
    match need {
        ContextNeed::Shared(x) => binding.ty.0 == x.0,
        ContextNeed::Exclusive(x) => {
            binding.ty.0 == x.0 && matches!(binding.form, BindingForm::Owned | BindingForm::MutRef)
        }
        ContextNeed::ByValue(x) => {
            binding.ty.0 == x.0 && matches!(binding.form, BindingForm::Owned)
        }
    }
}

/// Resolves the unique live lexical binding in `bindings` that can supply `need` for
/// `DropWith<C>` drop elaboration (`docs/plan/design/drop-with.md`, section 1).
///
/// Always scans every live binding across all enclosing lexical scopes with zero shadowing or
/// tie-breaking fallback (Rule 3).
#[inline]
pub const fn resolve_drop_with_context(
    bindings: &[ScopeBinding],
    need: ContextNeed,
) -> Result<ResolvedContext, DropWithResolveError> {
    resolve_drop_with_planted(bindings, need, DropWithPlant::None)
}

/// Core unique-binding resolver with an explicit [`DropWithPlant`] knob for negative-control
/// oracle tests. Production callers must use [`resolve_drop_with_context`].
pub const fn resolve_drop_with_planted(
    bindings: &[ScopeBinding],
    need: ContextNeed,
    plant: DropWithPlant,
) -> Result<ResolvedContext, DropWithResolveError> {
    let mut candidate: Option<ScopeBinding> = None;
    let mut remaining = bindings;
    while let Some((&binding, rest)) = remaining.split_first() {
        remaining = rest;
        if can_supply(&binding, need) {
            match candidate {
                None => candidate = Some(binding),
                Some(first) => match plant {
                    DropWithPlant::PickFirstOnAmbiguous => {}
                    DropWithPlant::None | DropWithPlant::IgnoreActiveBorrow => {
                        return Err(DropWithResolveError::Ambiguous {
                            first: first.local,
                            second: binding.local,
                            required: need,
                        });
                    }
                },
            }
        }
    }

    let Some(sole) = candidate else {
        return Err(DropWithResolveError::Missing { required: need });
    };

    if !sole.initialized {
        return Err(DropWithResolveError::Uninitialized { local: sole.local, required: need });
    }

    let borrow_blocked = match need {
        ContextNeed::Exclusive(_) => !matches!(sole.borrow, BorrowState::Unborrowed),
        ContextNeed::Shared(_) | ContextNeed::ByValue(_) => {
            matches!(sole.borrow, BorrowState::MutablyBorrowed)
        }
    };

    if borrow_blocked && !matches!(plant, DropWithPlant::IgnoreActiveBorrow) {
        return Err(DropWithResolveError::BlockedByBorrow { local: sole.local, required: need });
    }

    Ok(ResolvedContext { local: sole.local, borrow_mut: need.requires_exclusive() })
}

/// Classifies a settled binding type `ty` in `ctx` into `(base_ty, BindingForm)` by peeling at
/// most one top-level reference (`&X` -> [`BindingForm::SharedRef`], `&mut X` ->
/// [`BindingForm::MutRef`], otherwise [`BindingForm::Owned`]).
pub fn classify_binding_ty<C: TypeCtx>(ctx: &mut C, ty: Ty) -> ClassifiedBinding {
    let resolved = ctx.shallow_resolve(ty);
    match ctx.view(resolved) {
        TyView::Ref(Mutbl::Not, inner) => {
            let base = ctx.shallow_resolve(inner);
            ClassifiedBinding { ty: TyId::from_ty(base), form: BindingForm::SharedRef }
        }
        TyView::Ref(Mutbl::Mut, inner) => {
            let base = ctx.shallow_resolve(inner);
            ClassifiedBinding { ty: TyId::from_ty(base), form: BindingForm::MutRef }
        }
        TyView::Bool
        | TyView::Char
        | TyView::Int(_)
        | TyView::Uint(_)
        | TyView::Float(_)
        | TyView::Str
        | TyView::Never
        | TyView::Tuple(_)
        | TyView::Record(_, _)
        | TyView::Union(_)
        | TyView::OutRef(_)
        | TyView::Ptr(_, _)
        | TyView::Array(_, _)
        | TyView::Slice(_)
        | TyView::Pat(_, _)
        | TyView::Adt(_, _)
        | TyView::FnDef(_, _)
        | TyView::FnPtr(_, _)
        | TyView::Closure(_, _)
        | TyView::ClosureOf { .. }
        | TyView::CoroutineOf { .. }
        | TyView::Future(_, _, _)
        | TyView::Param(_)
        | TyView::Alias { .. }
        | TyView::Opaque(_, _)
        | TyView::Infer(_)
        | TyView::Error
        | TyView::ConstValue { .. }
        | TyView::ConstParam(_)
        | TyView::ConstInfer(_)
        | TyView::Dynamic(_)
        | TyView::ExTrait(_, _)
        | TyView::ExProj { .. }
        | TyView::ExAuto(_)
        | TyView::Foreign(_) => {
            ClassifiedBinding { ty: TyId::from_ty(resolved), form: BindingForm::Owned }
        }
    }
}

/// Classifies the context parameter `C` of `DropWith<C>` in `ctx` into a [`ContextNeed`]:
/// `&X` -> [`ContextNeed::Shared`], `&mut X` -> [`ContextNeed::Exclusive`], any other `Copy`
/// context `C` -> [`ContextNeed::ByValue`].
pub fn classify_context_need<C: TypeCtx>(ctx: &mut C, cx_ty: Ty) -> ContextNeed {
    let classified = classify_binding_ty(ctx, cx_ty);
    match classified.form {
        BindingForm::SharedRef => ContextNeed::Shared(classified.ty),
        BindingForm::MutRef => ContextNeed::Exclusive(classified.ty),
        BindingForm::Owned => ContextNeed::ByValue(classified.ty),
    }
}

/// Roles of library definitions in contextual teardown. Match defining paths,
/// never an imported spelling (in particular, never a bare `Vec` or `Arena`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropItem {
    Unknown,
    Bump,
    BrandedBump,
    Buffer,
    IndexedVec,
    IndexedString,
    Bits,
    Buckets,
    Map,
    Set,
    FixedState,
}

impl DropItem {
    pub fn from_path(path: &str) -> Self {
        match path {
            "blaze_own::alloc_ref::Bump" => Self::Bump,
            "blaze_own::brand::BrandedBump" => Self::BrandedBump,
            "blaze_own::cap::Box"
            | "blaze_own::cap::Soa"
            | "blaze_own::cap::Lists"
            | "blaze_own::cap::RawBuf" => Self::Buffer,
            "blaze_own::cap::VecIdx" => Self::IndexedVec,
            "blaze_own::cap::StringIdx" => Self::IndexedString,
            "blaze_own::cap::BitCol" => Self::Bits,
            "blaze_own::cap::Buckets" => Self::Buckets,
            "hashbrown::HashMap" => Self::Map,
            "hashbrown::HashSet" => Self::Set,
            "foldhash::fast::FixedState" => Self::FixedState,
            _other => Self::Unknown,
        }
    }
}
