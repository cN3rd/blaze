pub(super) mod files;
mod stamp;
mod sys;

pub(crate) use stamp::{entries, stamps};

fn len(bytes: usize) -> u32 {
    u32::try_from(bytes).unwrap_or(u32::MAX)
}
