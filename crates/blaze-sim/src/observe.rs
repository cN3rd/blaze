//! Small per-label tally for checks that require choices to vary.

use std::collections::BTreeMap;
use core::alloc::Allocator;
use blaze_own::String;
use crate::tape::Record;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObserveMode { Observe, Enforce }

impl ObserveMode {
    pub(crate) fn refused_without_driver(self) {
        assert!(self != Self::Enforce, "blaze-sim: ObserveMode::Enforce needs `check`, `simulate`, or `controls`");
    }
}

#[derive(Clone, Debug, Default)]
pub struct Tally {
    cases: u32,
    labels: BTreeMap<&'static str, (u32, u32, u64, u64, u64)>,
}

impl Tally {
    pub fn new() -> Self { Self::default() }
    pub fn cases(&self) -> u32 { self.cases }

    pub fn case(&mut self, record: &Record) {
        self.cases = self.cases.saturating_add(1);
        for choice in &record.choices {
            let entry = self.labels.entry(choice.label).or_insert((0, 0, u64::MAX, 0, 0));
            if entry.1 != self.cases {
                entry.0 = entry.0.saturating_add(1);
                entry.1 = self.cases;
            }
            entry.2 = entry.2.min(choice.value);
            entry.3 = entry.3.max(choice.value);
            entry.4 = entry.4.max(choice.most);
        }
    }

    pub fn never_varied_into<A: Allocator>(&self, out: &mut String<A>) -> u32 {
        let mut count = 0;
        for (label, &(cases, _, least, greatest, most)) in &self.labels {
            if cases >= 32 && most > 0 && least == greatest {
                count += 1;
                blaze_own::text::format_into(out, format_args!("  `{label}` never varied ({cases} cases, always {least})\n"));
            }
        }
        count
    }

    pub fn lines_into<A: Allocator>(&self, out: &mut String<A>) {
        self.never_varied_into(out);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caught { pub case: u32, pub cases: u32 }
impl Caught {
    pub fn weak(self) -> bool { u64::from(self.case) * 10 > u64::from(self.cases) * 9 }
}
pub fn plant_lines_into<A: Allocator>(plant: &str, caught: Caught, out: &mut String<A>) {
    blaze_own::text::format_into(out, format_args!("  plant {plant}: caught at case {} of {}\n", caught.case, caught.cases));
    if caught.weak() {
        blaze_own::text::format_into(out, format_args!("  weak: plant {plant} needed {} of {} cases\n", caught.case, caught.cases));
    }
}
pub fn block<A: Allocator>(place: &str, lines: &str, out: &mut String<A>) {
    if !lines.is_empty() {
        blaze_own::text::format_into(out, format_args!("blaze-sim observe: {place}\n{lines}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Tape, Tail};

    #[test]
    fn repeated_constant_choice_is_reported_after_many_cases() {
        let tape = Tape::new(&[0], Tail::Calm, 10);
        let mut record = Record::new();
        let mut tally = Tally::new();
        for _ in 0..32 {
            tape.reset(&[0], Tail::Calm);
            tape.coin("constant");
            tape.finish(&mut record);
            tally.case(&record);
        }
        let mut lines = String::new_in(crate::Root::default());
        assert_eq!(tally.never_varied_into(&mut lines), 1);
        assert!(lines.contains("`constant` never varied"));
    }
}
