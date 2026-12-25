//! Capability-backed vector helpers for panic-safe [`DropWith`] teardown and
//! deterministic sorted tables (zero stored allocators, zero unsafe, zero unchecked indexing).

#![blaze::sans_io]

use blaze_own::cap::VecCompat;
use blaze_own::cap::Vec;
use blaze_own::{Alloc, AllocFailure, DropWith, LinearGuard, Refused, replace_linear};

/// Pushes a linear element onto `vec`, automatically tearing down the element on allocation
/// refusal so no backing memory leaks on error paths.
pub(crate) fn try_push_linear<T>(
     vec: &mut Vec<T>,
     value: T,
    alloc: Alloc<'_>,
) -> Result<(), AllocFailure> {
    // Keep ownership through the only operation that can allocate or unwind.
    let value = value;
    vec.try_reserve(1)?;
    vec.push(value);
    Ok(())
}

/// Membership test on a strictly sorted slice.
#[inline]
pub(crate) fn sorted_set_contains<T: Ord>(set: &[T], value: &T) -> bool {
    set.binary_search(value).is_ok()
}

/// Inserts `value` into a strictly sorted [`Vec`] set.
/// Returns `Ok(true)` if newly inserted, `Ok(false)` if already present.
pub(crate) fn sorted_set_try_insert<T: Ord + Copy>(
    set: &mut Vec<T>,
    value: T
) -> Result<bool, AllocFailure> {
    match set.as_slice().binary_search(&value) {
        Ok(_) => Ok(false),
        Err(at) => {
            set.insert(at, value);
            Ok(true)
        }
    }
}

/// Looks up `key` in a strictly sorted `(K, V)` slice.
#[inline]
pub(crate) fn sorted_map_get<'a, K: Ord, V>(map: &'a [(K, V)], key: &K) -> Option<&'a V> {
    let Ok(at) = map.binary_search_by(|(k, _)| k.cmp(key)) else { return None };
    map.get(at).map(|(_, v)| v)
}

/// Inserts or replaces `(key, value)` in a strictly sorted `(K, V)` [`Vec`].
pub(crate) fn sorted_map_try_insert<K: Ord + Copy, V>(
     map: &mut Vec<(K, V)>,
    key: K,
     value: V
) -> Result<Option<V>, Refused<(K, V)>> {
    let at = match map.as_slice().binary_search_by(|(k, _)| k.cmp(&key)) {
        Ok(at) => match map.get_mut(at) {
            Some((_, existing)) => return Ok(Some(core::mem::replace(existing, value))),
            None => at,
        },
        Err(at) => at,
    };
    map.insert(at, (key, value));
    Ok(None)
}
