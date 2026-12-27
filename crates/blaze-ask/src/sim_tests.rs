//! THE SIMULATION (rule 64, D161 step 1): bodies whose facts are met late, made by whichever
//! body's asker claims them first, in an order the tape draws. A world is up to eight facts,
//! each needing some later ones (and, when drawn, one planted cycle of one to three facts that
//! nothing else lies on); up to three bodies each name some facts in their text (the gate set)
//! and meet others after entry. Each pick runs one body's asker for one to three maker steps,
//! so claims are held across yields and other bodies find them running and park.
//!
//! The oracle, after every body is done:
//! - each fact is made at most once ("made twice");
//! - each body is entered exactly once ("entered more than once");
//! - no body and no maker is handed a fact before it is published: the value handed equals the
//!   published one, read by an observer's claim ("before it was published");
//! - a planted cycle some body reaches is reported, and every report names exactly its facts
//!   ("a cycle named"); with none, nothing fails.
//!
use core::cell::RefCell;
use core::fmt;

use alloc::vec::Vec;
use arrayvec::ArrayVec;
use blaze_core::claim_table::{Claimed, TaskId};
use blaze_ids::ContentId;
use blaze_sim::{Broke, Config, Tape};

use crate::ask::{ASK_REFUSED, AskError, Asked, Asker, AskerOpts, Board, Given, Maker, Step};
use crate::gate::GateSet;
use crate::need::{Fact, Need, Subject};

/// Format directly into the failure's owned diagnostic.
fn oracle(args: fmt::Arguments<'_>) -> Broke {
    let mut text = Default::default();
    fmt::write(&mut text, args).expect("format oracle diagnostic");
    Broke::Oracle(text)
}

const MOST_FACTS: usize = 8;

fn need(f: usize) -> Need {
    Need::whole(
        Fact::Head,
        Subject(ContentId([u8::try_from(f).expect("at most eight facts") + 1; 32])),
    )
}

fn fact_of(n: &Need) -> usize {
    usize::from(n.subject.0.0[0]) - 1
}

fn value(f: usize) -> u32 {
    100 + u32::try_from(f).expect("at most eight facts")
}

// The tape bounds each adjacency list to three entries and the world to three bodies.
#[derive(Default)]
struct World {
    deps: ArrayVec<ArrayVec<usize, 3>, MOST_FACTS>,
    early: ArrayVec<ArrayVec<usize, 2>, 3>,
    late: ArrayVec<ArrayVec<usize, 3>, 3>,
    /// The planted cycle's facts, ascending; empty when none.
    cycle: ArrayVec<usize, 3>,
}

fn world(tape: &Tape, cycle: bool) -> World {
    let n = tape.int_in(2usize..=MOST_FACTS, "facts");
    let len = if cycle { tape.int_in(1usize..=n.min(3), "cycle length") } else { 0 };
    let mut pool: [usize; MOST_FACTS] = core::array::from_fn(|i| i);
    tape.shuffle(&mut pool[..n], "cycle facts");
    let mut w = World::default();
    for &fact in &pool[..len] {
        w.cycle.try_push(fact).expect("at most three cycle facts");
    }
    w.cycle.sort_unstable();
    for i in 0..n {
        w.deps.try_push(ArrayVec::new()).expect("bounded fact count");
        if w.cycle.contains(&i) {
            continue;
        }
        let d = &mut w.deps[i];
        for j in i + 1..n {
            if d.len() < 3 && tape.coin("needs") {
                d.try_push(j).expect("at most three needs");
            }
        }
    }
    for k in 0..len {
        w.deps[w.cycle[k]].try_push(w.cycle[(k + 1) % len]).expect("single cycle edge");
    }
    let bodies = tape.int_in(1usize..=3, "bodies");
    for _ in 0..bodies {
        let mut e = ArrayVec::new();
        for _ in 0..tape.int_in(0usize..=2, "gate facts") {
            e.try_push(tape.index(n, "gate fact")).expect("at most two gate facts");
        }
        let mut l = ArrayVec::new();
        for _ in 0..tape.int_in(0usize..=3, "late facts") {
            l.try_push(tape.index(n, "late fact")).expect("at most three late facts");
        }
        w.early.try_push(e).expect("at most three bodies");
        w.late.try_push(l).expect("at most three bodies");
    }
    w
}

/// Whether some body's facts lead to the planted cycle.
fn reaches_cycle(w: &World) -> bool {
    let mut seen = [false; MOST_FACTS];
    let mut work = Vec::new();
    work.extend(w.early.iter().flatten().chain(w.late.iter().flatten()).copied());
    while let Some(f) = work.pop() {
        if seen[f] {
            continue;
        }
        seen[f] = true;
        work.extend_from_slice(w.deps[f].as_slice());
    }
    w.cycle.iter().any(|&c| seen[c])
}

