//! The code index kept across commands, on blaze-core's simulation (rules 26, 43, 64): an entry
//! put by one process is read in place by the next; a second walk of the same program makes
//! nothing (the emitter's calls counted by `RecordRun::made`), and the control that keeps
//! today's `MemoryStore` makes everything again (rule 23: the cause removed, the effect gone);
//! every input a key covers, moved alone, is a miss; a key planted without one of its inputs is
//! caught by the store's two-values refusal. The oracle is the model `entry(n)` under its key
//! (rule 8), never another store's answer.

use crate::store_consts::{STORE_DIR, StoreAlloc};
use blaze_cas::Key as CasKey;
use blaze_cas::plain::{
    Driven, Lent, LentError, Liveness, LockStep, Namespace, PlainConfig, Settings as StoreSettings,
    Tag, Visibility,
};
use blaze_cas::storage::StoreIo as Sim;
use blaze_core::FileName;
use blaze_emit::{Isa, Os};
use blaze_ids::ContentId;
use blaze_ids::producer::{CodeBuilder, Producers};
use blaze_ladder::body_ids::{BodyId, Read, record_key};
use blaze_ladder::code_records::TierName;
use blaze_ladder::code_records::{
    Builder, CodeClass, CodeKey, CodeStore, KeyParts, KeyPlant, MemoryStore, PanicStrategy,
    RecordRun, Settings, StoreError, body_digest, code_key, code_key_planted, getter_parts,
    make_getter_entry,
};
use blaze_ladder::front2::body_reads::ReadsDigest;
use blaze_ladder::run::OverflowChecks;
use blaze_ladder::symbols::fn_symbol_of_name;
use blaze_toolchain::ToolchainId;

use super::HomeCodeStore;
use blaze_keyed::kind::ReservedTag;
use std::string::String;

/// Render an error into the simulation oracle's failure words.
fn told<E: core::fmt::Display>(what: &str, e: E) -> String {
    let words = std::format!("{what}: {e}");
    drop(e);
    words
}

type TestResult<T> = Result<T, std::boxed::Box<dyn std::error::Error>>;

fn store_name() -> FileName {
    let Some(dir) = FileName::new(STORE_DIR) else {
        panic!("invalid simulated store name");
    };
    dir
}

/// Simulate the CLI's reached-key store with immediate arena visibility.
fn open(
    driver: blaze_cas::storage::StoreIo,
    boot: u64,
    nonce: u64,
    durable: bool,
) -> Result<Lent<blaze_cas::storage::StoreIo, StoreAlloc>, LentError> {
    let alloc = std::alloc::Global;
    let settings = StoreSettings {
        durable,
        trusted_writer: crate::TRUSTED_BUILDER,
        ..StoreSettings::default()
    };
    let cfg = PlainConfig {
        dir: store_name(),
        tags: 1 << 50,
        cap_bytes: settings.cap_bytes(),
        boot,
        nonce,
        durable,
        machine: PlainConfig::empty_machine(alloc),
        writes: settings.writes(alloc),
        reads: settings.reads(alloc),
        liveness: Liveness::Reached,
        lock_step: LockStep::Backoff,
    };
    let store = Driven::with(driver, std::path::Path::new("/"), cfg, alloc)
        .map_err(|why| LentError::Store { doing: "opening simulated code store", why })?;
    let visibility = Visibility::InArena { shared: std::alloc::Global };
    Ok(Lent::with_visibility(store, alloc, visibility))
}

/// Foreground exit releases the process lease in the same commit as its roots.
fn finish(lent: &Lent<blaze_cas::storage::StoreIo, StoreAlloc>) -> Result<(), LentError> {
    lent.release_lease();
    lent.commit()?;
    Ok(())
}

/// Process `n` of one boot over `sim`.
fn process(sim: Sim, n: u64) -> Result<Lent<Sim, StoreAlloc>, LentError> {
    open(sim, 1, 7000 + n, StoreSettings::default().durable)
}

fn back(lent: Lent<Sim, StoreAlloc>) -> Sim {
    lent.into_store().into_driver()
}

/// What the lazy parent builds for (run_parent.rs `builder_for`), with a fixed toolchain id.
fn builder() -> Builder {
    let Ok(edition) = edition::PackageEdition::of_manifest("2024") else {
        panic!("invalid test edition")
    };
    Builder {
        isa: Isa { arch: blaze_emit::Arch::Arm64, os: Os::MacOs, lse: true },
        tier: TierName::Reference,
        settings: Settings {
            overflow_checks: OverflowChecks::On,
            debug_assertions: false,
            panic: PanicStrategy::Unwind,
        },
        toolchain: ToolchainId([7; 32]),
        producer: Producers::for_tests(b"code store test builder").get::<CodeBuilder>(),
        edition,
    }
}

