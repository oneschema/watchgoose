// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{Read, Write},
    net::Shutdown,
    path::Path,
};
use watchy_types::{hello::HelloAnswer, version::ProtocolVersion};

fn hello(client: &mut Client) -> HelloAnswer {
    let answer = client.send(&json!(["watchy-hello"]));
    serde_json::from_value(answer).expect("the answer is valid")
}

fn error_in(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_else(|| panic!("there is an error: {answer}"))
}

// --- Golden messages ---

fn golden_requests(client: &mut Client) -> Vec<Value> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../types/versions/golden/v1.jsonl");
    let lines = fs::read_to_string(path).expect("the file is there");
    let id = json!(hello(client).instance_id);
    let requests = lines.lines().filter_map(|line| {
        let (name, mut request): (String, Value) =
            serde_json::from_str(line).expect("it is JSON");
        name.ends_with(" request").then(|| {
            let options = request.as_array_mut().and_then(|request| request.last_mut());
            let options = options.expect("a request has options");
            options["fingerprint"].take();
            if let Some(instance_id) = options.get_mut("instance_id") {
                *instance_id = id.clone();
                options.as_object_mut().expect("checked").remove("fingerprint");
            }
            request
        })
    });
    requests.collect()
}

fn send_as_program(daemon: &Daemon, request: &Value) -> Value {
    let mut client = daemon.connect();
    if request[1].get("instance_id").is_some() {
        client.send_bser(request)
    } else {
        client.send(request)
    }
}

fn objects_in(value: &Value, at: &str) -> Vec<String> {
    let inner: Vec<_> = match value {
        Value::Array(values) => {
            values.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect()
        }
        Value::Object(fields) => fields.iter().map(|(k, v)| (k.clone(), v)).collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    };
    let here = value.is_object().then(|| at.to_owned());
    let below =
        inner.iter().flat_map(|(key, value)| objects_in(value, &format!("{at}/{key}")));
    here.into_iter().chain(below).collect()
}

#[test]
fn golden_requests_are_accepted_but_no_field_more() {
    let daemon = Daemon::start();
    let requests = golden_requests(&mut daemon.connect());
    let commands: BTreeSet<_> =
        requests.iter().map(|request| request[0].as_str()).collect();
    assert_eq!(commands.len(), 7, "each command has a request: {commands:?}");
    let is_invalid = |answer: &Value| {
        let error = answer["error"].as_str().unwrap_or_default();
        error.contains("invalid request") || error.contains("invalid options")
    };
    for request in &requests {
        let answer = send_as_program(&daemon, request);
        assert!(!is_invalid(&answer), "{request}: {answer}");
        assert_eq!(answer["protocol_version"], json!(1), "{request}: {answer}");
        for object in objects_in(request, "") {
            let mut longer = request.clone();
            longer.pointer_mut(&object).expect("it's there")["new"] = json!(1);
            let answer = send_as_program(&daemon, &longer);
            assert!(is_invalid(&answer), "{longer}: {answer}");
        }
    }
}

fn shape_of(value: &Value) -> Value {
    match value {
        Value::Null => Value::Null,
        Value::Bool(_) => json!(false),
        Value::Number(_) => json!(0),
        Value::String(_) => json!("..."),
        Value::Array(values) => values.first().map(shape_of).into_iter().collect(),
        Value::Object(fields) => {
            fields.iter().map(|(name, value)| (name.clone(), shape_of(value))).collect()
        }
    }
}

fn frame(name: &str, mut message: Value, volatile: &[&str]) -> Value {
    let fields = message.as_object_mut().expect("it is an object");
    fields.remove("fingerprint");
    if let Some(time) = fields.get_mut("program_modified") {
        time.take();
    }
    for field in volatile {
        let value = fields.get_mut(*field).expect("the field is there");
        *value = shape_of(value);
    }
    json!([name, message])
}

fn native_answer(client: &mut Client) -> Value {
    let bytes = read_message(&mut client.stream).expect("there is an answer");
    assert!(bytes.starts_with(b"\0\x02\0\0\0\0"), "{bytes:?}");
    serde_bser::from_slice(&bytes).expect("the answer is BSER")
}

