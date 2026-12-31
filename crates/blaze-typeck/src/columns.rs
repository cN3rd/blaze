//! The record of one checked body, in columns (typeck.md, "Results: one record in columns"):
//! every type in the record's own hash-consed table, items by key, positions item-relative.
//! Per-node facts are one `Vec` per node kind; sparse facts (adjustments, callees, fields,
//! captures) are tables sorted by expression, so a lookup scans only the expression column.

use alloc::collections::TryReserveError;
use alloc::vec::Vec;

use crate::diag::Diag;
use crate::ids::{ExprId, ItemKey, List, Mutbl, PatId};
use crate::portable::{PTy, PortableTys};
use crate::ty::ClosureKind;
use crate::world::{Def, Needs, ReadList};

#[doc(hidden)]
pub trait ColumnAt<const I: usize> {
    type Element;
    fn as_column(&self) -> &[Self::Element];
    fn as_column_mut(&mut self) -> &mut [Self::Element];
}

macro_rules! checked_table {
    ($(#[$doc:meta])* $vis:vis $name:ident { $i:literal $first:ident: $first_ty:ty $(, $n:literal $col:ident: $ty:ty)* } $(, $reason:literal)? ) => {
        $(#[$doc])*
        #[derive(Clone, Debug, Default, PartialEq, Eq)]
        $vis struct $name {
            $first: Vec<$first_ty>,
            $($col: Vec<$ty>,)*
        }

        $(#[expect(dead_code, reason = $reason)])?
        impl $name {
            $vis const fn new() -> Self {
                Self { $first: Vec::new(), $($col: Vec::new(),)* }
            }

            $vis fn with_capacity(len: usize) -> Self {
                Self { $first: Vec::with_capacity(len), $($col: Vec::with_capacity(len),)* }
            }

            $vis fn try_with_capacity(len: usize) -> Result<Self, crate::AllocationCause> {
                Ok(Self { $first: Vec::try_with_capacity(len)?, $($col: Vec::try_with_capacity(len)?,)* })
            }

            $vis fn len(&self) -> usize { self.$first.len() }
            $vis fn is_empty(&self) -> bool { self.$first.is_empty() }

            $vis fn get(&self, row: usize) -> Option<(&$first_ty, $(&$ty,)*)> {
                Some((self.$first.get(row)?, $(self.$col.get(row)?,)*))
            }

            $vis fn iter(&self) -> impl DoubleEndedIterator<Item = (&$first_ty, $(&$ty,)*)> + ExactSizeIterator {
                (0..self.len()).map(|i| (&self.$first[i], $(&self.$col[i],)*))
            }

            $vis fn column<const I: usize>(&self) -> &[<Self as ColumnAt<I>>::Element]
            where
                Self: ColumnAt<I>,
            {
                self.as_column()
            }

            $vis fn column_mut<const I: usize>(&mut self) -> &mut [<Self as ColumnAt<I>>::Element]
            where
                Self: ColumnAt<I>,
            {
                self.as_column_mut()
            }

            $vis fn push(&mut self, ($first, $($col,)*): ($first_ty, $($ty,)*)) {
                self.$first.push($first);
                $(self.$col.push($col);)*
            }

            $vis fn try_push(&mut self, row: ($first_ty, $($ty,)*)) -> Result<(), TryReserveError> {
                self.$first.try_reserve(1)?;
                $(self.$col.try_reserve(1)?;)*
                self.push(row);
                Ok(())
            }

            $vis fn truncate(&mut self, len: usize) {
                self.$first.truncate(len);
                $(self.$col.truncate(len);)*
            }

            $vis fn clear(&mut self) { self.truncate(0); }

            $vis fn try_clone(&self) -> Result<Self, crate::AllocationCause> {
                let mut out = Self::try_with_capacity(self.len())?;
                out.$first.extend_from_slice(&self.$first);
                $(out.$col.extend_from_slice(&self.$col);)*
                Ok(out)
            }

            $vis fn sort_by_key<K: Ord>(&mut self, mut key: impl FnMut(&Self, usize) -> K) {
                if self.len() < 2 {
                    return;
                }
                let mut ordered: Vec<_> = (0..self.len()).map(|i| (key(self, i), i)).collect();
                ordered.sort_unstable();
                // The old row index breaks ties; turn the sorted order into swap destinations.
                let mut dest = alloc::vec![0; ordered.len()];
                for (new, (_, old)) in ordered.into_iter().enumerate() {
                    dest[old] = new;
                }
                for row in 0..dest.len() {
                    while dest[row] != row {
                        let next = dest[row];
                        self.$first.swap(row, next);
                        $(self.$col.swap(row, next);)*
                        dest.swap(row, next);
                    }
                }
            }
        }

        checked_table!(@column $name, $i, $first, $first_ty);
        $(checked_table!(@column $name, $n, $col, $ty);)*
    };
    (@column $name:ident, $i:literal, $field:ident, $ty:ty) => {
        impl ColumnAt<$i> for $name {
            type Element = $ty;
            fn as_column(&self) -> &[$ty] { &self.$field }
            fn as_column_mut(&mut self) -> &mut [$ty] { &mut self.$field }
        }
    };
}

checked_table!(pub ReadRows { 0 question: crate::world::Question, 1 digest: u64 });

impl ReadRows {
    pub(crate) fn live_bytes(&self) -> usize {
        self.question
            .capacity()
            .saturating_mul(core::mem::size_of::<crate::world::Question>())
            .saturating_add(self.digest.capacity().saturating_mul(core::mem::size_of::<u64>()))
    }
}
checked_table!(pub(crate) AdjustmentRows { 0 expr: ExprId, 1 kind: AdjustKind, 2 ty: crate::ty::Ty }, "the internal adjustment table shares generated methods with public tables");

#[test]
fn column_sort_keeps_equal_key_order_and_row_alignment() {
    let mut rows = Fields::new();
    for (expr, variant, field) in [(2, 10, 20), (1, 11, 21), (2, 12, 22), (1, 13, 23)] {
        rows.try_push((ExprId(expr), variant, field)).unwrap();
    }
    rows.sort_by_key(|rows, i| rows.column::<0>()[i]);
    assert_eq!(rows.column::<0>(), &[ExprId(1), ExprId(1), ExprId(2), ExprId(2)]);
    assert_eq!(rows.column::<1>(), &[11, 13, 10, 12]);
    assert_eq!(rows.column::<2>(), &[21, 23, 20, 22]);
}

/// One adjustment step, applied to an expression's value in order (rustc's `Adjust`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdjustKind {
    /// `!` to any type.
    NeverToAny,
    /// `*x`: builtin when `overloaded` is `None`, else `Deref::deref` (`Not`) or
    /// `DerefMut::deref_mut` (`Mut`).
    Deref { overloaded: Option<Mutbl> },
    /// `&x` or `&mut x` (`raw`: `&raw const x` / `&raw mut x`); `two_phase` for an autoref of a
    /// method receiver or an argument.
    Borrow { mutbl: Mutbl, two_phase: bool, raw: bool },
    /// A fn item to a fn pointer.
    ReifyFnPointer,
    /// A closure that captures nothing to a fn pointer (the Reference, "Type coercions": "Non
    /// capturing closures to `fn` pointers"); the target is the pointer type, safe or `unsafe`.
    ClosureFnPointer,
    /// A safe fn pointer to the `unsafe` one of its ABI (`fn()` to `unsafe fn()`).
    UnsafeFnPointer,
    /// `*mut T` to `*const T`.
    MutToConstPointer,
    /// An unsizing coercion (`&[T; N]` to `&[T]`).
    Unsize,
    /// Member injection into a structural union (`A -> A | B`).
    UnionInject { variant: u32 },
    /// Sub-union widening (`A | B -> A | B | C`).
    UnionWiden,
    /// Structural record width-subtyping projection (`{ a, b } -> { a }`).
    RecordProject,
    /// GPU uniformity widening (`Uniform<T> -> SubgroupUniform<T> -> Varying<T>`): runtime no-op.
    UniformityWiden,
}

/// How a pattern binds or narrows a structural union (`PNode::Union`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnionPat {
    /// Matches member `variant` of the scrutinee's union and extracts its payload.
    Variant(u32),
    /// Catch-all residual arm narrowed to a multi-member sub-union of the scrutinee.
    Residual,
}

// Structural union pattern bindings, sorted by pattern id.
checked_table!(pub UnionPats { 0 pat: PatId, 1 variant: UnionPat });

/// How a closure captures a local.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CaptureKind {
    ByRef,
    ByMutRef,
    ByValue,
}

