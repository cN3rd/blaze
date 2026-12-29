//! The type check of a project's OWN bodies through front2, for `blaze check`'s TYPES stage
//! (the "Driver and CLI" lane's caller): one [`ProjectWorld`] per command over the resolved
//! names, then one [`ProjectWorld::check`] per body, each giving a [`BodyVerdict`]: the
//! program's diagnostics with item-relative ranges, the world's gaps by their typed reasons,
//! the one refusal that stopped the body (never counted as a pass), and the digest of the read
//! list the check left. Nothing is printed and nothing is cached here: the caller keys and
//! keeps verdicts.
//!
//! "Own" is the program's crate, index 0 of `names` ([`super::Front2::new`]'s convention).

use blaze_ids::id::ItemKey as LibKey;
use blaze_ids::ContentId;
use blaze_scope::body_macros::Prepares;
use hashbrown::HashMap as Map;
use indexmap::IndexMap as OrderMap;
use hashbrown::HashSet as Set;
use std::boxed::Box as CapBox;
use std::string::String;
use std::vec::Vec;
use blaze_scope::resolve::Names;

use super::Front2;
use super::FrontError;
use super::tables::cost::{Cost, Part};
use super::body::{Body, BodyError};
use super::lower_made::{LowerTarget, lower_made};
use super::buckets::Buckets;
use super::check::{CheckFail, Records, BuildOrder, eval_len};
use super::consts::{ConstFail, Consts};
use super::heads::{HeadError, Store, Want};
use super::keys::{MemberKind, checker_of};
use super::project_records::{BodySource, ByChain, ChainError, ChainOf, Listed, index_by_chain, list_bodies};
use super::reads::{Asked, BodyReads, Reach, ReadsError};
use super::source::{self, NamesSource};
use super::spell::Spelling;
use super::types::Why;
use super::world_items::Gap;
use crate::refusal::SourceFile;
use blaze_typeck::{ExprId, PatId};
use blaze_typeck::{ItemKey as Ck, PNode, PTy};

/// A head as the drive's `Signature` record (D114): the unit, its digest, its place.
pub mod head_digest;

/// Every body of the program, each checked once: the listed bodies and, through each body's
/// lowering, the fns declared in it ([`ProjectWorld::each_body`]).
pub mod every_body;

/// How many constants an array length in one body's heads may name before the body is
/// refused ([`Refused::Lengths`]): reach.rs's and the census's `MOST_LENS`.
pub(super) const MOST_LENS: u32 = 1024;

/// One body of the program's own crate: a free fn, `const` or `static` (its initializer), or a
/// fn or `const` member of an impl or a trait (`kind`: [`MemberKind::Fn`] or
/// [`MemberKind::Const`]; a member's key is made from its kind and its name, keys.rs
/// `filed_member`). The Reference, "Constant items" and "Static items": the initializer is an
/// expression of the declared type, checked as a body is ([`ProjectWorld::check`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BodyRef<'n> {
    Free(LibKey),
    Member { container: LibKey, is_trait: bool, kind: MemberKind, name: &'n str },
}

/// Where a body is written: its item's file (an index into the crate's files) and its start
/// in that file, or `None` when a macro wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyAt {
    pub file: u32,
    pub start: u32,
}

/// One diagnostic of a body: its code, what it is about, its range relative to the start of
/// the text the body was lowered from (a free fn's item text, a member's own text).
#[derive(Debug)]
pub struct BodyDiagnostic {
    pub code: &'static str,
    pub text: String,
    pub start: u32,
    pub end: u32,
    /// The other places the text names, as data (item-relative ranges, like `start..end`):
    /// for a future that is not `Send`, where the value it holds is declared and the await it
    /// is held across. The printer turns each into `file:line:col`.
    pub notes: Vec<DiagNote>,
}

/// A place a finding's text names besides its own range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiagNote {
    pub what: NoteKind,
    pub start: u32,
    pub end: u32,
}

/// What a [`DiagNote`]'s place is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// Where a value an async block holds across an await is declared (a binding, a capture,
    /// a temporary's expression).
    HeldValue,
    /// The await a value is held across.
    HeldAcross,
}

/// A finding of a typed lint in a body (blaze-typeck `TypedFinding`, `args-inline` the first):
/// no error of the program's types; its level is the configuration's, at print time (rule 81).
#[derive(Debug)]
pub struct BodyLintFinding {
    /// The lint's name (blaze-lint `Rule::name`'s spelling: `args-inline`).
    pub lint: &'static str,
    /// The whole message, naming the item it is about (rule 19).
    pub text: String,
    /// Item-relative (rule 71).
    pub start: u32,
    pub end: u32,
}

/// A construct of a checked body that the check could not decide (blaze-typeck `Undecided`):
/// no error and no pass, so the command files it as "not checked" (rule 3), never as clean.
#[derive(Debug)]
pub struct BodyUndecided {
    /// Why it is not checked (blaze-typeck `Undecided::says`).
    pub cause: &'static str,
    /// What it is about, naming the item (rule 19).
    pub text: String,
    /// Item-relative (rule 71).
    pub start: u32,
    pub end: u32,
}

/// Why a body was not checked to its end: each a refusal, never a pass.
#[derive(Debug)]
pub enum Refused {
    /// A declaration with no body (`fn f();`, an intrinsic).
    NoBody,
    /// Lowering refused it.
    Lower(BodyError),
    /// Its names could not be spelled.
    Spell(Why),
    /// The head of its container (an impl, a trait) was refused.
    Container(HeadError),
    /// A member's container head files no fn of that name.
    MemberNotFiled,
    /// The member's own head was refused: its checker key; the store's `fn_gaps` row says why.
    MemberHead(blaze_typeck::ItemKey),
    /// An array length in its heads names a constant the evaluator refused.
    Length(ConstFail),
    /// More than [`MOST_LENS`] constants named by lengths.
    Lengths,
    /// The check itself stopped (a malformed body, a bound of the checker, a resolution, a
    /// record the world could not make): `CheckFail` minus its gaps and diagnostics.
    Check(CheckFail),
}

impl Refused {
    /// The refusal's class, for a table or a status line.
    pub fn text(&self) -> &'static str {
        match self {
            Refused::NoBody => "no body",
            Refused::Lower(_) => "lowering refused",
            Refused::Spell(_) => "spelling refused",
            Refused::Container(_) => "container head refused",
            Refused::MemberNotFiled => "member not filed",
            Refused::MemberHead(_) => "member head refused",
            Refused::Length(ConstFail::RequiredBody { .. }) => "a constant required by this body was refused",
            Refused::Length(_) => "array length constant refused",
            Refused::Lengths => "too many array length constants",
            Refused::Check(_) => "check stopped",
        }
    }
}

/// Bytes returned directly by blaze_typeck::checked_record::encode and encode_decided.
pub(crate) type CheckedBytes = std::vec::Vec<u8>;

/// What one body's check gave.
#[derive(Debug)]
pub struct BodyVerdict {
    /// The program's errors, sorted by range.
    pub diagnostics: Vec<BodyDiagnostic>,
    /// Registered typed lints, sorted by range. The CLI resolves each name with
    /// `blaze_lint::Rule::from_name`. These do not affect [`BodyVerdict::is_clean`].
    pub findings: Vec<BodyLintFinding>,
    /// What a check that finished could not decide, sorted by range: each is "not checked" to
    /// whoever prints the verdict ([`BodyUndecided`]).
    pub undecided: Vec<BodyUndecided>,
    /// The questions the world could not answer yet, each typed (the body is then not checked).
    pub gaps: Vec<Gap>,
    /// The one refusal that stopped the body, if any.
    pub refused: Option<Refused>,
    /// The digest of [`BodyVerdict::facts`] (`BodyReads::digest`): `Some` for a check that
    /// finished (clean or with diagnostics: the list is then whole, every fact with its
    /// answer), `None` for one that stopped or never ran, and for a list that was refused.
    pub reads: Option<ContentId>,
    /// The body's read list as facts (front2 reads.rs): what its check asked of the world, each
    /// with the digest of the answer it got, sorted by fact. Every body has one, whatever its
    /// verdict; `reach` says how far the check got. `Err`: a read that names no fact, by name.
    pub facts: Result<BodyReads, ReadsError>,
    /// The body's checked record (blaze-typeck checked_record.rs, D163 R1): the columns a run
    /// reads in place of checking it again, encoded once where the check left them (borrows.rs
    /// `check_borrows_in`). `None` for a verification owner or a check that did not finish or whose columns are not
    /// clean (a diagnostic, a stalled goal, an undecided place: the record keeps none); `Err`
    /// for a clean check the record refused, by name. Whether it is kept is the caller's (after
    /// a clean verdict, borrows included).
    /// Keep the external encoder's exact output buffer through task handoff to avoid a
    /// second allocation and copy of every checked record.
    pub typed: Option<Result<CheckedBytes, blaze_typeck::checked_record::CheckedRecordError>>,
}

