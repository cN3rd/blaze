//! Reachability walk phase for standalone AOT `blaze build` (`--aot-experimental`):
//! deterministic LPT root seeding, serial-to-parallel reachability walk (`walk_remaining_parallel`),
//! proc-macro runner bridging for parallel workers, unbuilt-stub generation/reporting, and
//! [`run_export_walk_phase`] over [`WalkInputs`] and [`WalkState`].

use core::fmt;

use blaze_build::compiled_world::{
    AsyncShardFlusher, CrateIdx, DenseShardId, InRamShardWorld, LocalItemIdx, ShardPersistSink,
    ShardPhase,
};
use blaze_code::record::Symbol as CodeSymbol;
use blaze_export::{Entry, InitStatic};
use blaze_ladder::body_ids::{self, BodyIds as _, LIR_STUB_MAGIC, RowKind, Scratch, Stepped, Walk};
use blaze_ladder::code_records::{
    CodeClass, CodeKey, Declared, EntryError, EntryView, ForeignStatic, InstanceNames, StoreError,
    entry_under,
};
use blaze_ladder::front2::program::lazy::SharedLazyFrontHandle;
use blaze_ladder::run::RunError;
use blaze_ladder::run::closure::SharedTyping;
use blaze_ladder::run::make_one::export_lto::{
    ExportLtoMachine, LtoProducerId, prepare_built_lir_in_place,
};
use blaze_ladder::run::make_one::{EmitMode, MOST_WALKED, Maker, RecordsProgram, Typing};
use blaze_ladder::run::special::{EntryForm, Roots};
use std::vec::Vec;
use blaze_run::guarded::GuardedVec;
use blaze_tier::record::{Declare, DeclaredKind, Declares, declare, encode, seal};
use blaze_typeck::ItemKey;
use foldhash::fast::FixedState;
use hashbrown::HashMap as Map;
use std::io::Write;

use crate::code_pool::{
    BatchWalkBegin, BatchWalkConfig, BatchWalkHost, CodePool, CompileError, CompileOutcome,
    CompileRequest, CompileSuccess, DepBodyIrPool, DepBodyIrRecord, DepBodyIrWriteback,
    FailurePolicy, LirKeySpec, RunCratesSource, SerialMaker, WalkFailureCollector, WalkProgress,
    format_item_short_label,
};
use crate::compile_stats::CompileTopStats;
use crate::phases::Phases;
use crate::{CliError, run_names};
use blaze_cli_store_ops::code_store::HomeCodeStore;

use super::assemble::{build_crate_name_map, crate_of_item, format_symbol_name_fast};
use super::error::{ExportCliError, box_err, owned_fmt};
use super::report_build_activity;
use super::walk_cache::{
    DeferredVerifyMaker, ExportPutFlusher, LazyVerifyMaker, LirOnlyCodeStore, RowOutcome,
    WalkEdgeRecorder, checkpoint_export_roots, cold_flight_key, flush_dep_body_ir_puts,
    flush_worker_typed_batches, found_outcome, lir_key_ctx_for, record_verified_any,
    record_verified_made, set_row_lir_key, step_row_serial_with_edges,
};

/// Cold misses handled serially before spinning up parallel codegen workers so warm no-op builds
/// and single-function edits pay zero worker/frame startup overhead.
pub(super) const EXPORT_PAR_MIN_MISSES: usize = 4;

/// Bounded number of newly staged `CodeRecord` / `BLZLIR02` puts accumulated during
/// `walk_remaining_parallel` before committing `Lent` so mid-walk cancellation, deadline, or
/// panic never discards minutes of freshly compiled records (Rule 18).
pub(super) const EXPORT_PUT_FLUSH_BATCH: usize = 4096;

/// The process signal and the command's own scope/deadline are independent.
/// Check both before taking ownership of a pending row or publishing a root.
pub(super) fn check_walk_live() -> Result<(), CliError> {
    crate::check_cancelled()
}

/// Immediately reports every [`RowOutcome::UnbuiltStub`] in `outcomes[start..]` on `err`,
/// naming its walk row, formatted Rust symbol name, and exact stub reason from its relro payload.
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "reports unbuilt stub rows with formatted symbol names over walk, maker, records, crate list, err stream, and heap"
)]
pub(super) fn report_unbuilt_stubs<'n, G, T>(
    walk: &Walk,
    outcomes: &[RowOutcome],
    start: usize,
    maker: &Maker<'n, G, T>,
    records: &'n blaze_ladder::front2::source::Records<'n>,
    list: &blaze_world::crate_list::CrateList<'_>,
    err: &mut (dyn Write + Send),
    watch: &dyn blaze_cli_core::status::Watch,
    heap: std::alloc::Global,
) -> Result<(), CliError>
where
    G: blaze_ladder::body_ids::Grant,
    T: Typing<RecordsProgram<'n>>,
{
    let Some(slice) = outcomes.get(start..) else {
        return Ok(());
    };
    if !slice.iter().any(|o| matches!(o, RowOutcome::UnbuiltStub(_))) {
        return Ok(());
    }
    watch.see(blaze_cli_core::status::Step::Says);
    let crate_names = build_crate_name_map(list, std::alloc::Global);
    let spellings = elsa::FrozenVec::new();
    let mut sym_name_buf = String::new();
    let mut item_paths: Map<ItemKey, Option<&str>, FixedState, std::alloc::Global> =
        Map::with_capacity_and_hasher_in(16, FixedState::default(), std::alloc::Global);
    let alloc = std::alloc::Global;
    let mut lib_paths = {
        hashbrown::HashMap::with_capacity_and_hasher(16, foldhash::fast::FixedState::default())
    };
    for (offset, outcome) in slice.iter().enumerate() {
        let RowOutcome::UnbuiltStub(bytes) = outcome else {
            continue;
        };
        let row = start + offset;
        let reason = crate::unbuilt_stub::reason(bytes.as_slice());
        let name = format_symbol_name_fast(
            walk.symbol(row),
            walk.tabled(row),
            walk.name(row),
            maker,
            records,
            &crate_names,
            &mut item_paths,
            &mut lib_paths,
            &mut sym_name_buf,
            &spellings,
        );
        writeln!(err, "error: unbuilt stub [row {row}] `{name}`: {reason}").map_err(|why| {
            box_err(
                ExportCliError::Walk {
                    symbol: walk.symbol(row).0,
                    shown: owned_fmt(
                        format_args!("writing unbuilt stub report: {why}"),
                        std::alloc::Global,
                    ),
                },
                heap,
            )
        })?;
    }
    Ok(())
}

/// Builds the unbuilt-function trap stub ([`crate::unbuilt_stub`]) for `symbol` printing
/// `message`. Formatting and `CodeRecord` construction are local to this call.
pub(super) fn make_unbuilt_stub_record(
    arch: blaze_emit::Arch,
    symbol: CodeSymbol,
    message: fmt::Arguments<'_>,
    heap: std::alloc::Global,
) -> Result<Vec<u8>, ExportCliError> {
    let formatted = std::fmt::format(core::format_args!("{message}"));
    let sealed = crate::unbuilt_stub::record(arch, formatted.as_str()).map_err(|why| ExportCliError::Materialize {
        symbol: symbol.0,
        shown: owned_fmt(format_args!("unbuilt stub seal: {why}"), std::alloc::Global),
    })?;
    let mut out = Vec::new();
    blaze_tier::record::encode(&sealed, &mut out);
    Ok(out)
}

/// Maps `blaze_ladder::run::special::Roots` to `blaze_export::Entry`.
pub(super) fn entry_of_roots(roots: &Roots) -> Entry {
    if let Some(shim) = roots.shim() {
        return Entry::LangStart { lang_start: shim.lang_start.symbol, main: shim.main.symbol };
    }
    match roots.form {
        EntryForm::Unit => Entry::RustMain { main: roots.entry },
        EntryForm::CMain | EntryForm::Comptime => Entry::CMain { main: roots.entry },
        EntryForm::Hosted => Entry::Hosted { start: roots.entry },
    }
}

// Finishing a row discovers more rows. Sorting the outcome table afterwards is
// too late: a race would already have assigned different indices to callees.
// Admit in walk order up to a fixed lookahead, then retire one row at a time.
// At the discovery frontier retire until another row becomes available. Neither
// decision depends on the number of workers or which inbox completed first.
pub(super) const WALK_LOOKAHEAD: usize =
    crate::code_pool::MAX_WORKERS * crate::code_pool::PER_WORKER_IN_FLIGHT;

enum WalkSlot<P, T> {
    Inline,
    Worker(P, Option<T>),
}

struct WalkWindow<P, T> {
    first: usize,
    slots: std::collections::VecDeque<WalkSlot<P, T>>,
}

impl<P, T> WalkWindow<P, T> {
    fn new(first: usize, alloc: std::alloc::Global) -> Self {
        Self { first, slots: std::collections::VecDeque::new() }
    }

    fn limit(&self, discovered: usize) -> usize {
        discovered.min(self.first.saturating_add(WALK_LOOKAHEAD))
    }

    fn admit(&mut self, slot: WalkSlot<P, T>) {
        self.slots.push_back(slot);
    }

    fn complete(&mut self, row: usize, value: T) -> Result<(), usize> {
        let offset = row.checked_sub(self.first).ok_or(row)?;
        let Some(WalkSlot::Worker(_, result)) = self.slots.get_mut(offset) else {
            return Err(row);
        };
        if result.is_some() {
            return Err(row);
        }
        *result = Some(value);
        Ok(())
    }

    fn take_ready(&mut self, discovered: usize) -> Option<(P, T)> {
        loop {
            match self.slots.front()? {
                WalkSlot::Inline => {}
                WalkSlot::Worker(_, None) => return None,
                WalkSlot::Worker(_, Some(_)) => {
                    if self.first + self.slots.len() < self.limit(discovered) {
                        return None;
                    }
                }
            }
            self.first += 1;
            if let Some(WalkSlot::Worker(pending, Some(done))) = self.slots.pop_front() {
                return Some((pending, done));
            }
        }
    }

    // The pool has closed its inboxes. Return even the rows whose output
    // arrived before cancellation, without accepting their bytes or edges.
    fn cancel(&mut self, mut abandon: impl FnMut(P)) {
        while let Some(slot) = self.slots.pop_front() {
            if let WalkSlot::Worker(pending, _) = slot {
                abandon(pending);
            }
        }
    }
}

type WalkCompletion = CompileOutcome<crate::engine_body_record::WorkerTypedBatch>;

// Walk::begin expands a hit immediately. Behind an outstanding row, retain
// the lookup for ordered retirement instead. The actual store still resolves
// the pointer and LIR pairing, and a dangling pointer remains a hard error.
struct OrderedLookup<'a> {
    store: &'a mut dyn blaze_ladder::code_records::CodeStore,
    target: core::cell::Cell<Option<CodeKey>>,
    inline_edges: core::cell::Cell<bool>,
}

impl blaze_ladder::code_records::CodeStore for OrderedLookup<'_> {
    fn pointed(&self, key: CodeKey) -> Result<Option<CodeKey>, StoreError> {
        // Only the first probe of begin_from_cached_edges may expand in place.
        if self.inline_edges.replace(false) {
            return self.store.pointed(key);
        }
        self.target.set(self.store.pointed(key)?);
        // Walk will ask get(key). Resolve the captured target there.
        Ok(None)
    }

    fn get(&self, key: CodeKey) -> Result<Option<&[u8]>, StoreError> {
        let under = self.target.get().unwrap_or(key);
        if self.store.get(under)?.is_some() {
            self.target.set(Some(under));
        } else if under != key {
            return Err(StoreError::Failed { key, what: "walk pointer has no content entry" });
        } else {
            self.target.set(None);
        }
        // Leave the row Pending. Its target is verified before any make.
        Ok(None)
    }

    fn put(&mut self, class: CodeClass, key: CodeKey, bytes: &[u8]) -> Result<(), StoreError> {
        self.store.put(class, key, bytes)
    }

    fn point(
        &mut self,
        class: CodeClass,
        key: CodeKey,
        content: CodeKey,
    ) -> Result<(), StoreError> {
        self.store.point(class, key, content)
    }
}

// Reproduce the serial edge-cache order even when an earlier miss delayed a hit.
struct RetiredForm<'a>(Option<body_ids::CallEdges<'a>>);

impl body_ids::Form for RetiredForm<'_> {
    fn code_entry<'e>(
        &self,
        store: &'e dyn blaze_ladder::code_records::CodeStore,
        under: CodeKey,
        bytes: &'e [u8],
    ) -> Result<Option<EntryView<'e>>, EntryError> {
        if self.0.is_some() {
            return Ok(None);
        }
        body_ids::Form::code_entry(&body_ids::EntryForm, store, under, bytes)
    }

    fn declared(&self, bytes: &[u8], out: &mut body_ids::DeclaredList) -> Result<(), EntryError> {
        let Some(edges) = self.0 else {
            return body_ids::Form::declared(&body_ids::EntryForm, bytes, out);
        };
        for index in 0..edges.callees_len() {
            let (item, name) =
                edges.callee(index).ok_or(EntryError::Truncated { what: "cached callee" })?;
            out.push(item, name);
        }
        for &item in edges.statics() {
            out.push_static(item);
        }
        for &item in edges.thread_locals() {
            out.push_thread_local(item);
        }
        Ok(())
    }
}

fn emitted_row(row: usize, symbol: [u8; 32], result: CompileSuccess) -> WalkCompletion {
    let content = match &result {
        CompileSuccess::Made(bytes) => blaze_ladder::code_records::content_key(bytes),
        CompileSuccess::VerifiedHit { under, .. } => *under,
    };
    WalkCompletion {
        row,
        symbol,
        content_key: Some(content),
        result: Ok(result),
        adopted_handoff: false,
        pending: None,
        lir_bytes: None,
        wave_calls: None,
        poly_artifact: None,
        built_lir_key: None,
        dep_body_ir: None,
        quotient_hits: 0,
        make_ns: 0,
        verify_ns: 0,
        sizes: None,
    }
}