// Adjustments: the expression, the step, the type it produces. Each expression's steps are
// consecutive and in order.
checked_table!(pub Adjusts { 0 expr: ExprId, 1 kind: AdjustKind, 2 ty: PTy });
// The resolved callee of each call and method call: the expression, the item, and its generic
// arguments (a list of the record's `types`).
checked_table!(pub Callees { 0 expr: ExprId, 1 key: ItemKey, 2 args: List });
// What each resolved value path (`Expr::Path`) and struct expression's path names, by
// expression: a variant is `Def::Ctor` with its index, a struct `Def::Adt` (variant 0), a
// type-relative `T::f` the picked associated item. A path that failed has no row.
checked_table!(pub ExprDefs { 0 expr: ExprId, 1 def: Def });
// The generic arguments each constant value path is read at, by expression (a list of the
// record's `types`): `<T as Tr>::C` holds `[Self, trait args..]`, an inherent impl's constant
// the impl's arguments. A constant with no generics (a free `const` item) has no row; the
// item itself is the expression's `Def::Const` in `expr_defs`.
checked_table!(pub ConstArgs { 0 expr: ExprId, 1 args: List });
// The same for each constant pattern (`Pat::Path` naming a `Def::Const`), by pattern: an
// inherent impl's constant at the impl's arguments (`U256::ZERO`). Never over a generic
// parameter (E0158). Read with [`Checked::pat_const_args_of`].
checked_table!(pub PatConstArgs { 0 pat: PatId, 1 args: List });
// The same for `Pat::Path`, `Pat::TupleStruct` and `Pat::Struct`, by pattern: the variant a
// `match` switches on.
checked_table!(pub PatDefs { 0 pat: PatId, 1 def: Def });
// Each field access: the expression, the variant and the field's index.
checked_table!(pub Fields { 0 expr: ExprId, 1 variant: u32, 2 field: u32 });
// Each capture: the closure, the binding captured, how.
checked_table!(pub Captures { 0 expr: ExprId, 1 pat: PatId, 2 kind: CaptureKind });
// Each captured PLACE of a closure or async block whose captures the place analysis decided
// (capture_places.rs, RFC 2229), in the environment's field order: the closure, the place's
// root binding, its projections ([`CaptureProjs`] rows `start..start + len`), how it is held,
// and the field's type as stored (`T`, `&T` or `&mut T`). Sorted by closure, stable, so a
// closure's rows are its fields in order. A closure the analysis did not decide has no row
// here and is read from `Captures` (whole bindings). Read with `Checked::capture_places_of`.
checked_table!(pub CapturePlaceRows {
    0 expr: ExprId, 1 pat: PatId, 2 start: u32, 3 len: u32, 4 kind: CaptureKind, 5 ty: PTy
});
// The projections of every captured place, each place's a run: the kind (0 a deref, 1 a field
// of a variant, 2 an index, never kept by the analysis), the variant, the field, and the type
// after the projection.
checked_table!(pub CaptureProjs { 0 kind: u8, 1 variant: u32, 2 field: u32, 3 ty: PTy });
// One row per closure expression of the body, row `i` the closure of ordinal `i`
// (`PNode::Closure`: closure expressions in `ExprId` order): its expression, its kind (the
// strongest `Fn*` trait it implements), signature, exact captured-place tuple when known, and
// where its signature's expectation came from ([`SigFrom`]).
checked_table!(pub Closures { 0 expr: ExprId, 1 kind: ClosureKind, 2 sig: PTy, 3 env: Option<PTy>, 4 from: SigFrom });

