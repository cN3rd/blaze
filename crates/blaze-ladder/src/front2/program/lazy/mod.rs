//! D106 piece Y: the program FILLED ONE BODY AT A TIME, the end state of `blaze run`'s front
//! end (decision D106, docs/plan/decisions.json; design and its legs in
//! blaze-int-1112-notes/port27/d106-run-on-records.md, "## Piece Y").
//!
//! [`super::Front2Program`] is made by a census: every fn `main` reaches is lowered, checked and
//! tabled before the back half asks anything (`make_from`), about 6 KB a row. [`LazyProgram`]
//! answers the same seam ([`crate::seam::FrontEnd`]) with NO census: its state is columns that
//! grow when a function is asked for, with one lowering per live body. The back half's
//! per-instance step (run/make_one.rs, piece X) drives it:
//!
//! 1. `check_one(key)` (`&mut self`, the ONE place a row is added): fn `key`'s row; its body
//!    lowered (each head and constant the lowering names made first: `lower_made`) and checked
//!    ONCE; then everything the build of THAT body asks the `&self` getters: a head row of each
//!    fn it calls, the row of each ADT its types name, the value of each constant it reads. The
//!    `Checked` is handed over owned (the program keeps none).
//! 2. the build of the instance reads the `&self` getters, which answer from the columns.
//! 3. The maker keeps the body for later instances at other arguments. A caller that releases
//!    it with `done(i)` drops its lowering and literals. The row's head facts stay.
//!
//! Why `&mut self` alone adds rows: the seam's getters lend `&'_` data (`FnFacts`, `FnSig`,
//! `Adt`, `PTys`) out of the program, so nothing may be added under `&self`; `fn_index` answers
//! only rows already made.
//!
//! THE NAMES SOURCE `S` (rule 78: one seam, each instantiation tested equal): `&Names` (the
//! names this command solved: what the equal-answers test compares with `Front2Program` over,
//! so only lazy-vs-whole differs) or `&source::Records` (each crate's names record opened on
//! the first question about that crate: the end state). Where a helper still reads only the
//! solved names (`NamesSource::solved`), the records instantiation refuses by name
//! ([`LazyRefusal::NeedsSolvedNames`]); the list is in the notes, "## Piece Y".
//!
//! Each live body owns its lowered types. Its view joins the prefix of the head table it saw
//! at lowering with its own nodes and lists, so later heads leave its indices valid.

mod fill;
mod front_end;
pub mod world;
pub use world::{IntoWorldBridge, WorldBridge, WorldImage};

use crate::front2::tables::head::{cell_of, transfer_cell_in_process, want_bytes};
use crate::front2::tables::seeds::SeedError;
mod locate;
pub use locate::key_crate;
mod opaque;
/// The per-fn seam rules both programs answer by (rule 30), `Front2Program`'s calls included.
pub(in crate::front2::program) mod seam_rules;
/// Command-scoped shared immutable/sharded front-end cache across parallel workers (Phase 3).
pub mod shared;
/// The read side of a body's typed record and its test double (D163 part 2).
pub mod typed;
pub(crate) use fill::StaticMade;
pub(crate) use seam_rules::{PositionSource, body_place};
pub use shared::{
    BackingHeadsHandle, BackingPolyCodeHandle, SharedFnRowFacts, SharedPolyCodeEntry,
    SharedPolyCodeKey, SharedVerifiedTexts,
};
pub use shared::{
    FrozenHeadSource, LoadedPolyCode, PolyCodeBacking, SharedBytes, SharedLazyFront,
    SharedLazyFrontStats,
};

#[cfg(test)]
use super::PortableTys;
use super::{
    Abi, At, Body, BodyError, Box, Buckets, BuildOrder, CheckFail, Consts, DataRecord, FnKind,
    Front2, Front2Refusal, HashMap, Intrinsic, ItemKey, LangItem, LibKey, Literals, Names,
    ObjectTable, Prepares, Records, RefCell, SEAM_LANGS, SourceFile, Spelling, Store, Vec,
    checker_of, tc,
};

use crate::front2::source::NamesSource;
use crate::sorted::dedup_sorted;
use hashbrown::HashMap as Map;
use hashbrown::HashMap as CapMap;
use hashbrown::HashSet as CapSet;
use std::string::String as CapString;
use std::vec::Vec as CapVec;

