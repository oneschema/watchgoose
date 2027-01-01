// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! This module extends `serde_bser` with BSER version 1, templates, and checks on client
//! input.
// </llm-prose>

use crate::{
    codec::{Encoded, ReadProgress, StringForm, ValueSeed},
    value::Value,
};
use anyhow::{anyhow, bail};
use serde::{
    Serialize, Serializer,
    de::{DeserializeOwned, DeserializeSeed},
};
use serde_bser::de::{DeRead, Deserializer, Reference, SliceRead};
use std::error::Error as StdError;
use thiserror::Error;
use watchgoose_types::bser::{InvalidLen, MAGIC_V2, V2_PREFIX_LEN, decode_len};

pub const MAGIC_V1: [u8; 2] = [0, 1];

const CAPABILITY_DISABLE_UNICODE: u32 = 0x1;
const MAX_HEADER_LEN: usize = V2_PREFIX_LEN + 1 + size_of::<i64>();

const TAG_ARRAY: u8 = 0x00;
const TAG_OBJECT: u8 = 0x01;
const TAG_TEMPLATE: u8 = 0x0b;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V1,
    V2 { capabilities: u32 },
}

impl Version {
    fn strings(self) -> StringForm {
        match self {
            Self::V1 => StringForm::Bytes,
            Self::V2 { capabilities } => {
                if capabilities & CAPABILITY_DISABLE_UNICODE == 0 {
                    StringForm::BytesAndText
                } else {
                    StringForm::Bytes
                }
            }
        }
    }
}

pub fn encode(value: &Value, version: Version) -> Vec<u8> {
    // <llm-prose>
    // The header includes the body's length, so we reserve space up front to avoid
    // allocating a second copy of a large body.
    // </llm-prose>
    let mut message = vec![0; MAX_HEADER_LEN];
    encode_body(&mut message, value, version.strings());
    let mut header = match version {
        Version::V1 => MAGIC_V1.to_vec(),
        Version::V2 { capabilities } => {
            [MAGIC_V2.as_slice(), &capabilities.to_ne_bytes()].concat()
        }
    };
    header.append(&mut to_bser(&(message.len() - MAX_HEADER_LEN)));
    let unused = MAX_HEADER_LEN - header.len();
    message[unused..MAX_HEADER_LEN].copy_from_slice(&header);
    message.drain(..unused);
    message
}

pub fn read_file(message: &[u8]) -> Result<Value, DecodeError> {
    let too_short = || DecodeError("the file ends too early".to_owned());
    if !message.starts_with(&MAGIC_V2) {
        return Err(DecodeError("it isn't version 2 of BSER".to_owned()));
    }
    let rest = message.get(V2_PREFIX_LEN..).ok_or_else(too_short)?;
    let len = decode_len(rest)?.ok_or_else(too_short)?;
    let body = &rest[len.prefix..];
    if body.len() != len.body {
        return Err(DecodeError(format!(
            "it should have {} bytes after the length, but it has {}",
            len.body,
            body.len()
        )));
    }
    decode(body, Sender::File)
}

// <llm-prose>
/// Arrays and tables directly in the top-level object can be very long, so we encode them
/// in batches to save memory. This is also the only place that writes a template. A
/// nested `Table` becomes an ordinary array of objects.
// </llm-prose>
fn encode_body(body: &mut Vec<u8>, value: &Value, strings: StringForm) {
    let Some(entries) = value.as_object() else {
        body.append(&mut to_bser(&Encoded { value, strings }));
        return;
    };
    body.push(TAG_OBJECT);
    body.append(&mut to_bser(&entries.len()));
    for (key, value) in entries {
        body.append(&mut to_bser(&ByteString(key.as_bytes())));
        if let Some(table) = value.as_table() {
            let columns =
                table.columns.iter().map(|column| ByteString(column.as_bytes()));
            body.push(TAG_TEMPLATE);
            body.append(&mut to_bser(&columns.collect::<Vec<_>>()));
            body.append(&mut to_bser(&table.rows().len()));
            append_items(body, &table.cells, strings);
        } else if let Some(values) = value.as_array() {
            body.push(TAG_ARRAY);
            body.append(&mut to_bser(&values.len()));
            append_items(body, values, strings);
        } else {
            body.append(&mut to_bser(&Encoded { value, strings }));
        }
    }
}

