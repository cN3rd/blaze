//! Builtin Clone for tuples, records, unions, closures, function items and pointers.
//!
//! Both walks table the shim at the trait method and use [`CloneShim::plan`] for
//! lowering and cache identity. The whole-program walk saves the asking caller
//! alongside its plan for resolving field clones. The lazy record walk can ask
//! directly in the trait method's world (world_items.rs `ctor_world`) and replays
//! the selection on cache hits. Coherence makes these ground answers global.
//!
//! A closure's `Copy` is asked capture by capture (the Reference: a closure is `Copy` "if it
//! captures values only by immutable reference or by values that are `Copy`"), each capture's
//! type its environment's field: the solver's closure type has no upvars yet (blaze-typeck
//! infer/facts.rs, "The upvars: `()`", the wiring's known limit), so its answer for the closure
//! as a whole would call every closure `Copy`.

use core::cell::RefCell;

use blaze_build::layout::LayoutFacts;
use blaze_build::{BuildError, Instance};
use blaze_typeck::{ItemKey, LangItem, List, PNode, PTy, PortableTys, ResolveError};
use hashbrown::HashMap as Map;
use std::vec::Vec;

use crate::fn_shim::past_ground;
use crate::seam::{FrontEnd, LangRefusal};

/// Only language-provided shims use this policy. Written impls keep their own bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CopyRule {
    Always,
    Solver,
    Captures { owner: ItemKey, ordinal: u32, args: List },
}

impl CopyRule {
    fn of(node: PNode) -> Option<Self> {
        match node {
            PNode::FnDef(..) | PNode::FnPtr(..) => Some(Self::Always),
            PNode::Tuple(_) | PNode::Record(..) | PNode::Union(_) | PNode::Adt(..) => {
                Some(Self::Solver)
            }
            PNode::Closure { owner, ordinal, args } => {
                Some(Self::Captures { owner, ordinal, args })
            }
            PNode::Bool
            | PNode::Char
            | PNode::Int(_)
            | PNode::Uint(_)
            | PNode::Float(_)
            | PNode::Str
            | PNode::Never
            | PNode::Ref(..)
            | PNode::OutRef(_)
            | PNode::Ptr(..)
            | PNode::Array(..)
            | PNode::Slice(_)
            | PNode::Pat(..)
            | PNode::Future(..)
            | PNode::Coroutine { .. }
            | PNode::Param(_)
            | PNode::Alias { .. }
            | PNode::Opaque(..)
            | PNode::Infer
            | PNode::Error
            | PNode::ConstValue { .. }
            | PNode::ConstParam(_)
            | PNode::Dynamic(_)
            | PNode::ExTrait(..)
            | PNode::ExProj { .. }
            | PNode::ExAuto(_)
            | PNode::Foreign(_) => None,
        }
    }
}

/// Recognize a tabled shim without asking the solver. Before impl selection, leave ADTs
/// to the resolver so explicit implementations (including clone_from) always win.
fn recognize(
    method: Option<ItemKey>,
    called: Instance,
    ground: &PortableTys<'_>,
    include_adt: bool,
) -> Result<Option<CloneShim>, BuildError> {
    if method != Some(called.item) {
        return Ok(None);
    }
    let Some(me) = only_arg(called, ground)? else { return Ok(None) };
    let node = ground.view().node(me).map_err(past_ground)?;
    if !include_adt && matches!(node, PNode::Adt(..)) {
        return Ok(None);
    }
    Ok(CloneShim::of(called.item, me, node))
}

pub(crate) fn language_clone<P: FrontEnd>(
    program: &P,
    called: Instance,
    ground: &PortableTys<'_>,
) -> Result<Option<CloneShim>, BuildError> {
    recognize(program.lang_trait_fn(LangItem::Clone, "clone"), called, ground, true)
}

/// The single argument of `called` (a `Clone` method's `Self`), `Ok(None)` when it has another
/// count; `Err` when its list is not in the ground table.
fn only_arg(called: Instance, ground: &PortableTys<'_>) -> Result<Option<PTy>, BuildError> {
    let &[me] = ground.view().list(called.args).map_err(past_ground)? else { return Ok(None) };
    Ok(Some(me))
}

/// Builtin `Clone::clone` for types that can never have a user-written `impl Clone` (checked
/// before `FrontEnd::resolve`). `PNode::Adt` is intentionally excluded here so an explicit
/// `impl Clone for S` always wins via `resolve`; see [`language_clone_adt`].
pub(crate) fn language_clone_unconditional<P: FrontEnd>(
    program: &P,
    called: Instance,
    ground: &PortableTys<'_>,
) -> Result<Option<CloneShim>, BuildError> {
    recognize(program.lang_trait_fn(LangItem::Clone, "clone"), called, ground, false)
}