/// Where a [`SigFrom::Supertrait`] closure signature expectation originated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SupertraitOrigin {
    /// Elaborated from a pending trait obligation filed by clause `nth` of the item the path or
    /// method call `expr` names (`Cause::Clause { expr, nth }`).
    Clause { expr: ExprId, nth: u32 },
    /// Elaborated from a trait-object principal (`dyn SubTrait`) at closure expression `expr`:
    /// explicit `'static` regions in the supertrait signature stay `SigSlot::Static` (matching
    /// [`SigFrom::Object`]), and `expr` keys any supertrait / GAT selections recorded in
    /// `Checked::selected`.
    Object { expr: ExprId },
    /// Elaborated from a pending trait obligation with no single call clause.
    Other,
}

/// Where a closure's signature was expected from (D148, docs/plan/design/flow.md "Lifetimes
/// are produced once and carried beside the types", piece L5). The erased signature in
/// [`Closures`] holds no region; the flow lowering reads a closure's regions from WHERE the
/// expectation came from, never from a copy kept here: a clause's region column says which
/// signature positions its `for<..>` binds (`Late`: universal in the closure's body), and every
/// other position is a region of the closure's maker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SigFrom {
    /// A pending `Fn*` obligation registered by clause `nth` of the item the path or method call
    /// `expr` names (`Cause::Clause`): the inputs are that clause's argument tuple; the output is
    /// clause `output`'s term (the `FnOnce::Output` projection of the same use when
    /// `output_trait` is `None`, or of `output_trait`'s predicates when a separate supertrait
    /// supplied `Output`), else the body's own.
    Clause { expr: ExprId, nth: u32, output: Option<u32>, output_trait: Option<ItemKey> },
    /// A `Fn*` supertrait elaborated from a pending trait bound (or `dyn SubTrait`): `origin`
    /// records whether it came from a call's clause or a trait object; `trait_` declares the `Fn*`
    /// clause at index `nth` in `Predicates(trait_)` / `HeadRegions::clauses(trait_)`, and
    /// `output` names the trait and clause index of the matching `<Self as FnOnce<..>>::Output`
    /// projection when it came from a supertrait.
    Supertrait {
        origin: SupertraitOrigin,
        trait_: ItemKey,
        nth: u32,
        output: Option<(ItemKey, u32)>,
    },
    /// Every parameter's type and the return type written on the closure, no expectation used.
    Written,
    /// No expectation (or one the body itself made, not a declared clause): every region is the
    /// maker's.
    Inferred,
    /// Expected as a trait object (`Box<dyn Fn(&T)>`): refused by name by the flow at first.
    Object,
    /// Expected as a fn pointer (`let f: fn(&u8) = |x| ..`): refused by name by the flow at first.
    FnPtr,
}

