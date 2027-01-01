// SPDX-License-Identifier: MPL-2.0

use crate::harness::{
    relay::{Relay, contains},
    terminal::{terminal_tool, words},
    *,
};
use gander::{
    CrawlReason, Gander, IgnoreSource, LossReason, Query, RelPath, Uncovered, Visibility,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
};
use watchgoose_types::version::ProtocolVersion;

const TYPES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../types/versions");

// --- The form of each answer ---

struct VersionFiles {
    version: ProtocolVersion,
    schema: Value,
    checked: RefCell<BTreeSet<String>>,
}

impl VersionFiles {
    fn read(version: ProtocolVersion) -> Self {
        let schema = fs::read_to_string(format!("{TYPES}/schemas/v{version}.json"));
        let schema = schema.expect("the version has a schema");
        let schema = serde_json::from_str(&schema).expect("it is JSON");
        Self { version, schema, checked: RefCell::default() }
    }

    fn request(&self, command: &str) -> Value {
        let name = format!("{command} request");
        let requests = (1..=self.version.0).rev().filter_map(|version| {
            let lines = fs::read_to_string(format!("{TYPES}/golden/v{version}.jsonl"));
            let lines = lines.expect("the version has golden messages");
            lines.lines().find_map(|line| {
                let (found, request): (String, Value) =
                    serde_json::from_str(line).expect("the line is JSON");
                (found == name).then_some(request)
            })
        });
        requests.into_iter().next().expect("the command has a golden request")
    }

    fn check(&self, command: &str, mut answer: Value) {
        let error = answer.get("error").filter(|error| !error.is_null());
        assert_eq!(error, None, "{command}: {answer}");
        assert_eq!(answer["protocol_version"], json!(self.version), "{command}");
        if answer.get("answer").is_none() {
            let status = answer.as_object_mut().expect("it is an object");
            for name in ["version", "protocol_version", "fingerprint"] {
                status.remove(name);
            }
        }
        let schema = &self.schema["properties"][command];
        assert!(schema.is_object(), "{command} is in the schema");
        let found = self.differences(schema, &answer, "");
        assert_eq!(found, [""; 0], "{command} in version {}", self.version);
        self.checked.borrow_mut().insert(command.to_owned());
    }

    // <llm-prose>
    /// We skip `watchgoose-hello` because its answer is the same in every version.
    // </llm-prose>
    fn finish(self) {
        let names = self.schema["properties"].as_object().expect("it is an object");
        let answers = names.keys().filter(|name| {
            !name.ends_with("request")
                && !name.ends_with("request options")
                && !["watchgoose-hello", "watchgoose_error"].contains(&name.as_str())
        });
        assert_eq!(self.checked.into_inner(), answers.cloned().collect());
    }