/// The text of model fn `n`.
fn text(n: u32) -> String {
    std::format!("fn f{n}() -> u32 {{ {n} }}")
}

/// The digest of what model fn `n`'s check read, version `v` (a callee's signature that moved
/// is another version).
fn reads(n: u32, v: u8) -> ReadsDigest {
    let mut bytes = [0u8; 5];
    bytes[..4].copy_from_slice(&n.to_le_bytes());
    bytes[4] = v;
    ReadsDigest(ContentId::of("code store test reads", &bytes))
}

/// Model instance `n`'s own parts of its key.
fn parts(n: u32) -> KeyParts {
    KeyParts {
        symbol: fn_symbol_of_name(&n.to_le_bytes()),
        body: body_digest(text(n).as_str(), Some(reads(n, 0))),
        ground: ContentId::of("code store test ground", &n.to_le_bytes()),
    }
}

/// Instance `n`'s one entry (rule 21): 1 to 300 bytes.
fn entry(n: u32) -> Vec<u8> {
    {
        let mut out = Vec::new();
        out.extend(
            (0..1 + ((n as usize) * 41) % 300)
                .map(|i| (n as usize).wrapping_mul(151).wrapping_add(i).to_le_bytes()[0]),
        );
        out
    }
}

/// An entry put by one process is read in place by the next, through the commit after the
/// answer; a key never put is a miss; other bytes under a committed key are `TwoValues`, equal
/// bytes no write; a record of another tag under a code key is refused, never read as code.
/// Prints "code store: 64 entries read in place in the next process; other bytes refused; another tag refused".
#[test]
fn entries_reach_the_next_process_and_are_read_in_place() -> TestResult<()> {
    let lent = process(Sim::simulated(1), 1)?;
    let mut store = HomeCodeStore::new(&lent);
    for n in 0..64 {
        store.put(CodeClass::Program, code_key(&parts(n), &builder()), &entry(n))?;
        assert_eq!(
            store.get(code_key(&parts(n), &builder()))?,
            Some(&entry(n)[..]),
            "entry {n} from the arena"
        );
    }
    drop(store);
    finish(&lent)?;
    let lent = process(back(lent), 2)?;
    let mut store = HomeCodeStore::new(&lent);
    for n in 0..64 {
        assert_eq!(
            store.get(code_key(&parts(n), &builder()))?,
            Some(&entry(n)[..]),
            "entry {n} in the next process"
        );
    }
    let counts = lent.counts();
    assert_eq!((counts.from_segments, counts.from_puts), (64, 0), "{counts:?}");
    assert_eq!(store.get(code_key(&parts(5000), &builder()))?, None);
    let key = code_key(&parts(7), &builder());
    match store.put(CodeClass::Program, key, &entry(8)) {
        Err(StoreError::TwoValues { key: refused }) => assert_eq!(refused, key),
        other => panic!("other bytes under a committed code key were not refused: {other:?}"),
    }
    store.put(CodeClass::Program, key, &entry(7))?;
    // A record of the drive's (or any other) tag under a key the code index asks.
    let other = CodeKey(ContentId::of("code store test other tag", b"x"));
    lent.put(&CasKey(other.0), Namespace::LOCAL, Tag(1), b"not a code entry")?;
    assert_ne!(Tag(1), ReservedTag::Code.tag());
    match store.get(other) {
        Err(StoreError::Failed { key, .. }) => assert_eq!(key, other),
        found => panic!("a record of another tag was read as a code entry: {found:?}"),
    }
    println!(
        "code store: 64 entries read in place in the next process; other bytes refused; another tag refused"
    );
    Ok(())
}

/// `RecordRun`'s walk over the two program parts made from no text (the thread-local getter and
/// ender, each emitted by `make_entry`): the second process over
/// the home's store makes nothing and finds both, and what it finds equals a fresh emission
/// (rule 25). The control: a `MemoryStore` made fresh in each process,
/// which makes both again.
/// Prints "code store walk: first made 2 found 0; second made 0 found 2; control (memory store) second made 2 found 0".
#[test]
fn a_second_walk_over_the_home_store_emits_nothing() -> TestResult<()> {
    let walk = |store: &mut dyn CodeStore| -> TestResult<(usize, usize)> {
        let mut run = RecordRun::new(store, builder()).map_err(|error| error.to_string())?;
        run.getter()?;
        run.ender()?;
        Ok((run.made(), run.found()))
    };
    let lent = process(Sim::simulated(2), 1)?;
    let first = walk(&mut HomeCodeStore::new(&lent))?;
    finish(&lent)?;
    let lent = process(back(lent), 2)?;
    let second = walk(&mut HomeCodeStore::new(&lent))?;
    let kept = HomeCodeStore::new(&lent);
    let made = make_getter_entry(builder().isa)?;
    assert_eq!(
        kept.get(code_key(&getter_parts(), &builder()))?,
        Some(&made[..]),
        "the kept getter entry is not the bytes a fresh emission writes"
    );
    let control_first = walk(&mut MemoryStore::new())?;
    let control = walk(&mut MemoryStore::new())?;
    println!(
        "code store walk: first made {} found {}; second made {} found {}; control (memory store) second made {} found {}",
        first.0, first.1, second.0, second.1, control.0, control.1
    );
    assert_eq!(first, (2, 0));
    assert_eq!(second, (0, 2), "the second process emitted again over the home's store");
    assert_eq!(
        (control_first, control),
        ((2, 0), (2, 0)),
        "the control kept code across processes: the cause is not the store"
    );
    Ok(())
}