struct SimMaker<'w> {
    world: &'w World,
    starts: &'w RefCell<[u32; MOST_FACTS]>,
    broke: &'w RefCell<Option<Broke>>,
}

struct SimFrame {
    fact: usize,
    next: usize,
    failed: bool,
}

impl Maker for SimMaker<'_> {
    type Frame = SimFrame;

    fn start(&mut self, need: Need) -> SimFrame {
        let fact = fact_of(&need);
        self.starts.borrow_mut()[fact] += 1;
        SimFrame { fact, next: 0, failed: false }
    }

    fn step(&mut self, _need: Need, frame: &mut SimFrame, given: Option<Given>) -> Step {
        let deps = &self.world.deps[frame.fact];
        if let Some(g) = given {
            let dep = deps[frame.next - 1];
            match g {
                Given::Made(v) if v == value(dep) => {}
                Given::Made(v) => {
                    let mut broke = self.broke.borrow_mut();
                    if broke.is_none() {
                        *broke = Some(oracle(format_args!(
                            "fact {}'s maker was handed {v} for fact {dep} before it was published",
                            frame.fact
                        )));
                    }
                }
                Given::Failed(_) => frame.failed = true,
            }
        }
        if frame.next < deps.len() {
            frame.next += 1;
            return Step::Needs(need(deps[frame.next - 1]));
        }
        if frame.failed { Step::Failed(1) } else { Step::Made(value(frame.fact)) }
    }
}

/// The published word of `n`'s slot, read by the observer (`None`: not published).
fn published(board: &Board, observer: TaskId, n: &Need) -> Option<u32> {
    match board.table().claim(n.key().claim_key(), observer) {
        Ok(Claimed::Done { value, .. }) => Some(value),
        Ok(Claimed::Mine(claim)) => {
            claim.publish(Given::Failed(ASK_REFUSED).word()).for_each(|_| {});
            None
        }
        // Each variant named: a `_` here read a refused claim as "not published" (and, to the
        // linearity check, could hold the `Mine` claim the arm above took).
        Ok(Claimed::Running { .. } | Claimed::Abandoned { .. }) => None,
        Err(why) => panic!("the observer's claim of {n:?} was refused: {why}"),
    }
}

struct Body<'t> {
    asker: Asker<'t, SimFrame>,
    /// The need asked and not yet answered, and whether it was met after entry.
    pending: Option<(usize, bool)>,
    gate_i: usize,
    late_i: usize,
    in_body: bool,
    entered: u32,
    parked: bool,
    done: bool,
}

