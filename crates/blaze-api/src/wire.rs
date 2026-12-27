//! Strict typed API codecs over upstream JSON values.

use core::{alloc::Allocator, cell::RefCell, fmt, marker::PhantomData};

use blaze_own::String;
use alloc::vec::Vec;

pub(crate) use serde_json::{Map, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind { Null, Bool, Int, Float, Text, Bytes, List, Map }

impl Kind {
    pub(crate) fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Bool,
            Value::Number(n) if n.as_i64().is_some() || n.as_u64().is_some() => Self::Int,
            Value::Number(_) => Self::Float,
            Value::String(_) => Self::Text,
            Value::Array(_) => Self::List,
            Value::Object(_) => Self::Map,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Null => "null", Self::Bool => "bool", Self::Int => "integer",
            Self::Float => "float", Self::Text => "text", Self::Bytes => "bytes", Self::List => "list",
            Self::Map => "map",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Expected { expected: Kind, found: Kind },
    Missing,
    UnknownFields { count: usize },
    UnknownVariant,
    OutOfRange { ty: &'static str },
    Invalid { ty: &'static str },
}

pub struct ShapeError<A: Allocator> {
    pub path: String<A>,
    pub shape: Shape,
    pub note: String<A>,
}

impl<A: Allocator> fmt::Display for ShapeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = if self.path.is_empty() { "the value" } else { self.path.as_str() };
        match self.shape {
            Shape::Expected { expected, found } =>
                write!(f, "{at}: expected {}, found {}", expected.name(), found.name()),
            Shape::Missing => write!(f, "{at}: missing"),
            Shape::UnknownFields { .. } | Shape::UnknownVariant => write!(f, "{at}: {}", self.note),
            Shape::OutOfRange { ty } => write!(f, "{at}: out of range for {ty}"),
            Shape::Invalid { ty } => write!(f, "{at}: not a {ty}: {}", self.note),
        }
    }
}

impl<A: Allocator> fmt::Debug for ShapeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ShapeError({self})")
    }
}
impl<A: Allocator> core::error::Error for ShapeError<A> {}

impl<A: Allocator + Clone> ShapeError<A> {
    pub(crate) fn root_invalid(alloc: A, reason: &str) -> Self {
        Self { path: String::new_in(alloc.clone()), shape: Shape::Invalid { ty: "JSON value" },
            note: String::from_str_in(reason, alloc) }
    }
}

pub(crate) fn object(mut map: Map<alloc::string::String, Value>) -> Value {
    map.sort_keys();
    Value::Object(map)
}

pub(crate) trait FromValue<A: Allocator + Clone + core::alloc::AllocatorClone>: Sized {
    fn from_value(cursor: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>>;
}

pub(crate) trait ToValue<B: Allocator + Clone + core::alloc::AllocatorClone> {
    fn to_value(&self, alloc: B) -> Value;
    fn representable(&self) -> bool { true }
}

pub(crate) struct Cursor<'v, 'p, A: Allocator + Clone> {
    value: &'v Value,
    path: alloc::string::String,
    alloc: A,
    _path: PhantomData<&'p ()>,
}

impl<'v, 'p, A: Allocator + Clone + core::alloc::AllocatorClone> Cursor<'v, 'p, A> {
    pub(crate) fn root(value: &'v Value, alloc: A) -> Cursor<'v, 'static, A> {
        Cursor { value, path: alloc::string::String::new(), alloc, _path: PhantomData }
    }

    fn child<'q>(&self, value: &'v Value, path: alloc::string::String) -> Cursor<'v, 'q, A> {
        Cursor { value, path, alloc: self.alloc.clone(), _path: PhantomData }
    }