#[test]
fn whole_messages_of_version_1_never_change() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let id = hello(&mut client).instance_id;
    let send_native = |client: &mut Client, command: &str, id: &Value, request: Value| {
        let request =
            json!({"protocol_version": 1, "instance_id": id, "request": request});
        let request = serde_bser::ser::serialize(Vec::new(), (command, request));
        let request = request.expect("the request is BSER");
        client.stream.get_mut().write_all(&request).expect("request sent");
        native_answer(client)
    };
    let id = json!(id);

    let root_status = json!(["root-status", "/", {"protocol_version": 1}]);
    let mut frames = vec![
        frame(
            "watchy-hello",
            client.send(&json!(["watchy-hello"])),
            &[
                "version",
                "daemon_version",
                "instance_id",
                "protocol_versions",
                "root_directory",
            ],
        ),
        frame("root-status", client.send(&root_status), &["version"]),
        frame("root-status in BSER", client.send_bser(&root_status), &["version"]),
        frame(
            "root-status, refused",
            client.send(&json!(["root-status", 7, {"protocol_version": 1}])),
            &["version", "error"],
        ),
        frame("unknown command", client.send(&json!(["watchy-future"])), &["version"]),
        frame(
            "unknown version",
            client.send(&json!(["root-status", "/", {"protocol_version": 1000}])),
            &["version", "protocol_version", "error", "watchy_error"],
        ),
    ];

    let mut lease = daemon.connect();
    let watch = json!({"path": &*root, "mounts": []});
    let started = send_native(&mut lease, "watchy-watch", &id, watch);
    let watch = started["answer"]["target"]["watch"].clone();
    frames.push(frame("watchy-watch", started, &["answer"]));
    let look = |watch: &Value| {
        let target = json!({"root": &*root, "watch": watch});
        json!({"target": target, "question": {"paths": []}})
    };
    let answer = send_native(&mut client, "watchy-look-again", &id, look(&watch));
    frames.push(frame("watchy-look-again", answer, &[]));
    let answer = send_native(&mut client, "watchy-look-again", &id, look(&json!(1)));
    frames.push(frame("watchy-look-again, refused", answer, &["version", "error"]));
    let other = json!("another one");
    let answer = send_native(&mut client, "watchy-look-again", &other, look(&watch));
    frames.push(frame("watchy-look-again, replaced", answer, &["version", "error"]));
    client.send(&json!(["watch-del", &*root]));
    frames.push(frame(
        "watchy-watch, at the end",
        native_answer(&mut lease),
        &["answer"],
    ));

    let lines = frames.iter().map(|frame| format!("{frame}\n")).collect::<String>();
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/golden/frames-v1.jsonl");
    if ProtocolVersion::NEWEST_RELEASED.is_some() {
        let released = fs::read_to_string(path).expect("the file is there");
        assert_eq!(released, lines, "version 1 is released, so this can't change");
    }
    expectorate::assert_contents(path, &lines);
}

// --- Requests that ask for more than this version has ---

#[test]
fn unknown_fields_and_arguments_are_refused() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let answer = client.send(&json!(["daemon-status", {"protocl_version": 1}]));
    let expected = "unknown field `protocl_version`. If it's spelled correctly, it needs a \
                    newer watchy";
    assert!(error_in(&answer).ends_with(expected), "{answer}");
    let answer = client.send(&json!(["watchy-hello", {}]));
    assert!(error_in(&answer).ends_with("too many arguments for 'watchy-hello'"));

    let instance_id = hello(&mut client).instance_id;
    let clock = json!({"watch": 1, "tick": 2, "epoch": 3});
    let wait = json!({"after": clock, "settle": 0, "timeout": null});
    let request = json!({"target": {"root": "/", "watch": 1}, "question": wait});
    let envelope =
        json!({"protocol_version": 1, "instance_id": instance_id, "request": request});
    let answer: Value = client.send_bser(&("watchy-wait", envelope));
    let expected = "unknown field `request.question.after.epoch`";
    assert!(error_in(&answer).contains(expected), "{answer}");
}

#[test]
fn only_a_missing_required_capability_is_an_error() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let checked =
        json!({"optional": ["no-such"], "required": ["cmd-query", "z", "a", "z"]});
    let answer = client.send(&json!(["version", checked]));
    let expected = json!({"a": false, "cmd-query": true, "no-such": false, "z": false});
    assert_eq!(answer["capabilities"], expected);
    let expected = "client required capabilities [a, z] not supported by this server";
    assert_eq!(error_in(&answer), expected);
    let checked = json!({"optional": ["no-such"], "required": ["cmd-query"]});
    let answer = client.send(&json!(["version", checked]));
    assert_eq!(answer.get("error"), None, "{answer}");
}

