//! Span-aware TOML reading for scripts that report manifest locations.

use std::{marker::PhantomData, ops::Range};

use serde::Deserialize;
use toml_edit::{Document, Item, Value as TomlValue};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Origin { Header, Implicit, Dotted, Inline, Value }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    Duplicate { key: String },
    Parse(String),
}

impl std::fmt::Display for What {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate { key } => write!(f, "duplicate TOML key {key}"),
            Self::Parse(message) => f.write_str(message),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub what: What,
    at: usize,
}

impl Error {
    pub fn line_col(&self, text: &str) -> (usize, usize) {
        text.get(..self.at).unwrap_or("").chars().fold((1, 1), |(line, column), ch| {
            if ch == '\n' { (line + 1, 1) } else { (line, column + 1) }
        })
    }

    pub fn display<'a>(&'a self, text: &'a str) -> impl std::fmt::Display + 'a {
        struct Shown<'a>(&'a Error, &'a str);
        impl std::fmt::Display for Shown<'_> {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let (line, column) = self.0.line_col(self.1);
                write!(f, "line {line}, column {column}: {}", self.0.what)
            }
        }
        Shown(self, text)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.what.fmt(f)
    }
}

pub struct Doc<'t, 'id> {
    parsed: Document<&'t str>,
    text: &'t str,
    marker: PhantomData<&'id ()>,
}

impl<'t, 'id> Doc<'t, 'id> {
    pub fn root(&self) -> Node<'_, 't, 'id> {
        Node::new(NodeValue::Table(self.parsed.as_table()), "", None, self.text)
    }

    pub fn to_upstream(&self) -> Result<::toml::Table, toml_edit::de::Error> {
        ::toml::Table::deserialize(toml_edit::de::Deserializer::from(self.parsed.clone()))
    }
}