// <llm-prose>
/// We encode in batches so no temporary buffer duplicates a long list, stripping each
/// batch's array tag and length.
// </llm-prose>
fn append_items(body: &mut Vec<u8>, values: &[Value], strings: StringForm) {
    const STEP: usize = 1024;
    for values in values.chunks(STEP) {
        let encoded = values.iter().map(|value| Encoded { value, strings });
        let array = to_bser(&encoded.collect::<Vec<_>>());
        let header_len = 1 + to_bser(&values.len()).len();
        body.extend_from_slice(&array[header_len..]);
    }
}

// <llm-prose>
/// Strips the version 2 message header. The bare bytes also work in version 1 as long as
/// `value` contains no UTF-8 strings.
// </llm-prose>
fn to_bser<T: Serialize>(value: &T) -> Vec<u8> {
    let mut message = serde_bser::ser::serialize(Vec::new(), value)
        .expect("values have known lengths, and writing to memory can't fail");
    let len = decode_len(&message[V2_PREFIX_LEN..])
        .expect("the length is valid")
        .expect("the message is complete");
    message.drain(..V2_PREFIX_LEN + len.prefix);
    message
}

// <llm-prose>
/// Like `from_value`, this encodes and decodes a BSER message, which is fine for small
/// messages.
// </llm-prose>
pub fn to_value<T: Serialize>(value: &T) -> Result<Value, DecodeError> {
    let message = encode_typed(value)?;
    let len = decode_len(&message[V2_PREFIX_LEN..])?.expect("the message is complete");
    decode(&message[V2_PREFIX_LEN + len.prefix..], Sender::Daemon)
}

pub fn encode_typed<T: Serialize>(message: &T) -> Result<Vec<u8>, DecodeError> {
    serde_bser::ser::serialize(Vec::new(), message).map_err(DecodeError::new)
}

pub fn from_value<T: DeserializeOwned>(value: &Value) -> Result<T, DecodeError> {
    let message = encode(value, Version::V2 { capabilities: 0 });
    serde_bser::from_slice(&message).map_err(DecodeError::new)
}

// <llm-prose>
/// Rejects unknown fields so we don't silently ignore something the client asked for.
// </llm-prose>
pub fn from_request<T: DeserializeOwned>(value: &Value) -> Result<T, DecodeError> {
    let message = encode(value, Version::V2 { capabilities: 0 });
    let mut deserializer =
        Deserializer::new(SliceRead::new(&message)).map_err(DecodeError::new)?;
    let mut unknown = None;
    let request = serde_ignored::deserialize(&mut deserializer, |path| {
        unknown.get_or_insert_with(|| path.to_string());
    });
    let request = request.map_err(DecodeError::new)?;
    match unknown {
        None => Ok(request),
        Some(field) => Err(DecodeError(format!(
            "unknown field `{field}`. If it's spelled correctly, it needs a newer watchgoose"
        ))),
    }
}

struct ByteString<'a>(&'a [u8]);

impl Serialize for ByteString<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct DecodeError(String);

impl DecodeError {
    fn new<E>(error: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        // <llm-prose>
        // Without `{:#}` to include causes, some `serde_bser` errors say only "reader
        // error while deserializing".
        // </llm-prose>
        Self(format!("{:#}", anyhow::Error::new(error)))
    }
}

impl From<InvalidLen> for DecodeError {
    fn from(error: InvalidLen) -> Self {
        Self(error.to_string())
    }
}

// <llm-prose>
/// Maximum values in a client request, including nested ones. A byte limit isn't enough
/// because a one-byte BSER null is much larger once decoded.
// </llm-prose>
const MAX_REQUEST_VALUES: usize = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    Daemon,
    Client,
    // <llm-prose>
    /// A file written by the daemon that may be damaged. Its value count isn't limited
    /// because the daemon must be able to read back everything it saved.
    // </llm-prose>
    File,
}

impl Sender {
    pub fn max_values(self) -> usize {
        match self {
            Self::Daemon | Self::File => usize::MAX,
            Self::Client => MAX_REQUEST_VALUES,
        }
    }
}

pub fn decode(body: &[u8], sender: Sender) -> Result<Value, DecodeError> {
    decode_with(body, sender, &ReadProgress::new(sender.max_values()))
}

