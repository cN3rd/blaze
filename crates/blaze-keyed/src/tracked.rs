//! Tracked reads, grain-typed linear key proofs, and grain-gated store writes.
//!
//! Every read of an external fact during a tracked computation passes through [`Tracked::read`] or
//! [`Tracked::read_fallible`], folding `(fact_tag, fact_key, answer_digest)` into a domain-separated
//! BLAKE3 [`Hasher`]. Closing the session with [`Tracked::seal`] yields an unforgeable,
//! snapshot-branded, linear [`KeyProof<'s, G>`]:
//!
//! - **Sealed grain hierarchy** ([`Grain`]): separates item-level body and macro grains
//!   from whole-bundle artifacts ([`BundleGrain`]).
//! - **Linear consumption**: [`KeyProof`] is neither `Copy` nor `Clone`; callers explicitly
//!   discard it on an error or hole path.
//! - **Explicit coarse keys** (`#[blaze::coarse_key]`): [`CoarseDigest`] marks digests that
//!   deliberately aggregate inputs coarser than a single item.

#![forbid(unsafe_code)]

use core::{fmt, marker::PhantomData};

use blaze_ids::{ContentId, Hasher};

use crate::proof::Snapshot;

mod sealed {
    pub trait Sealed {}
}

/// The compilation grain a [`Tracked`] session records reads for.
///
/// Sealed so only blaze's own grain tokens exist.
pub trait Grain: sealed::Sealed + Copy + 'static {
    /// BLAKE3 domain string separating this grain's read digests and keys from every other grain.
    const DOMAIN: &'static str;
    /// `true` for item-level grains ([`BodyGrain`], [`MacroGrain`]); `false` for
    /// [`BundleGrain`].
    const IS_ITEM: bool;
}

/// Grain for item bodies (functions, consts, statics).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyGrain;

/// Grain for macro invocations and expansions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MacroGrain;

/// Coarse grain for bundle-level artifacts.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BundleGrain;

impl sealed::Sealed for BodyGrain {}
impl sealed::Sealed for MacroGrain {}
#[cfg(test)]
impl sealed::Sealed for BundleGrain {}

impl Grain for BodyGrain {
    const DOMAIN: &'static str = "blaze-keyed tracked body 1";
    const IS_ITEM: bool = true;
}

impl Grain for MacroGrain {
    const DOMAIN: &'static str = "blaze-keyed tracked macro 1";
    const IS_ITEM: bool = true;
}

#[cfg(test)]
impl Grain for BundleGrain {
    const DOMAIN: &'static str = "blaze-keyed tracked bundle 1";
    const IS_ITEM: bool = false;
}

/// Explicit opt-in wrapper for a digest that intentionally aggregates inputs coarser than one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CoarseDigest(ContentId);

impl CoarseDigest {
    #[inline]
    pub const fn new(id: ContentId) -> Self {
        Self(id)
    }

    #[inline]
    pub const fn as_content_id(self) -> ContentId {
        self.0
    }
}

/// Linear, snapshot-branded proof that every fact read while computing an artifact of grain `G`
/// was folded into [`reads_digest`](Self::reads_digest) and [`key`](Self::key).
///
/// Constructible only by [`Tracked::seal`], non-`Copy` and non-`Clone`, and marked
/// `` so callers must consume it via [`TrackedStore::put_item`],
/// [`TrackedStore::put_bundle`], or [`KeyProof::discard`].
#[derive(Debug)]
pub struct KeyProof<'s, G: Grain> {
    brand: PhantomData<fn(&'s ()) -> &'s ()>,
    _grain: PhantomData<G>,
    key: ContentId,
    reads_digest: ContentId,
    read_count: u32,
}

impl<'s, G: Grain> KeyProof<'s, G> {
    /// Final key covering `(G::DOMAIN, subject, reads_digest, read_count)`.
    #[inline]
    pub const fn key(&self) -> ContentId {
        self.key
    }

    /// Domain-separated digest of the subject and every recorded `(fact_tag, fact_key, answer_digest)`.
    #[inline]
    pub const fn reads_digest(&self) -> ContentId {
        self.reads_digest
    }

