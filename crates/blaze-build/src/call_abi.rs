//! Hidden ABI operands for caller location and machine witnesses.

use crate::BuildError;
use blaze_typeck::FnSig;
pub use blaze_typeck::UsingCap;

const CAPACITY: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UsingCapList {
    entries: [UsingCap; CAPACITY],
    len: u8,
}

impl UsingCapList {
    pub const EMPTY: Self = Self { entries: [UsingCap::Alloc; CAPACITY], len: 0 };
    pub const CALLER_LOCATION: Self = {
        let mut caps = Self::EMPTY;
        caps.entries[0] = UsingCap::CallerLocation;
        caps.len = 1;
        caps
    };

    pub fn push(&mut self, cap: UsingCap) -> Result<(), BuildError> {
        let slot = self
            .entries
            .get_mut(usize::from(self.len))
            .ok_or(BuildError::UnsupportedSig { what: "more than 16 hidden ABI operands" })?;
        *slot = cap;
        self.len += 1;
        Ok(())
    }

    pub fn as_slice(&self) -> &[UsingCap] {
        &self.entries[..usize::from(self.len)]
    }

    pub fn contains(&self, cap: UsingCap) -> bool {
        self.as_slice().contains(&cap)
    }
    pub fn tracks_caller(&self) -> bool {
        self.contains(UsingCap::CallerLocation)
    }
    pub fn witness_count(&self) -> u32 {
        self.as_slice().iter().map(|&cap| u32::from(cap == UsingCap::Witness)).sum()
    }
    pub fn alloc_count(&self) -> u32 {
        self.as_slice().iter().map(|&cap| u32::from(cap == UsingCap::Alloc)).sum()
    }

    pub(crate) fn from_sig(sig: &FnSig<'_>) -> Self {
        if sig.tracks_caller() { Self::CALLER_LOCATION } else { Self::EMPTY }
    }

    pub fn with_caller_location(mut self) -> Result<Self, BuildError> {
        if !self.tracks_caller() {
            let first_witness = self.as_slice().iter().position(|&cap| cap == UsingCap::Witness);
            self.push(UsingCap::CallerLocation)?;
            if let Some(first) = first_witness {
                self.entries[first..usize::from(self.len)].rotate_right(1);
            }
        }
        Ok(self)
    }

    pub fn with_witnesses(mut self, count: usize) -> Result<Self, BuildError> {
        for _ in 0..count {
            self.push(UsingCap::Witness)?;
        }
        Ok(self)
    }

    pub fn encode_bits(&self) -> Option<u32> {
        let mut bits = 0;
        for (index, cap) in self.as_slice().iter().enumerate() {
            let code = match cap {
                UsingCap::Alloc => 1,
                UsingCap::CallerLocation => 2,
                UsingCap::Witness => 3,
                UsingCap::Custom(_) => return None,
            };
            bits |= code << (2 * index);
        }
        Some(bits)
    }

    pub fn from_bits(mut bits: u32) -> Option<Self> {
        let mut caps = Self::EMPTY;
        while bits != 0 {
            let cap = match bits & 3 {
                1 => UsingCap::Alloc,
                2 => UsingCap::CallerLocation,
                3 => UsingCap::Witness,
                _ => return None,
            };
            caps.push(cap).ok()?;
            bits >>= 2;
        }
        Some(caps)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsingCapQuery {
    Known(UsingCapList),
    Unknown,
}

impl UsingCapQuery {
    pub fn tracks_caller(self) -> bool {
        matches!(self, Self::Known(caps) if caps.tracks_caller())
    }
}
