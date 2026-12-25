//! Borrowed, bounded CBOR fields for the hosted effect and replay protocols.

use core::fmt;
use core::alloc::Allocator;
use blaze_own::{AllocFailure, Vec, cap::VecCompat};
use minicbor::{Decoder, Encoder, encode::Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Error {
    pub at: usize,
    pub why: &'static str,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CBOR at byte {}: {}", self.at, self.why)
    }
}

impl core::error::Error for Error {}

impl From<minicbor::decode::Error> for Error {
    fn from(error: minicbor::decode::Error) -> Self {
        Fields::decoded(error)
    }
}

struct Sink<'a, A: Allocator>(&'a mut Vec<u8, A>);

impl<A: Allocator> Write for Sink<'_, A> {
    type Error = AllocFailure;

    fn write_all(&mut self, bytes: &[u8]) -> Result<(), Self::Error> {
        self.0.try_extend_from_slice(bytes)
    }
}

pub(crate) struct Writer<'a, A: Allocator> {
    encoder: Encoder<Sink<'a, A>>,
}

pub(crate) type EncodeError = minicbor::encode::Error<AllocFailure>;

impl<'a, A: Allocator> Writer<'a, A> {
    pub fn new(out: &'a mut Vec<u8, A>) -> Self {
        Self { encoder: Encoder::new(Sink(out)) }
    }

    pub fn array(&mut self, len: u64) -> Result<(), EncodeError> {
        self.encoder.array(len).map(|_| ())
    }

    pub fn uint(&mut self, number: u64) -> Result<(), EncodeError> {
        self.encoder.u64(number).map(|_| ())
    }

    pub fn int(&mut self, number: blaze_data::Int) -> Result<(), EncodeError> {
        if let Some(signed) = number.as_i64() {
            self.encoder.i64(signed).map(|_| ())
        } else if let Some(unsigned) = number.as_u64() {
            self.encoder.u64(unsigned).map(|_| ())
        } else {
            Err(EncodeError::message("CBOR integer outside i64/u64"))
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) -> Result<(), EncodeError> {
        self.encoder.bytes(bytes).map(|_| ())
    }

    pub fn text(&mut self, text: &str) -> Result<(), EncodeError> {
        self.encoder.str(text).map(|_| ())
    }

    pub fn boolean(&mut self, value: bool) -> Result<(), EncodeError> {
        self.encoder.bool(value).map(|_| ())
    }

    pub fn null(&mut self) -> Result<(), EncodeError> {
        self.encoder.null().map(|_| ())
    }
}

pub(crate) struct Fields<'b> {
    decoder: Decoder<'b>,
}

impl<'b> Fields<'b> {
    pub fn new(bytes: &'b [u8]) -> Self {
        Self { decoder: Decoder::new(bytes) }
    }

    pub fn at(&self) -> usize {
        self.decoder.position()
    }

    fn decoded(error: minicbor::decode::Error) -> Error {
        let at = error.position().unwrap_or(0);
        let why = if error.is_end_of_input() { "truncated CBOR field" }
            else if error.is_type_mismatch() { "wrong CBOR field type" }
            else { "invalid CBOR field" };
        Error { at, why }
    }

    fn head(&self, at: usize, value: u64) -> Result<(), Error> {
        let first = self.decoder.input().get(at).ok_or(Error { at, why: "missing CBOR head" })?;
        let actual = match first & 0x1f {
            0..=23 => 1,
            24 => 2,
            25 => 3,
            26 => 5,
            27 => 9,
            _ => return Err(Error { at, why: "indefinite CBOR field" }),
        };
        let shortest = match value {
            0..=23 => 1,
            24..=0xff => 2,
            0x100..=0xffff => 3,
            0x1_0000..=0xffff_ffff => 5,
            _ => 9,
        };
        if actual == shortest { Ok(()) } else { Err(Error { at, why: "CBOR head not shortest" }) }
    }

    pub fn u64(&mut self) -> Result<u64, Error> {
        let at = self.at();
        let n = self.decoder.u64().map_err(Self::decoded)?;
        self.head(at, n)?;
        Ok(n)
    }

    pub fn u64_max(&mut self, most: u64, why: &'static str) -> Result<u64, Error> {
        let at = self.at();
        let n = self.u64()?;
        if n > most { Err(Error { at, why }) } else { Ok(n) }
    }

    pub fn bool(&mut self) -> Result<bool, Error> {
        self.decoder.bool().map_err(Self::decoded)
    }

    pub fn bytes_max(&mut self, most: usize, why: &'static str) -> Result<&'b [u8], Error> {
        let at = self.at();
        let bytes = self.decoder.bytes().map_err(Self::decoded)?;
        self.head(at, u64::try_from(bytes.len()).unwrap_or(u64::MAX))?;
        if bytes.len() > most { Err(Error { at, why }) } else { Ok(bytes) }
    }

    pub fn text_max(&mut self, most: usize, why: &'static str) -> Result<&'b str, Error> {
        let at = self.at();
        let text = self.decoder.str().map_err(Self::decoded)?;
        self.head(at, u64::try_from(text.len()).unwrap_or(u64::MAX))?;
        if text.len() > most { Err(Error { at, why }) } else { Ok(text) }
    }

    pub fn array(&mut self, most: usize, why: &'static str) -> Result<usize, Error> {
        let at = self.at();
        let len = self.decoder.array().map_err(Self::decoded)?
            .ok_or(Error { at, why: "indefinite CBOR array" })?;
        self.head(at, len)?;
        let len = usize::try_from(len).map_err(|_| Error { at, why })?;
        if len > most || len > self.decoder.input().len().saturating_sub(self.at()) {
            Err(Error { at, why })
        } else {
            Ok(len)
        }
    }

    pub fn array_of(&mut self, expected: usize) -> Result<(), Error> {
        let at = self.at();
        let len = self.array(expected, "CBOR array fields")?;
        if len == expected { Ok(()) } else { Err(Error { at, why: "CBOR array has wrong field count" }) }
    }

    pub fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let at = self.at();
        self.bytes_max(N, "fixed CBOR bytes")?.try_into()
            .map_err(|_| Error { at, why: "fixed CBOR bytes have wrong length" })
    }

    pub fn end(&self) -> Result<(), Error> {
        if self.at() == self.decoder.input().len() {
            Ok(())
        } else {
            Err(Error { at: self.at(), why: "bytes after CBOR value" })
        }
    }
}