/// Builtin `Clone::clone` fallback after `FrontEnd::resolve` returned
/// `ResolveError::NoImpl`: requires a proven `Self: Clone`.
pub(crate) fn language_clone_adt<P: FrontEnd>(
    program: &P,
    caller: usize,
    called: Instance,
    trait_: ItemKey,
    ground: &mut PortableTys<'_>,
) -> Result<Option<CloneShim>, ResolveError> {
    let Some(clone) = program.lang_trait_fn(LangItem::Clone, "clone") else {
        return Ok(None);
    };
    if called.item != clone {
        return Ok(None);
    }
    let Some(me) = adt_self(called, ground)? else { return Ok(None) };
    if program.holds(caller, trait_, me, ground)? {
        Ok(CloneShim::of(clone, me, ground.view().node(me).map_err(ResolveError::Check)?))
    } else {
        Ok(None)
    }
}

/// Builtin `Clone::clone_from` for types that can never have a user-written `impl Clone`
/// (checked before `FrontEnd::resolve`). Unlike `Clone::clone`, `Clone::clone_from` has a real
/// default body in `core` (`*self = source.clone()`), so resolving to the trait's own
/// `clone_from` item lets normal checking and lowering compile that default body at `[Self]`,
/// whose inner `source.clone()` hits [`language_clone_unconditional`]. `PNode::Adt` is
/// intentionally excluded here so an explicit `impl Clone for S` (which may override
/// `clone_from`) always wins via `resolve`; see [`language_clone_from_adt`].
pub(crate) fn language_clone_from_unconditional<P: FrontEnd>(
    program: &P,
    called: Instance,
    ground: &PortableTys<'_>,
) -> Result<Option<ItemKey>, BuildError> {
    Ok(recognize(program.lang_trait_fn(LangItem::Clone, "clone_from"), called, ground, false)?
        .map(|shim| shim.clone))
}

/// `called`'s single argument when it is an ADT (the `AUTO_COPY_PUB` path), `Ok(None)` for
/// any other `Self`; an unreadable list or node is `ResolveError::Check`, the record's own
/// error, as [`Clones::note`] reports it.
fn adt_self(called: Instance, ground: &PortableTys<'_>) -> Result<Option<PTy>, ResolveError> {
    let view = ground.view();
    let &[me] = view.list(called.args).map_err(ResolveError::Check)? else { return Ok(None) };
    Ok(matches!(view.node(me).map_err(ResolveError::Check)?, PNode::Adt(..)).then_some(me))
}

/// Resolve provided trait methods at the selected ADT's ground arguments.
pub(crate) fn language_default_method_adt<P: FrontEnd>(
    program: &P,
    caller: usize,
    called: Instance,
    trait_: ItemKey,
    ground: &mut PortableTys<'_>,
) -> Result<Option<(ItemKey, List)>, ResolveError> {
    if program.lang_trait_fn(LangItem::Clone, "clone_from") == Some(called.item) {
        let Some(me) = adt_self(called, ground)? else { return Ok(None) };
        return Ok(program
            .holds_args(caller, trait_, &[me], ground)?
            .then_some((called.item, called.args)));
    }
    if program.lang_trait_fn(LangItem::Eq, "assert_receiver_is_total_eq") == Some(called.item) {
        let Some(me) = adt_self(called, ground)? else { return Ok(None) };
        return Ok(program
            .holds_args(caller, trait_, &[me], ground)?
            .then_some((called.item, called.args)));
    }
    if program.lang_trait_fn(LangItem::PartialEq, "ne") == Some(called.item) {
        let &[me, rhs] = ground.view().list(called.args).map_err(ResolveError::Check)? else {
            return Ok(None);
        };
        if me != rhs
            || !matches!(ground.view().node(me).map_err(ResolveError::Check)?, PNode::Adt(..))
        {
            return Ok(None);
        }
        return Ok(program
            .holds_args(caller, trait_, &[me, me], ground)?
            .then_some((called.item, called.args)));
    }
    if program.lang_trait_fn(LangItem::Hash, "hash_slice") == Some(called.item) {
        let &[me, _hasher] = ground.view().list(called.args).map_err(ResolveError::Check)? else {
            return Ok(None);
        };
        if !matches!(ground.view().node(me).map_err(ResolveError::Check)?, PNode::Adt(..)) {
            return Ok(None);
        }
        return Ok(program
            .holds_args(caller, trait_, &[me], ground)?
            .then_some((called.item, called.args)));
    }
    Ok(None)
}

/// Builtin `From::from` for structural error unions (`Self = A | B`, `T = A` or strict sub-union).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LanguageFrom {
    /// The lang trait's `from`.
    pub(crate) from: ItemKey,
}

