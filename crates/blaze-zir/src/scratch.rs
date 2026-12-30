use alloc::{collections::TryReserveError, string::String, vec::Vec};

pub(crate) fn try_reserved<T>(capacity: usize) -> Result<Vec<T>, TryReserveError> {
    let mut values = Vec::new();
    values.try_reserve_exact(capacity)?;
    Ok(values)
}

pub(crate) fn try_copy<T: Copy>(slice: &[T]) -> Result<Vec<T>, TryReserveError> {
    let mut values = try_reserved(slice.len())?;
    values.extend_from_slice(slice);
    Ok(values)
}

pub(crate) fn try_extend<T: Copy>(out: &mut Vec<T>, slice: &[T]) -> Result<(), TryReserveError> {
    out.try_reserve(slice.len())?;
    out.extend_from_slice(slice);
    Ok(())
}

pub(crate) fn try_push<T>(out: &mut Vec<T>, value: T) -> Result<(), TryReserveError> {
    out.try_reserve(1)?;
    out.push(value);
    Ok(())
}


pub(crate) fn try_push_str(out: &mut String, text: &str) -> Result<(), TryReserveError> {
    out.try_reserve(text.len())?;
    out.push_str(text);
    Ok(())
}
