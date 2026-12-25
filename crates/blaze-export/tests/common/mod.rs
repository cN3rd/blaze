//! Test fixtures needing explicit teardown use the test heap; exported bytes drop normally.

use blaze_own::{Alloc, DropWith, LinearGuard, cap::Vec};

extern crate alloc as test_alloc;

pub(crate) type TestResult<T = ()> = Result<T, self::test_alloc::boxed::Box<dyn core::error::Error>>;

pub(crate) type TestGuard<T> = T;

pub(crate) type TestBytes = Vec<u8>;

pub(crate) fn guard_bytes( bytes: Vec<u8>) -> TestBytes {
    bytes
}

pub(crate) fn guard<T>( value: T) -> TestGuard<T> {
    fn release<T>( value: T) {
        drop(value);
    }
    value
}
