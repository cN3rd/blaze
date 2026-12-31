//! Simulated front, worker completions and loop state shared by the tiered driver tests.
use blaze_core::run_signals::Scripted;
use blaze_ladder::body_ids::{BodyId, Make, Read, RowKind};
use blaze_ladder::run::RunError as LadderRunError;
use blaze_ladder::run::special::{EntryLine, SpecialMade, StartHead};
use std::io::{Read as _, Write as _};
use std::os::fd::FromRawFd as _;

use super::{
    BodyIds, Bounds, Builder, ByHash, CapVec, CasKey, Chosen, CodeStore, CodeSymbol, CompileDone,
    CompileMade, CompileResult, ContentId, Deadline, Duration, EntryError, EntryForm,
    ExportLtoMachine, Form, Front, ItemKey, JitWorkerId, Lazy, LoopError, ParentError, Publication,
    TierUpDispatch, TierUpFront, TierUpOutcome, TierUpWorkerId, TieredPool, Vec, WireOut,
    WireSymbol, run_parent, tiered_jit_error, wire_out,
};
use crate::code_pool::{TierStorage, compile_blzlir_to_opt_in};
use crate::run_ids::{Checked, NotRunnable, Runnable};
use crate::run_parent::{Gate, Start};

pub(super) enum Action<'a> {
    Send { after: Duration, message: &'a [u8] },
    Await { answers: u32 },
    Exit { after: Duration, status: i32 },
}

pub(super) struct ScriptChild {
    _dir: tempfile::TempDir,
    answers: std::path::PathBuf,
}