/// Recognizes a call to `From::from` where `Self` is a structural union `Dst` and `T` is a strict
/// member or strict sub-union of `Dst` (`Src != Dst`).
pub(crate) fn language_from<P: FrontEnd>(
    program: &P,
    called: Instance,
    ground: &PortableTys<'_>,
) -> Result<Option<LanguageFrom>, BuildError> {
    let Some(from) = program.lang_trait_fn(LangItem::From, "from") else { return Ok(None) };
    if called.item != from {
        return Ok(None);
    }
    let view = ground.view();
    let &[dst, src] = view.list(called.args).map_err(past_ground)? else { return Ok(None) };
    if dst == src {
        return Ok(None);
    }
    let PNode::Union(dst_l) = view.node(dst).map_err(past_ground)? else { return Ok(None) };
    let dst_members = view.list(dst_l).map_err(past_ground)?;
    let ok = if let PNode::Union(src_l) = view.node(src).map_err(past_ground)? {
        let src_members = view.list(src_l).map_err(past_ground)?;
        !src_members.is_empty()
            && src_members.len() < dst_members.len()
            && src_members.iter().all(|sm| dst_members.iter().any(|dm| dm == sm))
    } else {
        dst_members.contains(&src)
    };
    Ok(ok.then_some(LanguageFrom { from }))
}

/// Builtin `FnPtr` trait method (`addr`, `as_ptr`, `from_ptr`) for a function pointer `Self`
/// (`PNode::FnPtr`): the language provides the impl (no impl item in `core`), lowering the
/// function pointer directly to its address or raw pointer (or back from a pointer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LanguageFnPtr {
    /// The `FnPtr` trait method (`addr`, `as_ptr`, or `from_ptr`).
    pub(crate) item: ItemKey,
}

/// Whether `item` is one of the builtin `FnPtr` trait methods (`addr`, `as_ptr`, `from_ptr`).
pub(crate) fn is_language_fn_ptr_item<P: FrontEnd>(program: &P, item: ItemKey) -> bool {
    ["addr", "as_ptr", "from_ptr"]
        .into_iter()
        .any(|name| program.lang_trait_fn(LangItem::FnPtrTrait, name) == Some(item))
}

/// Recognizes a call to a builtin `FnPtr` trait method where `Self` is a function pointer.
pub(crate) fn language_fn_ptr<P: FrontEnd>(
    program: &P,
    called: Instance,
    ground: &PortableTys<'_>,
) -> Result<Option<LanguageFnPtr>, BuildError> {
    if !is_language_fn_ptr_item(program, called.item) {
        return Ok(None);
    }
    let Some(me) = only_arg(called, ground)? else { return Ok(None) };
    Ok(matches!(ground.view().node(me).map_err(past_ground)?, PNode::FnPtr(..))
        .then_some(LanguageFnPtr { item: called.item }))
}

/// Why a builtin clone's `Self: Copy` has no answer, or a shim's fn item self was not resolved
/// (fn_item_resolve.rs): the solver's (a record it could not make, a selection refused), or a
/// build fact (a closure's environment that could not be grounded at its arguments, a shim
/// instance's arguments past the ground table).
#[derive(Debug)]
pub(crate) enum NoteError {
    Resolve(ResolveError),
    Build(BuildError),
}

impl From<ResolveError> for NoteError {
    fn from(e: ResolveError) -> Self {
        NoteError::Resolve(e)
    }
}

impl From<BuildError> for NoteError {
    fn from(e: BuildError) -> Self {
        NoteError::Build(e)
    }
}

/// A `Clone::clone` instance whose `Self` is a type the language gives `Clone`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CloneShim {
    /// The trait's `clone`.
    pub(crate) clone: ItemKey,
    /// `Self`.
    me: PTy,
    rule: CopyRule,
}

/// Compute the code key together with the decision. A closure's ground environment
/// can change its ABI without changing its name, even if both versions are Copy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClonePlan {
    pub(crate) bytes: bool,
    pub(crate) key_args: List,
}

