pub(crate) fn dedup_prefix<T: Copy>(
    values: &mut [T],
    mut same: impl FnMut(&T, &T) -> bool,
) -> usize {
    let mut kept = 0;
    for i in 0..values.len() {
        if kept == 0 || !same(&values[i], &values[kept - 1]) {
            values[kept] = values[i];
            kept += 1;
        }
    }
    kept
}
