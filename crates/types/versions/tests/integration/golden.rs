// SPDX-License-Identifier: MPL-2.0

use crate::{native_samples, samples, schemas::history};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::{
    fmt::{Debug, Write},
    fs,
    path::Path,
};
use watchgoose_types_versions::{ProtocolVersion, v1::hello::RequestOptions};

#[derive(Default)]
struct Golden {
    json: String,
    bser: String,
}

impl Golden {
    fn add<T>(&mut self, name: &str, messages: &[T])
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        for message in messages {
            let text = serde_json::to_string(message).expect("it is JSON");
            let read: T = serde_json::from_str(&text).expect("the message is valid");
            assert_eq!(read, *message);
            writeln!(self.json, "[{}, {text}]", json!(name)).expect("a String has room");
        }
        self.add_bser(name, messages);
    }

    fn add_bser<T>(&mut self, name: &str, messages: &[T])
    where
        T: Serialize + DeserializeOwned + PartialEq + Debug,
    {
        for message in messages {
            let bytes = serde_bser::ser::serialize(Vec::new(), message);
            let bytes = bytes.expect("it is BSER");
            let read: T = serde_bser::from_slice(&bytes).expect("the message is valid");
            assert_eq!(read, *message);
            write!(self.bser, "{} ", json!(name)).expect("a String has room");
            for byte in bytes {
                write!(self.bser, "{byte:02x}").expect("a String has room");
            }
            self.bser.push('\n');
        }
    }

    fn check(self, name: &str, is_released: bool) {
        for (extension, current) in [("jsonl", self.json), ("bser.hex", self.bser)] {
            let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("golden");
            let path = directory.join(format!("{name}.{extension}"));
            if is_released {
                let released = fs::read_to_string(&path).expect("the file is there");
                assert!(
                    released == current,
                    "{} is released, so its messages can't change any more. Undo the change, \
                     and add a version instead (see docs/protocol-versions.md)",
                    path.display()
                );
            } else {
                expectorate::assert_contents(path, &current);
            }
        }
    }
}

// <llm-prose>
/// Clients read these before knowing which versions the daemon speaks, so they can't
/// change across versions, even after version 1 is no longer supported.
// </llm-prose>
#[test]
fn the_first_messages_never_change() {
    let mut golden = Golden::default();
    golden.add("watchgoose-hello request", &[("watchgoose-hello".to_owned(),)]);
    golden.add("watchgoose-hello", &samples::hello_answers());
    golden.add("refusal", &native_samples::refusals_without_a_common_version());
    golden.check("first-contact", ProtocolVersion::NEWEST_RELEASED.is_some());
}

#[test]
fn messages_of_released_versions_never_change() {
    for version in history() {
        let mut golden = Golden::default();
        match version {
            ProtocolVersion::INITIAL => add_v1(&mut golden),
            ProtocolVersion(version) => panic!("version {version} has golden messages"),
        }
        let newest = ProtocolVersion::NEWEST_RELEASED;
        let is_released = newest.is_some_and(|released| version <= released);
        golden.check(&format!("v{version}"), is_released);
    }
}

fn add_v1(golden: &mut Golden) {
    let options: Vec<(String, RequestOptions)> = samples::request_options()
        .into_iter()
        .map(|options| ("daemon-status".to_owned(), options))
        .collect();
    golden.add("daemon-status request", &options);
    golden.add("daemon-status", &samples::daemon_statuses());
    let with_path = |command: &str| {
        let options = samples::request_options().pop().expect("there is a sample");
        [(command.to_owned(), samples::path("/home/user/src"), options)]
    };
    golden.add("root-status request", &with_path("root-status"));
    golden.add("root-status", &samples::root_statuses());
    golden.add("path-status request", &with_path("path-status"));
    golden.add("path-status", &samples::path_statuses());

    golden.add("watchgoose-watch request", &native_samples::watch_requests());
    golden.add("watchgoose-watch", &native_samples::started_watches());
    golden.add("watchgoose-watch, at the end", &native_samples::watch_ends());
    golden.add("watchgoose-query request", &native_samples::queries());
    golden.add("watchgoose-query", &native_samples::query_results());
    golden.add("watchgoose-sync request", &native_samples::syncs());
    golden.add("watchgoose-sync", &native_samples::synced());
    golden.add("watchgoose-wait request", &native_samples::waits());
    golden.add("watchgoose-wait", &native_samples::wait_outcomes());
    golden.add("watchgoose-look-again request", &native_samples::look_again());
    golden.add("watchgoose-look-again", &native_samples::will_look_again());
    golden.add("refusal", &native_samples::refusals());

    golden.add_bser("watchgoose-watch request", &native_samples::watch_of_odd_path());
    golden.add_bser("root-status", &samples::statuses_of_odd_paths());
}

// <llm-prose>
/// The daemon puts fields like `error` alongside a status's own, so their names mustn't
/// collide.
// </llm-prose>
#[test]
fn a_status_has_none_of_the_fields_that_every_answer_can_have() {
    let statuses = [
        json!(samples::daemon_statuses()),
        json!(samples::root_statuses()),
        json!(samples::path_statuses()),
    ];
    for status in statuses.iter().flat_map(|statuses| statuses.as_array()).flatten() {
        for name in [
            "error",
            "fingerprint",
            "protocol_version",
            "version",
            "warning",
            "watchgoose_error",
        ] {
            assert_eq!(status.get(name), None, "{status}");
        }
    }
}
