//! The scheduler owns priority and producer completion. The engine alone decides whether a
//! released row stands, needs revalidation, or must run. All tables here are request-local.
use blaze_build::compiled_world::{
    DagBuilder, KahnLptScheduler, NodeId, PriorityMode, ScheduleMode,
};
use blaze_drive::view::{UnitView, ViewKey, at_view};
use blaze_driver::source_scan::private_function;
use blaze_world::crate_list::{CrateGraph, CrateList};
use hashbrown::HashMap;
use std::vec::Vec;
use std::vec::Vec as CapVec;

use super::{CliError, EngineCheckError, Kind, Name, Outlined, Planned, ScopeIndex, Stage};
use crate::engine_body_plan::UnitViews;

/// Classify the actual active files after D161 and Ready read-back. A signature
/// has a physical name even when several logical module slots reach it. Use the
/// same part offsets as Tasks::file and never infer visibility from a name.
pub(crate) fn private_heads(
    files: &[Name],
    outlined: &[Outlined],
) -> Result<HashMap<Name, bool, foldhash::fast::FixedState>, CliError> {
    let mut private = HashMap::with_hasher(foldhash::fast::FixedState::default());
    let mut starts = Vec::new();
    for file in files {
        let Ok(at) = outlined.binary_search_by_key(file, |row| row.name) else { continue };
        let Ok(record) = &outlined[at].made else { continue };
        if !record.parts.iter().any(|part| part.name.kind == Kind::Signature) {
            continue;
        }
        let view = crate::engine_tasks::outline_items(record)?;
        starts.clear();
        for entry in view.items() {
            if private_function(view, entry) {
                starts.push(entry.item.range.start);
            }
        }
        starts.sort_unstable();
        for part in record.parts.iter() {
            if part.name.kind == Kind::Signature {
                // A physical signature can have several logical slots. Defer
                // it only when every outline agrees it is private.
                *private.entry(part.name).or_insert(true) &=
                    starts.binary_search(&part.place).is_ok();
            }
        }
    }
    Ok(private)
}

struct Row {
    name: Name,
    stage: Stage,
    bytes: u64,
    // Compare outstanding claims across polls. Consumers have at most one remaining edge
    // (a signature or impl table feeding a body). The scheduler ranks the whole DAG.
    longest_body: u64,
    order: Option<u32>,
}

struct Tasks<'f> {
    ids: HashMap<Name, NodeId, foldhash::fast::FixedState>,
    rows: CapVec<Row>,
    // Each file's scope and impl producers, including shared files. A newly discovered
    // module inherits its unit root's producers without walking the workspace again.
    owners: HashMap<Name, core::ops::Range<usize>, foldhash::fast::FixedState>,
    producers: CapVec<(NodeId, NodeId, usize)>,
    list: CrateList<'f>,
    view_index: Option<UnitViews<'f>>,
    views: CapVec<Option<ViewKey>>,
}

struct FileScratch {
    parts: HashMap<Name, u32, foldhash::fast::FixedState>,
    spans: HashMap<u32, (u64, u64), foldhash::fast::FixedState>,
    heads: HashMap<u32, NodeId, foldhash::fast::FixedState>,
    deps: Vec<NodeId>,
}

impl FileScratch {
    fn new() -> Self {
        Self {
            parts: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            spans: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            heads: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            deps: Vec::new(),
        }
    }
}

pub(super) struct Schedule<'f> {
    scheduler: KahnLptScheduler,
    tasks: Tasks<'f>,
    added_body_owners: HashMap<Name, Name, foldhash::fast::FixedState>,
    claimed: CapVec<NodeId>,
    next: u32,
    selective: bool,
}

