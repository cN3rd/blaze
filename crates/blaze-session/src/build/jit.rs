//! Default JIT-on-call `blaze build` (`--jit`): resolves minimal `RunIds`, cached `NativeImage`,
//! commits `JIT_BUILD_SHAPE` boot roots exactly once through the
//! linear [`JitRootBudget`] token, pins the cert's `.answer`/`.reach*` roots, renews the launch descriptor
//! without reading its held keys, and emits a directly-executable self-describing `blaze-launcher` binary.

use blaze_ladder::body_ids::{EntryBuffer, RowKind, Scratch, Stepped};
use blaze_ladder::front2::program::WorldImage;
use blaze_ladder::front2::program::lazy::SharedLazyFrontHandle;
use blaze_ladder::run::closure::SharedTyping;
use blaze_ladder::run::make_one::MOST_WALKED;
use blaze_ladder::run::special::run_roots;
use std::vec::Vec;
use blaze_run::guarded::GuardedVec;
use foldhash::fast::FixedState;
use hashbrown::HashSet as Set;
use std::io::Write as _;

use crate::body_types::{SyncPackDirs, TreesSeen};
use crate::code_pool::{CodePool, DepBodyIrPool, DepBodyIrWriteback, MAX_WORKERS};
use crate::compile_stats::CompileTopStats;
use crate::engine_check::{DeclaredCalls, Standing};
use crate::engine_records::EngineRecords;
use crate::engine_start::{RunProcs, StartError, body_ids_with_root, end_procs, start_facts};
use crate::phases::Phases;
use crate::{CliError, program, run_names, run_package};
use blaze_cli_store_ops::code_store::HomeCodeStore;

use super::assemble::crate_of_item;
use super::error::{ExportCliError, box_err, owned_fmt, owned_str};
use super::link::{ensure_output_parent_dir, write_executable};
use super::walk::{
    ExportWalkCounts, WalkInputs, WalkState, check_walk_live, publish_export_walk,
    report_unbuilt_stubs, seed_export_walk_roots, stage_export_walk,
};
use super::walk_cache::{
    EXPORT_VERIFIED_DOMAIN, JIT_BUILD_SHAPE, LazyVerifyMaker,
    WalkEdgeRecorder, checkpoint_export_roots, record_verified_made, step_row_serial_with_edges,
};
use super::{build_program_shape, report_build_activity};

/// A speculative make may only consume its producing check. In particular
/// it cannot start a second workspace check or wait for a sibling worker.
struct EntryColumns<'a> {
    front: &'a SharedLazyFrontHandle,
    current: (blaze_typeck::ItemKey, &'a [u8]),
    alloc: std::alloc::Global,
}

impl blaze_ladder::front2::program::lazy::typed::KeptBodies for EntryColumns<'_> {
    fn source(
        &mut self,
        key: blaze_typeck::ItemKey,
    ) -> Result<
        blaze_ladder::front2::program::lazy::typed::BodySource,
        blaze_ladder::front2::program::lazy::typed::TypedGap,
    > {
        use blaze_ladder::front2::program::lazy::typed::{BodySource, TypedGap};
        let other;
        let bytes = if key == self.current.0 {
            self.current.1
        } else {
            other = self.front.get_typed_bytes(key).ok_or(TypedGap::NoRecord { key })?;
            other.as_slice()
        };
        blaze_typeck::checked_record::decode(bytes)
            .map(BodySource::Read)
            .map_err(|why| TypedGap::Record { key, why })
    }
}

impl crate::engine_check::EarlyEntry {
    pub(crate) fn take(
        &mut self,
        item: blaze_typeck::ItemKey,
        symbol: [u8; 32],
        name: &[u8],
    ) -> Option<crate::engine_check::EarlyCode> {
        if item == self.item && self.symbol.map_or(true, |entry| entry == symbol) {
            return self.bytes.take();
        }
        let mut calls = self.calls.lock();
        let call = calls.orders.get_mut(&item)?;
        if call.name.as_slice() != name
            || blaze_ladder::symbols::fn_symbol_of_name(name).0 != symbol
        {
            return None;
        }
        call.code.take()
    }
}