impl<P> WalkWindow<P, WalkCompletion> {
    fn finish_row(
        &mut self,
        done: WalkCompletion,
        heap: std::alloc::Global,
    ) -> Result<(), CliError> {
        // A suite failure stops dispatch even behind a slow head. The pool
        // joins before cancel() abandons both this row and buffered successes.
        let symbol = done.symbol;
        let failed = |msg: fmt::Arguments<'_>| {
            box_err(
                ExportCliError::Walk { symbol, shown: owned_fmt(msg, std::alloc::Global) },
                heap,
            )
        };
        match &done.result {
            Err(CompileError::Fatal(why)) => return Err(failed(format_args!("{}", why.as_str()))),
            Err(CompileError::Panicked(why)) => {
                return Err(failed(format_args!("panicked: {}", why.as_str())));
            }
            Ok(_) | Err(CompileError::Refused(_)) => {}
        }
        check_walk_live()?;
        self.complete(done.row, done).map_err(|row| {
            failed(format_args!("duplicate or unknown worker completion for row {row}"))
        })
    }
}

#[cfg(test)]
mod window_tests {
    use super::{
        CompileError, CompileSuccess, WALK_LOOKAHEAD, WalkCompletion, WalkSlot, WalkWindow,
    };
    use blaze_ladder::code_records::{EntryView, content_key, make_getter_entry};

    fn completed(row: usize, bytes: &[u8]) -> WalkCompletion {
        let entry = (bytes).to_vec();
        super::emitted_row(row, content_key(bytes).0.0, CompileSuccess::Made(entry))
    }

    #[test]
    fn dense_walk_barrier_drains_tail_and_remounts_committed_shards() {
        use super::{
            AsyncShardFlusher, CrateIdx, DenseShardId, InRamShardWorld, LocalItemIdx,
            ShardPhase, WalkShardSink,
        };
        use crate::store::plain_place::{Facts, config, open};
        use blaze_build::compiled_world::ShardId;
        use blaze_cas::plain::{CommittedLend, Settings};
        use blaze_core::FileName;
        use blaze_core::sim::{Faults, Sim};

        let heap = std::alloc::Global;
        let config_for = |boot| {
            config(
                FileName::new("store").expect("dir"),
                &Settings::default(),
                Facts { boot: Some(boot), nonce: boot },
                std::alloc::Global,
            )
        };
        let lent = open(Sim::new(17, Faults::default()), config_for(1), std::alloc::Global)
            .expect("open shard store");
        let mut keys = {
            let alloc = *lent.alloc();
            std::vec::Vec::new()
        };
        let world = InRamShardWorld::new_in(&[1, 1], 2, std::alloc::Global).expect("world");
        let driver = AsyncShardFlusher::new(world, WalkShardSink { lent: &lent, keys: &mut keys });
        let mut driver = driver;
        let item = LocalItemIdx(0);
        for krate in [CrateIdx(1), CrateIdx(0)] {
            let name: &[u8] = if krate.0 == 1 { b"callee" } else { b"caller" };
            driver.insert(krate, item, ShardPhase::Heads, name).expect("head");
            driver.insert(krate, item, ShardPhase::Bodies, b"body").expect("body");
            driver.insert(krate, item, ShardPhase::Lower, b"lir").expect("lower");
            driver.insert(krate, item, ShardPhase::Code, b"entry").expect("code");
        }
        // The barrier returns any step error with its shard address.
        let submitted = matches!(driver.step(), Ok(true));
        let synced = driver.finish_and_sync();
        assert_eq!(synced.expect("barrier").shards, 2);
        assert!(submitted);
        assert_eq!(keys.len(), 2);
        // Reopen after a simulated power cut, without a later commit that
        // might mask an unsynced shard payload or a private arena hit.
        let mut disk = lent.into_store().into_driver();
        disk.crash();
        let lent = open(disk, config_for(2), std::alloc::Global).expect("reopen shard store");
        let mut mounted = InRamShardWorld::new_in(&[1, 1], 2, std::alloc::Global).expect("reader");
        for (key, krate) in keys.iter().zip([CrateIdx(1), CrateIdx(0)]) {
            let CommittedLend::Found(frame) = lent.get_committed(key).expect("committed read")
            else {
                panic!("shard missing after barrier");
            };
            assert!(blaze_keyed::kind::ReservedTag::Drive.is(frame.tag));
            mounted
                .mount(DenseShardId { krate, shard: ShardId(0) }, key.0, frame.bytes)
                .expect("authenticated frame");
        }
        assert_eq!(mounted.heads_by_idx(CrateIdx(1), item), Some(b"callee".as_slice()));
        assert_eq!(mounted.bodies_by_idx(CrateIdx(0), item), Some(b"body".as_slice()));
        assert_eq!(mounted.lower_by_idx(CrateIdx(1), item), Some(b"lir".as_slice()));
        assert_eq!(mounted.code_by_idx(CrateIdx(0), item), Some(b"entry".as_slice()));
        assert!(mounted.queue().is_empty());
        let reader =
            AsyncShardFlusher::new(mounted, WalkShardSink { lent: &lent, keys: &mut keys });
        assert_eq!(reader.finish_and_sync().expect("clean mounts").shards, 0);
    }

    #[test]
    fn later_cache_hits_wait_for_the_earlier_worker() {
        use blaze_ladder::code_records::{CodeClass, CodeStore, MemoryStore};
        let alloc = std::alloc::Global;
        let key = content_key(b"instance");
        for under in [key, content_key(b"record")] {
            let mut store = MemoryStore::new_in(alloc);
            store.put(CodeClass::Program, under, b"record").expect("record");
            if key != under {
                store.point(CodeClass::Program, key, under).expect("pointer");
            }
            let lookup = super::OrderedLookup {
                store: &mut store,
                target: core::cell::Cell::new(None),
                inline_edges: core::cell::Cell::new(false),
            };
            assert_eq!(lookup.pointed(key).expect("probe"), None);
            assert_eq!(lookup.get(key).expect("delay"), None);
            let mut window = WalkWindow::new(0, alloc);
            window.admit(WalkSlot::Worker(0, None));
            window.admit(WalkSlot::Worker(1, lookup.target.get()));
            assert!(window.take_ready(2).is_none());
            window.complete(0, key).expect("first row");
            assert_eq!(window.take_ready(2), Some((0, key)));
            assert_eq!(window.take_ready(2), Some((1, under)));
        }
    }

    #[test]
    fn frontend_failure_or_scope_cancellation_abandons_buffered_emit() {
        let heap = std::alloc::Global;
        let isa = blaze_emit::Isa {
            arch: blaze_emit::Arch::X86_64,
            os: blaze_emit::Os::Linux,
            lse: false,
        };
        let emitted = make_getter_entry(isa, std::alloc::Global).expect("emit");
        {
            let mut window = WalkWindow::new(0, std::alloc::Global);
            for row in 0..3 {
                window.admit(WalkSlot::Worker(row, None));
            }
            window.finish_row(completed(2, &emitted), heap).expect("buffer later row");
            assert!(window.take_ready(3).is_none());
            let mut next = completed(1, &emitted);
            next.result = Err(CompileError::Fatal(String::from("missing dependency")));
            let err = window.finish_row(next, heap).expect_err("stop behind slow row");
            let message = std::fmt::format(core::format_args!("{err}"));
            assert!(message.as_str().contains("missing dependency"));
            drop(err);
            let mut abandoned = [0; 3];
            window.cancel(|row| abandoned[row] += 1);
            assert_eq!(abandoned, [1; 3]);
            assert!(window.take_ready(3).is_none());
        }
        let mut cancelled = WalkWindow::new(0, std::alloc::Global);
        for row in 0..3 {
            cancelled.admit(WalkSlot::Worker(row, None));
        }
        cancelled.complete(2, completed(2, &emitted)).expect("buffer later row");
        assert!(cancelled.take_ready(3).is_none());
        let mut abandoned = [0; 3];
        cancelled.cancel(|row| abandoned[row] += 1);
        assert_eq!(abandoned, [1; 3]);
        assert!(cancelled.take_ready(3).is_none());
    }

    #[test]
    fn dispatch_bounds_groups_and_orders_bodies_then_weight_then_row() {
        let alloc = std::alloc::Global;
        let mut single = crate::engine_check::BodyEmitScheduler::new(7, 1, alloc);
        assert!(single.admit(7, 7).is_empty());
        assert!(single.dispatch().is_none());
        assert_eq!(single.admit(7, 9), 7..8);
        single.push(7, false, 1, 7);
        assert_eq!(single.dispatch(), Some(7));
        assert_eq!(single.admit(8, 9), 8..9);

        let mut wide = crate::engine_check::BodyEmitScheduler::new(0, 64, alloc);
        let rows = wide.admit(0, 17);
        assert_eq!(rows, 0..16);
        for row in rows {
            let body = row >= 13;
            let weight = if body { usize::from(row != 13) } else { 100 + row };
            wide.push(row, body, weight, row);
        }
        for (at, expected) in [14, 15, 13].into_iter().chain((0..13).rev()).enumerate() {
            if at > 0 {
                assert!(wide.admit(at, 17).is_empty());
            }
            assert_eq!(wide.dispatch(), Some(expected));
        }
        assert!(wide.dispatch().is_none());
        assert_eq!(wide.admit(16, 17), 16..17);
    }

    #[test]
    fn ready_emit_runs_while_deferred_body_request_is_outstanding() {
        let alloc = std::alloc::Global;
        let isa = blaze_emit::Isa {
            arch: blaze_emit::Arch::X86_64,
            os: blaze_emit::Os::Linux,
            lse: false,
        };
        let mut dispatch = crate::engine_check::BodyEmitScheduler::new(0, 4, alloc);
        let mut window = WalkWindow::new(0, alloc);
        for row in dispatch.admit(0, 5) {
            if row == 1 {
                window.admit(WalkSlot::Inline);
            } else {
                window.admit(WalkSlot::Worker(row, None));
                dispatch.push(row, row == 0, row, row);
            }
        }
        let slow = dispatch.dispatch().expect("deferred body first");
        assert_eq!(slow, 0);
        for (opportunity, expected) in [(1, 3), (2, 2)] {
            assert!(dispatch.admit(opportunity, 5).is_empty());
            let ready = dispatch.dispatch().expect("ready instance");
            assert_eq!(ready, expected);
            let bytes = make_getter_entry(isa, alloc).expect("emit while slow row is outstanding");
            window.complete(ready, bytes).expect("buffer");
            assert!(window.take_ready(4).is_none());
        }
        assert!(dispatch.admit(3, 5).is_empty());
        assert!(dispatch.dispatch().is_none());
        window
            .complete(
                slow,
                blaze_ladder::tls_index::make_ender_entry(isa, alloc).expect("slow emit"),
            )
            .expect("complete");
        for expected in [0, 2, 3] {
            let (row, bytes) = window.take_ready(4).expect("canonical row");
            assert_eq!(row, expected);
            EntryView::read(&bytes).expect("code record");
        }
        assert_eq!(dispatch.admit(4, 5), 4..5);
    }

    #[test]
    fn worker_arrival_cannot_reorder_code_records_or_repeat_a_row() {
        let heap = std::alloc::Global;
        let alloc = std::alloc::Global;
        let isa = blaze_emit::Isa {
            arch: blaze_emit::Arch::X86_64,
            os: blaze_emit::Os::Linux,
            lse: false,
        };
        let getter = make_getter_entry(isa, alloc).expect("getter");
        let ender = blaze_ladder::tls_index::make_ender_entry(isa, alloc).expect("ender");
        let entries = [getter.as_slice(), ender.as_slice()];
        let keys = entries.map(content_key);
        assert_ne!(keys[0], keys[1]);
        for order in [[0, 1], [1, 0]] {
            let mut window = WalkWindow::new(7, alloc);
            window.admit(WalkSlot::Worker(keys[0], None));
            window.admit(WalkSlot::Inline);
            window.admit(WalkSlot::Worker(keys[1], None));
            let mut accepted = 0;
            for index in order {
                let row = 7 + 2 * index;
                window
                    .finish_row(completed(row, entries[index]), heap)
                    .expect("first completion");
                let error = window
                    .finish_row(completed(row, entries[index]), heap)
                    .expect_err("duplicate completion");
                let message = std::fmt::format(core::format_args!("{error}"));
                assert!(message.as_str().contains("duplicate or unknown worker completion"));
                drop(error);
                while let Some((key, done)) = window.take_ready(10) {
                    let Ok(CompileSuccess::Made(bytes)) = done.result else {
                        panic!("expected emitted code")
                    };
                    assert_eq!(key, keys[accepted]);
                    assert_eq!(bytes.as_slice(), entries[accepted]);
                    EntryView::read(&bytes).expect("complete code record");
                    accepted += 1;
                }
            }
            assert_eq!(accepted, 2);
            let error = window
                .finish_row(completed(7, entries[0]), heap)
                .expect_err("retired completion");
            let message = std::fmt::format(core::format_args!("{error}"));
            assert!(message.as_str().contains("duplicate or unknown worker completion"));
            drop(error);
            assert!(window.slots.is_empty());
        }
    }

    #[test]
    fn cancellation_discards_buffered_bytes_and_rejects_late_workers() {
        let mut window = WalkWindow::new(0, std::alloc::Global);
        window.admit(WalkSlot::Worker(0usize, None));
        window.admit(WalkSlot::Inline);
        window.admit(WalkSlot::Worker(2, None));
        assert_eq!(window.complete(1, [1; 32]), Err(1));
        assert_eq!(window.complete(3, [3; 32]), Err(3));
        window.complete(2, [42u8; 32]).expect("buffered");
        assert_eq!(window.take_ready(3), None);
        let mut abandoned = [0; 3];
        window.cancel(|row| abandoned[row] += 1);
        assert_eq!(abandoned, [1, 0, 1]);
        assert_eq!(window.complete(0, [7; 32]), Err(0));
        assert_eq!(window.take_ready(3), None);
    }