/// THE STALE-ANSWER TEST. The base entry is committed; then each input `code_key` covers is
/// moved alone and the entry under the moved key must be a miss in the next process: the
/// body's text, the check's read list (a callee's signature, an ADT's definition, an impl
/// bucket), the ground facts (a projection normalized otherwise), the symbol (other ground
/// arguments), overflow checks, debug assertions, the panic strategy, the tier, the toolchain,
/// the target's LSE and its OS. A comment added to the body is NOT an input (its tokens are
/// trivia) and must be found. Then `record_key`'s inputs (D106): the BodyCheck key, a read's
/// digest, a crate fact's digest, and the code builder's producer id (D105).
/// Prints "code store stale: code_key 11 inputs moved, 11 misses, comment found; record_key 4 inputs moved, 4 misses".
#[test]
fn every_covered_input_moved_alone_is_a_miss() -> TestResult<()> {
    let base_parts = parts(1);
    let base = builder();
    let with_parts = |p: KeyParts| code_key(&p, &base);
    let with_builder = |b: Builder| code_key(&base_parts, &b);
    let moved = [
        (
            "the body's text",
            with_parts(KeyParts {
                body: body_digest("fn f1() -> u32 { 2 }", Some(reads(1, 0))),
                ..base_parts
            }),
        ),
        (
            "a callee's signature (the check's read list)",
            with_parts(KeyParts {
                body: body_digest(text(1).as_str(), Some(reads(1, 1))),
                ..base_parts
            }),
        ),
        (
            "the ground facts",
            with_parts(KeyParts {
                ground: ContentId::of("code store test ground", b"moved"),
                ..base_parts
            }),
        ),
        (
            "the symbol",
            with_parts(KeyParts {
                symbol: fn_symbol_of_name(b"other ground arguments"),
                ..base_parts
            }),
        ),
        (
            "overflow checks",
            with_builder(Builder {
                settings: Settings { overflow_checks: OverflowChecks::Off, ..base.settings },
                ..base
            }),
        ),
        (
            "debug assertions",
            with_builder(Builder {
                settings: Settings { debug_assertions: true, ..base.settings },
                ..base
            }),
        ),
        (
            "the panic strategy",
            with_builder(Builder {
                settings: Settings { panic: PanicStrategy::Abort, ..base.settings },
                ..base
            }),
        ),
        ("the tier", with_builder(Builder { tier: TierName::Optimizer, ..base })),
        ("the toolchain", with_builder(Builder { toolchain: ToolchainId([8; 32]), ..base })),
        ("the target's LSE", with_builder(Builder { isa: Isa { lse: false, ..base.isa }, ..base })),
        (
            "the target's OS",
            with_builder(Builder { isa: Isa { os: Os::Linux, ..base.isa }, ..base }),
        ),
    ];
    let comment = with_parts(KeyParts {
        body: body_digest("fn f1() -> u32 { /* why */ 1 }", Some(reads(1, 0))),
        ..base_parts
    });

    // record_key (body_ids.rs): one BodyCheck read and one crate fact.
    let producers = Producers::for_tests(b"code store stale");
    let producer = producers.get::<CodeBuilder>();
    let read = Read { fact: [1; 32], digest: [2; 32] };
    let fact = Read { fact: [3; 32], digest: [4; 32] };
    let symbol = fn_symbol_of_name(b"record key instance");
    let body_key = ContentId::of("code store test body check", b"1");
    let record = |key: ContentId,
                  read: Read,
                  fact: Read,
                  producer: &blaze_ids::producer::ProducerId<CodeBuilder>| {
        let reads = [read];
        record_key(symbol, &BodyId { key, reads: &reads }, &[fact], &base, producer)
    };
    let record_base = record(body_key, read, fact, &producer);
    let other_producers = Producers::for_tests(b"code store stale: another code builder");
    let record_moved = [
        (
            "the BodyCheck key",
            record(ContentId::of("code store test body check", b"2"), read, fact, &producer),
        ),
        ("a read's digest", record(body_key, Read { digest: [5; 32], ..read }, fact, &producer)),
        (
            "a crate fact's digest",
            record(body_key, read, Read { digest: [6; 32], ..fact }, &producer),
        ),
        (
            "the code builder's producer id",
            record(body_key, read, fact, &other_producers.get::<CodeBuilder>()),
        ),
    ];

    let lent = process(Sim::simulated(3), 1)?;
    let mut store = HomeCodeStore::new(&lent);
    store.put(CodeClass::Program, code_key(&base_parts, &base), &entry(1))?;
    store.put(CodeClass::Program, record_base, &entry(2))?;
    drop(store);
    finish(&lent)?;
    let lent = process(back(lent), 2)?;
    let store = HomeCodeStore::new(&lent);
    assert_eq!(
        store.get(code_key(&base_parts, &base))?,
        Some(&entry(1)[..]),
        "the base entry is not found: the misses below prove nothing"
    );
    assert_eq!(
        store.get(record_base)?,
        Some(&entry(2)[..]),
        "the record_key base entry is not found"
    );
    let mut misses = 0;
    for (input, key) in moved.iter() {
        assert_eq!(store.get(*key)?, None, "{input} moved and the old entry was found: stale code");
        misses += 1;
    }
    assert_eq!(
        store.get(comment)?,
        Some(&entry(1)[..]),
        "a comment moved the key: trivia is in it"
    );
    let mut record_misses = 0;
    for (input, key) in record_moved.iter() {
        assert_eq!(
            store.get(*key)?,
            None,
            "record_key: {input} moved and the old entry was found: stale code"
        );
        record_misses += 1;
    }
    println!(
        "code store stale: code_key {} inputs moved, {misses} misses, comment found; record_key {} inputs moved, {record_misses} misses",
        moved.len(),
        record_moved.len()
    );
    Ok(())
}