impl BodyVerdict {
    /// Clean: no diagnostic, no gap, no refusal.
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty() && self.gaps.is_empty() && self.refused.is_none()
    }
}

/// The front end and its records over one command's names: made once, then one body at a time.
///
/// Its names come from the source `S` (`source::NamesSource`), in the shape of
/// `check::Records`: the names this command solved (`ProjectWorld<'n>`, made by
/// [`ProjectWorld::new`]) or each crate's records (`ProjectWorld<'n, &source::Records>`, made
/// by [`ProjectWorld::from_records`]). Every method is one function over both.
pub struct ProjectWorld<'n, S = &'n Names<'n>> {
    pub front: Front2<'n, S>,
    pub(super) store: Store<'n>,
    buckets: Option<Buckets>,
    consts: Consts<'n>,
    prepared: &'n Prepares,
    /// The command's allocator: the body index ([`ProjectWorld::chains`]) is made in it once.

    /// The bodies by (file, chain), made by the first [`ProjectWorld::chains`].
    by_chain: Option<ByChain<'n>>,
}

impl<'n> ProjectWorld<'n> {
    /// The world over `names` (the program's crate at index 0, its files `user`), its frame
    /// the caller's, alive for the command; `alloc` is `'static` because the head store's
    /// tables are (`Store::new`).
    pub fn new(names: &'n Names<'n>, frame: &'n crate::front2::locals::LocalSources, user: &[SourceFile<'_>]) -> Result<ProjectWorld<'n>, FrontError> {

        let front = Front2::new(names, frame, user)?;
        let mut store = Store::new(front.index.lang("sized"), frame);
        store.pointers = super::receiver::Pointers::find(&front.index, front.resolver);
        let prepared = front.frame.prepares();
        store.prepared = Some(prepared);
        Ok(ProjectWorld { front, store, buckets: None, consts: Consts::new(), prepared, by_chain: None })
    }
}

impl<'n> ProjectWorld<'n, &'n source::Records<'n>> {
    /// The world over each crate's records, nothing solved in this command (the program's
    /// crate at index 0): `Front2::from_records`, which reads only the lang rows of
    /// `lang_crates`. What a record could not answer is in `records.errors()`: read it after
    /// each body, a verdict over a log that is not empty is void.
    pub fn from_records(records: &'n source::Records<'n>, frame: &'n crate::front2::locals::LocalSources, lang_crates: &[usize]) -> Result<ProjectWorld<'n, &'n source::Records<'n>>, FrontError> {

        let front = Front2::from_records(records, frame, lang_crates)?;
        let mut store = Store::new(front.index.lang("sized"), frame);
        store.pointers = super::receiver::Pointers::find(&front.index, front.resolver);
        let prepared = front.frame.prepares();
        store.prepared = Some(prepared);
        Ok(ProjectWorld { front, store, buckets: None, consts: Consts::new(), prepared, by_chain: None })
    }
}

impl<'n, S: BodySource<'n>> ProjectWorld<'n, S> {
    /// The run's sources a body's macro calls expand with (the crate's environment, texts and
    /// proc-macro runner: [`super::body_host::BodySources`]), set once by the command before
    /// any body (over records, or per body task over the view: tables/task.rs `BodyFrame`);
    /// until then every body `env!`, include and proc macro is refused by name.
    pub fn set_body_sources(&mut self, sources: &'n dyn super::body_host::BodySources) {
        self.store.sources = Some(sources);
    }