    #[test]
    fn discovered_callee_must_be_admitted_before_the_next_ready_head_retires() {
        let mut window = WalkWindow::new(7, std::alloc::Global);
        for row in 7..9 {
            window.admit(WalkSlot::Worker(row, None));
            window.complete(row, row).expect("ready");
        }
        assert_eq!(window.take_ready(9), Some((7, 7)));
        // Finishing row 7 discovered row 9.
        assert_eq!(window.take_ready(10), None);
        window.admit(WalkSlot::Inline);
        assert_eq!(window.take_ready(10), Some((8, 8)));
        assert_eq!(window.take_ready(10), None);
        assert!(window.slots.is_empty());
    }

    #[test]
    fn full_window_releases_capacity_while_last_worker_is_still_running() {
        let mut window = WalkWindow::new(0, std::alloc::Global);
        let discovered = WALK_LOOKAHEAD + 1;
        for row in 0..WALK_LOOKAHEAD {
            window.admit(WalkSlot::Worker(row, None));
        }
        for row in (1..WALK_LOOKAHEAD - 1).rev() {
            window.complete(row, row).expect("out of order");
        }
        assert_eq!(window.limit(discovered), WALK_LOOKAHEAD);
        assert_eq!(window.take_ready(discovered), None);
        window.complete(0, 0).expect("first");
        assert_eq!(window.take_ready(discovered), Some((0, 0)));
        assert_eq!(window.limit(discovered), discovered);
        window.admit(WalkSlot::Inline);
        for row in 1..WALK_LOOKAHEAD - 1 {
            assert_eq!(window.take_ready(discovered), Some((row, row)));
        }
        assert_eq!(window.take_ready(discovered), None);
        let last = WALK_LOOKAHEAD - 1;
        window.complete(last, last).expect("straggler");
        assert_eq!(window.take_ready(discovered), Some((last, last)));
        assert_eq!(window.take_ready(discovered), None);
        assert!(window.slots.is_empty());
    }
}

// Keep the bounded speculative window alive until the walk has joined. Sort by
// crate prefix and item, never by the order in which workers returned.
struct ReadyInstance {
    key: ItemKey,
    krate: CrateIdx,
    item: LocalItemIdx,
    product: crate::engine_check::EarlyProduct,
    taken: core::cell::Cell<bool>,
}

fn ready_instances(
    early: &mut crate::engine_check::EarlyEntry,
    heap: std::alloc::Global,
) -> std::vec::Vec<ReadyInstance> {
    let mut rows = {
        let alloc = std::alloc::Global;
        std::vec::Vec::new()
    };
    let mut collect = |key, result: &mut Option<crate::engine_check::EarlyCode>| {
        // A refusal still belongs to its exact order. Leave it there until
        // the normal walk proves that instance is actually demanded.
        match result.take() {
            Some(Ok(product)) => {
                rows.push(ReadyInstance {
                    key,
                    krate: CrateIdx(0),
                    item: LocalItemIdx(0),
                    product,
                    taken: core::cell::Cell::new(false),
                });
            }
            Some(Err(why)) => *result = Some(Err(why)),
            None => {}
        }
    };
    collect(early.item, &mut early.bytes);
    {
        let mut calls = early.calls.lock();
        for (&key, call) in calls.orders.iter_mut() {
            collect(key, &mut call.code);
        }
    }
    rows
}

fn index_instances(
    rows: &mut [ReadyInstance],
    heap: std::alloc::Global,
) -> Result<std::vec::Vec<u32>, CliError> {
    rows.sort_unstable_by(|a, b| {
        (a.key, a.product.name.as_slice()).cmp(&(b.key, b.product.name.as_slice()))
    });
    let mut counts = {
        let alloc = std::alloc::Global;
        std::vec::Vec::new()
    };
    let mut previous = None;
    let mut krate = CrateIdx(0);
    for row in rows {
        let prefix = row.key.0 >> 64;
        if previous != Some(prefix) {
            krate = CrateIdx(
                u32::try_from(counts.len())
                    .map_err(|_| CliError::Text { what: "walk shard crate index exceeds u32" })?,
            );
            {
                counts.push(0u32);
            }
            previous = Some(prefix);
        }
        row.krate = krate;
        let count = counts
            .last_mut()
            .ok_or_else(|| CliError::Text { what: "walk shard has no crate for instance" })?;
        row.item = LocalItemIdx(*count);
        *count = count
            .checked_add(1)
            .ok_or_else(|| CliError::Text { what: "walk shard item count exceeds u32" })?;
    }
    Ok(counts)
}

type WalkFlusher<'a, D> = AsyncShardFlusher<'a, std::alloc::Global, WalkShardSink<'a, D>>;

struct GuardedShards<'a, D: blaze_core::Driver>(Option<WalkFlusher<'a, D>>);

impl<'a, D: blaze_core::Driver> GuardedShards<'a, D> {
    fn into_flusher(mut self) -> WalkFlusher<'a, D> {
        self.0.take().expect("an active shard flusher")
    }
}

impl<D: blaze_core::Driver> Drop for GuardedShards<'_, D> {
    fn drop(&mut self) {
        // A walk that unwinds must still drain its accepted writes.
        if let Some(driver) = self.0.take() {
            if let Err(errors) = driver.finish_and_sync() {
                let _ = writeln!(std::io::stderr().lock(), "blaze: shard barrier during unwind: {errors:?}");
            }
        }
    }
}

fn instance_flusher<'r, D: blaze_core::Driver>(
    ready: &'r [ReadyInstance],
    counts: &[u32],
    sink: WalkShardSink<'r, D>,
    heap: std::alloc::Global,
) -> Result<GuardedShards<'r, D>, CliError> {
    // Each crate has at most one shard per row. Reserve the bounded
    // window before accepting any input, so insertion cannot block.
    let world = InRamShardWorld::new_in(counts, ready.len(), std::alloc::Global).map_err(|why| {
        box_err(
            ExportCliError::Walk {
                symbol: [0; 32],
                shown: owned_fmt(format_args!("cold instance world: {why:?}"), std::alloc::Global),
            },
            heap,
        )
    })?;
    let mut guarded = GuardedShards(Some(AsyncShardFlusher::new(world, sink)));
    for row in ready {
        let product = &row.product;
        // A make without portable LIR has an explicitly empty Lower slot.
        let lower = match &product.lower {
            Some(lir) => lir.as_slice(),
            None => &[],
        };
        for (phase, bytes) in [
            (ShardPhase::Heads, product.name.as_slice()),
            (ShardPhase::Bodies, product.body.as_slice()),
            (ShardPhase::Lower, lower),
            (ShardPhase::Code, product.code.as_slice()),
        ] {
            if let Err(why) = guarded.0.as_mut().expect("an active shard flusher").insert(row.krate, row.item, phase, bytes) {
                let barrier = guarded.into_flusher().finish_and_sync();
                return Err(box_err(
                    ExportCliError::Walk {
                        symbol: [0; 32],
                        shown: owned_fmt(
                            format_args!(
                                "cold instance {:?} {phase:?}: {why:?}, barrier: {barrier:?}",
                                row.key
                            ),
                            std::alloc::Global,
                        ),
                    },
                    heap,
                ));
            }
        }
    }
    Ok(guarded)
}

struct WalkShardSink<'a, D: blaze_core::Driver> {
    lent: &'a blaze_cas::plain::Lent<D, crate::store::plain_place::StoreAlloc>,
    keys: &'a mut std::vec::Vec<blaze_cas::Key>,
}

impl<D: blaze_core::Driver> ShardPersistSink for WalkShardSink<'_, D> {
    type Error = blaze_cas::plain::LentError;

    fn write(
        &mut self,
        _: DenseShardId,
        digest: blaze_ids::ContentId,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        let key = blaze_cas::Key(digest);
        // A mid-walk code checkpoint can flush the payload before sync().
        // Require durability from the first put through the root checkpoint.
        if self.keys.is_empty() {
            self.lent.set_commit_durability(blaze_cas::plain::CommitDurability::Full);
        }
        // Even an identical record can disappear under concurrent GC before
        // the root checkpoint. Refresh its lease before retaining the key.
        self.lent.refresh_parts(
            &key,
            blaze_cas::plain::Namespace::LOCAL,
            blaze_keyed::kind::ReservedTag::Drive.tag(),
            &[bytes],
        )?;
        {
            self.keys.push(key);
        }
        Ok(())
    }

    fn sync(&mut self) -> Result<(), Self::Error> {
        // Flush payloads under the command lease. Roots belong to the later
        // checkpoint, after tree validation and proc-macro shutdown.
        self.lent.flush_payloads_par(&blaze_cas::plain::Serial)?;
        Ok(())
    }
}

struct ExportWalkHost<'h, 'n, 'c, 'i, 'l, D: blaze_core::Driver> {
    early: Option<crate::engine_check::EmittedEntry>,
    ready: &'h [ReadyInstance],
    lent: &'h blaze_cas::plain::Lent<D, crate::store::plain_place::StoreAlloc>,
    made: std::vec::Vec<ReadyInstance>,
    made_keys: std::vec::Vec<blaze_cas::Key>,
    flushing: Option<GuardedShards<'h, D>>,
    start_row: usize,
    root_count: usize,
    used_parallel: bool,
    snapshot: &'h crate::store::StoreSnapshot,
    dep_air_pool: &'h DepBodyIrPool,
    shared_front: &'h SharedLazyFrontHandle,
    list: &'h blaze_world::crate_list::CrateList<'l>,
    ids: &'h crate::run_ids::RunIds<'i>,
    builder: &'h blaze_ladder::code_records::Builder,
    walk: &'h mut Walk,
    codes: &'h mut HomeCodeStore<'c, D>,
    row_lir_keys: &'h mut std::vec::Vec<Option<[u8; 32]>>,
    pending_typed_batches:
        &'h mut Vec<crate::engine_body_record::WorkerTypedBatch>,
    pending_body_ir_puts: &'h mut Vec<DepBodyIrRecord>,
    dep_typed_program: &'h mut std::vec::Vec<blaze_cas::Key>,
    dep_typed_toolchain: &'h mut std::vec::Vec<blaze_cas::Key>,
    maker: &'h mut SerialMaker<
        'n,
        crate::run_ids::Runnable,
        SharedTyping<crate::engine_body_record::StoreTyped<'n>>,
    >,
    verified: &'h mut crate::test_cache::VerifiedCache,
    edge_recorder: &'h mut WalkEdgeRecorder,
    scratch: &'h mut Scratch,
    made_buf: body_ids::EntryBuffer<'static>,
    outcomes: &'h mut std::vec::Vec<RowOutcome>,
    par_outcomes: std::vec::Vec<Option<RowOutcome>>,
    window: WalkWindow<body_ids::Pending, WalkCompletion>,
    dispatch: crate::engine_check::BodyEmitScheduler<CompileRequest<crate::run_ids::Runnable>>,
    worker_verify_ns: u64,
    worker_make_ns: u64,
    compiled: &'h mut usize,
    cached: &'h mut usize,
    unkeyed: &'h mut usize,
    stubs: &'h mut usize,
    failed: &'h mut usize,
    verify_ns: &'h mut u64,
    failure_policy: FailurePolicy,
    failures: &'h WalkFailureCollector,
    top_stats: Option<&'h mut CompileTopStats>,
    lto_lir_capture: Option<(ExportLtoMachine, LtoProducerId, EmitMode)>,
    put_flusher: ExportPutFlusher,
    heap: std::alloc::Global,
}

impl<D: blaze_core::Driver> ExportWalkHost<'_, '_, '_, '_, '_, D> {
    // Worker products move out of the retirement window only after the walk
    // accepts them. Bound their lifetime by the existing mid-walk checkpoint.
    fn flush_instances(&mut self) -> Result<(), CliError> {
        if self.made.is_empty() {
            return Ok(());
        }
        let counts = index_instances(&mut self.made, self.heap)?;
        let sink = WalkShardSink { lent: self.lent, keys: &mut self.made_keys };
        let synced = instance_flusher(&self.made, &counts, sink, self.heap)
            .map(|guard| guard.into_flusher().finish_and_sync());
        // A failed write may have partially committed. Never replay this batch
        // when the pool returns its error to the outer barrier.
        self.made.clear();
        synced?.map(|_| ()).map_err(|errors| {
            self.infra_error(format_args!("worker shard durability barrier: {errors:?}"))
        })
    }

    fn record_staged_puts(&mut self, added: usize) -> Result<(), CliError> {
        if self.put_flusher.unflushed_puts.saturating_add(added) >= EXPORT_PUT_FLUSH_BATCH {
            self.flush_instances()?;
        }
        self.put_flusher
            .record_and_maybe_flush(added, self.codes)
            .map(|_| ())
            .map_err(|why| box_err(ExportCliError::KeepCode(why), self.heap))
    }

    fn flush_staged_puts(&mut self) -> Result<(), CliError> {
        self.put_flusher
            .flush(self.codes)
            .map(|_| ())
            .map_err(|why| box_err(ExportCliError::KeepCode(why), self.heap))
    }
}

