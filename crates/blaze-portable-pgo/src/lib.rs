//! Portable, content-addressed, join-semilattice `.blzpgo` (`BLZPGO01`) profile format.
//!
//! Unlike checkout-local `BPG1` records keyed by `BodyId`, a `.blzpgo` profile is keyed strictly
//! by machine-independent content identities (Rule 21 — zero host paths, zero timestamps, zero
//! raw addresses, zero checkout-local `CrateItemKey`/`SlotId`):
//!
//! - [`PgoSourceBucket`]: distinguishes independent observation streams (`CiShard`,
//!   `ReleaseAttested`, `LocalRun`).
//! - [`PortableBodyKey`]: `(item_body_digest, cfg_shape_digest)`.
//! - [`PortableCallSiteKey`]: `(caller, site_ordinal, callee)`.
//! - [`PortableIndirectKey`]: `(caller, site_ordinal, target)`.
//! - [`PortableBranchKey`]: `(body, block_ordinal)` with `(taken, not_taken)` counters.
//!
//! # Join-Semilattice Semantics
//!
//! Merging two [`PortablePgo`] profiles via [`PortablePgo::join`] combines observations with the
//! same `(key, source)` using pointwise `max` (monotonic high-water mark per source bucket) and
//! omits zero observations (`⊥`). Consequently:
//!
//! - **Commutativity:** `a ⊔ b == b ⊔ a`
//! - **Associativity:** `(a ⊔ b) ⊔ c == a ⊔ (b ⊔ c)`
//! - **Idempotence:** `a ⊔ a == a`
//! - **Identity:** `∅ ⊔ a == a`
//!
//! Re-importing the same CI `.blzpgo` shard arbitrarily many times or merging shards in any order
//! produces **bit-identical** canonical `BLZPGO01` bytes without double-counting. At optimization
//! time, [`project_weights`] deterministically sums across distinct [`PgoSourceBucket`]s (with
//! configurable per-bucket weights) into normalized body, call-site, indirect-target, and branch
//! weights consumable directly by `blaze-lir` / `blaze-emit` (`PgoSiteTable`, inliner, and page
//! packing).
//!
//! # Verify-Once Wire Format (`BLZPGO01`, Rule 74)
//!
//! [`decode_blzpgo`] checks magic, version, reserved flags, entry/byte caps (Rule 18), exact
//! section lengths, constant-time 32-byte BLAKE3 trailer, valid bucket tags, non-zero counts, and
//! strict ascending canonical sort order **once**, returning a zero-copy [`VerifiedPortablePgo`]
//! proof wrapper.
//!
//! Pure `#![no_std]`, `#![forbid(unsafe_code)]`, `#![blaze::sans_io]`, no production
//! formatting or stored allocators (`cap::Vec` + `BrandedAlloc` + `DropWith`).

#![no_std]
#![forbid(unsafe_code)]
// #![blaze::sans_io]
// #![deny(blaze::sans_io_core)]
// #![deny(blaze::std_use)]
// #![deny(blaze::implicit_allocator)]
// #![deny(blaze::process_static)]

use blaze_own::cap::VecCompat;
#[cfg(test)]
extern crate alloc;

pub use blaze_lir::static_profile::table;

use core::alloc::Allocator;
use core::cmp::Ordering;
use core::iter::FusedIterator;
use core::marker::PhantomData;

use blaze_ids::ContentId;
use blaze_own::cap::Vec;
use blaze_own::planted::{NoPlant, Planted};
use blaze_own::{Alloc, BrandedAlloc, DropWith, Erased, LinearGuard};

pub use crate::table::{MatchConfidence, StaleMatchPolicy, StaleMatchStats};
use crate::table::PgoTier;

/// Magic bytes for the portable join-semilattice `.blzpgo` format (`BLZPGO01`).
pub const PORTABLE_PGO_MAGIC: [u8; 8] = *b"BLZPGO01";
/// Binary schema version of `BLZPGO01`.
pub const PORTABLE_PGO_VERSION: u32 = 1;
/// Domain separation tag for the 32-byte BLAKE3 integrity trailer.
const PORTABLE_PGO_TRAILER_DOMAIN: &str = "blaze v2 portable pgo blzpgo01 trailer 1";

/// Fixed header size in bytes (`magic(8) + version(4) + flags(4) + 4*count(16)`).
pub const PORTABLE_PGO_HEADER_SIZE: usize = 32;
/// Fixed BLAKE3 trailer size in bytes.
pub const PORTABLE_PGO_TRAILER_SIZE: usize = 32;
/// Fixed wire size of one [`BodyObservation`] row (`64 + 8 + 8`).
pub const BODY_OBS_WIRE_SIZE: usize = 80;
/// Fixed wire size of one [`CallSiteObservation`] row (`64 + 4 + 4 + 64 + 8 + 8`).
pub const CALL_OBS_WIRE_SIZE: usize = 152;
/// Fixed wire size of one [`IndirectObservation`] row (`64 + 4 + 4 + 64 + 8 + 8`).
pub const INDIRECT_OBS_WIRE_SIZE: usize = 152;
/// Fixed wire size of one [`BranchObservation`] row (`64 + 4 + 4 + 8 + 8 + 8`).
pub const BRANCH_OBS_WIRE_SIZE: usize = 96;

/// Explicit upper bound on body observations per `BLZPGO01` record (Rule 18).
pub const MAX_PORTABLE_BODY_OBS: usize = 1 << 20;
/// Explicit upper bound on direct call-site observations per `BLZPGO01` record (Rule 18).
pub const MAX_PORTABLE_CALL_OBS: usize = 1 << 20;
/// Explicit upper bound on indirect-target observations per `BLZPGO01` record (Rule 18).
pub const MAX_PORTABLE_INDIRECT_OBS: usize = 1 << 19;
/// Explicit upper bound on branch observations per `BLZPGO01` record (Rule 18).
pub const MAX_PORTABLE_BRANCH_OBS: usize = 1 << 20;
/// Explicit upper bound on total byte length of one `BLZPGO01` record (Rule 18: 256 MiB).
pub const MAX_PORTABLE_PGO_BYTES: usize = 256 * 1024 * 1024;

/// Independent provenance bucket for join-semilattice PGO observations.
///
/// Same `(key, source)` merges with pointwise `max` (idempotent high-water mark); distinct
/// buckets sum during [`project_weights`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PgoSourceBucket {
    CiShard(u32),
    ReleaseAttested(u32),
    LocalRun(u32),
}

impl PgoSourceBucket {
    #[inline]
    pub const fn tag(self) -> u8 {
        match self {
            PgoSourceBucket::CiShard(_) => 0,
            PgoSourceBucket::ReleaseAttested(_) => 1,
            PgoSourceBucket::LocalRun(_) => 2,
        }
    }

    #[inline]
    pub const fn id(self) -> u32 {
        match self {
            PgoSourceBucket::CiShard(id)
            | PgoSourceBucket::ReleaseAttested(id)
            | PgoSourceBucket::LocalRun(id) => id,
        }
    }

    #[inline]
    pub const fn from_parts(tag: u8, id: u32) -> Result<PgoSourceBucket, PortablePgoError> {
        match tag {
            0 => Ok(PgoSourceBucket::CiShard(id)),
            1 => Ok(PgoSourceBucket::ReleaseAttested(id)),
            2 => Ok(PgoSourceBucket::LocalRun(id)),
            3..=u8::MAX => Err(PortablePgoError::InvalidSourceBucket { tag }),
        }
    }
}

/// Portable, machine-independent identity of one function body and its CFG shape.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortableBodyKey {
    pub item_body_digest: [u8; 32],
    pub cfg_shape_digest: [u8; 32],
}

/// Portable identity of one direct call edge at `site_ordinal` inside `caller`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortableCallSiteKey {
    pub caller: PortableBodyKey,
    pub site_ordinal: u32,
    pub callee: PortableBodyKey,
}

/// Portable identity of one indirect/vtable call target at `site_ordinal` inside `caller`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortableIndirectKey {
    pub caller: PortableBodyKey,
    pub site_ordinal: u32,
    pub target: PortableBodyKey,
}

/// Portable identity of one conditional branch at `block_ordinal` inside `body`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortableBranchKey {
    pub body: PortableBodyKey,
    pub block_ordinal: u32,
}

/// One body-execution observation for `(key, source)`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BodyObservation {
    pub key: PortableBodyKey,
    pub source: PgoSourceBucket,
    pub count: u64,
}