/// Why the lazy program did not answer, naming the method or step and the item (rule 19).
#[derive(Debug)]
pub enum LazyRefusal {
    /// A key the program was asked about that its crate's records do not hold (lazy/locate.rs):
    /// no item, module or variant row, no member of its crate's containers, no item declared in
    /// a body the search read or lowered. `krate` names the crate its prefix is of; `searched`
    /// says what was read (rule 19).
    NotFound { key: ItemKey, krate: Box<str>, searched: Box<str> },
    /// `check_one` asked twice of one key: the step asks each key once (piece X's contract).
    AskedTwice { key: ItemKey },
    /// The body's lowering refused (`lower_made`).
    Lower { function: Box<str>, error: BodyError },
    /// The body's names could not be spelled.
    Spell { function: Box<str> },
    /// The body's check found a diagnostic, a gap or a refusal: never built. `shown`: what
    /// the refusal says, made where the names are at hand (check.rs `check_fail_shown`, rule
    /// 19); `error` stays whole for its scope and its class.
    Check { function: Box<str>, error: CheckFail, shown: Box<str> },
    /// The body's check met an item declared in a body whose form this front end does not
    /// make (a [`LocalGap`](crate::front2::locals::LocalGap)), printed as a user reads it
    /// (rule 19): the enclosing item's whole path, the local item's head as written and its
    /// `file:line` (rule 71: computed only here, from the item-relative range). `others`: the
    /// check's other gaps, counted.
    LocalNotBuilt {
        function: Box<str>,
        enclosing: Box<str>,
        form: &'static str,
        head: Box<str>,
        at: Box<str>,
        others: usize,
    },
    /// The body's check found a diagnostic, printed as a user reads it (rule 19): its code, its
    /// words and its `file:line` (rule 71: computed only here, from the item-relative range).
    /// `others`: the check's other diagnostics, counted.
    Diagnostic {
        function: Box<str>,
        code: &'static str,
        about: Box<str>,
        at: Box<str>,
        others: usize,
    },
    /// A row the build asks for (the fn's own, or a callee's head) is refused, as
    /// `program/tabled.rs` `row` refuses it.
    Row { function: Box<str>, refusal: Box<Front2Refusal> },
    /// A head (a fn's signature, its container's) could not be made.
    Head { item: Box<str>, why: Box<str> },
    /// An ADT the body's types name has no row.
    Adt { adt: Box<str>, why: Box<str> },
    /// A constant the body reads by value: the evaluator refused it.
    Const { constant: Box<str>, why: Box<str> },
    /// A step not made lazy yet: `method` of the seam would be asked about `item` by this
    /// body's build, and the lazy program has no per-body form of it yet (the notes, "## Piece
    /// Y", say what each needs). Refused at `check_one`, before the build asks.
    NotLazyYet { method: &'static str, item: Box<str> },
    /// The helper `helper` reads only the solved names (`&Names`), and this program's names are
    /// each crate's records: it needs its `NamesSource` form (the notes name each).
    NeedsSolvedNames { helper: &'static str, item: Box<str> },
    /// The names source did not answer `question` about `item` (over records the error is in
    /// the source's log, naming the crate and the record).
    Unanswered { question: &'static str, item: Box<str> },
    /// The types table did not fork.
    Table { function: Box<str> },
    /// The names records did not answer a question the make of the instance of fn `tabled`
    /// asked (or an earlier make of this session asked): what was made over them is void
    /// (source.rs module docs). `first` is the first error the records' log kept, as it names
    /// itself (the crate, the record, the item); `kept` how many the log kept, `dropped` how
    /// many past its bound it counted.
    RecordsVoid { tabled: ItemKey, first: Box<str>, kept: usize, dropped: u32 },
    /// Static `item`'s value or kind is missing from the program's sorted tables after it was
    /// made (fill.rs `static_value`: the two tables are filed together).
    NoStatic { item: ItemKey },
    /// A `format_args!` placeholder of `function`'s body needs core's `rt::Argument`
    /// constructor, and it was not found (fill.rs `fmt_rows`).
    FmtArgument { function: Box<str>, why: crate::front2::fmt_template::ArgumentNewFail },
    /// `function`'s checked columns were to be read from the check's record (typed.rs, the
    /// typing seam's `FromRecord`), and were not: never checked here instead (rule 3).
    Typed { function: Box<str>, gap: typed::TypedGap },
}

impl core::fmt::Display for LazyRefusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            LazyRefusal::NotFound { key, krate, searched } => write!(
                f,
                "front2 (lazy): the key {:032x} of {krate} is no fn its records hold; searched {searched}",
                key.0
            ),
            LazyRefusal::AskedTwice { key } => write!(
                f,
                "front2 (lazy): the body of the item with key {:032x} was asked for twice in one run",
                key.0
            ),
            LazyRefusal::Lower { function, error } => {
                write!(f, "front2 (lazy): `{function}`'s body did not lower: {error:?}")
            }
            LazyRefusal::Spell { function } => {
                write!(f, "front2 (lazy): `{function}`'s names could not be spelled")
            }
            // As said by path (check.rs `check_fail_shown`), never the holes' or the keys'
            // `Debug` (rt-loop a1750: 289 KB of keys on one line, no item named; #3043: a head
            // error as two raw `ItemKey`s).
            LazyRefusal::Check { function, shown, .. } => {
                write!(f, "front2 (lazy): `{function}` did not check clean: {shown}")
            }
            LazyRefusal::LocalNotBuilt { function, enclosing, form, head, at, others } => {
                write!(
                    f,
                    "front2 (lazy): `{function}` did not check: in {enclosing}: `{head}` ({at}), {form}, is not built yet"
                )?;
                match others {
                    0 => Ok(()),
                    n => write!(f, " (and {n} other gaps)"),
                }
            }
            LazyRefusal::Diagnostic { function, code, about, at, others } => {
                write!(
                    f,
                    "front2 (lazy): `{function}` did not check: error[{code}]: {about} ({at})"
                )?;
                match others {
                    0 => Ok(()),
                    n => write!(f, " (and {n} other diagnostics)"),
                }
            }
            LazyRefusal::Row { refusal, .. } => write!(f, "front2 (lazy): {refusal}"),
            LazyRefusal::Head { item, why } => {
                write!(f, "front2 (lazy): the head of `{item}`: {why}")
            }
            LazyRefusal::Adt { adt, why } => {
                write!(f, "front2 (lazy): the ADT `{adt}`'s row: {why}")
            }
            LazyRefusal::Const { constant, why } => {
                write!(f, "front2 (lazy): the constant `{constant}`: {why}")
            }
            LazyRefusal::NotLazyYet { method, item } => {
                write!(f, "front2 (lazy): `{method}` about `{item}` has no per-body form yet")
            }
            LazyRefusal::NeedsSolvedNames { helper, item } => write!(
                f,
                "front2 (lazy): `{helper}` (asked about `{item}`) reads only solved names, not each crate's records"
            ),
            LazyRefusal::Unanswered { question, item } => write!(
                f,
                "front2 (lazy): the names source did not answer `{question}` about `{item}` (its error is in the source's log)"
            ),
            LazyRefusal::Table { function } => {
                write!(f, "front2 (lazy): the types table did not fork for `{function}`")
            }
            LazyRefusal::RecordsVoid { tabled, first, kept, dropped } => write!(
                f,
                "front2 (lazy): the names records did not answer while the instance of fn {:032x} was made, so it is void: {first} ({kept} errors kept, {dropped} more counted)",
                tabled.0
            ),
            LazyRefusal::FmtArgument { function, why } => {
                write!(f, "front2 (lazy): `{function}`: {why}")
            }
            LazyRefusal::Typed { function, gap } => write!(
                f,
                "front2 (lazy): `{function}`'s checked columns from the check's record: {gap}"
            ),
            LazyRefusal::NoStatic { item } => write!(
                f,
                "front2 (lazy): the static {:032x} was made, and its value and kind are not both in the program's tables (fill.rs `static_value` files them together)",
                item.0
            ),
        }
    }
}

/// A byte range of [`Rows::text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    at: u32,
    end: u32,
}

const ROW_NOUNWIND: u8 = 1 << 0;
const ROW_TRACK_CALLER: u8 = 1 << 1;
const ROW_CHECKED: u8 = 1 << 2;

#[derive(Clone, Copy)]
struct FnRow {
    key: ItemKey,
    kind: FnKind,
    abi: Abi,
    /// Packed flags: `ROW_NOUNWIND` (written ABI unwind category or `#[rustc_nounwind]`),
    /// `ROW_TRACK_CALLER` (the fn's own `#[track_caller]`), and `ROW_CHECKED` (whether
    /// `check_one` was asked of the row).
    flags: u8,
    fn_attrs: blaze_lir::func::FnAttrs,
    at: At,
    path: Span,
    symbol: Span,
    export: Option<Span>,
    intrinsic: Option<Intrinsic>,
    /// The slot of [`LazyProgram::live`] holding the row's body; `None`: no body made, or done.
    live: Option<u32>,
}

/// The program's rows, one per fn asked about.
/// A row with a live body points into
/// [`LazyProgram::live`].
struct Rows {
    cols: Vec<FnRow>,
    /// Every row's path, symbol and export, end to end.
    text: CapString,
    by_key: CapMap<ItemKey, u32, foldhash::fast::FixedState>,
}

impl Rows {
    fn new() -> Rows {
        Rows {
            cols: Vec::new(),
            text: CapString::new(),
            by_key: CapMap::with_hasher(foldhash::fast::FixedState::with_seed(0)),
        }
    }

    fn len(&self) -> usize {
        self.cols.len()
    }

