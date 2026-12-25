//! Scoped cleanup for ZIR owners that still need allocator-aware teardown.
use core::ops::{Deref, DerefMut};

use blaze_own::cap::{String, Vec};
use blaze_own::{Alloc, DropWith, LinearGuard, SharedAlloc};

// A stored fn((T, Alloc<'a>)) would make both borrows invariant. This zero-sized
// callback lets LinearGuard own the pair without preventing shorter parser borrows.
pub(crate) struct Release;

impl<A, T> FnOnce<((T, A),)> for Release {
    type Output = ();

    extern "rust-call" fn call_once(self,  args: ((T, A),)) {
        let ((value, alloc),) = args;
        drop(value);
    }
}

/// A capability-backed result released through its original allocator on drop.
pub struct Scoped<T, A, const MUT: bool = true> {
    inner: (T, A),
}

pub(crate) type Guarded<'a, T, const MUT: bool = true> = Scoped<T, Alloc<'a>, MUT>;
pub(crate) type Storage<'a, T> = (T, Alloc<'a>);

pub(crate) fn storage<A, T>(
     value: T, alloc: A,
) -> (T, A) {
    (value, alloc)
}

pub(crate) fn guard<A, T>( value: T, alloc: A) -> Scoped<T, A> {
    Scoped { inner: storage(value, alloc) }
}

/// Keep the original prefix on both failure and unwind.
pub(crate) fn try_append<E>(
    out: &mut String, append: impl FnOnce(&mut String) -> Result<(), E>,
) -> Result<(), E> {
    let prefix = out.len();
    struct Rollback<'a> {
        out: &'a mut String,
        prefix: usize,
        committed: bool,
    }
    impl Drop for Rollback<'_> {
        fn drop(&mut self) {
            if !self.committed {
                self.out.truncate(self.prefix);
            }
        }
    }
    let mut rollback = Rollback { out, prefix, committed: false };
    append(rollback.out)?;
    rollback.committed = true;
    Ok(())
}

pub(crate) fn vector<T>(_alloc: Alloc<'_>) -> Vec<T> {
    Vec::<T>::new()
}

pub(crate) fn string(_alloc: Alloc<'_>) -> String {
    String::new()
}

impl<'a, T> Guarded<'a, T, true> {
    pub(crate) fn alloc(&self) -> Alloc<'a> {
        self.inner.1
    }

    // Never expose a mutable container independently of its teardown allocator.
    pub(crate) fn freeze( self) -> crate::Guarded<'a, T> {
        Scoped { inner: self.inner }
    }
}

impl<T, A, const MUT: bool> Scoped<T, A, MUT> {
    pub(crate) fn value_mut(&mut self) -> &mut T {
        &mut self.inner.0
    }
}

impl<T, A, const MUT: bool> Deref for Scoped<T, A, MUT> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner.0
    }
}

impl<T, A: Copy> Scoped<T, A> {
    pub(crate) fn into_inner( self) -> T {
        self.inner.0
    }
}

impl<T, A> DerefMut for Scoped<T, A> {
    fn deref_mut(&mut self) -> &mut T {
        self.value_mut()
    }
}

/// A worker buffer carrying a shared grant for its callers' allocator-aware operations.
pub(crate) struct SharedVec<'a, T> {
    value: Vec<T>,
    alloc: SharedAlloc<'a>,
}

impl<'a, T: Copy> SharedVec<'a, T> {
    pub(crate) fn copy_from(slice: &[T], shared: SharedAlloc<'a>) -> Self {
        { 
            Self { value: <[_]>::to_vec(slice), alloc: shared }
        }
    }

    pub(crate) fn push(&mut self, value: T) {
        { 
            self.value.push(value);
        }
    }

    pub(crate) fn into_local( mut self) -> Vec<T> {
        core::mem::replace(&mut self.value, Vec::new())
    }
}

impl<T> Drop for SharedVec<'_, T> {
    fn drop(&mut self) {
        drop(core::mem::replace(&mut self.value, Vec::new()));
    }
}
