//! Strict bounded maintenance input decoded with serde_json.

use std::io::Read;
use serde_json::{Map, Value};
use super::json;

/// What is wrong with the input, naming the field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputError(pub String);

/// A struct read from a JSON object.
pub(crate) trait Input: Sized {
    /// Every field's name, in the struct's order.
    const FIELDS: &'static [&'static str];

    /// The struct from the object's fields, each read with one of [`Fields`]' methods.
    fn parse(fields: &Fields<'_>) -> Result<Self, InputError>;
}

/// The JSON value of `text`: inline, the path of a file, or `-` for standard input.
pub(crate) fn read(text: &str) -> Result<Value, InputError> {
    // Read one byte past the parser's limit so a valid prefix cannot hide a longer input.
    // Apply the bound before buffering, even for a pipe or a file with no reported size.
    let limit = json::MAX_BYTES;
    let probe = u64::try_from(limit).map_err(|e| InputError(format!("JSON byte limit: {e}")))?
        .checked_add(1).ok_or_else(|| InputError("JSON byte limit leaves no room for lookahead".to_owned()))?;
    let mut held = Vec::new();
    let bytes = if text == "-" {
        std::io::stdin().take(probe).read_to_end(&mut held).map_err(|e| InputError(e.to_string()))?;
        held.as_slice()
    } else if !text.trim_start().starts_with(['{', '[']) {
        // `Path(text).read_text()`: the path as `Path` writes it (`""` is `.`), in the error too.
        let path = text.to_owned();
        std::fs::File::open(&path)
            .and_then(|file| file.take(probe).read_to_end(&mut held))
            .map_err(|e| InputError(super::os_error(&e, &path)))?;
        held.as_slice()
    } else {
        text.as_bytes()
    };
    if bytes.len() > limit {
        return Err(InputError(format!("the input exceeds the JSON limit of {limit} bytes")));
    }
    // The JSON boundary refuses repeated keys before typed decoding.
    json::parse_bytes(bytes).map_err(|e| InputError(format!("the input is not JSON: {e}")))
}

/// `T` read from the JSON `text` (inline, a path, or `-`); ends the script naming what is wrong.
pub(crate) fn parse<T: Input>(text: &str, script: &str) -> T {
    match read(text).and_then(|value| of::<T>(&value, "")) {
        Ok(it) => it,
        Err(InputError(message)) => super::fail(script, &message),
    }
}

/// `T` from `value`, the object at `where_` (empty for the input itself).
pub(crate) fn of<T: Input>(value: &Value, where_: &str) -> Result<T, InputError> {
    let Value::Object(given) = value else {
        let what = if where_.is_empty() { "the input" } else { where_ };
        return Err(InputError(format!("{what} is a JSON object, not {}", json::to_string(value))));
    };
    let prefix = if where_.is_empty() { String::new() } else { format!("{where_}.") };
    let mut unknown: Vec<&str> = given.iter().map(|(key, _)| key.as_str()).filter(|key| !T::FIELDS.contains(key)).collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        let names: Vec<String> = unknown.iter().map(|it| format!("{prefix}{it}")).collect();
        let mut fields = T::FIELDS.to_vec();
        fields.sort_unstable();
        return Err(InputError(format!(
            "no field {} (the fields are {})",
            names.join(", "),
            fields.join(", ")
        )));
    }
    T::parse(&Fields { given, prefix })
}

/// The fields of one JSON object, read by name.
pub(crate) struct Fields<'a> {
    given: &'a Map<String, Value>,
    prefix: String,
}

