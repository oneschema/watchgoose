// SPDX-License-Identifier: MPL-2.0

use crate::system::{name_from, shown_path};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub type Object = BTreeMap<String, Value>;

// <llm-prose>
/// A message value. Unlike `serde_json::Value`, it can hold non-UTF-8 strings such as
/// file names.
// </llm-prose>
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Value>),
    // <llm-prose>
    /// An array of objects sharing one set of keys, boxed to keep `Value` small. Decoding
    /// never produces this variant.
    // </llm-prose>
    Table(Box<Table>),
    Object(Object),
}

impl Value {
    pub fn text<S: Into<String>>(text: S) -> Self {
        Self::Text(text.into())
    }

    pub fn path(path: &Path) -> Self {
        Self::Bytes(shown_path(path).into_owned())
    }

    pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Self {
        Self::Object(object(entries))
    }

    pub fn as_bool(&self) -> Option<bool> {
        let Self::Bool(value) = self else { return None };
        Some(*value)
    }

    pub fn as_int(&self) -> Option<i64> {
        let Self::Int(value) = self else { return None };
        Some(*value)
    }

    // <llm-prose>
    /// Accepts both `Bytes` and `Text` because UTF-8 strings arrive as `Text` in JSON and
    /// as `Bytes` in BSER version 1.
    // </llm-prose>
    pub fn as_string(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            Self::Text(text) => Some(text.as_bytes()),
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Real(_)
            | Self::Array(_)
            | Self::Table(_)
            | Self::Object(_) => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        self.as_string().and_then(|bytes| str::from_utf8(bytes).ok())
    }

    pub fn as_path(&self) -> Option<Cow<'_, Path>> {
        self.as_string().and_then(name_from).map(|name| match name {
            Cow::Borrowed(name) => Path::new(name).into(),
            Cow::Owned(name) => PathBuf::from(name).into(),
        })
    }

    pub fn as_array(&self) -> Option<&[Value]> {
        let Self::Array(values) = self else { return None };
        Some(values)
    }

    pub fn as_table(&self) -> Option<&Table> {
        let Self::Table(table) = self else { return None };
        Some(table)
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.as_object()?.get(name)
    }

    pub fn as_object(&self) -> Option<&Object> {
        let Self::Object(entries) = self else { return None };
        Some(entries)
    }

    pub fn as_unsigned(&self) -> Option<u64> {
        self.as_int().and_then(|value| u64::try_from(value).ok())
    }

    pub fn as_str_list(&self) -> Option<Vec<&str>> {
        self.as_array()?.iter().map(Self::as_str).collect()
    }

    pub fn as_string_or_list(&self) -> Option<Vec<&[u8]>> {
        match self.as_array() {
            Some(list) => list.iter().map(Self::as_string).collect(),
            None => self.as_string().map(|string| vec![string]),
        }
    }

    // <llm-prose>
    /// Compares values like `==`, except `Bytes` and `Text` with the same bytes are equal
    /// (`Table` still uses `==`).
    ///
    /// We use this for trigger definitions because different client encodings send
    /// different string variants. Treating that as a change would kill the trigger's
    /// command and rerun it for all matching files.
    // </llm-prose>
    pub fn is_same_as(&self, other: &Self) -> bool {
        match self {
            Self::Bytes(_) | Self::Text(_) => self.as_string() == other.as_string(),
            Self::Array(values) => other.as_array().is_some_and(|others| {
                values.len() == others.len()
                    && values.iter().zip(others).all(|(a, b)| a.is_same_as(b))
            }),
            Self::Object(entries) => other.as_object().is_some_and(|others| {
                entries.len() == others.len()
                    && entries.iter().zip(others).all(
                        |((key, value), (other_key, other))| {
                            key == other_key && value.is_same_as(other)
                        },
                    )
            }),
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Real(_)
            | Self::Table(_) => self == other,
        }
    }

    pub fn is_utf8(&self) -> bool {
        match self {
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Real(_) | Self::Text(_) => {
                true
            }
            Self::Bytes(bytes) => str::from_utf8(bytes).is_ok(),
            Self::Array(values) => values.iter().all(Self::is_utf8),
            Self::Table(table) => table.cells.iter().all(Self::is_utf8),
            Self::Object(entries) => entries.values().all(Self::is_utf8),
        }
    }

    pub fn depth(&self) -> usize {
        let deepest = match self {
            Self::Null
            | Self::Bool(_)
            | Self::Int(_)
            | Self::Real(_)
            | Self::Bytes(_)
            | Self::Text(_) => return 0,
            Self::Array(values) => values.iter().map(Self::depth).max(),
            Self::Table(table) => {
                table.cells.iter().map(Self::depth).max().map(|depth| depth + 1)
            }
            Self::Object(entries) => entries.values().map(Self::depth).max(),
        };
        1 + deepest.unwrap_or(0)
    }

    pub fn memory_size(&self) -> usize {
        let contents = match self {
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Real(_) => 0,
            Self::Bytes(bytes) => bytes.len(),
            Self::Text(text) => text.len(),
            Self::Array(values) => values.iter().map(Self::memory_size).sum(),
            Self::Table(table) => table.cells.iter().map(Self::memory_size).sum(),
            Self::Object(entries) => entries
                .iter()
                .map(|(key, value)| size_of::<String>() + key.len() + value.memory_size())
                .sum(),
        };
        size_of::<Self>() + contents
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub columns: Vec<String>,
    pub cells: Vec<Value>,
}