/// Which information still separates the checked interior from the stored state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoroutineWitness {
    /// Binding rows alone could not establish the captured places and their modes.
    NeedsCapturePlaces,
    /// Captures are known. Flow must determine the values saved at suspension.
    NeedsSavedLocals,
    /// The checked tuple is the complete state even without a flow record.
    Complete,
}
// rustc's `fru_field_types`: each field a struct update `S { a: x, ..base }` takes from its
// base (every field not written), sorted by the struct expression, each expression's rows in
// field order: the expression, the field's index in the struct, its type at the struct's
// arguments. Read with [`Checked::fru_fields_of`].
checked_table!(pub FruFields { 0 expr: ExprId, 1 field: u32, 2 ty: PTy });
// Each field a base-less struct expression `S { a: 1, .. }` (RFC 3681) takes from its
// default, sorted by expression then field: the expression, the field's index in the
// variant, the default's key (an anonymous constant of the field's type over the ADT's
// generics, evaluated at the expression's type arguments). Each such field also has its
// `FruFields` row (its type). Read with `Checked::default_fields_of`.
checked_table!(pub DefaultFields { 0 expr: ExprId, 1 field: u32, 2 key: ItemKey });
/// How an implicit `using` capability argument is passed from a local binding to a callee.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UsingPassMode {
    /// Pass the binding directly by copy/move (e.g. `&T -> &T`, `CopyT -> CopyT`).
    CopyLocal,
    /// Borrow an owned local (`&local` for `Mutbl::Not`, `&mut local` for `Mutbl::Mut`).
    Borrow { mutbl: Mutbl },
    /// Reborrow a `&mut T` local (`&*local` for `Mutbl::Not`, `&mut *local` for `Mutbl::Mut`).
    Reborrow { mutbl: Mutbl },
    /// Coerce via `#[blaze::provide]` (`Provide<C>::provide(&local)` when `reborrow == false`,
    /// or `Provide<C>::provide(&*local)` when `reborrow == true` for a `&T`/`&mut T` binding).
    Convert { fn_key: ItemKey, reborrow: bool },
    /// Synthesize a canonical zero-sized behavioral trait witness at the call site when no
    /// lexical `with` scope overrides a scoped trait `using` parameter (Rule 3).
    /// `witness_adt` is the zero-sized ADT key (or `ItemKey(0)` for unit `()`); when `by_ref`
    /// is `false` the ZST passes by value (0 bytes in ABI), and when `by_ref` is `true` a shared
    /// reference to a temporary ZST witness is passed.
    CanonicalDefault { witness_adt: ItemKey, by_ref: bool },
    /// Borrow (or reborrow when `reborrow == true`) a concrete scoped trait-instance binding and
    /// unsize it to `&dyn Trait<...>` at the call site.
    Unsize { reborrow: bool },
}

/// One resolved implicit `using` capability argument threaded at a call or method call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ResolvedUsingArg {
    /// The call or method call expression (`Expr::Call` or `Expr::MethodCall`).
    pub call: ExprId,
    /// 0-based ordinal within the callee's `using_params` (in trailing ABI order).
    pub ordinal: u32,
    /// The active lexical binding (`PatId`) supplying the capability.
    pub binding: PatId,
    /// How `binding` is adapted to match the callee's required capability type.
    pub pass: UsingPassMode,
    /// The callee's required capability type (in `Checked::types`).
    pub target_ty: PTy,
}