pub fn decode_with(
    body: &[u8],
    sender: Sender,
    progress: &ReadProgress,
) -> Result<Value, DecodeError> {
    let header = [&MAGIC_V2[..], &[0; 4], &to_bser(&body.len())].concat();
    let read = BodyRead { header, body, index: 0, sender };
    let mut deserializer = Deserializer::new(read).map_err(DecodeError::new)?;
    let value =
        ValueSeed(progress).deserialize(&mut deserializer).map_err(DecodeError::new)?;
    deserializer.end().map_err(DecodeError::new)?;
    Ok(value)
}

// <llm-prose>
/// We can't use `serde_bser`'s built-in readers because they can panic on a negative
/// string length, and the stream reader allocates the full length up front. This reader
/// also prepends the version 2 header `serde_bser` requires.
// </llm-prose>
struct BodyRead<'de> {
    header: Vec<u8>,
    body: &'de [u8],
    index: usize,
    sender: Sender,
}

impl BodyRead<'_> {
    fn is_in_body(&self) -> bool {
        self.index >= self.header.len()
    }

    fn rest(&self) -> &[u8] {
        match self.index.checked_sub(self.header.len()) {
            Some(index) => self.body.get(index..).unwrap_or_default(),
            None => &self.header[self.index..],
        }
    }
}

