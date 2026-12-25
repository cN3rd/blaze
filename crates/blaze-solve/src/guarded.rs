use blaze_own::{Alloc, DropWith, LinearGuard};

// Keep the allocator lifetime covariant and the teardown callback out of caller signatures.
pub(crate) type Guarded<'a, T> = (T, Alloc<'a>);

pub(crate) fn guard<'a, T>(
     value: T,
    alloc: Alloc<'a>,
) -> Guarded<'a, T> {
    fn release<T>( (value, alloc): (T, Alloc<'_>)) {
        drop(value);
    }
    let release_fn: for<'b> fn((T, Alloc<'b>)) = release::<T>;
    (value, alloc)
}