    fn key<'q>(&self, name: &str, value: &'v Value) -> Cursor<'v, 'q, A> {
        let path = if self.path.is_empty() { name.into() }
            else { alloc::format!("{}.{}", self.path, name) };
        self.child(value, path)
    }

    fn error(&self, shape: Shape, note: &str) -> ShapeError<A> {
        ShapeError {
            path: String::from_str_in(&self.path, self.alloc.clone()),
            shape,
            note: String::from_str_in(note, self.alloc.clone()),
        }
    }

    pub(crate) fn invalid(&self, ty: &'static str, why: &dyn fmt::Display) -> ShapeError<A> {
        self.error(Shape::Invalid { ty }, &alloc::format!("{why}"))
    }

    pub(crate) fn expected(&self, expected: Kind) -> ShapeError<A> {
        self.error(Shape::Expected { expected, found: Kind::of(self.value) }, "")
    }

    pub(crate) fn value(&self) -> &'v Value { self.value }
    pub(crate) fn alloc(&self) -> &A { &self.alloc }
    pub(crate) fn is_null(&self) -> bool { self.value.is_null() }
    pub(crate) fn bool(&self) -> Result<bool, ShapeError<A>> {
        self.value.as_bool().ok_or_else(|| self.expected(Kind::Bool))
    }
    pub(crate) fn text(&self) -> Result<&'v str, ShapeError<A>> {
        self.value.as_str().ok_or_else(|| self.expected(Kind::Text))
    }
    pub(crate) fn map(&self) -> Result<&'v Map<alloc::string::String, Value>, ShapeError<A>> {
        self.value.as_object().ok_or_else(|| self.expected(Kind::Map))
    }
    fn list(&self) -> Result<&'v [Value], ShapeError<A>> {
        self.value.as_array().map(alloc::vec::Vec::as_slice)
            .ok_or_else(|| self.expected(Kind::List))
    }

    pub(crate) fn get<T: FromValue<A>>(&self) -> Result<T, ShapeError<A>> {
        T::from_value(self)
    }

    pub(crate) fn one_of(&self, names: &[&str]) -> Result<usize, ShapeError<A>> {
        let name = self.text()?;
        if let Some(index) = names.iter().position(|known| *known == name) {
            return Ok(index);
        }
        let mut note = alloc::format!("unknown variant {name:?}");
        if let Some(close) = names.iter().find(|known| {
            let text = known.as_bytes();
            let typo = name.as_bytes();
            text.len() == typo.len() && text.iter().zip(typo).filter(|(a, b)| a != b).count() == 2
                && text.windows(2).zip(typo.windows(2)).any(|(a, b)|
                    a.first() == b.get(1) && a.get(1) == b.first())
        }) {
            note.push_str(&alloc::format!(" (did you mean {close:?}?)"));
        }
        note.push_str("; known: ");
        for (index, known) in names.iter().enumerate() {
            if index > 0 { note.push_str(", "); }
            note.push_str(&alloc::format!("{known:?}"));
        }
        Err(self.error(Shape::UnknownVariant, &note))
    }

    pub(crate) fn index<'q>(&self, index: usize) -> Result<Cursor<'v, 'q, A>, ShapeError<A>> {
        let list = self.list()?;
        match list.get(index) {
            Some(value) => Ok(self.child(value, alloc::format!("{}[{index}]", self.path))),
            None => Err(self.error(Shape::OutOfRange { ty: "list index" }, "")),
        }
    }

    pub(crate) fn each<E: From<ShapeError<A>>>(
        &self, mut each: impl FnMut(Cursor<'v, '_, A>) -> Result<(), E>,
    ) -> Result<(), E> {
        for (index, value) in self.list()?.iter().enumerate() {
            each(self.child(value, alloc::format!("{}[{index}]", self.path)))?;
        }
        Ok(())
    }

    pub(crate) fn fields<T, E: From<ShapeError<A>>>(
        &self, read: impl FnOnce(&Fields<'_, 'v, 'p, A>) -> Result<T, E>,
    ) -> Result<T, E> {
        let fields = Fields { cursor: self, asked: RefCell::new(alloc::vec::Vec::new()) };
        let result = read(&fields)?;
        let asked = fields.asked.borrow();
        let unknown: alloc::vec::Vec<_> = self.map()?.keys()
            .filter(|name| !asked.contains(&name.as_str())).collect();
        if !unknown.is_empty() {
            let mut note = alloc::format!("unknown field {:?}", unknown[0]);
            for name in unknown.iter().skip(1) {
                note.push_str(&alloc::format!(", {name:?}"));
            }
            if !asked.is_empty() {
                note.push_str("; known: ");
                for (index, name) in asked.iter().enumerate() {
                    if index > 0 { note.push_str(", "); }
                    note.push_str(&alloc::format!("{name:?}"));
                }
            }
            return Err(self.error(Shape::UnknownFields { count: unknown.len() }, &note).into());
        }
        Ok(result)
    }

    pub(crate) fn field<'q>(&self, name: &str) -> Result<Cursor<'v, 'q, A>, ShapeError<A>> {
        match self.map()?.get(name) {
            Some(value) => Ok(self.key(name, value)),
            None => {
                let path = if self.path.is_empty() { name.into() }
                    else { alloc::format!("{}.{}", self.path, name) };
                Err(self.child(self.value, path).error(Shape::Missing, ""))
            }
        }
    }

    pub(crate) fn field_opt<'q>(&self, name: &str) -> Result<Option<Cursor<'v, 'q, A>>, ShapeError<A>> {
        Ok(self.map()?.get(name).map(|value| self.key(name, value)))
    }
}

