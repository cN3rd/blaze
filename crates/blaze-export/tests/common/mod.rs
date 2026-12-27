extern crate alloc;

use alloc::vec::Vec;

pub(crate) type TestResult<T = ()> = Result<T, alloc::boxed::Box<dyn core::error::Error>>;

pub(crate) type TestGuard<T> = T;

pub(crate) type TestBytes = Vec<u8>;

pub(crate) fn guard_bytes( bytes: Vec<u8>) -> TestBytes {
    bytes
}

pub(crate) fn guard<T>(value: T) -> TestGuard<T> {
    value
}