impl<'de> DeRead<'de> for BodyRead<'de> {
    fn next(&mut self) -> anyhow::Result<u8> {
        let byte = self.peek()?;
        self.discard();
        Ok(byte)
    }

    fn peek(&mut self) -> anyhow::Result<u8> {
        let byte = self.rest().first().copied();
        let byte = byte.ok_or_else(|| anyhow!("the message ends too early"))?;
        // <llm-prose>
        // A tiny template can expand to any number of objects, for example with no keys.
        //
        // A `0x0b` inside a string or number is safe because `serde_bser` 0.4.0 reads
        // their contents with `next_bytes`, calls `peek` only for type codes, and never
        // calls `next`.
        // </llm-prose>
        if byte == TAG_TEMPLATE && self.is_in_body() {
            match self.sender {
                Sender::Client => bail!("templates aren't accepted in requests"),
                Sender::File => bail!("templates aren't accepted in files"),
                Sender::Daemon => {}
            }
        }
        Ok(byte)
    }

    fn read_count(&self) -> usize {
        self.index
    }

    fn discard(&mut self) {
        self.index += 1;
    }

    fn next_bytes<'s>(
        &'s mut self,
        len: usize,
        _scratch: &'s mut Vec<u8>,
    ) -> anyhow::Result<Reference<'de, 's, [u8]>> {
        if len > self.rest().len() {
            bail!("the message ends too early, or a length is negative");
        }
        let start = self.index;
        self.index += len;
        Ok(match start.checked_sub(self.header.len()) {
            Some(start) => Reference::Borrowed(&self.body[start..start + len]),
            None => Reference::Copied(&self.header[start..start + len]),
        })
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::value::{
        Table,
        testing::{Strings, untabled, values},
    };
    use hegel::{TestCase, generators as gs};

    const V2: Version = Version::V2 { capabilities: 0 };
    const V2_WITHOUT_UNICODE: Version =
        Version::V2 { capabilities: CAPABILITY_DISABLE_UNICODE };

    fn body(message: &[u8], version: Version) -> &[u8] {
        let header = match version {
            Version::V1 => MAGIC_V1.len(),
            Version::V2 { .. } => V2_PREFIX_LEN,
        };
        let rest = &message[header..];
        let len = decode_len(rest).expect("length is valid").expect("length is complete");
        let body = &rest[len.prefix..];
        assert_eq!(len.body, body.len(), "the length covers the rest of the message");
        body
    }

    #[test]
    fn encodes_the_documented_examples() {
        let value = Value::Array(vec![Value::text("Tom"), Value::text("Jerry")]);
        assert_eq!(
            encode(&value, Version::V1),
            b"\x00\x01\x03\x11\x00\x03\x02\x02\x03\x03Tom\x02\x03\x05Jerry",
        );
        assert_eq!(
            encode(&Value::text("Tom"), V2),
            b"\x00\x02\x00\x00\x00\x00\x03\x06\x0d\x03\x03Tom",
        );
        assert_eq!(
            encode(&Value::text("Tom"), V2_WITHOUT_UNICODE),
            [&MAGIC_V2[..], &1u32.to_ne_bytes(), b"\x03\x06\x02\x03\x03Tom"].concat(),
        );

        let table = Table {
            columns: vec!["name".to_owned(), "age".to_owned()],
            cells: vec![
                Value::text("fred"),
                Value::Int(20),
                Value::text("pete"),
                Value::Int(30),
            ],
        };
        let value = Value::object([("people", Value::Table(Box::new(table)))]);
        let expected: &[u8] = b"\x01\x03\x01\x02\x03\x06people\
            \x0b\x00\x03\x02\x02\x03\x04name\x02\x03\x03age\x03\x02\
            \x02\x03\x04fred\x03\x14\x02\x03\x04pete\x03\x1e";
        let message = encode(&value, Version::V1);
        assert_eq!(body(&message, Version::V1), expected);
    }

    // <llm-prose>
    // `append_items` encodes 1,024 items per batch, so the first three lengths give
    // 2,046, 2,048, and 2,050 values, stopping right before, exactly at, and right after
    // the end of the second batch.
    // </llm-prose>
    #[test]
    fn long_lists_are_complete() {
        for len in [1023, 1024, 1025, 5000] {
            let cells: Vec<Value> = (0..len * 2).map(Value::Int).collect();
            let columns = vec!["a".to_owned(), "b".to_owned()];
            let table = Table { columns, cells: cells.clone() };
            let value = Value::object([
                ("list", Value::Array(cells)),
                ("table", Value::Table(Box::new(table))),
            ]);
            let message = encode(&value, V2);
            let decoded = decode(body(&message, V2), Sender::Daemon);
            let decoded = decoded.expect("the message is valid");
            assert_eq!(decoded, untabled(value, Strings::BytesAndText));
        }
    }

    #[test]
    fn integers_use_the_smallest_width() {
        for (value, size) in [
            (0, 2),
            (127, 2),
            (-128, 2),
            (128, 3),
            (-129, 3),
            (32_767, 3),
            (32_768, 5),
            (-32_769, 5),
            (i32::MAX.into(), 5),
            (i64::from(i32::MAX) + 1, 9),
            (i64::MAX, 9),
            (i64::MIN, 9),
        ] {
            let message = encode(&Value::Int(value), V2);
            let body = body(&message, V2);
            assert_eq!(body.len(), size, "{value}");
            assert_eq!(decode(body, Sender::Client), Ok(Value::Int(value)));
        }
    }

    #[hegel::composite]
    fn versions(tc: &TestCase) -> Version {
        tc.draw(gs::sampled_from(vec![Version::V1, V2, V2_WITHOUT_UNICODE]))
    }

    #[hegel::test(test_cases = 5000)]
    fn values_round_trip(tc: TestCase) {
        let value = tc.draw(values());
        let version = tc.draw(versions());
        // <llm-prose>
        // Only a `Table` directly in the top-level object is encoded as a template.
        // </llm-prose>
        let value = Value::object([("files", value)]);
        let message = encode(&value, version);
        let strings = match version.strings() {
            StringForm::Bytes => Strings::BytesOnly,
            StringForm::BytesAndText => Strings::BytesAndText,
            StringForm::Text => panic!("BSER has byte strings"),
        };
        let decoded = decode(body(&message, version), Sender::Daemon);
        assert_eq!(decoded, Ok(untabled(value, strings)));
    }

    #[hegel::test(test_cases = 5000)]
    fn arbitrary_bytes_decode_or_fail_cleanly(tc: TestCase) {
        // <llm-prose>
        // BSER type codes and short lengths are small, so bytes up to `0x0e` usually
        // reach deeper into the decoder.
        // </llm-prose>
        let small = gs::integers::<u8>().max_value(0x0e);
        let bytes = if tc.draw(gs::booleans()) {
            tc.draw(gs::vecs(small).max_size(200))
        } else {
            tc.draw(gs::vecs(gs::integers::<u8>()).max_size(200))
        };
        let _ = decode_len(&bytes);
        if let Ok(value) = decode(&bytes, Sender::Client) {
            let message = encode(&value, V2);
            assert_eq!(decode(body(&message, V2), Sender::Client), Ok(value));
        }
    }

    #[hegel::test(test_cases = 3000)]
    fn every_part_of_a_message_is_needed(tc: TestCase) {
        let message = encode(&tc.draw(values()), V2);
        let body = body(&message, V2);
        let end = tc.draw(gs::integers::<usize>().max_value(body.len() - 1));
        decode(&body[..end], Sender::Daemon).expect_err("the message is cut short");
        let longer = [body, &[0x0a]].concat();
        decode(&longer, Sender::Daemon).expect_err("the message has extra bytes");
    }

    #[hegel::test(test_cases = 3000)]
    fn a_file_is_read_whole_or_not_at_all(tc: TestCase) {
        let value = untabled(tc.draw(values()), Strings::BytesAndText);
        let file = encode(&value, V2);
        assert_eq!(read_file(&file), Ok(value));
        let end = tc.draw(gs::integers::<usize>().max_value(file.len() - 1));
        read_file(&file[..end]).expect_err("the file is cut short");
        let extra = tc.draw(gs::vecs(gs::integers::<u8>()).min_size(1).max_size(9));
        read_file(&[file, extra].concat()).expect_err("the file has extra bytes");
    }

    #[hegel::test(test_cases = 5000)]
    fn a_damaged_file_is_read_or_fails_cleanly(tc: TestCase) {
        let mut file = encode(&untabled(tc.draw(values()), Strings::BytesAndText), V2);
        for _ in 0..tc.draw(gs::integers::<usize>().min_value(1).max_value(4)) {
            let index = tc.draw(gs::integers::<usize>().max_value(file.len() - 1));
            file[index] = tc.draw(gs::integers::<u8>());
        }
        if let Ok(value) = read_file(&file) {
            assert_eq!(read_file(&encode(&value, V2)), Ok(value));
        }
    }

    #[test]
    fn a_template_in_a_file_is_refused() {
        let body = [&b"\x0b\x00\x03\x00\x06"[..], &i64::MAX.to_ne_bytes()].concat();
        let mut file = [&MAGIC_V2[..], &[0; 4], &to_bser(&body.len())].concat();
        file.extend(body);
        let error = DecodeError(
            "reader error while deserializing: templates aren't accepted in files"
                .to_owned(),
        );
        assert_eq!(read_file(&file), Err(error));
    }

    #[test]
    fn the_number_of_values_in_a_request_is_limited() {
        let largest = Value::Array(vec![Value::Null; MAX_REQUEST_VALUES - 1]);
        let message = encode(&largest, V2);
        assert_eq!(decode(body(&message, V2), Sender::Client), Ok(largest));

        let too_large = Value::Array(vec![Value::Null; MAX_REQUEST_VALUES]);
        let message = encode(&too_large, V2);
        let error = DecodeError(
            "error while deserializing BSER: the message has too many values".to_owned(),
        );
        assert_eq!(decode(body(&message, V2), Sender::Client), Err(error));
        assert_eq!(decode(body(&message, V2), Sender::Daemon), Ok(too_large));
    }

    #[test]
    fn hostile_messages_are_rejected() {
        let int64 = |value: i64| [&[0x06][..], &value.to_ne_bytes()].concat();
        let not_finite = [&[0x07][..], &f64::NAN.to_ne_bytes()].concat();
        for (what, body) in [
            ("a negative string length", b"\x02\x03\xff".to_vec()),
            ("a huge string", [&[0x02][..], &int64(1 << 40)].concat()),
            ("the longest string", [&[0x02][..], &int64(i64::MAX)].concat()),
            ("a huge array", [&[0x00][..], &int64(i64::MAX)].concat()),
            ("a negative array length", b"\x00\x03\xff".to_vec()),
            (
                "a template without keys",
                [&b"\x0b\x00\x03\x00"[..], &int64(i64::MAX)].concat(),
            ),
            ("deep nesting", b"\x00\x03\x01".repeat(1_000_000)),
            ("a number that isn't finite", not_finite),
        ] {
            assert!(decode(&body, Sender::Client).is_err(), "{what}");
        }
        let template = [&b"\x0b\x00\x03\x00"[..], &int64(i64::MAX)].concat();
        let error = DecodeError(
            "reader error while deserializing: templates aren't accepted in requests"
                .to_owned(),
        );
        assert_eq!(decode(&template, Sender::Client), Err(error));
    }
}
