use core::fmt;

use blaze_own::Alloc;
use blaze_own::cap::String;

pub(crate) fn format_into(out: &mut String, args: fmt::Arguments<'_>, _alloc: Alloc<'_>) {
    blaze_own::text::format_into(out, args);
}

pub(crate) fn format_scratch(_alloc: impl Copy, args: fmt::Arguments<'_>) -> String {
    let mut buffer = String::new();
    blaze_own::text::format_into(&mut buffer, args);
    buffer
}