    /// Number of tracked reads recorded before sealing.
    #[inline]
    pub const fn read_count(&self) -> u32 {
        self.read_count
    }

    /// Explicitly abandons this proof on an error or hole path without writing to a store.
    #[inline]
    pub fn discard(self) {
        let Self { brand: _, _grain: _, key: _, reads_digest: _, read_count: _ } = self;
    }
}

/// A failed source lookup or a read that cannot fit in the key's count field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError<E> {
    Source(E),
    CountOverflow,
}

/// Tracked read recorder for a single computation of grain `G` inside snapshot `'s`.
pub struct Tracked<'s, 'a, G: Grain, S: ?Sized> {
    snap: Snapshot<'s>,
    source: &'a S,
    subject: ContentId,
    hasher: Hasher,
    reads: u32,
    _grain: PhantomData<G>,
}

impl<G: Grain, S: ?Sized> fmt::Debug for Tracked<'_, '_, G, S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tracked").field("domain", &G::DOMAIN).field("reads", &self.reads).finish()
    }
}

impl<'s, 'a, G: Grain, S: ?Sized> Tracked<'s, 'a, G, S> {
    /// Starts a tracked read session for `subject` under grain `G`, seeding the read hasher with
    /// `G::DOMAIN` and `subject.0`.
    pub fn new(snap: Snapshot<'s>, source: &'a S, subject: ContentId) -> Self {
        let mut hasher = Hasher::new(G::DOMAIN);
        hasher.update(&subject.0);
        Self { snap, source, subject, hasher, reads: 0, _grain: PhantomData }
    }

    /// The snapshot brand this session belongs to.
    #[inline]
    pub const fn snap(&self) -> Snapshot<'s> {
        self.snap
    }

    /// Number of reads recorded so far.
    #[inline]
    pub const fn read_count(&self) -> u32 {
        self.reads
    }

    /// Executes an infallible read against `source`, folding `(fact_tag, fact_key, answer_digest)`
    /// into the session hasher and returning the read value.
    ///
    /// Panics if the session already contains `u32::MAX` reads. Use [`Self::read_fallible`]
    /// when the caller cannot bound the number of reads.
    pub fn read<R>(
        &mut self,
        fact_tag: u16,
        fact_key: ContentId,
        f: impl FnOnce(&'a S) -> (R, ContentId),
    ) -> R {
        assert!(self.reads < u32::MAX, "tracked read count overflowed u32");
        let (value, answer_digest) = f(self.source);
        self.record_read(self.reads + 1, fact_tag, fact_key, answer_digest);
        value
    }

    /// Checks the read budget before calling `f`. A rejected read or a source error
    /// leaves both the digest and the count unchanged.
    pub fn read_fallible<R, E>(
        &mut self,
        fact_tag: u16,
        fact_key: ContentId,
        f: impl FnOnce(&'a S) -> Result<(R, ContentId), E>,
    ) -> Result<R, ReadError<E>> {
        let next = self.reads.checked_add(1).ok_or(ReadError::CountOverflow)?;
        let (value, answer_digest) = f(self.source).map_err(ReadError::Source)?;
        self.record_read(next, fact_tag, fact_key, answer_digest);
        Ok(value)
    }

    /// Seals this tracked session into an unforgeable linear [`KeyProof<'s, G>`].
    ///
    /// Finishes `reads_digest` and hashes `(G::DOMAIN, subject, reads_digest, reads.to_le_bytes())`
    /// into the proof's `key`.
    pub fn seal(self, subject: ContentId) -> KeyProof<'s, G> {
        assert_eq!(self.subject, subject, "tracked subject changed before sealing");
        let reads_digest = self.hasher.finish();
        let mut key_hasher = Hasher::new(G::DOMAIN);
        key_hasher.update(&subject.0).update(&reads_digest.0).update(&self.reads.to_le_bytes());
        let key = key_hasher.finish();
        KeyProof {
            brand: PhantomData,
            _grain: PhantomData,
            key,
            reads_digest,
            read_count: self.reads,
        }
    }

    #[inline]
    fn record_read(
        &mut self,
        next: u32,
        fact_tag: u16,
        fact_key: ContentId,
        answer_digest: ContentId,
    ) {
        self.hasher.update(&fact_tag.to_le_bytes()).update(&fact_key.0).update(&answer_digest.0);
        self.reads = next;
    }
}

