//! Strict, path-aware reading of the run spec's JSON fields.

use core::{alloc::Allocator, fmt};

use blaze_own::{String, Vec};

type Json = serde_json::Value;

pub struct ShapeError<A: Allocator>(String<A>);

impl<A: Allocator> fmt::Display for ShapeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.as_str())
    }
}

impl<A: Allocator> fmt::Debug for ShapeError<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ShapeError({self})")
    }
}

impl<A: Allocator> core::error::Error for ShapeError<A> {}

pub(super) struct Cursor<'v, A: Allocator + Clone> {
    value: &'v Json,
    path: alloc::string::String,
    alloc: A,
}

impl<'v, A: Allocator + Clone + core::alloc::AllocatorClone> Cursor<'v, A> {
    pub(super) fn root(value: &'v Json, alloc: A) -> Self {
        Self { value, path: alloc::string::String::new(), alloc }
    }

    fn child(&self, value: &'v Json, key: &str) -> Self {
        let path = if self.path.is_empty() { key.into() }
            else { alloc::format!("{}.{}", self.path, key) };
        Self { value, path, alloc: self.alloc.clone() }
    }

    fn indexed(&self, value: &'v Json, index: usize) -> Self {
        Self { value, path: alloc::format!("{}[{index}]", self.path), alloc: self.alloc.clone() }
    }

    fn error(&self, message: fmt::Arguments<'_>) -> ShapeError<A> {
        ShapeError(String::from_str_in(
            &alloc::format!("{}: {message}",
                if self.path.is_empty() { "the value" } else { &self.path }),
            self.alloc.clone(),
        ))
    }

    pub(super) fn invalid(&self, ty: &'static str, why: &dyn fmt::Display) -> ShapeError<A> {
        self.error(format_args!("not a {ty}: {why}"))
    }

    fn expected(&self, ty: &str) -> ShapeError<A> {
        self.error(format_args!("expected {ty}, found {}", match self.value {
            Json::Null => "null", Json::Bool(_) => "bool", Json::Number(_) => "number",
            Json::String(_) => "text", Json::Array(_) => "list", Json::Object(_) => "map",
        }))
    }

    pub(super) fn value(&self) -> &'v Json { self.value }
    pub(super) fn is_null(&self) -> bool { self.value.is_null() }

    fn map(&self) -> Result<&'v serde_json::Map<alloc::string::String, Json>, ShapeError<A>> {
        self.value.as_object().ok_or_else(|| self.expected("map"))
    }

    fn list(&self) -> Result<&'v [Json], ShapeError<A>> {
        self.value.as_array().map(alloc::vec::Vec::as_slice)
            .ok_or_else(|| self.expected("list"))
    }

    pub(super) fn text(&self) -> Result<&'v str, ShapeError<A>> {
        self.value.as_str().ok_or_else(|| self.expected("text"))
    }

    pub(super) fn one_of(&self, names: &[&str]) -> Result<usize, ShapeError<A>> {
        let text = self.text()?;
        names.iter().position(|name| *name == text)
            .ok_or_else(|| self.error(format_args!("unknown variant {text:?}; known: {names:?}")))
    }

    pub(super) fn get<T: SpecValue<A>>(&self) -> Result<T, ShapeError<A>> {
        T::read(self)
    }

    pub(super) fn field(&self, key: &str) -> Result<Self, ShapeError<A>> {
        let fields = self.map()?;
        match fields.get(key) {
            Some(value) => Ok(self.child(value, key)),
            None => Err(self.child(self.value, key).error(format_args!("missing"))),
        }
    }

    fn field_opt(&self, key: &str) -> Result<Option<Self>, ShapeError<A>> {
        Ok(self.map()?.get(key).map(|value| self.child(value, key)))
    }

    pub(super) fn fields<T, E: From<ShapeError<A>>>(
        &self, read: impl FnOnce(&mut Fields<'_, 'v, A>) -> Result<T, E>,
    ) -> Result<T, E> {
        let map = self.map()?;
        let mut fields = Fields { cursor: self, asked: alloc::vec::Vec::new() };
        let result = read(&mut fields)?;
        for key in map.keys() {
            if !fields.asked.contains(&key.as_str()) {
                return Err(self.error(format_args!("unknown field {key:?}")).into());
            }
        }
        Ok(result)
    }

    pub(super) fn entries<E: From<ShapeError<A>>>(
        &self, mut each: impl FnMut(&'v str, Self) -> Result<(), E>,
    ) -> Result<(), E> {
        for (key, value) in self.map()? {
            each(key, self.child(value, key))?;
        }
        Ok(())
    }

    pub(super) fn each<E: From<ShapeError<A>>>(
        &self, mut each: impl FnMut(Self) -> Result<(), E>,
    ) -> Result<(), E> {
        for (index, value) in self.list()?.iter().enumerate() {
            each(self.indexed(value, index))?;
        }
        Ok(())
    }
}

pub(super) struct Fields<'c, 'v, A: Allocator + Clone> {
    cursor: &'c Cursor<'v, A>,
    asked: alloc::vec::Vec<&'static str>,
}

impl<'v, A: Allocator + Clone + core::alloc::AllocatorClone> Fields<'_, 'v, A> {
    pub(super) fn cursor(&mut self, key: &'static str) -> Result<Cursor<'v, A>, ShapeError<A>> {
        self.asked.push(key);
        self.cursor.field(key)
    }

    pub(super) fn cursor_opt(&mut self, key: &'static str) -> Result<Option<Cursor<'v, A>>, ShapeError<A>> {
        self.asked.push(key);
        self.cursor.field_opt(key)
    }

    pub(super) fn take<T: SpecValue<A>>(&mut self, key: &'static str) -> Result<T, ShapeError<A>> {
        self.cursor(key)?.get()
    }

    pub(super) fn take_opt<T: SpecValue<A>>(&mut self, key: &'static str) -> Result<Option<T>, ShapeError<A>> {
        match self.cursor_opt(key)? {
            Some(field) if !field.is_null() => field.get().map(Some),
            Some(_) | None => Ok(None),
        }
    }
}

pub(super) trait SpecValue<A: Allocator + Clone + core::alloc::AllocatorClone>: Sized {
    fn read(cursor: &Cursor<'_, A>) -> Result<Self, ShapeError<A>>;
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> SpecValue<A> for String<A> {
    fn read(cursor: &Cursor<'_, A>) -> Result<Self, ShapeError<A>> {
        Ok(String::from_str_in(cursor.text()?, cursor.alloc.clone()))
    }
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> SpecValue<A> for u64 {
    fn read(cursor: &Cursor<'_, A>) -> Result<Self, ShapeError<A>> {
        cursor.value.as_u64().ok_or_else(|| cursor.expected("unsigned integer"))
    }
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> SpecValue<A> for bool {
    fn read(cursor: &Cursor<'_, A>) -> Result<Self, ShapeError<A>> {
        cursor.value.as_bool().ok_or_else(|| cursor.expected("bool"))
    }
}

impl<A: Allocator + Clone + core::alloc::AllocatorClone> SpecValue<A> for Vec<String<A>, A> {
    fn read(cursor: &Cursor<'_, A>) -> Result<Self, ShapeError<A>> {
        let mut strings = Vec::new_in(cursor.alloc.clone());
        cursor.each(|item| {
            strings.push(item.get()?);
            Ok::<_, ShapeError<A>>(())
        })?;
        Ok(strings)
    }
}
