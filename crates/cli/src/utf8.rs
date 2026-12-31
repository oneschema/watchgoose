// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! We omit non-UTF-8 strings from JSON with a warning rather than converting lossily,
//! because two file names could otherwise collide.
// </llm-prose>

use crate::value::{Object, Value, add_warning};
use std::{borrow::Cow, io};
use thiserror::Error;

// <llm-prose>
/// Omits any top-level field containing a non-UTF-8 string before JSON encoding,
/// recording it in `warning`.
///
/// Fields are dropped whole because removing only part of one would be misleading. A
/// message that is all UTF-8 is returned unchanged, whatever its type. `fit_for_json`
/// fails only if `message` isn't an object and contains a non-UTF-8 string.
// </llm-prose>
pub fn fit_for_json(message: &Value) -> Result<Cow<'_, Value>, NotUtf8> {
    if message.is_utf8() {
        return Ok(Cow::Borrowed(message));
    }
    let fields = message.as_object().ok_or(NotUtf8)?;
    let mut fitting = Object::new();
    let mut left_out = Vec::new();
    for (name, value) in fields {
        if value.is_utf8() {
            fitting.insert(name.clone(), value.clone());
        } else {
            left_out.push(name);
        }
    }
    for name in left_out {
        add_warning(
            &mut fitting,
            Some(format!(
                "The field `{name}` was left out, because it has a string that isn't UTF-8, \
                 and JSON can't hold it. Clients that use BSER get it"
            )),
        );
    }
    Ok(Cow::Owned(Value::Object(fitting)))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error(
    "it has a string that isn't UTF-8, and JSON can't hold it. Use BSER instead, for example \
     with --server-encoding=bser"
)]
pub struct NotUtf8;

impl From<NotUtf8> for io::Error {
    fn from(error: NotUtf8) -> Self {
        Self::new(io::ErrorKind::InvalidInput, error)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::value::{object, testing::values};
    use hegel::{TestCase, generators as gs};

    #[test]
    fn a_field_that_json_cant_hold_is_named_in_the_warning() {
        let odd = Value::Array(vec![Value::text("a"), Value::Bytes(b"\xff".to_vec())]);
        let message = Value::object([
            ("metadata", odd),
            ("root", Value::Bytes(b"/root".to_vec())),
            ("warning", Value::text("another")),
        ]);
        let expected = object([
            ("root", Value::Bytes(b"/root".to_vec())),
            (
                "warning",
                Value::text(
                    "another\nThe field `metadata` was left out, because it has a string \
                     that isn't UTF-8, and JSON can't hold it. Clients that use BSER get it",
                ),
            ),
        ]);
        let fitting = fit_for_json(&message).expect("a message can lose fields");
        assert_eq!(*fitting, Value::Object(expected));
    }

    #[hegel::test(test_cases = 3000)]
    fn a_message_that_fits_is_unchanged_and_others_are_made_to_fit(tc: TestCase) {
        let mut message = Object::new();
        for name in tc.draw(gs::vecs(gs::text().max_size(3)).max_size(4)) {
            message.insert(name, tc.draw(values()));
        }
        let message = Value::Object(message);
        let fitting = fit_for_json(&message).expect("a message can lose fields");
        assert!(fitting.is_utf8(), "{fitting:?}");
        assert_eq!(*fitting == message, message.is_utf8());
        assert_eq!(fit_for_json(&fitting), Ok(Cow::Borrowed(&*fitting)));
    }
}
