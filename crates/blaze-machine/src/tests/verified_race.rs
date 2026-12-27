//! Stackless verified races and linear transfer handles.

use crate::{CancelReason, GraceBudget, HandleSlot, Race, RaceSlot, RaceVerdict, Stopped};

struct ReplicaTransferBranch {
    handle: crate::TransferHandle<u64>,
    valid: bool,
}

impl crate::RaceBranch for ReplicaTransferBranch {
    type Output = (u64, bool);
    type Error = ();
    type CancelReceipt = crate::CancelledTransfer<u64>;

    fn poll_step(self, _now_us: u64) -> crate::BranchStep<Self, Self::Output, Self::Error> {
        crate::BranchStep::Candidate((self.handle.commit(), self.valid))
    }

    fn cancel_linear(self, stopped: Stopped, now_us: u64) -> Self::CancelReceipt {
        self.handle.cancel(stopped.reason, now_us)
    }
}

#[test]
fn verified_race_rejects_invalid_candidate_and_cancels_loser_at_winner_time() {
    let first = ReplicaTransferBranch {
        handle: crate::TransferHandle::open(10, HandleSlot(0), 0xAA),
        valid: false,
    };
    let second = ReplicaTransferBranch {
        handle: crate::TransferHandle::open(20, HandleSlot(1), 0xBB),
        valid: true,
    };
    let verdict = Race::new(first, second).into_verified(GraceBudget::DEFAULT).drive_schedule(
        &[(RaceSlot::First, 100), (RaceSlot::Second, 101)],
        |&(_, valid)| valid,
        |&(_, valid)| valid,
        2,
    );
    assert!(matches!(
        verdict,
        RaceVerdict::SecondWon {
            winner: (0xBB, true),
            loser_cancel: None,
            verified_at_us: 101,
            loser_cancelled_at_us: None,
            ..
        }
    ));

    let first = ReplicaTransferBranch {
        handle: crate::TransferHandle::open(11, HandleSlot(0), 0xAA),
        valid: true,
    };
    let second = ReplicaTransferBranch {
        handle: crate::TransferHandle::open(21, HandleSlot(1), 0xBB),
        valid: true,
    };
    let verdict = Race::new(first, second).into_verified(GraceBudget::DEFAULT).drive_schedule(
        &[(RaceSlot::First, 123)],
        |&(_, valid)| valid,
        |&(_, valid)| valid,
        1,
    );
    match verdict {
        RaceVerdict::FirstWon {
            loser_cancel: Some(receipt),
            verified_at_us: 123,
            loser_cancelled_at_us: Some(123),
            ..
        } => {
            assert_eq!(receipt.handle_id, 21);
            assert_eq!(receipt.reason, CancelReason::Cancelled);
            assert_eq!(receipt.cancelled_at_us, 123);
        }
        _ => panic!("winner must cancel the still-live loser at verification time"),
    }
}