impl ScriptChild {
    pub(super) fn spawn(
        actions: &[Action<'_>],
    ) -> (super::LinkedChild, blaze_core::linked::channel::Channel, Self) {
        use blaze_core::linked::channel;
        use blaze_core::linked::run::{self, ParentDeath, RunLink, Streams};

        let root = std::env::current_dir().expect("current directory");
        let dir = tempfile::Builder::new()
            .prefix("own-process-child-")
            .tempdir_in(root)
            .expect("child fixture");
        let script = dir.path().join("script");
        let answers = dir.path().join("answers");
        let mut file = std::fs::File::create(&script).expect("script");
        for action in actions {
            match action {
                Action::Send { after, message } => {
                    file.write_all(&[1]).expect("action");
                    file.write_all(&u64::try_from(after.as_millis()).expect("delay").to_le_bytes())
                        .expect("delay");
                    file.write_all(
                        &u32::try_from(message.len()).expect("message length").to_le_bytes(),
                    )
                    .expect("length");
                    file.write_all(message).expect("message");
                }
                Action::Await { answers } => {
                    file.write_all(&[2]).expect("action");
                    file.write_all(&answers.to_le_bytes()).expect("answers");
                }
                Action::Exit { after, status } => {
                    file.write_all(&[3]).expect("action");
                    file.write_all(&u64::try_from(after.as_millis()).expect("delay").to_le_bytes())
                        .expect("delay");
                    file.write_all(&status.to_le_bytes()).expect("status");
                }
            }
        }
        drop(file);
        let (channel, end) = channel::pair().expect("linked channel");
        let command = blaze_core::Command {
            program: std::env::current_exe().expect("test executable"),
            args: ["--exact", "own_process::test_support::script_child_entry", "--nocapture"]
                .into_iter()
                .map(Into::into)
                .collect(),
            env: vec![
                ("BLAZE_TEST_CHILD_SCRIPT".into(), script.into_os_string()),
                ("BLAZE_TEST_CHILD_ANSWERS".into(), answers.clone().into_os_string()),
            ],
            dir: dir.path().to_path_buf(),
            stdin: vec![],
            sandbox: blaze_core::Sandbox::Off,
            memory: None,
        };
        let streams = Streams {
            stdin: run::Input::Null,
            stdout: run::Output::Null,
            stderr: run::Output::Inherit,
        };
        let link = RunLink {
            inherit: &[(end.fd(), channel::CHILD_FD)],
            streams,
            arg0: None,
            own_group: false,
            parent_death: ParentDeath::STRONGEST,
        };
        let child = run::start_run(&command, &link).expect("spawn scripted process").child;
        drop(end);
        (child, channel, Self { _dir: dir, answers })
    }

    pub(super) fn answers(&self) -> u32 {
        std::fs::read_to_string(&self.answers)
            .expect("child reply count")
            .parse()
            .expect("reply count")
    }
}

#[test]
#[expect(unsafe_code, reason = "the linked spawn transfers sole ownership of fd 3 to the child")]
fn script_child_entry() {
    let Ok(script) = std::env::var("BLAZE_TEST_CHILD_SCRIPT") else { return };
    let answers = std::env::var("BLAZE_TEST_CHILD_ANSWERS").expect("answers path");
    let mut script = std::fs::File::open(&script)
        .unwrap_or_else(|error| panic!("open child script {script}: {error}"));
    // SAFETY: the linked spawn gives this test process sole ownership of the
    // open Unix stream on fd 3; no other owner will close it while `link` lives.
    let mut link = unsafe { std::os::unix::net::UnixStream::from_raw_fd(3) };
    link.set_read_timeout(Some(std::time::Duration::from_secs(15))).expect("read timeout");
    let mut received = 0u32;
    loop {
        let mut op = [0u8; 1];
        if script.read(&mut op).expect("read action") == 0 {
            break;
        }
        match op[0] {
            1 => {
                let mut delay = [0u8; 8];
                let mut size = [0u8; 4];
                script.read_exact(&mut delay).expect("read delay");
                script.read_exact(&mut size).expect("read size");
                std::thread::sleep(Duration::from_millis(u64::from_le_bytes(delay)));
                let mut message = vec![0u8; u32::from_le_bytes(size) as usize];
                script.read_exact(&mut message).expect("read message");
                link.write_all(&message).expect("send child request");
            }
            2 => {
                let mut target = [0u8; 4];
                script.read_exact(&mut target).expect("read target");
                while received < u32::from_le_bytes(target) {
                    let mut size = [0u8; 4];
                    link.read_exact(&mut size).expect("receive parent reply length");
                    let mut message = vec![0u8; u32::from_be_bytes(size) as usize];
                    link.read_exact(&mut message).expect("receive parent reply");
                    received += 1;
                }
                std::fs::write(&answers, received.to_string()).expect("save reply count");
            }
            3 => {
                let mut delay = [0u8; 8];
                let mut status = [0u8; 4];
                script.read_exact(&mut delay).expect("read delay");
                script.read_exact(&mut status).expect("read status");
                std::thread::sleep(Duration::from_millis(u64::from_le_bytes(delay)));
                std::process::exit(i32::from_le_bytes(status));
            }
            _ => panic!("unknown child script action"),
        }
    }
}

pub(super) fn name_of(item: u128) -> [u8; 20] {
    let mut name = [0; 20];
    name[..16].copy_from_slice(&item.to_le_bytes());
    name
}

pub(super) fn sym_of(item: u128) -> [u8; 32] {
    blaze_ladder::symbols::fn_symbol_of_name(&name_of(item)).0
}

pub(super) fn make_entry(item: u128) -> Vec<u8> {
    let mut entry = Vec::new();
    entry.extend_from_slice(&item.to_le_bytes());
    entry
}

pub(super) struct EmptyForm;
impl Form for EmptyForm {
    fn declared(
        &self,
        _: &[u8],
        _: &mut blaze_ladder::body_ids::DeclaredList,
    ) -> Result<(), EntryError> {
        Ok(())
    }
}

pub(super) struct SimStart {
    symbol: [u8; 32],
    roots: CapVec<(ItemKey, [u8; 20])>,
}

impl Start for SimStart {
    fn head(&self) -> StartHead {
        StartHead {
            line: EntryLine { form: EntryForm::Unit, symbol: CodeSymbol(self.symbol) },
            personality: None,
        }
    }
    fn root_count(&self) -> usize {
        self.roots.len()
    }
    fn root_row(&self, i: usize) -> (ItemKey, &[u8]) {
        let (item, name) = &self.roots[i];
        (*item, name)
    }
    fn maker_entry(&self) -> Option<ItemKey> {
        self.roots.first().map(|root| root.0)
    }
    fn special(
        &self,
        _: &CodeSymbol,
        _: &Builder,
        _: &mut dyn CodeStore,
    ) -> Result<Option<SpecialMade>, ParentError> {
        Ok(None)
    }
}

#[derive(Clone, Copy)]
pub(super) struct SimIds {
    read: Option<Read>,
    key: fn(ItemKey) -> Option<ContentId>,
}

impl BodyIds for SimIds {
    fn body_check(&self, item: ItemKey) -> Option<BodyId<'_>> {
        Some(BodyId { key: (self.key)(item)?, reads: self.read.as_slice() })
    }
    fn today(&self, fact: &[u8; 32]) -> Option<[u8; 32]> {
        self.read.filter(|read| read.fact == *fact).map(|read| read.digest)
    }
    fn crate_fact(&self, _: ItemKey) -> Option<Read> {
        self.read
    }
}