/// A key planted without one of its inputs: a dev entry and a release entry (overflow checks on
/// and off) or a fast and an optimized one fall under ONE key, and the second put, in the next
/// process, is the store's `TwoValues` (rule 21), never served or overwritten. Without the
/// plant the two keys differ and both puts stand.
/// Prints "code store planted: WithoutOverflow caught by TwoValues; WithoutTier caught by TwoValues; unplanted both stand".
#[test]
fn a_key_without_an_input_is_caught_by_the_two_values_refusal() -> TestResult<()> {
    let base = builder();
    let release = Builder {
        settings: Settings { overflow_checks: OverflowChecks::Off, ..base.settings },
        ..base
    };
    let optimized = Builder { tier: TierName::Optimizer, ..base };
    let caught = |plant: KeyPlant, other: Builder, seed: u64| -> TestResult<bool> {
        let lent = process(Sim::simulated(seed), 1)?;
        let mut store = HomeCodeStore::new(&lent);
        store.put(CodeClass::Program, code_key_planted(&parts(1), &base, plant), &entry(1))?;
        drop(store);
        finish(&lent)?;
        let lent = process(back(lent), 2)?;
        let mut store = HomeCodeStore::new(&lent);
        match store.put(CodeClass::Program, code_key_planted(&parts(1), &other, plant), &entry(2)) {
            Err(StoreError::TwoValues { .. }) => Ok(true),
            Ok(()) => Ok(false),
            Err(failed) => Err(failed.into()),
        }
    };
    assert!(
        caught(KeyPlant::WithoutOverflow, release, 10)?,
        "a key without the overflow setting was not caught"
    );
    assert!(caught(KeyPlant::WithoutTier, optimized, 11)?, "a key without the tier was not caught");
    assert!(
        !caught(KeyPlant::None, release, 12)?,
        "the full key refused a release entry beside a dev one"
    );
    assert!(
        !caught(KeyPlant::None, optimized, 13)?,
        "the full key refused an optimized entry beside a fast one"
    );
    println!(
        "code store planted: WithoutOverflow caught by TwoValues; WithoutTier caught by TwoValues; unplanted both stand"
    );
    Ok(())
}

/// Deterministic simulation test (Rule 43) for the lease-rearm, manifest-adoption, swept-record
/// restoration, and concurrent GC protocol across 24 randomized seeds with sync failures,
/// process crashes, power cuts, a full fresh-open oracle, and 3 planted-bug controls (Rule 23).
#[test]
fn dst_lease_rearm_manifest_adoption_and_gc_protocol() {
    {
        run_lease_rearm_manifest_adoption_and_gc_dst();
    }
}

