// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    net::Shutdown,
    path::Path,
};

fn error_in(answer: &Value) -> &str {
    answer["error"].as_str().unwrap_or_else(|| panic!("there is an error: {answer}"))
}

#[test]
fn only_a_missing_required_capability_is_an_error() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let checked =
        json!({"optional": ["no-such"], "required": ["cmd-watch", "z", "a", "z"]});
    let answer = client.send(&json!(["version", checked]));
    let expected = json!({"a": false, "cmd-watch": true, "no-such": false, "z": false});
    assert_eq!(answer["capabilities"], expected);
    let expected = "client required capabilities [a, z] not supported by this server";
    assert_eq!(error_in(&answer), expected);
    let checked = json!({"optional": ["no-such"], "required": ["cmd-watch"]});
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
            format!(
                r#"["watch", {root}, {{"unless_covered": true, "unless_covered": true}}]"#
            ),
            "unless_covered",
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