impl Tasks<'_> {
    fn record(&mut self, id: NodeId, name: Name, stage: Stage, bytes: u64) -> Result<(), CliError> {
        if (id.0 as usize) != self.rows.len() {
            return Err(CliError::Text { what: "non-contiguous check schedule node" });
        }
        self.ids.insert(name, id);
        {
            self.rows.push(Row { name, stage, bytes, longest_body: 0, order: None });
        }
        Ok(())
    }

    /// Read item spans once per file. The persisted part's place is the corresponding
    /// item's first byte for both heads and bodies (work.rs), including macro entries.
    fn file(
        &mut self,
        plan: &[Planned],
        outlined: &[Outlined],
        reachable: Option<&[Name]>,
        owner: Option<Name>,
        scratch: &mut FileScratch,
        mut add: impl FnMut(u64, &[NodeId], bool) -> Result<NodeId, EngineCheckError>,
    ) -> Result<(), CliError> {
        let Some(first) = plan.first() else { return Ok(()) };
        let file = first.file;
        if !plan.iter().any(|p| {
            matches!(p.name.kind, Kind::Signature | Kind::BodyCheck)
                && !self.ids.contains_key(&p.name)
        }) {
            return Ok(());
        }
        let producers = self
            .owners
            .get(&file)
            .or_else(|| owner.and_then(|root| self.owners.get(&root)))
            .cloned()
            .unwrap_or(0..0);
        let FileScratch { parts, spans, heads, deps } = scratch;
        parts.clear();
        spans.clear();
        heads.clear();
        let mut mean = 1;
        if let Ok(at) = outlined.binary_search_by_key(&file, |row| row.name) {
            if let Ok(record) = &outlined[at].made {
                let view = crate::engine_tasks::outline_items(record)?;
                let mut total = 0u64;
                for entry in view.items() {
                    let item = entry.item;
                    let body = u64::from(item.body.unwrap_or(item.range).len()).max(1);
                    total = total
                        .checked_add(body)
                        .ok_or_else(|| CliError::Text { what: "outline body size overflow" })?;
                    spans.insert(item.range.start, (u64::from(item.signature.len()).max(1), body));
                }
                mean = (total / (view.len() as u64).max(1)).max(1);
                for part in record
                    .parts
                    .iter()
                    .filter(|p| matches!(p.name.kind, Kind::Signature | Kind::BodyCheck))
                {
                    parts.insert(part.name, part.place);
                }
                // The first cfg holder keeps the base name. Only additional holders need
                // view hashing. Build one collision index only if an extra view is needed.
                if plan
                    .iter()
                    .any(|p| p.name.kind == Kind::BodyCheck && !parts.contains_key(&p.name))
                {
                    let index = self.view_index.get_or_insert_with(|| UnitViews::new(&self.list));
                    for &(_, _, c) in self
                        .producers
                        .get(producers.clone())
                        .ok_or_else(|| CliError::Text { what: "invalid view producers" })?
                    {
                        let slot = self.views.get_mut(c).ok_or_else(|| CliError::Text {
                            what: "invalid check schedule view",
                        })?;
                        let view = *slot.get_or_insert_with(|| index.view(c));
                        for part in record.parts.iter().filter(|p| p.name.kind == Kind::BodyCheck) {
                            parts.insert(at_view(part.name, UnitView::At(view)), part.place);
                        }
                    }
                }
            }
        }
        for kind in [Kind::Signature, Kind::BodyCheck] {
            deps.clear();
            let sources = self
                .producers
                .get(producers.clone())
                .ok_or_else(|| CliError::Text { what: "invalid task producers" })?;
            deps.extend(sources.iter().map(
                |&(scope, table, _)| {
                    if kind == Kind::Signature { scope } else { table }
                },
            ));
            for task in plan.iter().filter(|p| p.name.kind == kind) {
                let place = parts.get(&task.name);
                let id = if let Some(&known) = self.ids.get(&task.name) {
                    known
                } else {
                    let (head, body) =
                        place.and_then(|at| spans.get(at)).copied().unwrap_or((mean, mean));
                    let bytes = if kind == Kind::Signature { head } else { body };
                    let initial = deps.len();
                    if kind == Kind::BodyCheck {
                        if let Some(&sig) = place.and_then(|at| heads.get(at)) {
                            deps.push(sig);
                        }
                    }
                    // Calls establish demand, not execution order. Even mutually recursive
                    // bodies are independent roots with their own producer prerequisites.
                    let root = kind == Kind::BodyCheck
                        && reachable.map_or(false, |names| names.binary_search(&task.name).is_ok());
                    let id = add(bytes, deps, root)?;
                    if kind == Kind::BodyCheck {
                        for dep in deps.iter() {
                            let row = self.rows.get_mut(dep.0 as usize).ok_or_else(|| {
                                CliError::Text { what: "invalid schedule dependency" }
                            })?;
                            row.longest_body = row.longest_body.max(bytes);
                        }
                    }
                    deps.truncate(initial);
                    self.record(id, task.name, task.phase.stage, bytes)?;
                    id
                };
                if kind == Kind::Signature {
                    if let Some(&at) = place {
                        heads.insert(at, id);
                    }
                }
            }
        }
        Ok(())
    }
}