    fn differences(&self, schema: &Value, value: &Value, at: &str) -> Vec<String> {
        if let Some(name) = schema["$ref"].as_str() {
            let schema = self.schema.pointer(name.trim_start_matches('#'));
            return self.differences(schema.expect("it is defined"), value, at);
        }
        for key in ["anyOf", "oneOf"] {
            let Some(choices) = schema[key].as_array() else { continue };
            let found = choices.iter().map(|choice| self.differences(choice, value, at));
            return found.min_by_key(Vec::len).expect("there is a choice");
        }
        let kind = match value {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "integer",
            Value::String(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        };
        let expected = &schema["type"];
        let several = expected.as_array();
        let has_type = expected.is_null()
            || expected == kind
            || several.is_some_and(|kinds| kinds.contains(&json!(kind)));
        let names = schema["enum"].as_array();
        let has_name = names.is_none_or(|names| names.contains(value))
            && schema.get("const").is_none_or(|name| name == value);
        if !has_type || !has_name {
            return vec![format!("{at} is {value}")];
        }
        let mut found = Vec::new();
        if let (Some(values), Some(items)) = (value.as_array(), schema.get("items")) {
            for (index, value) in values.iter().enumerate() {
                found.extend(self.differences(items, value, &format!("{at}/{index}")));
            }
        }
        if let (Some(fields), Some(known)) =
            (value.as_object(), schema["properties"].as_object())
        {
            for (name, value) in fields {
                let at = format!("{at}/{name}");
                match known.get(name) {
                    Some(schema) => found.extend(self.differences(schema, value, &at)),
                    None => found.push(format!("{at} isn't in this version")),
                }
            }
            // <llm-prose>
            // The daemon sends `null` fields too, so every field in the schema must be
            // present, even ones not marked required.
            // </llm-prose>
            let missing = known.keys().filter(|name| !fields.contains_key(*name));
            found.extend(missing.map(|name| format!("{at}/{name} is missing")));
        }
        found
    }
}

#[test]
fn each_answer_has_the_form_of_the_version_that_was_asked_for() {
    let (daemon, mut client, root) = start_watching_files(&["a"]);
    let instance = client.send(&json!(["watchgoose-hello"]))["instance_id"].clone();
    for version in ProtocolVersion::ALL {
        let files = VersionFiles::read(version);
        let options = json!({"protocol_version": version});
        for request in [
            json!(["daemon-status", options]),
            json!(["root-status", &*root, options]),
            json!(["path-status", root.join("a"), options]),
        ] {
            let command = request[0].as_str().expect("it is a name");
            files.check(command, client.send(&request));
        }

        let ask = |client: &mut Client, command: &str, change: &dyn Fn(&mut Value)| {
            let mut request = files.request(command);
            request[1]["protocol_version"] = json!(version);
            request[1]["instance_id"] = instance.clone();
            change(&mut request[1]["request"]);
            let answer: Value = client.send_bser(&request);
            files.check(command, answer.clone());
            answer["answer"].clone()
        };
        let mut lease = daemon.connect();
        let started = ask(&mut lease, "watchgoose-watch", &|request| {
            request["path"] = json!(&*root)
        });
        let ask_root = |command: &str, change: &dyn Fn(&mut Value)| {
            ask(&mut daemon.connect(), command, &|request| {
                request["target"] = started["target"].clone();
                change(&mut request["question"]);
            })
        };
        let result = ask_root("watchgoose-query", &|_| {});
        ask_root("watchgoose-sync", &|_| {});
        ask_root("watchgoose-look-again", &|_| {});
        ask_root("watchgoose-wait", &|wait| {
            wait["after"] = result["clock"].clone();
            wait["timeout"] = json!(0);
        });
        client.send(&json!(["watch-del", &*root]));
        files.check("watchgoose-watch, at the end", lease.receive_bser());
        client.send(&json!(["watch", &*root]));

        files.finish();
    }
}

// --- Names that only a newer daemon knows ---

fn changed_relay<F>(daemon: &Daemon, command: &'static str, change: F) -> Relay
where
    F: Fn(&mut Value) + Send + Sync + 'static,
{
    Relay::start(daemon, move |request, mut answer, mut client| {
        if contains(request, command) {
            answer = changed(&answer, &change);
        }
        client.write_all(&answer).expect("answer sent");
    })
}

fn changed<F: Fn(&mut Value)>(answer: &[u8], change: &F) -> Vec<u8> {
    if answer.starts_with(b"{") {
        let mut answer = serde_json::from_slice(answer).expect("the answer is JSON");
        change(&mut answer);
        return format!("{answer}\n").into_bytes();
    }
    let mut value = serde_bser::from_slice(answer).expect("the answer is BSER");
    change(&mut value);
    serde_bser::ser::serialize(Vec::new(), value).expect("the answer is BSER")
}

const NAME: &str = "a_newer_one";

#[tokio::test]
async fn the_library_passes_on_names_that_it_doesnt_know() {
    let (daemon, _client, root) = start_watching_files(&["out/a"]);
    let name = || NAME.to_owned();
    for (crawl, expected) in [
        (json!(NAME), CrawlReason::Other(name())),
        (
            json!({"events_lost": NAME}),
            CrawlReason::EventsLost(LossReason::Other(name())),
        ),
    ] {
        let relay = changed_relay(&daemon, "watchgoose-query", move |message| {
            let result = &mut message["answer"];
            result["crawl"] = crawl.clone();
            result["uncovered"] = json!([{"reason": NAME, "count": 2}]);
        });
        let gander = Gander::connect_to(&relay.socket).await.expect("connected");
        let watched = gander.watch(&root).await.expect("root watched");
        let result = watched.query(Query::default()).await.expect("query answered");
        assert_eq!(result.crawl, Some(expected));
        assert_eq!(result.uncovered, BTreeMap::from([(Uncovered::Other(name()), 2)]));
    }

    let relay = changed_relay(&daemon, "watchgoose-watch", |message| {
        let rule = json!({"directory": "out", "part": "directory", "source": NAME});
        message["answer"]["ignore_rules"] = json!([rule]);
    });
    let gander = Gander::connect_to(&relay.socket).await.expect("connected");
    let watched = gander.watch(&root).await.expect("the rule can be used");
    let rules = watched.ignore_rules().expect("the daemon has sent them");
    assert_eq!(rules.0[0].source, IgnoreSource::Other(name()));
    let file = RelPath::new(b"out/a").expect("path is valid");
    assert_eq!(rules.visibility(&file), Visibility::HiddenWithContents);
}

#[test]
fn the_status_shows_names_that_it_doesnt_know() {
    let (daemon, mut client, root) = start_watching_files(&["a"]);
    let trigger = json!({"name": "t", "command": ["true"]});
    set_trigger(&mut client, &root, &trigger, "created");
    let relay = changed_relay(&daemon, "root-status", |status| {
        let watched = &mut status["state"]["watched"];
        watched["events"]["source"] = json!("source_7");
        watched["events"]["problem"] = json!("problem_7");
        watched["events"]["losses"] =
            json!({"count": 1, "last_ago_ms": 1, "last_reason": "loss_7"});
        watched["uncovered"] = json!([{
            "reason": "reason_7", "looked_at_by": "only_checks", "count": 1, "examples": [],
        }]);
        watched["triggers"][0]["last_run"] =
            json!({"ended_ago_ms": 1, "took_ms": 1, "files": 1, "outcome": "outcome_7"});
        watched["config"]["ignored"][0]["source"] = json!("ignored_7");
    });
    let run = |args: &[&str]| {
        let mut tool = terminal_tool(daemon.dir.path());
        tool.arg("--socket").arg(&relay.socket).arg("root-status").arg(&*root).args(args);
        let output = output(&mut tool);
        String::from_utf8(output.stdout).expect("it is UTF-8")
    };
    let text = words(&run(&[])).join(" ");
    for expected in [
        "Events source_7",
        "The daemon calls it problem_7.",
        "1 path is uncovered for a reason that this version of watchgoose doesn't know: reason_7",
        "failed: this version of watchgoose doesn't know how it ended: outcome_7",
    ] {
        assert!(text.contains(expected), "{text}");
    }
    let json: Value = serde_json::from_str(&run(&["--json"])).expect("it is JSON");
    let watched = &json["state"]["watched"];
    let names = [
        &watched["events"]["source"],
        &watched["events"]["problem"],
        &watched["events"]["losses"]["last_reason"],
        &watched["uncovered"][0]["reason"],
        &watched["triggers"][0]["last_run"]["outcome"],
        &watched["config"]["ignored"][0]["source"],
    ];
    let expected =
        ["source_7", "problem_7", "loss_7", "reason_7", "outcome_7", "ignored_7"];
    assert_eq!(names, expected.map(|name| json!(name)).each_ref());
}
