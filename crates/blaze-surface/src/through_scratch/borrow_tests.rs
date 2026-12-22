//! A [`ThroughScratch`] kept across walks borrows what it walks and answers as a fresh one
//! (lane S4, 2026-11-18):
//!
//! - `a_held_scratch_answers_as_a_fresh_one`: one scratch walks several worlds, forward and then
//!   backward, and every answer equals [`crate::through`]'s (a fresh scratch per lookup, the
//!   oracle); the control plants a scratch whose values are NOT cleared between walks
//!   ([`ThroughScratch::plant_stale_values`]), and the oracle must catch it.
//! - `the_scratch_walks_different_worlds`: the scratch outlives each world it walked.

use std::format;

use blaze_own::Alloc;

use crate::scratch::ScratchVec;
use blaze_sim::{Broke, Config, Tape};

use super::tests::{K1, Plant, Reader, Spec, draw, heap, item, reference};
use super::{ThroughScratch, through_in};
use crate::kind::{BindingState, Def, Visibility};
use crate::module_scope::GlobEdge;
use crate::through::{Passed, through};

/// The scratch as the test holds it: cleared per walk (the code as it is), or the plant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Held {
    Cleared,
    StaleValues,
}

/// One case: two to four worlds, each walked through one held scratch, forward then backward,
/// each answer against a fresh scratch's (and the reference walk's, so the oracle is itself
/// checked).
fn held_agrees(tape: &Tape, held: Held) -> Result<(), Broke> {
    { let alloc = heap();
        check_held(tape, held, alloc)
    }
}

fn check_held(tape: &Tape, held: Held, alloc: Alloc<'static>) -> Result<(), Broke> {
    let count = 2 + tape.index(3, "worlds");
    let mut worlds: ScratchVec<'static, ScratchVec<'static, Spec>> = ScratchVec::new_in(alloc);
    for _ in 0..count {
        worlds.push(draw(tape));
    }
    let root = Def::module(item(0));
    let mut scratch = ThroughScratch::new_in(heap());
    if held == Held::StaleValues {
        scratch.plant_stale_values();
    }
    for pass in 0..2 {
        for k in 0..count {
            let at = if pass == 0 { k } else { count - 1 - k };
            let graph = worlds[at].as_slice();
            let fresh = through(&mut Reader::new(graph), root, heap());
            let old = reference(&mut Reader::new(graph), root, heap(), Plant::None);
            if fresh != old {
                return Err(Broke::Harness(format!("the fresh scratch differs from the reference walk: world {at}: {fresh:?} against {old:?}")));
            }
            let got = through_in(&mut Reader::new(graph), root, &mut scratch);
            if got != fresh {
                return Err(Broke::Oracle(format!(
                    "the held scratch differs from a fresh one: world {at} of {count}, pass {pass}: {got:?} against {fresh:?}"
                )));
            }
        }
    }
    Ok(())
}

/// Every answer through a held scratch equals a fresh scratch's, in both orders of walking; the
/// oracle catches a held scratch whose values are not cleared between walks. Expected:
/// `test through_scratch::borrow_tests::a_held_scratch_answers_as_a_fresh_one ... ok`, the
/// control's observe block naming `StaleValues` caught.
#[test]
fn a_held_scratch_answers_as_a_fresh_one() {
    blaze_sim::control(Config::cases(300), Held::Cleared, Held::StaleValues, "differs from a fresh one", held_agrees);
}

/// Nine glob nodes, node `i` globbing nodes `i + 1` and `i + 2` (mod 9), node 8 also the value
/// node 9; every edge written `repeat` times (the same source again: the same reached set), every
/// chain `chain` modules long (the node, then modules no visibility names).
fn ring(chain: u32, repeat: u32) -> ScratchVec<'static, Spec> {
    { let alloc = heap();
        ring_graph(chain, repeat, alloc)
    }
}

const NODES: u32 = 9;

fn ring_graph(chain: u32, repeat: u32, alloc: Alloc<'static>) -> ScratchVec<'static, Spec> {
    let mut graph: ScratchVec<'static, Spec> = ScratchVec::new_in(alloc);
    for i in 0..NODES {
        let mut edges: ScratchVec<'static, GlobEdge> = ScratchVec::new_in(alloc);
        let mut targets: ScratchVec<'static, u32> = ScratchVec::new_in(alloc);
        targets.push((i + 1) % NODES);
        targets.push((i + 2) % NODES);
        if i == NODES - 1 {
            targets.push(NODES);
        }
        for _ in 0..repeat {
            for &to in targets.iter() {
                edges.push(GlobEdge { source: Def::module(item(to)), vis: Visibility::Public, expansion: 0 });
            }
        }
        let mut modules: ScratchVec<'static, blaze_id::ItemKey> = ScratchVec::new_in(alloc);
        modules.push(item(i));
        for j in 1..chain {
            modules.push(item(500_000 + j));
        }
        graph.push(Spec::Edges { edges, krate: K1, chain: modules });
    }
    graph.push(Spec::Value(Some(found())));
    graph
}

fn found() -> Passed {
    Passed { def: Def::module(item(300_000)), vis: Visibility::Public, state: BindingState::Determined }
}

/// What one cold walk of `graph` leaves held in a fresh scratch over a counting allocator: the
#[test]
fn the_scratch_walks_different_worlds() {
    let mut scratch = ThroughScratch::new_in(heap());
    let root = Def::module(item(0));
    {
        let world = ring(64, 4);
        assert_eq!(through_in(&mut Reader::new(&world), root, &mut scratch), Ok(Some(found())));
    }
    for (chain, repeat) in [(1, 1), (64, 1), (1, 4)] {
        let world = ring(chain, repeat);
        assert_eq!(through_in(&mut Reader::new(&world), root, &mut scratch), Ok(Some(found())), "ring ({chain}, {repeat})");
    }
}