/// Follow the same by-value edges as layout's parts. Append each identity and
/// grounded environment once, in field order. Return Self's own capture list
/// for the solver, which does not yet see closure upvars.
fn capture_keys(
    me: PTy,
    facts: &dyn LayoutFacts,
    ground: &mut PortableTys<'_>,
    key: &mut Vec<PTy>,
) -> Result<Option<List>, BuildError> {
    let mut captures = None;
    let mut todo = Vec::new();
    let mut done = Map::<PTy, bool, foldhash::fast::FixedState>::with_hasher(
        foldhash::fast::FixedState::with_seed(0),
    );
    todo.push((me, Some(0usize)));
    while let Some((ty, depth)) = todo.pop() {
        let Some(depth) = depth else {
            done.insert(ty, true);
            continue;
        };
        match done.get(&ty).copied() {
            Some(true) => continue,
            Some(false) => {
                return Err(BuildError::Malformed { what: "recursive by-value clone field" });
            }
            None => {}
        }
        if depth >= 256 {
            return Err(BuildError::Malformed { what: "clone field nesting exceeds 256 levels" });
        }
        done.insert(ty, false);
        todo.push((ty, None));
        let child = Some(depth + 1);
        let view = ground.view();
        let node = view.node(ty).map_err(past_ground)?;
        match node {
            PNode::Tuple(l) | PNode::Record(_, l) | PNode::Union(l) => {
                for &field in view.list(l).map_err(past_ground)?.iter().rev() {
                    todo.push((field, child));
                }
            }
            PNode::Array(t, _) | PNode::Slice(t) | PNode::Pat(t, _) => todo.push((t, child)),
            PNode::Adt(item, l) => {
                let adt = facts.adt(item).ok_or(BuildError::NoAdt { adt: item })?;
                let args = <[_]>::to_vec(view.list(l).map_err(past_ground)?);
                if usize::try_from(adt.generics) != Ok(args.len()) {
                    return Err(BuildError::Malformed {
                        what: "wrong generic argument count for clone field",
                    });
                }
                for field in adt.fields.iter().rev() {
                    let t =
                        blaze_build::ground(adt.types, field.ty, args.as_slice(), ground, facts)?;
                    todo.push((t, child));
                }
            }
            PNode::Closure { owner, ordinal, args } | PNode::Coroutine { owner, ordinal, args } => {
                let (types, env) = if matches!(node, PNode::Closure { .. }) {
                    let c = facts
                        .closure(owner, ordinal)
                        .ok_or(BuildError::ClosureOwnerUnchecked { owner, ordinal })?;
                    (c.types, c.env)
                } else {
                    let c = facts
                        .coroutine(owner, ordinal)
                        .ok_or(BuildError::CoroutineOwnerUnchecked { owner, ordinal })?;
                    (c.types, c.env)
                };
                let args = <[_]>::to_vec(view.list(args).map_err(past_ground)?);
                let env = blaze_build::ground(types, env, args.as_slice(), ground, facts)?;
                let PNode::Tuple(fields) = ground.view().node(env).map_err(past_ground)? else {
                    return Err(BuildError::Malformed {
                        what: "a capture environment that is not a tuple",
                    });
                };
                if ty == me {
                    captures = Some(fields);
                } else {
                    key.push(ty);
                }
                key.push(env);
                todo.push((env, child));
            }
            PNode::FnDef(..)
            | PNode::FnPtr(..)
            | PNode::Bool
            | PNode::Char
            | PNode::Int(_)
            | PNode::Uint(_)
            | PNode::Float(_)
            | PNode::Str
            | PNode::Never
            | PNode::Ref(..)
            | PNode::OutRef(_)
            | PNode::Ptr(..)
            | PNode::Future(..)
            | PNode::Param(_)
            | PNode::Alias { .. }
            | PNode::Opaque(..)
            | PNode::Infer
            | PNode::Error
            | PNode::ConstValue { .. }
            | PNode::ConstParam(_)
            | PNode::Dynamic(_)
            | PNode::ExTrait(..)
            | PNode::ExProj { .. }
            | PNode::ExAuto(_)
            | PNode::Foreign(_) => {}
        }
    }
    Ok(captures)
}

impl CloneShim {
    fn of(clone: ItemKey, me: PTy, node: PNode) -> Option<Self> {
        CopyRule::of(node).map(|rule| Self { clone, me, rule })
    }