/// One direct call-site observation for `(key, source)`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CallSiteObservation {
    pub key: PortableCallSiteKey,
    pub source: PgoSourceBucket,
    pub count: u64,
}

/// One indirect/vtable call-target observation for `(key, source)`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct IndirectObservation {
    pub key: PortableIndirectKey,
    pub source: PgoSourceBucket,
    pub count: u64,
}

/// One conditional branch observation for `(key, source)`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BranchObservation {
    pub key: PortableBranchKey,
    pub source: PgoSourceBucket,
    pub taken: u64,
    pub not_taken: u64,
}

/// Error returned while constructing, encoding, joining, or verifying a `BLZPGO01` profile.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortablePgoError {
    TooShort,
    TooLarge,
    BadMagic,
    BadVersion { version: u32 },
    NonZeroReserved,
    LimitExceeded,
    LengthMismatch,
    BadDigest,
    InvalidSourceBucket { tag: u8 },
    ZeroObservation,
    UnsortedOrDuplicateEntry,
    AllocFailure,
}

/// Typed planted-bug controls for deterministic simulation verification (Rule 43).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortablePgoPlant {
    None,
    /// Non-idempotent merge mutant: adds counts instead of taking pointwise `max`.
    SumInsteadOfMax,
    /// Skips canonical sorting before encoding.
    SkipCanonicalSort,
    /// Skips constant-time BLAKE3 trailer verification on decode.
    SkipDigestCheck,
    /// Skips strict ascending sort / duplicate-key check on decode.
    SkipOrderCheck,
    /// Skips entry-count safety limit check on decode.
    SkipLimitCheck,
}

#[cfg(test)]
impl blaze_own::planted::Plants for PortablePgoPlant {}

#[cfg(not(test))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PortablePgoPlant {
    None,
    SumInsteadOfMax,
    SkipCanonicalSort,
    SkipDigestCheck,
    SkipOrderCheck,
    SkipLimitCheck,
}

#[cfg(not(test))]
impl blaze_own::planted::Plants for PortablePgoPlant {}

/// Canonical, sorted, deduplicated join-semilattice `.blzpgo` profile in caller-branded storage.
///
/// Every section is strictly sorted ascending by `(key, source)` with zero observations omitted.
pub struct PortablePgo<'id> {
    brand: PhantomData<&'id mut &'id ()>,
    bodies: Vec<BodyObservation>,
    calls: Vec<CallSiteObservation>,
    indirects: Vec<IndirectObservation>,
    branches: Vec<BranchObservation>,
}

impl<'id> PortablePgo<'id> {
    /// Constructs the bottom element (`⊥`) of the join-semilattice (zero allocations).
    #[inline]
    pub const fn empty() -> PortablePgo<'id> {
        PortablePgo {
            brand: PhantomData,
            bodies: Vec::new(),
            calls: Vec::new(),
            indirects: Vec::new(),
            branches: Vec::new(),
        }
    }

    /// Canonicalizes raw, arbitrarily ordered observations into a [`PortablePgo`] profile.
    ///
    /// Zero observations (`count == 0`, or `taken == 0 && not_taken == 0`) are dropped (`⊥`);
    /// duplicate `(key, source)` observations merge with pointwise `max` so construction itself
    /// is idempotent and order-independent.
    pub fn from_observations(
        raw_bodies: &[BodyObservation],
        raw_calls: &[CallSiteObservation],
        raw_indirects: &[IndirectObservation],
        raw_branches: &[BranchObservation]
    ) -> Result<PortablePgo<'id>, PortablePgoError> {
        Self::from_observations_planted(
            raw_bodies,
            raw_calls,
            raw_indirects,
            raw_branches,
            NoPlant,
        )
    }

    fn from_observations_planted(
        raw_bodies: &[BodyObservation],
        raw_calls: &[CallSiteObservation],
        raw_indirects: &[IndirectObservation],
        raw_branches: &[BranchObservation],
        plant: impl Planted<PortablePgoPlant>,
    ) -> Result<PortablePgo<'id>, PortablePgoError> {
        let sum_instead_of_max = plant.has(PortablePgoPlant::SumInsteadOfMax);
        let skip_sort = plant.has(PortablePgoPlant::SkipCanonicalSort);

        let bodies = canonicalize_bodies(raw_bodies, sum_instead_of_max, skip_sort)?;
        let calls = canonicalize_calls(raw_calls, sum_instead_of_max, skip_sort)?;
        let indirects = canonicalize_indirects(raw_indirects, sum_instead_of_max, skip_sort)?;
        let branches = canonicalize_branches(raw_branches, sum_instead_of_max, skip_sort)?;

        Ok(PortablePgo {
            brand: PhantomData,
            bodies: bodies,
            calls: calls,
            indirects: indirects,
            branches: branches,
        })
    }

    /// True join-semilattice merge (`self ⊔ other`): pointwise `max` per `(key, source)`.
    ///
    /// Commutative, associative, and idempotent across all inputs.
    pub fn join<'out>(
        &self,
        other: &PortablePgo<'_>
    ) -> Result<PortablePgo<'out>, PortablePgoError> {
        self.join_planted(other, NoPlant)
    }

    fn join_planted<'out>(
        &self,
        other: &PortablePgo<'_>,
        plant: impl Planted<PortablePgoPlant>,
    ) -> Result<PortablePgo<'out>, PortablePgoError> {
        let sum_instead_of_max = plant.has(PortablePgoPlant::SumInsteadOfMax);

        let bodies = join_bodies(self.bodies.as_slice(), other.bodies.as_slice(), sum_instead_of_max)?;
        let calls = join_calls(self.calls.as_slice(), other.calls.as_slice(), sum_instead_of_max)?;
        let indirects = join_indirects(
            self.indirects.as_slice(),
            other.indirects.as_slice(),
            sum_instead_of_max,
        )?;
        let branches = join_branches(
            self.branches.as_slice(),
            other.branches.as_slice(),
            sum_instead_of_max,
        )?;

        Ok(PortablePgo {
            brand: PhantomData,
            bodies: bodies,
            calls: calls,
            indirects: indirects,
            branches: branches,
        })
    }

    #[inline]
    pub fn bodies(&self) -> &[BodyObservation] {
        self.bodies.as_slice()
    }

    #[inline]
    pub fn calls(&self) -> &[CallSiteObservation] {
        self.calls.as_slice()
    }

    #[inline]
    pub fn indirects(&self) -> &[IndirectObservation] {
        self.indirects.as_slice()
    }

    #[inline]
    pub fn branches(&self) -> &[BranchObservation] {
        self.branches.as_slice()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bodies.is_empty()
            && self.calls.is_empty()
            && self.indirects.is_empty()
            && self.branches.is_empty()
    }

    /// Consumes this profile, freeing all four observation vectors in `alloc`.
    #[inline]
    
    pub fn free(self) {
        drop(self.bodies);
        drop(self.calls);
        drop(self.indirects);
        drop(self.branches);
    }
}

/// Rule-74 verify-once proof wrapper over canonical `BLZPGO01` bytes.
///
/// Only [`decode_blzpgo`] can construct this type, after verifying magic, version, flags,
/// entry/byte limits, exact section bounds, constant-time 32-byte BLAKE3 trailer, valid bucket
/// tags, non-zero observations, and strict ascending canonical order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VerifiedPortablePgo<'a> {
    bytes: &'a [u8],
    digest: [u8; 32],
    body_count: usize,
    call_count: usize,
    indirect_count: usize,
    branch_count: usize,
    calls_offset: usize,
    indirects_offset: usize,
    branches_offset: usize,
}

impl<'a> VerifiedPortablePgo<'a> {
    /// Underlying canonical `BLZPGO01` byte slice.
    #[inline]
    pub const fn as_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Verified 32-byte BLAKE3 content digest of this canonical profile.
    #[inline]
    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    #[inline]
    pub const fn body_count(&self) -> usize {
        self.body_count
    }

    #[inline]
    pub const fn call_count(&self) -> usize {
        self.call_count
    }

    #[inline]
    pub const fn indirect_count(&self) -> usize {
        self.indirect_count
    }

    #[inline]
    pub const fn branch_count(&self) -> usize {
        self.branch_count
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.body_count == 0
            && self.call_count == 0
            && self.indirect_count == 0
            && self.branch_count == 0
    }