fn case(tape: &Tape) -> Result<(), Broke> {
    let w = world(tape, tape.coin("plant a cycle"));
    let bodies = w.early.len();
    let board =
        Board::new(64, u32::try_from(bodies).expect("at most three bodies") + 1).map_err(|e| {
            let mut text = Default::default();
            fmt::write(&mut text, format_args!("{e}")).expect("format board error");
            Broke::Harness(text)
        })?;
    let observer = TaskId(u32::try_from(bodies).expect("at most three bodies"));
    let mut bs = Vec::with_capacity(bodies);
    for b in 0..bodies {
        bs.push(Body {
            asker: Asker::new(AskerOpts {
                board: &board,
                me: TaskId(u32::try_from(b).expect("at most three bodies")),
                ..
            }),
            pending: None,
            gate_i: 0,
            late_i: 0,
            in_body: false,
            entered: 0,
            parked: false,
            done: false,
        });
    }
    let starts = RefCell::new([0u32; MOST_FACTS]);
    let broke = RefCell::new(None);
    let mut cycles = Vec::<Vec<usize>>::new();
    let mut runnable = Vec::with_capacity(bodies);
    let mut woken = Vec::new();
    let mut failures = 0u32;
    let mut finished = false;
    for _ in 0..4000 {
        runnable.clear();
        runnable.extend((0..bodies).filter(|&b| !bs[b].done && !bs[b].parked));
        if runnable.is_empty() {
            if bs.iter().any(|b| b.parked) {
                return Err(Broke::oracle("a body stays parked with nothing running: a hang"));
            }
            finished = true;
            break;
        }
        let b = runnable[tape.index(runnable.len(), "who runs")];
        let fuel = tape.int_in(1u32..=3, "fuel");
        woken.clear();
        let mut maker = SimMaker { world: &w, starts: &starts, broke: &broke };
        let body = &mut bs[b];
        let out = match body.pending {
            Some(_) => body.asker.resume(&mut maker, fuel, &mut |t| woken.push(t)),
            None => {
                let (f, late) = if body.gate_i < w.early[b].len() {
                    (w.early[b][body.gate_i], false)
                } else if !body.in_body {
                    let gate = GateSet::of(w.early[b].iter().map(|&f| need(f)));
                    if let Err(u) = gate.settle(|n| published(&board, observer, n).is_some()) {
                        return Err(oracle(format_args!(
                            "body {b} was entered with {} unsettled",
                            u.need
                        )));
                    }
                    body.in_body = true;
                    body.entered += 1;
                    continue;
                } else if body.late_i < w.late[b].len() {
                    (w.late[b][body.late_i], true)
                } else {
                    body.done = true;
                    continue;
                };
                body.pending = Some((f, late));
                body.asker.ask(&mut maker, need(f), fuel, &mut |t| woken.push(t))
            }
        };
        let Some((f, late)) = body.pending else {
            return Err(Broke::Harness("no need pending".into()));
        };
        let answered = match out {
            Ok(Asked::Ready(g)) => {
                if published(&board, observer, &need(f)) != Some(g.word()) {
                    return Err(oracle(format_args!(
                        "body {b} was handed {g:?} for fact {f} before it was published"
                    )));
                }
                match g {
                    Given::Made(v) if v != value(f) => {
                        return Err(oracle(format_args!(
                            "body {b} was handed {v} for fact {f} before it was published"
                        )));
                    }
                    Given::Made(_) => {}
                    Given::Failed(_) => failures += 1,
                }
                true
            }
            Ok(Asked::Parked { .. }) => {
                body.parked = true;
                false
            }
            Ok(Asked::Yielded) => false,
            Err(AskError::Cycle { needs }) => {
                cycles.reserve(1);
                let mut got = Vec::with_capacity(needs.len());
                got.extend(needs.iter().map(fact_of));
                got.sort_unstable();
                cycles.push(got);
                failures += 1;
                true
            }
            Err(e) => return Err(oracle(format_args!("body {b}'s ask of fact {f} stopped: {e}"))),
        };
        if answered {
            body.pending = None;
            if late {
                body.late_i += 1;
            } else {
                body.gate_i += 1;
            }
        }
        for t in woken.iter() {
            if let Some(o) = bs.get_mut(usize::try_from(t.0).expect("task index fits usize")) {
                o.parked = false;
            }
        }
    }
    if !finished {
        return Err(Broke::Harness("the bodies did not finish in 4000 picks".into()));
    }
    if let Some(why) = broke.borrow_mut().take() {
        return Err(why);
    }
    for (f, &n) in starts.borrow().iter().enumerate() {
        if n > 1 {
            return Err(oracle(format_args!("fact {f} was made {n} times: made twice")));
        }
    }
    for (b, body) in bs.iter().enumerate() {
        if body.entered != 1 {
            return Err(oracle(format_args!(
                "body {b} was entered {} times: entered more than once",
                body.entered
            )));
        }
    }
    for got in cycles.iter() {
        if got.as_slice() != w.cycle.as_slice() {
            return Err(oracle(format_args!(
                "a cycle named {got:?}; the planted one is {:?}",
                w.cycle
            )));
        }
    }
    if reaches_cycle(&w) {
        if cycles.is_empty() {
            return Err(oracle(format_args!(
                "the planted cycle {:?} was reached and not reported",
                w.cycle
            )));
        }
    } else if failures > 0 || !cycles.is_empty() {
        return Err(oracle(format_args!("{failures} asks failed with no cycle reached")));
    }
    let made: u32 = starts.borrow().iter().sum();
    tape.note(format_args!(
        "{bodies} bodies, {} facts, {made} made, cycle {:?}",
        w.deps.len(),
        w.cycle
    ));
    Ok(())
}

/// The invariant: late needs are made once under any interleaving of askers, no running fact is read without waiting, every cycle is named, and no parked body restarts from the top.
#[test]
fn late_needs_are_made_once_and_nothing_starts_over() {
    blaze_sim::check(Config::cases(600), case);
}

/// A chain deeper than the stack's bound is refused naming the need past it, and every claim the
/// asker held is ended (an observer reads each as refused, none left running). Its control: the
/// same chain under a bound it fits is made.
fn chain_of_four(most: usize) -> (Result<Asked, AskError>, [Option<u32>; 4]) {
    let mut w = World::default();
    for f in 0..4 {
        let mut deps = ArrayVec::new();
        if f < 3 {
            deps.try_push(f + 1).expect("single successor");
        }
        w.deps.try_push(deps).expect("four facts");
    }
    let board = Board::new(16, 2).expect("a board of 16 slots");
    let starts = RefCell::new([0u32; MOST_FACTS]);
    let broke = RefCell::new(None);
    let mut maker = SimMaker { world: &w, starts: &starts, broke: &broke };
    let mut asker: Asker<'_, SimFrame> =
        Asker::new(AskerOpts { board: &board, me: TaskId(0), most, .. });
    let out = asker.ask(&mut maker, need(0), 100, &mut |_| {});
    let words = core::array::from_fn(|f| published(&board, TaskId(1), &need(f)));
    (out, words)
}