type OrderRecords<'n> =
    (blaze_ladder::run::make_one::NamesRecords<'n>, &'n crate::front_load::StoreLoad<'n>);

impl crate::engine_check::EarlyCalls {
    fn append(
        &mut self,
        children: DeclaredCalls,
        probe: &mut std::vec::Vec<blaze_typeck::ItemKey>,
    ) {
        for (item, name) in children {
            if self.orders.len() + 1 >= super::walk::WALK_LOOKAHEAD {
                break;
            }
            if !self.orders.contains_key(&item) {
                self.orders.insert(
                    item,
                    crate::engine_check::EarlyCall {
                        name,
                        claimed: false,
                        code: None,
                        children: None,
                    },
                );
                probe.push(item);
            }
        }
    }
}

impl crate::engine_check::EarlyJit {
    fn declarations(
        entry: blaze_typeck::ItemKey,
        bytes: &[u8],
    ) -> Result<DeclaredCalls, String> {
        let words = |args: core::fmt::Arguments<'_>| {
            String::from(std::fmt::format(core::format_args!("{args}")).as_str())
        };
        let mut calls = Vec::new();
        let view = blaze_ladder::code_records::EntryView::read(bytes)
            .map_err(|why| words(format_args!("{why}")))?;
        view.each_declared(
            |decl| {
                if calls.len() + 1 < super::walk::WALK_LOOKAHEAD && decl.tabled != entry {
                    let ground = blaze_ladder::symbols::fn_symbol(
                        decl.tabled,
                        blaze_typeck::List::EMPTY,
                        blaze_typeck::PTys::EMPTY,
                        std::alloc::Global,
                    )
                    .map_err(|why| words(format_args!("{why:?}")))?;
                    if ground == blaze_ladder::symbols::fn_symbol_of_name(decl.name) {
                        calls.push((decl.tabled, (decl.name).to_vec()));
                    }
                }
                Ok(())
            },
            |why| words(format_args!("{why}")),
        )?;
        Ok(calls)
    }

    /// Each declaration and body probes once after publication. No front,
    /// loader, or maker is called with the order index locked.
    /// The order map is append-only. The initial key is checked below and
    /// `append` inserts every child before queueing it, so both lookups
    /// retain their keys across the unlocked make.
    pub(crate) fn emit_call<'n>(
        &self,
        item: blaze_typeck::ItemKey,
        mut open: impl FnMut() -> Option<OrderRecords<'n>>,
        heap: std::alloc::Global,
    ) {
        let Some(entry) = self.emitted.get() else { return };
        if !entry.calls.lock().orders.contains_key(&item) {
            return;
        }
        let mut pending = {
            let alloc = std::alloc::Global;
            let mut pending = std::vec::Vec::new();
            pending.push(item);
            pending
        };
        let mut at = 0;
        while let Some(&callee) = pending.get(at) {
            at += 1;
            if self.front.get_typed_bytes(callee).is_none() {
                continue;
            }
            let name = {
                let mut calls = entry.calls.lock();
                let Some(call) = calls.orders.get_mut(&callee) else { return };
                if call.claimed {
                    continue;
                }
                call.claimed = true;
                call.name.clone()
            };
            let Some((names, load)) = open() else { return };
            let mut children = Vec::new();
            let code = self.make_ready(callee, entry.item, &name, names, load, heap).map(|made| {
                made.and_then(|bytes| {
                    children = Self::declarations(entry.item, &bytes)?;
                    Ok(bytes)
                })
            });
            let mut calls = entry.calls.lock();
            let Some(call) = calls.orders.get_mut(&callee) else { return };
            call.code = code;
            call.children = Some(children);
            loop {
                let next = calls.next;
                let Some((_, row)) = calls.orders.get_index_mut(next) else { break };
                let Some(ready) = row.children.take() else { break };
                calls.next += 1;
                {
                    calls.append(ready, &mut pending);
                }
            }
        }
    }

    /// Runs on the producer, before its stretch is reset. No store or walk
    /// capability crosses this boundary. Failure belongs to this attempt
    /// only and cannot replace a later frontend diagnostic.
    #[inline(never)]
    pub(crate) fn emit_entry<'n>(
        &self,
        item: blaze_typeck::ItemKey,
        lib: blaze_id::ItemKey,
        mut open: impl FnMut() -> Option<OrderRecords<'n>>,
        heap: std::alloc::Global,
    ) {
        use crate::engine_check::{EarlyCalls, EarlyEntry};
        use blaze_ladder::front2::source::NamesSource;

        let Some((names, load)) = open() else { return };
        let Some(root) = names.records.root_module(0) else { return };
        if names.records.home_of(lib) != Some(root) || names.records.member_owner(lib).is_some() {
            return;
        }
        let words = |args: core::fmt::Arguments<'_>| {
            String::from(std::fmt::format(core::format_args!("{args}")).as_str())
        };
        let mut symbol = None;
        let mut calls = EarlyCalls {
            orders: indexmap::IndexMap::with_hasher(foldhash::fast::FixedState::default()),
            next: 0,
        };
        let mut pending = {
            let alloc = std::alloc::Global;
            std::vec::Vec::new()
        };
        let result = (|| {
            let roots = blaze_ladder::run::special::roots(
                names.records,
                names.frame,
                std::alloc::Global,
                std::alloc::Global,
            )
            .map_err(|why| words(format_args!("{why}")))?;
            let entry = crate::run_parent::Start::maker_entry(&roots);
            if entry != Some(item) {
                // A hosted program's exported entry can be distinct from main.
                return Ok(None);
            }
            let row = roots.shim().map_or_else(|| roots.root(0), |shim| shim.main);
            symbol = Some(row.symbol.0);
            let Some(code) = self.make_ready(item, item, row.name, names, load, heap) else {
                return Ok(None);
            };
            let bytes = code?;
            let children = Self::declarations(item, &bytes)?;
            {
                calls.append(children, &mut pending);
            }
            Ok(Some(bytes))
        })();
        let bytes = match result {
            Ok(None) => return,
            Ok(Some(bytes)) => Ok(bytes),
            Err(why) => Err(why),
        };
        self.emitted.get_or_init(|| {
            std::boxed::Box::new_in(
                EarlyEntry {
                    item,
                    builder: self.builder,
                    symbol,
                    bytes: Some(bytes),
                    calls: parking_lot::Mutex::new(calls),
                },
                std::alloc::Global,
            )
        });
        for &callee in pending.as_slice() {
            self.emit_call(callee, &mut open, heap);
        }
    }

    #[inline(never)]
    fn make_ready(
        &self,
        item: blaze_typeck::ItemKey,
        entry: blaze_typeck::ItemKey,
        name: &[u8],
        names: blaze_ladder::run::make_one::NamesRecords<'_>,
        load: &crate::front_load::StoreLoad<'_>,
        heap: std::alloc::Global,
    ) -> Option<crate::engine_check::EarlyCode> {
        use blaze_ladder::front2::program::lazy::typed::TypedGap;
        let words = |args: core::fmt::Arguments<'_>| {
            String::from(std::fmt::format(core::format_args!("{args}")).as_str())
        };
        let result = (|| {
            // A missing speculative body must still pass through the loader's
            // refusal and expansion checks below.
            let Some(body) = self.front.get_typed_bytes(item) else { return Ok(None) };
            let proof = crate::run_ids::Checked::Clean
                .runs(item)
                .map_err(|why| words(format_args!("{why}")))?;
            let typing = blaze_ladder::run::make_one::ByKind::new(EntryColumns {
                front: &self.front,
                current: (item, body.as_slice()),
                alloc: std::alloc::Global,
            });
            let mut maker = CodePool::serial_maker::<crate::run_ids::Runnable, _>(
                names,
                Some(entry),
                blaze_ladder::run::special::MakerStart::ByRule,
                typing,
                &self.builder,
                Some(blaze_ladder::run::make_one::MakeWatch::silent()),
                Some(&self.front),
                None,
                None,
                std::alloc::Global,
            );
            // A ground entry never participates in generic poly-code reuse.
            let order = blaze_ladder::body_ids::Order {
                tabled: item,
                kind: RowKind::Instance,
                checked_body_digest: None,
            };
            let mut bytes = EntryBuffer::new();
            match maker.make_order(order, &proof, name, &mut bytes) {
                Ok(()) => {
                    let mut owned = Vec::with_capacity(bytes.len());
                    owned.extend_from_slice(&bytes);
                    Ok(Some(crate::engine_check::EarlyProduct {
                        name: (name).to_vec(),
                        body: body.clone(),
                        lower: None,
                        code: owned,
                    }))
                }
                Err(
                    why @ blaze_ladder::body_ids::WalkError::Make {
                        why:
                            blaze_ladder::run::RunError::Front2(
                                blaze_ladder::front2::program::Front2Refusal::Lazy(
                                    blaze_ladder::front2::program::lazy::LazyRefusal::Typed {
                                        gap: TypedGap::Record { .. },
                                        ..
                                    },
                                ),
                            ),
                        ..
                    },
                ) => Err(words(format_args!("{why}"))),
                // Only the ordinary walk has the complete sources and the command's
                // failure policy. Reissue item refusals there, including local bodies.
                Err(why) if why.scope() == blaze_ladder::scope::Scope::One => Ok(None),
                Err(why) => Err(words(format_args!("{why}"))),
            }
        })();
        let bytes = match (result, load.refused()) {
            (Err(error), Some((at, why))) => {
                Err(words(format_args!("{error} (crate {at}: {why})")))
            }
            (Ok(_), Some((at, why))) => Err(words(format_args!("cannot open crate {at}: {why}"))),
            (Ok(bytes), None) => Ok(bytes),
            (Err(why), None) => Err(why),
        };
        if let Some(expansion) =
            load.with_first_unserved_error_since(0, |why| words(format_args!("{why}")))
        {
            return Some(Err(match bytes {
                Ok(_) => expansion,
                Err(why) => words(format_args!("{why} (expansion: {expansion})")),
            }));
        }
        bytes.transpose()
    }
}

/// Linear single-commit root budget for default JIT-on-call `blaze build` (Rules 73, 74, 96).
///
/// Intentionally neither `Copy` nor `Clone`: consuming `self` in [`JitRootBudget::commit_boot_only`]
/// or via a walk checkpoint makes double-writing `jit_today` impossible at compile time and returns
/// [`JitRootsCommitted`] as proof before launcher emission.
pub(super) struct JitRootBudget {
    today: crate::start_list::Today,
    extra_keys: std::vec::Vec<blaze_cas::Key>,
}

/// Proof token returned once [`JitRootBudget`] has rooted JIT boot tables.
pub(super) struct JitRootsCommitted(());

impl JitRootBudget {
    pub(super) fn new(
        today: crate::start_list::Today,
        extra_keys: std::vec::Vec<blaze_cas::Key>,
    ) -> Self {
        Self { today, extra_keys }
    }

    pub(super) fn commit_boot_only<D: blaze_core::Driver>(
        self,
        lent: &blaze_cas::plain::Lent<D, crate::store::plain_place::StoreAlloc>,
        heap: std::alloc::Global,
    ) -> Result<JitRootsCommitted, CliError> {
        crate::store::roots::keep_program(lent, &self.today, None, self.extra_keys.as_slice())
            .map_err(|why| {
                box_err(ExportCliError::KeepRoots { class: "jit program", why }, heap)
            })?;
        Ok(JitRootsCommitted(()))
    }