    /// Zero-copy iterator over verified body observations in canonical ascending order.
    #[inline]
    pub fn bodies(&self) -> VerifiedBodyIter<'a> {
        let slice = self
            .bytes
            .get(PORTABLE_PGO_HEADER_SIZE..self.calls_offset)
            .unwrap_or(&[]);
        VerifiedBodyIter { remaining: slice }
    }

    /// Zero-copy iterator over verified direct call-site observations in canonical ascending order.
    #[inline]
    pub fn calls(&self) -> VerifiedCallIter<'a> {
        let slice = self
            .bytes
            .get(self.calls_offset..self.indirects_offset)
            .unwrap_or(&[]);
        VerifiedCallIter { remaining: slice }
    }

    /// Zero-copy iterator over verified indirect-target observations in canonical ascending order.
    #[inline]
    pub fn indirects(&self) -> VerifiedIndirectIter<'a> {
        let slice = self
            .bytes
            .get(self.indirects_offset..self.branches_offset)
            .unwrap_or(&[]);
        VerifiedIndirectIter { remaining: slice }
    }

    /// Zero-copy iterator over verified branch observations in canonical ascending order.
    #[inline]
    pub fn branches(&self) -> VerifiedBranchIter<'a> {
        let end = self.bytes.len().saturating_sub(PORTABLE_PGO_TRAILER_SIZE);
        let slice = self.bytes.get(self.branches_offset..end).unwrap_or(&[]);
        VerifiedBranchIter { remaining: slice }
    }

    /// Materializes this verified wire profile into an owned [`PortablePgo`] in `alloc`.
    pub fn to_portable<'id>(
        &self
    ) -> Result<PortablePgo<'id>, PortablePgoError> {
        let mut bodies = alloc_vec(self.body_count)?;
        for obs in self.bodies() {
            ({ push_row(&mut bodies, obs) })?;
        }

        let mut calls = alloc_vec(self.call_count)?;
        for obs in self.calls() {
            ({ push_row(&mut calls, obs) })?;
        }

        let mut indirects = alloc_vec(self.indirect_count)?;
        for obs in self.indirects() {
            ({ push_row(&mut indirects, obs) })?;
        }

        let mut branches = alloc_vec(self.branch_count)?;
        for obs in self.branches() {
            ({ push_row(&mut branches, obs) })?;
        }

        Ok(PortablePgo {
            brand: PhantomData,
            bodies: bodies,
            calls: calls,
            indirects: indirects,
            branches: branches,
        })
    }

    /// Joins two verified profiles directly into a new owned [`PortablePgo`] in `alloc`.
    pub fn join_verified<'id>(
        &self,
        other: &VerifiedPortablePgo<'_>
    ) -> Result<PortablePgo<'id>, PortablePgoError> {
        let lhs = self.to_portable()?;
        let rhs = other.to_portable()?;
        lhs.join(&rhs)
    }
}

fn take_row<'a>(remaining: &mut &'a [u8], size: usize) -> Option<&'a [u8]> {
    if remaining.len() < size {
        return None;
    }
    let (row, rest) = remaining.split_at(size);
    *remaining = rest;
    Some(row)
}

/// Zero-copy iterator over verified [`BodyObservation`] rows.
#[derive(Clone, Copy)]
pub struct VerifiedBodyIter<'a> {
    remaining: &'a [u8],
}

impl Iterator for VerifiedBodyIter<'_> {
    type Item = BodyObservation;

    fn next(&mut self) -> Option<BodyObservation> {
        let chunk = take_row(&mut self.remaining, BODY_OBS_WIRE_SIZE)?;
        decode_body_row(chunk).ok()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining.len() / BODY_OBS_WIRE_SIZE;
        (n, Some(n))
    }
}

impl ExactSizeIterator for VerifiedBodyIter<'_> {}
impl FusedIterator for VerifiedBodyIter<'_> {}

/// Zero-copy iterator over verified [`CallSiteObservation`] rows.
#[derive(Clone, Copy)]
pub struct VerifiedCallIter<'a> {
    remaining: &'a [u8],
}

impl Iterator for VerifiedCallIter<'_> {
    type Item = CallSiteObservation;

    fn next(&mut self) -> Option<CallSiteObservation> {
        let chunk = take_row(&mut self.remaining, CALL_OBS_WIRE_SIZE)?;
        decode_call_row(chunk).ok()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining.len() / CALL_OBS_WIRE_SIZE;
        (n, Some(n))
    }
}

impl ExactSizeIterator for VerifiedCallIter<'_> {}
impl FusedIterator for VerifiedCallIter<'_> {}

/// Zero-copy iterator over verified [`IndirectObservation`] rows.
#[derive(Clone, Copy)]
pub struct VerifiedIndirectIter<'a> {
    remaining: &'a [u8],
}

impl Iterator for VerifiedIndirectIter<'_> {
    type Item = IndirectObservation;

    fn next(&mut self) -> Option<IndirectObservation> {
        let chunk = take_row(&mut self.remaining, INDIRECT_OBS_WIRE_SIZE)?;
        decode_indirect_row(chunk).ok()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining.len() / INDIRECT_OBS_WIRE_SIZE;
        (n, Some(n))
    }
}

impl ExactSizeIterator for VerifiedIndirectIter<'_> {}
impl FusedIterator for VerifiedIndirectIter<'_> {}

/// Zero-copy iterator over verified [`BranchObservation`] rows.
#[derive(Clone, Copy)]
pub struct VerifiedBranchIter<'a> {
    remaining: &'a [u8],
}

impl Iterator for VerifiedBranchIter<'_> {
    type Item = BranchObservation;

    fn next(&mut self) -> Option<BranchObservation> {
        let chunk = take_row(&mut self.remaining, BRANCH_OBS_WIRE_SIZE)?;
        decode_branch_row(chunk).ok()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.remaining.len() / BRANCH_OBS_WIRE_SIZE;
        (n, Some(n))
    }
}

impl ExactSizeIterator for VerifiedBranchIter<'_> {}
impl FusedIterator for VerifiedBranchIter<'_> {}

/// Encodes `pgo` into canonical, sorted, deterministic `BLZPGO01` bytes sealed with a 32-byte
/// BLAKE3 integrity trailer.
pub fn encode_blzpgo(
    pgo: &PortablePgo<'_>,
    alloc: Alloc<'_>,
) -> Result<Vec<u8>, PortablePgoError> {
    let body_count = pgo.bodies.len();
    let call_count = pgo.calls.len();
    let indirect_count = pgo.indirects.len();
    let branch_count = pgo.branches.len();

    if body_count > MAX_PORTABLE_BODY_OBS
        || call_count > MAX_PORTABLE_CALL_OBS
        || indirect_count > MAX_PORTABLE_INDIRECT_OBS
        || branch_count > MAX_PORTABLE_BRANCH_OBS
    {
        return Err(PortablePgoError::LimitExceeded);
    }

    let Ok(body_count_u32) = u32::try_from(body_count) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(call_count_u32) = u32::try_from(call_count) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(indirect_count_u32) = u32::try_from(indirect_count) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(branch_count_u32) = u32::try_from(branch_count) else {
        return Err(PortablePgoError::LimitExceeded);
    };

    let total_len = compute_wire_len(body_count, call_count, indirect_count, branch_count)?;
    if total_len > MAX_PORTABLE_PGO_BYTES {
        return Err(PortablePgoError::TooLarge);
    }

    let Ok(out) = <Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(total_len) else {
        return Err(PortablePgoError::AllocFailure);
    };
    let mut out = out;

    push_bytes(&mut out, &PORTABLE_PGO_MAGIC)?;
    push_bytes(&mut out, &PORTABLE_PGO_VERSION.to_le_bytes())?;
    push_bytes(&mut out, &0u32.to_le_bytes())?;
    push_bytes(&mut out, &body_count_u32.to_le_bytes())?;
    push_bytes(&mut out, &call_count_u32.to_le_bytes())?;
    push_bytes(&mut out, &indirect_count_u32.to_le_bytes())?;
    push_bytes(&mut out, &branch_count_u32.to_le_bytes())?;

    for obs in pgo.bodies.as_slice() {
        push_body_key(&mut out, obs.key)?;
        push_source_bucket(&mut out, obs.source)?;
        push_bytes(&mut out, &obs.count.to_le_bytes())?;
    }

    for obs in pgo.calls.as_slice() {
        push_body_key(&mut out, obs.key.caller)?;
        push_bytes(&mut out, &obs.key.site_ordinal.to_le_bytes())?;
        push_bytes(&mut out, &[0u8; 4])?;
        push_body_key(&mut out, obs.key.callee)?;
        push_source_bucket(&mut out, obs.source)?;
        push_bytes(&mut out, &obs.count.to_le_bytes())?;
    }

    for obs in pgo.indirects.as_slice() {
        push_body_key(&mut out, obs.key.caller)?;
        push_bytes(&mut out, &obs.key.site_ordinal.to_le_bytes())?;
        push_bytes(&mut out, &[0u8; 4])?;
        push_body_key(&mut out, obs.key.target)?;
        push_source_bucket(&mut out, obs.source)?;
        push_bytes(&mut out, &obs.count.to_le_bytes())?;
    }

    for obs in pgo.branches.as_slice() {
        push_body_key(&mut out, obs.key.body)?;
        push_bytes(&mut out, &obs.key.block_ordinal.to_le_bytes())?;
        push_bytes(&mut out, &[0u8; 4])?;
        push_source_bucket(&mut out, obs.source)?;
        push_bytes(&mut out, &obs.taken.to_le_bytes())?;
        push_bytes(&mut out, &obs.not_taken.to_le_bytes())?;
    }

    let digest = ContentId::of(PORTABLE_PGO_TRAILER_DOMAIN, out.as_slice()).0;
    push_bytes(&mut out, &digest)?;

    Ok(out)
}