    /// Ground closure captures before querying Copy. The solver currently sees empty
    /// upvars for the closure itself. Both builders use this exact decision.
    pub(crate) fn plan(
        self,
        copy: Option<ItemKey>,
        facts: &dyn LayoutFacts,
        ground: &mut PortableTys<'_>,
        mut holds: impl FnMut(ItemKey, PTy, &mut PortableTys<'_>) -> Result<bool, ResolveError>,
    ) -> Result<ClonePlan, NoteError> {
        let mut key = Vec::new();
        key.push(self.me);
        let captures = { capture_keys(self.me, facts, ground, &mut key)? };
        let bytes = match (self.rule, copy) {
            (CopyRule::Always, _) => true,
            (CopyRule::Solver, None) => false,
            (CopyRule::Solver, Some(copy)) => holds(copy, self.me, ground)?,
            (CopyRule::Captures { .. }, copy) => {
                let l =
                    captures.ok_or(BuildError::Malformed { what: "missing clone capture list" })?;
                let mut all = copy.is_some();
                if let Some(copy) = copy {
                    let fields = { <[_]>::to_vec(ground.view().list(l).map_err(past_ground)?) };
                    for &field in fields.as_slice() {
                        if !holds(copy, field, ground)? {
                            all = false;
                            break;
                        }
                    }
                }
                all
            }
        };
        let full = |_| BuildError::Malformed { what: "the ground table is full" };
        if let (true, Some(item)) = (bytes, copy) {
            let mark = ground.intern(PNode::FnDef(item, List::EMPTY)).map_err(full)?;
            key.push(mark);
        }
        let key_args = ground.intern_list(key.as_slice()).map_err(full)?;
        Ok(ClonePlan { bytes, key_args })
    }
}

/// The build's builtin clones: `Clone::clone` and `Copy` as the program declares them (`None`:
/// a `no_core` program without them, which calls no builtin clone or has nothing `Copy`), and
/// each `Self` met with its `Copy` answer.
pub(crate) struct Clones {
    clone: Option<ItemKey>,
    copy: Option<ItemKey>,
    /// Each ground Self's decision and the first caller whose world resolved it.
    copies: RefCell<Map<PTy, (ClonePlan, usize), foldhash::fast::FixedState>>,
}

impl Clones {
    /// Asks the lang items once per build; a lookup the front end refuses stops it by name.
    /// `alloc` is the build's: it holds the `Self` met for the build.
    pub(crate) fn of<P: FrontEnd>(program: &P) -> Result<Clones, LangRefusal> {
        Ok(Clones {
            clone: program.lang_trait_fn(LangItem::Clone, "clone"),
            copy: program.lang_item(LangItem::Copy)?,
            copies: RefCell::new(Map::with_hasher(foldhash::fast::FixedState::with_seed(0))),
        })
    }

    /// `called` as a builtin `clone` (module doc), including `AUTO_COPY_PUB` ADTs (used once
    /// an instance has already been declared as the trait's `clone`); `Ok(None)` for any other
    /// call; `Err` when its arguments are not in the ground table.
    pub(crate) fn shim_of(
        &self,
        called: Instance,
        ground: &PortableTys<'_>,
    ) -> Result<Option<CloneShim>, BuildError> {
        recognize(self.clone, called, ground, true)
    }

    /// The tabled index of `called` as a builtin clone: the trait's `clone` row (`None` when the
    /// program tables no such fn: the call stays refused by name). `Self: Copy` is asked first,
    /// in fn `caller`'s world, and kept ([`Clones::plan_of`]).
    pub(crate) fn owner<P: FrontEnd>(
        &self,
        program: &P,
        facts: &dyn LayoutFacts,
        caller: usize,
        called: Instance,
        ground: &mut PortableTys<'_>,
    ) -> Option<Result<usize, NoteError>> {
        let shim = match self.shim_of(called, ground) {
            Ok(shim) => shim?,
            Err(e) => return Some(Err(NoteError::Build(e))),
        };
        let c = program.fn_index(shim.clone)?;
        Some(self.note(program, facts, caller, shim, ground).map(|()| c))
    }

    /// [`Clones::owner`] for non-ADT types that never have user-written `impl Clone`.
    pub(crate) fn owner_non_adt<P: FrontEnd>(
        &self,
        program: &P,
        facts: &dyn LayoutFacts,
        caller: usize,
        called: Instance,
        ground: &mut PortableTys<'_>,
    ) -> Option<Result<usize, NoteError>> {
        let shim = match recognize(self.clone, called, ground, false) {
            Ok(shim) => shim?,
            Err(e) => return Some(Err(NoteError::Build(e))),
        };
        let c = program.fn_index(shim.clone)?;
        Some(self.note(program, facts, caller, shim, ground).map(|()| c))
    }

    /// Fallback after `FrontEnd::resolve` returned `ResolveError::NoImpl`:
    /// if `Self: Clone` holds, notes `Self: Copy` and returns the trait's `clone` row.
    pub(crate) fn owner_adt<P: FrontEnd>(
        &self,
        program: &P,
        facts: &dyn LayoutFacts,
        caller: usize,
        called: Instance,
        trait_: ItemKey,
        ground: &mut PortableTys<'_>,
    ) -> Option<Result<usize, NoteError>> {
        let shim = match language_clone_adt(program, caller, called, trait_, ground) {
            Ok(shim) => shim?,
            Err(e) => return Some(Err(NoteError::Resolve(e))),
        };
        let c = program.fn_index(shim.clone)?;
        Some(self.note(program, facts, caller, shim, ground).map(|()| c))
    }