    fn is_empty(&self) -> bool {
        self.cols.is_empty()
    }

    fn flags_of(nounwind: bool, track_caller: bool, checked: bool) -> u8 {
        let mut f = 0u8;
        if nounwind {
            f |= ROW_NOUNWIND;
        }
        if track_caller {
            f |= ROW_TRACK_CALLER;
        }
        if checked {
            f |= ROW_CHECKED;
        }
        f
    }

    fn is_checked(&self, i: usize) -> bool {
        self.cols.get(i).map(|row| &row.flags).is_some_and(|&f| (f & ROW_CHECKED) != 0)
    }

    fn mark_checked(&mut self, i: usize) {
        if let Some(f) = self.cols.get_mut(i).map(|row| &mut row.flags) {
            *f |= ROW_CHECKED;
        }
    }

    fn nounwind_at(&self, i: usize) -> Option<bool> {
        self.cols.get(i).map(|row| &row.flags).map(|&f| (f & ROW_NOUNWIND) != 0)
    }

    fn track_caller_at(&self, i: usize) -> Option<bool> {
        self.cols.get(i).map(|row| &row.flags).map(|&f| (f & ROW_TRACK_CALLER) != 0)
    }

    fn index_of(&self, key: ItemKey) -> Option<usize> {
        usize::try_from(*self.by_key.get(&key)?).ok()
    }

    fn next_index(&self, function: &str) -> Result<u32, LazyRefusal> {
        // Both the row index and the count after insertion must fit.
        match u32::try_from(self.len()) {
            Ok(i) if i < u32::MAX => Ok(i),
            Ok(_) | Err(_) => Err(LazyRefusal::Head {
                item: function.into(),
                why: "function row count exceeds u32".into(),
            }),
        }
    }

    fn str(&self, s: Span) -> Option<&str> {
        self.text.as_str().get(usize::try_from(s.at).ok()?..usize::try_from(s.end).ok()?)
    }
}

/// The checked lowering and literals lent to each instance of this row until `done`.
struct Live<'n> {
    row: u32,
    made: Body<'n>,
    lits: Literals,
}

/// What the lazy program did, for the counts a test and the run's line quote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LazyCounts {
    /// Bodies lowered and checked (`check_one` calls that found a fn).
    pub checked: u32,
    /// Rows made (each fn asked about: a checked one or a callee's head).
    pub rows: u32,
    /// Bodies live now.
    pub live: u32,
}

/// Shared handle to a command-scoped [`shared::SharedLazyFront`], cloned once per worker epoch
/// and dropped deterministically when [`LazyProgram`] drops.
pub type SharedLazyFrontHandle = std::sync::Arc<shared::SharedLazyFront>;

type SharedFrontSlot = std::sync::OnceLock<SharedLazyFrontHandle>;

impl crate::front2::tables::head::VerifiedTextCache for SharedFrontSlot {
    #[inline]
    fn contains(&self, entry: crate::front2::tables::head::VerifiedTextKey) -> bool {
        self.get().is_some_and(|cache| cache.contains(entry))
    }

    #[inline]
    fn insert(&self, entry: crate::front2::tables::head::VerifiedTextKey) {
        if let Some(cache) = self.get() {
            cache.insert(entry);
        }
    }
}

/// The program filled one body at a time (module docs).
struct LazyConsts<'n, S> {
    names: S,
    /// Lang-crate scope copied from `front.index.scope()` so `index` is built lazily on first
    /// uncached constant evaluation instead of duplicating `Index::from_source` on every
    /// `LazyProgram::from_records` construction.
    scope: CapVec<usize>,
    index: RefCell<Option<crate::front2::index::Index<'n>>>,
    prepared: &'n Prepares,
    /// Persistent impl-filing index reused across constant evaluations of frozen heads so
    /// every crate's unfiled impl rows are filed at most once per lazy program instead of
    /// once per constant evaluation.
    bucket_index: RefCell<Option<crate::front2::buckets::BucketIndex>>,
    /// Evaluated constant bit patterns (and primitive types when known) reused across frozen heads
    /// in this program.
    cached_bits: RefCell<
        CapMap<
            blaze_ids::id::ItemKey,
            (u128, Option<blaze_typeck::PNode>),
            foldhash::fast::FixedState,
        >,
    >,
    /// Optional shared front-end cache attached to the owning [`LazyProgram`].
    shared: std::sync::Arc<SharedFrontSlot>,
}

struct SharedLazyConsts<'a, 'n, S>(&'a LazyConsts<'n, S>);

impl<'n, S: NamesSource<'n>> crate::front2::tables::head::ConstValues<'n>
    for SharedLazyConsts<'_, 'n, S>
{
    fn eval(
        &mut self,
        store: &mut Store<'n>,
        keys: &mut crate::front2::keys::Keys,
        c: blaze_ids::id::ItemKey,
    ) -> Result<(), crate::front2::consts::ConstFail> {
        let no_body = || {
            let item = checker_of(c);
            crate::front2::consts::ConstFail::Body { item, error: BodyError::NoBody(item) }
        };
        let consts = self.0;
        let cacheable = store.maps.const_proofs.is_none()
            && !store.maps.qpaths.borrow().is_leaf(c)
            && !store.maps.inherents.borrow().has(c);
        if cacheable {
            if let Some(&(bits, ty)) = consts.cached_bits.borrow().get(&c) {
                store.maps.file_bits_with_ty(c, bits, ty);
                return Ok(());
            }
        }
        let shared = consts.shared.get();
        if let Some((bits, ty)) =
            shared.as_ref().filter(|_| cacheable).and_then(|shared| shared.get_const_bit(c))
        {
            {
                consts.cached_bits.borrow_mut().insert(c, (bits, ty));
            }
            store.maps.file_bits_with_ty(c, bits, ty);
            return Ok(());
        }
        if consts.index.borrow().is_none() {
            let built =
                crate::front2::index::Index::from_source_in(consts.names, consts.scope.as_slice())
                    .map_err(|_| no_body())?;
            *consts.index.borrow_mut() = Some(built);
        }
        let index_guard = consts.index.borrow();
        let consts_index = index_guard.as_ref().ok_or_else(no_body)?;
        let reused = consts.bucket_index.borrow_mut().take();
        let mut buckets = Some(match reused {
            Some(ix) => Buckets::from_index(ix),
            None => Buckets::for_source_in(consts.names, consts_index),
        });
        let mut evaluator = Consts::new();
        let mut r = crate::front2::check::Records {
            names: consts.names,
            keys,
            index: consts_index,
            store,
            buckets: &mut buckets,
            order: crate::front2::check::BuildOrder::AsAsked,
            consts: Some((&mut evaluator, consts.prepared)),
        };
        let result = crate::front2::check::eval_len(&mut r, c);
        if let Some(b) = buckets {
            let mut ix = b.into_index();
            ix.clear_for_store();
            let mut slot = consts.bucket_index.borrow_mut();
            if slot.as_ref().map_or(true, |old| ix.unfiled_crates_len() >= old.unfiled_crates_len())
            {
                *slot = Some(ix);
            }
        }
        if result.is_ok() && cacheable {
            if let Some(&bits) = store.maps.const_bits.get(&c) {
                let ty = store.maps.const_tys.get(&c).copied();
                {
                    consts.cached_bits.borrow_mut().insert(c, (bits, ty));
                }
                if let Some(ref shared) = shared {
                    shared.put_const_bit(c, bits, ty);
                }
            }
        }
        result
    }
}

