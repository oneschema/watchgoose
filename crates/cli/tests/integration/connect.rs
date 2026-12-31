// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use watchy_types::{
    error::RequestError,
    hello::{HelloAnswer, InstanceId},
    request::Answer,
    version::ProtocolVersion,
};

#[test]
fn a_request_for_another_daemon_is_refused_whatever_it_contains() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let hello: HelloAnswer = client.send_bser(&["watchy-hello"]);
    let mut ask = |command: &str, instance: &InstanceId, version: u32, request: Value| {
        let envelope = json!({
            "protocol_version": version, "instance_id": instance, "request": request,
        });
        let answer: Answer<()> = client.send_bser(&(command, envelope));
        answer.watchy_error
    };
    let latest = ProtocolVersion::LATEST.0;
    let other = InstanceId("other".to_owned());
    for command in ["watchy-query", "watchy-watch", "watchy-from-the-future"] {
        for version in [latest, latest + 1] {
            for request in [Value::Null, json!({"path": 5}), json!([1])] {
                let error = ask(command, &other, version, request);
                assert_eq!(
                    error,
                    Some(RequestError::OtherInstance),
                    "{command} {version}"
                );
            }
        }
    }
    let ours = ask("watchy-query", &hello.instance_id, latest, Value::Null);
    assert_eq!(ours, None, "a bad request for this daemon isn't refused like that");
}

#[test]
fn an_invalid_request_is_answered_in_its_own_encoding() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let nested = (0..200).fold(json!([]), |inner, _| json!([inner]));
    let answer: BTreeMap<String, String> = client.send_bser(&nested);
    assert!(answer["error"].contains("invalid BSER"), "{answer:?}");
}

#[test]
fn native_commands_are_refused_as_json() {
    let daemon = Daemon::start();
    let answer = daemon.connect().send(&json!(["watchy-query", {}]));
    let error = answer["error"].as_str().expect("there is an error");
    assert!(error.contains("BSER"), "{error}");
}