/// Verifies `bytes` once (Rule 74) and returns a zero-copy [`VerifiedPortablePgo`] proof token.
///
/// Checks magic, version, reserved flags, entry/byte caps, exact length, constant-time BLAKE3
/// trailer digest, bucket tags, non-zero counts, and strict ascending canonical order.
pub fn decode_blzpgo<'a>(bytes: &'a [u8]) -> Result<VerifiedPortablePgo<'a>, PortablePgoError> {
    decode_blzpgo_planted(bytes, NoPlant)
}

fn decode_blzpgo_planted<'a>(
    bytes: &'a [u8],
    plant: impl Planted<PortablePgoPlant>,
) -> Result<VerifiedPortablePgo<'a>, PortablePgoError> {
    let min_len = PORTABLE_PGO_HEADER_SIZE + PORTABLE_PGO_TRAILER_SIZE;
    if bytes.len() < min_len {
        return Err(PortablePgoError::TooShort);
    }
    if bytes.len() > MAX_PORTABLE_PGO_BYTES {
        return Err(PortablePgoError::TooLarge);
    }

    let magic = bytes.get(0..8).ok_or(PortablePgoError::TooShort)?;
    if magic != PORTABLE_PGO_MAGIC {
        return Err(PortablePgoError::BadMagic);
    }

    let version = read_u32_le(bytes, 8)?;
    if version != PORTABLE_PGO_VERSION {
        return Err(PortablePgoError::BadVersion { version });
    }

    let flags = read_u32_le(bytes, 12)?;
    if flags != 0 {
        return Err(PortablePgoError::NonZeroReserved);
    }

    let Ok(body_count) = usize::try_from(read_u32_le(bytes, 16)?) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(call_count) = usize::try_from(read_u32_le(bytes, 20)?) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(indirect_count) = usize::try_from(read_u32_le(bytes, 24)?) else {
        return Err(PortablePgoError::LimitExceeded);
    };
    let Ok(branch_count) = usize::try_from(read_u32_le(bytes, 28)?) else {
        return Err(PortablePgoError::LimitExceeded);
    };

    if !plant.has(PortablePgoPlant::SkipLimitCheck)
        && (body_count > MAX_PORTABLE_BODY_OBS
            || call_count > MAX_PORTABLE_CALL_OBS
            || indirect_count > MAX_PORTABLE_INDIRECT_OBS
            || branch_count > MAX_PORTABLE_BRANCH_OBS)
    {
        return Err(PortablePgoError::LimitExceeded);
    }

    let expected_len = compute_wire_len(body_count, call_count, indirect_count, branch_count)?;
    if bytes.len() != expected_len {
        return Err(PortablePgoError::LengthMismatch);
    }

    let payload_end = bytes
        .len()
        .checked_sub(PORTABLE_PGO_TRAILER_SIZE)
        .ok_or(PortablePgoError::TooShort)?;
    let payload = bytes.get(..payload_end).ok_or(PortablePgoError::TooShort)?;
    let trailer = read_array_32(bytes, payload_end)?;
    let computed = ContentId::of(PORTABLE_PGO_TRAILER_DOMAIN, payload).0;

    if !plant.has(PortablePgoPlant::SkipDigestCheck) && !ct_eq_32(&computed, &trailer) {
        return Err(PortablePgoError::BadDigest);
    }

    let bodies_bytes = body_count
        .checked_mul(BODY_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let calls_bytes = call_count
        .checked_mul(CALL_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let indirects_bytes = indirect_count
        .checked_mul(INDIRECT_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;

    let calls_offset = PORTABLE_PGO_HEADER_SIZE
        .checked_add(bodies_bytes)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let indirects_offset = calls_offset
        .checked_add(calls_bytes)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let branches_offset = indirects_offset
        .checked_add(indirects_bytes)
        .ok_or(PortablePgoError::LengthMismatch)?;

    let check_order = !plant.has(PortablePgoPlant::SkipOrderCheck);

    // Verify section 1: bodies.
    let bodies_slice = bytes
        .get(PORTABLE_PGO_HEADER_SIZE..calls_offset)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let mut prev_body: Option<(PortableBodyKey, PgoSourceBucket)> = None;
    for chunk in bodies_slice.chunks_exact(BODY_OBS_WIRE_SIZE) {
        let row = decode_body_row(chunk)?;
        if row.count == 0 {
            return Err(PortablePgoError::ZeroObservation);
        }
        let cur_key = (row.key, row.source);
        if check_order && prev_body.is_some_and(|prev| cur_key <= prev) {
            return Err(PortablePgoError::UnsortedOrDuplicateEntry);
        }
        prev_body = Some(cur_key);
    }

    // Verify section 2: direct calls.
    let calls_slice = bytes
        .get(calls_offset..indirects_offset)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let mut prev_call: Option<(PortableCallSiteKey, PgoSourceBucket)> = None;
    for chunk in calls_slice.chunks_exact(CALL_OBS_WIRE_SIZE) {
        let row = decode_call_row(chunk)?;
        if row.count == 0 {
            return Err(PortablePgoError::ZeroObservation);
        }
        let cur_key = (row.key, row.source);
        if check_order && prev_call.is_some_and(|prev| cur_key <= prev) {
            return Err(PortablePgoError::UnsortedOrDuplicateEntry);
        }
        prev_call = Some(cur_key);
    }

    // Verify section 3: indirect targets.
    let indirects_slice = bytes
        .get(indirects_offset..branches_offset)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let mut prev_indirect: Option<(PortableIndirectKey, PgoSourceBucket)> = None;
    for chunk in indirects_slice.chunks_exact(INDIRECT_OBS_WIRE_SIZE) {
        let row = decode_indirect_row(chunk)?;
        if row.count == 0 {
            return Err(PortablePgoError::ZeroObservation);
        }
        let cur_key = (row.key, row.source);
        if check_order && prev_indirect.is_some_and(|prev| cur_key <= prev) {
            return Err(PortablePgoError::UnsortedOrDuplicateEntry);
        }
        prev_indirect = Some(cur_key);
    }

    // Verify section 4: branches.
    let branches_slice = bytes
        .get(branches_offset..payload_end)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let mut prev_branch: Option<(PortableBranchKey, PgoSourceBucket)> = None;
    for chunk in branches_slice.chunks_exact(BRANCH_OBS_WIRE_SIZE) {
        let row = decode_branch_row(chunk)?;
        if row.taken == 0 && row.not_taken == 0 {
            return Err(PortablePgoError::ZeroObservation);
        }
        let cur_key = (row.key, row.source);
        if check_order && prev_branch.is_some_and(|prev| cur_key <= prev) {
            return Err(PortablePgoError::UnsortedOrDuplicateEntry);
        }
        prev_branch = Some(cur_key);
    }

    Ok(VerifiedPortablePgo {
        bytes,
        digest: trailer,
        body_count,
        call_count,
        indirect_count,
        branch_count,
        calls_offset,
        indirects_offset,
        branches_offset,
    })
}

/// Per-source-bucket integer multipliers applied by [`project_weights`].
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceBucketWeights {
    pub ci_shard: u32,
    pub release_attested: u32,
    pub local_run: u32,
}

impl SourceBucketWeights {
    /// Equal weighting (`1x` for every bucket kind).
    pub const EQUAL: SourceBucketWeights =
        SourceBucketWeights { ci_shard: 1, release_attested: 1, local_run: 1 };

    /// Default weighting preferring local runs over attested release over CI shards.
    pub const DEFAULT: SourceBucketWeights =
        SourceBucketWeights { ci_shard: 1, release_attested: 2, local_run: 4 };

    #[inline]
    pub fn weight_for(self, bucket: PgoSourceBucket) -> u64 {
        match bucket {
            PgoSourceBucket::CiShard(_) => u64::from(self.ci_shard),
            PgoSourceBucket::ReleaseAttested(_) => u64::from(self.release_attested),
            PgoSourceBucket::LocalRun(_) => u64::from(self.local_run),
        }
    }
}

/// Query describing one current-build function for 2-tier stale-profile matching.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaleBodyQuery {
    /// Current function's exact `(item_body_digest, cfg_shape_digest)`.
    pub key: PortableBodyKey,
    /// Stable item identity hash (`item_path_hash` / symbol digest) surviving body edits.
    pub item_path_hash: Option<[u8; 32]>,
}

impl StaleBodyQuery {
    #[inline]
    pub const fn new(key: PortableBodyKey, item_path_hash: Option<[u8; 32]>) -> Self {
        Self { key, item_path_hash }
    }
}

/// Matched body weight and confidence tier returned by 2-tier stale-profile lookup.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaleBodyMatch {
    /// Historical profile key that matched (`query.key` on Tier 1 exact hits).
    pub matched_key: PortableBodyKey,
    /// Un-decayed projected weight stored in the profile.
    pub raw_weight: u64,
    /// Effective weight after applying [`StaleMatchPolicy`] confidence decay.
    pub decayed_weight: u64,
    /// Confidence tier that produced this match.
    pub confidence: MatchConfidence,
}