impl<D: blaze_core::Driver>
    BatchWalkHost<crate::run_ids::Runnable, crate::engine_body_record::WorkerTypedBatch>
    for ExportWalkHost<'_, '_, '_, '_, '_, D>
{
    type Error = CliError;

    fn total_rows(&self) -> usize {
        if self.used_parallel { self.window.limit(self.walk.len()) } else { self.walk.len() }
    }

    fn done_rows(&self) -> usize {
        (*self.compiled)
            .saturating_add(*self.cached)
            .saturating_add(*self.unkeyed)
            .saturating_add(*self.stubs)
            .saturating_add(*self.failed)

    }

    fn run_serial_row(&mut self, row: usize) -> Result<(), CliError> {
        check_walk_live()?;
        let tabled = self.walk.tabled(row);
        let symbol = self.walk.symbol(row);
        let kind = self.walk.kind(row);
        let proof = match self.ids.runnable(tabled) {
            Ok(proof) => proof,
            Err(why) => match self.failure_policy {
                FailurePolicy::KeepGoing => {
                    let mut label = crate::engine_status::Label::EMPTY;
                    format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                    let msg = std::fmt::format(core::format_args!("not runnable: {why}"));
                    self.failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                    *self.failed += 1;
                    {
                        self.outcomes.push(RowOutcome::Failed);
                    }
                    return Ok(());
                }
                FailurePolicy::FailFast => {
                    let krate = crate_of_item(self.list, tabled, std::alloc::Global);
                    return Err(box_err(
                        ExportCliError::NotChecked {
                            krate,
                            function: tabled,
                            symbol: symbol.0,
                            row,
                            reached: self.walk.len(),
                            compiled: *self.compiled,
                            cached: *self.cached,
                            why,
                        },
                        self.heap,
                    ));
                }
            },
        };
        let enclosers = crate::test_drive::suite_cache::local_enclosers_of(self.walk, row, tabled);
        let mut verify_maker = LazyVerifyMaker {
            maker: self.maker,
            shared: self.shared_front,
            enclosers: &enclosers,
            ids: self.ids,
            verified: self.verified,
            prepared: false,
            uncached_verifies: 0,
            verify_ns: 0,
            last_verified_closed: None,
        };
        let lir_only_instance = kind == RowKind::Instance
            && matches!(self.lto_lir_capture, Some((_, _, EmitMode::LirOnly)));
        let lir_key_ctx = lir_key_ctx_for(self.walk, row, self.ids, self.lto_lir_capture);
        let shared = std::alloc::Global;
        let step_unwound = crate::work::unwinding_msg(
            || {
                step_row_serial_with_edges(
                    self.walk,
                    row,
                    self.ids,
                    self.codes,
                    lir_only_instance,
                    lir_key_ctx,
                    self.builder,
                    &mut verify_maker,
                    &proof,
                    &self.edge_recorder.prev,
                    MOST_WALKED,
                    self.scratch,
                    &mut self.made_buf,
                    shared,
                )
            },
            shared,
        );
        *self.verify_ns = self.verify_ns.saturating_add(verify_maker.verify_ns);
        let verified_closed = verify_maker.last_verified_closed;
        drop(verify_maker);
        let step = match step_unwound {
            Ok(step) => step,
            Err(panic_msg) => match self.failure_policy {
                FailurePolicy::KeepGoing => {
                    let mut label = crate::engine_status::Label::EMPTY;
                    format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                    self.failures.record(
                        tabled,
                        symbol.0,
                        label.as_str(),
                        panic_msg.as_str(),
                        true,
                    );
                    *self.failed += 1;
                    {
                        self.outcomes.push(RowOutcome::Failed);
                    }
                    return Ok(());
                }
                FailurePolicy::FailFast => {
                    return Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(
                                format_args!("panicked: {}", panic_msg.as_str()),
                                std::alloc::Global,
                            ),
                        },
                        self.heap,
                    ));
                }
            },
        };
        match step {
            Ok((Stepped::Found(key), was_edge_hit, resolved_lir_key, _, _)) => {
                *self.cached += 1;
                if let Some(lk) = resolved_lir_key {
                    {
                        set_row_lir_key(self.row_lir_keys, row, lk);
                    }
                }
                let outcome = if was_edge_hit && lir_only_instance {
                    RowOutcome::LirStubKeyed(key)
                } else if was_edge_hit {
                    RowOutcome::Keyed(key)
                } else {
                    found_outcome(self.codes, key, self.heap)?
                };
                self.edge_recorder.record_row(
                    self.walk,
                    row,
                    key,
                    was_edge_hit,
                    verified_closed,
                    self.ids,
                    self.heap,
                )?;
                {
                    self.outcomes.push(outcome);
                }
            }
            Ok((Stepped::Made(key), _, resolved_lir_key, _, adopted_handoff)) => {
                if adopted_handoff {
                    *self.cached += 1;
                } else {
                    *self.compiled += 1;
                }
                if !adopted_handoff && kind == RowKind::Instance {
                    match self.dep_air_pool.keep(self.ids.lookup(), self.snapshot, tabled, || {
                        self.maker.encode_air_in(tabled, std::alloc::Global)
                    }) {
                        Some(DepBodyIrWriteback::Root(key)) => {
                            self.dep_typed_program.push(key);
                        }
                        Some(DepBodyIrWriteback::Put(record)) => {
                            self.pending_body_ir_puts.push(record)
                        }
                        None => {}
                    }
                }
                let made_bytes = self.made_buf.as_slice();
                let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                let is_closed = record_verified_made(
                    self.verified,
                    symbol,
                    tabled,
                    self.walk.name(row),
                    made_bytes,
                    key,
                    self.ids,
                    self.builder,
                );
                self.edge_recorder.record_row(
                    self.walk,
                    row,
                    key,
                    false,
                    is_closed,
                    self.ids,
                    self.heap,
                )?;
                if let Some(lk) = resolved_lir_key {
                    {
                        set_row_lir_key(self.row_lir_keys, row, lk);
                    }
                }
                let staged_puts = if is_stub { 2usize } else { 1usize };
                self.record_staged_puts(staged_puts)?;
                if let Some(top) = self.top_stats.as_deref_mut() {
                    if let Some(sizes) = self.maker.take_last_make() {
                        top.record_sizes(&sizes);
                    }
                }
                if is_stub {
                    {
                        self.outcomes.push(RowOutcome::LirStubKeyed(key));
                    }
                } else {
                    {
                        self.outcomes.push(RowOutcome::Keyed(key));
                    }
                }
            }
            Ok((Stepped::Unkeyed(_), _, _, captured_lir, _)) => {
                *self.unkeyed += 1;
                if let Some(top) = self.top_stats.as_deref_mut() {
                    if let Some(sizes) = self.maker.take_last_make() {
                        top.record_sizes(&sizes);
                    }
                }
                let made_bytes = self.made_buf.as_slice();
                let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                if lir_only_instance && !is_stub {
                    return Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(
                                format_args!(
                                    "LIR-only export_walk produced non-BLZLRS01 entry for row {row} (Rule 3)"
                                ),
                                std::alloc::Global,
                            ),
                        },
                        self.heap,
                    ));
                }
                let mut copied: Vec<u8> =
                    Vec::with_capacity(made_bytes.len());
                copied.extend_from_slice(made_bytes);
                if is_stub {
                    if lir_only_instance && captured_lir.is_none() {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!(
                                        "LIR-only export_walk produced unkeyed BLZLRS01 stub without BLZLIR02 payload for row {row} (Rule 3)"
                                    ),
                                    std::alloc::Global,
                                ),
                            },
                            self.heap,
                        ));
                    }
                    {
                        self.outcomes.push(RowOutcome::LirStub { stub: copied, lir: captured_lir });
                    }
                } else {
                    {
                        self.outcomes.push(RowOutcome::Unkeyed(copied));
                    }
                }
            }
            Err(why)
                if row >= self.root_count
                    && kind == RowKind::Instance
                    && why.scope() == blaze_ladder::scope::Scope::One =>
            {
                let stub_bytes = make_unbuilt_stub_record(
                    self.builder.isa.arch,
                    symbol,
                    format_args!("blaze build: called unbuilt function: {why}"),
                    self.heap,
                )
                .map_err(|e| box_err(e, self.heap))?;
                *self.stubs += 1;
                {
                    self.outcomes.push(RowOutcome::UnbuiltStub(stub_bytes));
                }
            }
            Err(why) => {
                if why.scope() == blaze_ladder::scope::Scope::Suite {
                    return Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(format_args!("{why}"), std::alloc::Global),
                        },
                        self.heap,
                    ));
                }
                match self.failure_policy {
                    FailurePolicy::KeepGoing => {
                        let mut label = crate::engine_status::Label::EMPTY;
                        format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                        let msg = std::fmt::format(core::format_args!("{why}"));
                        self.failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                        *self.failed += 1;
                        {
                            self.outcomes.push(RowOutcome::Failed);
                        }
                    }
                    FailurePolicy::FailFast => {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!("{why}"),
                                    std::alloc::Global,
                                ),
                            },
                            self.heap,
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn begin_row(
        &mut self,
        row: usize,
    ) -> Result<BatchWalkBegin<crate::run_ids::Runnable>, CliError> {
        check_walk_live()?;
        // The coordinator drives one submission between worker dispatches.
        // A failed step is retained and reported by the consuming barrier.
        if let Some(flusher) = self.flushing.as_mut().and_then(|guard| guard.0.as_mut()) {
            if !flusher.world().queue().is_empty() {
                flusher.step().map_err(|why| {
                    box_err(
                        ExportCliError::Walk {
                            symbol: [0; 32],
                            shown: owned_fmt(
                                format_args!("submitting a cold JIT shard: {why:?}"),
                                std::alloc::Global,
                            ),
                        },
                        self.heap,
                    )
                })?;
            }
        }
        self.used_parallel = true;
        // The pool gives us one dispatch opportunity per row. Inline rows
        // still consume one opportunity, after all jobs in this group.
        let rows = self.dispatch.try_admit(row, self.window.limit(self.walk.len()))?;
        for at in rows {
            // Reject a gap or full window before prepare_row can begin a
            // Pending that would then have nowhere to retire or be cancelled.
            let occupied = self.window.slots.len();
            if occupied >= WALK_LOOKAHEAD || self.window.first.checked_add(occupied) != Some(at) {
                return Err(self.infra_error(format_args!(
                    "invalid admission of row {at} into walk window starting at {} with {occupied} slots",
                    self.window.first,
                )));
            }
            match self.prepare_row(at)? {
                BatchWalkBegin::Done => {
                    // A delayed cache hit already owns a completed Pending slot.
                    if self.window.slots.len() == occupied {
                        self.window.admit(WalkSlot::Inline);
                    }
                }
                BatchWalkBegin::Dispatch(job) => {
                    // prepare_row proved runnable, selected the final CodeKey and
                    // installed Pending. An early make has no authority to bypass
                    // any of these gates, or to discover a callee out of order.
                    let candidate = if job.order.kind == RowKind::Instance
                        && matches!(&job.verify, crate::code_pool::WorkerVerify::CacheMiss)
                    {
                        self.early_code(at, job.order.tabled, job.symbol, &job.name)?
                    } else {
                        None
                    };
                    if let Some(done) = candidate {
                        self.finish_row(done)?;
                        continue;
                    }
                    let needs_body = job.order.kind == RowKind::Instance
                        && matches!(&job.verify, crate::code_pool::WorkerVerify::CacheMiss)
                        && matches!(
                            self.ids.grain(job.order.tabled),
                            Some(
                                crate::run_ids::Grain::Dependency
                                    | crate::run_ids::Grain::Toolchain
                            )
                        );
                    // Same instance-size proxy as seed_export_walk_roots.
                    self.dispatch.try_push(at, needs_body, job.name.len(), job)?;
                }
            }
            self.drain_ready()?;
        }
        Ok(match self.dispatch.dispatch() {
            Some(job) => BatchWalkBegin::Dispatch(job),
            None => BatchWalkBegin::Done,
        })
    }

    fn finish_row(&mut self, done: WalkCompletion) -> Result<(), CliError> {
        if done.row >= self.walk.len() || self.walk.symbol(done.row).0 != done.symbol {
            return Err(self.infra_error(format_args!(
                "worker returned the wrong symbol for row {}",
                done.row
            )));
        }
        self.window.finish_row(done, self.heap)?;
        self.drain_ready()
    }

    fn format_row_label(&self, row: usize, out: &mut crate::engine_status::Label) {
        if row < self.walk.len() {
            format_item_short_label(self.maker.records(), self.walk.tabled(row), 48, out);
        }
    }

    fn infra_error(&self, msg: fmt::Arguments<'_>) -> CliError {
        box_err(
            ExportCliError::Walk {
                symbol: [0; 32],
                shown: owned_fmt(msg, std::alloc::Global),
            },
            self.heap,
        )
    }

    fn cancelled(&self, by: blaze_core::run_signals::By) -> CliError {
        box_err(ExportCliError::Interrupted(by), self.heap)
    }
}

