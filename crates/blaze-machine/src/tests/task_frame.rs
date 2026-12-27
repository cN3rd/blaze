//! Cross-thread frame moves and DMA cancellation drain simulation.

use crate::{TaskFrame, must_err, must_ok};

#[test]
fn misrouted_dma_can_still_drain_the_owner() {
    let mut owner = TaskFrame::new(1u8, 2u8);
    let mut other = TaskFrame::new((), ());
    let ticket = must_ok(owner.start_dma());
    let peer = must_ok(other.start_dma());
    assert_eq!(peer.id(), ticket.id());
    let returned = must_err(other.try_complete_dma(ticket));
    assert_eq!(other.in_flight_dma(), 1);
    assert_eq!(owner.state(), Some(&2));
    assert_eq!(must_err(owner.try_parts()).in_flight_dma, 1);
    assert_eq!(must_err(owner.try_parts_mut()).in_flight_dma, 1);
    must_ok(other.try_complete_dma(peer));
    must_ok(owner.try_complete_dma(returned));
    assert_eq!(must_ok(owner.try_parts()), (&1, &2));
}

#[test]
fn task_frame_moves_across_threads_without_pin() {
    fn assert_send_and_unpin<T: Send + Unpin>(v: T) -> T {
        v
    }

    let frame = assert_send_and_unpin(TaskFrame::new([0u8; 256], 41u64));

    // Move `TaskFrame` by value into a `Send + Unpin` job: proves cross-thread transferability
    // with zero `Pin` and zero OS threads in unit tests (decision D72).
    let moved_job = assert_send_and_unpin(move || {
        let (mut inline, state) = must_ok(frame.try_into_parts());
        inline[..2].copy_from_slice(&[1, 2]);
        assert_eq!(&inline[..2], &[1, 2]);
        state + 1
    });
    assert_eq!(moved_job(), 42);
}

#[test]
fn drained_frame_drops_state_before_its_arena() {
    use core::cell::Cell;

    struct Witness<'a>(&'a Cell<u8>, u8);
    impl Drop for Witness<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() * 10 + self.1);
        }
    }
    let order = Cell::new(0);
    let mut frame = TaskFrame::new(Witness(&order, 2), Witness(&order, 1));
    let ticket = must_ok(frame.start_dma());
    must_ok(frame.try_complete_dma(ticket));
    assert_eq!(order.get(), 0);
    drop(frame);
    assert_eq!(order.get(), 12);
}

#[test]
fn busy_frame_refuses_mutable_access_to_the_arena() {
    let mut frame = TaskFrame::new(1u8, ());
    let ticket = must_ok(frame.start_dma());
    assert_eq!(must_err(frame.try_parts_mut()).in_flight_dma, 1);
    must_ok(frame.try_complete_dma(ticket));
    let (arena, _) = must_ok(frame.try_parts_mut());
    *arena = 2;
    assert_eq!(must_ok(frame.try_into_parts()), (2, ()));
}

#[test]
fn task_frame_dma_cancellation_drain_invariant() {
    let mut frame = TaskFrame::new(0u32, ());
    let first = must_ok(frame.start_dma());
    let second = must_ok(frame.start_dma());
    assert_eq!(must_err(frame.try_reset(|epoch| *epoch += 1)).in_flight_dma, 2);
    must_ok(frame.try_complete_dma(second));
    assert_eq!(must_err(frame.try_reset(|epoch| *epoch += 1)).in_flight_dma, 1);
    must_ok(frame.try_complete_dma(first));
    must_ok(frame.try_reset(|epoch| *epoch += 1));
    assert_eq!(must_ok(frame.try_into_parts()), (1, ()));
}