    /// Attaches a record-backed [`super::locals::BodyScopes`] supplier (D189 `RecordBodyScopes`)
    /// so held bodies resolve block scopes once from persisted `BZHB` + `BZMT` records instead of
    /// re-parsing per body.
    pub(crate) fn set_body_scopes(&mut self, scopes: &'n (dyn super::locals::BodyScopes + 'n)) {
        self.store.locals.read_body_scopes(scopes);
    }

    /// The world over a front end its caller made: front2 tables/task.rs makes one per BODY
    /// over the read-only view (`Tables`), so its key map, head store, impl index, constants
    /// and prepared macros are the task's own and nothing is kept from one body to the next.
    pub fn over(front: Front2<'n, S>) -> ProjectWorld<'n, S> {
        Self::over_with(front, None)
    }

    /// As [`ProjectWorld::over`], sharing a caller-owned `prepared` macro table across a stretch
    /// of bodies so each body leaves 0 bytes in `front.frame` for `Prepares` and macro definitions
    /// are compiled once per stretch instead of leaked per body. When `prepared` is `None`,
    /// allocates a fresh `Prepares` in `front.frame`.
    pub(crate) fn over_with(front: Front2<'n, S>, prepared: Option<&'n Prepares>) -> ProjectWorld<'n, S> {
        Self::over_with_pointers(front, prepared, None)
    }

    /// As [`ProjectWorld::over_with`], reusing pre-resolved [`super::receiver::Pointers`] across
    /// bodies in a stretch so `Box`/`Rc`/`Arc`/`Pin` are not resolved from scratch per body.
    pub(crate) fn over_with_pointers(
        front: Front2<'n, S>,
        prepared: Option<&'n Prepares>,
        pointers: Option<super::receiver::Pointers>,
    ) -> ProjectWorld<'n, S> {

        let mut store = Store::new(front.index.lang("sized"), front.frame);
        store.pointers = pointers.unwrap_or_else(|| super::receiver::Pointers::find(&front.index, front.resolver));
        let prepared = match prepared.or(store.prepared) {
            Some(prepared) => prepared,
            None => front.frame.prepares(),
        };
        store.prepared = Some(prepared);
        ProjectWorld { front, store, buckets: None, consts: Consts::new(), prepared, by_chain: None }
    }

    /// As [`ProjectWorld::over_with_pointers`], reusing an already-populated stretch [`Store`]
    /// (whose persistent head tables live in `HEADS_STRETCH_FRAME` and whose per-body scratch
    /// fields have been rebound to `work` via `Store::begin_body_reuse`), and optionally a
    /// stretch-reused [`Buckets`] wrapping a `HEADS_STRETCH_FRAME`-backed [`super::buckets::BucketIndex`].
    pub(super) fn over_with_store(
        front: Front2<'n, S>,
        mut store: Store<'n>,
        buckets: Option<Buckets>,
        prepared: Option<&'n Prepares>,
    ) -> ProjectWorld<'n, S> {

        let prepared = match prepared.or(store.prepared) {
            Some(prepared) => prepared,
            None => front.frame.prepares(),
        };
        store.prepared = Some(prepared);
        ProjectWorld { front, store, buckets, consts: Consts::new(), prepared, by_chain: None }
    }

    /// Consumes this per-body world, dropping its per-body `Buckets` answer tables and `Consts`,
    /// and returning its reusable [`Store`], [`super::keys::Keys`], and underlying
    /// [`super::buckets::BucketIndex`] (when buckets were initialized).
    pub(super) fn into_store_and_keys(self) -> (Store<'n>, super::keys::Keys, Option<super::buckets::BucketIndex>) {
        let bucket_index = self.buckets.map(Buckets::into_index);
        (self.store, self.front.keys, bucket_index)
    }

    /// The meter the checks file their parts in (front2 tables/cost.rs): a measurement only.
    pub fn set_cost(&mut self, cost: Option<&'n super::tables::cost::Cost<'n>>) {
        self.store.cost = cost;
    }

    /// The request's table of shared trait goals (front2 tables/goals.rs): every body checked
    /// over this world looks its root goals up there and puts what it solved.
    pub(crate) fn set_goal_share(&mut self, goals: Option<&'n dyn blaze_solve::share::GoalShare>) {
        self.store.goals = goals;
    }

    /// The shared goals the last body's check took, in order (blaze-solve `GoalHit`).
    pub(crate) fn goal_hits(&self) -> &[blaze_solve::share::GoalHit] {
        &self.store.goal_hits
    }

    /// How the head store meets a trait's members' needs (heads.rs `NeedsMet`).
    pub(crate) fn set_needs(&mut self, needs: super::heads::NeedsMet) {
        self.store.needs = needs;
    }

    /// How the store's world meets a head it lacks (front2 asks.rs, D161 step 3's seam): under
    /// `Once` the store's board is made now, from the store's per-body work allocator.
    pub(crate) fn set_asks(&mut self, met: super::asks::AsksMet) -> Result<(), blaze_core::claim_table::ClaimError> {
        self.store.asks = super::asks::Asks::of(met)?;
        Ok(())
    }

    /// The frozen heads the store files every head from (front2 tables/seeds.rs): it lowers none.
    pub(crate) fn set_seeds(&mut self, seeds: Option<super::tables::seeds::Heads<'n>>) {
        self.store.seeds = seeds;
    }

    /// Capture the definitions the task evaluates, including its local bodies and callees.
    pub(crate) fn record_const_texts(&mut self) {
        use super::tables::recorder::{Recorder, RecorderOpts};
        self.store.maps.const_text_reads = Some(Recorder::new(RecorderOpts {  }));
    }

    /// The text reads for this body task. The engine places these on the defining files.
    pub(crate) fn take_const_texts(&mut self) -> Result<Vec<super::tables::recorder::TableRead>, super::tables::recorder::ReadsFull> {
        // Without a recorder no reads can be certified. Report zero capacity to refuse the task.
        let reads = self.store.maps.const_text_reads.take()
            .ok_or(super::tables::recorder::ReadsFull { most: 0 })?;
        reads.distinct().map(|(keys, _)| keys)
    }

    /// Each head the store holds (a fn's, an ADT's, an impl's, a trait's, a constructor's), by
    /// checker key, in the store's order (callers sort): what a body's own store made for it.
    pub(crate) fn each_held_head(&self, f: &mut dyn FnMut(u128)) {
        let s = &self.store;
        s.fns.keys().chain(s.adts.keys()).chain(s.impls.keys()).chain(s.trait_defs.loaded_keys()).chain(s.ctors.keys()).for_each(|k| f(k.0));
    }

    /// Each library item directly referenced by the own-crate items in `own` (their supertraits,
    /// type aliases, ADT fields, impl headers, and fn/member signatures), plus any sysroot type
    /// or trait alias expanded while building those heads. Unlike [`Self::each_held_head`], this
    /// excludes compiler-synthesized lang-item supertraits (e.g. `MetaSized`/`PointeeSized`
    /// implied by `Sized`) unless an item in `own` names them directly.
    pub fn each_own_referenced_lib_item(
        &self,
        own: &[LibKey],
        f: &mut dyn FnMut(LibKey),
    ) {
        let s = &self.store;
        let view = s.tys.view();
        let mut work = Vec::new();
        let emit_ck = |ck: Ck, out: &mut dyn FnMut(LibKey)| {
            if let Some(super::keys::Origin::Item(lib)) = self.front.keys.origin(ck) {
                out(*lib);
            }
        };
        let push_list = |list: blaze_typeck::List, work: &mut Vec<PTy>| {
            if let Ok(items) = view.list(list) {
                for &t in items {
                    work.push(t);
                }
            }
        };
        let push_fn = |ck: Ck, work: &mut Vec<PTy>| {
            if let Some(sig) = s.fns.get(&ck) {
                for &t in sig.inputs.iter() {
                    work.push(t);
                }
                { work.push(sig.output); }
            }
        };

        for &lib in own {
            let ck = checker_of(lib);
            if let Some(supers) = s.maps.supers.get(&lib) {
                for &(sup_lib, args) in supers.iter() {
                    f(sup_lib);
                    push_list(args, &mut work);
                }
            }
            if let Some(Some((_, ty))) = s.maps.aliases.get(&lib).copied() {
                work.push(ty);
            }
            if let Some(adt) = s.adts.get(&ck) {
                for field in adt.fields.iter() {
                    work.push(field.ty);
                }
            }
            if let Some(imp) = s.impls.get(&ck) {
                if let Some(tr) = imp.trait_ {
                    emit_ck(tr, f);
                }
                { work.push(imp.self_ty); }
                push_list(imp.trait_args.list(), &mut work);
                for &(_, mk) in imp.fns.iter() {
                    push_fn(mk, &mut work);
                }
            }
            if let Some(tr) = s.maps.traits.get(&lib) {
                for &(_, mk) in tr.fns.iter() {
                    push_fn(mk, &mut work);
                }
            }
            push_fn(ck, &mut work);
        }

        // Include any expanded type/trait aliases (aliases expand away into their target `PTy`).
        for &alias_lib in s.maps.aliases.keys().chain(s.maps.trait_aliases.keys()) {
            f(alias_lib);
        }

        // Bounded iterative walk over collected `PTy` nodes (Rule 18).
        let mut steps = 0usize;
        while let Some(ty) = work.pop() {
            steps += 1;
            if steps > 4096 {
                break;
            }
            let Ok(node) = view.node(ty) else { continue };
            match node {
                PNode::Adt(ck, args)
                | PNode::FnDef(ck, args)
                | PNode::Opaque(ck, args)
                | PNode::ExTrait(ck, args)
                | PNode::Alias { trait_: ck, args, .. } => {
                    emit_ck(ck, f);
                    push_list(args, &mut work);
                }
                PNode::ExProj { trait_: ck, args, term, .. } => {
                    emit_ck(ck, f);
                    push_list(args, &mut work);
                    work.push(term);
                }
                PNode::ExAuto(ck) | PNode::Foreign(ck) => emit_ck(ck, f),
                PNode::Tuple(l)
                | PNode::Record(_, l)
                | PNode::Union(l)
                | PNode::FnPtr(l, _)
                | PNode::Dynamic(l)
                | PNode::Closure { args: l, .. }
                | PNode::Coroutine { args: l, .. } => push_list(l, &mut work),
                PNode::Ref(_, t) | PNode::OutRef(t) | PNode::Ptr(_, t) | PNode::Slice(t) | PNode::ConstValue { ty: t, .. } => {
                    work.push(t);
                }
                PNode::Array(a, b) | PNode::Future(_, a, b) => {
                    work.push(a);
                    work.push(b);
                }
                PNode::Pat(t, l) => {
                    work.push(t);
                    push_list(l, &mut work);
                }
                PNode::Bool
                | PNode::Char
                | PNode::Int(_)
                | PNode::Uint(_)
                | PNode::Float(_)
                | PNode::Str
                | PNode::Never
                | PNode::Param(_)
                | PNode::Infer
                | PNode::Error
                | PNode::ConstParam(_) => {}
            }
        }
    }

    /// Why the store's last seed failed, taken.
    pub(crate) fn take_seed_error(&mut self) -> Option<super::tables::seeds::SeedError> {
        self.store.seed_error.take()
    }

    /// Every body of the program's own crate, in key order (free fns, then each container's
    /// fn members), each with where it is written.
    pub fn bodies<'a>(&self) -> Vec<(BodyRef<'n>, Option<BodyAt>)> {
        let listed = list_bodies(self.front.names);
        let mut out = { Vec::with_capacity(listed.len()) };
        for l in listed.iter() {
            out.push((l.body, l.at));
        }
        out
    }

    /// [`ProjectWorld::bodies`] with each body's entry in its file's outline.
    pub fn listed<'a>(&self) -> Vec<Listed<'n>> {
        list_bodies(self.front.names)
    }

    /// [`ProjectWorld::listed`] holding what `listing` names (project_records.rs `Listing`):
    /// with `FnsAndInitializers`, each `const` and `static` initializer too.
    pub fn listed_with<'a>(&self, listing: super::project_records::Listing) -> Vec<Listed<'n>> {
        super::project_records::list_with(self.front.names, listing)
    }

    /// The program's own bodies by (file, item chain), made on the first call in the world's
    /// allocator and kept: each file that holds a body is outlined at most once per world.
    pub fn chains(&mut self) -> Result<&ByChain<'n>, ChainError<'n>> {
        let index = match self.by_chain.take() {
            Some(index) => index,
            None => self.index_with(&blaze_zir::item_chain)?,
        };
        Ok(self.by_chain.insert(index))
    }

    /// The unique body the command names by its file (the file's index in the program's own crate:
    /// an `At::File`'s, the items record's file row) and the chain of its outline entry
    /// (`blaze_zir::item_chain(&outline, item, text)`): one binary search in
    /// [`ProjectWorld::chains`]. `Ok(None)`: no body of that file has that chain.
    /// `Err(ChainError::Ambiguous { .. })`: multiple module mounts share that `(file, chain)`.
    pub fn body_by_chain(&mut self, file: u32, chain: ContentId) -> Result<Option<BodyRef<'n>>, ChainError<'n>> {
        self.chains()?.get(file, chain)
    }

    /// The body's checker key, including a member's filed key rather than its container's.
    /// A member returns `None` until its container has filed that member; this does no work.
    pub fn body_key(&self, body: BodyRef<'n>) -> Option<blaze_typeck::ItemKey> {
        match body {
            BodyRef::Free(lib) => Some(checker_of(lib)),
            BodyRef::Member { container, kind, name, .. } => self.front.keys.filed_member(checker_of(container), kind, name),
        }
    }

    /// The body index made with `chain` as the chain function, not kept: the seam
    /// [`ProjectWorld::chains`] fills with `blaze_zir::item_chain`, and a test with a
    /// planted bug.
    pub fn index_with(&self, chain: ChainOf<'_>) -> Result<ByChain<'n>, ChainError<'n>> {
        let listed = list_bodies(self.front.names);
        index_by_chain(self.front.names, &listed, chain)
    }

    /// Replays `Question::Attrs(item)` against this world's stored heads through
    /// `blaze_typeck::replay` so the digest matches `Reads::attrs` identically.
    pub fn attrs_holds(&self, item: blaze_typeck::ItemKey, answer: u64) -> bool {
        let mut kept = blaze_typeck::ReadList { rows: Default::default() };
        kept.rows.push((blaze_typeck::Question::Attrs(item), answer));
        matches!(self.replay_head_reads(item, &kept), Ok(blaze_typeck::Replay::Holds))
    }

    /// Path-independent questions can be replayed in the recorded owner's
    /// module without lowering its body. A queried trait need not own a body.
    pub(super) fn replay_head_reads(
        &self, item: blaze_typeck::ItemKey, kept: &blaze_typeck::ReadList
    ) -> Result<blaze_typeck::Replay, blaze_typeck::ResolveError> {
        let empty_tys = blaze_typeck::PortableTys::new();
        let view = blaze_typeck::BodyView {
            owner: item,
            edition: blaze_typeck::Edition::E2024,
            params: &[],
            root: blaze_typeck::ExprId(0),
            exprs: &[],
            expr_ranges: &[],
            pats: &[],
            pat_ranges: &[],
            stmts: &[],
            expr_lists: &[],
            pat_lists: &[],
            stmt_lists: &[],
            arms: &[],
            field_inits: &[],
            field_pats: &[],
            paths: &[],
            segments: &[],
            segment_ranges: &[],
            types: empty_tys.view(),
            type_lists: &[],
            type_list_ranges: &[],
            method_name_ranges: &[],
            opt_types: &[],
            fmt_uses: &[],
            coroutine: None,
            super_lets: &[],
            fn_mode: blaze_zir::FnMode::Exec,
            source_exprs: &[],
            source_pats: &[],
            ghost_lets: &[],
            ghost_blocks: &[],
            proof_blocks: &[],
            decreases: &[],
            recommends: &[],
            asm_pieces: &[],
            asm_operands: &[],
            asm_clobbers: &[],
            asm_text: "",
            call_arg_ints: &[],
            legacy_args: &[],
            unsafe_blocks: &[],
            synthetic_matches: &[],
            expr_editions: &[],
            pat_editions: &[],
            record_expr_schemas: &[],
            closure_param_regions: &[],
            loop_marks: &[],
            for_indices_loops: &[],
            mut_method_bases: &[],
            requires: &[],
            ensures: &[],
            ensures_ret: None,
            region_stmts: &[],
            with_stmts: &[],
            with_blocks: &[],
            pat_regions: &[],
            expr_regions: &[],
        };
        let asked = core::cell::RefCell::new(std::vec::Vec::new());
        let asked_gaps = core::cell::RefCell::new(std::vec::Vec::new());
        super::world_items::ctor_world(
            self.front.names,
            &self.front.keys,
            &self.front.index,
            &self.store,
            self.buckets.as_ref(),
            item,
            &asked,
            &asked_gaps,
            |world| blaze_typeck::replay(world, &view, kept),
        )?.map_err(blaze_typeck::ResolveError::Check)
    }

    /// Checks one body: lowered, its heads made (an array length's constant evaluated as met),
    /// then checked over the command's records.
    ///
    /// It takes the production path for an auto-trait goal of an async block's future that
    /// fails only on the check's superset interior (`Stalls::Decide`, as `check_borrows`, which
    /// `blaze check` runs: tables/task.rs): the goal is stalled, each block's witness lowered and
    /// the goal decided on the exact interior (borrows.rs `witness_and_decide`). A harness on
    /// another path than the command's is how "works in a harness" and "the command does it"
    /// came apart before.
    pub fn check<'a>(&mut self, body: BodyRef<'n>) -> BodyVerdict {
        let mut reads = Vec::new();
        let mut decision: Option<super::stalled_goals::Decision> = None;
        let mut verdict = self.check_then(body, super::stalled_goals::Stalls::Decide, |r, lowered, done| {
            decision = Some(super::borrows::witness_and_decide(r, lowered, done, &mut reads));
        });
        // What the witness lowering and the decision read, in the body's read list (rule 21).
        super::borrow_reads::file_borrow_reads(&mut verdict, &reads);
        if let Some(decision) = decision {
            decision.file(&mut verdict);
        }
        verdict
    }

    /// [`ProjectWorld::check`], then `then` over the records, the lowered body and its
    /// `Checked` record when the check finished (front2/borrows.rs `check_borrows`: the move
    /// and borrow check takes both, so nothing is lowered or type checked twice).
    ///
    /// `stalls`: what the check does with an auto-trait goal of an async block's future that
    /// fails only on its superset interior (front2 stalled_goals.rs): `Decide` only for a `then`
    /// that decides every stalled row (`check_borrows`).
    pub(super) fn check_then<'a, F>(&mut self, body: BodyRef<'n>, stalls: super::stalled_goals::Stalls, then: F) -> BodyVerdict
    where
        F: FnOnce(&mut Records<'_, 'n, S>, &Body<'n>, &blaze_typeck::Checked<'static>),
    {
        // One body's shared-goal hits at a time: a task that checks several bodies (a body and
        // its local fns, tables/task.rs) sums them itself; an early return below must not
        // leave the body before's to be counted again.
        self.store.goal_hits.clear();
        let mut verdict = BodyVerdict {
            diagnostics: Vec::new(),
            findings: Vec::new(),
            undecided: Vec::new(),
            gaps: Vec::new(),
            refused: None,
            reads: None,
            facts: Ok(BodyReads::not_checked()),
            typed: None,
        };
        let prepared = self.prepared;
        let mut r = Records {
            names: self.front.names,
            keys: &mut self.front.keys,
            index: &self.front.index,
            store: &mut self.store,
            buckets: &mut self.buckets,
            order: BuildOrder::AsAsked,
            consts: Some((&mut self.consts, prepared)),
        };
        let cost = r.store.cost;
        let lowering = Cost::enter(cost, Part::Lower);
        // Boxed, lowered in a frame of its own: this frame stays on the stack under the whole
        // check (blaze-int notes t29 overflow-bt4.txt: 27,728 bytes).
        let mut lowered = match lower_boxed(&mut r, prepared, body) {
            Ok(b) => b,
            // A required anonymous body's check can stop on a world gap. That is an
            // unanswered input to this body, not a refusal of the constant itself. Keep the
            // typed gap at the outer body's boundary so the caller can make the same progress
            // decision it would have made if the gap had been reached directly.
            Err(Refused::Length(super::consts::ConstFail::RequiredBody {
                cause: super::consts::RequiredBodyCause::Check(CheckFail::Gap { gaps, .. }),
                ..
            })) => {
                verdict.gaps.extend(gaps);
                return verdict;
            }
            // A macro's own error at a call (`include_str!` of a missing file, `compile_error!`,
            // an unset `env!`: body.rs `call_error`): the program's error there, as rustc
            // reports it, never a refusal. rustc gives these errors no code. `reads` stays
            // `None`: the check did not run, so no certificate stands on it.
            Err(Refused::Lower(BodyError::Calls { errors, .. })) => {
                for e in errors.iter() {
                    {
                        let mut text = String::new();
                        text.push_str("the call of `");
                        text.push_str(&e.path);
                        text.push_str("!`: ");
                        text.push_str(&e.why);
                        verdict.diagnostics.push(BodyDiagnostic { code: "", text, start: e.at.start, end: e.at.end, notes: Vec::new() });
                    }
                }
                verdict.diagnostics.sort_by_key(|d| (d.start, d.end, d.code));
                return verdict;
            }
            // A body whose lowering found only errors of the program's TEXT (blaze-zir
            // `DiagKind`: a syntax error, `break` outside a loop, ..): the program's errors
            // there, never a refusal ([`lowering_errors`]). A lowering with any other finding
            // (a construct not lowered yet, a macro call not taken, the fn cfg'd out) stays a
            // refusal. As above, `reads` stays `None`.
            Err(Refused::Lower(BodyError::Lowered { findings, .. })) if findings.iter().all(|f| matches!(
                f, super::body::BodyFinding::Diag { .. }
            )) => {
                lowering_errors(&findings, &mut verdict);
                return verdict;
            }
            Err(why) => {
                verdict.refused = Some(why);
                return verdict;
            }
        };
        drop(lowering);
        if !lowered.typeck.inline_fors.is_empty() {
            if let Err(err) = super::inline_for::expand_concrete_body(&mut r, prepared, &mut lowered) {
                match err {
                    CheckFail::Diags { owner, diags, filed } => {
                        check_diagnostics(&r, &lowered, owner, &diags, &filed, &mut verdict);
                    }
                    CheckFail::Gap { gaps, .. } => {
                        for g in gaps {
                            verdict.gaps.push(g);
                        }
                    }
                    CheckFail::InlineFor { at, why, .. } => {
                        verdict.diagnostics.push(BodyDiagnostic {
                            code: "E0277",
                            text: String::from(why),
                            start: at.start,
                            end: at.end,
                            notes: Vec::new(),
                        });
                    }
                    other => verdict.refused = Some(Refused::Check(other)),
                }
                verdict.diagnostics.sort_by_key(|d| (d.start, d.end, d.code));
                return verdict;
            }
        }
        let spell = match Spelling::of_body(&lowered) {
            Ok(s) => s,
            Err(why) => {
                verdict.refused = Some(Refused::Spell(why));
                return verdict;
            }
        };
        // The read list as facts (front2 reads.rs), for every outcome: the list of the run
        // that finished, or the questions of the last round of a check that stopped.
        let module = checker_of(lowered.module);
        // Its paths and segments only (the check below makes records into `r.store.tys`, so
        // no view of it is held here); a type read through this view is refused, never wrong.
        let written = lowered.typeck.view(blaze_typeck::PTys::EMPTY);
        let mut asked = Asked::new();
        let rounds = Cost::enter(cost, Part::Rounds);
        let checked = {
            let scope = lowered.scope(&spell);
            super::body_reads::check_body_filed_with_report(&mut r, &*lowered, &scope, None, Some(&mut asked), stalls)
        };
        drop(rounds);
        let _reads = Cost::enter(cost, Part::Reads);
        // The buckets as the check left them: what each impl question read, per crate, kept to
        // the crates the body sees (its check world's, `Reveal::InBody`: buckets.rs `Seen`).
        let seen = super::buckets::Seen::of_checked_body(r.names, lowered.module).map_err(ReadsError::Unseen);
        let buckets = r.buckets.as_ref();
        let whole = |list: &blaze_typeck::ReadList| -> Result<BodyReads, ReadsError> {
            let buckets = match buckets {
                Some(b) => Some((b, seen?)),
                None => None,
            };
            let rows = super::reads::facts_with_buckets(list.questions(), Some(list.rows.column::<1>()), module, written.paths, written.segments, buckets)?;
            Ok(BodyReads { rows, reach: Reach::Whole })
        };
        verdict.facts = match (&checked, &asked.finished) {
            (Ok((_, filed, _)), _) => whole(&filed.reads),
            (Err(_), Some(list)) => whole(list),
            (Err(_), None) => match buckets {
                Some(b) => seen.and_then(|seen| super::reads::facts_with_buckets(&asked.questions, None, module, written.paths, written.segments, Some((b, seen)))),
                None => super::reads::facts_with_buckets(&asked.questions, None, module, written.paths, written.segments, None),
            }
            .map(|rows| BodyReads { rows, reach: Reach::Asked }),
        };
        if let Ok(list) = &verdict.facts {
            if list.reach == Reach::Whole && matches!(checked, Ok(_) | Err(CheckFail::Diags { .. })) {
                verdict.reads = Some(list.digest());
            }
        }
        match checked {
            Ok((mut done, _, report)) => {
                for d in done.diags.iter() {
                    let about = super::check::diag_about(&r, &spell, done.types.view(), &written, d, &done.why);
                    verdict.diagnostics.push(BodyDiagnostic {
                        code: d.code.code(),
                        text: str::to_owned(&about),
                        start: d.at.start,
                        end: d.at.end,
                        notes: Vec::new(),
                    });
                }
                // Release the spelling table's borrowed text before publishing mutates the body.
                drop(spell);
                for f in done.findings.iter() {
                    verdict.findings.push(lint_finding(&r, f));
                }
                for u in done.undecided.iter() {
                    let at = u.at();
                    let text = match *u {
                        blaze_typeck::Undecided::TargetFeatureCall { callee, .. } => {
                            std::fmt::format(format_args!("the call of `{}` is not checked for `unsafe`", super::check::item_shown(&r, callee)))
                        }
                    };
                    verdict.undecided.push(BodyUndecided { cause: u.says(), text, start: at.start, end: at.end });
                }
                if done.diags.is_empty() {
                    // Keep the full type verdict and reads above. Runtime effects,
                    // borrows and the executable cache must see the same dense IDs.
                    match super::borrows::CallArguments::from_report(report, &lowered) {
                        Ok(plans) => lowered.call_plans = plans,
                        Err(error) => {
                            verdict.refused = Some(Refused::Check(error));
                            return verdict;
                        }
                    }
                    match super::program::publish_exec(&mut lowered, &mut done) {
                        Ok(true) => {}
                        Ok(false) => {}
                        Err(error) => {
                            verdict.refused = Some(Refused::Check(error));
                            return verdict;
                        }
                    }
                }
                then(&mut r, &*lowered, &done);
            }
            Err(CheckFail::Diags { owner, diags, filed }) => {
                check_diagnostics(&r, &lowered, owner, &diags, &filed, &mut verdict);
            }
            Err(CheckFail::Gap { gaps, .. }) => {
                for g in gaps {
                    verdict.gaps.push(g);
                }
            }
            Err(other) => verdict.refused = Some(Refused::Check(other)),
        }
        verdict.diagnostics.sort_by_key(|d| (d.start, d.end, d.code));
        verdict
    }

    /// Rebuilds the lowering and the store facts a clean checked record's consumers need,
    /// without running the root body's type check. The caller has verified the record's
    /// identity and type-read certificate against this world's inputs.
    pub(super) fn check_from_checked_then<'a, F>(&mut self, body: BodyRef<'n>, checked: &blaze_typeck::Checked<'_>, then: F) -> Option<BodyVerdict>
    where
        F: FnOnce(&mut Records<'_, 'n, S>, &Body<'n>, &blaze_typeck::Checked<'_>),
    {
        self.store.goal_hits.clear();
        // Use the canonical encoder's cleanliness gate, including `why`, stalled goals and
        // undecided safety checks. A saved type record alone is no proof of safety effects.
        let typed = blaze_typeck::checked_record::encode(checked).ok()?;
        let prepared = self.prepared;
        let mut r = Records {
            names: self.front.names,
            keys: &mut self.front.keys,
            index: &self.front.index,
            store: &mut self.store,
            buckets: &mut self.buckets,
            order: BuildOrder::AsAsked,
            consts: Some((&mut self.consts, prepared)),
        };
        let lowering = Cost::enter(r.store.cost, Part::Lower);
        // Lower through the ordinary path: it files owner/container head regions, local
        // items and record defaults even when the root type check is reused.
        let mut lowered = lower_boxed(&mut r, prepared, body).ok()?;
        drop(lowering);
        // These forms are rewritten by type checking. Their saved expression/type indices
        // do not describe the original lowering, even if its table lengths happen to match.
        if !lowered.typeck.inline_fors.is_empty()
            || !lowered.typeck.const_gaps.is_empty()
            || !lowered.type_misses.is_empty()
            || r.store.type_misses.contains_key(&lowered.owner)
            || !blaze_typeck::project_owned_body(&mut lowered.typeck)
            || checked.expr_ty.len() != lowered.typeck.exprs.len()
            || checked.pat_ty.len() != lowered.typeck.pats.len()
            || checked.local_ty.len() != lowered.typeck.pats.len()
        {
            return None;
        }
        let view = lowered.lowered.view();
        let Ok(spell) = Spelling::of(&view) else { return None };
        // Canonical records omit `inferred_output`. A fresh store with a return-type hole
        // must check the body to fill it; a live Checked can still supply the missing fact.
        if let Some(output) = checked.inferred_output {
            r.store.file_inferred_output(lowered.owner, checked.types.view(), output)?;
        } else if r.store.has_unresolved_inferred_output(lowered.owner) {
            return None;
        }
        // Type checking normally materializes callee heads. The effect driver's early
        // exit inspects their parameter bounds, so an absent head must never look unmarked.
        // Borrow checking (`gather_callees_and_seeds`) also reads the heads and regions of
        // `PNode::FnDef(key, _)` value items (e.g. `unwrap_or_else(PoisonError::into_inner)`)
        // and callable `Def::Static`/`Def::Const` items; a member key whose container has not
        // been materialized in this fresh world has no `r.keys.origin(key)` entry yet, so fall
        // back to a full check whenever any such item head cannot be ensured.
        let mut ensure_or_bail = |key: blaze_typeck::ItemKey| -> bool {
            if !r.store.fns.contains_key(&key) && !r.store.ctors.contains_key(&key) {
                if r.keys.library_in(r.names, key).is_none_or(|lib| r.store.ensure(r.names, r.keys, super::heads::Want::Head(lib)).is_err()) {
                    return false;
                }
                if !r.store.fns.contains_key(&key) && !r.store.ctors.contains_key(&key) {
                    return false;
                }
            }
            true
        };
        for &callee in checked.callees.column::<1>() {
            if !ensure_or_bail(callee) {
                return None;
            }
        }
        let mut has_value_callable = false;
        for node in checked.types.view().nodes() {
            if let blaze_typeck::PNode::FnDef(key, _) = *node {
                if !ensure_or_bail(key) {
                    return None;
                }
            } else if matches!(*node, blaze_typeck::PNode::FnPtr(..) | blaze_typeck::PNode::Dynamic(_)) {
                has_value_callable = true;
            }
        }
        if has_value_callable {
            for &def in checked.expr_defs.column::<1>() {
                if let blaze_typeck::Def::Static(key, _) | blaze_typeck::Def::Const(key) = def {
                    if !ensure_or_bail(key) {
                        return None;
                    }
                }
            }
        }
        // Match check_body_filed_as's post-check filing, so subsequent bodies see this
        // owner's opaque definitions, coroutine interiors and foreign closure signatures.
        super::opaque_auto::file(&mut r, &lowered, checked).ok()?;
        let mut verdict = BodyVerdict {
            diagnostics: Vec::new(),
            findings: Vec::new(),
            undecided: Vec::new(),
            gaps: Vec::new(),
            refused: None,
            reads: None,
            // The canonical record omits the type check's reads. The borrow reads will be
            // filed here, but cannot certify the body alone: the caller keeps its type facts.
            facts: Ok(BodyReads::not_checked()),
            typed: Some(Ok(typed)),
        };
        for finding in checked.findings.iter() {
            verdict.findings.push(lint_finding(&r, finding));
        }
        then(&mut r, &lowered, checked);
        verdict.diagnostics.sort_by_key(|d| (d.start, d.end, d.code));
        Some(verdict)
    }
}

