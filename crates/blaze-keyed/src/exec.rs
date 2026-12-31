//! Who makes a record: the executor, the driver's second policy type parameter
//! (`Driver<M: Memo, X: Executor>`), static like the memo.
//!
//! A task is an action: a plain value of (kind, key, the records it may read). The task's code is
//! handed only its inputs, and the same code runs on a local worker or on a remote one that has only those records. Results are
//! records, filed in the store (remotely: returned as segments, not one object per record).
//!
//! The rule of where an action runs is the driver's, not the executor's
//! ([`crate::driver::stays_local`]): a key task, and every task of a request whose misses are
//! under [`LOCAL_TASKS`], run locally, because a round trip costs more than the task; a cold
//! fan-out goes remote in batches.

use blaze_ids::ContentId;

use crate::kind::{Key, Kind, Tag};

/// Under this many tasks a request runs all of them locally: the edit loop never waits on the
/// network.
pub const LOCAL_TASKS: u32 = 64;

/// One record, by kind and key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct RecordRef {
    pub tag: Tag,
    pub key: ContentId,
}

impl RecordRef {
    pub fn of<K: Kind>(key: &Key<K>) -> RecordRef {
        RecordRef { tag: K::TAG, key: key.id() }
    }
}

/// What to make: the record of `made`, from exactly `inputs` (sorted).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Action<'a> {
    pub made: RecordRef,
    pub inputs: &'a [RecordRef],
}

#[cfg(test)]
#[test]
fn a_verified_segment_cannot_substitute_another_action_input() {
    use crate::{kind::Body, proof, record};
    use blaze_format::Aligned;

    let key = Key::<Body>::from_id(ContentId([1; 32]));
    let other = Key::<Body>::from_id(ContentId([2; 32]));
    let bytes = Aligned::copy_from(&record::write_traced(&key, &[], &[], b"input"));
    let wrong = Aligned::copy_from(&record::write_traced(&other, &[], &[], b"other"));
    proof::scope(|snap| {
        let input = proof::hit(snap, key, &bytes).unwrap().holds();
        assert!(matches!(
            record::open(&wrong[..], &input.key()),
            Err(record::RecordError::Key { .. })
        ));
    });
}

/// Who runs actions: a policy. Static: the driver is monomorphized per executor, and nothing is
/// checked per action but the driver's own placement rule.
pub trait Executor {
    const NAME: &'static str;
    /// Whether actions may leave the machine: false folds every placement branch away.
    const REMOTE: bool;

    /// Actions that may be in flight at once.
    fn capacity(&self) -> u32;
}

/// The local pool: actions run on this machine's workers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Local {
    pub workers: u32,
}

impl Executor for Local {
    const NAME: &'static str = "local";
    const REMOTE: bool = false;

    fn capacity(&self) -> u32 {
        self.workers.max(1)
    }
}
