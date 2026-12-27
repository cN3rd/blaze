//! A phase's memory ends with the phase (engine_phase_mem.rs): each phase's arena is made before
//! its tasks and dropped once its records are committed, on a stop and a panic too; the profile
//! says, a line a stage, the arena's most, what its drop gave back and what the heap kept past
//! the phase.
//!
//! The rule that nothing made over a phase's handle outlives the phase is a compile error, not a
//! test: `PhaseMem::shared` borrows the arena and `PhaseMem::end` moves it, so
//!
//! ```text
//! let mem = request.phase(Stage::Names)?;
//! let mut kept = blaze_own::Vec::new_in(mem.alloc());
//! kept.push(1u8);
//! let row = mem.end();   // E0505: cannot move out of `mem` because it is borrowed
//! kept.len();            //        ...borrow later used here
//! ```
//!
//! is refused. The crate is a binary with `doctest = false`, so no `compile_fail` doctest holds it.
//!
//! The heap's growth is the process's (blaze-mem's counted global heap): another test running
//! at the same time adds to it. Run these alone: `-p blaze-cli --bin blaze -- engine_phase_mem
//! --test-threads=1`.

use core::fmt::Write as _;

use super::engine_check_tests::{TestWorld, engine_from, profile, write_world as write};
use blaze_own::FixedString;

use crate::engine_phase_mem::{PhaseLedger, RequestMem, last_request};
use blaze_engine::Stage;

const MB: u64 = 1 << 20;

/// The number after `label` in `line`.
fn number_after(line: &str, label: &str) -> i64 {
    let Some((_, rest)) = line.split_once(label) else { panic!("`{label}` in `{line}`") };
    let digits: &str = rest.trim_start().split(|c: char| c != '-' && !c.is_ascii_digit()).next().unwrap_or("");
    digits.parse::<i64>().unwrap_or_else(|_| panic!("a number after `{label}` in `{line}`"))
}

/// (a) One arena: what it committed is its most and its drop gives it back; nothing live at its
/// end; dropped without `end` (a stop's return) or by an unwind (a panic), it is counted dropped
/// all the same.
#[test]
fn a_phase_arena_is_made_and_dropped() {
    let request = RequestMem::new().expect("the request's arena");
    let mem = request.phase(Stage::Names).expect("a phase's arena");
    let mut scratch = blaze_own::Vec::new_in(mem.alloc());
    scratch.try_reserve(1 << 20).expect("a megabyte of the arena");
    scratch.resize(1 << 20, 7u8);
    drop(scratch);
    let row = mem.end();
    assert_eq!(row.stage, Stage::Names);
    assert!(row.arena_most >= MB, "the arena committed its megabyte: {row:?}");
    assert_eq!(row.returned, row.arena_most, "its drop gave back all it committed: {row:?}");
    assert_eq!(row.live_at_end, 0, "nothing live at its end: {row:?}");
    let counts = request.counts();
    assert_eq!((counts.made, counts.dropped), (1, 1), "one made, one dropped");
    assert!(counts.returned >= MB, "the drop's bytes counted: {counts:?}");
    // A stop: the arena dropped by a return, never ended.
    {
        let _stopped = request.phase(Stage::Bodies).expect("a phase's arena");
    }

    assert_eq!((request.counts().made, request.counts().dropped), (2, 2), "dropped by the stop's return");
    // A panic in the phase: the unwind drops it (rule 20).
    let unwound = std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| {
        let mem = request.phase(Stage::Heads).expect("a phase's arena");
        let mut held = blaze_own::Vec::new_in(mem.alloc());
        held.push(1u8);
        panic!("a planted panic in a phase");
    }));
    assert!(unwound.is_err(), "the planted panic unwound");
    assert_eq!((request.counts().made, request.counts().dropped), (3, 3), "dropped by the unwind");
    // The ledger sums a stage's phases: the most of any one, the sums of the rest.
    let mut ledger = PhaseLedger::new();
    let first = ledger.add(row);
    assert_eq!((first.phases, first.arena_most, first.returned), (1, row.arena_most, row.returned));
    let second = ledger.add(row);
    assert_eq!((second.phases, second.arena_most, second.returned), (2, row.arena_most, 2 * row.returned));
}