/// A bodyless method's defaults can fail while checking another item. Its
/// ranges belong to the declaration. Anchor the verdict at the caller's
/// start and keep the declaration and expansion location in the message.
fn check_diagnostics<'a, 'n, S: NamesSource<'n>>(
    r: &Records<'_, 'n, S>, body: &Body<'_>, owner: Ck,
    diags: &[(blaze_typeck::DiagCode, blaze_typeck::Range, std::boxed::Box<str>)],
    filed: &[super::expansion_origin::Filed], verdict: &mut BodyVerdict,
) {
    let declaration = (owner != body.owner).then(|| super::check::item_shown(r, owner));
    let file_start = declaration.as_ref().and_then(|_| {
        let head = r.store.fns.get(&owner)?;
        let place = r.names.place_of(head.lib)?;
        let (blaze_scope::resolve::At::File(file), start) = r.names.item_start(head.lib)? else { return None };
        let offset = if head.container.is_some() {
            every_body::offset_in(r.names.text_of(head.lib)?.text, head.text)?
        } else {
            0
        };
        Some((r.names.file_shown(place.krate, file)?, start.checked_add(offset)?))
    });
    for (i, (code, at, about)) in diags.iter().enumerate() {
        let (start, end, mut text) = match &declaration {
            None => (at.start, at.end, str::to_owned(about)),
            Some(name) => {
                let text = match file_start {
                    Some((path, base)) => std::fmt::format(format_args!(
                        "{about}\n  declared in `{name}` at {path} bytes {}..{}",
                        u64::from(base) + u64::from(at.start), u64::from(base) + u64::from(at.end),
                    )),
                    None => std::fmt::format(format_args!(
                        "{about}\n  declared in `{name}` at item bytes {}..{}", at.start, at.end,
                    )),
                };
                (0, 0, text)
            }
        };
        if let Some(place) = filed.get(i).filter(|p| !matches!(p, super::expansion_origin::Filed::Own)) {
            std::fmt::write(&mut text, format_args!("\n  {place}")).expect("formatting into a String");
        }
        verdict.diagnostics.push(BodyDiagnostic {
            code: code.code(), text, start, end, notes: Vec::new(),
        });
    }
}