    /// Asks `shim`'s `Self: Copy` in fn `caller`'s world, once per `Self`. A fn item and a fn
    /// pointer are `Copy` (the Reference, "Special types and traits"); the solver says so where
    /// the program declares `Copy`, and with no `Copy` declared they have no field to clone, so
    /// their clone is their bytes either way. A closure: each capture (module doc).
    fn note<P: FrontEnd>(
        &self,
        program: &P,
        facts: &dyn LayoutFacts,
        caller: usize,
        shim: CloneShim,
        ground: &mut PortableTys<'_>,
    ) -> Result<(), NoteError> {
        if self.copies.borrow().contains_key(&shim.me) {
            return Ok(());
        }
        let plan = shim.plan(self.copy, facts, ground, |trait_, ty, ground| {
            program.holds(caller, trait_, ty, ground)
        })?;
        let mut copies = self.copies.borrow_mut();
        {
            copies.insert(shim.me, (plan, caller));
        }
        Ok(())
    }

    /// A shim cannot be keyed or built without its recorded decision and caller.
    pub(crate) fn plan_of(&self, shim: CloneShim) -> Result<(ClonePlan, usize), BuildError> {
        self.copies.borrow().get(&shim.me).copied().ok_or(BuildError::Malformed {
            what: "a builtin `clone` used before its `Self: Copy` was asked",
        })
    }
}

#[cfg(test)]
mod auto_copy_pub_tests {
    use crate::refusal::SourceFile;
    use crate::run::{NewFront, run};

    const RUST2024: NewFront<'static> = NewFront {
        package: "ladder",
        edition: "2024",
        shelf: None,
        overflow: blaze_build::OverflowChecks::Off,
    };

    const PRELUDE: &str = "#![feature(no_core, lang_items, negative_impls)]
#![no_core]
#![no_main]

#[lang = \"sized\"]
trait Sized {}

#[lang = \"copy\"]
trait Copy: Clone {}

#[lang = \"clone\"]
trait Clone {
    fn clone(&self) -> Self;
    fn clone_from(&mut self, source: &Self) {
        *self = source.clone();
    }
}

#[lang = \"drop\"]
trait Drop {
    fn drop(&mut self);
}

impl Copy for i32 {}
impl Clone for i32 {
    fn clone(&self) -> Self { *self }
}

impl Copy for u32 {}
impl Clone for u32 {
    fn clone(&self) -> Self { *self }
}
";

    fn run_edition(front: NewFront<'static>, body: &str) -> Result<u8, crate::run::RunError> {
        let text = {
            let mut text = std::string::String::with_capacity(PRELUDE.len() + body.len());
            text.push_str(PRELUDE);
            text.push_str(body);
            text
        };
        let files = [SourceFile { path: "src/main.rs", text: text.as_str() }];
        run(&files, "src/main.rs", None, front)
    }

    #[test]
    #[cfg(target_arch = "aarch64")]
    fn blaze_explicit_impl_clone_wins_without_ambiguity() {
        let got = run_edition(
            RUST2024,
            "
pub struct Pos { pub x: i32, pub y: i32 }
impl Clone for Pos {
    fn clone(&self) -> Self { Pos { x: self.x + 100, y: self.y } }
}

#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    let p = Pos { x: 3, y: 4 };
    let q = p.clone();
    q.x + q.y
}
",
        );
        assert_eq!(crate::must_ok(got, "run clone fixture"), 107);
    }

    #[test]
    fn blaze_private_field_private_unit_and_drop_stay_move_only() {
        let priv_field = run_edition(
            RUST2024,
            "
pub struct Mixed { pub x: i32, secret: i32 }
fn need_copy<T: Copy>(x: T) -> T { x }
#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    need_copy(Mixed { x: 1, secret: 2 }).x
}
",
        );
        assert!(priv_field.is_err(), "struct with private field must not be auto-Copy");

        let priv_tuple = run_edition(
            RUST2024,
            "
pub struct Handle(u32);
fn need_copy<T: Copy>(x: T) -> T { x }
#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    need_copy(Handle(1)).0 as i32
}
",
        );
        assert!(priv_tuple.is_err(), "tuple struct with private field must not be auto-Copy");

        let priv_unit = run_edition(
            RUST2024,
            "
struct SecretToken;
fn need_copy<T: Copy>(x: T) -> T { x }
#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    let _ = need_copy(SecretToken);
    0
}
",
        );
        assert!(priv_unit.is_err(), "private unit struct must not be auto-Copy");

        let has_drop = run_edition(
            RUST2024,
            "
pub struct Guard { pub x: i32 }
impl Drop for Guard { fn drop(&mut self) {} }
fn need_copy<T: Copy>(x: T) -> T { x }
#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    need_copy(Guard { x: 1 }).x
}
",
        );
        assert!(has_drop.is_err(), "struct with Drop must not be auto-Copy");
    }

    #[test]
    fn rust_2024_edition_is_unaffected() {
        let res = run_edition(
            RUST2024,
            "
pub struct Pos { pub x: i32, pub y: i32 }
fn need_copy<T: Copy>(x: T) -> T { x }
#[unsafe(no_mangle)]
pub extern \"C\" fn main() -> i32 {
    need_copy(Pos { x: 1, y: 2 }).x
}
",
        );
        assert!(res.is_err(), "Rust 2024 structs must NOT get auto-Copy");
    }
}