#[cfg(test)]
mod tests {
    use blaze_ids::ContentId;

    use crate::{
        proof::scope,
        tracked::{BodyGrain, BundleGrain, CoarseDigest, Grain, MacroGrain, ReadError, Tracked},
    };

    struct StubSource {
        answer_a: u32,
        answer_b: u32,
    }

    fn cid(label: &[u8]) -> ContentId {
        ContentId::of("blaze-keyed tracked test 1", label)
    }

    fn run_sample<G: Grain>(
        subject: ContentId,
        tag_a: u16,
        key_a: ContentId,
        ans_a: ContentId,
        tag_b: u16,
        key_b: ContentId,
        ans_b: ContentId,
    ) -> (ContentId, ContentId, u32) {
        let src = StubSource { answer_a: 11, answer_b: 29 };
        scope(|snap| {
            let mut tracked = Tracked::<'_, '_, G, StubSource>::new(snap, &src, subject);
            let a = tracked.read(tag_a, key_a, |s| (s.answer_a, ans_a));
            let b = tracked.read(tag_b, key_b, |s| (s.answer_b, ans_b));
            assert_eq!(a + b, 40);
            assert_eq!(tracked.read_count(), 2);
            let proof = tracked.seal(subject);
            let out = (proof.key(), proof.reads_digest(), proof.read_count());
            proof.discard();
            out
        })
    }

    #[test]
    #[should_panic(expected = "tracked subject changed before sealing")]
    fn a_session_cannot_seal_another_subject() {
        scope(|snap| {
            let tracked = Tracked::<BodyGrain, ()>::new(snap, &(), cid(b"first"));
            tracked.seal(cid(b"second")).discard();
        });
    }

    #[test]
    fn overflow_leaves_the_read_digest_unchanged() {
        scope(|snap| {
            let mut tracked = Tracked::<BodyGrain, ()>::new(snap, &(), cid(b"subject"));
            tracked.reads = u32::MAX;
            let before = tracked.hasher.finish();
            let result =
                tracked.read_fallible(1, cid(b"fact"), |_| Ok::<_, ()>(((), cid(b"answer"))));
            assert_eq!(result, Err(ReadError::CountOverflow));
            assert_eq!(tracked.hasher.finish(), before);
            assert_eq!(tracked.read_count(), u32::MAX);
        });
    }

    #[test]
    #[should_panic(expected = "tracked read count overflowed u32")]
    fn infallible_read_cannot_return_an_untracked_answer() {
        scope(|snap| {
            let mut tracked = Tracked::<BodyGrain, ()>::new(snap, &(), cid(b"subject"));
            tracked.reads = u32::MAX;
            tracked.read(1, cid(b"fact"), |_| ((), cid(b"answer")));
        });
    }

    #[test]
    fn deterministic_reads_digest_and_key_for_all_grains() {
        assert!(BodyGrain::IS_ITEM);
        assert!(MacroGrain::IS_ITEM);
        assert!(!BundleGrain::IS_ITEM);

        let subject = cid(b"subject");
        let key_a = cid(b"fact-a");
        let ans_a = cid(b"ans-a");
        let key_b = cid(b"fact-b");
        let ans_b = cid(b"ans-b");

        let body1 = run_sample::<BodyGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        let body2 = run_sample::<BodyGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        assert_eq!(body1, body2);
        assert_eq!(body1.2, 2);

        let mac1 = run_sample::<MacroGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        let mac2 = run_sample::<MacroGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        assert_eq!(mac1, mac2);

        let bun1 = run_sample::<BundleGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        let bun2 = run_sample::<BundleGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        assert_eq!(bun1, bun2);

        let all = [body1, mac1, bun1];
        for (i, left) in all.iter().enumerate() {
            for right in &all[i + 1..] {
                assert_ne!(left.0, right.0, "distinct grains must produce distinct keys");
                assert_ne!(left.1, right.1, "distinct grains must produce distinct reads_digests");
            }
        }
    }