/// Matched conditional branch weights and confidence tier returned by 2-tier stale-profile lookup.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct StaleBranchMatch {
    pub matched_key: PortableBodyKey,
    pub taken: u64,
    pub not_taken: u64,
    pub confidence: MatchConfidence,
}

/// Aggregated per-body weight summed across all distinct [`PgoSourceBucket`]s.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectedBodyWeight {
    pub key: PortableBodyKey,
    pub weight: u64,
}

/// Aggregated per-call-site weight summed across all distinct [`PgoSourceBucket`]s.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectedCallWeight {
    pub key: PortableCallSiteKey,
    pub weight: u64,
}

/// Aggregated per-indirect-target weight summed across all distinct [`PgoSourceBucket`]s.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectedIndirectWeight {
    pub key: PortableIndirectKey,
    pub weight: u64,
}

/// Aggregated per-branch `(taken, not_taken)` counts summed across distinct [`PgoSourceBucket`]s.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProjectedBranchWeight {
    pub key: PortableBranchKey,
    pub taken: u64,
    pub not_taken: u64,
}

/// Deterministic projected PGO weights ready for `blaze-lir` / `blaze-emit` inlining and tier-up,
/// stored with zero embedded allocators.
pub struct ProjectedPortableWeights<'id> {
    brand: PhantomData<&'id mut &'id ()>,
    bodies: Vec<ProjectedBodyWeight>,
    calls: Vec<ProjectedCallWeight>,
    indirects: Vec<ProjectedIndirectWeight>,
    branches: Vec<ProjectedBranchWeight>,
    total_body_weight: u64,
    total_call_weight: u64,
}

impl<'id> ProjectedPortableWeights<'id> {
    #[inline]
    pub fn bodies(&self) -> &[ProjectedBodyWeight] {
        self.bodies.as_slice()
    }

    #[inline]
    pub fn calls(&self) -> &[ProjectedCallWeight] {
        self.calls.as_slice()
    }

    #[inline]
    pub fn indirects(&self) -> &[ProjectedIndirectWeight] {
        self.indirects.as_slice()
    }

    #[inline]
    pub fn branches(&self) -> &[ProjectedBranchWeight] {
        self.branches.as_slice()
    }

    #[inline]
    pub const fn total_body_weight(&self) -> u64 {
        self.total_body_weight
    }

    #[inline]
    pub const fn total_call_weight(&self) -> u64 {
        self.total_call_weight
    }

    /// Looks up the projected body weight of `key` (`0` if absent).
    #[inline]
    pub fn body_weight(&self, key: PortableBodyKey) -> u64 {
        match self.bodies.as_slice().binary_search_by_key(&key, |b| b.key) {
            Ok(idx) => self.bodies.as_slice().get(idx).map_or(0, |b| b.weight),
            Err(_) => 0,
        }
    }

    /// Looks up the projected call weight of `key` (`0` if absent).
    #[inline]
    pub fn call_weight(&self, key: PortableCallSiteKey) -> u64 {
        match self.calls.as_slice().binary_search_by_key(&key, |c| c.key) {
            Ok(idx) => self.calls.as_slice().get(idx).map_or(0, |c| c.weight),
            Err(_) => 0,
        }
    }

    /// Looks up the projected `(taken, not_taken)` weights of branch `key`.
    #[inline]
    pub fn branch_weight(&self, key: PortableBranchKey) -> Option<(u64, u64)> {
        let idx = self.branches.as_slice().binary_search_by_key(&key, |b| b.key).ok()?;
        let row = self.branches.as_slice().get(idx)?;
        Some((row.taken, row.not_taken))
    }

    /// Deterministic, zero-allocation 2-tier Wax/BOLT-style stale-profile body lookup:
    /// - **Tier 1 (`Exact`):** exact `(item_body_digest, cfg_shape_digest)` -> 100% weight.
    /// - **Tier 2a (`StaleShapeExact`):** matching `cfg_shape_digest` with stable `item_path_hash`
    ///   (or unambiguous unique `cfg_shape_digest` when `allow_unique_shape_fallback`) -> decayed weight.
    /// - **Tier 2b (`StaleSymbol`):** matching stable `item_path_hash` / symbol alone -> bounded decay.
    #[inline]
    pub fn match_body(
        &self,
        query: StaleBodyQuery,
        policy: StaleMatchPolicy,
        stats: &mut StaleMatchStats,
    ) -> Option<StaleBodyMatch> {
        self.match_body_with_symbol_map(query, |_| None, policy, stats)
    }