/// Cap on scratch transfers before [`LazySeed`] drops its secondary [`DirectSeedState`] when a
/// [`SharedLazyFront`] is attached, keeping per-worker scratch memory strictly bounded (Rule 18).
const DIRECT_SEED_RESET_TRANSFERS: u32 = 256;
const DIRECT_SEED_RESET_TYS: usize = 32_768;

/// Persistent in-process scratch store for [`LazySeed`], initialized lazily on the first `&Store`
/// head miss from `BodyWorld::store_want` / `BodyWorld::impl_question`. Keeps lowered transitive
/// dependencies warm across queries and transfers only the requested cell into `&Store` via
/// [`crate::front2::tables::head::transfer_cell_in_process`] (zero `BZFZ` framing, zero
/// `make_record_lives`, zero BLAKE3 digests).
struct DirectSeedState<'n> {
    store: std::boxed::Box<Store<'n>>,
    keys: crate::front2::keys::Keys,
    enc_scratch: crate::front2::head_record::EncodeScratch,
    buf: blaze_surface::RecordBytes,
    import_cache: crate::front2::tables::head::FrozenImportCache<'n>,
    failed: CapSet<[u8; crate::front2::tables::head::WANT_BYTES], foldhash::fast::FixedState>,
    transfers: u32,
}

fn file_shared_cell<'n, S: NamesSource<'n>>(
    names: S,
    cell: crate::front2::heads::Want,
    hit: &shared::HeadHit<'_>,
    store: &Store<'n>,
    keys: &crate::front2::keys::Keys,
    import_cache: &crate::front2::tables::head::FrozenImportCache<'n>,
) -> Result<(), SeedError> {
    use crate::front2::tables::head::{FreezeError, FreezeFailure, FrozenHead, file_frozen_cached};
    // A hit promises a verified record. Filing may already have interned types
    // or installed origins when it fails, so never retry it as a cache miss.
    let frozen = FrozenHead::read(hit.bytes.as_slice()).map_err(|error| {
        SeedError::Freeze(FreezeError::failed(FreezeFailure::Read { want: cell, error }))
    })?;
    let frozen = match hit.imports {
        Some(plans) => frozen.with_imports(plans),
        None => frozen,
    };
    file_frozen_cached(names, cell, frozen, store, keys, import_cache).map_err(SeedError::of_freeze)
}

/// Imports a single non-body-local `cell` from `shared.heads` into `store` if present, reusing
/// `import_cache` for member listings and fn-text verification proofs. Returns `true` if `cell`
/// is now made in `store`.
pub(super) fn try_import_cell_from_shared<'n, S: NamesSource<'n>>(
    names: S,
    shared: &shared::SharedLazyFront,
    store: &Store<'n>,
    keys: &crate::front2::keys::Keys,
    need: crate::front2::heads::Want,
    import_cache: &crate::front2::tables::head::FrozenImportCache<'n>,
) -> Result<bool, SeedError> {
    if store.made(need) {
        return Ok(true);
    }
    if crate::front2::tables::seeds::of_the_body(store, need) {
        return Ok(false);
    }
    let Ok(cell) = cell_of(names, need) else {
        return Ok(false);
    };
    if store.made(cell) {
        return Ok(store.made(need));
    }
    let Some(hit) = shared.resident_head(cell) else {
        return Ok(false);
    };
    file_shared_cell(names, cell, &hit, store, keys, import_cache)?;
    Ok(store.made(need))
}

/// Member lowering reads the container first. Only then can we identify the declared
/// trait method whose attributes (including track_caller) apply to an impl member.
fn seed_parents<'n, S: NamesSource<'n>>(
    names: S,
    store: &Store<'n>,
    keys: &crate::front2::keys::Keys,
    need: crate::front2::heads::Want,
    mut seed: impl FnMut(crate::front2::heads::Want) -> Result<bool, SeedError>,
) -> Result<bool, SeedError> {
    use crate::front2::heads::Want;
    if let Want::MemberFn(container, _) | Want::Members(container) = need {
        if !seed(Want::Head(container))? {
            return Ok(false);
        }
    }
    if let Want::MemberFn(container, _) = need {
        if let Some(lib) = store
            .impls
            .get(&checker_of(container))
            .and_then(|imp| imp.trait_)
            .and_then(|trait_| keys.library_in(names, trait_))
        {
            return seed(Want::Members(lib));
        }
    }
    Ok(true)
}

/// Imports `need` (along with any parent container/trait heads required for `MemberFn` or
/// `Members`) from `shared.heads` into `store`. Returns `true` iff `need` is now made in `store`.
pub(super) fn try_import_need_from_shared<'n, S: NamesSource<'n>>(
    names: S,
    shared: &shared::SharedLazyFront,
    store: &Store<'n>,
    keys: &crate::front2::keys::Keys,
    need: crate::front2::heads::Want,
    import_cache: &crate::front2::tables::head::FrozenImportCache<'n>,
) -> Result<bool, SeedError> {
    let import = |cell| try_import_cell_from_shared(names, shared, store, keys, cell, import_cache);
    if crate::front2::tables::seeds::of_the_body(store, need)
        || !seed_parents(names, store, keys, need, import)?
    {
        return Ok(false);
    }
    import(need)
}

/// Freezes `cell` (already made in `store`) into canonical `BZFZ` bytes and publishes it into
/// `shared.heads` if absent.
pub(super) fn publish_cell_to_shared<'n, S: NamesSource<'n>>(
    names: S,
    shared: &shared::SharedLazyFront,
    store: &mut Store<'n>,
    keys: &crate::front2::keys::Keys,
    need: crate::front2::heads::Want,
) -> Result<(), SeedError> {
    use crate::front2::tables::head::{Plant, cell_of, export, want_bytes};
    if crate::front2::tables::seeds::of_the_body(store, need) {
        return Ok(());
    }
    let cell = cell_of(names, need).map_err(SeedError::of_freeze)?;
    if !store.made(cell) {
        return Ok(());
    }
    let key = want_bytes(cell);
    if shared.contains_head(&key) {
        return Ok(());
    }
    let bytes = export(names, keys, store, cell, Plant::None).map_err(SeedError::of_freeze)?;
    shared.put_head(key, bytes.as_slice());
    Ok(())
}