impl<D: blaze_core::Driver> ExportWalkHost<'_, '_, '_, '_, '_, D> {
    fn early_code(
        &mut self,
        at: usize,
        key: ItemKey,
        symbol: [u8; 32],
        name: &[u8],
    ) -> Result<Option<WalkCompletion>, CliError> {
        let Some(early) = &mut self.early else { return Ok(None) };
        if let Some(result) = early.take(key, symbol, name) {
            match result {
                Ok(_) => {
                    return Err(self.infra_error(format_args!(
                        "early order {key:?} was not moved into the dense world"
                    )));
                }
                Err(why) => return Err(self.infra_error(format_args!("{}", why.as_str()))),
            }
        }
        let Ok(i) = self.ready.binary_search_by_key(&key, |row| row.key) else { return Ok(None) };
        let row = &self.ready[i];
        let expected = if key == early.item {
            early.symbol
        } else {
            Some(blaze_ladder::symbols::fn_symbol_of_name(name).0)
        };
        let missing =
            |part: &str| self.infra_error(format_args!("missing {part} for early order {key:?}"));
        let world = self.flushing.as_ref().and_then(|guard| guard.0.as_ref())
            .ok_or_else(|| missing("shard flusher"))?.world();
        let head = world.heads_by_idx(row.krate, row.item).ok_or_else(|| missing("head"))?;
        if head != name || row.taken.get() {
            return Ok(None);
        }
        if expected != Some(symbol) {
            return Ok(None);
        }
        // A speculative result can only serve the exact body admitted by Standing.
        let Some(body) = self.shared_front.get_typed_bytes(key) else { return Ok(None) };
        let input = world.bodies_by_idx(row.krate, row.item).ok_or_else(|| missing("body"))?;
        if !core::ptr::eq(input, body.as_slice()) && input != body.as_slice() {
            return Ok(None);
        }
        let code = world.code_by_idx(row.krate, row.item).ok_or_else(|| missing("code"))?;
        let lower = world.lower_by_idx(row.krate, row.item).ok_or_else(|| missing("lowering"))?;
        let verdict = body_ids::Make::verify(self.maker, key, name, code)
            .map_err(|why| self.infra_error(format_args!("{why}")))?;
        if verdict != Some(blaze_ladder::code_records::reads::Verdict::Holds) {
            return Ok(None);
        }
        row.taken.set(true);
        let mut done = emitted_row(
            at,
            symbol,
            CompileSuccess::Made((code).to_vec()),
        );
        if !lower.is_empty() {
            done.lir_bytes = Some((lower).to_vec());
        }
        Ok(Some(done))
    }

    fn drain_ready(&mut self) -> Result<(), CliError> {
        loop {
            // On cancellation even a completed row stays in the window. The pool
            // closes and joins its workers before the coordinator abandons it.
            check_walk_live()?;
            let Some((pending, done)) = self.window.take_ready(self.walk.len()) else {
                return Ok(());
            };
            self.accept_row(pending, done)?;
        }
    }

    fn prepare_row(
        &mut self,
        row: usize,
    ) -> Result<BatchWalkBegin<crate::run_ids::Runnable>, CliError> {
        let need_len = self.walk.len().saturating_sub(self.start_row);
        while self.par_outcomes.len() < need_len {
            {
                self.par_outcomes.push(None);
            }
        }
        let rel = row.saturating_sub(self.start_row);
        let tabled = self.walk.tabled(row);
        let symbol = self.walk.symbol(row);
        let kind = self.walk.kind(row);
        let proof = match self.ids.runnable(tabled) {
            Ok(proof) => proof,
            Err(why) => match self.failure_policy {
                FailurePolicy::KeepGoing => {
                    let mut label = crate::engine_status::Label::EMPTY;
                    format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                    let msg = std::fmt::format(core::format_args!("not runnable: {why}"));
                    self.failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                    *self.failed += 1;
                    if let Some(slot) = self.par_outcomes.get_mut(rel) {
                        *slot = Some(RowOutcome::Failed);
                    }
                    return Ok(BatchWalkBegin::Done);
                }
                FailurePolicy::FailFast => {
                    let krate = crate_of_item(self.list, tabled, std::alloc::Global);
                    return Err(box_err(
                        ExportCliError::NotChecked {
                            krate,
                            function: tabled,
                            symbol: symbol.0,
                            row,
                            reached: self.walk.len(),
                            compiled: *self.compiled,
                            cached: *self.cached,
                            why,
                        },
                        self.heap,
                    ));
                }
            },
        };
        let enclosers = crate::test_drive::suite_cache::local_enclosers_of(self.walk, row, tabled);
        let mut verify_maker = DeferredVerifyMaker {
            verified: self.verified,
            shared: self.shared_front,
            alloc: std::alloc::Global,
            deferred: None,
        };
        let lir_only_instance = kind == RowKind::Instance
            && matches!(self.lto_lir_capture, Some((_, _, EmitMode::LirOnly)));
        let lir_key_ctx = lir_key_ctx_for(self.walk, row, self.ids, self.lto_lir_capture);
        let hits_before = self.walk.edge_cache_hits();
        let mut store = LirOnlyCodeStore::new(self.codes, lir_only_instance, lir_key_ctx.clone());
        let mut lookup = OrderedLookup {
            store: &mut store,
            target: core::cell::Cell::new(None),
            inline_edges: core::cell::Cell::new(self.window.slots.is_empty()),
        };
        let begun = self
            .walk
            .begin_from_cached_edges(
                row,
                self.ids,
                &mut lookup,
                self.builder,
                &self.builder.producer,
                &mut verify_maker,
                &body_ids::EntryForm,
                &self.edge_recorder.prev,
                MOST_WALKED,
                self.scratch,
            )
            .map(|b| match b {
                body_ids::Begun::Stepped(one) => Ok(one.stepped),
                body_ids::Begun::Make(pend) => Err(pend),
            });
        let delayed = lookup.target.get();
        let resolved_lir_key = store.resolved_lir_key();
        drop(store);
        if let Some(lk) = resolved_lir_key {
            {
                set_row_lir_key(self.row_lir_keys, row, lk);
            }
        }
        match begun {
            Ok(Ok(stepped)) => {
                let was_edge_hit = self.walk.edge_cache_hits() > hits_before;
                match stepped {
                    Stepped::Found(key) => {
                        *self.cached += 1;
                        let outcome = if was_edge_hit && lir_only_instance {
                            RowOutcome::LirStubKeyed(key)
                        } else if was_edge_hit {
                            RowOutcome::Keyed(key)
                        } else {
                            found_outcome(self.codes, key, self.heap)?
                        };
                        self.edge_recorder.record_row(
                            self.walk,
                            row,
                            key,
                            was_edge_hit,
                            None,
                            self.ids,
                            self.heap,
                        )?;
                        if let Some(slot) = self.par_outcomes.get_mut(rel) {
                            *slot = Some(outcome);
                        }
                    }
                    Stepped::Made(key) => {
                        *self.compiled += 1;
                        let made_bytes = self.scratch.made();
                        let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                        let is_closed = record_verified_made(
                            self.verified,
                            symbol,
                            tabled,
                            self.walk.name(row),
                            made_bytes,
                            key,
                            self.ids,
                            self.builder,
                        );
                        self.edge_recorder.record_row(
                            self.walk,
                            row,
                            key,
                            false,
                            is_closed,
                            self.ids,
                            self.heap,
                        )?;
                        let outcome = if is_stub {
                            RowOutcome::LirStubKeyed(key)
                        } else {
                            RowOutcome::Keyed(key)
                        };
                        if let Some(slot) = self.par_outcomes.get_mut(rel) {
                            *slot = Some(outcome);
                        }
                        self.record_staged_puts(1)?;
                    }
                    Stepped::Unkeyed(_) => {
                        *self.unkeyed += 1;
                        let made_bytes = self.scratch.made();
                        let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                        let mut copied: Vec<u8> =
                            Vec::with_capacity(made_bytes.len());
                        copied.extend_from_slice(made_bytes);
                        let outcome = if is_stub {
                            RowOutcome::LirStub { stub: copied, lir: None }
                        } else {
                            RowOutcome::Unkeyed(copied)
                        };
                        if let Some(slot) = self.par_outcomes.get_mut(rel) {
                            *slot = Some(outcome);
                        }
                    }
                }
                Ok(BatchWalkBegin::Done)
            }
            Ok(Err(pend)) => {
                let order = pend.order();
                let instance = pend.key();
                self.window.admit(WalkSlot::Worker(pend, None));
                if let Some(under) = delayed {
                    let key = instance.ok_or_else(|| CliError::Text {
                        what: "deferred store lookup has no instance key",
                    })?;
                    let hit = if key != under
                        && self.edge_recorder.prev.get(symbol, under.0.0).is_some()
                    {
                        true
                    } else {
                        let bytes = blaze_ladder::code_records::CodeStore::get(self.codes, under)
                            .map_err(|why| box_err(ExportCliError::KeepCode(why), self.heap))?
                            .ok_or_else(|| {
                                box_err(
                                    ExportCliError::MissingEntry { symbol: symbol.0 },
                                    self.heap,
                                )
                            })?;
                        let shared = body_ids::Form::code_entry(
                            &body_ids::EntryForm,
                            self.codes,
                            under,
                            bytes,
                        )
                        .and_then(|view| {
                            if verify_maker.verified.contains(key, under) {
                                return Ok(true);
                            }
                            let rows = match view {
                                Some(view) => view.reads(),
                                None if bytes.starts_with(LIR_STUB_MAGIC) => {
                                    body_ids::LirStubView::read(bytes)?.reads()
                                }
                                None => {
                                    return body_ids::Form::reads(&body_ids::EntryForm, bytes)
                                        .map(|count| count == 0);
                                }
                            };
                            Ok(blaze_ladder::run::make_one::reads_all_in_shared(
                                rows,
                                self.shared_front,
                            ))
                        })
                        .map_err(|why| {
                            box_err(
                                ExportCliError::Decode {
                                    symbol: symbol.0,
                                    what: "deferred entry",
                                    shown: owned_fmt(
                                        format_args!("{why}"),
                                        std::alloc::Global,
                                    ),
                                },
                                self.heap,
                            )
                        })?;
                        if shared {
                            true
                        } else {
                            verify_maker.deferred = Some(crate::code_pool::VerifyCandidate {
                                key,
                                under,
                                entry_bytes: (bytes).to_vec(),
                            });
                            false
                        }
                    };
                    if hit {
                        let done =
                            emitted_row(row, symbol.0, CompileSuccess::VerifiedHit { key, under });
                        self.window.finish_row(done, self.heap)?;
                        return Ok(BatchWalkBegin::Done);
                    }
                }
                let verify = match verify_maker.deferred.take() {
                    Some(cand) => crate::code_pool::WorkerVerify::Deferred(cand),
                    None => crate::code_pool::WorkerVerify::CacheMiss,
                };
                let name_slice = self.walk.name(row);
                let mut name = Vec::with_capacity(name_slice.len());
                name.extend_from_slice(name_slice);
                let lir_key_spec =
                    self.lto_lir_capture.and_then(|(machine, producer_digest, _)| {
                        let body = self.ids.body_check(tabled)?;
                        if body.reads.is_empty() {
                            return None;
                        }
                        let mut reads = Vec::with_capacity(body.reads.len());
                        reads.extend_from_slice(body.reads);
                        Some(LirKeySpec {
                            producer_digest,
                            machine,
                            symbol: symbol.0,
                            body_key: body.key.0,
                            reads,
                        })
                    });
                let job =
                    CompileRequest {
                        row,
                        symbol: symbol.0,
                        order,
                        proof,
                        name,
                        enclosers,
                        lir_key_spec,
                        verify,
                        code_flight: self
                            .codes
                            .flight_root()
                            .zip(instance.and_then(|key| {
                                cold_flight_key(key, lir_only_instance, lir_key_ctx)
                            }))
                            .map(|(root, key)| (root.to_path_buf(), key, lir_only_instance)),
                    };
                Ok(BatchWalkBegin::Dispatch(job))
            }
            Err(why)
                if row >= self.root_count
                    && kind == RowKind::Instance
                    && why.scope() == blaze_ladder::scope::Scope::One =>
            {
                let stub_bytes = make_unbuilt_stub_record(
                    self.builder.isa.arch,
                    symbol,
                    format_args!("blaze build: called unbuilt function: {why}"),
                    self.heap,
                )
                .map_err(|e| box_err(e, self.heap))?;
                *self.stubs += 1;
                if let Some(slot) = self.par_outcomes.get_mut(rel) {
                    *slot = Some(RowOutcome::UnbuiltStub(stub_bytes));
                }
                Ok(BatchWalkBegin::Done)
            }
            Err(why) => {
                if why.scope() == blaze_ladder::scope::Scope::Suite {
                    return Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(format_args!("{why}"), std::alloc::Global),
                        },
                        self.heap,
                    ));
                }
                match self.failure_policy {
                    FailurePolicy::KeepGoing => {
                        let mut label = crate::engine_status::Label::EMPTY;
                        format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                        let msg = std::fmt::format(core::format_args!("{why}"));
                        self.failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                        *self.failed += 1;
                        if let Some(slot) = self.par_outcomes.get_mut(rel) {
                            *slot = Some(RowOutcome::Failed);
                        }
                        Ok(BatchWalkBegin::Done)
                    }
                    FailurePolicy::FailFast => Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(format_args!("{why}"), std::alloc::Global),
                        },
                        self.heap,
                    )),
                }
            }
        }
    }

    fn accept_row(
        &mut self,
        pend: body_ids::Pending,
        done: WalkCompletion,
    ) -> Result<(), CliError> {
        self.worker_verify_ns = self.worker_verify_ns.saturating_add(done.verify_ns);
        self.worker_make_ns = self.worker_make_ns.saturating_add(done.make_ns);
        if let (Some(top), Some(sizes)) = (self.top_stats.as_deref_mut(), done.sizes.as_ref()) {
            top.record_sizes(sizes);
        }
        let row = done.row;
        let rel = row.saturating_sub(self.start_row);
        let symbol = self.walk.symbol(row);
        let kind = self.walk.kind(row);
        let abandon_error = |why: body_ids::WalkError<RunError>| {
            box_err(
                ExportCliError::Walk {
                    symbol: symbol.0,
                    shown: owned_fmt(
                        format_args!("abandoning row {row}: {why}"),
                        std::alloc::Global,
                    ),
                },
                self.heap,
            )
        };
        let succeeded = done.result.is_ok();
        match done.result {
            Ok(CompileSuccess::VerifiedHit { key, under }) => {
                let entry_bytes =
                    match blaze_ladder::code_records::CodeStore::get(self.codes, under) {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) => {
                            self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                            return Err(box_err(
                                ExportCliError::MissingEntry { symbol: symbol.0 },
                                self.heap,
                            ));
                        }
                        Err(why) => {
                            self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                            return Err(box_err(
                                ExportCliError::Store {
                                    symbol: symbol.0,
                                    shown: owned_fmt(
                                        format_args!("{why}"),
                                        std::alloc::Global,
                                    ),
                                },
                                self.heap,
                            ));
                        }
                    };
                let is_stub = entry_bytes.starts_with(LIR_STUB_MAGIC);
                let edges = if key == under {
                    None
                } else {
                    self.edge_recorder.prev.get(symbol, under.0.0)
                };
                let was_edge_hit = edges.is_some();
                if key != under
                    && !was_edge_hit
                    && !self.verified.contains(key, under)
                    && blaze_ladder::code_records::content_key(entry_bytes) != under
                {
                    self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                    return Err(self.infra_error(format_args!(
                        "verified row {row} has the wrong content for {under:?}"
                    )));
                }
                // An already certified hit must not acquire a new verification
                // record just because an earlier row was running concurrently.
                let is_closed = if was_edge_hit || self.verified.contains(key, under) {
                    None
                } else {
                    let reads = body_ids::Form::code_entry(
                        &body_ids::EntryForm,
                        self.codes,
                        under,
                        entry_bytes,
                    )
                    .and_then(|view| match view {
                        Some(view) => Ok(view.reads_count()),
                        None => body_ids::Form::reads(&body_ids::EntryForm, entry_bytes),
                    });
                    match reads {
                        Ok(0) => None,
                        Ok(_) => Some(record_verified_any(
                            self.verified,
                            key,
                            under,
                            self.walk.tabled(row),
                            self.walk.name(row),
                            entry_bytes,
                            self.codes.pinned_record(under, entry_bytes),
                            self.ids,
                        )),
                        Err(why) => {
                            self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                            return Err(box_err(
                                ExportCliError::Decode {
                                    symbol: symbol.0,
                                    what: "verified entry",
                                    shown: owned_fmt(
                                        format_args!("{why}"),
                                        std::alloc::Global,
                                    ),
                                },
                                self.heap,
                            ));
                        }
                    }
                };
                // A plain (unpointed) entry lives under the instance key.
                // Preserve that identity instead of rehashing it as a fresh make.
                self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                let placed = self
                    .walk
                    .step_placed::<RunError>(
                        row,
                        under,
                        self.codes,
                        &RetiredForm(edges),
                        MOST_WALKED,
                        self.scratch,
                    )
                    .map_err(|why| {
                        self.infra_error(format_args!("retiring verified row {row}: {why}"))
                    })?;
                let found_key = match placed {
                    body_ids::PlacedStep::Stepped(Stepped::Found(found)) if found == under => found,
                    body_ids::PlacedStep::Evicted { .. } => {
                        return Err(box_err(
                            ExportCliError::MissingEntry { symbol: symbol.0 },
                            self.heap,
                        ));
                    }
                    body_ids::PlacedStep::Stepped(other) => {
                        return Err(self.infra_error(format_args!(
                            "verified row {row}: expected {under:?}, got {other:?}"
                        )));
                    }
                };
                *self.cached += 1;
                self.edge_recorder.record_row(
                    self.walk,
                    row,
                    found_key,
                    was_edge_hit,
                    is_closed,
                    self.ids,
                    self.heap,
                )?;
                if let Some(slot) = self.par_outcomes.get_mut(rel) {
                    *slot = Some(if is_stub {
                        RowOutcome::LirStubKeyed(found_key)
                    } else {
                        RowOutcome::Keyed(found_key)
                    });
                }
            }
            Ok(CompileSuccess::Made(entry_bytes)) => {
                let is_stub = entry_bytes.as_slice().starts_with(LIR_STUB_MAGIC);
                let instance_key = pend.key();
                let lir_only_instance = kind == RowKind::Instance
                    && matches!(self.lto_lir_capture, Some((_, _, EmitMode::LirOnly)));
                if lir_only_instance && (!is_stub || done.lir_bytes.is_none()) {
                    self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                    return Err(box_err(
                        ExportCliError::Walk {
                            symbol: symbol.0,
                            shown: owned_fmt(
                                format_args!(
                                    "LIR-only export_walk worker returned missing stub/BLZLIR02 for row {row} (is_stub={is_stub}, has_lir={}, Rule 3)",
                                    done.lir_bytes.is_some()
                                ),
                                std::alloc::Global,
                            ),
                        },
                        self.heap,
                    ));
                }
                let lir_key_ctx = lir_key_ctx_for(self.walk, row, self.ids, self.lto_lir_capture);
                let (finish_res, resolved_lir_key) = {
                    let mut store =
                        LirOnlyCodeStore::new(self.codes, lir_only_instance, lir_key_ctx);
                    if let Some(lir_slice) = done.lir_bytes.as_deref() {
                        store.stage_lir(done.built_lir_key, lir_slice);
                    }
                    let res = self.walk.finish_with_poly::<RunError>(
                        pend,
                        entry_bytes.as_slice(),
                        done.poly_artifact.as_ref(),
                        self.ids,
                        &mut store,
                        &body_ids::EntryForm,
                        MOST_WALKED,
                        self.scratch,
                    );
                    (res, store.resolved_lir_key())
                };
                let stepped = match finish_res {
                    Ok(one) => one.stepped,
                    Err(why) => {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!("{why}"),
                                    std::alloc::Global,
                                ),
                            },
                            self.heap,
                        ));
                    }
                };
                let outcome = match stepped {
                    Stepped::Found(key) => {
                        *self.cached += 1;
                        if let Some(lk) = resolved_lir_key {
                            {
                                set_row_lir_key(self.row_lir_keys, row, lk);
                            }
                        }
                        self.edge_recorder.record_row(
                            self.walk,
                            row,
                            key,
                            false,
                            None,
                            self.ids,
                            self.heap,
                        )?;
                        found_outcome(self.codes, key, self.heap)?
                    }
                    Stepped::Made(key) => {
                        if done.adopted_handoff {
                            *self.cached += 1;
                        } else {
                            *self.compiled += 1;
                        }
                        let is_closed = if let Some(ik) = instance_key {
                            Some(record_verified_any(
                                self.verified,
                                ik,
                                key,
                                self.walk.tabled(row),
                                self.walk.name(row),
                                entry_bytes.as_slice(),
                                None,
                                self.ids,
                            ))
                        } else {
                            record_verified_made(
                                self.verified,
                                symbol,
                                self.walk.tabled(row),
                                self.walk.name(row),
                                entry_bytes.as_slice(),
                                key,
                                self.ids,
                                self.builder,
                            )
                        };
                        self.edge_recorder.record_row(
                            self.walk,
                            row,
                            key,
                            false,
                            is_closed,
                            self.ids,
                            self.heap,
                        )?;
                        if let Some(lk) = resolved_lir_key {
                            {
                                set_row_lir_key(self.row_lir_keys, row, lk);
                            }
                        }
                        if kind == RowKind::Instance && !is_stub && !done.adopted_handoff {
                            let item = self.walk.tabled(row);
                            let name = self.walk.name(row);
                            let from_early =
                                self.ready.binary_search_by_key(&item, |r| r.key).is_ok_and(|i| {
                                    self.ready[i].taken.get()
                                        && self.ready[i].product.name.as_slice() == name
                                });
                            if !from_early {
                                if let Some(body) = self.shared_front.get_typed_bytes(item) {
                                    {
                                        self.made.push(ReadyInstance {
                                            key: item,
                                            krate: CrateIdx(0),
                                            item: LocalItemIdx(0),
                                            product: crate::engine_check::EarlyProduct {
                                                name: (name).to_vec(),
                                                body,
                                                lower: done.lir_bytes,
                                                code: entry_bytes,
                                            },
                                            taken: core::cell::Cell::new(false),
                                        });
                                    }
                                }
                            }
                        }
                        let staged_puts = if is_stub { 2usize } else { 1usize };
                        self.record_staged_puts(staged_puts)?;
                        if is_stub { RowOutcome::LirStubKeyed(key) } else { RowOutcome::Keyed(key) }
                    }
                    Stepped::Unkeyed(_) => {
                        *self.unkeyed += 1;
                        let mut copied: Vec<u8> =
                            Vec::with_capacity(entry_bytes.len());
                        copied.extend_from_slice(entry_bytes.as_slice());
                        if is_stub {
                            RowOutcome::LirStub { stub: copied, lir: done.lir_bytes }
                        } else {
                            RowOutcome::Unkeyed(copied)
                        }
                    }
                };
                if let Some(slot) = self.par_outcomes.get_mut(rel) {
                    *slot = Some(outcome);
                }
            }
            Err(CompileError::Refused(refusal))
                if row >= self.root_count && kind == RowKind::Instance =>
            {
                self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                let stub_bytes = make_unbuilt_stub_record(
                    self.builder.isa.arch,
                    symbol,
                    format_args!("blaze build: called unbuilt function: {}", refusal.walk.as_str()),
                    self.heap,
                )
                .map_err(|e| box_err(e, self.heap))?;
                *self.stubs += 1;
                if let Some(slot) = self.par_outcomes.get_mut(rel) {
                    *slot = Some(RowOutcome::UnbuiltStub(stub_bytes));
                }
            }
            Err(CompileError::Refused(refusal)) => {
                self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                match self.failure_policy {
                    FailurePolicy::KeepGoing => {
                        let tabled = self.walk.tabled(row);
                        let mut label = crate::engine_status::Label::EMPTY;
                        format_item_short_label(self.maker.records(), tabled, 64, &mut label);
                        self.failures.record(
                            tabled,
                            symbol.0,
                            label.as_str(),
                            refusal.walk.as_str(),
                            false,
                        );
                        *self.failed += 1;
                        if let Some(slot) = self.par_outcomes.get_mut(rel) {
                            *slot = Some(RowOutcome::Failed);
                        }
                    }
                    FailurePolicy::FailFast => {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!("{}", refusal.walk.as_str()),
                                    std::alloc::Global,
                                ),
                            },
                            self.heap,
                        ));
                    }
                }
            }
            Err(CompileError::Fatal(why)) => {
                self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                return Err(
                    self.infra_error(format_args!("fatal error in row {row}: {}", why.as_str()))
                );
            }
            Err(CompileError::Panicked(why)) => {
                self.walk.abandon::<RunError>(pend).map_err(abandon_error)?;
                return Err(self
                    .infra_error(format_args!("worker panicked in row {row}: {}", why.as_str())));
            }
        }
        // Only accepted successes contribute typed and body IR records.
        if succeeded {
            if let Some(batch) = done.pending {
                self.pending_typed_batches.push(batch);
            }
            if let Some(ir_put) = done.dep_body_ir {
                self.pending_body_ir_puts.push(ir_put);
            }
        }
        Ok(())
    }
}

