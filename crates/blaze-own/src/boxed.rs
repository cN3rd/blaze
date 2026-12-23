//! [`Box`]: std's owned value in an allocator the caller names (Phase 5 option A,
//! docs/plan/design/allocator-model.md): `alloc::boxed::Box<T, A>`, the arena kept as `A`. The
//! arena box's functions std lacks are [`BoxCompat`] and [`try_box_in`].

use core::{alloc::Allocator, marker::Tuple, ptr};

use crate::{AllocFailure, cap::VecInCompat, make::CloneIn, vec::{Refused, Vec}};

/// An owned value in `A`: std's.
pub type Box<T, A> = alloc::boxed::Box<T, A>;

/// `value` boxed in `alloc`, or the value back with why `alloc` refused its block.
pub fn try_box_in<T, A: Allocator>(value: T, alloc: A) -> Result<Box<T, A>, Refused<T>> {
    let mut slot = match Box::try_new_uninit_in(alloc) {
        Ok(slot) => slot,
        Err(_) => {
            let why = crate::AllocFailure::Refused { what: core::any::type_name::<T>(), layout: core::alloc::Layout::new::<T>() };
            return Err(Refused { value, why });
        }
    };
    slot.write(value);
    // SAFETY: written just above.
    Ok(unsafe { slot.assume_init() })
}

/// The arena box's functions std's `Box` lacks.
pub trait BoxCompat<T: ?Sized, A: Allocator>: Sized {
    /// Gives up the value for as long as the bump arena lives; nothing is dropped or freed.
    fn into_bump_ref<'a>(b: Self) -> &'a mut T
    where
        A: crate::BumpAlloc + 'a;
    /// Leaks a `'static`-backed box for the rest of the process.
    fn leak_static(b: Self) -> &'static mut T
    where
        A: 'static;
    /// A deep copy in another allocator.
    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Box<T::In, B>, AllocFailure>
    where
        T: CloneIn<B> + Sized;
    /// [`BoxCompat::try_clone_in`], panicking with the [`AllocFailure`].
    #[track_caller]
    fn clone_in<B: Allocator + Clone>(&self, alloc: B) -> Box<T::In, B>
    where
        T: CloneIn<B> + Sized,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => crate::error::fail(failure),
        }
    }
}

impl<T: ?Sized, A: Allocator> BoxCompat<T, A> for Box<T, A> {
    fn into_bump_ref<'a>(b: Self) -> &'a mut T
    where
        A: crate::BumpAlloc + 'a,
    {
        let (mut ptr, alloc) = Box::into_non_null_with_allocator(b);
        core::mem::forget(alloc);
        // SAFETY: `A: BumpAlloc + 'a` keeps the value alive for `'a`, reclaimed in bulk; nothing
        // else aliases `ptr`.
        unsafe { ptr.as_mut() }
    }

    fn leak_static(b: Self) -> &'static mut T
    where
        A: 'static,
    {
        let (mut ptr, alloc) = Box::into_non_null_with_allocator(b);
        core::mem::forget(alloc);
        // SAFETY: the box and its allocator are forgotten, so the value lives for `'static`.
        unsafe { ptr.as_mut() }
    }

    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Box<T::In, B>, AllocFailure>
    where
        T: CloneIn<B> + Sized,
    {
        let copy = (**self).try_clone_in(alloc.clone())?;
        try_box_in(copy, alloc).map_err(|refused| refused.why)
    }
}

/// The arena boxed slice's functions std's `Box<[T], A>` lacks.
pub trait BoxSliceCompat<T, A: Allocator>: Sized {
    /// Clones of `values` in `alloc`.
    fn from_slice_in(values: &[T], alloc: A) -> Self
    where
        T: Clone;
    /// The values as a vector over the same block.
    fn into_vec(b: Self) -> Vec<T, A>;
    /// A deep copy in another allocator.
    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Box<[T::In], B>, AllocFailure>
    where
        T: CloneIn<B>;
    /// [`BoxSliceCompat::try_clone_in`], panicking with the [`AllocFailure`].
    #[track_caller]
    fn clone_in<B: Allocator + Clone>(&self, alloc: B) -> Box<[T::In], B>
    where
        T: CloneIn<B>,
    {
        match self.try_clone_in(alloc) {
            Ok(copy) => copy,
            Err(failure) => crate::error::fail(failure),
        }
    }
}

impl<T, A: Allocator> BoxSliceCompat<T, A> for Box<[T], A> {
    fn from_slice_in(values: &[T], alloc: A) -> Self
    where
        T: Clone,
    {
        <Vec<T, A> as VecInCompat<T, A>>::from_slice_in(values, alloc).into_boxed_slice()
    }

    fn into_vec(b: Self) -> Vec<T, A> {
        <[T]>::into_vec(b)
    }

    fn try_clone_in<B: Allocator + Clone>(&self, alloc: B) -> Result<Box<[T::In], B>, AllocFailure>
    where
        T: CloneIn<B>,
    {
        // The vector's room is exactly the length, so the box's shrink is a no-op.
        Ok(crate::vec::clone_slice_in(&self[..], alloc)?.into_boxed_slice())
    }
}

/// A closure that can be called once in place: the primitive under a boxed one-shot closure
/// (see the module). Every sized `FnOnce` has it; `dyn CallOnce<Args, Output = R>` is the
/// unsized form a [`Box`] holds.
pub trait CallOnce<Args: Tuple>: FnOnce<Args> {
    /// Calls the closure, moving it out of its place.
    ///
    /// # Safety
    ///
    /// `*self` is moved-from after: never used or dropped again (its memory may be freed).
    unsafe fn call_once_in_place(&mut self, args: Args) -> Self::Output;
}

impl<Args: Tuple, F: FnOnce<Args>> CallOnce<Args> for F {
    /// # Safety
    /// The caller must treat the closure as moved out even if the call unwinds.
    unsafe fn call_once_in_place(&mut self, args: Args) -> F::Output {
        // SAFETY: the place is moved-from after (the caller's promise), so this is its one move.
        let closure = unsafe { ptr::read(self) };
        closure.call_once(args)
    }
}