    /// Consumes the budget once a walk (`publish_export_walk` or `checkpoint_export_roots`)
    /// has already persisted `self.today` and `self.extra_keys`.
    fn committed_via_checkpoint(self) -> JitRootsCommitted {
        JitRootsCommitted(())
    }
}

/// A lazily opened dependency can fail during lowering. Inspect the final
/// refusal after all consumers have finished, before spending any root budget.
fn publish_jit<T>(
    refused: Option<&'static str>,
    publish: impl FnOnce() -> Result<T, CliError>,
) -> Result<T, CliError> {
    if let Some(why) = refused {
        return Err(CliError::RunNames(run_names::RunNamesError::Trees { why }));
    }
    check_walk_live()?;
    publish()
}

#[cfg(test)]
#[test]
fn failed_or_cancelled_frontend_cannot_publish_a_jit_root() {
    use crate::store::{Home, HomeRoot};
    use crate::store::plain_place::Facts;
    use blaze_cas::plain::{Liveness, Namespace, Settings};
    use blaze_ids::ContentId;

    let heap = std::alloc::Global;
    let alloc = std::alloc::Global;
    for (refused, cancelled) in [(Some("missing crate tree"), false), (None, true), (None, false)] {
        let root = tempfile::tempdir_in(".").expect("store home");
        let home_path = root.path().canonicalize().expect("absolute home");
        let home = Home::of(Some(HomeRoot::UserHome(home_path.to_str().expect("utf8 home")))).expect("store home");
        let lent = home.open_store_with_liveness(&Settings::default(), Facts { boot: Some(1), nonce: 1 }, Liveness::Reached, alloc).expect("open store");
        let table = blaze_cas::Key(ContentId([1; 32]));
        lent.put(&table, Namespace::LOCAL, blaze_keyed::kind::ReservedTag::Drive.tag(), b"boot")
            .expect("stage boot");
        let today = crate::start_list::Today {
            name: crate::start_list::ListName::of(&ContentId([2; 32])),
            certificate: crate::start_list::Certificate::for_tests([3; 32]),
            tables: [table; 2],
        };
        let name = crate::store::roots::RootName::program(&today.name);
        let budget = JitRootBudget::new(today, { std::vec::Vec::new() });
        let interrupt = cancelled.then(|| {
            let guard = blaze_core::interrupt::CommandInterrupt::install_with(
                blaze_core::interrupt::CommandInterruptOpts { tty_restore: Some(false) },
            ).expect("install interrupt");
            blaze_core::interrupt::CancelToken::active().cancel(blaze_core::run_signals::By::Interrupt);
            guard
        });
        let result = publish_jit(refused, || budget.commit_boot_only(&lent, heap));
        let success = refused.is_none() && !cancelled;
        match result {
            Ok(_) => assert!(success),
            Err(error) => {
                assert!(!success);
                if let Some(expected) = refused {
                    let CliError::RunNames(run_names::RunNamesError::Trees { why }) = &error else {
                        panic!("lost tree diagnostic");
                    };
                    assert_eq!(*why, expected);
                } else {
                    assert!(error.to_string().contains("interrupted"), "{error}");
                }
                drop(error);
            }
        }
        drop(interrupt);
        lent.commit().expect("even a later commit cannot publish rejected roots");
        assert_eq!(lent.has_root(name.as_str()), success);
    }
}

/// Telemetry produced by [`run_parallel_stub_check_walk`] when `blaze build --compile-all` runs
/// a parallel dev-profile reachability walk without ThinLTO or AOT Mach-O/ELF linking.
#[derive(Clone, Copy, Default)]
pub(super) struct StubCheckWalkSummary {
    walk_ns: u64,
    verify_ns: u64,
    compiled: usize,
    cached: usize,
    edge_hits: usize,
    unkeyed: usize,
    total_reachable: usize,
}

