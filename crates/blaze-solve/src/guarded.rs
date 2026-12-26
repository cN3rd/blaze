use blaze_own::Alloc;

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
