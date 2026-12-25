//! RAII for capability containers. The linear representation stays allocator-free.

use core::{
    borrow::Borrow,
    fmt,
    hash::{Hash, Hasher},
    marker::PhantomData,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
};

use super::{
    Arc, BTreeMap, BTreeSet, BitCol, Box, BucketWriter, Buckets, FlatMap, FlatSet, Heap4,
    Lists, Packed, RawBuf, Rc, SharedSegs, SmallTagCol, Soa, String, StringIdx, ThinArc,
    ThinStr, Vec, VecDeque, VecIdx,
};
use crate::{
    Alloc, DropWith, LenIdx, MayDangleDropWith, Pack, SharedAlloc,
    soa::{CloneColumns, ColumnAt, Columns},
};

mod private {
    pub trait Sealed {}
    impl Sealed for crate::Alloc<'_> {}
    impl Sealed for crate::SharedAlloc<'_> {}
}

/// A retained handle whose copies always identify the same allocator.
pub trait OwnerAlloc: private::Sealed + Copy {
    fn handle(&self) -> Alloc<'_>;
}

impl OwnerAlloc for Alloc<'_> {
    fn handle(&self) -> Alloc<'_> {
        *self
    }
}

impl OwnerAlloc for SharedAlloc<'_> {
    fn handle(&self) -> Alloc<'_> {
        self.local()
    }
}

/// An owner that retains the live allocator through teardown. Send and Sync
/// follow both fields automatically. Use [`SharedOwned`] for a shared allocator.
///
/// Only the outer container receives `DropWith`. Its elements, boxed value or
/// row fields must support ordinary drop glue. For nested containers, use
/// [`OwnedVec`], [`OwnedBox`] or [`OwnedSoa`] in place of bare linear handles.
/// Each nested owner runs its own teardown with its retained allocator.
///
/// The marker restores the ownership edge hidden by ManuallyDrop. In particular
/// element destructors that access references still require live referents.
///
/// ```compile_fail,E0597
/// use blaze_own::{Alloc, OwnedVec};
/// struct Read<'n>(&'n str);
/// impl Drop for Read<'_> {
///     fn drop(&mut self) { assert!(!self.0.is_empty()); }
/// }
/// fn reject(a: Alloc<'_>) {
///     let mut owner = OwnedVec::new_in(a);
///     {
///         let text = String::from("temporary");
///         owner.push_in(Read(&text));
///     }
/// }
/// ```
///
/// ```compile_fail,E0597
/// use blaze_own::{Alloc, OwnedBox};
/// struct Read<'n>(&'n str);
/// impl Drop for Read<'_> {
///     fn drop(&mut self) { assert!(!self.0.is_empty()); }
/// }
/// fn reject(a: Alloc<'_>) {
///     let owner;
///     {
///         let text = String::from("temporary");
///         owner = OwnedBox::new_in(Read(&text), a);
///     }
/// }
/// ```
///
/// ```compile_fail,E0597
/// use blaze_own::{Alloc, OwnedSoa};
/// struct Read<'n>(&'n str);
/// impl Drop for Read<'_> {
///     fn drop(&mut self) { assert!(!self.0.is_empty()); }
/// }
/// fn reject(a: Alloc<'_>) {
///     let mut owner = OwnedSoa::new_in(a);
///     {
///         let text = String::from("temporary");
///         owner.push_in((Read(&text), 0u8));
///     }
/// }
/// ```
pub struct Owner<T, A: OwnerAlloc> {
    value: ManuallyDrop<T>,
    alloc: A,
    _owns: PhantomData<T>,
}

pub type Owned<'a, T> = Owner<T, Alloc<'a>>;
pub type SharedOwned<'a, T> = Owner<T, SharedAlloc<'a>>;
/// A vector on the global heap: std's (it frees itself; no owner is needed).
pub type OwnedVec<'a, T> = Vec<T>;
pub type OwnedBox<'a, T> = Owned<'a, Box<T>>;
pub type OwnedSoa<'a, C> = Owned<'a, Soa<C>>;
/// A string on the global heap: std's.
pub type OwnedString<'a> = String;

impl<T, A: OwnerAlloc> Owner<T, A> {
    /// Adopt an existing linear owner.
    ///
    /// # Safety
    /// All backing allocations must belong to `alloc` and remain live through
    /// teardown. Any aliases must respect that pairing and thread affinity.
    /// For custom handles, all safe operations on the targets of `Deref` and
    /// `DerefMut` must preserve this pairing, including swaps of mutable targets.
    /// Payloads dropped by ordinary drop glue must have no outstanding linear
    /// obligations that require separate contextual teardown.
    pub unsafe fn from_parts( value: T, alloc: A) -> Self {
        Self { value: ManuallyDrop::new(value), alloc, _owns: PhantomData }
    }

    pub fn allocator(&self) -> &A {
        &self.alloc
    }