/// The record of one body.
pub struct Checked<'a> {
    /// Every type the record names.
    pub types: PortableTys<'a>,
    /// One per expression: its type before adjustments.
    pub expr_ty: Vec<PTy>,
    /// One per pattern.
    pub pat_ty: Vec<PTy>,
    /// One per pattern: the binding's type for a binding pattern, the error type otherwise.
    pub local_ty: Vec<PTy>,
    pub adjusts: Adjusts,
    pub callees: Callees,
    pub expr_defs: ExprDefs,
    /// Sorted by expression; read with [`Checked::const_args_of`].
    pub const_args: ConstArgs,
    /// Sorted by pattern; read with [`Checked::pat_const_args_of`].
    pub pat_const_args: PatConstArgs,
    pub pat_defs: PatDefs,
    /// Structural union pattern match/narrowing records, sorted by pattern; read with
    /// [`Checked::union_pat_of`].
    pub union_pats: UnionPats,
    pub fields: Fields,
    pub captures: Captures,
    /// The captured places of each decided closure ([`CapturePlaceRows`]).
    pub capture_places: CapturePlaceRows,
    /// Their projections ([`CaptureProjs`]).
    pub capture_projs: CaptureProjs,
    pub closures: Closures,
    /// The body's diagnostics, in the order found.
    pub diags: Vec<Diag>,
    /// The steps of every finding's why-chain ([`Diag::why`]), each chain's steps together,
    /// root first; read with [`Checked::why_of`]. Empty with no diagnostic.
    pub why: Vec<crate::diag::WhyStep>,
    /// What the check read, and what to fetch next time.
    pub reads: ReadList,
    pub needs: Needs,
    /// For each E0425 at a one-segment value name: the names in scope that could replace it
    /// (rules/suggest.rs; `suggest::pick` chooses the one fix with the item's text). Empty, and
    /// no work done, for a body where every name resolved.
    pub suggests: crate::rules::suggest::Suggests,
    /// For each return-position `impl Trait` (and an `async fn`'s future) this body DEFINES: the
    /// opaque's key and its hidden type, over the owner's generics (rules/opaque_def.rs), in the
    /// order the signature names them. What the world's `opaque_hidden` answers from, so a
    /// caller's auto-trait goal on the opaque (`Send` "leaks" from the hidden type) is decided.
    pub hidden: Vec<(crate::ids::ItemKey, PTy)>,
    /// Each `&expr` promoted to a `'static` slot (rules/promote.rs), sorted: the builder makes
    /// it the address of a constant row, never a frame temporary.
    pub promoted: Vec<crate::ids::ExprId>,
    /// Each auto-trait goal of an async block's future that failed only on the superset
    /// interior, left for the exact one (src/stalled.rs), in the order it failed. Empty except
    /// under `check_deferring`; a caller deciding them passes them to `decide_stalled`.
    pub stalled: Vec<crate::stalled::Stalled>,
    /// The precision of each block's checked interior, sorted by expression.
    pub coroutine_witnesses: Vec<(ExprId, CoroutineWitness)>,
    /// Each `.await` and the future it holds while suspended, `<E as IntoFuture>::IntoFuture`
    /// (the Reference, "Await expressions", steps 1-2: `IntoFuture::into_future` of the
    /// operand, evaluated to the future `tmp` that is polled), as the check decided it
    /// (rules/async_fmt.rs `expr_await`), sorted by expression; read with
    /// [`Checked::awaited_of`]. The flow lowering's `.await` takes it as the type of its
    /// `tmp` (borrow lowering coroutine.rs), so an async block's exact interior holds it. An
    /// `.await` whose future is not wholly known has no row.
    pub awaited: Vec<(ExprId, PTy)>,
    /// Each projection a callee's signature names at each call, and the impl the check chose
    /// for it (src/selected.rs), sorted by expression, each call's rows in the order its
    /// signature was lowered; read with [`Checked::selected_at`]. The borrow check reads a
    /// hidden input (`x: T::Out`) through the chosen impl's `type` text (borrow lowering
    /// impl_call.rs).
    pub selected: Vec<crate::selected::Projected>,
    /// The fields each struct update takes from its base (rules/adt.rs `record_fru_fields`):
    /// what the flow lowering projects out of a place base, one move or copy per field.
    pub fru_fields: FruFields,
    /// The fields each base-less struct expression takes from its defaults (rules/adt.rs
    /// `record_default_fields`).
    pub default_fields: DefaultFields,
    /// Each overloaded index expression (`a[b]` on a type that is not an array or slice indexed
    /// by `usize`) that is a mutable place, sorted (rules/mut_places.rs): its place is
    /// `*IndexMut::index_mut(&mut a, b)`; every other overloaded index's is
    /// `*Index::index(&a, b)` (the Reference, "Array and slice indexing expressions"). Read
    /// with [`Checked::index_is_mut`].
    /// Whether overloaded index expression `e` calls `IndexMut::index_mut` (a mutable place),
    /// not `Index::index`.
    pub index_mut: Vec<ExprId>,
    /// Index expressions (`col[i]`) statically proven in bounds by [`crate::rules::soa_bounds`]
    /// (`SoaLenEnv` / `for i in col.indices()` / `if i < c.len()`), sorted ascending. Lowering
    /// omits `AssertKind::Bounds` and emits `StmtKind::Assume` → `Op::Assume` (zero runtime
    /// bounds checks). Read with [`Checked::is_bounds_elided`].
    pub bounds_elided: Vec<ExprId>,
    /// Resolved implicit `using` capability arguments threaded at call/method sites, sorted by
    /// `(call, ordinal)`. Read with [`Checked::call_using_args_of`].
    pub call_using_args: Vec<ResolvedUsingArg>,
    /// Mapping `(value_pat, region_pat)` recording the lexical region/allocator binding owning a
    /// local binding (from explicit `T in r` or unique-region inference), sorted by `value_pat`.
    /// Read by Auto-`DropWith<C>` elaboration (`front2/drop_with.rs`) to target the exact region.
    pub local_region_owners: Vec<(PatId, PatId)>,
    /// The typed lints' findings (rules/args_inline.rs `args-inline`), sorted: no type error,
    /// so a body with findings and no `diags` still lowers and builds; each has no level
    /// (rule 81) and an item-relative range (rule 71).
    pub findings: Vec<crate::rules::args_inline::TypedFinding>,
    /// What the unsafety check could not decide (rules/unsafety.rs `Undecided`), sorted by
    /// place: no type error and no pass; the command files each as "not checked" (rule 3).
    pub undecided: Vec<crate::rules::unsafety::Undecided>,
    /// When the owner's return signature wrote one or more `_` placeholders (`-> _`,
    /// `-> Option<_>`, `-> Result<T, _>`), the concrete finalized return type in `types`.
    pub inferred_output: Option<PTy>,
    /// Whether this body contains any `.do` suspension point (`rules/do_expr.rs`).
    pub suspends: bool,
}

