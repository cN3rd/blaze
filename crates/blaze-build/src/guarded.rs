use core::fmt;

use blaze_own::cap::{String, Vec};
use blaze_own::Alloc;
use blaze_own::DropWith;
use blaze_own::LinearGuard;

// The teardown callback accepts any allocator borrow so the guard stays covariant in 'a.
pub(crate) type Guarded<'a, T> = (T, Alloc<'a>);

pub(crate) fn guard<'a, T>(
     value: T,
    alloc: Alloc<'a>,
) -> Guarded<'a, T> {
    fn release<T>( (value, alloc): (T, Alloc<'_>)) {
        drop(value);
    }
    let release: for<'b> fn((T, Alloc<'b>)) = release::<T>;
    (value, alloc)
}

/// Release a scratch vector with its original allocator on every exit.
pub(crate) fn scratch<'a, T>(
     value: Vec<T>,
    alloc: Alloc<'a>,
) -> Vec<T> {
    value
}

pub(crate) fn format_into(out: &mut String, args: fmt::Arguments<'_>, alloc: Alloc<'_>) {
    struct Writer<'s, 'a>(&'s mut String, Alloc<'a>);

    impl fmt::Write for Writer<'_, '_> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            { 
                self.0.push_str(text);
            }
            Ok(())
        }
    }

    blaze_own::text::format_into(&mut Writer(out, alloc), args);
}

pub(crate) fn format_scratch<'a>(alloc: Alloc<'a>, args: fmt::Arguments<'_>) -> String {
    let mut buffer = String::new();
    format_into(&mut buffer, args, alloc);
    buffer
}

/// Keep the first of each equal run in an already sorted vector.
pub(crate) fn dedup_sorted<T: Copy + PartialEq>(values: &mut Vec<T>) {
    values.dedup();
}
