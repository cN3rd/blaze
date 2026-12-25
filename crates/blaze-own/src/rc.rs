//! [`Rc`] and [`Weak`]: std's counted shared value on one thread in an allocator the caller names
//! (Phase 5 option A): `alloc::rc::Rc<T, A>`, the arena kept as `A`. See [`crate::arc`].

use core::alloc::Allocator;

use crate::vec::Refused;

/// A counted shared value in `A`, on one thread: std's.
pub type Rc<T, A> = alloc::rc::Rc<T, A>;
/// A weak handle to an [`Rc`]'s value: std's.
pub type Weak<T, A> = alloc::rc::Weak<T, A>;

/// `value` shared in `alloc`, or the value back with why `alloc` refused its block.
pub fn try_rc_in<T, A: Allocator>(value: T, alloc: A) -> Result<Rc<T, A>, Refused<T>> {
    let mut slot = match Rc::try_new_uninit_in(alloc) {
        Ok(slot) => slot,
        Err(_) => {
            let why = crate::AllocFailure::Refused { what: core::any::type_name::<T>(), layout: core::alloc::Layout::new::<T>() };
            return Err(Refused { value, why });
        }
    };
    match Rc::get_mut(&mut slot) {
        Some(uninit) => {
            uninit.write(value);
        }
        None => unreachable!("a fresh Rc has one owner"),
    }
    // SAFETY: written just above.
    Ok(unsafe { slot.assume_init() })
}
