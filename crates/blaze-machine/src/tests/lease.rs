//! Kernel provided-buffer ring and linear lease return.

use crate::{
    BufferRing, DriveError, DriveOpts, Handler, LeaseError, LeasedBuf, Machine, ReturnBuf,
    RingBufId, RingGroupId, Turn, drive, must_err, must_ok,
};

#[test]
fn zero_word_and_partial_word_rings_respect_capacity_on_discard() {
    {
        let group = RingGroupId(7);
        let mut empty = must_ok(BufferRing::<0>::with_words(group, 0));
        assert_eq!(must_err(empty.acquire_for_rx(0)), LeaseError::RingEmpty);
        let mut ring = must_ok(BufferRing::<2>::with_words(group, 65));
        let live: [LeasedBuf; 65] = core::array::from_fn(|index| {
            let lease = must_ok(ring.acquire_for_rx(u32::MAX));
            assert_eq!(usize::from(lease.buf_id().0), index);
            lease
        });
        assert_eq!(must_err(ring.acquire_for_rx(1)), LeaseError::RingEmpty);
        for lease in live {
            must_ok(ring.discard(lease.into_return()));
        }
        assert_eq!(ring.verify_drained(), Ok(()));
    }
}

enum ReturnLeaseMachine {
    Start(LeasedBuf),
    Waiting,
}

impl Machine for ReturnLeaseMachine {
    type Req = ReturnBuf;
    type Out = ();
    type Err = LeaseError;

    fn start(self, _cx: &mut ()) -> Turn<Self, Self::Req, Self::Out, Self::Err> {
        match self {
            ReturnLeaseMachine::Start(lease) => Turn::Ask {
                request: lease.into_return(),
                next: ReturnLeaseMachine::Waiting,
            },
            ReturnLeaseMachine::Waiting => unreachable!("start called on Waiting state"),
        }
    }

    fn resume(
        self,
        answer: Result<(), LeaseError>,
        _cx: &mut (),
    ) -> Turn<Self, Self::Req, Self::Out, Self::Err> {
        match self {
            ReturnLeaseMachine::Start(lease) => Turn::Ask {
                request: lease.into_return(),
                next: ReturnLeaseMachine::Waiting,
            },
            ReturnLeaseMachine::Waiting => match answer {
                Ok(()) => Turn::Done(()),
                Err(err) => Turn::Fail(err),
            },
        }
    }
}

#[test]
fn buffer_ring_lease_acquire_return() {
    {
        let group = RingGroupId(3);
        assert_eq!(
            must_err(BufferRing::new(group, 513)),
            LeaseError::CapacityExceeded { requested: 513, max: 512 }
        );
        let mut ring = must_ok(BufferRing::new(group, 2));
        assert_eq!(ring.group(), group);
        assert_eq!(ring.capacity(), 2);
        assert_eq!(ring.outstanding(), 0);
        assert_eq!(ring.available(), 2);
        assert_eq!(ring.verify_drained(), Ok(()));

        // Acquire both slots from the 2-buffer ring.
        let b0 = must_ok(ring.acquire_for_rx(128));
        let b1 = must_ok(ring.acquire_for_rx(256));
        assert_eq!(b0.group(), group);
        assert_eq!(b0.len(), 128);
        assert!(!b0.is_empty());
        assert_eq!(b1.len(), 256);
        assert_ne!(b0.buf_id(), b1.buf_id());
        assert!(ring.is_in_flight(b0.buf_id()));
        assert!(ring.is_in_flight(b1.buf_id()));
        assert_eq!(ring.outstanding(), 2);
        assert_eq!(ring.available(), 0);

        // Third acquire refuses cleanly with `RingEmpty`.
        match ring.acquire_for_rx(64) {
            Err(LeaseError::RingEmpty) => {}
            Err(other) => panic!("expected RingEmpty, got {other:?}"),
            Ok(unexpected) => {
                assert_eq!(ring.release(unexpected.into_return()), Ok(()));
                panic!("expected RingEmpty, acquired unexpected lease");
            }
        }

        // Leak check catches outstanding leases.
        assert_eq!(ring.verify_drained(), Err(LeaseError::LeakedLeases { outstanding: 2 }));

        // Return `b0` cleanly.
        let id0 = b0.buf_id();
        assert_eq!(ring.release(ReturnBuf::new(b0)), Ok(()));
        assert!(!ring.is_in_flight(id0));
        assert_eq!(ring.outstanding(), 1);
        assert_eq!(ring.verify_drained(), Err(LeaseError::LeakedLeases { outstanding: 1 }));

        // Double-return is caught by `release`.
        let ring_id = ring.ring_id();
        let dup1 = LeasedBuf::new_for_ring(ring_id, group, id0, 128);
        assert_eq!(
            ring.release(ReturnBuf::new(dup1)),
            Err(LeaseError::AlreadyReturned { buf_id: id0 })
        );

        // Out-of-range buffer id, mismatched ring group, and foreign ring id are refused.
        let oob = LeasedBuf::new_for_ring(ring_id, group, RingBufId(2), 64);
        assert_eq!(
            ring.release(ReturnBuf::new(oob)),
            Err(LeaseError::InvalidBufId { buf_id: RingBufId(2) })
        );
        let wrong_group = LeasedBuf::new_for_ring(ring_id, RingGroupId(9), id0, 64);
        assert_eq!(
            ring.release(ReturnBuf::new(wrong_group)),
            Err(LeaseError::InvalidBufId { buf_id: id0 })
        );
        let mut peer_ring = must_ok(BufferRing::new(group, 2));
        let peer_lease = must_ok(peer_ring.acquire_for_rx(32));
        let peer_id = peer_lease.buf_id();
        assert_eq!(
            ring.release(ReturnBuf::new(peer_lease)),
            Err(LeaseError::InvalidBufId { buf_id: peer_id })
        );

        // Re-acquire the freed slot and return it via `ReturnBuf` as a `Machine` request.
        let b2 = must_ok(ring.acquire_for_rx(96));
        assert_eq!(b2.buf_id(), id0);
        assert_eq!(ring.outstanding(), 2);
        let driven = drive(
            &mut ring,
            &mut (),
            ReturnLeaseMachine::Start(b2),
            DriveOpts { max_steps: 4 },
        );
        assert_eq!(driven, Ok(()));
        assert_eq!(ring.outstanding(), 1);

        // Return the last live lease and verify the ring is completely drained.
        assert_eq!(ring.release(b1.into_return()), Ok(()));
        assert_eq!(ring.outstanding(), 0);
        assert_eq!(ring.verify_drained(), Ok(()));

        // A rejected request still owns its lease even before submission.
        let pending = must_ok(ring.acquire_for_rx(96));
        let rejected = drive(
            &mut ring,
            &mut (),
            ReturnLeaseMachine::Start(pending),
            DriveOpts { max_steps: 0 },
        );
        assert_eq!(rejected, Err(DriveError::StepBudgetExhausted { max_steps: 0 }));
        assert_eq!(ring.verify_drained(), Ok(()));
    }
}