/// On-the-spot head seeder for [`LazyProgram`]: lowers missing heads requested through `&Store`
/// (`BodyWorld::store_want` and `BodyWorld::impl_question`) in a single persistent scratch store
/// and transfers each cell directly into `&Store` in place. When a [`SharedLazyFront`] is
/// attached, checks its sharded `BZFZ` cache first (avoiding even allocating `DirectSeedState` on
/// hits) and publishes any newly lowered cell so other workers and future epochs reuse it.
struct LazySeed<'n, S> {
    names: S,
    sized: Option<LibKey>,
    pointers: crate::front2::receiver::Pointers,
    frame: &'n crate::front2::locals::LocalSources,

    state: RefCell<Option<DirectSeedState<'n>>>,
    import_cache: RefCell<Option<crate::front2::tables::head::FrozenImportCache<'n>>>,
    consts: LazyConsts<'n, S>,
    shared: std::sync::Arc<SharedFrontSlot>,
}

impl<'n, S: NamesSource<'n>> LazySeed<'n, S> {
    fn ensure_in_scratch(
        &self,
        state: &mut DirectSeedState<'n>,
        cell: crate::front2::heads::Want,
    ) -> Result<(), ()> {
        use crate::front2::heads::Want;
        use crate::front2::tables::head::{ConstValues as _, MOST_FREEZE_CONSTS};

        if state.store.made(cell) {
            return Ok(());
        }
        let mut consts_eval = SharedLazyConsts(&self.consts);
        let mut asked = CapVec::new();
        for _ in 0..=MOST_FREEZE_CONSTS {
            let c = match state.store.ensure(self.names, &mut state.keys, cell) {
                Ok(()) => return Ok(()),
                Err(error) => error.need_const().ok_or(())?,
            };
            if asked.contains(&c) || asked.len() == MOST_FREEZE_CONSTS {
                return Err(());
            }
            {
                asked.push(c);
            }
            if self.names.seeded_text_of(c).is_some()
                && !state.store.made(Want::Fn(c))
                && (state.keys.item(c).is_err()
                    || state.store.ensure(self.names, &mut state.keys, Want::Fn(c)).is_err())
            {
                return Err(());
            }
            if consts_eval.eval(&mut state.store, &mut state.keys, c).is_err() {
                return Err(());
            }
        }
        Err(())
    }

    fn transfer_one(
        &self,
        state: &mut DirectSeedState<'n>,
        store: &Store<'n>,
        keys: &crate::front2::keys::Keys,
        need: crate::front2::heads::Want,
        shared: Option<&SharedLazyFront>,
    ) -> Result<bool, SeedError> {
        let Ok(cell) = cell_of(self.names, need) else {
            return Ok(false);
        };
        if store.made(cell) {
            return Ok(true);
        }
        let key = want_bytes(cell);
        let _head_guard = if let Some(shared) = shared {
            match shared.claim_head_guard_for(cell, &key) {
                shared::HeadGuardOutcome::Hit(found) => {
                    file_shared_cell(self.names, cell, &found, store, keys, &state.import_cache)?;
                    return Ok(true);
                }
                shared::HeadGuardOutcome::Claimed(guard) => Some(guard),
                shared::HeadGuardOutcome::TimedOut => None,
            }
        } else {
            None
        };
        if state.failed.contains(&key) {
            return Ok(false);
        }
        if self.ensure_in_scratch(state, cell).is_err() {
            {
                state.failed.insert(key);
            }
            return Ok(false);
        }
        if let Some(shared) = shared {
            publish_cell_to_shared(self.names, shared, &mut state.store, &state.keys, cell)?;
        }
        transfer_cell_in_process(
            self.names,
            cell,
            &state.store,
            &state.keys,
            store,
            keys,
            &mut state.enc_scratch,
            &mut state.buf,
            &state.import_cache,
        )
        .map_err(SeedError::of_freeze)?;
        state.transfers = state.transfers.saturating_add(1);
        Ok(true)
    }
}

impl<'n, S: NamesSource<'n>> crate::front2::tables::seeds::HeadSeed<'n> for LazySeed<'n, S> {
    fn seed(
        &self,
        store: &Store<'n>,
        keys: &crate::front2::keys::Keys,
        need: crate::front2::heads::Want,
    ) -> Result<crate::front2::heads::Seeded, crate::front2::tables::seeds::SeedError> {
        use crate::front2::heads::{Seeded, Want};
        if crate::front2::tables::seeds::of_the_body(store, need) {
            return Ok(Seeded::Lower);
        }
        if store.made(need) {
            return Ok(Seeded::Filed);
        }
        let shared = self.shared.get().map(std::sync::Arc::as_ref);
        // Fast path: hit the command-wide sharded frozen-head cache without allocating a
        // secondary per-worker `DirectSeedState` store.
        if let Some(shared) = shared {
            if let Ok(mut cache_guard) = self.import_cache.try_borrow_mut() {
                let import_cache = cache_guard.get_or_insert_with(|| {
                    crate::front2::tables::head::FrozenImportCache::with_shared_verified(
                        self.shared.clone(),
                    )
                });
                if try_import_need_from_shared(self.names, shared, store, keys, need, import_cache)?
                {
                    return Ok(Seeded::Filed);
                }
                // Probes must lower misses in their recording store, not in the
                // reusable seed store with untracked host inputs.
                if store.observed_sources.is_some() {
                    return Ok(Seeded::Lower);
                }
            }
        }
        let Ok(mut guard) = self.state.try_borrow_mut() else {
            return Ok(Seeded::Lower);
        };
        let state = guard.get_or_insert_with(|| {
            let mut s = std::boxed::Box::new(Store::new(self.sized, self.frame));
            s.pointers = self.pointers;
            s.seed_on_ensure = false;
            DirectSeedState {
                store: s,
                keys: crate::front2::keys::Keys::new_in(),
                enc_scratch: crate::front2::head_record::EncodeScratch::new(),
                buf: blaze_surface::RecordBytes::new_in(std::alloc::Global),
                import_cache: crate::front2::tables::head::FrozenImportCache::with_shared_verified(
                    self.shared.clone(),
                ),
                failed: CapSet::with_hasher(foldhash::fast::FixedState::with_seed(0)),
                transfers: 0,
            }
        });
        state.store.prepared = store.prepared;
        state.store.sources = store.sources;
        let mut transfer = |parent| {
            if store.made(parent) || crate::front2::tables::seeds::of_the_body(store, parent) {
                return Ok(true);
            }
            self.transfer_one(state, store, keys, parent, shared)
        };
        let ok = seed_parents(self.names, store, keys, need, |parent| {
            // A direct transfer, unlike a frozen import, needs the trait head separately.
            if let Want::Members(lib) = parent {
                if !transfer(Want::Head(lib))? {
                    return Ok(false);
                }
            }
            transfer(parent)
        })?;
        // A scratch miss (`ensure_in_scratch`'s `Err(())`, a `HeadError` among them) is not an
        // answer: `Seeded::Lower` makes the caller lower the same cell in the request's own
        // store (heads.rs `ensure_seeded`), whose `HeadError` is the one filed and reported.
        // The scratch store only saves that work when it can; nothing it fails to make is
        // read as made or as absent.
        let res = if ok && self.transfer_one(state, store, keys, need, shared)? {
            Seeded::Filed
        } else {
            Seeded::Lower
        };
        // Bound secondary scratch store memory when backed by `SharedLazyFront`: freshly lowered
        // cells are already published into `shared.heads`, so dropping `DirectSeedState` frees its
        // heap tables cleanly.
        if shared.is_some()
            && (state.transfers >= DIRECT_SEED_RESET_TRANSFERS
                || state.store.tys.view().len() >= DIRECT_SEED_RESET_TYS)
        {
            let _ = guard.take();
        }
        Ok(res)
    }
}