    /// Deterministic, zero-allocation 2-tier stale-profile body lookup with an optional caller-supplied
    /// historical `PortableBodyKey -> item_path_hash` mapping for disambiguating functions that
    /// share an identical `cfg_shape_digest`.
    pub fn match_body_with_symbol_map(
        &self,
        query: StaleBodyQuery,
        symbol_of_key: impl Fn(PortableBodyKey) -> Option<[u8; 32]>,
        policy: StaleMatchPolicy,
        stats: &mut StaleMatchStats,
    ) -> Option<StaleBodyMatch> {
        let bodies = self.bodies.as_slice();

        // Tier 1: exact `(item_body_digest, cfg_shape_digest)` ALWAYS wins (O(log N), 100%).
        let raw_weight = self.body_weight(query.key);
        if raw_weight > 0 {
            stats.record_hit(MatchConfidence::Exact);
            return Some(StaleBodyMatch {
                matched_key: query.key,
                raw_weight,
                decayed_weight: policy.decay_weight(raw_weight, MatchConfidence::Exact),
                confidence: MatchConfidence::Exact,
            });
        }

        let target_sym = query.item_path_hash.filter(|&s| s != [0u8; 32]);
        let has_cfg = query.key.cfg_shape_digest != [0u8; 32];

        // Tier 2a: exact CFG shape fallback (default 75% confidence decay).
        if policy.stale_shape_permille > 0 && has_cfg {
            // 2a-1: Prefer `(stable item_path_hash, exact cfg_shape_digest)`.
            if let Some(sym) = target_sym {
                let mut best: Option<ProjectedBodyWeight> = None;
                for &row in bodies {
                    if row.weight == 0 || row.key.cfg_shape_digest != query.key.cfg_shape_digest {
                        continue;
                    }
                    let same_sym =
                        row.key.item_body_digest == sym || symbol_of_key(row.key) == Some(sym);
                    if !same_sym {
                        continue;
                    }
                    let replace = match best {
                        None => true,
                        Some(prev) => {
                            row.weight > prev.weight
                                || (row.weight == prev.weight && row.key < prev.key)
                        }
                    };
                    if replace {
                        best = Some(row);
                    }
                }
                if let Some(row) = best {
                    stats.record_hit(MatchConfidence::StaleShapeExact);
                    return Some(StaleBodyMatch {
                        matched_key: row.key,
                        raw_weight: row.weight,
                        decayed_weight: policy
                            .decay_weight(row.weight, MatchConfidence::StaleShapeExact),
                        confidence: MatchConfidence::StaleShapeExact,
                    });
                }
            }

            // 2a-2: Unambiguous unique `cfg_shape_digest` fallback (never guesses on 2+ matches
            // and never crosses a conflicting known `symbol_of_key`).
            if policy.allow_unique_shape_fallback {
                let mut unique: Option<ProjectedBodyWeight> = None;
                for &row in bodies {
                    if row.weight == 0 || row.key.cfg_shape_digest != query.key.cfg_shape_digest {
                        continue;
                    }
                    if target_sym.is_some_and(|want| symbol_of_key(row.key).is_some_and(|have| have != want)) {
                        continue;
                    }
                    if unique.is_some() {
                        unique = None;
                        break;
                    }
                    unique = Some(row);
                }
                if let Some(row) = unique {
                    stats.record_hit(MatchConfidence::StaleShapeExact);
                    return Some(StaleBodyMatch {
                        matched_key: row.key,
                        raw_weight: row.weight,
                        decayed_weight: policy
                            .decay_weight(row.weight, MatchConfidence::StaleShapeExact),
                        confidence: MatchConfidence::StaleShapeExact,
                    });
                }
            }
        }

        // Tier 2b: symbol-only fallback with stronger bounded decay (default 50%).
        if policy.stale_symbol_permille > 0 {
            let sym_fallback = target_sym.unwrap_or(query.key.item_body_digest);
            if sym_fallback != [0u8; 32] {
                let mut best: Option<ProjectedBodyWeight> = None;
                for &row in bodies {
                    if row.weight == 0 {
                        continue;
                    }
                    let same_sym = row.key.item_body_digest == sym_fallback
                        || symbol_of_key(row.key) == Some(sym_fallback);
                    if !same_sym {
                        continue;
                    }
                    let replace = match best {
                        None => true,
                        Some(prev) => {
                            row.weight > prev.weight
                                || (row.weight == prev.weight && row.key < prev.key)
                        }
                    };
                    if replace {
                        best = Some(row);
                    }
                }
                if let Some(row) = best {
                    stats.record_hit(MatchConfidence::StaleSymbol);
                    return Some(StaleBodyMatch {
                        matched_key: row.key,
                        raw_weight: row.weight,
                        decayed_weight: policy
                            .decay_weight(row.weight, MatchConfidence::StaleSymbol),
                        confidence: MatchConfidence::StaleSymbol,
                    });
                }
            }
        }

        stats.record_miss();
        None
    }

    /// 2-tier stale-profile branch lookup for `(query, block_ordinal)`: matches on Tier 1 `Exact`
    /// (100%) or Tier 2a `StaleShapeExact` (decayed, safe because identical CFG shape preserves
    /// `block_ordinal` 1:1), and refuses to guess block ordinals on `StaleSymbol`.
    pub fn match_branch_with_symbol_map(
        &self,
        query: StaleBodyQuery,
        block_ordinal: u32,
        symbol_of_key: impl Fn(PortableBodyKey) -> Option<[u8; 32]>,
        policy: StaleMatchPolicy,
        stats: &mut StaleMatchStats,
    ) -> Option<StaleBranchMatch> {
        let exact_key = PortableBranchKey { body: query.key, block_ordinal };
        if let Some((taken, not_taken)) = self.branch_weight(exact_key) {
            stats.record_hit(MatchConfidence::Exact);
            return Some(StaleBranchMatch {
                matched_key: query.key,
                taken,
                not_taken,
                confidence: MatchConfidence::Exact,
            });
        }
        if policy.stale_shape_permille > 0 {
            let mut body_stats = StaleMatchStats::ZERO;
            let shape_only_policy = StaleMatchPolicy { stale_symbol_permille: 0, ..policy };
            let hit = self
                .match_body_with_symbol_map(query, symbol_of_key, shape_only_policy, &mut body_stats)
                .filter(|m| m.confidence == MatchConfidence::StaleShapeExact);
            if let Some(m) = hit {
                let key = PortableBranchKey { body: m.matched_key, block_ordinal };
                if let Some((taken, not_taken)) = self.branch_weight(key) {
                    stats.record_hit(MatchConfidence::StaleShapeExact);
                    return Some(StaleBranchMatch {
                        matched_key: m.matched_key,
                        taken: policy.decay_weight(taken, MatchConfidence::StaleShapeExact),
                        not_taken: policy.decay_weight(not_taken, MatchConfidence::StaleShapeExact),
                        confidence: MatchConfidence::StaleShapeExact,
                    });
                }
            }
        }
        stats.record_miss();
        None
    }

    /// Coarse [`PgoTier`] of `key`, matching [`table::PgoSiteTable::tier_of`] thresholds (Rule 30).
    #[inline]
    pub fn tier_of(&self, key: PortableBodyKey) -> PgoTier {
        let w = self.body_weight(key);
        if w == 0 {
            return PgoTier::Cold;
        }
        let denom = self.total_body_weight.max(self.total_call_weight).max(1);
        let ppm = w.saturating_mul(1_000_000) / denom;
        if ppm >= 10_000 || w >= 100 {
            PgoTier::Hot
        } else if ppm >= 1_000 || w >= 10 {
            PgoTier::Warm
        } else {
            PgoTier::Cold
        }
    }

    /// Consumes these projected weights, freeing all four vectors in `alloc`.
    #[inline]
    
    pub fn free(self) {
        {  {  drop(self.bodies) } };
        {  {  drop(self.calls) } };
        {  {  drop(self.indirects) } };
        {  {  drop(self.branches) } };
    }
}

/// Deterministically projects a [`PortablePgo`] lattice by summing weighted counts across
/// distinct [`PgoSourceBucket`]s for each portable key.
pub fn project_weights<'id>(
    pgo: &PortablePgo<'_>,
    weights: SourceBucketWeights
) -> Result<ProjectedPortableWeights<'id>, PortablePgoError> {
    project_iters(
        pgo.bodies().iter().copied(),
        pgo.calls().iter().copied(),
        pgo.indirects().iter().copied(),
        pgo.branches().iter().copied(),
        weights,
    )
}

/// Deterministically projects a verified zero-copy [`VerifiedPortablePgo`] directly from wire bytes.
pub fn project_verified_weights<'id>(
    pgo: &VerifiedPortablePgo<'_>,
    weights: SourceBucketWeights
) -> Result<ProjectedPortableWeights<'id>, PortablePgoError> {
    project_iters(
        pgo.bodies(),
        pgo.calls(),
        pgo.indirects(),
        pgo.branches(),
        weights,
    )
}

fn project_iters<'id>(
    body_iter: impl Iterator<Item = BodyObservation>,
    call_iter: impl Iterator<Item = CallSiteObservation>,
    indirect_iter: impl Iterator<Item = IndirectObservation>,
    branch_iter: impl Iterator<Item = BranchObservation>,
    weights: SourceBucketWeights
) -> Result<ProjectedPortableWeights<'id>, PortablePgoError> {
    let mut bodies = Vec::<ProjectedBodyWeight>::new();
    let mut total_body_weight: u64 = 0;
    for obs in body_iter {
        let w = obs.count.saturating_mul(weights.weight_for(obs.source));
        if w == 0 {
            continue;
        }
        total_body_weight = total_body_weight.saturating_add(w);
        if let Some(last) = bodies.as_mut_slice().last_mut().filter(|last| last.key == obs.key) {
            last.weight = last.weight.saturating_add(w);
        } else {
            ({
                push_row(&mut bodies, ProjectedBodyWeight { key: obs.key, weight: w })
            })?;
        }
    }

    let mut calls = Vec::<ProjectedCallWeight>::new();
    let mut total_call_weight: u64 = 0;
    for obs in call_iter {
        let w = obs.count.saturating_mul(weights.weight_for(obs.source));
        if w == 0 {
            continue;
        }
        total_call_weight = total_call_weight.saturating_add(w);
        if let Some(last) = calls.as_mut_slice().last_mut().filter(|last| last.key == obs.key) {
            last.weight = last.weight.saturating_add(w);
        } else {
            ({
                push_row(&mut calls, ProjectedCallWeight { key: obs.key, weight: w })
            })?;
        }
    }

    let mut indirects = Vec::<ProjectedIndirectWeight>::new();
    for obs in indirect_iter {
        let w = obs.count.saturating_mul(weights.weight_for(obs.source));
        if w == 0 {
            continue;
        }
        if let Some(last) = indirects.as_mut_slice().last_mut().filter(|last| last.key == obs.key) {
            last.weight = last.weight.saturating_add(w);
        } else {
            ({
                push_row(&mut indirects, ProjectedIndirectWeight { key: obs.key, weight: w })
            })?;
        }
    }

    let mut branches = Vec::<ProjectedBranchWeight>::new();
    for obs in branch_iter {
        let mult = weights.weight_for(obs.source);
        let taken = obs.taken.saturating_mul(mult);
        let not_taken = obs.not_taken.saturating_mul(mult);
        if taken == 0 && not_taken == 0 {
            continue;
        }
        if let Some(last) = branches.as_mut_slice().last_mut().filter(|last| last.key == obs.key) {
            last.taken = last.taken.saturating_add(taken);
            last.not_taken = last.not_taken.saturating_add(not_taken);
        } else {
            ({
                push_row(&mut branches, ProjectedBranchWeight { key: obs.key, taken, not_taken })
            })?;
        }
    }

    Ok(ProjectedPortableWeights {
            brand: PhantomData,
        bodies: bodies,
        calls: calls,
        indirects: indirects,
        branches: branches,
        total_body_weight,
        total_call_weight,
    })
}