impl<'f> Schedule<'f> {
    /// `None` schedules the entire workspace. `Some` holds the demand plan's sorted
    /// production body names, including the empty set for a selective request.
    pub(super) fn new(
        index: &ScopeIndex,
        list: &CrateList<'f>,
        outlined: &[Outlined],
        planned: &[Planned],
        reachable: Option<&[Name]>,
    ) -> Result<Self, CliError> {
        let mut builder = DagBuilder::new();
        let mut roots = Vec::new();
        let mut tasks = Tasks {
            ids: HashMap::with_capacity_and_hasher(
                planned.len(),
                foldhash::fast::FixedState::default(),
            ),
            rows: { CapVec::with_capacity(planned.len()) },
            owners: HashMap::with_capacity_and_hasher(
                index.file_members_index.len(),
                foldhash::fast::FixedState::default(),
            ),
            producers: { CapVec::with_capacity(index.file_members_flat.len()) },
            list: *list,
            view_index: None,
            views: { CapVec::from_iter(core::iter::repeat_n(None, index.scope_names.len())) },
        };
        let count = index.scope_names.len();
        let mut bytes = vec![1u64; count];
        for (fi, &(file, _, _)) in index.file_members_index.iter().enumerate() {
            if let Ok(at) = outlined.binary_search_by_key(&file, |row| row.name) {
                if let Ok(record) = &outlined[at].made {
                    let size = record.payload_bytes()?.len() as u64;
                    for &owner in index.file_members_at(fi) {
                        let total = bytes
                            .get_mut(owner as usize)
                            .ok_or_else(|| CliError::Text { what: "invalid outline owner" })?;
                        *total = total.checked_add(size).ok_or_else(|| CliError::Text {
                            what: "outline payload size overflow",
                        })?;
                    }
                }
            }
        }
        // Only planned scopes read producers. This matches the scoped Names DAG even
        // when the full crate list contains a cycle outside the selected workspace.
        let mut active = vec![false; count];
        for task in planned.iter().filter(|p| p.phase.stage == Stage::Names) {
            if let Ok(at) = index.scope_by_name.binary_search_by_key(&task.name, |&(name, _)| name)
            {
                *active
                    .get_mut(index.scope_by_name[at].1 as usize)
                    .ok_or_else(|| CliError::Text { what: "invalid active scope index" })? = true;
            }
        }
        let mut units = Vec::with_capacity(count);
        for (c, (&cost, &name)) in bytes.iter().zip(index.scope_names.iter()).enumerate() {
            let scope = builder.add_node(cost);
            tasks.record(scope, name, Stage::Names, cost)?;
            let table = builder.add_node(cost);
            let &table_name = index
                .impl_names
                .get(c)
                .ok_or_else(|| CliError::Text { what: "missing check schedule impl table" })?;
            tasks.record(table, table_name, Stage::Heads, cost)?;
            units.push((scope, table));
        }
        let mut direct = Vec::new();
        for (c, (&(scope, table), &is_active)) in units.iter().zip(active.iter()).enumerate() {
            builder.add_edge(scope, table).map_err(EngineCheckError::Schedule)?;
            if is_active {
                direct.clear();
                direct.extend(crate::engine_names::edges_listed(list, c));
                direct.sort_unstable();
                direct.dedup();
                for &dep in &direct {
                    let producer = units.get(dep).ok_or_else(|| CliError::Text {
                        what: "invalid direct dependency in check schedule",
                    })?;
                    builder.add_edge(producer.0, scope).map_err(EngineCheckError::Schedule)?;
                }
            }
            // Ordinary complete closures now reach the table through the owner's scope.
            // Target toolchain tables additionally read implicit sysroot scopes. For a
            // partial edit, a standing scope can cut the path to another planned producer.
            let closure = index.closure_slice(c);
            if list.toolchain(c)
                || !is_active
                || closure.iter().any(|&dep| active.get(dep as usize) != Some(&true))
            {
                for &dep in closure {
                    if (dep as usize) != c {
                        let unit = units.get(dep as usize).ok_or_else(|| CliError::Text {
                            what: "invalid check schedule closure",
                        })?;
                        builder.add_edge(unit.0, table).map_err(EngineCheckError::Schedule)?;
                    }
                }
            }
        }
        for (fi, &(file, _, _)) in index.file_members_index.iter().enumerate() {
            let start = tasks.producers.len();
            for &c in index.file_members_at(fi) {
                let &(scope, table) = units
                    .get(c as usize)
                    .ok_or_else(|| CliError::Text { what: "invalid schedule file member" })?;
                {
                    tasks.producers.push((scope, table, (c as usize)));
                }
            }
            tasks.owners.insert(file, start..tasks.producers.len());
        }
        let mut scratch = FileScratch::new();
        for group in crate::adjacent_runs(planned, |a, b| a.file == b.file) {
            tasks.file(group, outlined, reachable, None, &mut scratch, |weight, deps, root| {
                let id = builder.add_node(weight);
                for &dep in deps {
                    builder.add_edge(dep, id).map_err(EngineCheckError::Schedule)?;
                }
                if root {
                    roots.push(id);
                }
                Ok(id)
            })?;
        }
        let mode = match reachable {
            None => ScheduleMode::All,
            Some(_) => ScheduleMode::ReachableFirst { roots: &roots },
        };
        let scheduler = builder
            .build_scheduler_with_mode(PriorityMode::CriticalPathLpt, mode)
            .map_err(EngineCheckError::Schedule)?;
        let mut schedule = Self {
            scheduler,
            tasks,
            added_body_owners: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            claimed: CapVec::new(),
            next: 0,
            selective: reachable.is_some(),
        };
        schedule.poll()?;
        #[cfg(test)]
        super::r4_tests::reachability::observe_schedule(&schedule, planned);
        Ok(schedule)
    }