pub struct LazyProgram<'n, S: NamesSource<'n> = &'n Names<'n>> {
    front: Front2<'n, S>,
    store: Store<'n>,
    buckets: Option<Buckets>,
    consts: Consts<'n>,
    prepared: &'n Prepares,
    world: Option<WorldBridge<'n>>,
    lowerings: crate::run::make_one::LoweringCounts,
    #[cfg(test)]
    refork: Option<PortableTys<'static>>,
    rows: Rows,
    live: CapVec<Option<Live<'n>>>,
    /// Each constant a checked body read by value, by key, sorted: the seam's `const_record`.
    const_values: CapVec<(ItemKey, DataRecord)>,
    /// Each static a checked body named (and each static their records point at), evaluated
    /// once, sorted by key: the seam's `static_item` and `static_records` (fill.rs
    /// `body_statics`).
    statics: crate::front2::statics::Statics,
    /// The object table of each `dyn` principal a checked body's types name, and of every
    /// supertrait under it, made once per trait: the seam's `object_trait` (fill.rs
    /// `body_objects`).
    objects: HashMap<ItemKey, ObjectTable, foldhash::fast::FixedState>,
    /// Each async block's state recipe, made with its owner body's check (front2
    /// coroutine_recipes.rs `recipes_of`, as `Front2Program` makes them), sorted by (owner,
    /// ordinal): the seam's `coroutine_recipe`. Kept past `done` (a later instance's state of the
    /// same block is laid from it); a few words a block.
    recipes: Vec<crate::front2::coroutine_recipes::RecipeRow>,
    /// Where the process starts (front2 start.rs `Entry2`), decided by [`LazyProgram::decide_start`]
    /// (program.rs `start_of`, the one start rule): the seam's `rust_start`. `None` until then.
    start: Option<crate::front2::start::Entry2>,
    /// The seam's own lang answers ([`SEAM_LANGS`]), looked up when the program is made.
    langs: [(LangItem, Option<ItemKey>); SEAM_LANGS.len()],
    /// The program's entry row: set by the first `check_one` of the key given as the entry.
    entry_key: Option<ItemKey>,
    projection_why: RefCell<Option<Box<str>>>,
    /// What the instance questions' worlds asked and found unmade (the seam's `make_asked`).
    asked: RefCell<Vec<crate::front2::world_items::Fill>>,
    /// What the instance questions' worlds could not answer and no fill makes (a refused
    /// candidate impl, by name): `make_asked`'s refusal when no fill is left (rule 19).
    asked_gaps: RefCell<Vec<crate::front2::world_items::Gap>>,
    /// Each crate's `#[define_opaque]` definers, read once per crate (tait.rs `Definers`).
    definers: crate::front2::tait::Definers,
    /// Each internal-symbol declaration bound to its definition once (front_end.rs
    /// `InternalBindings`; the rule is seam_rules.rs's, shared with the whole program).
    internal_bindings: RefCell<front_end::InternalBindings>,
    /// The program owner and any explicitly injected runtime shims, in crate order.
    export_roots: CapVec<usize>,
    /// Explicitly injected host runtime shim crate indices (empty by default; `[shim_idx]` for
    /// self-compiled proc-macros) whose strong `#[no_mangle]` / `#[export_name]` exports
    /// take precedence over non-override crates in [`crate::front2::export_shim::bound_in`].
    export_override_crates: CapVec<usize>,
    /// Each foreign declaration bound to a same-program Rust export (or cached as external C
    /// `None`) once per program (front_end.rs `ExportBindings`).
    export_bindings: RefCell<front_end::ExportBindings>,
    /// Per-program memoization cache for `caller_site`, `def_site`, and macro expansion
    /// placement (seam_rules.rs `SiteCache`).
    site_cache: RefCell<seam_rules::SiteCache<'n>>,
    /// Each crate's members keyed as their containers' heads key them, made the first time a
    /// key of the crate is asked that the key map and targeted container probes do not know
    /// (lazy/locate.rs).
    member_rows: RefCell<Map<usize, locate::MemberIndex<'n>, foldhash::fast::FixedState>>,
    /// Retain the immutable complete index after the first shared lookup. Subsequent
    /// member resolutions need no shard lock, even after shared cache saturation.
    shared_members: RefCell<Map<usize, locate::SharedIndex, foldhash::fast::FixedState>>,
    opaque_owners: opaque::Owners,
    /// Inactive inference caches. The current crate's cache lives in Store so
    /// check::RoundCx can replay reads and roll back incomplete rounds.
    facts_by_crate: Map<usize, tc::infer::FactCache, foldhash::fast::FixedState>,
    free_live: CapVec<u32>,
    /// Per-crate targeted member index over `#[lang]` containers alone, built lazily before
    /// falling back to a full crate-wide `member_rows` scan so `core`/`std` lang trait methods
    /// (e.g. `PartialEq::eq` in `assert_eq!`) resolve in O(lang items) with zero `each_item` scan.
    lang_member_rows: RefCell<Map<usize, locate::MemberIndex<'n>, foldhash::fast::FixedState>>,
    /// Per-crate cache of body-local item derivation chains built once on the first unhinted
    /// `locate_local` miss in a crate (lazy/locate.rs), turning repeated O(crate_fns) lex-scans
    /// into O(1) lookups.
    local_rows: Map<usize, locate::LocalIndex<'n>, foldhash::fast::FixedState>,
    /// Monomorphized specializations of generic `inline for` functions (`FrontEnd::specialized_row`,
    /// `FrontEnd::specialize_inline_for`), created on demand per `(orig, concrete_args)`.
    inline_for_specs: CapVec<crate::front2::inline_for::SpecRow>,
    /// Prebuilt fixed spelling table reused by every `in_world` query (ground-type trait
    /// selection/normalization never resolves written body paths, avoiding O(names) HashMap
    /// rebuilds on every query).
    fixed_spell: Spelling<'static>,
    /// Append-only scan cursors into `self.store.tys.nodes()` for `adt_rows` and `body_objects`,
    /// preventing O(N^2) prefix rescans across checked bodies.
    adt_scanned_tys: usize,
    object_scanned_tys: usize,
    /// Published once so the program, seed and verified-text readers see the same cache.
    shared: std::sync::Arc<SharedFrontSlot>,
    /// Reusable import cache for [`shared::SharedLazyFront`] frozen-head imports in `make_want`.
    shared_import_cache: RefCell<Option<crate::front2::tables::head::FrozenImportCache<'n>>>,
    /// Optional monotonic clock attached via [`Self::set_clock`] for per-subphase `check_one` telemetry.
    clock: Option<blaze_core::wait::Monotonic>,
    /// Per-subphase timings recorded by the most recent `check_one_key_by` call.
    last_check_timings: crate::seam::CheckTimings,
    counts: LazyCounts,
}