#[derive(Clone, Copy)]
enum NodeValue<'d> {
    Item(&'d Item),
    Value(&'d TomlValue),
    Table(&'d toml_edit::Table),
}

#[derive(Clone, Copy)]
pub struct Node<'d, 't, 'id> {
    value: NodeValue<'d>,
    key: &'d str,
    key_span: Option<(usize, usize)>,
    text: &'t str,
    marker: PhantomData<&'id ()>,
}

impl<'d, 't, 'id> Node<'d, 't, 'id> {
    fn new(value: NodeValue<'d>, key: &'d str, key_span: Option<Range<usize>>, text: &'t str) -> Self {
        Self { value, key, key_span: key_span.map(|span| (span.start, span.end)), text, marker: PhantomData }
    }

    pub fn key(&self) -> &'d str {
        self.key
    }

    pub fn key_span(&self) -> Range<usize> {
        self.key_span.map_or_else(|| self.span(), |(start, end)| start..end)
    }

    pub fn span(&self) -> Range<usize> {
        match self.value {
            NodeValue::Item(item) => item.span(),
            NodeValue::Value(value) => value.span(),
            NodeValue::Table(table) => table.span(),
        }.unwrap_or(0..self.text.len())
    }

    pub fn line_col(&self) -> (usize, usize) {
        let offset = self.key_span().start;
        self.text.get(..offset).unwrap_or("").chars().fold((1, 1), |(line, column), ch| {
            if ch == '\n' { (line + 1, 1) } else { (line, column + 1) }
        })
    }

    pub fn get(&self, key: &str) -> Option<Self> {
        let table = match self.value {
            NodeValue::Item(item) => item.as_table_like(),
            NodeValue::Value(value) => {
                let table = value.as_inline_table()?;
                let (key, value) = table.iter().find(|(candidate, _)| *candidate == key)?;
                return Some(Self::new(NodeValue::Value(value), key, table.key(key).and_then(|key| key.span()), self.text));
            }
            NodeValue::Table(table) => Some(table as &dyn toml_edit::TableLike),
        }?;
        let (key, item) = table.iter().find(|(candidate, _)| *candidate == key)?;
        Some(Self::new(NodeValue::Item(item), key, table.key(key).and_then(|key| key.span()), self.text))
    }

    pub fn as_str(&self) -> Option<&'d str> {
        match self.value {
            NodeValue::Item(item) => item.as_str(),
            NodeValue::Value(value) => value.as_str(),
            NodeValue::Table(_) => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.value {
            NodeValue::Item(item) => item.as_bool(),
            NodeValue::Value(value) => value.as_bool(),
            NodeValue::Table(_) => None,
        }
    }

    pub fn is_table(&self) -> bool {
        match self.value {
            NodeValue::Item(item) => item.as_table_like().is_some(),
            NodeValue::Value(value) => value.as_inline_table().is_some(),
            NodeValue::Table(_) => true,
        }
    }

    pub fn origin(&self) -> Origin {
        match self.value {
            NodeValue::Item(Item::Table(table)) | NodeValue::Table(table) if table.is_implicit() => Origin::Implicit,
            NodeValue::Item(Item::Table(table)) | NodeValue::Table(table) if table.is_dotted() => Origin::Dotted,
            NodeValue::Item(Item::Table(_)) | NodeValue::Table(_) => Origin::Header,
            NodeValue::Item(Item::Value(TomlValue::InlineTable(_))) | NodeValue::Value(TomlValue::InlineTable(_)) => Origin::Inline,
            NodeValue::Item(_) | NodeValue::Value(_) => Origin::Value,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_array(&self) -> bool {
        match self.value {
            NodeValue::Item(item) => item.as_array().is_some() || item.as_array_of_tables().is_some(),
            NodeValue::Value(value) => value.as_array().is_some(),
            NodeValue::Table(_) => false,
        }
    }

    pub fn len(&self) -> usize {
        match self.value {
            NodeValue::Item(item) => item.as_table_like().map_or_else(
                || item.as_array().map_or_else(|| item.as_array_of_tables().map_or(0, |items| items.len()), |items| items.len()),
                |table| table.iter().count()),
            NodeValue::Value(value) => value.as_inline_table().map_or_else(|| value.as_array().map_or(0, |items| items.len()), |table| table.len()),
            NodeValue::Table(table) => table.len(),
        }
    }

    pub fn at(&self, index: usize) -> Option<Self> {
        match self.value {
            NodeValue::Item(item) => {
                if let Some(items) = item.as_array_of_tables() {
                    return items.get(index).map(|table| Self::new(NodeValue::Table(table), "", None, self.text));
                }
                item.as_array()?.get(index).map(|value| Self::new(NodeValue::Value(value), "", None, self.text))
            }
            NodeValue::Value(value) => value.as_array()?.get(index).map(|value| Self::new(NodeValue::Value(value), "", None, self.text)),
            NodeValue::Table(_) => None,
        }
    }

    pub fn children(self) -> impl Iterator<Item = Self> {
        let mut children = Vec::new();
        match self.value {
            NodeValue::Item(item) => {
                if let Some(table) = item.as_table_like() {
                    for (key, item) in table.iter() {
                        children.push(Self::new(NodeValue::Item(item), key, table.key(key).and_then(|key| key.span()), self.text));
                    }
                } else if let Some(table) = item.as_value().and_then(TomlValue::as_inline_table) {
                    for (key, value) in table.iter() {
                        children.push(Self::new(NodeValue::Value(value), key, table.key(key).and_then(|key| key.span()), self.text));
                    }
                } else if let Some(items) = item.as_array_of_tables() {
                    children.extend(items.iter().map(|table| Self::new(NodeValue::Table(table), "", None, self.text)));
                } else if let Some(items) = item.as_array() {
                    children.extend(items.iter().map(|value| Self::new(NodeValue::Value(value), "", None, self.text)));
                }
            }
            NodeValue::Value(value) => {
                if let Some(table) = value.as_inline_table() {
                    for (key, value) in table.iter() {
                        children.push(Self::new(NodeValue::Value(value), key, table.key(key).and_then(|key| key.span()), self.text));
                    }
                } else if let Some(items) = value.as_array() {
                    children.extend(items.iter().map(|value| Self::new(NodeValue::Value(value), "", None, self.text)));
                }
            }
            NodeValue::Table(table) => {
                for (key, item) in table.iter() {
                    children.push(Self::new(NodeValue::Item(item), key, table.key(key).and_then(|key| key.span()), self.text));
                }
            }
        }
        children.into_iter()
    }
}

pub fn with_read<'t, R>(text: &'t str, f: impl for<'id> FnOnce(&Doc<'t, 'id>) -> R) -> Result<R, Error> {
    let parsed = Document::parse(text).map_err(|error| {
        let at = error.span().map_or(0, |span| span.start);
        let message = error.message();
        let what = if message.contains("duplicate") {
            What::Duplicate { key: message.to_owned() }
        } else {
            What::Parse(message.to_owned())
        };
        Error { what, at }
    })?;
    Ok(f(&Doc { parsed, text, marker: PhantomData }))
}