impl Gate for SimIds {
    fn runnable(&self, item: ItemKey) -> Result<Runnable, NotRunnable> {
        Checked::Clean.runs(item)
    }
}

pub(super) struct NoSerialMaker;
impl Make for NoSerialMaker {
    type Error = LadderRunError;
    type Grant = crate::code_pool::PoolGrant<Runnable>;
    fn make(
        &mut self,
        _: &Self::Grant,
        _: ItemKey,
        _: &[u8],
        _: &mut blaze_ladder::body_ids::EntryBuffer<'_>,
    ) -> Result<(), LadderRunError> {
        panic!("unexpected main-thread compilation")
    }
    fn make_static(
        &mut self,
        _: &Self::Grant,
        _: ItemKey,
        _: &mut blaze_ladder::body_ids::EntryBuffer<'_>,
    ) -> Result<(), LadderRunError> {
        panic!("unexpected main-thread static compilation")
    }
    fn make_thread_local(
        &mut self,
        _: &Self::Grant,
        _: ItemKey,
        _: &mut blaze_ladder::body_ids::EntryBuffer<'_>,
    ) -> Result<(), LadderRunError> {
        panic!("unexpected main-thread TLS compilation")
    }
}

pub(super) struct SimFront {
    symbol: [u8; 32],
    roots: &'static [u128],
    ids: SimIds,
    form: &'static dyn Form,
    pub(super) statics: fn(&[u8], &mut CapVec<WireSymbol>) -> Result<(), EntryError>,
    pub(super) text_bytes: fn(ItemKey) -> Option<usize>,
}

impl SimFront {
    pub(super) fn empty(symbol: [u8; 32], form: &'static dyn Form) -> Self {
        Self {
            symbol,
            roots: &[],
            form,
            ids: SimIds { read: None, key: |_| None },
            statics: |_, _| Ok(()),
            text_bytes: |_| None,
        }
    }

    pub(super) fn new(
        roots: &'static [u128],
        form: &'static dyn Form,
        fact: [u8; 32],
        digest: [u8; 32],
    ) -> Self {
        Self {
            roots,
            ids: SimIds {
                read: Some(Read { fact, digest }),
                key: |item| {
                    Some(ContentId::of("tiered driver simulated body", &item.0.to_le_bytes()))
                },
            },
            ..Self::empty(sym_of(roots[0]), form)
        }
    }

    pub(super) fn with_key(mut self, key: fn(ItemKey) -> Option<ContentId>) -> Self {
        self.ids.key = key;
        self
    }
}

impl Publication for SimFront {
    fn for_publication(
        &mut self,
        _: [u8; 32],
        _: &[u8],
        _: bool,
        _: &mut CapVec<u8>,
    ) -> Result<bool, ParentError> {
        Ok(false)
    }
}