/// Finishes walking the remaining rows of `walk` (`*next_row..`) using `worker_count` parallel
/// codegen workers in a scoped thread pool, delegating scheduling, epoch budgets, panic isolation,
/// proc-macro runner relay, and live per-item progress to [`CodePool::run_walk`] (Rule 30).
#[expect(
    clippy::too_many_arguments,
    reason = "parallel reachability walk borrows every phase state directly"
)]
pub(super) fn walk_remaining_parallel<'a, 'n, D: blaze_core::Driver>(
    root: &std::path::Path,
    crates: run_names::RunCrates<'_>,
    sync_typed: crate::engine_body_record::SyncTypedFrom<'_>,
    dep_air_pool: &DepBodyIrPool,
    shared_front: &SharedLazyFrontHandle,
    impl_shelf: Option<&dyn blaze_ladder::front2::buckets::ShelfSource>,
    procs: &dyn crate::job_texts::ProcsByNeed,
    list: &blaze_world::crate_list::CrateList<'_>,
    ids: &crate::run_ids::RunIds<'_>,
    builder: &blaze_ladder::code_records::Builder,
    maker_entry: Option<ItemKey>,
    maker_start: blaze_ladder::run::special::MakerStart,
    worker_count: usize,
    root_count: usize,
    walk: &mut Walk,
    next_row: &mut usize,
    lent: &blaze_cas::plain::Lent<D, crate::store::plain_place::StoreAlloc>,
    codes: &mut HomeCodeStore<'_, D>,
    row_lir_keys: &mut std::vec::Vec<Option<[u8; 32]>>,
    pending_typed_batches: &mut Vec<crate::engine_body_record::WorkerTypedBatch>,
    pending_body_ir_puts: &mut Vec<DepBodyIrRecord>,
    dep_typed_program: &mut std::vec::Vec<blaze_cas::Key>,
    dep_typed_toolchain: &mut std::vec::Vec<blaze_cas::Key>,
    maker: &mut SerialMaker<
        'n,
        crate::run_ids::Runnable,
        SharedTyping<crate::engine_body_record::StoreTyped<'n>>,
    >,
    verified: &mut crate::test_cache::VerifiedCache,
    edge_recorder: &mut WalkEdgeRecorder,
    scratch: &mut Scratch,
    outcomes: &mut std::vec::Vec<RowOutcome>,
    compiled: &mut usize,
    cached: &mut usize,
    unkeyed: &mut usize,
    stubs: &mut usize,
    failed: &mut usize,
    verify_ns: &mut u64,
    jit: Option<crate::engine_check::EmittedEntry>,
    failure_policy: FailurePolicy,
    failures: &WalkFailureCollector,
    top_stats: Option<&mut CompileTopStats>,
    lto_lir_capture: Option<(ExportLtoMachine, LtoProducerId, EmitMode)>,
    watch: &dyn blaze_cli_core::status::Watch,
    bin_label: &str,
    heap: std::alloc::Global,
) -> Result<(), CliError> {
    // Cold streaming AIR has no portable LIR. Preserve the selected lowering
    // mode and populate the Lower column only when the walk captures LIR.
    let lto_lir_mode = lto_lir_capture.map(|(machine, _, mode)| (machine, mode));
    let collect_sizes = top_stats.is_some();
    let start_row = *next_row;
    if start_row == walk.len() {
        return crate::check_cancelled();
    }
    let source = RunCratesSource::new(
        root,
        crates,
        sync_typed,
        Some(dep_air_pool),
        impl_shelf,
        builder,
        maker_entry,
        maker_start,
        lto_lir_mode,
        true,
        heap,
    );

    let mut early = jit;
    let mut ready = match early.as_mut() {
        Some(entry) => ready_instances(entry, heap),
        None => {
            let alloc = std::alloc::Global;
            std::vec::Vec::new()
        }
    };
    let counts = index_instances(&mut ready, heap)?;
    let mut shard_keys = {
        let alloc = *lent.alloc();
        std::vec::Vec::new()
    };
    let flushing = if ready.is_empty() {
        None
    } else {
        let sink = WalkShardSink { lent, keys: &mut shard_keys };
        Some(instance_flusher(&ready, &counts, sink, heap)?)
    };
    let mut host = ExportWalkHost {
        early,
        ready: &ready,
        lent,
        made: {
            let alloc = std::alloc::Global;
            std::vec::Vec::new()
        },
        made_keys: {
            let alloc = *lent.alloc();
            std::vec::Vec::new()
        },
        flushing,
        start_row,
        root_count,
        used_parallel: false,
        snapshot: crates.snapshot(),
        dep_air_pool,
        shared_front,
        list,
        ids,
        builder,
        walk,
        codes,
        row_lir_keys,
        pending_typed_batches,
        pending_body_ir_puts,
        dep_typed_program,
        dep_typed_toolchain,
        maker,
        verified,
        edge_recorder,
        scratch,
        made_buf: body_ids::EntryBuffer::new(),
        outcomes,
        par_outcomes: {
            let alloc = std::alloc::Global;
            std::vec::Vec::new()
        },
        window: WalkWindow::new(start_row, std::alloc::Global),
        dispatch: crate::engine_check::BodyEmitScheduler::new(
            start_row,
            worker_count,
            std::alloc::Global,
        ),
        worker_verify_ns: 0,
        worker_make_ns: 0,
        compiled,
        cached,
        unkeyed,
        stubs,
        failed,
        verify_ns,
        failure_policy,
        failures,
        top_stats,
        lto_lir_capture,
        put_flusher: ExportPutFlusher::new(EXPORT_PUT_FLUSH_BATCH),
        heap,
    };

    let walk_par_started = std::time::Instant::now();
    let walk_res = CodePool::run_walk(
        &source,
        shared_front,
        crate::job_texts::Procs::ByNeed(procs),
        BatchWalkConfig::for_workers(worker_count, collect_sizes),
        next_row,
        WalkProgress::Screen { watch, verb: "compiling", hint: "lowering", bin: bin_label },
        &mut host,
        std::alloc::Global,
        heap,
    );
    let worker_sync = host.flush_instances();
    let synced =
        host.flushing.take().map(|guard| guard.into_flusher().finish_and_sync()).transpose();
    let walk_par_wall_ns = u64::try_from(walk_par_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let parallel_verify_ns =
        attribute_parallel_verify_ns(walk_par_wall_ns, host.worker_verify_ns, host.worker_make_ns);
    *host.verify_ns = host.verify_ns.saturating_add(parallel_verify_ns);
    let walk_res = walk_res.and_then(|()| {
        check_walk_live()?;
        if host.window.slots.is_empty() && *next_row == host.walk.len() {
            Ok(())
        } else {
            Err(host.infra_error(format_args!(
                "walk stopped at row {} of {} with {} unretired rows",
                *next_row,
                host.walk.len(),
                host.window.slots.len(),
            )))
        }
    });
    let early_sync = synced.map(|_| ()).map_err(|errors| {
        host.infra_error(format_args!("cold JIT shard durability barrier: {errors:?}"))
    });
    let combine =
        |result: Result<(), CliError>, barrier: Result<(), CliError>| match (result, barrier) {
            (result, Ok(())) => result,
            (Ok(()), Err(error)) => Err(error),
            (Err(primary), Err(error)) => {
                let failure = host
                    .infra_error(format_args!("{primary}, additional barrier failure: {error}"));
                drop(primary);
                drop(error);
                Err(failure)
            }
        };
    let walk_res = combine(combine(walk_res, worker_sync), early_sync);
    match walk_res {
        Ok(()) => {
            host.flush_staged_puts()?;
        }
        Err(walk_err) => {
            let walk = &mut *host.walk;
            let mut failures = Vec::new();
            host.window.cancel(|pending| {
                if let Err(why) = walk.abandon::<RunError>(pending) {
                    failures.push(why);
                }
            });
            let mut error = walk_err;
            for why in failures {
                let combined =
                    host.infra_error(format_args!("{error}, abandoning pending row: {why}"));
                drop(error);
                error = combined;
            }
            return Err(error);
        }
    }

    {
        source.drain_hit_program_air(host.dep_typed_program);
    }

    if host.used_parallel {
        let need_len = host.walk.len().saturating_sub(start_row);
        for rel in 0..need_len {
            let outcome =
                host.par_outcomes.get_mut(rel).and_then(Option::take).ok_or_else(|| {
                    let row = start_row + rel;
                    box_err(
                        ExportCliError::Walk {
                            symbol: host.walk.symbol(row).0,
                            shown: owned_fmt(
                                format_args!("missing outcome for walked row {row}"),
                                std::alloc::Global,
                            ),
                        },
                        heap,
                    )
                })?;
            {
                host.outcomes.push(outcome);
            }
        }
    }
    {
        host.dep_typed_program.extend_from_slice(&host.made_keys);
    }
    drop(host);
    // Speculation may include an unused or rejected order. Its immutable
    // payload may be collected, but it must never be part of the build root.
    if ready.iter().all(|r| r.taken.get()) {
        {
            dep_typed_program.extend_from_slice(&shard_keys);
        }
    }
    Ok(())
}

/// Estimates verification's share of walk wall time from the two worker phase totals.
pub(super) fn attribute_parallel_verify_ns(
    walk_par_wall_ns: u64,
    worker_verify_ns: u64,
    worker_make_ns: u64,
) -> u64 {
    if worker_verify_ns == 0 {
        return 0;
    }
    let verify = u128::from(worker_verify_ns);
    let total = verify + u128::from(worker_make_ns);
    u64::try_from(u128::from(walk_par_wall_ns) * verify / total).unwrap_or(u64::MAX)
}

/// Accumulated row counts produced during the reachability walk phases of `export_program`.
#[derive(Default)]
pub(super) struct ExportWalkCounts {
    pub(super) compiled: usize,
    pub(super) cached: usize,
    pub(super) unkeyed: usize,
    pub(super) stubs: usize,
    pub(super) failed: usize,
    pub(super) verify_ns: u64,
}

/// Read-only command and walk inputs for [`run_export_walk_phase`], statically requiring
/// [`crate::run_ids::ReadableRunIds`] (Rule 74).
pub(super) struct WalkInputs<'r, 'n, 's> {
    pub(super) root: &'r std::path::Path,
    pub(super) crates: run_names::RunCrates<'n>,
    pub(super) sync_typed_export: crate::engine_body_record::SyncTypedFrom<'r>,
    pub(super) dep_air_pool: &'r DepBodyIrPool,
    pub(super) shared_front: &'r SharedLazyFrontHandle,
    pub(super) impl_shelf: Option<&'r dyn blaze_ladder::front2::buckets::ShelfSource>,
    pub(super) maker_procs: &'r dyn crate::job_texts::ProcsByNeed,
    pub(super) list: &'r blaze_world::crate_list::CrateList<'r>,
    pub(super) ids: &'r crate::run_ids::ReadableRunIds<'s>,
    pub(super) builder: &'r blaze_ladder::code_records::Builder,
    pub(super) maker_entry: Option<ItemKey>,
    pub(super) maker_start: blaze_ladder::run::special::MakerStart,
    pub(super) export_workers: usize,
    pub(super) root_count: usize,
    pub(super) build_shape: blaze_ids::ContentId,
    pub(super) today: &'r crate::start_list::Today,
    pub(super) closed_crates_digest: [u8; 32],
    pub(super) export_verified_id: blaze_ids::ContentId,
    pub(super) lto_producer_digest: [u8; 32],
    pub(super) walk_lto_capture: Option<(ExportLtoMachine, LtoProducerId, EmitMode)>,
    pub(super) failure_policy: FailurePolicy,
    pub(super) phases: &'r Phases,
    pub(super) err: &'r mut (dyn Write + Send),
    pub(super) watch: &'r dyn blaze_cli_core::status::Watch,
    pub(super) bin_label: &'r str,
    pub(super) heap: std::alloc::Global,
}