#[cfg(test)]
#[test]
fn clone_plan_keys_the_solver_answer_and_grounded_captures() {
    use blaze_build::layout::{ClosureFacts, Missing, ReprAttrs, ValidRange};
    use blaze_typeck::{Adt, AdtKind, FnPtrHeader, RecordSchema, UintTy};

    struct Facts<'a>(ClosureFacts<'a>);
    impl LayoutFacts for Facts<'_> {
        fn adt(&self, _: ItemKey) -> Option<Adt<'_>> {
            Some(Adt {
                kind: AdtKind::Struct,
                generics: 1,
                variants: &[],
                fields: &[],
                types: self.0.types,
            })
        }
        fn repr(&self, item: ItemKey) -> Result<ReprAttrs, Missing> {
            Err(Missing { item })
        }
        fn discriminant(&self, item: ItemKey, _: u32) -> Result<Option<i128>, Missing> {
            Err(Missing { item })
        }
        fn valid_range(&self, item: ItemKey) -> Result<ValidRange, Missing> {
            Err(Missing { item })
        }
        fn closure(&self, owner: ItemKey, ordinal: u32) -> Option<ClosureFacts<'_>> {
            (owner == ItemKey(3) && ordinal == 0).then_some(self.0)
        }
    }

    let mut types = PortableTys::new();
    let param = crate::must_ok(types.intern(PNode::Param(0)), "intern param");
    let flag = crate::must_ok(types.intern(PNode::Bool), "intern flag");
    let fields = crate::must_ok(types.intern_list(&[flag, param]), "intern fields");
    let env = crate::must_ok(types.intern(PNode::Tuple(fields)), "intern env");
    let io = crate::must_ok(types.intern_list(&[flag]), "intern io");
    let sig = crate::must_ok(types.intern(PNode::FnPtr(io, FnPtrHeader::RUST)), "intern sig");
    let empty = crate::must_ok(types.intern(PNode::Tuple(List::EMPTY)), "intern empty");
    let byte = crate::must_ok(types.intern(PNode::Uint(UintTy::U8)), "intern byte");
    let wide = crate::must_ok(types.intern(PNode::Uint(UintTy::U64)), "intern wide");
    let byte_fields = crate::must_ok(types.intern_list(&[byte]), "intern byte fields");
    let wide_fields = crate::must_ok(types.intern_list(&[wide]), "intern wide fields");
    let byte_env = crate::must_ok(types.intern(PNode::Tuple(byte_fields)), "intern byte env");
    let wide_env = crate::must_ok(types.intern(PNode::Tuple(wide_fields)), "intern wide env");
    let facts =
        Facts(ClosureFacts { types: types.view(), kind: blaze_build::FnTrait::Fn, sig, env });
    let mut ground = PortableTys::new();
    let ch = crate::must_ok(ground.intern(PNode::Char), "intern ch");
    let args = crate::must_ok(ground.intern_list(&[ch]), "intern args");
    let clone = ItemKey(1);
    let copy = ItemKey(2);
    let owner = ItemKey(3);

    // Same tuple, closure identity and Copy answer, different capture ABI.
    let closure =
        crate::must_ok(ground.intern(PNode::Closure { owner, ordinal: 0, args }), "intern closure");
    let tuple =
        PNode::Tuple(crate::must_ok(ground.intern_list(&[closure]), "intern closure fields"));
    let tuple_ty = crate::must_ok(ground.intern(tuple), "intern tuple");
    let shim = crate::must_some(CloneShim::of(clone, tuple_ty, tuple), "tuple clone shim");
    let [small, large] = [byte_env, wide_env].map(|env| {
        let changed = Facts(ClosureFacts { env, ..facts.0 });
        crate::must_ok(
            shim.plan(Some(copy), &changed, &mut ground, |_, _, _| Ok(true)),
            "plan changed captures",
        )
    });
    assert!(small.bytes && large.bytes);
    assert_ne!(small.key_args, large.key_args);

    for node in [
        PNode::Tuple(args),
        PNode::Record(RecordSchema(1), args),
        PNode::Union(args),
        PNode::Adt(owner, args),
        PNode::Closure { owner, ordinal: 0, args },
        PNode::FnDef(owner, args),
        PNode::FnPtr(args, FnPtrHeader::RUST),
    ] {
        let me = crate::must_ok(ground.intern(node), "intern receiver");
        let called = Instance {
            item: clone,
            args: crate::must_ok(ground.intern_list(&[me]), "receiver arguments"),
        };
        let recognized =
            crate::must_ok(recognize(Some(clone), called, &ground, true), "recognize with ADTs");
        let shim = crate::must_some(recognized, "clone shim");
        let without_adts = crate::must_ok(
            recognize(Some(clone), called, &ground, false),
            "recognize without ADTs",
        );
        assert_eq!(without_adts.is_none(), matches!(node, PNode::Adt(..)));
        let always = matches!(node, PNode::FnDef(..) | PNode::FnPtr(..));
        let no_copy = crate::must_ok(
            shim.plan(None, &facts, &mut ground, |_, _, _| unreachable!()),
            "plan without Copy",
        );
        assert_eq!(no_copy.bytes, always);
        let yes = crate::must_ok(
            shim.plan(Some(copy), &facts, &mut ground, |_, _, _| Ok(true)),
            "plan with Copy",
        );
        let mut count = 0;
        let no = crate::must_ok(
            shim.plan(Some(copy), &facts, &mut ground, |trait_, ty, table| {
                assert_eq!(trait_, copy);
                count += 1;
                if matches!(node, PNode::Closure { .. }) {
                    assert_eq!(
                        crate::must_ok(table.view().node(ty), "capture type"),
                        if count == 1 { PNode::Bool } else { PNode::Char }
                    );
                    return Ok(ty != ch);
                }
                assert_eq!(ty, me);
                Ok(false)
            }),
            "plan non-Copy receiver",
        );
        assert_eq!(
            count,
            if always {
                0
            } else if matches!(node, PNode::Closure { .. }) {
                2
            } else {
                1
            }
        );
        assert!(yes.bytes);
        assert_eq!(no.bytes, always);
        assert_eq!(yes.key_args == no.key_args, always);
        if matches!(node, PNode::Closure { .. }) {
            let uncaptured = Facts(ClosureFacts { env: empty, ..facts.0 });
            let other = crate::must_ok(
                shim.plan(Some(copy), &uncaptured, &mut ground, |_, _, _| unreachable!()),
                "plan empty closure",
            );
            assert!(other.bytes);
            assert_ne!(other.key_args, yes.key_args);
        }
        if !always {
            let error = shim.plan(Some(copy), &facts, &mut ground, |_, _, _| {
                Err(ResolveError::NotGround { item: clone })
            });
            assert!(
                matches!(error, Err(NoteError::Resolve(ResolveError::NotGround { item })) if item == clone)
            );
        }
    }
}