/// Runs a parallel dev-profile reachability and lowering walk (`EmitMode::Full`, ZERO ThinLTO,
/// ZERO assembly, ZERO Mach-O/ELF linking) for `blaze build --compile-all`.
///
/// Uses [`program::run_builder`] so compiled `CodeRecord`s share the exact dev-profile `CodeKey`s
/// with `blaze run` / `jit-exec` and stay flushed and rooted in `HomeCodeStore` for instant reuse
/// when `counts.stubs == 0`. Always refuses with [`ExportCliError::UnbuiltStubs`] before emitting any
/// launcher executable if any reached function lowers to an unbuilt stub.
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "parallel dev-profile stub-check walk borrows command-scoped build tables directly without LTO or linking"
)]
fn run_parallel_stub_check_walk<'f, 'm, 'i>(
    standing: &mut Standing<'f, 'm>,
    picked: &run_package::Program<'_>,
    found: &run_names::Found<'m>,
    owner: run_names::Owner,
    list: &blaze_world::crate_list::CrateList<'static>,
    native_send: Option<crate::engine_native::NativeSend<'_>>,
    ids: crate::run_ids::ReadableRunIds<'i>,
    world: Option<WorldImage<'_>>,
    facts: &mut crate::work::Facts<'f, crate::sweep::FromMeta>,
    read: &mut EngineRecords<'m>,
    seen: &TreesSeen,
    jit_boot_shape: blaze_ids::ContentId,
    builder: blaze_ladder::code_records::Builder,
    budget: JitRootBudget,
    bundle: Option<&mut Vec<u8>>,
    failure_policy: crate::code_pool::FailurePolicy,
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
) -> Result<(StubCheckWalkSummary, JitRootsCommitted), CliError> {
    let (root, frame, heap, lent) =
        (standing.checkout, standing.frame, standing.heap, standing.lent);

    let pack_dirs = SyncPackDirs::default();
    let typed = crate::engine_body_record::TypedFrom {
        lent,
        records: standing.records(),
        alloc: std::alloc::Global,
    };
    let env = &facts.fetch_env;
    let sdk = standing.sdk_for_procs();
    let probes = standing.probes_for_procs();
    let inputs = RunProcs {
        root,
        snapshot: found.snapshot(),
        graph: standing.graph,
        env,
        sdk,
        probes,
        scripts_producer: standing.producers.get::<blaze_ids::producer::Scripts>(),
        names: standing.names,
        reflect_patches: standing.reflect_patches,
    };
    let maker_procs = crate::job_texts::MadeOnce::new(|| inputs.make());
    let procs = crate::job_texts::Procs::ByNeed(&maker_procs);

    let scope_records = crate::front_load::ScopeRecords::new(
        found.snapshot(),
        blaze_world::crate_list::CrateGraph::len(list),
        heap,
    );
    let impl_shelf: Option<&dyn blaze_ladder::front2::buckets::ShelfSource> =
        Some(standing.impl_shelf);
    let run_storage = run_names::RunStorage::default();
    let crates = run_names::crates_of_by_need(
        found,
        owner,
        &mut *standing.store,
        &mut facts.bodies,
        read,
        &scope_records,
        env,
        &pack_dirs,
        &run_storage,
        heap,
    )
    .map_err(CliError::RunNames)?;
    let (packs, _) = facts
        .bodies
        .lazy_trees(env, standing.graph.out, *list)
        .map_err(|why| CliError::RunNames(run_names::RunNamesError::Trees { why }))?;
    let names_storage = run_names::NamesStorage::default();
    let names = run_names::names_in(root, crates, procs, seen, impl_shelf, &names_storage)
        .map_err(|why| CliError::RunNames(why.into()))?;
    super::completeness::audit_jit_runnability(names, found, ids, std::alloc::Global)?;

    watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Roots));
    let native_export_items: &[blaze_id::ItemKey] = native_send.map_or(&[], |s| s.items);
    let roots = run_roots(
        names.records,
        names.lang_crates,
        builder.settings.panic,
        native_export_items,
        names.frame,
        std::alloc::Global,
        std::alloc::Global,
    )
    .map_err(|why| {
        box_err(
            ExportCliError::Roots { shown: owned_fmt(format_args!("{why}"), std::alloc::Global) },
            heap,
        )
    })?;

    let maker_entry = crate::run_parent::Start::maker_entry(&roots);
    let front = standing.take_walk_front(&ids)?;
    let early = standing.early_jit.take().filter(|row| {
        row.builder == builder && maker_entry == Some(row.item)
    });
    let backing_heads = standing.frozen_heads_for(list)?;
    let backing_poly_code =
        crate::engine_seeds::StandingPolyCodeBacking::from_store(standing.store, std::alloc::Global)?;
    let shared_front: SharedLazyFrontHandle = std::sync::Arc::new_in(
        front.with_backing_heads(backing_heads).with_backing_poly_code(backing_poly_code),
        std::alloc::Global,
    );
    let export_workers =
        usize::try_from(standing.workers.get().saturating_sub(1)).unwrap_or(0).min(MAX_WORKERS);

    let maker = CodePool::serial_maker_of_roots_with_world::<crate::run_ids::Runnable, _>(
        names,
        maker_entry,
        &roots,
        SharedTyping::new(typed.over(ids), &shared_front, std::alloc::Global),
        &builder,
        Some(blaze_ladder::run::make_one::MakeWatch::silent()),
        Some(&shared_front),
        None,
        None,
        std::alloc::Global,
        world,
    );
    let codes = HomeCodeStore::new(lent).with_flight_home(standing.place.home_root());

    let (walk, _rust_inits) = seed_export_walk_roots(&roots, &[], heap)?;
    let scratch = Scratch::new_in(std::alloc::Global);
    let outcomes = {
        let alloc = std::alloc::Global;
        std::vec::Vec::new()
    };
    let mut dep_typed_program = {
        let alloc = std::alloc::Global;
        std::vec::Vec::new()
    };
    {
        dep_typed_program.extend_from_slice(budget.extra_keys.as_slice());
    }
    let dep_typed_toolchain = {
        let alloc = std::alloc::Global;
        std::vec::Vec::new()
    };

    let closed_crates_digest = crate::test_cache::closed_crates_digest_of_list(
        &builder,
        list,
        &ids,
        &standing.tools,
        std::alloc::Global,
    );
    let export_verified_id =
        blaze_ids::ContentId::of(EXPORT_VERIFIED_DOMAIN, &budget.today.name.id().0);
    let mut verified = crate::test_cache::VerifiedCache::new(std::alloc::Global);
    verified
        .load_split(
            lent,
            export_verified_id,
            *budget.today.certificate.bytes(),
            closed_crates_digest,
        )
        .map_err(|why| box_err(ExportCliError::VerifiedCache { at: "load", why }, heap))?;
    let counts = ExportWalkCounts::default();
    let root_count = walk.len();

    let dev_producer_digest = crate::producers::semantic_producer(&builder).0;
    let edge_recorder = WalkEdgeRecorder::load_in(
        lent,
        jit_boot_shape,
        *budget.today.certificate.bytes(),
        closed_crates_digest,
        dev_producer_digest,
        &verified,
        &mut dep_typed_program,
        std::alloc::Global,
        heap,
    )?;

    let sync_typed_export =
        crate::engine_body_record::SyncTypedFrom { records: standing.records(), ids: ids.lookup() };
    let dep_air_pool = DepBodyIrPool::new_in(std::alloc::Global);
    let mut walk_state = WalkState {
        walk,
        next_row: 0,
        lent,
        codes,
        row_lir_keys: {
            let alloc = std::alloc::Global;
            std::vec::Vec::new()
        },
        pending_typed_batches: Vec::new(),
        pending_body_ir_puts: Vec::new(),
        dep_typed_program,
        dep_typed_toolchain,
        maker,
        verified,
        edge_recorder,
        scratch,
        outcomes,
        counts,
        top_stats: Some(CompileTopStats::new_in(std::alloc::Global)),
    };

    let mut walk_inputs = WalkInputs {
        root,
        crates,
        sync_typed_export,
        dep_air_pool: &dep_air_pool,
        shared_front: &shared_front,
        impl_shelf,
        maker_procs: &maker_procs,
        list,
        ids: &ids,
        builder: &builder,
        maker_entry,
        maker_start: roots.maker_start,
        export_workers,
        root_count,
        build_shape: jit_boot_shape,
        today: &budget.today,
        closed_crates_digest,
        export_verified_id,
        lto_producer_digest: dev_producer_digest,
        walk_lto_capture: None,
        failure_policy,
        phases,
        err: standing.err,
        watch,
        bin_label: picked.bin,
        heap,
    };
    let walk_ns = match stage_export_walk(&mut walk_inputs, &mut walk_state, early) {
        Ok(ns) => ns,
        Err(walk_err) => {
            if let Err(procs_err) = end_procs(&maker_procs, walk_inputs.err, "build") {
                drop(procs_err);
            }
            return Err(walk_err);
        }
    };
    if walk_state.counts.stubs > 0 {
        let report_res = report_unbuilt_stubs(
            &walk_state.walk,
            walk_state.outcomes.as_slice(),
            0,
            walk_state.maker.as_maker(),
            names.records,
            list,
            walk_inputs.err,
            watch,
            heap,
        );
        watch.see(blaze_cli_core::status::Step::Says);
        let procs_res = end_procs(&maker_procs, walk_inputs.err, "build");
        if let Err(report_err) = report_res {
            if let Err(procs_err) = procs_res {
                drop(procs_err);
            }
            return Err(report_err);
        }
        procs_res?;
        return Err(box_err(ExportCliError::UnbuiltStubs { count: walk_state.counts.stubs }, heap));
    }

    end_procs(&maker_procs, walk_inputs.err, "build")?;
    if let Some(image) = bundle {
        check_walk_live()?;
        super::bundle::boot_image(
            &standing.native,
            standing.target,
            native_send,
            &walk_state,
            &roots,
            &builder,
            names,
            heap,
            image,
        )?;
    }
    publish_jit(seen.refused().or_else(|| packs.refused()), || {
        publish_export_walk(&walk_inputs, &mut walk_state)
    })?;
    phases.mark("build_jit_stub_walk");
    if let Some(top_stats) = walk_state.top_stats.filter(|stats| !stats.is_empty()) {
        phases.top_compile = Some(top_stats);
    }
    let edge_hits = walk_state.walk.edge_cache_hits();
    let total_reachable = walk_state.walk.len();
    let summary = StubCheckWalkSummary {
        walk_ns,
        verify_ns: walk_state.counts.verify_ns,
        compiled: walk_state.counts.compiled,
        cached: walk_state.counts.cached,
        edge_hits,
        unkeyed: walk_state.counts.unkeyed,
        total_reachable,
    };
    Ok((summary, budget.committed_via_checkpoint()))
}

/// The profile records the first differing field, never its value. Keep
/// comparisons diagnostic only. A matching manifest cannot prove an output hit.
fn launcher_miss(previous: Option<&[u8]>, expected: &[u8]) -> Option<&'static str> {
    let Some(previous) = previous else { return Some("build_jit_slot_invalid") };
    if previous == expected {
        return None;
    }
    let lines = |byte: &u8| *byte == b'\n';
    for (old, new) in previous.split(lines).zip(expected.split(lines)) {
        if old == new {
            continue;
        }
        const FIELDS: &[(&[u8], &str)] = &[
            (b"cert=", "build_jit_cert_changed"),
            (b"blaze_hex=", "build_jit_executable_changed"),
            (b"checkout_hex=", "build_jit_checkout_changed"),
            (b"store_home_hex=", "build_jit_home_changed"),
            (b"blaze_home_hex=", "build_jit_home_changed"),
            (b"cargo_home_hex=", "build_jit_home_changed"),
            (b"sdk_root_hex=", "build_jit_sdk_changed"),
            (b"toolchain=", "build_jit_toolchain_changed"),
            (b"launcher_digest=", "build_jit_template_changed"),
        ];
        for &(field, phase) in FIELDS {
            if old.starts_with(field) && new.starts_with(field) {
                return Some(phase);
            }
        }
        break;
    }
    Some("build_jit_manifest_changed")
}

