//! Arena placement, in-place extension of the newest block, and capability strings.
//! The placement tests count unexpected deallocations and resizes. String tests
//! compare with std, including multibyte truncation and refusal.

use crate::cap::VecCompat;
use crate::cap::StringCompat;
use core::alloc::{Allocator, Layout};
use std::{
    format,
    panic::{AssertUnwindSafe, catch_unwind},
    string::String as StdString,
    vec::Vec as StdVec,
};

use blaze_sim::{Broke, Tape};

use super::{cases, same};
use crate::{
    AllocFailure, Arena, Erased, ExtendTop, Inline, cap,
    plant::{self, Plant},
    testing::{self, CountingBump, TestArena, TestArenaOpts},
};

const ROOM: usize = 256;

/// Runs `case` over an arena of an `Inline` buffer whose frees, grows and shrinks are counted,
/// then requires that none was made.
fn in_arena(case: impl for<'a> FnOnce(Arena<'a>) -> Result<(), Broke>) -> Result<(), Broke> {
    let inline = Inline::<ROOM>::new();
    let counted = Erased::new(CountingBump::new(&inline));
    case(Arena::of_frame(&counted))?;
    let bump = counted.inner();
    let (frees, grows, shrinks) = (bump.frees(), bump.grows(), bump.shrinks());
    if frees + grows + shrinks > 0 {
        return Err(Broke::Oracle(format!(
            "an arena container called the arena back: {frees} deallocate, {grows} grow, {shrinks} shrink"
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// The handle and placement operations.

#[test]
fn put_moves_and_copies_into_the_arena() -> Result<(), Broke> {
    in_arena(|arena| {
        let one = arena.put(41u64);
        *one += 1;
        let slice = arena.put_slice(&[1u32, 2, 3]);
        slice[0] = 9;
        let text = arena.put_str("héllo");
        let unit = arena.put(());
        let empty = arena.put_slice::<u64>(&[]);
        same("put", [*one].into_iter(), [42].into_iter())?;
        same("put_slice", slice.iter().copied(), [9, 2, 3].into_iter())?;
        same("put_str", text.chars(), "héllo".chars())?;
        let () = *unit;
        same("put of an empty slice", [empty.len()].into_iter(), [0].into_iter())
    })
}

/// A value that is `Clone` but not `Copy`, with no drop to lose.
#[derive(Clone, Debug, PartialEq)]
struct Plain(u64);

#[test]
fn put_clones_and_collects_into_the_arena() -> Result<(), Broke> {
    in_arena(|arena| {
        let cloned = arena.put_slice_clone(&[Plain(1), Plain(2)]);
        cloned[0].0 = 9;
        // An array's iterator: `put_iter` needs an exact length, which `Range<u64>` does not
        // promise (std implements `ExactSizeIterator` for ranges of at most 32-bit integers).
        let collected = arena.put_iter([0, 1, 2].into_iter().map(Plain));
        let none = arena.put_iter(core::iter::empty::<Plain>());
        let units = arena.put_iter([(), (), ()]);
        same("put_slice_clone", cloned.iter().cloned(), [Plain(9), Plain(2)].into_iter())?;
        same("put_iter", collected.iter().cloned(), (0..3).map(Plain))?;
        same("put_iter of none and of units", [none.len(), units.len()].into_iter(), [0, 3].into_iter())
    })
}

#[test]
fn put_refuses_whole_when_the_arena_is_full() {
    let inline = Inline::<16>::new();
    let erased = Erased::new(&inline);
    let arena = Arena::of_frame(&erased);
    let first = arena.put([1u64, 2]);
    let refused = arena.try_put(5u64).expect_err("the buffer is full");
    assert_eq!(refused.value, 5, "the value comes back");
    assert!(matches!(refused.why, AllocFailure::Refused { .. }));
    assert!(matches!(arena.try_put_slice(&[1u8]), Err(AllocFailure::Refused { .. })));
    assert!(matches!(arena.try_put_str("x"), Err(AllocFailure::Refused { .. })));
    assert!(matches!(arena.try_put_slice_clone(&[Plain(1)]), Err(AllocFailure::Refused { .. })));
    assert!(matches!(arena.try_put_iter([1u64]), Err(AllocFailure::Refused { .. })));
    assert_eq!(*first, [1, 2], "refusal leaves existing storage intact");
}

/// Only the newest block of the matching arena may grow in place.
fn two_arenas_case(tape: &Tape) -> Result<(), Broke> {
    let first = Inline::<256>::new();
    let second = Inline::<256>::new();
    let owner = Erased::new(CountingBump::new(&first));
    let other = Erased::new(CountingBump::new(&second));
    let arena = Arena::of_frame(&owner).alloc();
    let foreign = Arena::of_frame(&other).alloc();
    let old = Layout::new::<u64>();
    let new = Layout::array::<u64>(2 + tape.index(16, "words"))
        .map_err(|_| Broke::Harness("invalid block layout".into()))?;
    let older = arena.allocate(old).map_err(|_| Broke::Harness("first block refused".into()))?;
    let top = arena.allocate(old).map_err(|_| Broke::Harness("second block refused".into()))?;
    let used = first.used();
    // SAFETY: both nonempty blocks are exclusively owned, with unchanged alignment
    // and increasing size. ExtendTop permits querying a different live arena.
    unsafe {
        if !matches!(foreign.extend_top(top.cast(), old, new), Ok(None)) {
            return Err(Broke::Oracle("foreign arena did not decline the block".into()));
        }
        if !matches!(arena.extend_top(older.cast(), old, new), Ok(None)) {
            return Err(Broke::Oracle("extended an older block".into()));
        }
        let Ok(Some(grown)) = arena.extend_top(top.cast(), old, new) else {
            return Err(Broke::Oracle("newest block did not grow".into()));
        };
        if grown.cast::<u8>() != top.cast::<u8>() || grown.len() != new.size() {
            return Err(Broke::Oracle("wrong address or size after growth".into()));
        }
    }
    if first.used() != used + (new.size() - old.size()) || owner.inner().extends() != 1 || other.inner().extends() != 0 {
        return Err(Broke::Oracle("extension charged the wrong amount or arena".into()));
    }
    Ok(())
}

#[test]
fn only_the_newest_block_grows_in_place() {
    blaze_sim::check(cases(32), two_arenas_case);
}

#[test]
#[cfg_attr(miri, ignore = "the planted bug grants overlapping blocks")]
fn the_oracle_catches_an_extension_without_the_top_check() {
    let run = |tape: &Tape, p: Plant| plant::with(p, || two_arenas_case(tape));
    blaze_sim::control(cases(32), Plant::Clean, Plant::ExtendIgnoresTop, "extended an older block", run);
}

// ---------------------------------------------------------------------------------------------
// Capability strings.

#[test]
fn arena_string_matches_std() {
    const PIECES: [&str; 6] = ["", "a", "é", "日本", "🦀", "xyz"];
    blaze_sim::check(cases(300), |tape: &Tape| -> Result<(), Broke> {
        testing::with_arena(|arena| {
            { let alloc = arena.alloc();
                let mut ours = cap::String::new();
                let mut model = StdString::new();
                for _ in 0..tape.index(40, "steps") {
                    let piece = PIECES[tape.index(PIECES.len(), "piece")];
                    if tape.coin("append") {
                        ours.push_str(piece);
                        model.push_str(piece);
                    } else if tape.coin("character") {
                        let ch = piece.chars().next().unwrap_or('z');
                        ours.push(ch);
                        model.push(ch);
                    } else {
                        let cuts: StdVec<usize> = model.char_indices().map(|(at, _)| at).chain([model.len()]).collect();
                        let at = cuts[tape.index(cuts.len(), "cut")];
                        ours.truncate(at);
                        model.truncate(at);
                    }
                    if let Err(reason) = same("the string", ours.as_str().chars(), model.chars()) {
                        ours.drop_in_bump();
                        return Err(reason);
                    }
                }
                ours.drop_in_bump();
                Ok(())
            }
        })
    });
}