#[test]
fn a_stop_drops_the_phase_arena() {
    use crate::engine_status::{Asking, Plant};
    use blaze_core::run_signals::By;

    let io = TestWorld::new();
    write(&io, "Cargo.toml", "[package]\nname = \"stopped_phase\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    write(&io, "src/lib.rs", "pub fn a() -> u8 { 1 }\npub fn b() -> u8 { a() }\npub fn c() -> u8 { b() }\n");
    let mut options = super::engine_check_tests::opts(&io, 2, false);
    options.status = Asking { requests: None, every: None, plant: Plant::StopAfter { stage: Stage::Bodies, done: 1, by: By::Terminate } };
    let mut phases = super::engine_check_tests::boxed(crate::phases::Phases::new);
    let mut shown = crate::print::Shown::new(blaze_report::frame::Caps::LINES, crate::View::Person, "/ws", options.frame);
    let (mut out, mut err) = (std::vec::Vec::new(), std::vec::Vec::new());
    let result = crate::engine_check::check(io.root(), options, &mut shown, &mut phases, &mut out, &mut err);
    assert!(matches!(result, Err(crate::CliError::EngineCheck(crate::engine_check::EngineCheckError::Stopped { stage: Some(Stage::Bodies), .. }))), "{result:?}");
    let counts = last_request().expect("the request dropped its arena after stopping");
    assert!(counts.made >= 1, "{counts:?}");
    assert_eq!(counts.dropped, counts.made, "the stopped phase's arena dropped");
}

/// (b) A check: each phase run had its arena made and dropped (as many as the phases the engine
/// ran), the stages' phases sum to them, and the request's drop saw the same; the profile has
/// one memory line a stage that ran a phase, each with its three numbers.
#[test]
fn every_phase_of_a_check_makes_and_drops_its_arena_and_says_so() {
    let io = TestWorld::new();
    write(&io, "Cargo.toml", "[package]\nname = \"phase_mem\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
    write(&io, "src/lib.rs", "pub fn one() -> u8 { 1 }\npub fn two() -> u8 { one() }\npub fn three() -> u8 { two() }\n");
    let (_, checked) = engine_from(&io, 2, true);
    let ran = u32::try_from(checked.phases.len()).expect("a count");
    let ledger = checked.phase_mem;
    assert!(ran >= 4, "the check ran its phases: {ran}");
    assert_eq!((ledger.counts.made, ledger.counts.dropped), (ran, ran), "one arena a phase, each dropped: {ledger:?}");
    let summed: u32 = ledger.stages.iter().map(|stage| stage.phases).sum();
    assert_eq!(summed, ran, "every phase counted under its stage: {ledger:?}");
    let last = last_request().expect("the request's drop said what its phases did");
    assert_eq!((last.made, last.dropped), (ran, ran), "the request's drop saw every arena dropped");
    for stage in Stage::ALL {
        assert_eq!(ledger.stages[stage.index()].live_at_end, 0, "{stage:?}: nothing live at a phase's end");
    }
    let text = profile(&io);
    {
        for stage in Stage::ALL {
            let at = ledger.stages[stage.index()];
            let mut head = FixedString::<48>::new();
            write!(head, "memory ({stage:?}): arena most ").expect("a short head");
            let line = text.lines().find(|line| line.starts_with(head.as_str()));
            if at.phases == 0 {
                assert!(line.is_none(), "{stage:?} ran no phase and has no line:\n{text}");
                continue;
            }
            let Some(line) = line else { panic!("a phase memory line for {stage:?}:\n{text}") };
            let bytes = line.split_once("in bytes:").expect("the bytes part").1;
            let most = number_after(bytes, "arena most");
            let returned = number_after(bytes, "returned");
            let kept = number_after(bytes, "kept past the phase on the heap");
            let ledger_says = (i64::try_from(at.arena_most).expect("bytes"), i64::try_from(at.returned).expect("bytes"), at.kept_on_heap);
            assert_eq!((most, returned, kept), ledger_says, "{stage:?}: the line says the ledger's three numbers: {line}");
            assert!(line.contains("(floor 0)"), "the floor is said: {line}");
        }
        let Some(arenas) = text.lines().find(|line| line.starts_with("phase arenas: ")) else { panic!("the profile counts the arenas:\n{text}") };
        assert_eq!(number_after(arenas, "phase arenas:"), i64::from(ran), "made: {arenas}");
        assert_eq!(number_after(arenas, "made,"), i64::from(ran), "dropped: {arenas}");
    }
}