#[cfg(test)]
#[test]
fn launcher_miss_reports_manifest_changes() {
    let expected = b"version=2\ncert=abc\n";
    assert_eq!(launcher_miss(Some(expected), expected), None);
    assert_eq!(launcher_miss(None, expected), Some("build_jit_slot_invalid"));
    assert_eq!(
        launcher_miss(Some(b"version=2\ncert=def\n"), expected),
        Some("build_jit_cert_changed")
    );
    assert_eq!(
        launcher_miss(Some(b"version=2\ncert=abc"), expected),
        Some("build_jit_manifest_changed")
    );
}

type SharedLauncher = std::vec::Vec<u8>;

/// Keep the hashed snapshot alive through patching, signing and output verification.
struct PrefetchedJitLauncher {
    blaze_exe: String,
    launcher_path: String,
    geom: crate::launcher_stub::LauncherGeometry,
    launcher: SharedLauncher,
    pid: u32,
}

/// `Send`-safe typed error returned by [`prepare_jit_launcher_geometry`] when overlapping
/// `blaze-launcher` discovery/geometry prefetch on a worker (Rule 3, Rule 20).
enum LauncherPrefetchError {
    JitLauncher(String),
    /// `launcher_beside` returns `!Send` `OwnError`: recomputed on the coordinator to preserve
    /// the exact `ExportCliError::LauncherBeside(OwnError)` variant losslessly.
    RecomputeLauncherBeside(String),
    OutputPath(std::io::Error),
}

impl LauncherPrefetchError {
    fn jit(args: core::fmt::Arguments<'_>) -> Self {
        Self::JitLauncher(std::fmt::format(args))
    }

    fn into_cli_error(self, heap: std::alloc::Global) -> CliError {
        let err = match self {
            Self::JitLauncher(shown) => {
                ExportCliError::JitLauncher { shown: owned_str(shown.as_str(), std::alloc::Global) }
            }
            Self::RecomputeLauncherBeside(blaze_exe) => {
                match crate::own_process::launcher_beside(blaze_exe.as_str()) {
                    Err(why) => ExportCliError::LauncherBeside(why),
                    Ok(_) => ExportCliError::JitLauncher {
                        shown: owned_str("launcher_beside failed on prefetch worker", std::alloc::Global),
                    },
                }
            }
            Self::OutputPath(why) => ExportCliError::OutputPath(why),
        };
        box_err(err, heap)
    }
}

#[cfg_attr(
    windows,
    expect(unsafe_code, reason = "GetCurrentProcessId reads only the current process")
)]
fn prepare_jit_launcher_geometry(
    home_root: crate::store::HomeRoot<'_>,
) -> Result<PrefetchedJitLauncher, LauncherPrefetchError> {
    let alloc = std::alloc::Global;
    let blaze_exe = std::env::current_exe().map_err(|why| {
        LauncherPrefetchError::jit(
            format_args!("current blaze executable path unavailable: {why}"),
        )
    })?;
    let blaze_exe = blaze_exe.to_str().ok_or_else(|| {
        LauncherPrefetchError::jit(
            format_args!("current blaze executable path is not UTF-8"),
        )
    })?;
    let launcher_path = crate::own_process::launcher_beside(&blaze_exe).map_err(|why| {
        drop(why);
        LauncherPrefetchError::RecomputeLauncherBeside(String::from(blaze_exe))
    })?;
    // Ensure `<blaze_home>/run` exists and compute the deterministic geometry sidecar path.
    home_root.open_subpath(blaze_paths::home::RUN).map_err(|why| {
        LauncherPrefetchError::jit(
            format_args!("opening launcher geometry directory: {why}"),
        )
    })?;
    let path_hash = *blake3::hash(launcher_path.as_str().as_bytes()).as_bytes();
    let sidecar_rel = std::fmt::format(core::format_args!(
            "{}/launcher-geom-{}.bin",
            blaze_paths::home::RUN,
            const_hex::display(&path_hash[..8]),
        ));
    let sidecar_path = home_root.format_subpath(sidecar_rel.as_str()).map_err(|why| {
        LauncherPrefetchError::jit(
            format_args!("naming launcher geometry sidecar: {why}"),
        )
    })?;
    let sidecar_name = sidecar_path.to_str().ok_or_else(|| {
        LauncherPrefetchError::jit(
            format_args!("launcher geometry path is not UTF-8"),
        )
    })?;
    #[cfg(unix)]
    let pid = u32::try_from(rustix::process::getpid().as_raw_pid()).unwrap_or(0);
    #[cfg(windows)]
    let pid = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() };
    #[cfg(not(any(unix, windows)))]
    let pid = 0u32;
    let bytes = crate::launcher_stub::read_file_bytes(launcher_path.as_str())
        .map_err(|why| {
            LauncherPrefetchError::jit(
                format_args!("reading `{}` failed: {why}", launcher_path.as_str()),
            )
        })?;
    let launcher_digest = crate::launcher_stub::template_digest(bytes.as_slice());
    let size = bytes.len() as u64;
    let geom = if let Some(hit) = crate::launcher_stub::read_geometry_sidecar(sidecar_name)
        .filter(|g| g.matches(&launcher_digest, bytes.as_slice()))
    {
        hit
    } else {
        let slot_offset =
            crate::launcher_stub::find_stub_slot(bytes.as_slice()).map_err(|why| {
                LauncherPrefetchError::jit(
                    format_args!(
                        "locating EMBEDDED_STUB_SLOT in `{}`: {why}",
                        launcher_path.as_str()
                    ),
                )
            })?;
        let (codesig_off, page_hashes_off, page_size) = {
            #[cfg(target_os = "macos")]
            {
                match crate::launcher_stub::inspect_macho_fast_resign(
                    bytes.as_slice(),
                    slot_offset,
                    crate::launcher_stub::STUB_SLOT_SIZE,
                ) {
                    Ok(Some(info)) => (info.codesig_off, info.page_hashes_off, info.page_size),
                    Ok(None) => (0, 0, 0),
                    Err(why) => {
                        return Err(LauncherPrefetchError::jit(
                            format_args!("inspecting Mach-O signature in `{launcher_path}`: {why}"),
                        ));
                    }
                }
            }
            #[cfg(not(target_os = "macos"))]
            {
                (0u64, 0u64, 0u32)
            }
        };
        let fresh = crate::launcher_stub::LauncherGeometry {
            size,
            slot_off: u64::try_from(slot_offset).map_err(|why| {
                LauncherPrefetchError::jit(
                    format_args!("encoding launcher slot offset: {why}"),
                )
            })?,
            codesig_off,
            page_hashes_off,
            page_size,
            launcher_digest,
        };
        crate::launcher_stub::write_geometry_sidecar(sidecar_name, &fresh, pid).map_err(
            |why| {
                LauncherPrefetchError::jit(
                    format_args!("writing launcher geometry `{sidecar_name}`: {why}"),
                )
            },
        )?;
        fresh
    };
    let launcher: SharedLauncher = bytes;
    Ok(PrefetchedJitLauncher {
        blaze_exe: String::from(blaze_exe),
        launcher_path: String::from(launcher_path.as_str()),
        geom,
        launcher,
        pid,
    })
}

/// Summary metrics collected during one default JIT-on-call `blaze build`.
pub(super) struct JitBuildSummary {
    pub(super) output: String,
    bytes: u64,
    unchanged: bool,
    bundle_scope: Option<super::BundleScope>,
    body_ids_ns: u64,
    emit_ns: u64,
    bodies_checked: u32,
    bodies_skipped_unreachable: u32,
    stub_walk: Option<StubCheckWalkSummary>,
    phase_telemetry: Option<crate::code_pool::PhaseSnapshot>,
}