impl Table {
    // <llm-prose>
    /// `chunks(0)` panics, so we use `max(1)`. A table without columns has no cells, so
    /// this still yields no rows.
    // </llm-prose>
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &[Value]> {
        self.cells.chunks(self.columns.len().max(1))
    }
}

pub fn count(count: usize) -> Value {
    Value::Int(i64::try_from(count).unwrap_or(i64::MAX))
}

pub fn ms(time: Duration) -> Value {
    Value::Int(i64::try_from(time.as_millis()).unwrap_or(i64::MAX))
}

pub fn precise_ms(time: Duration) -> Value {
    Value::Real((time.as_secs_f64() * 100_000.0).round() / 100.0)
}

pub fn object<const N: usize>(entries: [(&str, Value); N]) -> Object {
    entries.into_iter().map(|(key, value)| (key.to_owned(), value)).collect()
}

pub fn add_warning<W: AsRef<str>>(message: &mut Object, warning: Option<W>) {
    let Some(warning) = warning else { return };
    let warning = warning.as_ref();
    let warning = match message.get("warning").and_then(Value::as_str) {
        Some(earlier) => format!("{earlier}\n{warning}"),
        None => warning.to_owned(),
    };
    message.insert("warning".to_owned(), Value::Text(warning));
}

pub fn join_warnings(warnings: &[String]) -> Option<String> {
    (!warnings.is_empty()).then(|| warnings.join("\n"))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use hegel::{TestCase, generators as gs};

    #[hegel::composite]
    pub(crate) fn values(tc: &TestCase) -> Value {
        draw_value(tc, 3)
    }

    fn draw_value(tc: &TestCase, depth: u32) -> Value {
        let kinds: u8 = if depth == 0 { 5 } else { 8 };
        match tc.draw(gs::integers::<u8>().max_value(kinds)) {
            0 => Value::Null,
            1 => Value::Bool(tc.draw(gs::booleans())),
            2 => Value::Int(tc.draw(gs::integers::<i64>())),
            3 => Value::Real(
                tc.draw(gs::floats::<f64>().allow_nan(false).allow_infinity(false)),
            ),
            4 => Value::Bytes(tc.draw(gs::vecs(gs::integers::<u8>()).max_size(20))),
            5 => Value::Text(tc.draw(gs::text().max_size(20))),
            6 => {
                let len = tc.draw(gs::integers::<usize>().max_value(4));
                Value::Array((0..len).map(|_| draw_value(tc, depth - 1)).collect())
            }
            7 => {
                let mut columns = tc.draw(gs::vecs(gs::text().max_size(5)).max_size(3));
                columns.sort();
                columns.dedup();
                let height = tc.draw(gs::integers::<usize>().max_value(3));
                let columns =
                    if columns.is_empty() { vec!["name".to_owned()] } else { columns };
                let cells = 0..height * columns.len();
                let cells = cells.map(|_| draw_value(tc, depth - 1)).collect();
                Value::Table(Box::new(Table { columns, cells }))
            }
            _ => {
                let keys = tc.draw(gs::vecs(gs::text().max_size(5)).max_size(4));
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key, draw_value(tc, depth - 1)))
                        .collect(),
                )
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Strings {
        BytesAndText,
        BytesOnly,
        PreferText,
    }

    pub(crate) fn untabled(value: Value, strings: Strings) -> Value {
        let convert = |value| untabled(value, strings);
        match value {
            Value::Null | Value::Bool(_) | Value::Int(_) | Value::Real(_) => value,
            Value::Text(text) => match strings {
                Strings::BytesAndText | Strings::PreferText => Value::Text(text),
                Strings::BytesOnly => Value::Bytes(text.into_bytes()),
            },
            Value::Bytes(bytes) => match strings {
                Strings::BytesAndText | Strings::BytesOnly => Value::Bytes(bytes),
                Strings::PreferText => match String::from_utf8(bytes) {
                    Ok(text) => Value::Text(text),
                    Err(error) => Value::Bytes(error.into_bytes()),
                },
            },
            Value::Array(values) => {
                Value::Array(values.into_iter().map(convert).collect())
            }
            Value::Table(table) => {
                let rows = table.rows().map(|row| {
                    let columns = table.columns.iter().cloned();
                    Value::Object(columns.zip(row.iter().cloned().map(convert)).collect())
                });
                Value::Array(rows.collect())
            }
            Value::Object(entries) => Value::Object(
                entries.into_iter().map(|(key, value)| (key, convert(value))).collect(),
            ),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn short_times_have_two_decimal_places() {
        assert_eq!(precise_ms(Duration::from_nanos(1_234_567)), Value::Real(1.23));
    }
}
