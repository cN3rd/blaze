//! A bounded inline path snippet (up to 96 raw bytes) for zero-allocation error reporting.

// #![blaze::sans_io]

use core::fmt;


/// A path prefix kept inline for diagnostics without heap allocation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cut {
    bytes: [u8; 96],
    len: u8,
}

impl Cut {
    pub fn of(raw: &[u8]) -> Cut {
        let mut len = 0u8;
        let mut bytes = [0; 96];
        for (dst, &src) in bytes.iter_mut().zip(raw) {
            *dst = src;
            len += 1;
        }
        Cut { bytes, len }
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or_default()
    }

    pub fn as_str_lossy_chunks(&self) -> core::str::Utf8Chunks<'_> {
        self.bytes().utf8_chunks()
    }
}

impl fmt::Display for Cut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("`")?;
        for chunk in self.bytes().utf8_chunks() {
            f.write_str(chunk.valid())?;
            if !chunk.invalid().is_empty() {
                f.write_str("\u{fffd}")?;
            }
        }
        f.write_str("`")
    }
}