/// A typed lint's finding with its words, each item named by its path (rule 19).
fn lint_finding<'a, 'n, S: NamesSource<'n>>(r: &Records<'_, 'n, S>, f: &blaze_typeck::TypedFinding) -> BodyLintFinding {
    let at = f.at();
    let mut text = String::new();
    let show_item = |text: &mut String, k: blaze_typeck::ItemKey| {
        let shown = super::item_shown::ItemShown::of_in(r.names, &*r.keys, r.store, k);
        text.push_str("`");
        match shown.path() {
            Some(path) => text.push_str(path),
            None => text.push_str(&shown.boxed()),
        }
        text.push_str("`");
    };
    match *f {
        blaze_typeck::TypedFinding::WildcardEnumMatch { enum_adt, .. } => {
            text.push_str("name the variants of ");
            show_item(&mut text, enum_adt);
            text.push_str(" explicitly so adding a variant requires updating this match");
        }
        blaze_typeck::TypedFinding::ArgsInline { misuse, adt, .. } => {
            show_item(&mut text, adt);
            text.push_str(" is an options struct (`#[blaze::args]`), a call's named arguments and nothing else: it ");
            text.push_str(misuse.says());
        }
        // rustc's words for `unsafe_op_in_unsafe_fn` (edition 2024).
        blaze_typeck::TypedFinding::UnsafeOpInUnsafeFn { op, .. } => {
            text.push_str(&super::check::unsafe_op_shown(r, op));
            text.push_str(" is unsafe and requires unsafe block (the body of an `unsafe fn` is no unsafe block in edition 2024)");
        }
        blaze_typeck::TypedFinding::Cost { violation, declared, actual, declared_sync, actual_sync, loop_depth, callee, .. } => {
            use core::fmt::Write as _;
            use blaze_typeck::CostViolation as V;
            match violation {
                V::MalformedContract => {
                    text.push_str(
                        "malformed or duplicate `#[blaze::cost(..)]` contract: expected a complexity class \
                         (`O(1)`, `amortized O(1)`, `O(log n)`, `O(n)`, `O(n log n)`, `O(n^2)`), optional \
                         `space = <class>`, optional sync mark (`lock_free` | `atomic` | `locks`), and optional \
                         `trusted = \"<reason>\"`",
                    );
                }
                V::MalformedLoopMark => {
                    text.push_str(
                        "malformed or duplicate `#[blaze::cost(..)]` loop mark: expected `bounded`, `amortized`, \
                         or `reset` (each optionally with `= \"<reason>\"`)",
                    );
                }
                V::LoopExceedsBudget => {
                    let _ = write!(
                        text,
                        "loop at depth {loop_depth} has time cost {}, exceeding declared `#[blaze::cost({})]`; \
                         mark the loop `#[blaze::cost(bounded)]` or `#[blaze::cost(amortized)]`, or widen the contract",
                        actual.name(),
                        declared.name(),
                    );
                }
                V::CallExceedsBudget => {
                    text.push_str("call to ");
                    match callee {
                        Some(k) => show_item(&mut text, k),
                        None => text.push_str("callee"),
                    }
                    let _ = write!(
                        text,
                        " at loop depth {loop_depth} has effective time cost {}, exceeding declared `#[blaze::cost({})]`; \
                         mark the loop `#[blaze::cost(bounded)]` or `#[blaze::cost(amortized)]`, replace the callee, or widen the contract",
                        actual.name(),
                        declared.name(),
                    );
                }
                V::DirectRecursion => {
                    text.push_str("direct recursive call to ");
                    match callee {
                        Some(k) => show_item(&mut text, k),
                        None => text.push_str("self"),
                    }
                    let _ = write!(
                        text,
                        " is not proven within declared `#[blaze::cost({})]`; \
                         convert to a bounded loop, widen the contract, or annotate `trusted = \"<reason>\"`",
                        declared.name(),
                    );
                }
                V::SpaceExceedsBudget => {
                    text.push_str("call to ");
                    match callee {
                        Some(k) => show_item(&mut text, k),
                        None => text.push_str("callee"),
                    }
                    let _ = write!(
                        text,
                        " at space-loop depth {loop_depth} has effective space cost {}, exceeding declared `space = {}`; \
                         mark the loop `#[blaze::cost(reset)]` or `#[blaze::cost(bounded)]`, replace the callee, or widen the space bound",
                        actual.name(),
                        declared.name(),
                    );
                }
                V::SyncExceedsBudget => {
                    text.push_str("call to ");
                    match callee {
                        Some(k) => show_item(&mut text, k),
                        None => text.push_str("callee"),
                    }
                    let _ = write!(
                        text,
                        " has synchronization cost `{}`, exceeding declared `{}`; \
                         replace the callee with a `{}` operation or widen the sync contract",
                        actual_sync.name(),
                        declared_sync.name(),
                        declared_sync.name(),
                    );
                }
                V::LockInLoop => {
                    text.push_str("call to ");
                    match callee {
                        Some(k) => show_item(&mut text, k),
                        None => text.push_str("callee"),
                    }
                    let _ = write!(
                        text,
                        " acquires a lock (`{}`) inside a loop at depth {loop_depth}; \
                         hoist the lock outside the loop, mark the loop `#[blaze::cost(bounded)]`, or declare `locks` on this function",
                        actual_sync.name(),
                    );
                }
            }
        }
        blaze_typeck::TypedFinding::CapabilityInSansIo { adt, capability, via_adt, borrowed, .. } => {
            show_item(&mut text, adt);
            text.push_str(" is defined in `#![blaze::sans_io]` and ");
            if borrowed {
                text.push_str("borrows");
            } else {
                text.push_str("stores");
            }
            text.push_str(" `#[blaze::capability]` type ");
            show_item(&mut text, capability);
            if let Some(via) = via_adt {
                text.push_str(" transitively through ");
                show_item(&mut text, via);
            }
            text.push_str(": pass capabilities as method arguments instead of storing them in sans-IO data");
        }
        blaze_typeck::TypedFinding::LocalBorrowAcrossDo { .. } => {
            text.push_str(
                "local variable is borrowed across a `.do` suspension point: \
                 move owned values or arena-allocated data across `.do` so the compiled state machine remains movable without `Pin`",
            );
        }
        blaze_typeck::TypedFinding::SuspendInSansIo { owner, .. } => {
            show_item(&mut text, owner);
            text.push_str(
                " is inside `#![blaze::sans_io]` and cannot suspend via `.do`: \
                 sans-IO cores must return requests synchronously for a `#![blaze::driver]` to execute",
            );
        }
        blaze_typeck::TypedFinding::CoarseKeyInItemQuery { func, param_index, coarse_adt, via_adt, borrowed, .. } => {
            use core::fmt::Write as _;
            show_item(&mut text, func);
            let _ = write!(text, " is marked `#[blaze::item_query]` and parameter #{param_index} ");
            if borrowed {
                text.push_str("borrows");
            } else {
                text.push_str("takes");
            }
            text.push_str(" `#[blaze::coarse_key]` type ");
            show_item(&mut text, coarse_adt);
            if let Some(via) = via_adt {
                text.push_str(" transitively through ");
                show_item(&mut text, via);
            }
            text.push_str(": pass an item-grained key instead of a coarse crate/file container");
        }
        blaze_typeck::TypedFinding::PodInvariant { adt, kind, violation, .. } => {
            use core::fmt::Write as _;
            show_item(&mut text, adt);
            text.push_str(" violates `#[blaze::");
            match kind {
                blaze_typeck::PodAttrKind::Pod => text.push_str("pod"),
                blaze_typeck::PodAttrKind::Zeroable => text.push_str("zeroable"),
            }
            let _ = write!(text, "]`: {violation}");
        }
    }
    BodyLintFinding { lint: f.lint(), text, start: at.start, end: at.end }
}