/// Mutable walk tables and store handles threaded through [`run_export_walk_phase`].
pub(super) struct WalkState<'m, 'n, D: blaze_core::Driver> {
    pub(super) walk: Walk,
    pub(super) next_row: usize,
    pub(super) lent: &'m blaze_cas::plain::Lent<D, crate::store::plain_place::StoreAlloc>,
    pub(super) codes: HomeCodeStore<'m, D>,
    pub(super) row_lir_keys: std::vec::Vec<Option<[u8; 32]>>,
    pub(super) pending_typed_batches:
        Vec<crate::engine_body_record::WorkerTypedBatch>,
    pub(super) pending_body_ir_puts: Vec<DepBodyIrRecord>,
    pub(super) dep_typed_program: std::vec::Vec<blaze_cas::Key>,
    pub(super) dep_typed_toolchain: std::vec::Vec<blaze_cas::Key>,
    pub(super) maker: SerialMaker<
        'n,
        crate::run_ids::Runnable,
        SharedTyping<crate::engine_body_record::StoreTyped<'n>>,
    >,
    pub(super) verified: crate::test_cache::VerifiedCache,
    pub(super) edge_recorder: WalkEdgeRecorder,
    pub(super) scratch: Scratch,
    pub(super) outcomes: std::vec::Vec<RowOutcome>,
    pub(super) counts: ExportWalkCounts,
    pub(super) top_stats: Option<CompileTopStats>,
}

/// Phase 1 of `export_program`: runs the initial serial-to-parallel whole-program reachability
/// walk, flushes buffered dep/toolchain `Typed` and `BZAIR01` records, and persists the walk's
/// verified cache, `BLZCEG01` call-graph edges, and closing roots checkpoint before LTO runs.
#[inline(never)]
pub(super) fn run_export_walk_phase<D: blaze_core::Driver>(
    inputs: &mut WalkInputs<'_, '_, '_>,
    state: &mut WalkState<'_, '_, D>,
) -> Result<u64, CliError> {
    let walk_ns = stage_export_walk(inputs, state, None)?;
    if state.counts.stubs == 0 {
        publish_export_walk(inputs, state)?;
    }
    Ok(walk_ns)
}

