//! The caller's buffers the core writes into: a list of [`Write`](crate::Write)s or
//! [`ObserveWrite`](crate::observe::ObserveWrite)s for the driver ([`Items`]), and bytes (a
//! message, a record, a placed body, an unwind entry, an image: [`Bytes`]), each in the
//! the caller owns.

/// A list the core appends to.
pub trait Items<T> {
    fn push(&mut self, value: T);
}

/// Bytes the core appends to and patches in place: a growable `[u8]`.
pub trait Bytes {
    fn as_mut_slice(&mut self) -> &mut [u8];
    /// Reserves space for at least `additional` more bytes.
    fn reserve(&mut self, additional: usize);
    fn push(&mut self, byte: u8);
    fn extend_from_slice(&mut self, bytes: &[u8]);
    /// Shortens to `len` bytes; a longer `len` changes nothing.
    fn truncate(&mut self, len: usize);
    fn clear(&mut self);
    /// Makes it `len` bytes long, filling with `byte` where it grows.
    fn resize(&mut self, len: usize, byte: u8);
}

impl<T> Items<T> for alloc::vec::Vec<T> {
    fn push(&mut self, value: T) {
        alloc::vec::Vec::push(self, value);
    }
}

impl Bytes for alloc::vec::Vec<u8> {
    fn reserve(&mut self, additional: usize) {
        alloc::vec::Vec::reserve(self, additional);
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        alloc::vec::Vec::as_mut_slice(self)
    }

    fn push(&mut self, byte: u8) {
        alloc::vec::Vec::push(self, byte);
    }

    fn extend_from_slice(&mut self, bytes: &[u8]) {
        alloc::vec::Vec::extend_from_slice(self, bytes);
    }

    fn truncate(&mut self, len: usize) {
        alloc::vec::Vec::truncate(self, len);
    }

    fn clear(&mut self) {
        alloc::vec::Vec::clear(self);
    }

    fn resize(&mut self, len: usize, byte: u8) {
        alloc::vec::Vec::resize(self, len, byte);
    }
}


