//! [`Arc`] and [`Weak`]: std's atomically counted shared value in an allocator the caller names
//! (Phase 5 option A, docs/plan/design/allocator-model.md): `alloc::sync::Arc<T, A>`, the arena
//! kept as `A`. What the arena `Arc` had that std's lacks is [`crate::cap::SharedSliceIn`],
//! [`crate::cap::SharedStrIn`] and [`try_arc_in`].

use core::alloc::Allocator;

use crate::vec::Refused;

/// An atomically counted shared value in `A`: std's.
pub type Arc<T, A> = alloc::sync::Arc<T, A>;
/// A weak handle to an [`Arc`]'s value: std's.
pub type Weak<T, A> = alloc::sync::Weak<T, A>;

/// `value` shared in `alloc`, or the value back with why `alloc` refused its block.
pub fn try_arc_in<T, A: Allocator>(value: T, alloc: A) -> Result<Arc<T, A>, Refused<T>> {
    let mut slot = match Arc::try_new_uninit_in(alloc) {
        Ok(slot) => slot,
        Err(_) => {
            let why = crate::AllocFailure::Refused { what: core::any::type_name::<T>(), layout: core::alloc::Layout::new::<T>() };
            return Err(Refused { value, why });
        }
    };
    match Arc::get_mut(&mut slot) {
        Some(uninit) => {
            uninit.write(value);
        }
        None => unreachable!("a fresh Arc has one owner"),
    }
    // SAFETY: written just above.
    Ok(unsafe { slot.assume_init() })
}

/// Offset after a sized header for a value with a valid layout alignment.
/// Both the header size and the padding are at most isize::MAX, so their sum fits.
pub(crate) const fn header_offset(header: usize, align: usize) -> usize {
    header + (header.wrapping_neg() & (align - 1))
}