/// Two two-column tables are equal column by column.

/// Two three-column tables are equal column by column.

impl<'a> Checked<'a> {
    /// Keep the completed record after releasing the checker's round arena.
    /// The fork preserves the type and list indices used by every column.
    pub fn copy_in<'b>(&self) -> Result<Checked<'b>, crate::CheckError> {
        use crate::error::table_alloc;
        Ok(Checked {
            types: self.types.fork_in()?,
            expr_ty: crate::error::copy_vec(&self.expr_ty).map_err(table_alloc)?,
            pat_ty: crate::error::copy_vec(&self.pat_ty).map_err(table_alloc)?,
            local_ty: crate::error::copy_vec(&self.local_ty).map_err(table_alloc)?,
            adjusts: self.adjusts.try_clone().map_err(table_alloc)?,
            callees: self.callees.try_clone().map_err(table_alloc)?,
            expr_defs: self.expr_defs.try_clone().map_err(table_alloc)?,
            const_args: self.const_args.try_clone().map_err(table_alloc)?,
            pat_const_args: self.pat_const_args.try_clone().map_err(table_alloc)?,
            pat_defs: self.pat_defs.try_clone().map_err(table_alloc)?,
            union_pats: self.union_pats.try_clone().map_err(table_alloc)?,
            fields: self.fields.try_clone().map_err(table_alloc)?,
            captures: self.captures.try_clone().map_err(table_alloc)?,
            capture_places: self.capture_places.try_clone().map_err(table_alloc)?,
            capture_projs: self.capture_projs.try_clone().map_err(table_alloc)?,
            closures: self.closures.try_clone().map_err(table_alloc)?,
            diags: crate::error::copy_vec(&self.diags).map_err(table_alloc)?,
            why: crate::error::copy_vec(&self.why).map_err(table_alloc)?,
            reads: ReadList { rows: self.reads.rows.try_clone().map_err(table_alloc)? },
            needs: Needs {
                questions: crate::error::copy_vec(&self.needs.questions).map_err(table_alloc)?,
                missing: crate::error::copy_vec(&self.needs.missing).map_err(table_alloc)?,
                first: self.needs.first,
            },
            suggests: crate::rules::suggest::Suggests {
                holes: crate::error::copy_vec(&self.suggests.holes).map_err(table_alloc)?,
                cands: crate::error::copy_vec(&self.suggests.cands).map_err(table_alloc)?,
                steps: self.suggests.steps,
            },
            hidden: crate::error::copy_vec(&self.hidden).map_err(table_alloc)?,
            promoted: crate::error::copy_vec(&self.promoted).map_err(table_alloc)?,
            stalled: crate::error::copy_vec(&self.stalled).map_err(table_alloc)?,
            coroutine_witnesses: crate::error::copy_vec(&self.coroutine_witnesses)
                .map_err(table_alloc)?,
            awaited: crate::error::copy_vec(&self.awaited).map_err(table_alloc)?,
            selected: crate::error::copy_vec(&self.selected).map_err(table_alloc)?,
            fru_fields: self.fru_fields.try_clone().map_err(table_alloc)?,
            default_fields: self.default_fields.try_clone().map_err(table_alloc)?,
            index_mut: crate::error::copy_vec(&self.index_mut).map_err(table_alloc)?,
            bounds_elided: crate::error::copy_vec(&self.bounds_elided).map_err(table_alloc)?,
            call_using_args: crate::error::copy_vec(&self.call_using_args).map_err(table_alloc)?,
            local_region_owners: crate::error::copy_vec(&self.local_region_owners)
                .map_err(table_alloc)?,
            findings: crate::error::copy_vec(&self.findings).map_err(table_alloc)?,
            undecided: crate::error::copy_vec(&self.undecided).map_err(table_alloc)?,
            inferred_output: self.inferred_output,
            suspends: self.suspends,
        })
    }

    /// The generic arguments the constant path at `e` is read at (a list of `types`), or `None`
    /// for a constant with no generics or an expression that names no constant.
    pub fn const_args_of(&self, e: ExprId) -> Option<List> {
        let at = self.const_args.column::<0>().binary_search(&e).ok()?;
        self.const_args.column::<1>().get(at).copied()
    }

    /// The generic arguments the constant pattern `p` is read at (a list of `types`), or
    /// `None` for a constant with no generics or a pattern that names no constant.
    pub fn pat_const_args_of(&self, p: PatId) -> Option<List> {
        let at = self.pat_const_args.column::<0>().binary_search(&p).ok()?;
        self.pat_const_args.column::<1>().get(at).copied()
    }