impl Front for SimFront {
    type Start = SimStart;
    type Ids = SimIds;
    type Maker = NoSerialMaker;
    fn start(&mut self) -> Result<SimStart, ParentError> {
        let mut roots = CapVec::new();
        for &item in self.roots {
            roots.push((ItemKey(item), name_of(item)));
        }
        Ok(SimStart { symbol: self.symbol, roots })
    }
    fn ids(&mut self) -> Result<SimIds, ParentError> {
        Ok(self.ids)
    }
    fn maker(&mut self, _: &SimStart, _: &SimIds) -> Result<NoSerialMaker, ParentError> {
        Ok(NoSerialMaker)
    }
    fn form(&self) -> &dyn Form {
        self.form
    }
    fn record_of<'e>(&self, entry: &'e [u8]) -> Result<&'e [u8], EntryError> {
        Ok(entry)
    }
    fn statics_named(&self, entry: &[u8], out: &mut CapVec<WireSymbol>) -> Result<(), EntryError> {
        (self.statics)(entry, out)
    }
    fn each_vtable(
        &self,
        _: [u8; 32],
        _: &[u8],
        _: &mut dyn FnMut(WireSymbol, &[u8]) -> Result<(), ParentError>,
    ) -> Result<(), ParentError> {
        Ok(())
    }
    fn item_text_bytes(&mut self, item: ItemKey) -> Option<usize> {
        (self.text_bytes)(item)
    }
}

pub(super) struct SimIo {
    pub(super) signals: Scripted<'static>,
    pub(super) inbox: Vec<u8>,
    pub(super) out: WireOut,
    pub(super) startup: CapVec<(run_parent::PooledJob, u64)>,
    pub(super) opt: CapVec<(CasKey, CasKey)>,
    pub(super) lir: CapVec<CasKey>,
    pub(super) bounds: Bounds,
}

impl SimIo {
    pub(super) fn new() -> Self {
        Self {
            signals: Scripted::new(&[]),
            inbox: Vec::new(),
            out: wire_out(),
            startup: CapVec::new(),
            opt: CapVec::new(),
            lir: CapVec::new(),
            bounds: Bounds {
                tick: Duration::from_millis(20),
                write: run_parent::WRITE_BOUND,
                until: Deadline::at(Duration::from_secs(30)),
                grace: Duration::from_secs(2),
            },
        }
    }
}

pub(super) fn finish_tier_up<'t>(
    queue: &mut CapVec<(TierUpWorkerId, TierUpDispatch<'t>)>,
    machine: ExportLtoMachine,
    storage: &'t TierStorage,
    lower: impl FnOnce([u8; 32]) -> Option<&'t [u8]>,
) -> Option<TierUpOutcome<'t>> {
    if queue.is_empty() {
        return None;
    }
    let (worker, dispatch) = queue.swap_remove(0);
    let (slot, symbol, base_key, lir) = match dispatch {
        TierUpDispatch::FromCachedLir { slot, symbol, base_key, blzlir_bytes } => {
            (slot, symbol, base_key, Some(blzlir_bytes))
        }
        TierUpDispatch::LowerAndOptimize { slot, job } => {
            (slot, job.symbol, job.base_key, lower(job.symbol))
        }
    };
    let compiled = lir.and_then(|bytes| compile_blzlir_to_opt_in(bytes, machine, storage));
    Some(TierUpOutcome {
        worker,
        slot,
        symbol,
        base_key,
        compiled,
        built_lir: None,
        inlined_callees: &[],
        cancelled: false,
    })
}

#[derive(Clone, Copy)]
pub(super) enum SimWork {
    Demand(u128),
}

pub(super) struct SimPool<'t> {
    seed: u64,
    work: SimWork,

    machine: ExportLtoMachine,
    tier_storage: &'t TierStorage,
    leaf_blzlir: &'t [u8],
    in_flight_compiles: CapVec<(JitWorkerId, run_parent::PooledJob, u8)>,
    in_flight_tier_ups: CapVec<(TierUpWorkerId, TierUpDispatch<'t>)>,
    pub(super) compile_counts: ByHash<[u8; 32], usize, foldhash::fast::FixedState>,
    pub(super) tier_up_dispatches: usize,
    pub(super) max_concurrent_compiles: usize,
    pub(super) fail_dispatch_symbol: Option<[u8; 32]>,
}

