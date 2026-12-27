use alloc::{collections::TryReserveError, vec::Vec};

pub(crate) fn exact<T>(count: usize) -> Result<Vec<T>, TryReserveError> {
    let mut values = Vec::new();
    values.try_reserve_exact(count)?;
    Ok(values)
}

pub(crate) fn filled<T: Clone>(value: T, count: usize) -> Result<Vec<T>, TryReserveError> {
    let mut values = exact(count)?;
    values.resize(count, value);
    Ok(values)
}

pub(crate) fn copied<T: Clone>(source: &[T]) -> Result<Vec<T>, TryReserveError> {
    let mut values = exact(source.len())?;
    values.extend_from_slice(source);
    Ok(values)
}
