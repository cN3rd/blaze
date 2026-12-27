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

pub(crate) fn try_string(capacity: usize) -> Result<String, TryReserveError> {
    let mut text = String::new();
    text.try_reserve_exact(capacity)?;
    Ok(text)
}

pub(crate) fn try_push_str(out: &mut String, text: &str) -> Result<(), TryReserveError> {
    out.try_reserve(text.len())?;
    out.push_str(text);
    Ok(())
}

/// Keep the original prefix on both failure and unwind.
pub(crate) fn try_append<E>(
    out: &mut String, append: impl FnOnce(&mut String) -> Result<(), E>,
) -> Result<(), E> {
    let prefix = out.len();
    struct Rollback<'a> {
        out: &'a mut String,
        prefix: usize,
        committed: bool,
    }
    impl Drop for Rollback<'_> {
        fn drop(&mut self) {
            if !self.committed {
                self.out.truncate(self.prefix);
            }
        }
    }
    let mut rollback = Rollback { out, prefix, committed: false };
    append(rollback.out)?;
    rollback.committed = true;
    Ok(())
}