    /// A discovered module can reach an already scheduled body even when its file's
    /// plan is unchanged. Promote those roots once per replan before admitting new rows.
    pub(super) fn promote_reachable(&mut self, reachable: Option<&[Name]>) -> Result<(), CliError> {
        if let Some(names) = reachable {
            for name in names {
                if let Some(&id) = self.tasks.ids.get(name) {
                    self.scheduler.promote_demand_root(id).map_err(EngineCheckError::Schedule)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn admit_file(
        &mut self,
        file: Name,
        now: &[Planned],
        outlined: &[Outlined],
        reachable: Option<&[Name]>,
        owner: Option<Name>,
    ) -> Result<(), CliError> {
        if now.iter().any(|p| p.file != file) {
            return Err(CliError::Text { what: "mixed files in check schedule admission" });
        }
        let first = self.tasks.rows.len();
        self.tasks.file(
            now,
            outlined,
            reachable,
            owner,
            &mut FileScratch::new(),
            |weight, deps, root| {
                self.scheduler
                    .add_node_with_deps(weight, deps, root)
                    .map_err(EngineCheckError::Schedule)
            },
        )?;
        let owner = if self.tasks.owners.contains_key(&file) { Some(file) } else { owner };
        if let Some(owner) = owner {
            for row in self.tasks.rows.iter().skip(first) {
                if row.stage == Stage::Bodies {
                    self.added_body_owners.insert(row.name, owner);
                }
            }
        }
        Ok(())
    }

    pub(super) fn added_body_owner(&self, name: Name) -> Option<Name> {
        self.added_body_owners.get(&name).copied()
    }

    fn poll(&mut self) -> Result<(), CliError> {
        while let Some(id) = self.scheduler.poll_ready() {
            self.tasks
                .rows
                .get_mut(id.0 as usize)
                .ok_or_else(|| CliError::Text { what: "invalid ready schedule node" })?
                .order = Some(self.next);
            self.next = self
                .next
                .checked_add(1)
                .ok_or_else(|| CliError::Text { what: "schedule order exceeds u32" })?;
            {
                self.claimed.push(id);
            }
        }
        Ok(())
    }

    /// A poll claims a row for the coordinator, not a worker slot. Retire it only when
    /// the engine has filed it or certified it standing. Either can release more standers.
    pub(super) fn update(&mut self, unsettled: &dyn Fn(Name) -> bool) -> Result<(), CliError> {
        let mut read = 0;
        let mut kept = 0;
        loop {
            self.poll()?;
            while read < self.claimed.len() {
                let id = self.claimed[read];
                read += 1;
                let row = self
                    .tasks
                    .rows
                    .get(id.0 as usize)
                    .ok_or_else(|| CliError::Text { what: "invalid claimed schedule node" })?;
                if unsettled(row.name) {
                    self.claimed[kept] = id;
                    kept += 1;
                } else {
                    self.scheduler.complete(id).map_err(EngineCheckError::Schedule)?;
                }
            }
            if self.scheduler.ready_count() == 0 {
                break;
            }
        }
        self.claimed.truncate(kept);
        self.scheduler.check_progress().map_err(EngineCheckError::Schedule)?;
        Ok(())
    }

    pub(super) fn preferred(&self) -> Option<Stage> {
        self.claimed
            .iter()
            .filter_map(|&id| {
                let row = self.tasks.rows.get(id.0 as usize)?;
                (row.stage != Stage::Names).then_some((
                    self.scheduler.is_reachable(id),
                    row.bytes.saturating_add(row.longest_body),
                    core::cmp::Reverse(id),
                    row.stage,
                ))
            })
            .max()
            .map(|(_, _, _, stage)| stage)
    }

    pub(super) fn ready(&self, name: Name) -> bool {
        // Made rows admitted during engine revalidation are absent from the input plan.
        self.tasks.ids.get(&name).map_or(true, |id| {
            self.tasks.rows.get(id.0 as usize).and_then(|row| row.order).is_some()
        })
    }

    pub(super) fn reachable(&self, name: Name) -> bool {
        self.selective
            && self.tasks.ids.get(&name).map_or(false, |&id| self.scheduler.is_reachable(id))
    }

    pub(super) fn name_rank(&self, name: Name) -> Option<u64> {
        let id = self.tasks.ids.get(&name)?;
        // The pipeline may settle standing names inside its first admit(). Delayed
        // scopes still get the demand bit and retain their measured preparse priority.
        let priority =
            self.tasks.rows.get(id.0 as usize)?.order.map_or(0, |order| u32::MAX - order);
        let reachable = self.selective && self.scheduler.is_reachable(*id);
        Some((u64::from(reachable) << 63) | u64::from(priority))
    }
}

/// A check name alone cannot identify the bytes a walk may reuse. Edits can
/// preserve the verdict while changing the checked columns. Bind the program
/// key to the full facts record (including the compressed typed key).
#[derive(Clone, Copy)]
struct ReadyBody {
    item: blaze_typeck::ItemKey,
    check: Name,
    facts: blaze_drive::Key,
}

/// The worker may publish raw columns as soon as borrow checking succeeds.
/// Only the exact facts produced by that same worker can complete this handoff.
pub(crate) struct PendingBody<'a> {
    stream: &'a BodyReadyStream,
    item: blaze_typeck::ItemKey,
    check: Name,
}

impl PendingBody<'_> {
    pub(crate) fn confirm(self, facts: blaze_drive::Key) {
        // Avoid contending for the witness lock after a sibling failed. A
        // racing cancellation still wins at finish, after the workers join.
        if self.stream.cancelled.load(core::sync::atomic::Ordering::Acquire) {
            return;
        }
        self.stream.witnesses.lock().push(ReadyBody { item: self.item, check: self.check, facts });
    }
}

pub(crate) type ReadyBodies = std::boxed::Box<BodyReadyStream>;

/// Private to one check attempt. Workers populate the same sharded cache that
/// SharedTyping consults before CAS. Only the coordinator can release it after
/// the join, once the answer and the program's cfg-specific IDs are available.
pub(crate) struct BodyReadyStream {
    front: blaze_ladder::front2::program::lazy::SharedLazyFront,
    witnesses: parking_lot::Mutex<Vec<ReadyBody>>,
    cancelled: core::sync::atomic::AtomicBool,
}

impl BodyReadyStream {
    pub(super) fn new() -> ReadyBodies {
        std::boxed::Box::new(Self {
            front: blaze_ladder::front2::program::lazy::SharedLazyFront::new(),
            witnesses: parking_lot::Mutex::new(Vec::new()),
            cancelled: core::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, core::sync::atomic::Ordering::Release);
    }

    pub(crate) fn stage(
        &self,
        item: blaze_typeck::ItemKey,
        check: Name,
        bytes: &[u8],
    ) -> Option<PendingBody<'_>> {
        if self.cancelled.load(core::sync::atomic::Ordering::Acquire) {
            return None;
        }
        if !self.front.put_typed_bytes(item, bytes) {
            // Local items are never shared. For any other key, a duplicate
            // or a full shard would make the candidate depend on insertion order.
            if !blaze_ladder::front2::program::lazy::shared::is_body_local(item) {
                self.cancel();
            }
            return None;
        }
        Some(PendingBody { stream: self, item, check })
    }

    pub(super) fn finish(
        self,
        mut valid: impl FnMut(blaze_typeck::ItemKey, Name, blaze_drive::Key) -> Result<bool, CliError>,
    ) -> Result<Option<blaze_ladder::front2::program::lazy::SharedLazyFront>, CliError> {
        if self.cancelled.load(core::sync::atomic::Ordering::Acquire) {
            return Ok(None);
        }
        let mut rows = self.witnesses.into_inner();
        // Never release bytes if a worker stopped between insertion and witness.
        if rows.len() != self.front.typed_len() {
            return Ok(None);
        }
        rows.sort_unstable_by_key(|row| (row.item, row.check));
        for row in rows.iter() {
            // A ready edit may supersede a speculative check. Never expose
            // even one stale hit through the item-only SharedTyping index.
            if !valid(row.item, row.check, row.facts)? {
                return Ok(None);
            }
        }
        Ok(Some(self.front))
    }
}

/// The walk discovers instances in canonical order. Within a bounded group
/// of admitted rows, send work that can still need a body check first, then
/// ready instances. The pool owns affinity and stealing. A row's position in
/// the walk, never its dispatch rank, owns the result.
pub(crate) struct BodyEmitScheduler<T> {
    through: usize,
    width: usize,
    dirty: bool,
    jobs: CapVec<(bool, usize, core::cmp::Reverse<usize>, T)>,
}

impl<T> BodyEmitScheduler<T> {
    pub(crate) fn new(first: usize, workers: usize) -> Self {
        Self { through: first, width: workers.clamp(1, 16), dirty: false, jobs: CapVec::new() }
    }

    pub(crate) fn try_admit(
        &mut self,
        row: usize,
        limit: usize,
    ) -> Result<core::ops::Range<usize>, CliError> {
        let start = self.through;
        if row > start || start > limit {
            return Err(CliError::Text { what: "invalid body emission window" });
        }
        if row == start {
            if !self.jobs.is_empty() {
                return Err(CliError::Text { what: "body emission window still has pending jobs" });
            }
            self.through = limit.min(start.saturating_add(self.width));
        }
        Ok(start..self.through)
    }

    pub(crate) fn try_push(
        &mut self,
        row: usize,
        needs_body: bool,
        weight: usize,
        job: T,
    ) -> Result<(), CliError> {
        if self.jobs.len() >= self.width || row >= self.through {
            return Err(CliError::Text { what: "job outside body emission window" });
        }
        {
            self.jobs.push((needs_body, weight, core::cmp::Reverse(row), job));
        }
        self.dirty = true;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn admit(&mut self, row: usize, limit: usize) -> core::ops::Range<usize> {
        match self.try_admit(row, limit) {
            Ok(range) => range,
            Err(err) => panic!("invalid body emission window: {err:?}"),
        }
    }

    #[cfg(test)]
    pub(crate) fn push(&mut self, row: usize, needs_body: bool, weight: usize, job: T) {
        if let Err(err) = self.try_push(row, needs_body, weight, job) {
            panic!("invalid body emission job: {err:?}");
        }
    }

    pub(crate) fn dispatch(&mut self) -> Option<T> {
        if self.dirty {
            self.jobs.sort_unstable_by_key(|job| (job.0, job.1, job.2));
            self.dirty = false;
        }
        self.jobs.pop().map(|job| job.3)
    }
}

#[cfg(test)]
mod stream_tests {
    use super::{BodyReadyStream, CliError, EngineCheckError, Kind, Name};
    use blaze_drive::Key;
    use blaze_ids::ContentId;
    use blaze_typeck::ItemKey;
    use blaze_typeck::checked_record::{CHECKED_RECORD_MAGIC, COLS, HEADER_LEN};

    fn columns() -> Result<[u8; HEADER_LEN], CliError> {
        let mut raw = [0; HEADER_LEN];
        let start = CHECKED_RECORD_MAGIC.len();
        raw[..start].copy_from_slice(&CHECKED_RECORD_MAGIC);
        let count = u32::try_from(COLS.len())
            .map_err(|_| CliError::Text { what: "column count exceeds u32" })?;
        raw[start..start + 4].copy_from_slice(&count.to_le_bytes());
        Ok(raw)
    }

    #[test]
    fn cancellation_discards_prior_and_late_checked_columns() -> Result<(), CliError> {
        let columns = columns()?;
        let stream = BodyReadyStream::new();
        let key = Key(ContentId([1; 32]));
        let check = Name::new(Kind::BodyCheck, key.0);
        let pending = stream
            .stage(ItemKey(1), check, &columns)
            .ok_or_else(|| CliError::Text { what: "missing first producer" })?;
        let bytes = stream
            .front
            .get_typed_bytes(ItemKey(1))
            .ok_or_else(|| CliError::Text { what: "columns missing before facts and join" })?;
        assert_eq!(bytes.as_slice(), columns.as_slice());
        assert_eq!(stream.front.typed_len(), 1);
        stream.cancel();
        pending.confirm(key);
        assert!(stream.witnesses.lock().is_empty());
        assert!(stream.stage(ItemKey(2), check, &columns).is_none());
        assert_eq!(stream.front.typed_len(), 1);
        let front = std::boxed::Box::into_inner(stream)
            .finish(|_, _, _| panic!("cancelled front escaped"))?;
        assert!(front.is_none());
        Ok(())
    }

    #[test]
    fn duplicate_producers_discard_the_front_in_both_orders() -> Result<(), CliError> {
        let columns = columns()?;
        let check = Name::new(Kind::BodyCheck, ContentId([3; 32]));
        for confirm_first in [false, true] {
            let stream = BodyReadyStream::new();
            let pending = stream
                .stage(ItemKey(1), check, &columns)
                .ok_or_else(|| CliError::Text { what: "missing first producer" })?;
            let facts = Key(ContentId([1; 32]));
            if confirm_first {
                pending.confirm(facts);
                assert!(stream.stage(ItemKey(1), check, &columns).is_none());
            } else {
                assert!(stream.stage(ItemKey(1), check, &columns).is_none());
                pending.confirm(facts);
            }
            let front = std::boxed::Box::into_inner(stream)
                .finish(|_, _, _| panic!("ambiguous item escaped"))?;
            assert!(front.is_none());
        }
        Ok(())
    }

    #[test]
    fn insertion_without_a_witness_cannot_escape() -> Result<(), CliError> {
        let columns = columns()?;
        let stream = BodyReadyStream::new();
        let check = Name::new(Kind::BodyCheck, ContentId([3; 32]));
        assert!(stream.stage(ItemKey(1), check, &columns).is_some());
        let front = std::boxed::Box::into_inner(stream)
            .finish(|_, _, _| panic!("unwitnessed item escaped"))?;
        assert!(front.is_none());
        Ok(())
    }

    #[test]
    fn checked_columns_require_the_winning_facts_in_item_order() -> Result<(), CliError> {
        let columns = columns()?;
        for order in [[1u8, 2], [2, 1]] {
            for superseded in [false, true] {
                let stream = BodyReadyStream::new();
                for id in order {
                    let key = Key(ContentId([id; 32]));
                    stream
                        .stage(ItemKey(u128::from(id)), Name::new(Kind::BodyCheck, key.0), &columns)
                        .ok_or_else(|| CliError::Text { what: "expected a unique producer" })?
                        .confirm(key);
                }
                let mut next = 0u8;
                let front = std::boxed::Box::into_inner(stream).finish(|item, name, facts| {
                    next += 1;
                    assert_eq!(item, ItemKey(u128::from(next)));
                    assert_eq!(name.subject, facts.0);
                    Ok(facts == Key(ContentId([next; 32])) && !(superseded && next == 2))
                })?;
                assert_eq!(next, 2);
                assert_eq!(front.is_none(), superseded);
                if let Some(front) = front {
                    for id in order {
                        let bytes = front
                            .get_typed_bytes(ItemKey(u128::from(id)))
                            .ok_or_else(|| CliError::Text { what: "missing staged columns" })?;
                        blaze_typeck::checked_record::decode(bytes.as_slice()).map_err(|why| {
                            EngineCheckError::BodyColumns {
                                body: Name::new(Kind::BodyCheck, ContentId([id; 32])),
                                why: std::boxed::Box::new(why),
                            }
                        })?;
                    }
                }
            }
        }
        Ok(())
    }
}