impl Fields<'_> {
    /// The field's value when it was given.
    pub(crate) fn get(&self, name: &str) -> Option<&Value> {
        self.given.get(name)
    }

    /// The field's name with the path to it: `engine.blaze`.
    pub(crate) fn at(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    fn required<T>(&self, name: &str, default: Option<T>) -> Result<T, InputError> {
        default.ok_or_else(|| InputError(format!("field {} is required", self.at(name))))
    }

    fn not_a(&self, name: &str, kind: &str, value: &Value) -> InputError {
        InputError(format!("{} is a {kind}, not {}", self.at(name), json::to_string(value)))
    }

    /// A `str` field; `default: None` makes it required.
    pub(crate) fn str(&self, name: &str, default: Option<&str>) -> Result<String, InputError> {
        match self.get(name) {
            None => self.required(name, default.map(str::to_owned)),
            Some(Value::String(it)) => Ok(it.as_str().to_owned()),
            Some(other) => Err(self.not_a(name, "str", other)),
        }
    }

    /// An `int` field. A bool is not an int, and neither is `1.0`; one past `i64` is refused.
    pub(crate) fn int(&self, name: &str, default: Option<i64>) -> Result<i64, InputError> {
        match self.get(name) {
            None => self.required(name, default),
            Some(value @ Value::Number(n)) if n.is_i64() || n.is_u64() => {
                n.as_i64().ok_or_else(|| self.not_a(name, "int", value))
            }
            Some(other) => Err(self.not_a(name, "int", other)),
        }
    }

    /// A `float` field. JSON's `1` is not a float's `1.0`.
    pub(crate) fn float(&self, name: &str, default: Option<f64>) -> Result<f64, InputError> {
        match self.get(name) {
            None => self.required(name, default),
            Some(value @ Value::Number(n)) if n.is_f64() => n.as_f64().ok_or_else(|| self.not_a(name, "float", value)),
            Some(other) => Err(self.not_a(name, "float", other)),
        }
    }

    /// A `bool` field.
    pub(crate) fn bool(&self, name: &str, default: Option<bool>) -> Result<bool, InputError> {
        match self.get(name) {
            None => self.required(name, default),
            Some(Value::Bool(it)) => Ok(*it),
            Some(other) => Err(self.not_a(name, "bool", other)),
        }
    }

    /// A `Literal[...]` of strings: one of `allowed`.
    pub(crate) fn one_of(&self, name: &str, allowed: &[&str], default: Option<&str>) -> Result<String, InputError> {
        match self.get(name) {
            None => self.required(name, default.map(str::to_owned)),
            Some(Value::String(it)) if allowed.contains(&it.as_str()) => Ok(it.as_str().to_owned()),
            Some(other) => Err(self.not_one_of(name, allowed, other)),
        }
    }

    fn not_one_of(&self, name: &str, allowed: &[&str], value: &Value) -> InputError {
        let listed: Vec<String> = allowed.iter().map(|it| json::to_string(&json::text(it))).collect();
        InputError(format!("{} is one of {}, not {}", self.at(name), listed.join(", "), json::to_string(value)))
    }

    /// A `Literal[...] | None` of strings whose default is `None`.
    pub(crate) fn one_of_or_null(&self, name: &str, allowed: &[&str]) -> Result<Option<String>, InputError> {
        match self.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(it)) if allowed.contains(&it.as_str()) => Ok(Some(it.as_str().to_owned())),
            Some(other) => Err(InputError(format!(
                "{} or {} is null, not {}",
                self.not_one_of(name, allowed, other).0,
                self.at(name),
                json::to_string(other)
            ))),
        }
    }

    /// A `str | None` field whose default is `None`.
    pub(crate) fn str_or_null(&self, name: &str) -> Result<Option<String>, InputError> {
        match self.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(it)) => Ok(Some(it.as_str().to_owned())),
            Some(other) => Err(InputError(format!(
                "{} or {} is null, not {}",
                self.not_a(name, "str", other).0,
                self.at(name),
                json::to_string(other)
            ))),
        }
    }

    /// A `tuple[str, ...]` field, empty when it was not given.
    pub(crate) fn strs(&self, name: &str) -> Result<Vec<String>, InputError> {
        let Some(value) = self.get(name) else { return Ok(Vec::new()) };
        let Value::Array(items) = value else { return Err(self.not_a(name, "list", value)) };
        items
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                Value::String(it) => Ok(it.as_str().to_owned()),
                other => Err(InputError(format!("{}[{i}] is a str, not {}", self.at(name), json::to_string(other)))),
            })
            .collect()
    }

    /// A required `tuple[str, ...]` field.
    pub(crate) fn strs_required(&self, name: &str) -> Result<Vec<String>, InputError> {
        match self.get(name) {
            None => self.required(name, None),
            Some(_) => self.strs(name),
        }
    }

    /// A `tuple[Literal[...], ...]` field of strings, `default` when it was not given.
    pub(crate) fn ones_of(&self, name: &str, allowed: &[&str], default: &[&str]) -> Result<Vec<String>, InputError> {
        let Some(value) = self.get(name) else { return Ok(default.iter().map(|it| (*it).to_owned()).collect()) };
        let Value::Array(items) = value else { return Err(self.not_a(name, "list", value)) };
        items
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                Value::String(it) if allowed.contains(&it.as_str()) => Ok(it.as_str().to_owned()),
                other => Err(self.not_one_of(&format!("{name}[{i}]"), allowed, other)),
            })
            .collect()
    }

    /// A `tuple[T, ...]` field of objects, each read into `T`; `required` refuses its absence,
    /// and otherwise it is empty when not given.
    pub(crate) fn objects<T: Input>(&self, name: &str, required: bool) -> Result<Vec<T>, InputError> {
        let Some(value) = self.get(name) else {
            return if required { self.required(name, None) } else { Ok(Vec::new()) };
        };
        let Value::Array(items) = value else { return Err(self.not_a(name, "list", value)) };
        items.iter().enumerate().map(|(i, item)| of::<T>(item, &format!("{}[{i}]", self.at(name)))).collect()
    }

    /// An `Any` field: the value as given, null when it was not.
    pub(crate) fn any(&self, name: &str) -> Value {
        self.get(name).cloned().unwrap_or(Value::Null)
    }

    /// A field that is itself an object read into `T`, required: its absence and a null are
    /// refused.
    pub(crate) fn object_required<T: Input>(&self, name: &str) -> Result<T, InputError> {
        match self.get(name) {
            None => self.required(name, None),
            Some(value) => of::<T>(value, &self.at(name)),
        }
    }

    /// A field that is itself an object read into `T`, `None` when it was not given or is null
    /// (`T | None = None`); `required` refuses its absence.
    pub(crate) fn object<T: Input>(&self, name: &str, required: bool) -> Result<Option<T>, InputError> {
        match self.get(name) {
            None if required => Err(InputError(format!("field {} is required", self.at(name)))),
            None => Ok(None),
            Some(Value::Null) if !required => Ok(None),
            Some(value) if required => of::<T>(value, &self.at(name)).map(Some),
            // `T | None`: Python tries each member and joins what each said.
            Some(value) => of::<T>(value, &self.at(name)).map(Some).map_err(|InputError(said)| {
                InputError(format!("{said} or {} is null, not {}", self.at(name), json::to_string(value)))
            }),
        }
    }
}
