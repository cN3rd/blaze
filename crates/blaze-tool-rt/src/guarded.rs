//! Shared sorted-vector operations for sibling tools.

/// Keep the first of each equal run in an already sorted vector.
pub fn dedup_sorted<T: Copy + PartialEq>(values: &mut Vec<T>) {
    dedup_sorted_by_key(values, |value| *value);
}

/// Keep the first row of each run of equal keys. Skip writes until the first duplicate.
pub fn dedup_sorted_by_key<T, K: PartialEq>(rows: &mut Vec<T>, key: impl Fn(&T) -> K) {
    if rows.is_empty() {
        return;
    }
    let mut kept = 1;
    for read in 1..rows.len() {
        let slice = rows.as_slice();
        let Some((previous, current)) = slice.get(kept - 1).zip(slice.get(read)) else {
            return;
        };
        if key(previous) != key(current) {
            if read != kept {
                rows.swap(kept, read);
            }
            kept += 1;
        }
    }
    rows.truncate(kept);
}