fn run_lease_rearm_manifest_adoption_and_gc_dst() {
    use blaze_cas::plain::{GRACE_NS, LEASE_NS, ROOT_LIFE_NS};
    use blaze_ladder::code_records::entry_of;
    use core::time::Duration;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    enum ProtocolPlant {
        None,
        SkipRearmLease,
        SkipEnsurePersisted,
    }

    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    let run_protocol_schedule = |seed: u64, plant: ProtocolPlant| -> Result<(), String> {
        let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let sim = std::rc::Rc::new(core::cell::RefCell::new(Sim::simulated(seed)));
        let mut next_nonce = 10u64;
        let mut boot_id = 1u64;

        let open_reached = |sim: &std::rc::Rc<core::cell::RefCell<Sim>>,
                            nonce: u64,
                            boot: u64,
                            durable: bool|
         -> Result<Lent<Sim, StoreAlloc>, String> {
            open(sim.borrow().clone_shared(), boot, nonce, durable)
                .map_err(|e| told("open failed", e))
        };
        let big_entry = |id: u32| -> Vec<u8> {
            {
                let mut out = Vec::with_capacity(4096);
                out.extend((0..4096).map(|i| {
                    (id as usize).wrapping_mul(67).wrapping_add(i).wrapping_mul(13).to_le_bytes()[0]
                }));
                out
            }
        };
        let ptr_key = |id: u32| CodeKey(ContentId::of("dst lease gc ptr", &id.to_le_bytes()));
        let content_key =
            |id: u32| CodeKey(ContentId::of("dst lease gc content", &id.to_le_bytes()));
        let base_key = CasKey(ContentId::of("dst lease gc base", &seed.to_le_bytes()));
        let ids_table = CasKey(ContentId::of("dst lease gc ids", &seed.to_le_bytes()));

        // Even seeds run durable mode (testing `fail_syncs` + full `sim.crash()` power cut + reboot);
        // odd seeds run non-durable mode (testing `processes_died()` crash + segment sealing).
        let durable = (seed % 2) == 0;
        {
            next_nonce += 1;
            let s = open_reached(&sim, next_nonce, boot_id, durable)?;
            s.put(&base_key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"baseline-durable")
                .map_err(|e| told("seed base", e))?;
            s.root_for("ans.base", &[base_key], ROOT_LIFE_NS).map_err(|e| told("root base", e))?;
            finish(&s).map_err(|e| told("commit base", e))?;
        }
        {
            next_nonce += 1;
            let s = open_reached(&sim, next_nonce, boot_id, durable)?;
            let mut codes = HomeCodeStore::new(&s);
            for id in 0..4u32 {
                let bytes = big_entry(id);
                codes
                    .put(CodeClass::Program, content_key(id), &bytes)
                    .map_err(|e| std::format!("seed put {id}: {e}"))?;
                codes
                    .point(CodeClass::Program, ptr_key(id), content_key(id))
                    .map_err(|e| std::format!("seed point {id}: {e}"))?;
            }
            drop(codes);
            finish(&s).map_err(|e| told("commit unrooted seed", e))?;
        }

        // Process `build` opens, runs a check-phase commit (`finish_store_for_check`), and rearms its lease.
        next_nonce += 1;
        let lent_build = open_reached(&sim, next_nonce, boot_id, durable)?;
        let check_key = CasKey(ContentId::of("dst check rec", &seed.to_le_bytes()));
        lent_build
            .put(&check_key, Namespace::LOCAL, ReservedTag::Drive.tag(), b"checked-ok")
            .map_err(|e| told("put check", e))?;
        lent_build
            .root_for("ans.check", &[check_key], ROOT_LIFE_NS)
            .map_err(|e| told("root check", e))?;
        finish(&lent_build).map_err(|e| told("check-phase after_answer", e))?;
        if plant != ProtocolPlant::SkipRearmLease {
            lent_build.rearm_lease();
        }
        // `export_program` builds/puts `RunIds` AFTER `finish_store_for_check` rearmed the lease.
        lent_build
            .put(&ids_table, Namespace::LOCAL, ReservedTag::Drive.tag(), b"run-ids-bytes")
            .map_err(|e| told("put ids", e))?;

        let mut codes = HomeCodeStore::new(&lent_build);

        let mut stepped = Vec::new();
        let mut next_new_id = 10u32;
        let mut gc_runs = 0u32;
        let mut mid_commits = 0u32;

        // Step initial pre-existing entries (0,1 via `pointed`+`get`, 2,3 via `Put::Same`) before GC sweeps S1.
        for id in 0..2u32 {
            let under = codes
                .pointed(ptr_key(id))
                .map_err(|e| std::format!("pointed {id}: {e}"))?
                .ok_or_else(|| std::format!("seed ptr {id} missing"))?;
            if under != content_key(id) {
                return Err(std::format!("seed ptr {id} pointed to wrong key"));
            }
            let got = codes
                .get(under)
                .map_err(|e| std::format!("get {id}: {e}"))?
                .ok_or_else(|| std::format!("seed content {id} missing"))?;
            if got != big_entry(id).as_slice() {
                return Err(std::format!("seed content {id} mismatch"));
            }
            stepped.push((id, true));
        }
        for id in 2..4u32 {
            let bytes = big_entry(id);
            codes
                .put(CodeClass::Program, content_key(id), &bytes)
                .map_err(|e| std::format!("put same {id}: {e}"))?;
            codes
                .point(CodeClass::Program, ptr_key(id), content_key(id))
                .map_err(|e| std::format!("point same {id}: {e}"))?;
            stepped.push((id, true));
        }

        // Randomized interleaving loop: PutNew (program & toolchain), MidCommit, ConcurrentGc.
        for step in 0..10u32 {
            let choice = next_u64(&mut rng) % 10;
            let force_gc = step == 1 && gc_runs == 0;
            let force_commit = step == 3 && mid_commits == 0;
            let force_second_commit = step == 8 && mid_commits < 2;
            if force_gc || (!force_commit && !force_second_commit && choice < 3) {
                next_nonce += 1;
                let lent_gc = open_reached(&sim, next_nonce, boot_id, durable)?;
                let _ = lent_gc
                    .compact_foreground(32)
                    .map_err(|e| told(std::format!("concurrent gc step {step}").as_str(), e))?;
                gc_runs += 1;
            } else if force_commit || force_second_commit || choice < 6 {
                let id = next_new_id;
                next_new_id += 1;
                let class = if (id % 3) == 0 { CodeClass::Toolchain } else { CodeClass::Program };
                let bytes = big_entry(id);
                codes
                    .put(class, content_key(id), &bytes)
                    .map_err(|e| std::format!("put new {id}: {e}"))?;
                codes
                    .point(class, ptr_key(id), content_key(id))
                    .map_err(|e| std::format!("point new {id}: {e}"))?;
                stepped.push((id, true));
                lent_build
                    .commit()
                    .map_err(|e| told(std::format!("mid-walk commit step {step}").as_str(), e))?;
                mid_commits += 1;
                if lent_build.leases_len() == 0 {
                    return Err(std::format!(
                        "seed {seed} step {step}: mid-walk commit acquired 0 leases (unprotected against concurrent GC)"
                    ));
                }
            } else {
                let id = next_new_id;
                next_new_id += 1;
                let class = if (id % 3) == 0 { CodeClass::Toolchain } else { CodeClass::Program };
                let bytes = big_entry(id);
                codes
                    .put(class, content_key(id), &bytes)
                    .map_err(|e| std::format!("put new {id}: {e}"))?;
                codes
                    .point(class, ptr_key(id), content_key(id))
                    .map_err(|e| std::format!("point new {id}: {e}"))?;
                stepped.push((id, true));
            }
        }

        // Ensure at least one concurrent GC followed by a mid-walk commit happened so S1 is dropped from manifest.
        {
            next_nonce += 1;
            let lent_gc = open_reached(&sim, next_nonce, boot_id, durable)?;
            let _ = lent_gc.compact_foreground(32).map_err(|e| told("post-loop gc", e))?;
        }
        {
            let id = next_new_id;
            let bytes = big_entry(id);
            codes
                .put(CodeClass::Program, content_key(id), &bytes)
                .map_err(|e| std::format!("put tail {id}: {e}"))?;
            codes
                .point(CodeClass::Program, ptr_key(id), content_key(id))
                .map_err(|e| std::format!("point tail {id}: {e}"))?;
            stepped.push((id, true));
            lent_build.commit().map_err(|e| told("tail mid-walk commit", e))?;
        }

        // Oracle Check A (in-build post-walk assembly): every stepped content key MUST be readable via `entry_of`.
        for &(id, _) in stepped.as_slice() {
            let got = entry_of(&codes, content_key(id))
                .map_err(|e| std::format!("post-walk entry_of {id}: {e}"))?;
            if got != Some(big_entry(id).as_slice()) {
                return Err(std::format!(
                    "seed {seed}: post-walk MissingEntry for stepped id {id}"
                ));
            }
        }

        // Restore swept entries and pin the two key sets via independent CAS indexes.
        if plant != ProtocolPlant::SkipEnsurePersisted {
            let _ = codes.ensure_persisted().map_err(|e| std::format!("ensure_persisted: {e}"))?;
        }
        let mut walked = codes.reached();
        let tool_made = codes.toolchain_made();
        drop(codes);

        walked.push(ids_table);
        for (name, keys) in [("prog.dst", walked.as_slice()), ("tool.dst", tool_made.as_slice())] {
            if !keys.is_empty() {
                let index = lent_build.index(keys).map_err(|e| told("index reached keys", e))?;
                lent_build.root_through(name, &[index], ROOT_LIFE_NS).map_err(|e| told(name, e))?;
            }
        }
        finish(&lent_build).map_err(|e| told("closing after_answer", e))?;
        drop(lent_build);

        // Inject a failed sync on durable seeds + power cut (new boot), or process death on non-durable seeds.
        if durable {
            sim.borrow_mut().fail_syncs(store_name());
            next_nonce += 1;
            let failing = open_reached(&sim, next_nonce, boot_id, true)?;
            let doomed = CasKey(ContentId::of("dst doomed sync", &seed.to_le_bytes()));
            failing
                .put(&doomed, Namespace::LOCAL, ReservedTag::Code.tag(), b"sync-will-fail")
                .map_err(|e| told("put doomed", e))?;
            match failing.commit() {
                Ok(_) => {
                    return Err(std::format!(
                        "seed {seed}: expected durable commit under fail_syncs to fail"
                    ));
                }
                Err(refused) => drop(refused),
            }
            drop(failing);
            sim.borrow_mut().crash();
            boot_id += 1;
        } else {
            next_nonce += 1;
            let sealer = open_reached(&sim, next_nonce, boot_id, false)?;
            let _ = sealer.seal_foreground().map_err(|e| told("seal", e))?;
            drop(sealer);
            sim.borrow_mut().processes_died();
        }

        // Post-recovery GC compaction past LEASE_NS + GRACE_NS.
        sim.borrow_mut()
            .advance(Duration::from_nanos(LEASE_NS.max(GRACE_NS)) + Duration::from_secs(60));
        next_nonce += 1;
        {
            let post_gc = open_reached(&sim, next_nonce, boot_id, durable)?;
            let _ = post_gc.compact_foreground(32).map_err(|e| told("post-recovery gc", e))?;
        }

        // Oracle Check B (freshly opened store after GC + crash/sync-fault recovery):
        // EVERY reached pointer and content record + baseline + RunIds table must be live & exact,
        // with 0 leftover leases.
        next_nonce += 1;
        let verify = open_reached(&sim, next_nonce, boot_id, durable)?;
        if verify.leases_len() != 0 {
            return Err(std::format!(
                "seed {seed}: leaked {} lease(s) after closing commit",
                verify.leases_len()
            ));
        }
        if verify.get(&base_key).map_err(|e| told("verify base", e))?.map(|l| l.bytes)
            != Some(&b"baseline-durable"[..])
        {
            return Err(std::format!(
                "seed {seed}: durable baseline missing after crash/sync-fault"
            ));
        }
        if verify.get(&ids_table).map_err(|e| told("verify ids", e))?.map(|l| l.bytes)
            != Some(&b"run-ids-bytes"[..])
        {
            return Err(std::format!("seed {seed}: RunIds table missing after post-commit GC"));
        }
        let verify_codes = HomeCodeStore::new(&verify);
        for &(id, expect_ptr) in stepped.as_slice() {
            if expect_ptr {
                let target = verify_codes
                    .pointed(ptr_key(id))
                    .map_err(|e| std::format!("fresh pointed {id}: {e}"))?
                    .ok_or_else(|| std::format!("seed {seed}: fresh store missing pointer for id {id} (hole in closing root)"))?;
                if target != content_key(id) {
                    return Err(std::format!(
                        "seed {seed}: fresh store wrong pointer target for id {id}"
                    ));
                }
            }
            let got = entry_of(&verify_codes, ptr_key(id))
                .map_err(|e| std::format!("fresh entry_of {id}: {e}"))?;
            if got != Some(big_entry(id).as_slice()) {
                return Err(std::format!(
                    "seed {seed}: fresh store missing/corrupt content for id {id}"
                ));
            }
        }
        Ok(())
    };

    for seed in 1..=24u64 {
        run_protocol_schedule(seed, ProtocolPlant::None).unwrap_or_else(|why| {
            panic!("DST invariant violated on seed {seed}: {}", why.as_str())
        });
    }

    // Planted-bug controls (Rules 23, 43): each disabled mechanism MUST be caught by the oracle.
    let caught_rearm = run_protocol_schedule(2, ProtocolPlant::SkipRearmLease);
    assert!(caught_rearm.is_err(), "control failed: oracle did not catch missing rearm_lease");

    let caught_restore = run_protocol_schedule(2, ProtocolPlant::SkipEnsurePersisted);
    assert!(
        caught_restore.is_err(),
        "control failed: oracle did not catch missing ensure_persisted (holed root)"
    );

    println!(
        "dst lease+gc protocol: 24/24 seeds passed (crashes + sync failures + concurrent GC); both planted controls caught"
    );
}

