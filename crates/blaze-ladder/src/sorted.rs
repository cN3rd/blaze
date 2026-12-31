/// Keep the first of each equal run in an already sorted vector.
pub(crate) fn dedup_sorted<T: PartialEq>(values: &mut Vec<T>) {
    values.dedup();
}

/// Keep the first row of each run according to the sorted key.
pub(crate) fn dedup_sorted_by<T>(values: &mut Vec<T>, mut same: impl FnMut(&T, &T) -> bool) {
    values.dedup_by(|current, previous| same(current, previous));
}

/// Compact sorted rows in place so encoders can write a count without rescanning the runs.
pub(crate) fn unique_prefix_by<T: Copy>(
    values: &mut [T],
    mut same: impl FnMut(&T, &T) -> bool,
) -> &[T] {
    let Some(&first) = values.first() else { return values };
    let mut last = first;
    let mut kept = 1;
    for read in 1..values.len() {
        let Some(&value) = values.get(read) else { break };
        if !same(&value, &last) {
            if kept != read {
                let Some(slot) = values.get_mut(kept) else { break };
                *slot = value;
            }
            last = value;
            kept += 1;
        }
    }
    values.get(..kept).unwrap_or(values)
}
