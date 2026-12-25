//! Typed TAB projection via serde's upstream serialization contracts.

use alloc::string::ToString;
use core::{alloc::Allocator, fmt};

use blaze_own::{Alloc, String, cap};
use serde::{Serialize, de::DeserializeOwned};

use crate::{Limits, ReadError, Value, WriteError, WriteOptions, read, write, write_into};

/// A typed TAB read was refused by the syntax, by a non-JSON TAB value, or by the schema.
pub enum FromTabError<A: Allocator> {
    Syntax(ReadError<A>),
    Shape { path: String<A>, error: serde_json::Error },
}

impl<A: Allocator> FromTabError<A> {
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Syntax(_) => None,
            Self::Shape { path, .. } => Some(path.as_str()),
        }
    }
}

impl<A: Allocator> fmt::Display for FromTabError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(error) => fmt::Display::fmt(error, f),
            Self::Shape { path, error } => write!(f, "{path}: {error}"),
        }
    }
}
impl<A: Allocator> fmt::Debug for FromTabError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(self, f) }
}
impl<A: Allocator> core::error::Error for FromTabError<A> {}

pub fn read_typed<'a, T: DeserializeOwned>(
    bytes: &[u8], limits: Limits, alloc: Alloc<'a>,
) -> Result<T, FromTabError<Alloc<'a>>> {
    let value = read(bytes, limits, alloc).map_err(FromTabError::Syntax)?;
    let json = serde_json::to_value(&value).map_err(|error|
        FromTabError::Shape { path: String::new_in(alloc), error })?;
    serde_path_to_error::deserialize(json).map_err(|error| {
        let path = String::from_str_in(&error.path().to_string(), alloc);
        FromTabError::Shape { path, error: error.into_inner() }
    })
}

/// A typed TAB write failed during serde serialization or TAB formatting.
pub enum TypedWriteError<A: Allocator> {
    Serde(serde_json::Error),
    NonFinite(blaze_json_check::FiniteError),
    Tab(WriteError<A>),
}

impl<A: Allocator> fmt::Display for TypedWriteError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Serde(error) => fmt::Display::fmt(error, f),
            Self::NonFinite(error) => fmt::Display::fmt(error, f),
            Self::Tab(error) => fmt::Display::fmt(error, f),
        }
    }
}
impl<A: Allocator> fmt::Debug for TypedWriteError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(self, f) }
}
impl<A: Allocator> core::error::Error for TypedWriteError<A> {}

fn from_json<'a>(value: &serde_json::Value, alloc: Alloc<'a>) -> Value<Alloc<'a>> {
    match value {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(value) => Value::Bool(*value),
        serde_json::Value::Number(number) => match number.as_f64().filter(|_| number.is_f64()) {
            Some(float) => Value::Float(float),
            None => Value::Int(number.clone()),
        },
        serde_json::Value::String(value) => Value::Text(String::from_str_in(value, alloc)),
        serde_json::Value::Array(items) => {
            let mut list = blaze_own::Vec::new_in(alloc);
            for item in items { list.push(from_json(item, alloc)); }
            Value::List(list)
        }
        serde_json::Value::Object(fields) => {
            let mut map = crate::Map::new_in(alloc);
            for (key, value) in fields {
                drop(map.insert(String::from_str_in(key, alloc), from_json(value, alloc)));
            }
            Value::Map(map)
        }
    }
}

/// Format an upstream JSON value without wrapping it in TAB's lossless extension type.
pub fn write_json<'a>(
    value: &serde_json::Value, alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, WriteError<Alloc<'a>>> {
    if !blaze_json_check::representable(value, crate::Limits::MOST_DEPTH) {
        return Err(WriteError::unrepresentable_json(alloc));
    }
    write(&from_json(value, alloc), alloc)
}

pub fn write_typed<'a, T: Serialize + ?Sized>(
    value: &T, alloc: Alloc<'a>,
) -> Result<String<Alloc<'a>>, TypedWriteError<Alloc<'a>>> {
    blaze_json_check::finite_serializable(value).map_err(TypedWriteError::NonFinite)?;
    let json = serde_json::to_value(value).map_err(TypedWriteError::Serde)?;
    write_json(&json, alloc).map_err(TypedWriteError::Tab)
}

pub fn write_typed_pretty<'a, T: Serialize + ?Sized>(
    value: &T, alloc: Alloc<'a>,
) -> Result<cap::String, TypedWriteError<Alloc<'a>>> {
    write_typed_with(value, WriteOptions::PRETTY, alloc)
}

pub fn write_typed_with<'a, T: Serialize + ?Sized>(
    value: &T, options: WriteOptions, alloc: Alloc<'a>,
) -> Result<cap::String, TypedWriteError<Alloc<'a>>> {
    blaze_json_check::finite_serializable(value).map_err(TypedWriteError::NonFinite)?;
    let json = serde_json::to_value(value).map_err(TypedWriteError::Serde)?;
    let mut text = cap::String::new();
    write_into(&from_json(&json, alloc), &mut text, options, alloc).map_err(TypedWriteError::Tab)?;
    Ok(text)
}