#[test]
fn local_non_exhaustive_enum_requires_named_variants() {
    use crate::crates::{Inputs, Toolchain, UserCrate};
    use super::reads::FactKind;

    let source = r#"#![feature(no_core, lang_items)]
        #![no_core]
        #[lang = "sized"] trait Sized {}
        #[lang = "copy"] trait Copy {}
        mod model {
            #[non_exhaustive]
            pub enum State { Ready, Busy }
        }
        fn ready(s: model::State) -> bool {
            match s { model::State::Ready => true, _ => false }
        }
    "#;
    let tc = Toolchain::none();
    let root = "/states/src/lib.rs";
    let files = [(root.to_owned(), source.to_owned())];
    let user = UserCrate {
        name: "states", dir: "/states/", root, files: &files,
        edition: crate::must_ok(edition::PackageEdition::of_manifest("2024"), "edition"),
        panic: blaze_build::Panic::Abort,
    };
    let inputs = crate::must_ok(Inputs::new(&user, &tc), "inputs");
    let crates = inputs.crates();
    let names = crate::must_ok(inputs.resolve(&crates), "resolve names");
    let sources = [SourceFile { path: "src/lib.rs", text: source }];
    let frame = crate::front2::locals::LocalSources::default();
    let mut world = crate::must_ok(ProjectWorld::new(&names, &frame, &sources), "project world");
    let named = |name: &str| {
        crate::must_some(
            names.items(0).find_map(|(k, _, _)| (names.item_text(k)?.name == Some(name)).then_some(k)),
            name,
        )
    };
    let ready = named("ready");
    let state = checker_of(named("State"));
    let verdict = world.check(BodyRef::Free(ready));
    assert!(verdict.is_clean(), "{verdict:?}");
    assert!(crate::must_some(world.store.adts.get(&state), "enum head").non_exhaustive);
    // Only the attribute bit triggers the ownership read. Its local answer keeps the finding.
    let facts = crate::must_ok(verdict.facts.as_ref(), "body facts");
    for kind in [FactKind::Attrs, FactKind::SameCrate] {
        assert!(facts.about(kind, state.0).any(|read| read.answer.is_some()), "{kind:?}");
    }
    assert_eq!(verdict.findings.len(), 1, "{verdict:?}");
    let finding = crate::must_some(verdict.findings.first(), "wildcard finding");
    assert_eq!(finding.lint, "wildcard-enum-match");
    assert!(finding.text.contains("model::State`"), "{finding:?}");
    let item = crate::must_some(names.item_text(ready), "ready source").text;
    let start = (finding.start as usize);
    let end = (finding.end as usize);
    assert_eq!(item.get(start..end), Some("_"));
}

