//! Lower only a parsed TOML subtree into format-neutral values, preserving key order.

use core::alloc::Allocator;

use blaze_own::{String, Vec};
use toml_edit::{Item, Value as TomlValue};

use crate::{Int, Map, Value};

/// A parsed TOML table, value, or array of tables in `alloc`.
pub fn from_item_in<A: Allocator + Clone>(item: &Item, alloc: A) -> Result<Value<A>, &'static str> {
    fn table<A: Allocator + Clone>(table: &toml_edit::Table, depth: usize, alloc: A) -> Result<Value<A>, &'static str> {
        if depth >= 64 { return Err("TOML table nesting exceeds 64"); }
        let mut out = Map::new_in(alloc.clone());
        for (key, item) in table.iter() {
            out.insert(String::from_str_in(key, alloc.clone()), from_item(item, depth + 1, alloc.clone())?);
        }
        Ok(Value::Map(out))
    }

    fn from_item<A: Allocator + Clone>(item: &Item, depth: usize, alloc: A) -> Result<Value<A>, &'static str> {
        match item {
            Item::None => Err("an absent TOML value"),
            Item::Value(value) => from_value(value, depth, alloc),
            Item::Table(value) => table(value, depth, alloc),
            Item::ArrayOfTables(tables) => {
                if depth >= 64 { return Err("TOML array nesting exceeds 64"); }
                let mut out = Vec::new_in(alloc.clone());
                for table_value in tables.iter() {
                    out.push(table(table_value, depth + 1, alloc.clone())?);
                }
                Ok(Value::List(out))
            }
        }
    }

    fn from_value<A: Allocator + Clone>(value: &TomlValue, depth: usize, alloc: A) -> Result<Value<A>, &'static str> {
        Ok(match value {
            TomlValue::String(value) => Value::Text(String::from_str_in(value.value(), alloc)),
            TomlValue::Integer(value) => Value::Int(Int::from_i64(*value.value())),
            TomlValue::Float(value) => Value::Float(*value.value()),
            TomlValue::Boolean(value) => Value::Bool(*value.value()),
            TomlValue::Datetime(value) => Value::Text(blaze_own::format_in!(alloc, "{}", value.value())),
            TomlValue::Array(items) => {
                if depth >= 64 { return Err("TOML array nesting exceeds 64"); }
                let mut out = Vec::new_in(alloc.clone());
                for item in items.iter() {
                    out.push(from_value(item, depth + 1, alloc.clone())?);
                }
                Value::List(out)
            }
            TomlValue::InlineTable(fields) => {
                if depth >= 64 { return Err("TOML table nesting exceeds 64"); }
                let mut out = Map::new_in(alloc.clone());
                for (key, item) in fields.iter() {
                    out.insert(String::from_str_in(key, alloc.clone()), from_value(item, depth + 1, alloc.clone())?);
                }
                Value::Map(out)
            }
        })
    }

    from_item(item, 0, alloc)
}