// --- Keys that are there twice ---

const V1_START: &[u8] = b"\0\x01";
const V2_START: &[u8] = b"\0\x02\0\0\0\0";

struct Twice<T>(&'static str, T);

impl<T: Serialize> Serialize for Twice<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self(key, value) = self;
        serializer.collect_map([(key, value), (key, value)])
    }
}

pub fn in_both_versions<S: Serialize>(request: &S) -> [Vec<u8>; 2] {
    let v2 = serde_bser::ser::serialize(Vec::new(), request).expect("request encoded");
    let rest = v2.strip_prefix(V2_START).expect("it has no capabilities");
    [[V1_START, rest].concat(), v2]
}

fn twice(key: &str) -> String {
    format!(
        "watchman::CommandValidationError: failed to validate command: the key `{key}` is \
         there twice"
    )
}

// <llm-prose>
/// `serde_bser` can't decode BSER v1, so we check the error text directly.
// </llm-prose>
fn assert_refused_in_bser(answer: &[u8], start: &[u8], key: &str) {
    let text = String::from_utf8_lossy(answer);
    assert!(answer.starts_with(start) && text.contains(&twice(key)), "{text:?}");
}

#[test]
fn a_request_with_a_key_twice_is_refused() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let root = json!(&*root);
    for (request, key) in [
        (r#"["version", {"optional": ["a"], "optional": ["a"]}]"#.to_owned(), "optional"),
        (r#"["version", {"optional": [{"a": 1, "\u0061": 2}]}]"#.to_owned(), "a"),
        (
            r#"["daemon-status", {"protocol_version": 1, "protocol_version": 1}]"#
                .to_owned(),
            "protocol_version",
        ),
        (
            format!(
                r#"["watch", {root}, {{"unless_covered": true, "unless_covered": true}}]"#
            ),
            "unless_covered",
        ),
        (
            r#"["shutdown-server", {"only_if_saved": false, "only_if_saved": false}]"#
                .to_owned(),
            "only_if_saved",
        ),
    ] {
        let answer = client.exchange_text(&format!("{request}\n"));
        let answer: Value = serde_json::from_str(&answer).expect("the answer is JSON");
        assert_eq!(error_in(&answer), twice(key), "{request}");
    }
    let request = ("version", Twice("optional", ["a"]));
    for (request, start) in in_both_versions(&request).iter().zip([V1_START, V2_START]) {
        let mut stream = daemon.connect().stream.into_inner();
        stream.write_all(request).expect("request sent");
        stream.shutdown(Shutdown::Write).expect("the daemon is connected");
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).expect("the daemon answers");
        assert_refused_in_bser(&answer, start, "optional");
    }
    let answer = client.send(&json!(["watch-list"]));
    assert_eq!(answer["roots"], json!([]), "nothing is watched, and requests work again");
}

#[test]
fn a_request_with_two_instance_ids_isnt_for_another_instance() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let answer: Value =
        client.send_bser(&("watchy-sync", Twice("instance_id", "another one")));
    assert_eq!(error_in(&answer), twice("instance_id"));
    assert_eq!(answer.get("watchy_error"), None, "{answer}");

    let request =
        json!({"instance_id": "another one", "request": 0}).as_object().cloned();
    let request = request.expect("it is an object");
    let request = ("watchy-sync", request, Twice("a", 1));
    let answer: Value = client.send_bser(&request);
    assert_eq!(answer["watchy_error"], json!("other_instance"), "{answer}");
}

#[test]
fn the_tool_refuses_a_key_twice_before_it_does_anything() {
    let dir = ToolDir::new();
    let input = dir.path().join("request");
    let json = br#"["watch", "/no such directory", {"a": 1, "a": 1}]"#.to_vec();
    let [v1, v2] = in_both_versions(&("watch", "/no such directory", Twice("a", 1)));
    for (request, start) in [(json, None), (v1, Some(V1_START)), (v2, Some(V2_START))] {
        fs::write(&input, &request).expect("request written");
        let input = File::open(&input).expect("the file is there");
        let mut tool = command(dir.path());
        let output = tool.arg("-j").stdin(input).output().expect("command ran");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        if let Some(start) = start {
            assert_refused_in_bser(&output.stdout, start, "a");
        } else {
            let answer: Value =
                serde_json::from_slice(&output.stdout).expect("the answer is JSON");
            assert!(answer["version"].is_string(), "{answer}");
            assert_eq!(error_in(&answer), twice("a"));
            assert_eq!(answer["cli_validated"], json!(true));
        }
        assert!(!socket(dir.path()).exists(), "no daemon is started");
    }
}