    /// Borrow the linear handle directly.
    ///
    /// # Safety
    /// Use this owner's exact allocator for any backing storage added through
    /// the borrow, including segments allocated by an appender. Keep that
    /// allocator live until all derived handles (including shares) have been
    /// torn down with it, and respect its thread affinity throughout.
    ///
    /// ```compile_fail,E0133
    /// use blaze_own::OwnedBox;
    /// fn reject(owner: &OwnedBox<'_, u32>) {
    ///     let _handle = owner.as_inner();
    /// }
    /// ```
    pub unsafe fn as_inner(&self) -> &T {
        &self.value
    }

    /// Resume linear ownership without retaining the allocator.
    ///
    /// # Safety
    /// The caller must keep the backing allocator live until the returned
    /// value and all its aliases are torn down with that exact allocator.
    /// Respect its thread affinity and use it for all backing storage changes.
    ///
    /// ```compile_fail,E0133
    /// use blaze_own::{OwnedBox, cap};
    /// fn reject(owner: OwnedBox<'_, u32>) -> cap::Box<u32> {
    ///     owner.into_inner()
    /// }
    /// ```
    
    pub unsafe fn into_inner(self) -> T {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: self is consumed and its destructor suppressed. A is Copy.
        unsafe { ManuallyDrop::take(&mut this.value) }
    }
}

// SAFETY: A stays live. T's contract permits moving it into contextual teardown
// after non-dropping borrows expire. PhantomData<T> preserves all transitive
// drop obligations. The value is taken once even when teardown unwinds.
unsafe impl<#[may_dangle] T, A: OwnerAlloc> Drop for Owner<T, A> {
    fn drop(&mut self) {
        // SAFETY: into_inner suppresses Drop and this is the only other take.
        let value = unsafe { ManuallyDrop::take(&mut self.value) };
        drop(value);
    }
}

// Expose the contents for mutation, never an &mut to the unbranded owner.
// Swapping two bare containers would detach both from their allocators.
impl<T: Deref, A: OwnerAlloc> Deref for Owner<T, A> {
    type Target = T::Target;

    fn deref(&self) -> &Self::Target {
        T::deref(&self.value)
    }
}

impl<T: DerefMut, A: OwnerAlloc> DerefMut for Owner<T, A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        T::deref_mut(&mut self.value)
    }
}

impl<C: Columns, A: OwnerAlloc> Deref for Owner<Soa<C>, A> {
    type Target = Soa<C>;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T, A: OwnerAlloc> PartialEq for Owner<T, A>
where
    Self: Deref,
    <Self as Deref>::Target: PartialEq,
{
    fn eq(&self, other: &Self) -> bool {
        self.deref() == other.deref()
    }
}

impl<T, A: OwnerAlloc> Eq for Owner<T, A>
where
    Self: Deref,
    <Self as Deref>::Target: Eq,
{}

impl<T, A: OwnerAlloc> Hash for Owner<T, A>
where
    Self: Deref,
    <Self as Deref>::Target: Hash,
{
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.deref().hash(state);
    }
}

impl<T, A: OwnerAlloc> fmt::Debug for Owner<T, A>
where
    Self: Deref,
    <Self as Deref>::Target: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.deref(), f)
    }
}

impl<T, A: OwnerAlloc> Owner<Box<T>, A> {
    pub fn new_in(value: T, provider: A) -> Self {
        { let alloc = provider.handle();
            // SAFETY: the retained handle supplied this allocation.
            unsafe { Self::from_parts(Box::new(value, alloc), provider) }
        }
    }
}

impl<T: Clone, A: OwnerAlloc> Clone for Owner<Box<T>, A> {
    fn clone(&self) -> Self {
        Self::new_in((**self).clone(), self.alloc)
    }
}

impl<C: Columns, A: OwnerAlloc> Owner<Soa<C>, A> {
    pub fn new_in(alloc: A) -> Self {
        // SAFETY: the empty slab owns no allocation.
        unsafe { Self::from_parts(Soa::new(), alloc) }
    }

    pub fn push_in(&mut self, row: C) {
        { let alloc = self.alloc.handle(); self.value.push(row, alloc); }
    }

    pub fn column_mut<const I: usize>(&mut self) -> &mut [<C as ColumnAt<I>>::T]
    where
        C: ColumnAt<I>,
    {
        self.value.column_mut::<I>()
    }

    pub fn columns_mut(&mut self) -> C::SlicesMut<'_> {
        self.value.columns_mut()
    }
}

impl<C: CloneColumns, A: OwnerAlloc> Clone for Owner<Soa<C>, A> {
    fn clone(&self) -> Self {
        { let alloc = self.alloc.handle();
            // SAFETY: the clone was allocated with this same handle.
            unsafe { Self::from_parts(self.value.clone_in(alloc), self.alloc) }
        }
    }
}