#[test]
fn a_chain_past_the_bound_is_refused_and_ends_its_claims() {
    let (out, words) = chain_of_four(2);
    let error = out.expect_err("a chain of four under a bound of two");
    let mut why = alloc::string::String::new();
    fmt::write(&mut why, format_args!("{error}")).expect("format bound error");
    assert!(why.contains("2 deep"), "{why}");
    let refused = Given::Failed(ASK_REFUSED).word();
    assert_eq!(
        words,
        [Some(refused), Some(refused), Some(refused), None],
        "every claim held ended refused; fact 3 never claimed"
    );
}

#[test]
fn the_same_chain_under_a_bound_it_fits_is_made() {
    let (out, words) = chain_of_four(8);
    assert_eq!(out.expect("chain fits"), Asked::Ready(Given::Made(value(0))));
    let expected: [Option<u32>; 4] = core::array::from_fn(|f| Some(value(f)));
    assert_eq!(words, expected);
}

#[test]
fn early_resume_keeps_one_waiter_link() {
    let board = Board::new(4, 2).expect("two tasks");
    let mut w = World::default();
    w.deps.try_push(ArrayVec::new()).expect("one fact");
    let starts = RefCell::new([0u32; MOST_FACTS]);
    let broke = RefCell::new(None);
    let mut maker = SimMaker { world: &w, starts: &starts, broke: &broke };
    let mut owner = Asker::new(AskerOpts { board: &board, me: TaskId(0), .. });
    let mut reader = Asker::new(AskerOpts { board: &board, me: TaskId(1), .. });
    let parked = Asked::Parked { on: need(0) };
    assert_eq!(owner.ask(&mut maker, need(0), 0, &mut |_| {}).expect("claim"), Asked::Yielded);
    assert_eq!(reader.ask(&mut maker, need(0), 1, &mut |_| {}).expect("wait"), parked);
    assert_eq!(reader.resume(&mut maker, 1, &mut |_| {}).expect("still waiting"), parked);
    assert_eq!(reader.counts().parked, 1);
    let mut woken = None;
    let ready = Asked::Ready(Given::Made(value(0)));
    let answer = owner.resume(&mut maker, 1, &mut |t| assert_eq!(woken.replace(t), None));
    assert_eq!(answer.expect("publish"), ready);
    assert_eq!(woken, Some(TaskId(1)));
    assert_eq!(reader.resume(&mut maker, 1, &mut |_| {}).expect("read"), ready);
}

#[test]
fn each_cycle_need_is_needed_by_its_successor() {
    let board = Board::new(8, 3).expect("three tasks");
    let mut w = World::default();
    for next in [1, 2, 0] {
        let mut deps = ArrayVec::new();
        deps.try_push(next).expect("one edge");
        w.deps.try_push(deps).expect("three facts");
    }
    let starts = RefCell::new([0u32; MOST_FACTS]);
    let broke = RefCell::new(None);
    let mut maker = SimMaker { world: &w, starts: &starts, broke: &broke };
    let mut a = Asker::new(AskerOpts { board: &board, me: TaskId(0), .. });
    let mut b = Asker::new(AskerOpts { board: &board, me: TaskId(1), .. });
    let mut c = Asker::new(AskerOpts { board: &board, me: TaskId(2), .. });
    assert_eq!(a.ask(&mut maker, need(0), 0, &mut |_| {}).expect("claim a"), Asked::Yielded);
    assert_eq!(
        c.ask(&mut maker, need(2), 1, &mut |_| {}).expect("wait on a"),
        Asked::Parked { on: need(0) }
    );
    assert_eq!(
        b.ask(&mut maker, need(1), 1, &mut |_| {}).expect("wait on c"),
        Asked::Parked { on: need(2) }
    );
    let err =
        a.resume(&mut maker, 1, &mut |t| assert_eq!(t, TaskId(2))).expect_err("a closes the cycle");
    let AskError::Cycle { needs } = err else { panic!("expected a cycle") };
    assert_eq!(needs.as_slice(), &[need(0), need(2), need(1)]);
    let failed = Asked::Ready(Given::Failed(1));
    assert_eq!(c.resume(&mut maker, 1, &mut |t| assert_eq!(t, TaskId(1))).expect("fail c"), failed);
    assert_eq!(b.resume(&mut maker, 1, &mut |_| {}).expect("fail b"), failed);
}