impl<'n, S: NamesSource<'n>> LazyProgram<'n, S> {
    /// Supply the compiled image for these names before asking for bodies.
    pub(crate) fn attach_world(&mut self, world: WorldBridge<'n>) {
        self.world = Some(world);
    }

    pub(crate) fn world(&self) -> Option<&WorldBridge<'n>> {
        self.world.as_ref()
    }
}

impl<'n> LazyProgram<'n> {
    /// Over the names this command solved: `entry` is the key of the fn the process starts at
    /// (`main`, or the exported entry), which nothing here lowers until `check_one` asks it.
    /// `alloc` is `'static` because the head store's tables are (`Store::new`).
    pub fn new(
        names: &'n Names<'n>,
        frame: &'n crate::front2::locals::LocalSources,
        user: &[SourceFile<'_>],
        entry: Option<ItemKey>,
    ) -> Result<LazyProgram<'n>, Front2Refusal> {
        let front = Front2::new(names, frame, user).map_err(Front2Refusal::Front)?;
        Self::over(front, entry, false)
    }
}

impl<'n> LazyProgram<'n, &'n crate::front2::source::Records<'n>> {
    /// Over each crate's records: `Front2::from_records` reads only the lang rows of
    /// `lang_crates`; every other crate's names record is opened on the first question about
    /// it. What a record could not answer is in `records.errors()`: the CALLER reads it after
    /// each `check_one` (the seam has no source), and a body checked over a log that is not
    /// empty is void.
    pub fn from_records(
        records: &'n crate::front2::source::Records<'n>,
        frame: &'n crate::front2::locals::LocalSources,
        lang_crates: &[usize],
        entry: Option<ItemKey>,
    ) -> Result<LazyProgram<'n, &'n crate::front2::source::Records<'n>>, Front2Refusal> {
        let front =
            Front2::from_records(records, frame, lang_crates).map_err(Front2Refusal::Front)?;
        Self::over(front, entry, true)
    }

    /// The run's sources a body's macro calls expand with (the crate's environment, texts and
    /// proc-macro runner: [`crate::front2::body_host::BodySources`]), set once by the maker
    /// before any body, as `ProjectWorld::set_body_sources`; until then every body `env!`,
    /// include and proc macro is refused by name.
    pub(crate) fn set_body_sources(
        &mut self,
        sources: &'n dyn crate::front2::body_host::BodySources,
    ) {
        self.store.sources = Some(sources);
    }
}

/// Both lazy constructors place the program owner at crate zero. The lang-item index
/// can also see unlinked sysroot crates, including bstd for a `#![no_std]` dependency.
/// Only the owner and the sorted, unique explicit shims seed the link walk.
fn export_roots(crate_count: usize, shims: &[usize]) -> CapVec<usize> {
    {
        let mut roots = CapVec::with_capacity(1 + shims.len());
        if crate_count != 0 && shims.first() != Some(&0) {
            roots.push(0);
        }
        roots.extend_from_slice(shims);
        roots
    }
}