    #[test]
    fn sensitive_to_subject_fact_tag_fact_key_answer_digest_and_grain() {
        let subject = cid(b"subject");
        let key_a = cid(b"fact-a");
        let ans_a = cid(b"ans-a");
        let key_b = cid(b"fact-b");
        let ans_b = cid(b"ans-b");

        let base = run_sample::<BodyGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);

        let diff_subject =
            run_sample::<BodyGrain>(cid(b"other-subject"), 1, key_a, ans_a, 2, key_b, ans_b);
        assert_ne!(base.0, diff_subject.0);
        assert_ne!(base.1, diff_subject.1);

        let diff_tag = run_sample::<BodyGrain>(subject, 9, key_a, ans_a, 2, key_b, ans_b);
        assert_ne!(base.0, diff_tag.0);
        assert_ne!(base.1, diff_tag.1);

        let diff_fact_key =
            run_sample::<BodyGrain>(subject, 1, cid(b"other-fact-a"), ans_a, 2, key_b, ans_b);
        assert_ne!(base.0, diff_fact_key.0);
        assert_ne!(base.1, diff_fact_key.1);

        let diff_answer =
            run_sample::<BodyGrain>(subject, 1, key_a, cid(b"other-ans-a"), 2, key_b, ans_b);
        assert_ne!(base.0, diff_answer.0);
        assert_ne!(base.1, diff_answer.1);

        let macro_same_reads = run_sample::<MacroGrain>(subject, 1, key_a, ans_a, 2, key_b, ans_b);
        assert_ne!(base.0, macro_same_reads.0);
        assert_ne!(base.1, macro_same_reads.1);

        let swapped_order = run_sample::<BodyGrain>(subject, 2, key_b, ans_b, 1, key_a, ans_a);
        assert_ne!(base.0, swapped_order.0);
        assert_ne!(base.1, swapped_order.1);
    }

    #[test]
    fn read_fallible_records_on_ok_and_skips_on_err() {
        let src = StubSource { answer_a: 7, answer_b: 13 };
        let subject = cid(b"fallible");
        let fk = cid(b"fk");
        let ans = cid(b"ans");

        scope(|snap| {
            let mut tracked = Tracked::<'_, '_, MacroGrain, StubSource>::new(snap, &src, subject);
            let err: Result<u32, ReadError<&'static str>> =
                tracked.read_fallible(3, fk, |_| Err("missing fact"));
            assert_eq!(err, Err(ReadError::Source("missing fact")));
            assert_eq!(tracked.read_count(), 0);

            let ok: Result<u32, ReadError<&'static str>> =
                tracked.read_fallible(3, fk, |s| Ok((s.answer_a, ans)));
            assert_eq!(ok, Ok(7));
            assert_eq!(tracked.read_count(), 1);

            let proof = tracked.seal(subject);
            assert_eq!(proof.read_count(), 1);
            proof.discard();
        });
    }

    #[test]
    fn discard_and_coarse_digest() {
        let src = StubSource { answer_a: 99, answer_b: 0 };
        let subject = cid(b"abandoned");
        let coarse = CoarseDigest::new(subject);
        assert_eq!(coarse.as_content_id(), subject);

        scope(|snap| {
            let mut tracked = Tracked::<'_, '_, BodyGrain, StubSource>::new(snap, &src, subject);
            let _ = tracked.snap();
            let val = tracked.read(1, cid(b"k"), |s| (s.answer_a, cid(b"v")));
            assert_eq!(val, 99);
            let proof = tracked.seal(subject);
            assert_eq!(proof.read_count(), 1);
            // Explicit abandonment path on error / hole without touching any store.
            proof.discard();
        });
    }
}