/// Default `blaze build`: checks the workspace, resolves `RunIds` and the cached native image,
/// and emits a directly executable launcher. `--compile-all` or `--bundle=all` also walks
/// reachable bodies in parallel with dev-profile settings.
#[expect(
    clippy::too_many_arguments,
    reason = "JIT build entry: each argument one capability or selected option"
)]
pub(super) fn build_jit_program<'f>(
    mut standing: Standing<'f, '_>,
    picked: &run_package::Program<'_>,
    output_flag: Option<&str>,
    compile_all: bool,
    bundle_scope: Option<super::BundleScope>,
    failure_policy: crate::code_pool::FailurePolicy,
    phases: &mut Phases,
    watch: &dyn blaze_cli_core::status::Watch,
) -> Result<JitBuildSummary, CliError> {
    let (frame, heap) = (standing.frame, standing.heap);
    let bodies_checked = standing.bodies_checked;
    let bodies_skipped_unreachable = standing.bodies_skipped_unreachable;
    let alloc = std::alloc::Global;
    let parallel_walk = compile_all || bundle_scope.is_some();
    let mut image = Vec::new();
    let output_path = output_flag.unwrap_or(picked.bin);

    let front_began = phases.now();
    watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::Crates));
    let mut read = EngineRecords::new(std::alloc::Global);
    let seen = TreesSeen::default();
    let root = standing.checkout;
    // The JIT build path does not run lints (`Standing::tools` already uses `Lints::NONE`);
    // skip reading and parsing the root `Cargo.toml` just to build unused lint rules.
    let mut facts = start_facts(&standing, crate::lints::Lints::NONE);
    let answered = run_names::FromEngine { graph: standing.graph, names: standing.names };
    let launcher_home = if bundle_scope.is_none() {
        Some(standing.place.home_root().ok_or_else(|| {
            box_err(
                ExportCliError::JitLauncher {
                    shown: owned_str(
                        "HOME and BLAZE_HOME are unset; JIT executable requires a store home path",
                        std::alloc::Global,
                    ),
                },
                heap,
            )
        })?)
    } else {
        None
    };

    // Only native launchers need an SDK path; non-Apple targets have no xcrun.
    let sdk_root = if bundle_scope.is_some() {
        None
    } else {
        match standing.place.sdk {
            Ok(sdk) => Some(sdk.folder()),
            Err(blaze_apple_sdk::SdkRefused::Neither {
                xcrun: blaze_apple_sdk::XcrunFailed::NotMacos,
            }) => None,
            Err(why) => {
                return Err(CliError::Sdk(String::from(std::fmt::format(core::format_args!("{why}")).as_str())));
            }
        }
    };
    let mut run_front_and_roots = || -> Result<_, CliError> {
        let mut run_crates_and_native = || -> Result<_, CliError> {
            let at = run_names::program_row(
                root,
                &answered,
                &mut *standing.store,
                &mut facts,
                picked.root,
            )
            .map_err(CliError::RunNames)?;
            let owner = run_names::Owner::At(at);
            let found = run_names::found_answered(
                &answered,
                owner,
                &mut *standing.store,
                &mut facts.bodies,
                &mut read,
            )
            .map_err(CliError::RunNames)?;
            let (native, build_shape) = {
                let program_found =
                    found.program().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
                let list = found.list().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
                let closure = program_found.closure_in(alloc);
                let native = crate::engine_start::native_image_for_cached(
                    &mut standing,
                    list,
                    &closure,
                    true,
                    watch
                )
                .map_err(|error| {
                    let shown = std::fmt::format(core::format_args!("{error}"))
                        .as_str()
                        .into();
                    drop(error);
                    CliError::Start(StartError::Native { shown })
                })?;
                let workspace_id = crate::engine_start::workspace_anchor_id(list, alloc);
                let build_shape = build_program_shape(picked, workspace_id, list.key(at));
                (native, build_shape)
            };
            Ok((owner, found, native, build_shape))
        };
        let prepared = run_crates_and_native()?;
        let (prepared, prefetched_launcher) = if let Some(home_for_launcher) = launcher_home {
            let launcher = prepare_jit_launcher_geometry(home_for_launcher)
                .map_err(|err| err.into_cli_error(heap))?;
            (prepared, Some(launcher))
        } else {
            (prepared, None)
        };
        let (owner, found, native, build_shape) = prepared;
        phases.mark("build_jit_crates");

        // Bind the checked answer and canonical builder.
        let certificate = crate::start_list::Certificate::of_answer(&standing);
        let base_producer = standing.producers.get::<blaze_ids::producer::CodeBuilder>();
        let builder = program::run_builder(root, picked.edition, base_producer)?;
        let run_list_name =
            crate::start_list::ListName::for_launch(picked.root, &certificate, &builder);
        let native_cas = blaze_cas::Key(native.key.0);
        // A list name owns a replaceable root independently of its certificate.
        let boot_domain = if matches!(standing.scope, crate::engine_check::CheckScope::Whole) {
            JIT_BUILD_SHAPE
        } else {
            "blaze build: reachable jit boot tables 1"
        };
        let jit_boot_shape = blaze_ids::ContentId::of(boot_domain, &build_shape.0);
        let lent = standing.lent;
        let extra_keys = Vec::new();
        let list = found.list().ok_or_else(|| CliError::Start(StartError::NoProgram))?;
        let need_walk_ids = parallel_walk;

        watch.see(blaze_cli_core::status::Step::Began(blaze_cli_core::status::Stage::BodyIds));
        let asked = crate::run_ids::Asked::default();
        let ids_snap = standing.store.lazy_snapshot()?;
        let ids_storage = crate::run_ids::RunIdsStorage::default();
        let cert = crate::engine_start::body_ids_cert(standing.root, standing.scope);
        let whole_cert = blaze_drive::Key(standing.root);
        let is_scoped = !matches!(standing.scope, crate::engine_check::CheckScope::Whole);
        let refused_ids = |error: crate::run_ids::RunIdsError<'_>| {
            let shown =
                std::fmt::format(core::format_args!("{error}")).as_str().into();
            drop(error);
            CliError::Start(StartError::BodyIds { shown })
        };
        let began_ids = phases.now();
        let mut walk_ids: Option<crate::run_ids::ReadableRunIds<'_>> = None;
        let (ids_ns, ids_line, matched_ids_table) = if need_walk_ids {
            let (ids, _, matched) =
                body_ids_with_root(&mut standing, list, &asked, ids_snap.as_deref(), &ids_storage)?;
            let ids_ns = phases.since(began_ids);
            let ids_line = ids.line(&asked, ids_ns);
            walk_ids = Some(ids);
            (ids_ns, ids_line, Some(matched))
        } else {
            // Phase 1A: probe an already-materialized `BZRM` manifest in ~0.4ms (whole-workspace first
            // when scoped, then exact scope); on miss, do NOT eagerly walk or materialize `RunIds` at
            // `blaze build --jit` time — `pin_jit_cert_roots` keeps the answer pages alive so the first
            // invocation builds `RunIds` lazily only if needed.
            let mut matched_ids: Option<(crate::run_ids::RunIds<'_>, blaze_drive::Key)> = None;
            if is_scoped && !standing.defer_target_bodies {
                let whole_existing = match ids_snap.as_deref() {
                    Some(snap) => crate::run_ids::RunIds::from_record_with_snapshot(
                        &mut *standing.store,
                        snap,
                        whole_cert,
                        standing.toolchain,
                        &standing.tools,
                        &ids_storage,
                    )
                    .map_err(refused_ids)?,
                    None => crate::run_ids::RunIds::from_record(
                        &mut *standing.store,
                        whole_cert,
                        standing.toolchain,
                        &standing.tools,
                        &ids_storage,
                    )
                    .map_err(refused_ids)?,
                };
                if let Some(ids) = whole_existing {
                    matched_ids = Some((ids, whole_cert));
                }
            }
            if matched_ids.is_none() {
                let existing = match ids_snap.as_deref() {
                    Some(snap) => crate::run_ids::RunIds::from_record_with_snapshot(
                        &mut *standing.store,
                        snap,
                        cert,
                        standing.toolchain,
                        &standing.tools,
                        &ids_storage,
                    )
                    .map_err(refused_ids)?,
                    None => crate::run_ids::RunIds::from_record(
                        &mut *standing.store,
                        cert,
                        standing.toolchain,
                        &standing.tools,
                        &ids_storage,
                    )
                    .map_err(refused_ids)?,
                };
                if let Some(ids) = existing {
                    matched_ids = Some((ids, cert));
                }
            }
            let ids_ns = phases.since(began_ids);
            if let Some((ref ids, _)) = matched_ids {
                let from = crate::run_ids::ReadsFrom::new(
                    standing.rows(),
                    &asked,
                    crate::run_ids::Most::USUAL,
                );
                let readable = ids
                    .reading::<crate::run_ids::Production>(from)
                    .map_err(|why| refused_ids(crate::run_ids::RunIdsError::Unread(why)))?;
                let inputs = RunProcs {
                    root,
                    snapshot: found.snapshot(),
                    graph: standing.graph,
                    env: &facts.fetch_env,
                    sdk: standing.sdk_for_procs(),
                    probes: standing.probes_for_procs(),
                    scripts_producer: standing.producers.get::<blaze_ids::producer::Scripts>(),
                    names: standing.names,
                    reflect_patches: standing.reflect_patches,
                };
                let maker_procs = crate::job_texts::MadeOnce::new(|| inputs.make());
                let scope_records = crate::front_load::ScopeRecords::new(
                    found.snapshot(),
                    blaze_world::crate_list::CrateGraph::len(list),
                    heap,
                );
                let pack_dirs = SyncPackDirs::default();
                let run_storage = run_names::RunStorage::default();
                let names_storage = run_names::NamesStorage::default();
                let names = run_names::names_of_by_need(
                    root,
                    &found,
                    owner,
                    &mut *standing.store,
                    &mut facts.bodies,
                    &mut read,
                    &scope_records,
                    &facts.fetch_env,
                    &pack_dirs,
                    crate::job_texts::Procs::ByNeed(&maker_procs),
                    &seen,
                    &run_storage,
                    &names_storage,
                    heap,
                )
                .map_err(CliError::RunNames)?;
                super::completeness::audit_jit_runnability(names, &found, readable, std::alloc::Global)?;
            }
            let (ids_line, matched_ids_table) = match matched_ids {
                Some((ids, matched_cert)) => (
                    ids.line(&asked, ids_ns),
                    Some(blaze_cas::Key(
                        crate::run_ids::table_key(
                            matched_cert,
                            standing.toolchain,
                            &standing.tools,
                        )
                        .0,
                    )),
                ),
                None => (
                    crate::run_ids::IdsLine { rows: 0, read: 0, folded: 0, bytes: 0, ns: ids_ns },
                    None,
                ),
            };
            (ids_ns, ids_line, matched_ids_table)
        };
        phases.mark("build_jit_body_ids");

        let jit_today = crate::start_list::Today {
            certificate,
            name: crate::start_list::ListName::of(&jit_boot_shape),
            // Root `native_cas` (plus `ids_table` only when already present; `keep_program` dedups).
            tables: [matched_ids_table.unwrap_or(native_cas), native_cas],
        };
        let root_budget = JitRootBudget::new(jit_today, extra_keys);

        let mut stub_walk: Option<StubCheckWalkSummary> = None;
        let _roots_committed: JitRootsCommitted = if parallel_walk {
            let Some(ids) = walk_ids else {
                return Err(CliError::Usage("parallel build walk requires body IDs"));
            };
            let (summary, committed) = run_parallel_stub_check_walk(
                &mut standing,
                picked,
                &found,
                owner,
                list,
                native.send,
                ids,
                None,
                &mut facts,
                &mut read,
                &seen,
                jit_boot_shape,
                builder,
                root_budget,
                bundle_scope.map(|_| &mut image),
                failure_policy,
                phases,
                watch,
            )?;
            stub_walk = Some(summary);
            committed
        } else {
            // Root JIT boot tables under `JIT_BUILD_SHAPE` once when no walk ran.
            publish_jit(seen.refused(), || root_budget.commit_boot_only(lent, heap))?
        };
        // Pin this cert's `.answer`/`.reach*` roots so GC can never sweep its `UnitGraph` page, and
        // renew the launch descriptor and `toolchain` without reading their held keys. This preserves `blaze run` /
        // `jit-exec`'s JIT code/start-list root or `--aot-experimental`'s code root.
        crate::engine_check::pin_jit_cert_roots(lent, standing.answer_root, standing.root)?;
        crate::store::roots::renew_program(lent, &run_list_name);
        crate::store::roots::keep_toolchain(lent, standing.toolchain, &[], &[])
            .map_err(|why| box_err(ExportCliError::KeepRoots { class: "toolchain", why }, heap))?;
        let front_ns = phases.since(front_began);
        phases.mark("build_jit_roots");
        let ids_line =
            crate::run_ids::IdsLine { read: asked.bodies(), folded: asked.reads(), ..ids_line };
        Ok((ids_ns, ids_line, front_ns, stub_walk, prefetched_launcher))
    };

    let (ids_ns, ids_line, front_ns, stub_walk, prefetched_launcher) = run_front_and_roots()?;

    check_walk_live()?;
    let emit_began = phases.now();
    report_build_activity(watch, "building", picked.bin, None, 1, "jit launcher", 0);
    let (bytes_written, unchanged) = match bundle_scope {
        Some(super::BundleScope::All) => {
            (super::bundle::publish(output_path, image.as_slice(), heap)?, false)
        }
        None => {
            let scope_kind = match standing.scope {
                crate::engine_check::CheckScope::Whole => crate::launcher_stub::JitScopeKind::Whole,
                crate::engine_check::CheckScope::Bin { .. } => {
                    crate::launcher_stub::JitScopeKind::Bin
                }
                crate::engine_check::CheckScope::Test { .. }
                | crate::engine_check::CheckScope::Export { .. } => {
                    return Err(box_err(
                        ExportCliError::JitLauncher {
                            shown: owned_str(
                                "unexpected check scope for a JIT executable",
                                std::alloc::Global,
                            ),
                        },
                        heap,
                    ));
                }
            };
            let checkout_abs = standing.place.served.root_text().ok_or_else(|| {
                box_err(
                    ExportCliError::JitLauncher {
                        shown: owned_str(
                            "checkout absolute path is unavailable for JIT executable",
                            std::alloc::Global,
                        ),
                    },
                    heap,
                )
            })?;
            if let Some(prepared) = prefetched_launcher {
                let PrefetchedJitLauncher { blaze_exe, launcher_path, geom, mut launcher, pid } =
                    prepared;

                let manifest = crate::launcher_stub::JitBuildManifest {
                    blaze: blaze_exe.as_str(),
                    checkout: checkout_abs,
                    store_home: standing.place.home,
                    blaze_home: standing.place.blaze_home,
                    cargo_home: standing.place.cargo_home,
                    sdk_root,
                    cert: standing.root.0,
                    package: picked.package,
                    bin: picked.bin,
                    manifest: picked.manifest,
                    root: picked.root,
                    edition: picked.edition,
                    scope_kind,
                    reflect_patches: standing.reflect_patches,
                    toolchain: standing.toolchain.0,
                    launcher_digest: geom.launcher_digest,
                };
                let encoded = { manifest.encode() };
                let manifest_text = &encoded;

                #[cfg(target_os = "macos")]
                let owner = std::alloc::Global;
                let launcher_bytes = &mut launcher;
                let slot_offset = usize::try_from(geom.slot_off).map_err(|why| {
                    box_err(
                        ExportCliError::JitLauncher {
                            shown: owned_fmt(
                                format_args!("launcher slot offset {}: {why}", geom.slot_off),
                                std::alloc::Global,
                            ),
                        },
                        heap,
                    )
                })?;
                crate::launcher_stub::patch_stub_slot(
                    launcher_bytes.as_mut_slice(),
                    slot_offset,
                    manifest_text.as_bytes(),
                )
                .map_err(|why| {
                    box_err(
                        ExportCliError::JitLauncher {
                            shown: owned_fmt(
                                format_args!("patching EMBEDDED_STUB_SLOT: {why}"),
                                std::alloc::Global,
                            ),
                        },
                        heap,
                    )
                })?;
                #[cfg(target_os = "macos")]
                {
                    let alloc = owner;
                    crate::launcher_stub::resign_macho_after_patch(
                        launcher_bytes,
                        slot_offset,
                        crate::launcher_stub::STUB_SLOT_SIZE,
                        alloc,
                    )
                }
                .map_err(|why| {
                    box_err(
                        ExportCliError::JitLauncher {
                            shown: owned_fmt(
                                format_args!("Mach-O ad-hoc re-sign failed: {why}"),
                                std::alloc::Global,
                            ),
                        },
                        heap,
                    )
                })?;

                use crate::launcher_stub::{ExpectedLauncher, OutputProbe};
                let expected = ExpectedLauncher::new(launcher_bytes.as_slice());
                let mut existing_slot = [0u8; crate::launcher_stub::STUB_SLOT_SIZE];
                let probe = expected
                    .probe(output_path, geom.slot_off, &mut existing_slot)
                    .map_err(|why| {
                        box_err(
                            ExportCliError::JitLauncher {
                                shown: owned_fmt(
                                    format_args!("verifying launcher `{output_path}`: {why}"),
                                    std::alloc::Global,
                                ),
                            },
                            heap,
                        )
                    })?;
                let miss = match probe {
                    OutputProbe::Identical => None,
                    OutputProbe::MissingOrResized => Some("build_jit_output_missing_or_resized"),
                    OutputProbe::NotExecutable => Some("build_jit_output_not_executable"),
                    OutputProbe::Different => Some(
                        launcher_miss(
                            crate::launcher_stub::decode_patched_slot(&existing_slot),
                            manifest_text.as_bytes(),
                        )
                        .unwrap_or("build_jit_output_digest_changed"),
                    ),
                };
                if let Some(reason) = miss {
                    phases.mark(reason);
                    ensure_output_parent_dir(output_path, heap)?;
                    match crate::launcher_stub::clone_and_patch_launcher(
                        launcher_path.as_str(),
                        output_path,
                        &geom,
                        &expected,
                        pid,
                    ) {
                        Ok(
                            crate::launcher_stub::ClonePatchOutcome::ClonedFast
                            | crate::launcher_stub::ClonePatchOutcome::CopiedFast,
                        ) => (geom.size, false),
                        Ok(crate::launcher_stub::ClonePatchOutcome::NeedsFullWrite) => {
                            write_executable(output_path, launcher_bytes.as_slice(), heap)?;
                            ((launcher_bytes.len() as u64), false)
                        }
                        Err(why) => {
                            return Err(box_err(
                                ExportCliError::JitLauncher {
                                    shown: owned_fmt(
                                        format_args!(
                                            "cloning/patching `{}` -> `{output_path}`: {why}",
                                            launcher_path.as_str()
                                        ),
                                        std::alloc::Global,
                                    ),
                                },
                                heap,
                            ));
                        }
                    }
                } else {
                    ((launcher_bytes.len() as u64), true)
                }
            } else {
                return Err(CliError::Text { what: "JIT launcher was not prepared" });
            }
        }
    };
    let emit_ns = phases.since(emit_began);
    phases.mark("build_jit_launcher");
    let (verify_ns, walk_ns, compiled, cached, edge_hits, unkeyed) = match stub_walk {
        Some(w) => (w.verify_ns, w.walk_ns, w.compiled, w.cached, w.edge_hits, w.unkeyed),
        None => (0, 0, 0, 0, 0, 0),
    };
    let phase_telemetry = crate::code_pool::active_telemetry_snapshot();
    phases.export = Some(crate::phases::ExportProfile {
        is_jit: true,
        front_ns,
        verify_ns,
        walk_ns,
        launcher_ns: emit_ns,
        compiled,
        cached,
        edge_hits,
        unkeyed,
        phase_telemetry,
        ..crate::phases::ExportProfile::default()
    });
    phases.run_names = Some(run_names::NamesRead::of(read.counts(), &seen).with_ids(ids_line));
    Ok(JitBuildSummary {
        output: output_path.to_owned(),
        bytes: bytes_written,
        unchanged,
        bundle_scope,
        body_ids_ns: ids_ns,
        emit_ns,
        bodies_checked,
        bodies_skipped_unreachable,
        stub_walk,
        phase_telemetry,
    })
}