impl<'n, S: PositionSource<'n>> LazyProgram<'n, S> {
    fn over(
        front: Front2<'n, S>,
        entry: Option<ItemKey>,
        seeded_heads: bool,
    ) -> Result<LazyProgram<'n, S>, Front2Refusal>
    where
        S: 'n,
    {
        let sized = front.index.lang("sized");
        let pointers = super::super::receiver::Pointers::find(&front.index, front.resolver);
        let mut store = Store::new(sized, front.frame);
        store.pointers = pointers;
        let prepared = front.frame.prepares();
        store.prepared = Some(prepared);
        let shared_slot = std::sync::Arc::new(SharedFrontSlot::new());
        let buckets = if seeded_heads {
            let scope = { <[_]>::to_vec(front.index.scope()) };
            let consts = LazyConsts {
                names: front.names,
                scope,
                index: RefCell::new(None),
                prepared,
                bucket_index: RefCell::new(None),
                cached_bits: RefCell::new(CapMap::with_hasher(
                    foldhash::fast::FixedState::with_seed(0),
                )),
                shared: shared_slot.clone(),
            };
            let seed = std::rc::Rc::new(LazySeed {
                names: front.names,
                sized,
                pointers,
                frame: front.frame,
                state: RefCell::new(None),
                import_cache: RefCell::new(None),
                consts,
                shared: shared_slot.clone(),
            });
            store.seeds = Some(crate::front2::tables::seeds::Heads::Shared(seed));
            store.seed_on_ensure = false;
            Some(Buckets::for_source_in(front.names, &front.index))
        } else {
            None
        };
        let mut langs = [(LangItem::Drop, None); SEAM_LANGS.len()];
        for (slot, item) in langs.iter_mut().zip(SEAM_LANGS) {
            // As `lang_of` in program.rs, over any source.
            let found = super::super::langs::find(&front.index, front.resolver, item)
                .map_err(|why| Front2Refusal::Lang { item, why })?;
            *slot = (item, found.map(checker_of));
        }
        let export_roots = export_roots(front.names.crate_count(), &[]);
        Ok(LazyProgram {
            front,
            store,
            buckets,
            consts: Consts::new(),
            prepared,
            world: None,
            lowerings: Default::default(),
            #[cfg(test)]
            refork: None,
            rows: Rows::new(),
            live: CapVec::new(),
            const_values: CapVec::new(),
            statics: crate::front2::statics::Statics {
                values: Vec::new(),
                kinds: Vec::new(),
                foreign: Vec::new(),
            },
            objects: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            recipes: Vec::new(),
            start: None,
            langs,
            entry_key: entry,
            projection_why: RefCell::new(None),
            asked: RefCell::new(Vec::new()),
            asked_gaps: RefCell::new(Vec::new()),
            definers: crate::front2::tait::Definers::new(),
            internal_bindings: RefCell::new(front_end::InternalBindings::new()),
            export_roots,
            export_override_crates: CapVec::new(),
            export_bindings: RefCell::new(front_end::ExportBindings::new()),
            site_cache: RefCell::new(seam_rules::SiteCache::new()),
            member_rows: RefCell::new(Map::with_hasher(foldhash::fast::FixedState::default())),
            shared_members: RefCell::new(Map::with_hasher(foldhash::fast::FixedState::default())),
            opaque_owners: opaque::Owners::new(),
            facts_by_crate: Map::with_hasher(foldhash::fast::FixedState::default()),
            free_live: CapVec::new(),
            lang_member_rows: RefCell::new(Map::with_hasher(foldhash::fast::FixedState::default())),
            local_rows: Map::with_hasher(foldhash::fast::FixedState::default()),
            inline_for_specs: CapVec::new(),
            fixed_spell: Spelling::fixed(),
            adt_scanned_tys: 0,
            object_scanned_tys: 0,
            shared: shared_slot,
            shared_import_cache: RefCell::new(None),
            clock: None,
            last_check_timings: crate::seam::CheckTimings::default(),
            counts: LazyCounts::default(),
        })
    }

    /// Registers explicitly injected host runtime shim crates whose strong `#[no_mangle]` /
    /// `#[export_name]` exports take precedence over non-override crates during same-program
    /// export binding. Replaces the previous shims and their link roots.
    /// Must be called before any body is checked; resets cached export bindings.
    pub fn set_export_override_crates(&mut self, crates: &[usize]) {
        self.export_override_crates.clear();
        {
            self.export_override_crates.extend_from_slice(crates);
        }
        self.export_override_crates.sort_unstable();
        dedup_sorted(&mut self.export_override_crates);
        self.export_roots =
            export_roots(self.front.names.crate_count(), self.export_override_crates.as_slice());
        self.export_bindings.get_mut().clear_cache();
    }

    /// Attaches a command-scoped [`SharedLazyFrontHandle`] cache shared across parallel export
    /// workers and worker epochs. Idempotent: subsequent calls after the first are no-ops.
    pub fn attach_shared(&self, shared: &SharedLazyFrontHandle) {
        self.shared.get_or_init(|| shared.clone());
    }

    /// Returns a cloned handle to the attached command-scoped [`shared::SharedLazyFront`], if any.
    #[inline]
    pub(super) fn shared(&self) -> Option<SharedLazyFrontHandle> {
        self.shared.get().cloned()
    }

    /// Returns `(live_bodies, store_ty_nodes)` currently retained in this [`LazyProgram`], used by
    /// parallel export workers to bound per-worker heap RSS via clean epoch resets while
    /// [`shared::SharedLazyFront`] retains shared heads, constants, member indexes, and typed data.
    pub fn worker_epoch_load(&self) -> (usize, usize) {
        (usize::try_from(self.counts.live).unwrap_or(usize::MAX), self.store.tys.view().len())
    }

    /// How many statics and object tables (supertraits included) the bodies checked so far
    /// made: for the tests (front2_lazy_data.rs).
    pub fn data_counts(&self) -> (usize, usize) {
        (self.statics.kinds.len(), self.objects.len())
    }

    /// Attaches a monotonic clock for per-subphase `check_one` timing telemetry.
    pub(crate) fn set_clock(&mut self, clock: blaze_core::wait::Monotonic) {
        self.clock = Some(clock);
    }

    /// Drains the subphase timings recorded by the most recent `check_one` call.
    pub(crate) fn take_check_timings(&mut self) -> crate::seam::CheckTimings {
        core::mem::take(&mut self.last_check_timings)
    }

    /// What the program did so far.
    pub fn counts(&self) -> LazyCounts {
        self.counts
    }

    /// For a block-local fn or static (`LibKey::INNER` set), lazily locates its enclosing body if
    /// needed and returns `(krate, text)` when its text mentions both `linkage` and an export
    /// attribute (`no_mangle` / `export_name`).
    pub(crate) fn local_weak_export_text(&mut self, key: ItemKey) -> Option<(usize, &str)> {
        if key.0.to_be_bytes().get(8).map_or(true, |&b| b & LibKey::INNER == 0) {
            return None;
        }
        if self.store.locals.head(key).is_none() && !self.store.fns.contains_key(&key) {
            if self.locate(key).is_err() {
                return None;
            }
        }
        let (lib, text) = if let Some(local) = self.store.locals.head(key) {
            (local.lib, local.text)
        } else {
            let head = self.store.fns.get(&key)?;
            (head.lib, head.text)
        };
        if !lib.is_inner() {
            return None;
        }
        if !text.contains("linkage")
            || !(text.contains("no_mangle") || text.contains("export_name"))
        {
            return None;
        }
        let krate = self.front.names.crate_of(lib)?;
        Some((krate, text))
    }

    /// The checker's records over this program's parts: one borrow, as `const_at` makes them.
    fn records(&mut self, consts: bool) -> Records<'_, 'n, S> {
        Records {
            names: self.front.names,
            keys: &mut self.front.keys,
            index: &self.front.index,
            store: &mut self.store,
            buckets: &mut self.buckets,
            order: BuildOrder::AsAsked,
            consts: if consts { Some((&mut self.consts, self.prepared)) } else { None },
        }
    }

    /// Row `i`'s live body, `None` when none is made or it was done.
    fn live_of(&self, i: usize) -> Option<&Live<'n>> {
        let slot = (*self.rows.cols.get(i).map(|row| &row.live)?)?;
        self.live.as_slice().get(usize::try_from(slot).ok()?)?.as_ref()
    }

    /// The live body of the fn `owner`, by key.
    fn live_by_key(&self, owner: ItemKey) -> Option<&Live<'n>> {
        self.live_of(self.rows.index_of(owner)?)
    }

    /// A lang item of [`SEAM_LANGS`], as looked up when the program was made.
    fn made_lang(&self, item: LangItem) -> Option<ItemKey> {
        self.langs.iter().find(|(l, _)| *l == item).and_then(|(_, k)| *k)
    }

    /// If `key` is a synthetic generic `inline for` specialization key, returns the original
    /// generic function's key.
    fn spec_orig(&self, key: ItemKey) -> Option<ItemKey> {
        for s in self.inline_for_specs.iter() {
            if self.rows.cols.get(s.row).map(|row| &row.key).copied() == Some(key) {
                return Some(s.orig);
            }
        }
        None
    }
}

#[cfg(test)]
mod verified_bridge_tests {
    use super::{ItemKey, SharedFrontSlot, SharedLazyFrontHandle, shared};
    use crate::front2::tables::head::{VerifiedTextCache, VerifiedTextKey};

    #[test]
    fn late_bound_verified_texts_can_be_used_and_released() {
        let alloc = std::alloc::Global;
        let shared = SharedLazyFrontHandle::new_in(shared::SharedLazyFront::new(), alloc);
        let bridge = SharedFrontSlot::new();
        let key: VerifiedTextKey = (ItemKey(42), None, [0xAB; 32], 128, 0x1234_5678);

        assert!(!bridge.contains(key));
        bridge.insert(key);
        assert!(!bridge.contains(key));
        assert_eq!(SharedLazyFrontHandle::strong_count(&shared), 1);

        bridge.get_or_init(|| shared.clone());
        assert_eq!(SharedLazyFrontHandle::strong_count(&shared), 2);
        let other = SharedLazyFrontHandle::new(shared::SharedLazyFront::new());
        bridge.get_or_init(|| other.clone());
        assert_eq!(SharedLazyFrontHandle::strong_count(&shared), 2);

        assert!(!bridge.contains(key));
        bridge.insert(key);
        assert!(bridge.contains(key));

        assert!(!other.contains(key));
        drop(bridge);
        assert_eq!(SharedLazyFrontHandle::strong_count(&shared), 1);
    }
}