pub(crate) struct Fields<'c, 'v, 'p, A: Allocator + Clone> {
    cursor: &'c Cursor<'v, 'p, A>,
    asked: RefCell<alloc::vec::Vec<&'static str>>,
}

impl<'v, A: Allocator + Clone + core::alloc::AllocatorClone> Fields<'_, 'v, '_, A> {
    pub(crate) fn cursor(&self, name: &'static str) -> Result<Cursor<'v, '_, A>, ShapeError<A>> {
        self.asked.borrow_mut().push(name);
        self.cursor.field(name)
    }
    pub(crate) fn cursor_opt(&self, name: &'static str) -> Result<Option<Cursor<'v, '_, A>>, ShapeError<A>> {
        self.asked.borrow_mut().push(name);
        self.cursor.field_opt(name)
    }
    pub(crate) fn take<T: FromValue<A>>(&self, name: &'static str) -> Result<T, ShapeError<A>> {
        self.cursor(name)?.get()
    }
    pub(crate) fn take_opt<T: FromValue<A>>(&self, name: &'static str) -> Result<Option<T>, ShapeError<A>> {
        match self.cursor_opt(name)? {
            Some(value) if !value.is_null() => value.get().map(Some),
            Some(_) | None => Ok(None),
        }
    }
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for String<A> {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        Ok(String::from_str_in(c.text()?, c.alloc.clone()))
    }
}
impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for bool {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> { c.bool() }
}
impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for u32 {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        c.value.as_u64().and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| c.error(Shape::OutOfRange { ty: "u32" }, ""))
    }
}
impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for u64 {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        c.value.as_u64().ok_or_else(|| c.error(Shape::OutOfRange { ty: "u64" }, ""))
    }
}
impl<A: Allocator + Clone + core::alloc::AllocatorClone> FromValue<A> for i32 {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        c.value.as_i64().and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| c.error(Shape::OutOfRange { ty: "i32" }, ""))
    }
}
impl<A: Allocator + Clone + core::alloc::AllocatorClone, T: FromValue<A>> FromValue<A> for Vec<T, A> {
    fn from_value(c: &Cursor<'_, '_, A>) -> Result<Self, ShapeError<A>> {
        let mut out = Vec::new_in(c.alloc.clone());
        c.each(|item| {
            out.push(item.get()?);
            Ok::<_, ShapeError<A>>(())
        })?;
        Ok(out)
    }
}

impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for str {
    fn to_value(&self, _alloc: B) -> Value { Value::String(self.into()) }
}
impl<A: Allocator, B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for String<A> {
    fn to_value(&self, _alloc: B) -> Value { Value::String(self.as_str().into()) }
}
impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for bool {
    fn to_value(&self, _alloc: B) -> Value { Value::Bool(*self) }
}
impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for u32 {
    fn to_value(&self, _alloc: B) -> Value { (*self).into() }
}
impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for u64 {
    fn to_value(&self, _alloc: B) -> Value { (*self).into() }
}
impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for i32 {
    fn to_value(&self, _alloc: B) -> Value { (*self).into() }
}
impl<B: Allocator + Clone + core::alloc::AllocatorClone> ToValue<B> for f64 {
    fn to_value(&self, _alloc: B) -> Value {
        serde_json::Number::from_f64(*self).map_or(Value::Null, Value::Number)
    }
    fn representable(&self) -> bool { self.is_finite() }
}
impl<A: Allocator, B: Allocator + Clone + core::alloc::AllocatorClone, T: ToValue<B>> ToValue<B> for Vec<T, A> {
    fn to_value(&self, alloc: B) -> Value {
        Value::Array(self.iter().map(|item| item.to_value(alloc.clone())).collect())
    }
    fn representable(&self) -> bool { self.iter().all(ToValue::<B>::representable) }
}