/// Lowers `body` by [`lower_made`] (each head and constant its lowering needs made first); a
/// member's container head is made first, each constant an array length in it names
/// evaluated, at most [`MOST_LENS`] of them.
/// [`lower`], boxed in `alloc` in a frame of its own ([`ProjectWorld::check_then`]'s frame
/// holds the box's two words, not the body).
#[inline(never)]
fn lower_boxed<'n, 'a, S: NamesSource<'n>>(r: &mut Records<'_, 'n, S>, prepared: &Prepares, body: BodyRef<'n>) -> Result<CapBox<Body<'n>>, Refused> {
    let body = lower(r, prepared, body)?;
    Ok({ CapBox::new(body) })
}

fn lower<'n, S: NamesSource<'n>>(r: &mut Records<'_, 'n, S>, prepared: &Prepares, body: BodyRef<'n>) -> Result<Body<'n>, Refused> {
    let target = match body {
        BodyRef::Free(lib) => LowerTarget::Free(lib),
        BodyRef::Member { container, is_trait, kind, name } => {
            // One want, with each constant its heads' array lengths name evaluated, at most
            // `MOST_LENS` of them.
            let made = |r: &mut Records<'_, 'n, S>, w: Want| -> Result<(), Refused> {
                let mut lens = 0;
                loop {
                    match r.store.ensure(r.names, r.keys, w) {
                        Ok(()) => return Ok(()),
                        Err(error) => {
                            let Some(c) = error.need_const() else { return Err(Refused::Container(error)) };
                            if lens >= MOST_LENS {
                                return Err(Refused::Lengths);
                            }
                            lens += 1;
                            eval_len(r, c).map_err(Refused::Length)?;
                        }
                    }
                }
            };
            let wants: &[Want] = if is_trait { &[Want::Head(container), Want::Members(container)] } else { &[Want::Impl(container)] };
            for &w in wants {
                made(&mut *r, w)?;
            }
            let k = r.keys.filed_member(checker_of(container), kind, name).ok_or(Refused::MemberNotFiled)?;
            // An impl's fn's signature is its own want (heads.rs `Want::MemberFn`), never made
            // with its impl's head; its own refusal is its `fn_gaps` row, read just below. An
            // impl's `const` is made with its impl's head (heads/member_fn.rs `member_head_want`).
            if !is_trait && kind == MemberKind::Fn {
                made(&mut *r, Want::MemberFn(container, k))?;
            }
            if r.store.fn_gaps.get(&k).is_some() {
                return Err(Refused::MemberHead(k));
            }
            LowerTarget::Member(k)
        }
    };
    match lower_made(r, prepared, target) {
        Ok(body) => Ok(body),
        Err(BodyError::NoBody(_)) => Err(Refused::NoBody),
        // The evaluator's refusal of a constant a length names: this module's class for it.
        Err(BodyError::Const { error, .. }) => Err(Refused::Length(*error)),
        Err(e) => Err(Refused::Lower(e)),
    }
}

/// The code a body's text-does-not-parse error is filed under: blaze's code of a syntax error.
/// blaze-cli engine_bodies.rs `found_of` files a diagnostic of this code as its `SYNTAX` error
/// with the PARSER's own words ("expected expression"), found where the lowering's diagnostic
/// is, in the entry's text parsed once more for that body alone: the lowering's `Diag` keeps
/// the kind and place, not the parser's message.
pub const SYNTAX_CODE: &str = "syntax";

/// The program's errors of a body whose lowering found only text or pointer row errors,
/// filed in `verdict` sorted by place. A syntax error first: ONE error,
/// the first in the text, as the parser's recovery makes whatever follows it (a second
/// diagnostic after a parse error is the recovery's, not the program's). Without one, each
/// diagnostic is its own error, with rustc's code where rustc has one and its words. Every
/// kind is named here (no `_`), so a new kind of the lowering is decided, never swept in.
fn lowering_errors<'a>(findings: &[super::body::BodyFinding], verdict: &mut BodyVerdict) {
    use blaze_zir::body::form::DiagKind as K;
    use super::body::BodyFinding;
    let diags = || findings.iter().filter_map(|f| match f {
        BodyFinding::Diag { kind, range } => Some((*kind, *range)),
        BodyFinding::Macro { .. } | BodyFinding::Unhandled { .. } | BodyFinding::CfgOut => None,
    });
    let push = |verdict: &mut BodyVerdict, code: &'static str, text: String, range: blaze_surface::Range| {
        verdict.diagnostics.push(BodyDiagnostic { code, text, start: range.start, end: range.end, notes: Vec::new() });
    };
    if let Some((_, range)) = diags().filter(|(kind, _)| *kind == K::Syntax).min_by_key(|(_, range)| (range.start, range.end)) {
        push(verdict, SYNTAX_CODE, String::from("this body's text does not parse here"), range);
        return;
    }
    for (kind, range) in diags() {
        let mut text = String::new();
        // rustc's code and words for each (the Reference's rule where rustc has no code).
        let code = match kind {
            K::Syntax => SYNTAX_CODE,
            K::CapabilityInEffectRow => {
                text.push_str(CAPABILITY_IN_ROW);
                "effect"
            }
            K::BreakOutsideLoop => {
                text.push_str("`break` or `continue` outside of a loop");
                "E0268"
            }
            K::UndeclaredLabel => {
                text.push_str("use of undeclared label");
                "E0426"
            }
            K::ContinueToBlock => {
                text.push_str("`continue` pointing to a labeled block");
                "E0696"
            }
            K::AwaitOutsideAsync => {
                text.push_str("`await` is only allowed inside `async` functions and blocks");
                "E0728"
            }
            K::YieldOutsideCoroutine => {
                text.push_str("yield expression outside of coroutine literal");
                "E0627"
            }
            K::InclusiveRangeNoEnd => {
                text.push_str("inclusive range with no end");
                "E0586"
            }
            K::FormatArgMissing => {
                text.push_str("invalid reference to positional argument in format string");
                ""
            }
            K::FruInDestructuringAssignment => {
                text.push_str("functional record updates are not allowed in destructuring assignments");
                ""
            }
            K::PatternShadows => {
                text.push_str("this identifier pattern may not bind its name: it names a static, a tuple struct or a tuple variant (or is a `ref`, `mut` or `@` binding of a constant, a unit struct or a unit variant)");
                "E0530"
            }
            K::Asm(rule) => {
                text = std::fmt::format(format_args!("this `asm!` breaks the Reference's inline-assembly rule {rule:?}"));
                ""
            }
            K::UnstableCfgVersion => {
                text.push_str("`cfg(version)` is experimental and subject to change");
                "E0658"
            }
        };
        push(verdict, code, text, range);
    }
    verdict.diagnostics.sort_by_key(|d| (d.start, d.end, d.code));
}

const CAPABILITY_IN_ROW: &str = "runtime capabilities `alloc`, `fs` and `net` belong in a `using (...)` clause. Reserve `/ {..}` for intrinsic effects";
