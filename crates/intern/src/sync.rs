//! The synchronization types of [`crate::arena`] and the stores of [`crate::intern`] and
//! [`crate::intern_slice`]: std's atomics and `parking_lot`'s mutex, or the model checker's
//! in a model build (docs/plan/design/model-checker.md, "The switch").

#[cfg(not(blaze_check))]
pub(crate) use parking_lot::{Mutex, MutexGuard};
#[cfg(not(blaze_check))]
pub(crate) use core::sync::atomic;
#[cfg(not(blaze_check))]
pub(crate) use std::sync::OnceLock;

#[cfg(blaze_check)]
pub(crate) use blaze_check::sync::{OnceLock, atomic, lot::MutexGuard as MutexGuard};

/// The model checker's mutex for scheduling the same critical sections.
#[cfg(blaze_check)]
pub(crate) struct Mutex<T>(blaze_check::sync::lot::Mutex<T>);

#[cfg(blaze_check)]
impl<T> Mutex<T> {
    pub(crate) const fn new(value: T) -> Mutex<T> {
        Mutex(blaze_check::sync::lot::Mutex::new(value))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, T> {
        self.0.lock()
    }
}