#[test]
fn untouched_home_code_store_has_no_activity_and_skips_disk_head_probe() -> TestResult<()> {
    let drv = Sim::simulated(42);
    let submitted = drv.clone_shared();
    let lent = open(drv, 1, 42, StoreSettings::default().durable)?;
    let mut codes = HomeCodeStore::new(&lent);
    assert!(!codes.has_activity(), "fresh HomeCodeStore must report no activity");

    let before = submitted.submitted();
    let restored = codes.ensure_persisted()?;
    assert_eq!(restored, 0);
    assert_eq!(
        submitted.submitted(),
        before,
        "ensure_persisted on an untouched HomeCodeStore must perform zero disk head probes"
    );

    // Control: once a code entry is put, `has_activity()` becomes true and `ensure_persisted()`
    // performs the on-disk head generation probe.
    let k = code_key(&parts(1), &builder());
    codes.put(CodeClass::Program, k, &entry(1))?;
    assert!(codes.has_activity(), "HomeCodeStore with a put must report activity");
    let before_active = submitted.submitted();
    let restored_active = codes.ensure_persisted()?;
    assert_eq!(restored_active, 0);
    assert!(
        submitted.submitted() > before_active,
        "control: active HomeCodeStore must still probe head_generation_on_disk"
    );
    Ok(())
}