#[cfg(test)]
#[test]
fn builtin_clone_copy_rule_for_every_portable_node() {
    use blaze_typeck::{ExprId, FloatTy, FnPtrHeader, IntTy, Mutbl, Name, RecordSchema, UintTy};

    let owner = ItemKey(5);
    let args = List { start: 3, len: 2 };
    let ty = PTy(1);
    for node in [PNode::FnDef(owner, args), PNode::FnPtr(args, FnPtrHeader::RUST)] {
        assert_eq!(CopyRule::of(node), Some(CopyRule::Always), "{node:?}");
    }
    for node in [
        PNode::Tuple(args),
        PNode::Record(RecordSchema(7), args),
        PNode::Union(args),
        PNode::Adt(owner, args),
    ] {
        assert_eq!(CopyRule::of(node), Some(CopyRule::Solver), "{node:?}");
    }
    assert_eq!(
        CopyRule::of(PNode::Closure { owner, ordinal: 9, args }),
        Some(CopyRule::Captures { owner, ordinal: 9, args }),
    );

    // Even a Copy scalar uses normal impl selection, outside the language shim.
    for node in [
        PNode::Bool,
        PNode::Char,
        PNode::Int(IntTy::I8),
        PNode::Uint(UintTy::U8),
        PNode::Float(FloatTy::F32),
        PNode::Str,
        PNode::Never,
        PNode::Ref(Mutbl::Not, ty),
        PNode::OutRef(ty),
        PNode::Ptr(Mutbl::Not, ty),
        PNode::Array(ty, PTy(2)),
        PNode::Slice(ty),
        PNode::Pat(ty, args),
        PNode::Future(ExprId(0), ty, ty),
        PNode::Coroutine { owner, ordinal: 9, args },
        PNode::Param(0),
        PNode::Alias { trait_: owner, name: Name(0), args },
        PNode::Opaque(owner, args),
        PNode::Infer,
        PNode::Error,
        PNode::ConstValue { ty, bits: 1 },
        PNode::ConstParam(0),
        PNode::Dynamic(args),
        PNode::ExTrait(owner, args),
        PNode::ExProj { trait_: owner, name: Name(0), args, term: ty },
        PNode::ExAuto(owner),
        PNode::Foreign(owner),
    ] {
        assert_eq!(CopyRule::of(node), None, "{node:?}");
    }
}
