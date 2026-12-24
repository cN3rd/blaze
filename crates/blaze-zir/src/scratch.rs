//! Scoped cleanup for ZIR owners that still need allocator-aware teardown.
use core::ops::{Deref, DerefMut};

use blaze_own::cap::{String, Vec};
use blaze_own::{Alloc, DropWith, LinearGuard, SharedAlloc};

// A stored fn((T, Alloc<'a>)) would make both borrows invariant. This zero-sized
// callback lets LinearGuard own the pair without preventing shorter parser borrows.
pub(crate) struct Release;

impl<A, T: DropWith<A>> FnOnce<((T, A),)> for Release {
    type Output = ();

    extern "rust-call" fn call_once(self, #[blaze::consumes] args: ((T, A),)) {
        let ((value, alloc),) = args;
        value.drop_with(alloc);
    }
}

/// A capability-backed result released through its original allocator on drop.
pub struct Scoped<T: DropWith<A>, A, const MUT: bool = true> {
    inner: LinearGuard<(T, A), Release>,
}

pub(crate) type Guarded<'a, T, const MUT: bool = true> = Scoped<T, Alloc<'a>, MUT>;
pub(crate) type Storage<'a, T> = LinearGuard<(T, Alloc<'a>), Release>;

pub(crate) fn storage<A, T: DropWith<A>>(
    #[blaze::consumes] value: T, alloc: A,
) -> LinearGuard<(T, A), Release> {
    LinearGuard::new((value, alloc), Release)
}

pub(crate) fn guard<A, T: DropWith<A>>(#[blaze::consumes] value: T, alloc: A) -> Scoped<T, A> {
    Scoped { inner: storage(value, alloc) }
}

/// Keep the original prefix on both failure and unwind.
pub(crate) fn try_append<E>(
    out: &mut String, append: impl FnOnce(&mut String) -> Result<(), E>,
) -> Result<(), E> {
    let prefix = out.len();
    let mut rollback = LinearGuard::new(out, move |buf: &mut String| buf.truncate(prefix));
    append(&mut **rollback)?;
    LinearGuard::dismiss(rollback);
    Ok(())
}

pub(crate) fn vector<T>(_alloc: Alloc<'_>) -> Vec<T> {
    Vec::<T>::new()
}

pub(crate) fn string(_alloc: Alloc<'_>) -> String {
    String::new()
}

impl<'a, T: DropWith<Alloc<'a>>> Guarded<'a, T, true> {
    pub(crate) fn alloc(&self) -> Alloc<'a> {
        self.inner.1
    }

    // Never expose a mutable container independently of its teardown allocator.
    pub(crate) fn freeze(#[blaze::consumes] self) -> crate::Guarded<'a, T> {
        Scoped { inner: self.inner }
    }
}

impl<T: DropWith<A>, A, const MUT: bool> Scoped<T, A, MUT> {
    pub(crate) fn value_mut(&mut self) -> &mut T {
        &mut self.inner.0
    }
}

impl<T: DropWith<A>, A, const MUT: bool> Deref for Scoped<T, A, MUT> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner.0
    }
}

impl<T: DropWith<A>, A: Copy> Scoped<T, A> {
    pub(crate) fn into_inner(#[blaze::consumes] self) -> T {
        LinearGuard::dismiss(self.inner).0
    }
}

impl<T: DropWith<A>, A> DerefMut for Scoped<T, A> {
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

    pub(crate) fn into_local(#[blaze::consumes] mut self) -> Vec<T> {
        blaze_own::replace_linear(&mut self.value, Vec::new())
    }
}

impl<T> Drop for SharedVec<'_, T> {
    fn drop(&mut self) {
        drop(blaze_own::replace_linear(&mut self.value, Vec::new()));
    }
}
