// SPDX-License-Identifier: MPL-2.0

use crate::samples;
use hegel::{TestCase, generators as gs};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;
use watchgoose_types_versions::v1::{
    error::{SystemError, SystemErrorKind},
    hello::HelloAnswer,
    path_status::{PathState, WatchedPath},
    paths::PathBytes,
    query::QueryResult,
    root_status::EventSource,
    units::{Micros, Millis, Nanos, Unsigned},
    watch::SeenPath,
};

fn through_bser<T: Serialize + DeserializeOwned>(value: &T) -> T {
    let bytes = serde_bser::ser::serialize(Vec::new(), value).expect("it is BSER");
    serde_bser::from_slice(&bytes).expect("the message is valid")
}

fn through_json<T: Serialize + DeserializeOwned>(value: &T) -> T {
    let text = serde_json::to_string(value).expect("it is JSON");
    serde_json::from_str(&text).expect("the message is valid")
}

#[hegel::test]
fn bser_keeps_every_byte_of_a_path(tc: TestCase) {
    let path = PathBytes(tc.draw(gs::binary().max_size(40)));
    assert_eq!(through_bser(&path), path);
}

#[hegel::test]
fn json_keeps_every_path_that_is_utf8(tc: TestCase) {
    let path = PathBytes(tc.draw(gs::text().max_size(40)).into_bytes());
    assert_eq!(through_json(&path), path);
}

#[hegel::test]
fn numbers_round_trip(tc: TestCase) {
    let millis = Millis(tc.draw(gs::integers::<u64>().max_value(i64::MAX as u64)));
    assert_eq!(through_bser(&millis), millis);
    let error = SystemError {
        kind: SystemErrorKind::Other,
        code: tc.draw(gs::optional(gs::integers::<i32>())),
        message: tc.draw(gs::text().max_size(20)),
    };
    assert_eq!(through_bser(&error), error);
}

#[test]
fn the_longest_times_fit_into_a_message() {
    let longest = Duration::MAX;
    assert_eq!(through_bser(&Millis::from(longest)), Millis(i64::MAX as u64));
    assert_eq!(through_bser(&Micros::from(longest)), Micros(i64::MAX as u64));
}

#[test]
fn unknown_fields_are_ignored_and_unknown_variants_are_errors() {
    let error = r#"{"kind": "gone", "code": 2, "message": "", "new": [1]}"#;
    let read: SystemError = serde_json::from_str(error).expect("the field is ignored");
    assert_eq!(read.kind, SystemErrorKind::Gone);
    serde_json::from_str::<SystemErrorKind>(r#""new""#)
        .expect_err("nobody knows what this means");
}

#[test]
fn a_value_that_is_only_shown_can_be_a_new_name() {
    for (name, expected) in [
        ("inotify", EventSource::Inotify),
        ("a_newer_one", EventSource::Other("a_newer_one".to_owned())),
    ] {
        let source: EventSource =
            serde_json::from_value(json!(name)).expect("each name is fine");
        assert_eq!(source, expected);
        assert_eq!(json!(source), json!(name));
    }
    serde_json::from_value::<EventSource>(json!({"fanotify": 1}))
        .expect_err("it has to be a name");
}

fn check_must_be_there<T: DeserializeOwned>(key: &str, mut message: Value) {
    let parse = |message: &Value| serde_json::from_value::<T>(message.clone());
    message[key] = Value::Null;
    parse(&message).unwrap_or_else(|error| panic!("`{key}` can be null: {error}"));
    message.as_object_mut().expect("it is an object").remove(key);
    let error = parse(&message).map(drop).expect_err("the field is missing").to_string();
    assert_eq!(error, format!("missing field `{key}`"));
}

#[test]
fn fields_that_a_program_acts_on_have_to_be_there() {
    let hello = &samples::hello_answers()[0];
    check_must_be_there::<HelloAnswer>("root_directory", json!(hello));
    let mut statuses = samples::path_statuses().into_iter();
    let watched = statuses.find_map(|status| match status.state {
        PathState::Watched(watched) => Some(watched),
        PathState::NotWatched | PathState::Restoring(_) | PathState::Ignored(_) => None,
    });
    check_must_be_there::<WatchedPath>("ignored_contents", json!(watched));
    let result = json!({
        "clock": {"watch": 1, "tick": 1}, "changes": "fresh_without_files",
        "has_unnamed_root_changes": false, "uncovered": [], "unreadable": [], "crawl": null,
    });
    check_must_be_there::<QueryResult>("events_lost_since", result);
    check_must_be_there::<SeenPath>("id", json!({"path": ""}));
}

#[test]
fn every_64_bit_number_fits_into_a_message() {
    for number in [0, 1, i64::MAX as u64, 1 << 63, u64::MAX] {
        let sent = Unsigned::from(number);
        assert_eq!(u64::from(through_bser(&sent)), number);
        assert_eq!(u64::from(through_json(&sent)), number);
    }
    let longest = Nanos::from(Duration::MAX);
    assert_eq!(through_bser(&longest), Nanos(i64::MAX as u64));
}