    /// The future the `.await` at `e` holds while suspended (`<E as IntoFuture>::IntoFuture`,
    /// a type of `types`), or `None` for an expression that is no `.await` or whose future
    /// is not wholly known.
    pub fn awaited_of(&self, e: ExprId) -> Option<PTy> {
        let at = self.awaited.binary_search_by_key(&e, |r| r.0).ok()?;
        self.awaited.get(at).map(|row| row.1)
    }

    /// The steps of the why-chain `w` (a finding's [`Diag::why`]), root first; `None` when
    /// they are not this record's rows (a finding of another record).
    pub fn why_of(&self, w: crate::diag::Why) -> Option<&[crate::diag::WhyStep]> {
        self.why.get((w.start as usize)..((w.start.checked_add(w.len)?) as usize))
    }

    pub fn coroutine_witness(&self, block: ExprId) -> Option<CoroutineWitness> {
        let row = self.coroutine_witnesses.binary_search_by_key(&block, |r| r.0).ok()?;
        self.coroutine_witnesses.get(row).map(|r| r.1)
    }

    /// The projections the callee's signature named at the call `e`, in lowering order (row
    /// `i` has `at == i`); empty for an expression that is no call or whose callee names none.
    pub fn selected_at(&self, e: ExprId) -> &[crate::selected::Projected] {
        let rows = self.call_selections(e);
        rows.get(..rows.partition_point(|r| r.name.is_some())).unwrap_or_default()
    }

    /// The projections in signature order, followed by the callee's lifetime-bearing trait bounds.
    pub fn call_selections(&self, e: ExprId) -> &[crate::selected::Projected] {
        let lo = self.selected.partition_point(|r| r.expr < e);
        let hi = self.selected.partition_point(|r| r.expr <= e);
        self.selected.get(lo..hi).unwrap_or_default()
    }

    /// The rows of [`Checked::capture_places`] of the closure or async block `e`, its
    /// environment's fields in order: empty when the place analysis did not decide `e` (its
    /// captures are then the whole bindings of [`Checked::captures`]).
    pub fn capture_places_of(&self, e: ExprId) -> core::ops::Range<usize> {
        let col = self.capture_places.column::<0>();
        let lo = col.partition_point(|&x| x < e);
        let hi = col.partition_point(|&x| x <= e);
        lo..hi
    }

    /// The fields the struct update at `e` takes from its base, as `(field index, type)` in
    /// field order: two parallel slices, empty for an expression that is no struct update.
    pub fn fru_fields_of(&self, e: ExprId) -> (&[u32], &[PTy]) {
        let col = self.fru_fields.column::<0>();
        let lo = col.partition_point(|&x| x < e);
        let hi = col.partition_point(|&x| x <= e);
        let fields = self.fru_fields.column::<1>().get(lo..hi);
        let types = self.fru_fields.column::<2>().get(lo..hi);
        fields.zip(types).unwrap_or_default()
    }

    /// The fields the base-less struct expression at `e` takes from its defaults, as
    /// `(field index, default's key)` in field order: empty for any other expression.
    pub fn default_fields_of(&self, e: ExprId) -> (&[u32], &[ItemKey]) {
        let col = self.default_fields.column::<0>();
        let lo = col.partition_point(|&x| x < e);
        let hi = col.partition_point(|&x| x <= e);
        let fields = self.default_fields.column::<1>().get(lo..hi);
        let keys = self.default_fields.column::<2>().get(lo..hi);
        fields.zip(keys).unwrap_or_default()
    }

    /// Whether overloaded index expression `e` calls `IndexMut::index_mut` (a mutable place),
    /// not `Index::index`.
    pub fn index_is_mut(&self, e: ExprId) -> bool {
        self.index_mut.binary_search(&e).is_ok()
    }

    /// Whether index expression `e` was statically proven in bounds by `SoaLenEnv` so lowering
    /// may omit `AssertKind::Bounds` and emit `StmtKind::Assume` → `Op::Assume`.
    pub fn is_bounds_elided(&self, e: ExprId) -> bool {
        self.bounds_elided.binary_search(&e).is_ok()
    }

    /// Resolved implicit `using` capability arguments for call/method expression `e`, in trailing
    /// ABI order.
    #[inline]
    pub fn call_using_args_of(&self, e: ExprId) -> &[ResolvedUsingArg] {
        let lo = self.call_using_args.partition_point(|a| a.call < e);
        let hi = self.call_using_args.partition_point(|a| a.call <= e);
        self.call_using_args.get(lo..hi).unwrap_or_default()
    }

    /// The owning region/allocator binding `PatId` for local binding `p` (from `T in r` or
    /// unique-region inference), if any.
    #[inline]
    pub fn local_region_owner_of(&self, p: PatId) -> Option<PatId> {
        let idx = self.local_region_owners.binary_search_by_key(&p, |&(k, _)| k).ok()?;
        self.local_region_owners.get(idx).map(|row| row.1)
    }

