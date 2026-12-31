// SPDX-License-Identifier: MPL-2.0

use crate::value::{Object, Table, Value};
use serde::{
    Serialize, Serializer,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    ser::{self, SerializeMap, SerializeSeq},
};
use std::{
    cell::{Cell, RefCell},
    fmt,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringForm {
    Bytes,
    BytesAndText,
    // <llm-prose>
    /// JSON can't represent non-UTF-8 `Value::Bytes`, so `fit_for_json` removes them from
    /// messages before serializing with this form.
    // </llm-prose>
    Text,
}

pub struct Encoded<'a> {
    pub value: &'a Value,
    pub strings: StringForm,
}

impl Serialize for Encoded<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self { value, strings } = *self;
        let encoded = |value| Encoded { value, strings };
        match value {
            Value::Null => serializer.serialize_unit(),
            Value::Bool(value) => serializer.serialize_bool(*value),
            Value::Int(value) => serializer.serialize_i64(*value),
            Value::Real(value) => serializer.serialize_f64(*value),
            Value::Bytes(bytes) => match strings {
                StringForm::Bytes | StringForm::BytesAndText => {
                    serializer.serialize_bytes(bytes)
                }
                StringForm::Text => match str::from_utf8(bytes) {
                    Ok(text) => serializer.serialize_str(text),
                    Err(_) => Err(ser::Error::custom("a string isn't UTF-8")),
                },
            },
            Value::Text(text) => match strings {
                StringForm::Bytes => serializer.serialize_bytes(text.as_bytes()),
                StringForm::BytesAndText | StringForm::Text => {
                    serializer.serialize_str(text)
                }
            },
            Value::Array(values) => {
                let mut seq = serializer.serialize_seq(Some(values.len()))?;
                for value in values {
                    seq.serialize_element(&encoded(value))?;
                }
                seq.end()
            }
            Value::Table(table) => {
                let mut seq = serializer.serialize_seq(Some(table.rows().len()))?;
                for row in table.rows() {
                    seq.serialize_element(&EncodedRow { table, row, strings })?;
                }
                seq.end()
            }
            Value::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(&EncodedKey { key, strings }, &encoded(value))?;
                }
                map.end()
            }
        }
    }
}

struct EncodedRow<'a> {
    table: &'a Table,
    row: &'a [Value],
    strings: StringForm,
}

impl Serialize for EncodedRow<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self { table, row, strings } = *self;
        let mut map = serializer.serialize_map(Some(row.len()))?;
        for (column, value) in table.columns.iter().zip(row) {
            let key = EncodedKey { key: column, strings };
            map.serialize_entry(&key, &Encoded { value, strings })?;
        }
        map.end()
    }
}

// <llm-prose>
/// Watchman encodes BSER keys as byte strings, while JSON requires string keys.
// </llm-prose>
struct EncodedKey<'a> {
    key: &'a str,
    strings: StringForm,
}

impl Serialize for EncodedKey<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.strings {
            StringForm::Bytes | StringForm::BytesAndText => {
                serializer.serialize_bytes(self.key.as_bytes())
            }
            StringForm::Text => serializer.serialize_str(self.key),
        }
    }
}

pub struct ReadProgress {
    values_left: Cell<usize>,
    duplicate_key: RefCell<Option<String>>,
}

impl ReadProgress {
    pub fn new(max_values: usize) -> Self {
        Self { values_left: Cell::new(max_values), duplicate_key: RefCell::new(None) }
    }

    pub fn into_duplicate_key(self) -> Option<String> {
        self.duplicate_key.into_inner()
    }
}

#[derive(Clone, Copy)]
pub struct ValueSeed<'a>(pub &'a ReadProgress);

impl<'de> DeserializeSeed<'de> for ValueSeed<'_> {
    type Value = Value;

    fn deserialize<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Value, D::Error> {
        let Self(ReadProgress { values_left, duplicate_key: _ }) = self;
        let left = values_left.get().checked_sub(1);
        values_left.set(
            left.ok_or_else(|| de::Error::custom("the message has too many values"))?,
        );
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ValueSeed<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Int(value))
    }

    // <llm-prose>
    /// `serde_json` converts integers of 2^64 or more to floats before calling us, so we
    /// can't reject them here.
    // </llm-prose>
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Value, E> {
        let value = i64::try_from(value);
        value.map(Value::Int).map_err(|_| E::custom("a number is out of range"))
    }

    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Value, E> {
        // <llm-prose>
        // The daemon forwards some values, such as `state-enter` `metadata`, to other
        // clients that may use JSON, which can't represent infinity or NaN.
        // </llm-prose>
        if value.is_finite() {
            Ok(Value::Real(value))
        } else {
            Err(E::custom("a number isn't finite"))
        }
    }

    fn visit_str<E>(self, text: &str) -> Result<Value, E> {
        Ok(Value::text(text))
    }

    fn visit_bytes<E>(self, bytes: &[u8]) -> Result<Value, E> {
        Ok(Value::Bytes(bytes.to_vec()))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = seq.next_element_seed(self)? {
            values.push(value);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut entries = Object::new();
        while let Some(key) = map.next_key::<String>()? {
            if entries.contains_key(&key) {
                let mut duplicate = self.0.duplicate_key.borrow_mut();
                duplicate.get_or_insert_with(|| key.clone());
            }
            // <llm-prose>
            // Requests with duplicate keys are rejected, so keeping the last value
            // matters only for answers and files.
            // </llm-prose>
            entries.insert(key, map.next_value_seed(self)?);
        }
        Ok(Value::Object(entries))
    }
}
