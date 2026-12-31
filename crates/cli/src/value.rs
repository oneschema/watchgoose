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

    pub fn is_utf8(&self) -> bool {
        match self {
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Real(_) | Self::Text(_) => {
                true
            }
            Self::Bytes(bytes) => str::from_utf8(bytes).is_ok(),
            Self::Array(values) => values.iter().all(Self::is_utf8),
            Self::Object(entries) => entries.values().all(Self::is_utf8),
        }
    }

    pub fn memory_size(&self) -> usize {
        let contents = match self {
            Self::Null | Self::Bool(_) | Self::Int(_) | Self::Real(_) => 0,
            Self::Bytes(bytes) => bytes.len(),
            Self::Text(text) => text.len(),
            Self::Array(values) => values.iter().map(Self::memory_size).sum(),
            Self::Object(entries) => entries
                .iter()
                .map(|(key, value)| size_of::<String>() + key.len() + value.memory_size())
                .sum(),
        };
        size_of::<Self>() + contents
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
        let kinds: u8 = if depth == 0 { 5 } else { 7 };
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
