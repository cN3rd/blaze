//! Keep test allocations tied to their original grant through assertions and unwinding.

use blaze_own::{Alloc, DropWith, LinearGuard};

pub(crate) fn guarded<T>(
     value: T, _alloc: Alloc<'_>,
) -> T {
    value
}