// ---------------------------------------------------------------------------
// Internal canonicalization, merge, and wire helpers
// ---------------------------------------------------------------------------

#[inline]
fn alloc_vec<T>(
    cap: usize,
) -> Result<Vec<T>, PortablePgoError> {
    let Ok(rows) = ({ <Vec<_> as blaze_own::cap::TryAlloc>::try_reserved(cap) }) else {
        return Err(PortablePgoError::AllocFailure);
    };
    Ok(rows)
}

#[inline]
fn push_row<T: Copy>(rows: &mut Vec<T>, row: T) -> Result<(), PortablePgoError> {
    rows.push(row);
    Ok(())
}

#[inline]
fn combine_count(lhs: u64, rhs: u64, sum_instead_of_max: bool) -> u64 {
    if sum_instead_of_max {
        lhs.saturating_add(rhs)
    } else {
        lhs.max(rhs)
    }
}

fn canonicalize_bodies<'id>(
    raw: &[BodyObservation],
    sum_instead_of_max: bool,
    skip_sort: bool,
) -> Result<Vec<BodyObservation>, PortablePgoError> {
    let mut out = alloc_vec(raw.len())?;
    for &obs in raw {
        if obs.count > 0 {
            ({ push_row(&mut out, obs) })?;
        }
    }
    if !skip_sort {
        out.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)));
        coalesce_sorted(&mut out, |a, b| a.key == b.key && a.source == b.source, |dst, src| {
            dst.count = combine_count(dst.count, src.count, sum_instead_of_max);
        });
    }
    if out.len() > MAX_PORTABLE_BODY_OBS {
        return Err(PortablePgoError::LimitExceeded);
    }
    Ok(out)
}

fn canonicalize_calls<'id>(
    raw: &[CallSiteObservation],
    sum_instead_of_max: bool,
    skip_sort: bool,
) -> Result<Vec<CallSiteObservation>, PortablePgoError> {
    let mut out = alloc_vec(raw.len())?;
    for &obs in raw {
        if obs.count > 0 {
            ({ push_row(&mut out, obs) })?;
        }
    }
    if !skip_sort {
        out.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)));
        coalesce_sorted(&mut out, |a, b| a.key == b.key && a.source == b.source, |dst, src| {
            dst.count = combine_count(dst.count, src.count, sum_instead_of_max);
        });
    }
    if out.len() > MAX_PORTABLE_CALL_OBS {
        return Err(PortablePgoError::LimitExceeded);
    }
    Ok(out)
}

fn canonicalize_indirects<'id>(
    raw: &[IndirectObservation],
    sum_instead_of_max: bool,
    skip_sort: bool,
) -> Result<Vec<IndirectObservation>, PortablePgoError> {
    let mut out = alloc_vec(raw.len())?;
    for &obs in raw {
        if obs.count > 0 {
            ({ push_row(&mut out, obs) })?;
        }
    }
    if !skip_sort {
        out.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)));
        coalesce_sorted(&mut out, |a, b| a.key == b.key && a.source == b.source, |dst, src| {
            dst.count = combine_count(dst.count, src.count, sum_instead_of_max);
        });
    }
    if out.len() > MAX_PORTABLE_INDIRECT_OBS {
        return Err(PortablePgoError::LimitExceeded);
    }
    Ok(out)
}

fn canonicalize_branches<'id>(
    raw: &[BranchObservation],
    sum_instead_of_max: bool,
    skip_sort: bool,
) -> Result<Vec<BranchObservation>, PortablePgoError> {
    let mut out = alloc_vec(raw.len())?;
    for &obs in raw {
        if obs.taken > 0 || obs.not_taken > 0 {
            ({ push_row(&mut out, obs) })?;
        }
    }
    if !skip_sort {
        out.sort_unstable_by(|a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)));
        coalesce_sorted(&mut out, |a, b| a.key == b.key && a.source == b.source, |dst, src| {
            dst.taken = combine_count(dst.taken, src.taken, sum_instead_of_max);
            dst.not_taken = combine_count(dst.not_taken, src.not_taken, sum_instead_of_max);
        });
    }
    if out.len() > MAX_PORTABLE_BRANCH_OBS {
        return Err(PortablePgoError::LimitExceeded);
    }
    Ok(out)
}

fn coalesce_sorted<T: Copy>(
    vec: &mut Vec<T>,
    same_key: impl Fn(&T, &T) -> bool,
    merge: impl Fn(&mut T, &T),
) {
    let slice = vec.as_mut_slice();
    let len = slice.len();
    if len <= 1 {
        return;
    }
    let mut write: usize = 1;
    let mut read: usize = 1;
    while read < len {
        let Some(cur) = slice.get(read).copied() else {
            break;
        };
        let prev_idx = write - 1;
        let is_same = slice.get(prev_idx).is_some_and(|prev| same_key(prev, &cur));
        if is_same {
            if let Some(prev) = slice.get_mut(prev_idx) {
                merge(prev, &cur);
            }
        } else {
            if write != read {
                if let Some(dst) = slice.get_mut(write) {
                    *dst = cur;
                }
            }
            write += 1;
        }
        read += 1;
    }
    vec.truncate(write);
}

fn join_sorted<'id, T: Copy>(
    lhs: &[T],
    rhs: &[T],
    cap_limit: usize,
    cmp_key: impl Fn(&T, &T) -> Ordering,
    merge: impl Fn(T, T) -> T,
) -> Result<Vec<T>, PortablePgoError> {
    let max_out = lhs.len().saturating_add(rhs.len()).min(cap_limit);
    let mut out = alloc_vec(max_out)?;
    let mut i: usize = 0;
    let mut j: usize = 0;
    while let (Some(&a), Some(&b)) = (lhs.get(i), rhs.get(j)) {
        if out.len() >= cap_limit {
            return Err(PortablePgoError::LimitExceeded);
        }
        match cmp_key(&a, &b) {
            Ordering::Less => {
                ({ push_row(&mut out, a) })?;
                i += 1;
            }
            Ordering::Greater => {
                ({ push_row(&mut out, b) })?;
                j += 1;
            }
            Ordering::Equal => {
                ({ push_row(&mut out, merge(a, b)) })?;
                i += 1;
                j += 1;
            }
        }
    }
    while let Some(&a) = lhs.get(i) {
        if out.len() >= cap_limit {
            return Err(PortablePgoError::LimitExceeded);
        }
        ({ push_row(&mut out, a) })?;
        i += 1;
    }
    while let Some(&b) = rhs.get(j) {
        if out.len() >= cap_limit {
            return Err(PortablePgoError::LimitExceeded);
        }
        ({ push_row(&mut out, b) })?;
        j += 1;
    }
    Ok(out)
}

fn join_bodies<'id>(
    lhs: &[BodyObservation],
    rhs: &[BodyObservation],
    sum_instead_of_max: bool,
) -> Result<Vec<BodyObservation>, PortablePgoError> {
    join_sorted(
        lhs,
        rhs,
        MAX_PORTABLE_BODY_OBS,
        |a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)),
        |a, b| BodyObservation {
            key: a.key,
            source: a.source,
            count: combine_count(a.count, b.count, sum_instead_of_max),
        },
    )
}