/// Prints the concise one-line summary for a default JIT-on-call `blaze build`.
pub(super) fn print_jit_summary(
    summary: &JitBuildSummary,
    wall_ns: u64,
    stats: bool,
    out: &mut dyn std::io::Write,
    err: &mut dyn std::io::Write,
) -> Result<(), CliError> {
    let wall_ms = wall_ns / 1_000_000;
    let (label, mode) = match summary.bundle_scope {
        Some(super::BundleScope::All) => ("JIT bundle", "bundle-all"),
        None => ("jit-on-call", "jit-on-call"),
    };
    let unchanged = if summary.unchanged { ", unchanged" } else { "" };
    writeln!(
        out,
        "built {} ({label}{unchanged}, {} bytes, {} ms)",
        summary.output, summary.bytes, wall_ms
    )?;
    if stats {
        if let Some(walk) = summary.stub_walk {
            writeln!(
                err,
                "build stats: mode={mode} unchanged={} compiled={} cached={} edge_hits={} unkeyed={} stubs=0 bodies_checked={} bodies_skipped_unreachable={} bytes={} body_ids={}ms walk={}ms emit={}ms wall={}ms",
                summary.unchanged,
                walk.compiled,
                walk.cached,
                walk.edge_hits,
                walk.unkeyed,
                summary.bodies_checked,
                summary.bodies_skipped_unreachable,
                summary.bytes,
                summary.body_ids_ns / 1_000_000,
                walk.walk_ns / 1_000_000,
                summary.emit_ns / 1_000_000,
                wall_ms,
            )?;
        } else {
            writeln!(
                err,
                "build stats: mode={mode} unchanged={} bodies_checked={} bodies_skipped_unreachable={} bytes={} body_ids={}ms emit={}ms wall={}ms",
                summary.unchanged,
                summary.bodies_checked,
                summary.bodies_skipped_unreachable,
                summary.bytes,
                summary.body_ids_ns / 1_000_000,
                summary.emit_ns / 1_000_000,
                wall_ms,
            )?;
        }
        if let Some(snap) = summary.phase_telemetry.filter(|snap| snap.has_activity()) {
            let mut line = std::string::String::new();
            crate::code_pool::format_profile_phase_line(&snap, "phase ticks: ", &mut line)
                .map_err(|_| CliError::Usage("JIT phase telemetry exceeded its line buffer"))?;
            if line.len() > 512 {
                return Err(CliError::Usage("JIT phase telemetry exceeded its line buffer"));
            }
            writeln!(err, "{line}")?;
        }
    }
    Ok(())
}