impl<'r, 'a, 'm, 't> TieredPool<'r, 'a, 'm, 't, SimFront> for SimPool<'t> {
    fn serve_procs(&mut self) -> Result<(), LoopError> {
        Ok(())
    }

    fn dispatch_compile(
        &mut self,
        worker: JitWorkerId,
        job: run_parent::PooledJob,
        _lazy: &mut Lazy<'r, TierUpFront<'m, SimFront>, Chosen<'r>>,
    ) -> Result<(), LoopError> {
        if self.fail_dispatch_symbol == Some(job.symbol) {
            return Err(tiered_jit_error(
                job.symbol,
                "sim: Tier-0 compile inbox closed while handing symbol",
            ));
        }
        let count = self.compile_counts.entry(job.symbol).or_insert(0);
        *count += 1;
        // Seeded per-symbol delay so worker 1 can finish before worker 0 across seeds.
        let delay = (self.seed ^ u64::from(job.symbol[0]) ^ u64::from(worker.0)) % 3 + 1;
        let delay = u8::try_from(delay).expect("simulated delay is one to three ticks");
        {
            self.in_flight_compiles.push((worker, job, delay));
        }
        if self.in_flight_compiles.len() > self.max_concurrent_compiles {
            self.max_concurrent_compiles = self.in_flight_compiles.len();
        }
        Ok(())
    }

    fn try_recv_compile(&mut self) -> Result<Option<CompileDone>, LoopError> {
        for i in 0..self.in_flight_compiles.len() {
            if self.in_flight_compiles[i].2 > 0 {
                self.in_flight_compiles[i].2 -= 1;
            }
            if self.in_flight_compiles[i].2 == 0 {
                let (worker, job, _) = self.in_flight_compiles.swap_remove(i);
                let item = job.order.tabled.0;
                let entry = make_entry(item);
                let (hot, make_ns) = match self.work {
                    SimWork::Demand(hot) => (hot, 100),
                };
                let lir = (job.order.kind == RowKind::Instance && item == hot).then(|| {
                    let mut v = Vec::with_capacity(self.leaf_blzlir.len());
                    v.extend_from_slice(self.leaf_blzlir);
                    v
                });
                return Ok(Some(CompileDone {
                    worker,
                    symbol: job.symbol,
                    result: Ok(CompileResult::Made(CompileMade {
                        entry,
                        lir,
                        wave_calls: None,
                        poly_artifact: None,
                        quotient_hits: 0,
                        make_ns,
                        sizes: None,
                    })),
                }));
            }
        }
        Ok(None)
    }

    fn dispatch_tier_up(
        &mut self,
        worker: TierUpWorkerId,
        job: TierUpDispatch<'t>,
        _lazy: &mut Lazy<'r, TierUpFront<'m, SimFront>, Chosen<'r>>,
    ) -> Result<bool, LoopError> {
        self.tier_up_dispatches += 1;
        {
            self.in_flight_tier_ups.push((worker, job));
        }
        Ok(true)
    }

    fn try_recv_tier_up(&mut self) -> Option<TierUpOutcome<'t>> {
        let leaf = self.leaf_blzlir;
        // The multi-thread case can lower only its hot item. The speculative case needs cached LIR.
        let eligible = match self.work {
            SimWork::Demand(hot) => Some(sym_of(hot)),
        };
        finish_tier_up(&mut self.in_flight_tier_ups, self.machine, self.tier_storage, |symbol| {
            (Some(symbol) == eligible).then_some(leaf)
        })
    }
}

impl<'t> SimPool<'t> {
    pub(super) fn new(
        seed: u64,
        machine: ExportLtoMachine,
        tier_storage: &'t TierStorage,
        leaf_blzlir: &'t [u8],
        work: SimWork,
    ) -> Self {
        Self {
            seed: seed.wrapping_mul(match work {
                SimWork::Demand(_) => 31,
            }),
            work,
            machine,
            tier_storage,
            leaf_blzlir,
            in_flight_compiles: CapVec::new(),
            in_flight_tier_ups: CapVec::new(),
            compile_counts: ByHash::with_hasher(foldhash::fast::FixedState::default()),
            tier_up_dispatches: 0,
            max_concurrent_compiles: 0,
            fail_dispatch_symbol: None,
        }
    }
}