/// Finish all workers and retire rows in walk order. JIT still has to validate
/// the trees and finish proc macros before these records can acquire roots.
#[inline(never)]
pub(super) fn stage_export_walk<D: blaze_core::Driver>(
    inputs: &mut WalkInputs<'_, '_, '_>,
    state: &mut WalkState<'_, '_, D>,
    mut early: Option<crate::engine_check::EmittedEntry>,
) -> Result<u64, CliError> {
    let ids: &crate::run_ids::RunIds<'_> = &**inputs.ids;
    let mut serial_made_buf = body_ids::EntryBuffer::new();
    let failures = WalkFailureCollector::new_in(std::alloc::Global);
    let walk_began = inputs.phases.now();
    // A multi-item handoff already paid for the shared front. Let deferred
    // checks and ready instances share workers from the first wide frontier.
    let staged = inputs.shared_front.typed_len() >= EXPORT_PAR_MIN_MISSES;
    let mut uncached_verifies = 0usize;
    let codegen_workers = u32::try_from(inputs.export_workers.max(1)).unwrap_or(u32::MAX);
    let _codegen_phase = crate::code_pool::enter_active_phase(
        crate::code_pool::BuildPhase::Codegen,
        codegen_workers,
        "export_walk",
    );
    report_build_activity(
        inputs.watch,
        "compiling",
        inputs.bin_label,
        Some((0, state.walk.len())),
        1,
        "lowering",
        0,
    );
    {
        while state.next_row < state.walk.len() {
            check_walk_live()?;
            if inputs.export_workers >= 1
                && (early.is_some()
                    || state.counts.compiled.saturating_add(uncached_verifies)
                        >= EXPORT_PAR_MIN_MISSES
                    || (staged && state.walk.len() - state.next_row >= 2))
            {
                walk_remaining_parallel(
                    inputs.root,
                    inputs.crates,
                    inputs.sync_typed_export,
                    inputs.dep_air_pool,
                    inputs.shared_front,
                    inputs.impl_shelf,
                    inputs.maker_procs,
                    inputs.list,
                    ids,
                    inputs.builder,
                    inputs.maker_entry,
                    inputs.maker_start,
                    inputs.export_workers,
                    inputs.root_count,
                    &mut state.walk,
                    &mut state.next_row,
                    state.lent,
                    &mut state.codes,
                    &mut state.row_lir_keys,
                    &mut state.pending_typed_batches,
                    &mut state.pending_body_ir_puts,
                    &mut state.dep_typed_program,
                    &mut state.dep_typed_toolchain,
                    &mut state.maker,
                    &mut state.verified,
                    &mut state.edge_recorder,
                    &mut state.scratch,
                    &mut state.outcomes,
                    &mut state.counts.compiled,
                    &mut state.counts.cached,
                    &mut state.counts.unkeyed,
                    &mut state.counts.stubs,
                    &mut state.counts.failed,
                    &mut state.counts.verify_ns,
                    early.take(),
                    inputs.failure_policy,
                    &failures,
                    state.top_stats.as_mut(),
                    inputs.walk_lto_capture,
                    inputs.watch,
                    inputs.bin_label,
                    inputs.heap,
                )?;
                break;
            }
            if state.next_row % 16 == 0 {
                let elapsed_ms = inputs.phases.since(walk_began) / 1_000_000;
                report_build_activity(
                    inputs.watch,
                    "compiling",
                    inputs.bin_label,
                    Some((state.next_row, state.walk.len())),
                    1,
                    "lowering",
                    elapsed_ms,
                );
            }
            let row = state.next_row;
            state.next_row += 1;
            let tabled = state.walk.tabled(row);
            let symbol = state.walk.symbol(row);
            let kind = state.walk.kind(row);
            let proof = match ids.runnable(tabled) {
                Ok(proof) => proof,
                Err(why) => match inputs.failure_policy {
                    FailurePolicy::KeepGoing => {
                        let mut label = crate::engine_status::Label::EMPTY;
                        format_item_short_label(state.maker.records(), tabled, 64, &mut label);
                        let msg = std::fmt::format(core::format_args!("not runnable: {why}"));
                        failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                        state.counts.failed += 1;
                        {
                            state.outcomes.push(RowOutcome::Failed);
                        }
                        continue;
                    }
                    FailurePolicy::FailFast => {
                        let krate = crate_of_item(inputs.list, tabled, std::alloc::Global);
                        return Err(box_err(
                            ExportCliError::NotChecked {
                                krate,
                                function: tabled,
                                symbol: symbol.0,
                                row,
                                reached: state.walk.len(),
                                compiled: state.counts.compiled,
                                cached: state.counts.cached,
                                why,
                            },
                            inputs.heap,
                        ));
                    }
                },
            };
            let enclosers =
                crate::test_drive::suite_cache::local_enclosers_of(&state.walk, row, tabled);
            let mut verify_maker = LazyVerifyMaker {
                maker: &mut state.maker,
                shared: inputs.shared_front,
                enclosers: &enclosers,
                ids,
                verified: &mut state.verified,
                prepared: false,
                uncached_verifies: 0,
                verify_ns: 0,
                last_verified_closed: None,
            };
            let lir_only_instance = kind == RowKind::Instance
                && matches!(inputs.walk_lto_capture, Some((_, _, EmitMode::LirOnly)));
            let lir_key_ctx = lir_key_ctx_for(&state.walk, row, ids, inputs.walk_lto_capture);
            let shared = std::alloc::Global;
            let step_unwound = crate::work::unwinding_msg(
                || {
                    step_row_serial_with_edges(
                        &mut state.walk,
                        row,
                        ids,
                        &mut state.codes,
                        lir_only_instance,
                        lir_key_ctx,
                        inputs.builder,
                        &mut verify_maker,
                        &proof,
                        &state.edge_recorder.prev,
                        MOST_WALKED,
                        &mut state.scratch,
                        &mut serial_made_buf,
                        shared,
                    )
                },
                shared,
            );
            uncached_verifies = uncached_verifies.saturating_add(verify_maker.uncached_verifies);
            state.counts.verify_ns = state.counts.verify_ns.saturating_add(verify_maker.verify_ns);
            let verified_closed = verify_maker.last_verified_closed;
            drop(verify_maker);
            let step = match step_unwound {
                Ok(step) => step,
                Err(panic_msg) => match inputs.failure_policy {
                    FailurePolicy::KeepGoing => {
                        let mut label = crate::engine_status::Label::EMPTY;
                        format_item_short_label(state.maker.records(), tabled, 64, &mut label);
                        failures.record(tabled, symbol.0, label.as_str(), panic_msg.as_str(), true);
                        state.counts.failed += 1;
                        {
                            state.outcomes.push(RowOutcome::Failed);
                        }
                        continue;
                    }
                    FailurePolicy::FailFast => {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!("panicked: {}", panic_msg.as_str()),
                                    std::alloc::Global,
                                ),
                            },
                            inputs.heap,
                        ));
                    }
                },
            };
            match step {
                Ok((Stepped::Found(key), was_edge_hit, resolved_lir_key, _, _)) => {
                    state.counts.cached += 1;
                    if let Some(lk) = resolved_lir_key {
                        {
                            set_row_lir_key(&mut state.row_lir_keys, row, lk);
                        }
                    }
                    let outcome = if was_edge_hit && lir_only_instance {
                        RowOutcome::LirStubKeyed(key)
                    } else if was_edge_hit {
                        RowOutcome::Keyed(key)
                    } else {
                        found_outcome(&state.codes, key, inputs.heap)?
                    };
                    state.edge_recorder.record_row(
                        &state.walk,
                        row,
                        key,
                        was_edge_hit,
                        verified_closed,
                        ids,
                        inputs.heap,
                    )?;
                    {
                        state.outcomes.push(outcome);
                    }
                }
                Ok((Stepped::Made(key), _, resolved_lir_key, _, adopted_handoff)) => {
                    if adopted_handoff {
                        state.counts.cached += 1;
                    } else {
                        state.counts.compiled += 1;
                    }
                    if !adopted_handoff && kind == RowKind::Instance {
                        match inputs.dep_air_pool.keep(
                            ids.lookup(),
                            inputs.crates.snapshot(),
                            tabled,
                            || state.maker.encode_air_in(tabled, std::alloc::Global),
                        ) {
                            Some(DepBodyIrWriteback::Root(key)) => {
                                state.dep_typed_program.push(key);
                            }
                            Some(DepBodyIrWriteback::Put(record)) => {
                                state.pending_body_ir_puts.push(record)
                            }
                            None => {}
                        }
                    }
                    let made_bytes = serial_made_buf.as_slice();
                    let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                    let is_closed = record_verified_made(
                        &mut state.verified,
                        symbol,
                        tabled,
                        state.walk.name(row),
                        made_bytes,
                        key,
                        ids,
                        inputs.builder,
                    );
                    state.edge_recorder.record_row(
                        &state.walk,
                        row,
                        key,
                        false,
                        is_closed,
                        ids,
                        inputs.heap,
                    )?;
                    if let Some(lk) = resolved_lir_key {
                        {
                            set_row_lir_key(&mut state.row_lir_keys, row, lk);
                        }
                    }
                    if let Some(top) = state.top_stats.as_mut() {
                        if let Some(sizes) = state.maker.take_last_make() {
                            top.record_sizes(&sizes);
                        }
                    }
                    if is_stub {
                        {
                            state.outcomes.push(RowOutcome::LirStubKeyed(key));
                        }
                    } else {
                        {
                            state.outcomes.push(RowOutcome::Keyed(key));
                        }
                    }
                }
                Ok((Stepped::Unkeyed(_), _, _, captured_lir, _)) => {
                    state.counts.unkeyed += 1;
                    if let Some(top) = state.top_stats.as_mut() {
                        if let Some(sizes) = state.maker.take_last_make() {
                            top.record_sizes(&sizes);
                        }
                    }
                    let made_bytes = serial_made_buf.as_slice();
                    let is_stub = made_bytes.starts_with(LIR_STUB_MAGIC);
                    if lir_only_instance && (!is_stub || captured_lir.is_none()) {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!(
                                        "LIR-only serial export_walk returned missing stub/BLZLIR02 for row {row} (is_stub={is_stub}, has_lir={}, Rule 3)",
                                        captured_lir.is_some()
                                    ),
                                    std::alloc::Global,
                                ),
                            },
                            inputs.heap,
                        ));
                    }
                    let mut copied: Vec<u8> =
                        Vec::with_capacity(made_bytes.len());
                    copied.extend_from_slice(made_bytes);
                    if is_stub {
                        {
                            state
                                .outcomes
                                .push(RowOutcome::LirStub { stub: copied, lir: captured_lir });
                        }
                    } else {
                        {
                            state.outcomes.push(RowOutcome::Unkeyed(copied));
                        }
                    }
                }
                Err(why)
                    if row >= inputs.root_count
                        && kind == RowKind::Instance
                        && why.scope() == blaze_ladder::scope::Scope::One =>
                {
                    let stub_bytes = make_unbuilt_stub_record(
                        inputs.builder.isa.arch,
                        symbol,
                        format_args!("blaze build: called unbuilt function: {why}"),
                        inputs.heap,
                    )
                    .map_err(|e| box_err(e, inputs.heap))?;
                    state.counts.stubs += 1;
                    {
                        state.outcomes.push(RowOutcome::UnbuiltStub(stub_bytes));
                    }
                }
                Err(why) => {
                    if why.scope() == blaze_ladder::scope::Scope::Suite {
                        return Err(box_err(
                            ExportCliError::Walk {
                                symbol: symbol.0,
                                shown: owned_fmt(
                                    format_args!("{why}"),
                                    std::alloc::Global,
                                ),
                            },
                            inputs.heap,
                        ));
                    }
                    match inputs.failure_policy {
                        FailurePolicy::KeepGoing => {
                            let mut label = crate::engine_status::Label::EMPTY;
                            format_item_short_label(state.maker.records(), tabled, 64, &mut label);
                            let msg = std::fmt::format(core::format_args!("{why}"));
                            failures.record(tabled, symbol.0, label.as_str(), msg.as_str(), false);
                            state.counts.failed += 1;
                            {
                                state.outcomes.push(RowOutcome::Failed);
                            }
                        }
                        FailurePolicy::FailFast => {
                            return Err(box_err(
                                ExportCliError::Walk {
                                    symbol: symbol.0,
                                    shown: owned_fmt(
                                        format_args!("{why}"),
                                        std::alloc::Global,
                                    ),
                                },
                                inputs.heap,
                            ));
                        }
                    }
                }
            }
        }
    }
    let mut walk_ns = inputs.phases.since(walk_began);
    drop(serial_made_buf);

    if !failures.is_empty() {
        let mut report = String::new();
        inputs.watch.see(blaze_cli_core::status::Step::Says);
        let (total, unique_signatures) =
            match failures.format_dedup_report(inputs.failure_policy, &mut report) {
                Ok(counts) => counts,
                Err(why) => {
                    writeln!(inputs.err, "incomplete walk failure report: {why}")
                        .map_err(CliError::Out)?;
                    (failures.len(), 0)
                }
            };
        for line in report.as_str().lines() {
            writeln!(inputs.err, "{line}").map_err(CliError::Out)?;
        }
        return Err(box_err(
            ExportCliError::WalkFailures {
                total,
                unique_signatures,
                policy: inputs.failure_policy,
            },
            inputs.heap,
        ));
    }
    // Both callers report the original unbuilt rows using the live maker. Leave
    // those outcomes intact and return without publishing this walk's roots.
    if state.counts.stubs != 0 {
        return Ok(walk_ns);
    }

    Ok(walk_ns)
}

pub(super) fn publish_export_walk<D: blaze_core::Driver>(
    inputs: &WalkInputs<'_, '_, '_>,
    state: &mut WalkState<'_, '_, D>,
) -> Result<(), CliError> {
    // Flush deduplicated dep/toolchain `Typed` and `BZAIR01` records buffered during the parallel
    // walk in one post-walk batch before committing roots.
    check_walk_live()?;
    flush_worker_typed_batches(
        state.lent,
        &mut state.pending_typed_batches,
        &mut state.dep_typed_program,
        &mut state.dep_typed_toolchain,
        inputs.heap,
    )?;
    flush_dep_body_ir_puts(
        state.lent,
        &mut state.pending_body_ir_puts,
        &mut state.dep_typed_program,
        &mut state.dep_typed_toolchain,
        inputs.heap,
    )?;

    // Commit and root all compiled `CodeRecord`s, persisted `BLZCEG01` walk edge caches, and
    // dep/toolchain `Typed` batches BEFORE LTO or `blaze_export::export()` runs, so a
    // downstream LTO/linker/output failure never discards compiled work, and unlent store arena
    // chunks are freed before linking.
    state
        .verified
        .save_split(
            state.lent,
            inputs.export_verified_id,
            *inputs.today.certificate.bytes(),
            inputs.closed_crates_digest,
            std::alloc::Global,
        )
        .map_err(|why| box_err(ExportCliError::VerifiedCache { at: "save", why }, inputs.heap))?;
    state.edge_recorder.save_into(
        state.lent,
        inputs.build_shape,
        *inputs.today.certificate.bytes(),
        inputs.closed_crates_digest,
        inputs.lto_producer_digest,
        &mut state.dep_typed_program,
        inputs.heap,
    )?;
    check_walk_live()?;
    checkpoint_export_roots(
        state.lent,
        inputs.today,
        inputs.builder.toolchain,
        &mut state.codes,
        &state.maker.typing().kept,
        state.dep_typed_program.as_slice(),
        state.dep_typed_toolchain.as_slice(),
        &[],
        inputs.heap,
    )
}

/// `.init_array` / `__mod_init_func` initializer statics.
#[inline(never)]
pub(super) fn seed_export_walk_roots(
    roots: &Roots,
    inits: &[(blaze_id::ItemKey, Option<u32>)],
    heap: std::alloc::Global,
) -> Result<(Walk, std::vec::Vec<InitStatic>), CliError> {
    let mut walk = Walk::new_in(std::alloc::Global);
    let mut root_order = {
        let alloc = std::alloc::Global;
        let mut order = std::vec::Vec::with_capacity(roots.len());
        order.extend(0..roots.len());
        order
    };
    root_order.sort_unstable_by(|&a, &b| {
        let (ta, na) = roots.row(a);
        let (tb, nb) = roots.row(b);
        nb.len()
            .cmp(&na.len())
            .then_with(|| ta.cmp(&tb))
            .then_with(|| na.cmp(nb))
            .then_with(|| a.cmp(&b))
    });
    for &i in root_order.iter() {
        walk.root::<RunError>(roots.row(i), MOST_WALKED).map_err(|why| {
            box_err(
                ExportCliError::Walk {
                    symbol: roots.entry.0,
                    shown: owned_fmt(format_args!("{why}"), std::alloc::Global),
                },
                heap,
            )
        })?;
    }
    drop(root_order);
    let mut rust_inits = {
        let alloc = std::alloc::Global;
        std::vec::Vec::with_capacity(inits.len())
    };
    for &(init_item, priority) in inits.iter() {
        let checker_item = blaze_ladder::front2::keys::checker_of(init_item);
        let init_sym = blaze_ladder::symbols::static_symbol(checker_item);
        walk.root_static::<RunError>(checker_item, MOST_WALKED).map_err(|why| {
            box_err(
                ExportCliError::Walk {
                    symbol: init_sym.0,
                    shown: owned_fmt(format_args!("{why}"), std::alloc::Global),
                },
                heap,
            )
        })?;
        {
            rust_inits.push(InitStatic { symbol: init_sym, priority });
        }
    }
    Ok((walk, rust_inits))
}
