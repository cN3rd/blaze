//! Answers in flight: what a simulated host keeps between an effect and its completion, the
//! piece every simulation re-implemented by hand. Which due answer comes next is a choice on the
//! tape, calm being the one asked first, so a calm run is the quiet sequential one and a seeded
//! run reaches every order; a kill drops them all.


use std::vec::Vec;

use crate::tape::Tape;


/// The label of `Flight::deliver`'s draw, which a failing case's report shows beside the choice.
const DELIVER: &str = "deliver";

/// Virtual nanoseconds.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Default)]
pub struct Nanos(pub u64);

/// Answers asked for and not yet delivered: what a simulated host keeps between an effect and
/// its completion.
pub struct Flight<T> {
    /// Each answer with the time it is due, in the order asked.
    waiting: Vec<(Nanos, T)>,
}

impl<T> Drop for Flight<T> {
    fn drop(&mut self) {
        drop(core::mem::replace(&mut self.waiting, Vec::new()));
    }
}

impl<T> Flight<T> {
    pub fn new() -> Flight<T> {
        Flight { waiting: Vec::new() }
    }

    /// Due at once.
    pub fn ask(&mut self, answer: T) {
        self.ask_at(Nanos(0), answer);
    }

    /// Due at `due`: not delivered before it.
    pub fn ask_at(&mut self, due: Nanos, answer: T) {
        { 
            self.waiting.push((due, answer));
        }
    }

    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// The earliest time an answer is due.
    pub fn earliest(&self) -> Option<Nanos> {
        let slice = self.waiting.as_slice();
        let mut earliest: Option<Nanos> = None;
        let mut index = 0usize;
        while index < slice.len() {
            let due = slice[index].0;
            earliest = Some(match earliest {
                Some(at) if at <= due => at,
                Some(_) | None => due,
            });
            index += 1;
        }
        earliest
    }

    /// One of the answers due by `now`, chosen by the tape: calm is the one asked first. `None`
    /// (and no draw) when none is due.
    pub fn deliver(&mut self, tape: &Tape, now: Nanos) -> Option<T> {
        let due = self.waiting.iter().filter(|&&(at, _)| at <= now).count();
        if due == 0 {
            return None;
        }
        let nth = tape.index(due, DELIVER);
        let (place, _) = self
            .waiting
            .iter()
            .enumerate()
            .filter(|&(_, &(at, _))| at <= now)
            .nth(nth)?;
        // `remove_shift`, not `remove_swap`: the others keep the order they were asked in.
        Some(self.waiting.remove(place).1)
    }

    /// A kill: everything in flight is gone. How many were.
    /// Answers must drop without panicking, allocating, or blocking.
    pub fn kill(&mut self) -> usize {
        let gone = self.waiting.len();
        self.waiting.clear();
        gone
    }
}

impl<T> Default for Flight<T> {
    fn default() -> Flight<T> {
        Flight::new()
    }
}