    /// The error payload conversion of the desugared `?` match `e`, if non-identity.
    /// The target is the error union. Ordinary expression adjustments apply to the
    /// success value and must never see this conversion.
    pub fn try_adjustment_of(&self, e: ExprId) -> Option<(AdjustKind, PTy)> {
        let rows = &self.types.try_adjusts;
        let Ok(at) = rows.column::<0>().binary_search(&e) else { return None };
        let (_, &kind, &target) = rows.get(at)?;
        Some((kind, target))
    }

    /// How pattern `p` matches or narrows a structural union, if applicable.
    pub fn union_pat_of(&self, p: PatId) -> Option<UnionPat> {
        let at = self.union_pats.column::<0>().binary_search(&p).ok()?;
        self.union_pats.column::<1>().get(at).copied()
    }

    /// Equal results ignoring the read list and needs: what the read-list property compares.
    pub fn same_result(&self, other: &Checked<'a>) -> bool {
        self.types == other.types
            && self.expr_ty == other.expr_ty
            && self.pat_ty == other.pat_ty
            && self.local_ty == other.local_ty
            && self.adjusts == other.adjusts
            && self.callees == other.callees
            && self.expr_defs == other.expr_defs
            && self.const_args == other.const_args
            && self.pat_const_args == other.pat_const_args
            && self.pat_defs == other.pat_defs
            && self.union_pats == other.union_pats
            && self.fields == other.fields
            && self.captures == other.captures
            && self.capture_places.column::<0>() == other.capture_places.column::<0>()
            && self.capture_places.column::<1>() == other.capture_places.column::<1>()
            && self.capture_places.column::<2>() == other.capture_places.column::<2>()
            && self.capture_places.column::<3>() == other.capture_places.column::<3>()
            && self.capture_places.column::<4>() == other.capture_places.column::<4>()
            && self.capture_places.column::<5>() == other.capture_places.column::<5>()
            && self.capture_projs.column::<0>() == other.capture_projs.column::<0>()
            && self.capture_projs.column::<1>() == other.capture_projs.column::<1>()
            && self.capture_projs.column::<2>() == other.capture_projs.column::<2>()
            && self.capture_projs.column::<3>() == other.capture_projs.column::<3>()
            && self.closures.column::<0>() == other.closures.column::<0>()
            && self.closures.column::<1>() == other.closures.column::<1>()
            && self.closures.column::<2>() == other.closures.column::<2>()
            && self.closures.column::<3>() == other.closures.column::<3>()
            && self.closures.column::<4>() == other.closures.column::<4>()
            && self.diags == other.diags
            && self.why == other.why
            && self.suggests == other.suggests
            && self.hidden == other.hidden
            && self.promoted == other.promoted
            && self.stalled == other.stalled
            && self.coroutine_witnesses == other.coroutine_witnesses
            && self.awaited == other.awaited
            && self.selected == other.selected
            && self.fru_fields == other.fru_fields
            && self.default_fields == other.default_fields
            && self.index_mut == other.index_mut
            && self.bounds_elided == other.bounds_elided
            && self.call_using_args == other.call_using_args
            && self.local_region_owners == other.local_region_owners
            && self.findings == other.findings
            && self.undecided == other.undecided
            && self.inferred_output == other.inferred_output
            && self.suspends == other.suspends
    }
}

impl<'a> PartialEq for Checked<'a> {
    fn eq(&self, other: &Checked<'a>) -> bool {
        self.same_result(other) && self.reads == other.reads && self.needs == other.needs
    }
}

impl<'a> Eq for Checked<'a> {}

impl<'a> core::fmt::Debug for Checked<'a> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Checked")
            .field("types", &self.types)
            .field("expr_ty", &self.expr_ty)
            .field("pat_ty", &self.pat_ty)
            .field("local_ty", &self.local_ty)
            .field("adjusts", &self.adjusts)
            .field("callees", &self.callees)
            .field("union_pats", &self.union_pats)
            .field("fields", &self.fields)
            .field("captures", &self.captures)
            .field("capture_places", &self.capture_places)
            .field("capture_projs", &self.capture_projs)
            .field("closures", &self.closures)
            .field("diags", &self.diags)
            .field("why", &self.why)
            .field("suggests", &self.suggests)
            .field("hidden", &self.hidden)
            .field("promoted", &self.promoted)
            .field("stalled", &self.stalled)
            .field("coroutine_witnesses", &self.coroutine_witnesses)
            .field("awaited", &self.awaited)
            .field("selected", &self.selected)
            .field("fru_fields", &self.fru_fields)
            .field("default_fields", &self.default_fields)
            .field("index_mut", &self.index_mut)
            .field("bounds_elided", &self.bounds_elided)
            .field("call_using_args", &self.call_using_args)
            .field("local_region_owners", &self.local_region_owners)
            .field("findings", &self.findings)
            .field("undecided", &self.undecided)
            .field("inferred_output", &self.inferred_output)
            .field("suspends", &self.suspends)
            .field("reads", &self.reads)
            .field("needs", &self.needs)
            .finish()
    }
}