fn run_json_command(dir: &Path, args: &[&str], request: &[u8]) -> (Option<i32>, Value) {
    let input = dir.join("request");
    fs::write(&input, request).expect("request written");
    let input = File::open(&input).expect("the file is there");
    let output = command(dir).args(args).arg("-j").stdin(input).output();
    let output = output.expect("command ran");
    let answer = serde_json::from_slice(&output.stdout);
    let answer = answer.unwrap_or_else(|error| panic!("{error}: {output:?}"));
    (output.status.code(), answer)
}

#[test]
fn the_tool_checks_its_input_first_and_always_answers_in_the_same_form() {
    let dir = ToolDir::new();
    let request = br#"["version", {"optional": [], "optional": []}]"#;
    for args in [&["--pretty"][..], &["--sockname=relative"]] {
        let (code, answer) = run_json_command(dir.path(), args, request);
        assert_eq!(code, Some(1), "{answer}");
        assert_eq!(error_in(&answer), twice("optional"));
        assert_eq!(answer["cli_validated"], json!(true));
    }
}

// --- shutdown-server ---

#[test]
fn only_the_known_forms_of_shutdown_server_stop_the_daemon() {
    let mut daemon = Daemon::start();
    let mut client = daemon.connect();
    for (args, problem) in [
        (json!([{}]), "the object has no option"),
        (json!([{"only_if_save": true}]), "unknown option 'only_if_save'"),
        (json!([{"only_if_saved": true, "now": true}]), "unknown option 'now'"),
        (json!([{"only_if_saved": 1}]), "'only_if_saved' must be true or false"),
        (json!([{"only_if_saved": null}]), "'only_if_saved' must be true or false"),
        (json!([null]), "the options must be an object"),
        (json!([[true]]), "the options must be an object"),
        (json!(["only_if_saved"]), "the options must be an object"),
        (json!([{"only_if_saved": true}, {}]), "too many arguments"),
    ] {
        let mut request = vec![json!("shutdown-server")];
        request.extend(args.as_array().expect("it is a list").iter().cloned());
        let answer = client.send(&json!(request));
        let expected = format!(
            "watchman::CommandValidationError: failed to validate command: invalid options \
             for 'shutdown-server': {problem}. Send {{\"only_if_saved\": true}}, \
             {{\"only_if_saved\": false}} or no options"
        );
        assert_eq!(error_in(&answer), expected, "{args}");
    }
    let answer = client.send(&json!(["version"]));
    assert_eq!(answer.get("error"), None, "the daemon goes on: {answer}");

    for request in [
        json!(["shutdown-server"]),
        json!(["shutdown-server", {"only_if_saved": false}]),
        json!(["shutdown-server", {"only_if_saved": true}]),
    ] {
        let answer = daemon.connect().send(&request);
        assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
        assert!(!socket(daemon.dir.path()).exists(), "{request}");
        daemon = Daemon::start_in(daemon.stop());
    }
}

#[test]
fn the_tool_only_sends_the_known_forms_of_shutdown_server() {
    let dir = ToolDir::new();
    let request = br#"["shutdown-server", {"only_if_save": true}]"#;
    let (code, answer) = run_json_command(dir.path(), &[], request);
    assert_eq!(code, Some(1), "{answer}");
    assert!(error_in(&answer).contains("unknown option 'only_if_save'"), "{answer}");
    assert_eq!(answer["cli_validated"], json!(true));
    assert!(!socket(dir.path()).exists(), "no daemon is started");

    let daemon = Daemon::start();
    let request = br#"["shutdown-server", {"only_if_saved": true}]"#;
    let (code, answer) = run_json_command(daemon.dir.path(), &[], request);
    assert_eq!(code, Some(0), "{answer}");
    assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
    daemon.stop();
}