fn join_calls<'id>(
    lhs: &[CallSiteObservation],
    rhs: &[CallSiteObservation],
    sum_instead_of_max: bool,
) -> Result<Vec<CallSiteObservation>, PortablePgoError> {
    join_sorted(
        lhs,
        rhs,
        MAX_PORTABLE_CALL_OBS,
        |a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)),
        |a, b| CallSiteObservation {
            key: a.key,
            source: a.source,
            count: combine_count(a.count, b.count, sum_instead_of_max),
        },
    )
}

fn join_indirects<'id>(
    lhs: &[IndirectObservation],
    rhs: &[IndirectObservation],
    sum_instead_of_max: bool,
) -> Result<Vec<IndirectObservation>, PortablePgoError> {
    join_sorted(
        lhs,
        rhs,
        MAX_PORTABLE_INDIRECT_OBS,
        |a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)),
        |a, b| IndirectObservation {
            key: a.key,
            source: a.source,
            count: combine_count(a.count, b.count, sum_instead_of_max),
        },
    )
}

fn join_branches<'id>(
    lhs: &[BranchObservation],
    rhs: &[BranchObservation],
    sum_instead_of_max: bool,
) -> Result<Vec<BranchObservation>, PortablePgoError> {
    join_sorted(
        lhs,
        rhs,
        MAX_PORTABLE_BRANCH_OBS,
        |a, b| a.key.cmp(&b.key).then_with(|| a.source.cmp(&b.source)),
        |a, b| BranchObservation {
            key: a.key,
            source: a.source,
            taken: combine_count(a.taken, b.taken, sum_instead_of_max),
            not_taken: combine_count(a.not_taken, b.not_taken, sum_instead_of_max),
        },
    )
}

fn compute_wire_len(
    body_count: usize,
    call_count: usize,
    indirect_count: usize,
    branch_count: usize,
) -> Result<usize, PortablePgoError> {
    let b = body_count
        .checked_mul(BODY_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let c = call_count
        .checked_mul(CALL_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let i = indirect_count
        .checked_mul(INDIRECT_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    let br = branch_count
        .checked_mul(BRANCH_OBS_WIRE_SIZE)
        .ok_or(PortablePgoError::LengthMismatch)?;
    PORTABLE_PGO_HEADER_SIZE
        .checked_add(b)
        .and_then(|n| n.checked_add(c))
        .and_then(|n| n.checked_add(i))
        .and_then(|n| n.checked_add(br))
        .and_then(|n| n.checked_add(PORTABLE_PGO_TRAILER_SIZE))
        .ok_or(PortablePgoError::LengthMismatch)
}

#[inline]
fn push_bytes(
    out: &mut Vec<u8>,
    bytes: &[u8]
) -> Result<(), PortablePgoError> {
    let Ok(()) = out.try_extend_from_slice(bytes) else {
        return Err(PortablePgoError::AllocFailure);
    };
    Ok(())
}

#[inline]
fn push_body_key(
    out: &mut Vec<u8>,
    key: PortableBodyKey
) -> Result<(), PortablePgoError> {
    push_bytes(out, &key.item_body_digest)?;
    push_bytes(out, &key.cfg_shape_digest)
}

#[inline]
fn push_source_bucket(
    out: &mut Vec<u8>,
    source: PgoSourceBucket
) -> Result<(), PortablePgoError> {
    push_bytes(out, &[source.tag(), 0, 0, 0])?;
    push_bytes(out, &source.id().to_le_bytes())
}

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Result<u32, PortablePgoError> {
    let end = offset.checked_add(4).ok_or(PortablePgoError::TooShort)?;
    let slice = bytes.get(offset..end).ok_or(PortablePgoError::TooShort)?;
    let Ok(arr) = <[u8; 4]>::try_from(slice) else {
        return Err(PortablePgoError::TooShort);
    };
    Ok(u32::from_le_bytes(arr))
}

#[inline]
fn read_u64_le(bytes: &[u8], offset: usize) -> Result<u64, PortablePgoError> {
    let end = offset.checked_add(8).ok_or(PortablePgoError::TooShort)?;
    let slice = bytes.get(offset..end).ok_or(PortablePgoError::TooShort)?;
    let Ok(arr) = <[u8; 8]>::try_from(slice) else {
        return Err(PortablePgoError::TooShort);
    };
    Ok(u64::from_le_bytes(arr))
}

#[inline]
fn read_array_32(bytes: &[u8], offset: usize) -> Result<[u8; 32], PortablePgoError> {
    let end = offset.checked_add(32).ok_or(PortablePgoError::TooShort)?;
    let slice = bytes.get(offset..end).ok_or(PortablePgoError::TooShort)?;
    let Ok(arr) = <[u8; 32]>::try_from(slice) else {
        return Err(PortablePgoError::TooShort);
    };
    Ok(arr)
}

#[inline]
fn check_zero_bytes(bytes: &[u8], offset: usize, len: usize) -> Result<(), PortablePgoError> {
    let end = offset.checked_add(len).ok_or(PortablePgoError::TooShort)?;
    let slice = bytes.get(offset..end).ok_or(PortablePgoError::TooShort)?;
    if slice.iter().all(|&b| b == 0) {
        Ok(())
    } else {
        Err(PortablePgoError::NonZeroReserved)
    }
}

#[inline]
fn read_body_key(bytes: &[u8], offset: usize) -> Result<PortableBodyKey, PortablePgoError> {
    let item_body_digest = read_array_32(bytes, offset)?;
    let cfg_offset = offset.checked_add(32).ok_or(PortablePgoError::TooShort)?;
    let cfg_shape_digest = read_array_32(bytes, cfg_offset)?;
    Ok(PortableBodyKey { item_body_digest, cfg_shape_digest })
}

#[inline]
fn read_source_bucket(bytes: &[u8], offset: usize) -> Result<PgoSourceBucket, PortablePgoError> {
    let tag = *bytes.get(offset).ok_or(PortablePgoError::TooShort)?;
    let pad_offset = offset.checked_add(1).ok_or(PortablePgoError::TooShort)?;
    check_zero_bytes(bytes, pad_offset, 3)?;
    let id_offset = offset.checked_add(4).ok_or(PortablePgoError::TooShort)?;
    let id = read_u32_le(bytes, id_offset)?;
    PgoSourceBucket::from_parts(tag, id)
}

#[inline]
fn decode_body_row(chunk: &[u8]) -> Result<BodyObservation, PortablePgoError> {
    let key = read_body_key(chunk, 0)?;
    let source = read_source_bucket(chunk, 64)?;
    let count = read_u64_le(chunk, 72)?;
    Ok(BodyObservation { key, source, count })
}

#[inline]
fn decode_call_row(chunk: &[u8]) -> Result<CallSiteObservation, PortablePgoError> {
    let caller = read_body_key(chunk, 0)?;
    let site_ordinal = read_u32_le(chunk, 64)?;
    check_zero_bytes(chunk, 68, 4)?;
    let callee = read_body_key(chunk, 72)?;
    let source = read_source_bucket(chunk, 136)?;
    let count = read_u64_le(chunk, 144)?;
    Ok(CallSiteObservation {
        key: PortableCallSiteKey { caller, site_ordinal, callee },
        source,
        count,
    })
}

#[inline]
fn decode_indirect_row(chunk: &[u8]) -> Result<IndirectObservation, PortablePgoError> {
    let caller = read_body_key(chunk, 0)?;
    let site_ordinal = read_u32_le(chunk, 64)?;
    check_zero_bytes(chunk, 68, 4)?;
    let target = read_body_key(chunk, 72)?;
    let source = read_source_bucket(chunk, 136)?;
    let count = read_u64_le(chunk, 144)?;
    Ok(IndirectObservation {
        key: PortableIndirectKey { caller, site_ordinal, target },
        source,
        count,
    })
}

#[inline]
fn decode_branch_row(chunk: &[u8]) -> Result<BranchObservation, PortablePgoError> {
    let body = read_body_key(chunk, 0)?;
    let block_ordinal = read_u32_le(chunk, 64)?;
    check_zero_bytes(chunk, 68, 4)?;
    let source = read_source_bucket(chunk, 72)?;
    let taken = read_u64_le(chunk, 80)?;
    let not_taken = read_u64_le(chunk, 88)?;
    Ok(BranchObservation {
        key: PortableBranchKey { body, block_ordinal },
        source,
        taken,
        not_taken,
    })
}

/// Constant-time 32-byte digest equality (zero early-exit branch on secret/digest bytes).
#[inline]
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    core::hint::black_box(diff) == 0
}
