//! [`ToValue`] and [`FromValue`] for std's `PathBuf`, behind the `std` feature. `String` and
//! `Vec` are the crate's own collections now (`cap::String`/`cap::Vec`), in `frame_types`.
//!
//! A path is text when it is UTF-8. On unix a path that is not is its bytes, and a bytes value
//! reads back as that path; nothing is replaced or dropped. Paths are unix-only here: Windows is
//! out of scope, and its paths have no byte form to fall back on.

#![blaze::sans_io]
#![expect(blaze::std_use, reason = "the `std` feature alone: impls for std's `String`, `Vec` and `PathBuf`")]

extern crate std;

#[cfg(unix)]
mod path {
    use blaze_own::cap::VecInCompat;
use core::alloc::Allocator;
    use super::std::{
        ffi::OsStr,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };

    use blaze_own::Vec;

    use crate::{Cursor, FromValue, Kind, ShapeError, ToValue, Value};

    impl<A: core::alloc::AllocatorClone> ToValue<A> for Path {
        fn to_value(&self, alloc: A) -> Value<A> {
            match self.to_str() {
                Some(text) => text.to_value(alloc),
                None => Value::Bytes(Vec::from_slice_in(self.as_os_str().as_bytes(), alloc)),
            }
        }
    }

    impl<A: core::alloc::AllocatorClone> ToValue<A> for PathBuf {
        fn to_value(&self, alloc: A) -> Value<A> {
            self.as_path().to_value(alloc)
        }
    }

    /// Text, or on unix the bytes of a path that is not UTF-8.
    impl<A: core::alloc::AllocatorClone> FromValue<A> for PathBuf {
        fn from_value(c: &Cursor<'_, '_, A>) -> Result<PathBuf, ShapeError<A>> {
            match c.value() {
                Value::Text(text) => Ok(PathBuf::from(text.as_str())),
                Value::Bytes(bytes) => Ok(PathBuf::from(OsStr::from_bytes(bytes.as_slice()))),
                Value::Null | Value::Bool(_) | Value::Int(_) | Value::Float(_)
                | Value::List(_) | Value::Map(_) => Err(c.expected(Kind::Text)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::std::{string::{String as StdString, ToString}, vec::Vec as StdVec};
    use crate::test_support::{err, ok};
    use crate::{Cursor, ToValue, Value, tests::{Heap, heap}};
    #[cfg(unix)]
    use crate::{Kind, Shape};

    #[test]
    fn std_types_are_read_and_written_strictly() {
        let read = |value: &Value<Heap>| {
            Cursor::root(value, heap()).get::<blaze_own::Vec<StdString, _>>().map(|v| v.into_iter().collect::<StdVec<_>>())
        };
        let names: StdVec<StdString> = StdVec::from(["a".to_string(), "b".to_string()]);
        let value = names.to_value(heap());
        assert_eq!(value, Value::array(heap()).item("a").item("b").build());
        assert_eq!(ok(read(&value)), names);
        let error = err(read(&Value::array(heap()).item("a").item(&1i64).build()));
        assert_eq!(error.to_string(), "[1]: expected text, found integer");
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths_round_trip_as_text_or_bytes() {
        use super::std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf};

        let path = PathBuf::from("/tmp/x y");
        let value = path.to_value(heap());
        assert_eq!(value.as_str(), Some("/tmp/x y"));
        assert_eq!(ok(Cursor::root(&value, heap()).get::<PathBuf>()), path);
        let raw = PathBuf::from(OsStr::from_bytes(b"/tmp/\xff"));
        let value = raw.to_value(heap());
        assert_eq!(value.as_bytes(), Some(&b"/tmp/\xff"[..]));
        assert_eq!(ok(Cursor::root(&value, heap()).get::<PathBuf>()), raw);
        let integer = Value::from_in(&1i64, heap());
        assert!(matches!(
            err(Cursor::root(&integer, heap()).get::<PathBuf>()).shape,
            Shape::Expected { expected: Kind::Text, found: Kind::Int }
        ));
    }
}

#[cfg(test)]
pub(crate) fn on_small_stack(body: impl FnOnce() + Send + 'static) {
    use crate::test_support::ok;

    let thread = ok(std::thread::Builder::new().stack_size(64 << 10).spawn(body));
    if let Err(payload) = thread.join() {
        std::panic::resume_unwind(payload);
    }
}
