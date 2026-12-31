//! Slots made as symbols appear (run.md, "End state", "Slot table": "a run has no list of
//! functions made before it starts"; piece 4 of its "Pieces").
//!
//! [`Parent::declare`] gives an instance its slot: the next one the first time, the same
//! one every time after. Slot IDs are dense and deterministic in event order. A second
//! code identity for a declared instance is refused ([`Error::TwoCodes`]); past the
//! program's reservation, [`Error::Full`].

use foldhash::fast::FixedState;
use hashbrown::HashMap as Map;

use super::{Config, Error, Function, Parent, Row, State};
#[cfg(test)]
use crate::Plant;
use crate::{Hooks, InstanceKey, SlotId};

/// The parent's names: each instance's slot and the program's reservation limit.
pub(crate) struct Names {
    by_instance: Map<InstanceKey, SlotId, FixedState>,
    most: u32,
}

impl Names {
    /// The names of a parent started with `functions` in slots `0..`: no slot past them unless
    /// it was made by [`Parent::growing`].
    pub(crate) fn new(functions: &[Function], most: u32) -> Names {
        let mut by_instance = Map::with_hasher(FixedState::default());
        for (at, function) in (0..most).zip(functions.iter()) {
            by_instance.insert(function.instance, SlotId(at));
        }
        Names { by_instance, most }
    }
}

impl Parent {
    /// The parent of a program whose slots are made as symbols appear: `functions` (the run
    /// record's, or none) in slots `0..`, then each new instance [`Parent::declare`]d, up to
    /// `most_slots`, the slots the program's reservation holds.
    pub fn growing(
        functions: &[Function],
        config: Config,
        most_slots: u32,
    ) -> Result<Parent, Error> {
        if (most_slots as usize) < functions.len() {
            return Err(Error::Config {
                what: "a reservation of fewer slots than the functions it starts with",
                value: u64::from(most_slots),
            });
        }
        let mut parent = Parent::new(functions, config)?;
        parent.names.most = most_slots;
        Ok(parent)
    }

    /// The slots declared so far: they are `0..declared()`.
    pub fn declared(&self) -> u32 {
        self.slots()
    }

    /// `function`'s slot: the next one the first time its instance is declared, the same one
    /// every time after. Idempotent per instance; the new slot is `Unasked` and wanted by no one
    /// until a need, a start or a publish's callees name it.
    pub fn declare(&mut self, function: Function) -> Result<SlotId, Error> {
        #[cfg(test)]
        let known = if self.plant == Plant::DeclareTwice {
            None
        } else {
            self.names.by_instance.get(&function.instance).copied()
        };
        #[cfg(not(test))]
        let known = self.names.by_instance.get(&function.instance).copied();
        if let Some(slot) = known {
            let known = self.function(slot).ok_or(Error::NoSlot { slot, slots: self.slots() })?;
            if known.code != function.code {
                return Err(Error::TwoCodes { instance: function.instance, slot });
            }
            return Ok(slot);
        }
        if self.slots() >= self.names.most {
            return Err(Error::Full { most: self.names.most });
        }
        let slot = SlotId(self.slots());
        self.table.push(Row { function, state: State::Unasked, hooks: Hooks::NONE });
        {
            self.ids.insert(function.instance, function.code);
        }
        self.names.by_instance.insert(function.instance, slot);
        Ok(slot)
    }
}