#[test]
fn code_root_survives_a_concurrent_manifest_flip_without_pending_puts() -> TestResult<()> {
    let mut sim = Sim::simulated(43);
    let seed = process(sim.clone_shared(), 1)?;
    let mut seed_codes = HomeCodeStore::new(&seed);
    for n in 1u32..=4 {
        let key = code_key(&parts(n), &builder());
        let pointer = CodeKey(ContentId::of("concurrent code pointer", &n.to_le_bytes()));
        seed_codes.put(CodeClass::Program, key, &entry(n))?;
        seed_codes.point(CodeClass::Program, pointer, key)?;
        seed_codes.commit_and_pin(key)?;
    }
    drop(seed_codes);
    finish(&seed)?;
    drop(seed);

    let reader = process(sim.clone_shared(), 2)?;
    let mut codes = HomeCodeStore::new(&reader);
    for n in 1u32..=4 {
        let key = code_key(&parts(n), &builder());
        let pointer = CodeKey(ContentId::of("concurrent code pointer", &n.to_le_bytes()));
        assert_eq!(codes.pointed(pointer)?, Some(key));
        assert_eq!(codes.get(key)?, Some(entry(n).as_slice()));
    }
    assert!(!reader.needs_commit());

    let writer = process(sim.clone_shared(), 3)?;
    let other = CasKey(ContentId::of("concurrent code-store flip", b"other"));
    writer.put(&other, Namespace::LOCAL, ReservedTag::Drive.tag(), b"other")?;
    writer.commit()?;
    drop(writer);
    sim.advance(
        std::time::Duration::from_nanos(blaze_cas::plain::LEASE_NS.max(blaze_cas::plain::GRACE_NS))
            + std::time::Duration::from_secs(60),
    );
    let gc = process(sim.clone_shared(), 5)?;
    gc.compact_foreground(32)?;
    assert_ne!(reader.generation(), reader.head_generation_on_disk()?);
    let swept = process(sim.clone_shared(), 6)?;
    let missing = (1u32..=4)
        .filter(|&n| swept.get(&CasKey(code_key(&parts(n), &builder()).0)).unwrap().is_none())
        .count();
    assert!(missing >= 2, "GC must sweep multiple pinned segments, not just flip the manifest");
    drop(swept);

    codes.ensure_persisted()?;
    for n in 1u32..=4 {
        assert_eq!(
            reader.get(&CasKey(code_key(&parts(n), &builder()).0))?.map(|record| record.bytes),
            Some(entry(n).as_slice()),
            "adopted manifest must contain every pinned entry before the closing root"
        );
    }
    let reached = codes.reached();
    drop(codes);
    let index = reader.index(&reached)?;
    reader.root_through("program.concurrent", &[index], blaze_cas::plain::ROOT_LIFE_NS)?;
    reader.commit()?;
    let verify = process(sim.clone_shared(), 4)?;
    let verify_codes = HomeCodeStore::new(&verify);
    for n in 1u32..=4 {
        let key = code_key(&parts(n), &builder());
        let pointer = CodeKey(ContentId::of("concurrent code pointer", &n.to_le_bytes()));
        assert_eq!(
            verify.get(&CasKey(key.0))?.map(|record| record.bytes),
            Some(entry(n).as_slice())
        );
        assert_eq!(verify_codes.pointed(pointer)?, Some(key));
    }
    assert!(verify.has_root("program.concurrent"));
    Ok(())
}
