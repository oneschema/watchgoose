// SPDX-License-Identifier: MPL-2.0

use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Map, Value, json};
use std::{fs, path::Path};
use watchgoose_types_versions::{
    ProtocolVersion,
    v1::{
        self,
        query::{QueryResult, Search},
        request::{Answer, Request, RootRequest, WatchRequest},
        sync::{LookAgain, Sync, Synced, Wait, WaitOutcome, WillLookAgain},
        watch::{StartedWatch, WatchEnd},
    },
};

struct Messages {
    generator: SchemaGenerator,
    schemas: Map<String, Value>,
}

impl Messages {
    fn add<T: JsonSchema>(&mut self, name: &str) {
        let schema = self.generator.subschema_for::<T>();
        self.schemas.insert(name.to_owned(), schema.into());
    }
}

fn schema_of(version: ProtocolVersion) -> String {
    let mut messages =
        Messages { generator: SchemaGenerator::default(), schemas: Map::new() };
    match version {
        ProtocolVersion::INITIAL => {
            messages.add::<v1::hello::HelloAnswer>("watchgoose-hello");
            messages.add::<v1::hello::RequestOptions>("request options");
            messages.add::<v1::error::RequestError>("watchgoose_error");
            messages.add::<v1::daemon_status::DaemonStatus>("daemon-status");
            messages.add::<v1::root_status::RootStatus>("root-status");
            messages.add::<v1::path_status::PathStatus>("path-status");
            messages.add::<Request<WatchRequest>>("watchgoose-watch request");
            messages.add::<Answer<StartedWatch>>("watchgoose-watch");
            messages.add::<Answer<WatchEnd>>("watchgoose-watch, at the end");
            messages.add::<Request<RootRequest<Search>>>("watchgoose-query request");
            messages.add::<Answer<QueryResult>>("watchgoose-query");
            messages.add::<Request<RootRequest<Sync>>>("watchgoose-sync request");
            messages.add::<Answer<Synced>>("watchgoose-sync");
            messages.add::<Request<RootRequest<Wait>>>("watchgoose-wait request");
            messages.add::<Answer<WaitOutcome>>("watchgoose-wait");
            messages
                .add::<Request<RootRequest<LookAgain>>>("watchgoose-look-again request");
            messages.add::<Answer<WillLookAgain>>("watchgoose-look-again");
        }
        ProtocolVersion(version) => panic!("version {version} has a schema"),
    }
    let Messages { mut generator, schemas } = messages;
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": format!("Version {version} of watchgoose's protocol"),
        "properties": schemas,
        "$defs": generator.take_definitions(true),
    });
    let text = serde_json::to_string_pretty(&schema).expect("a schema is JSON");
    format!("{text}\n")
}

// <llm-prose>
/// A better description doesn't change a message, so released versions can still get one.
// </llm-prose>
fn without_descriptions(schema: &str) -> Value {
    let mut schema = serde_json::from_str(schema).expect("the schema is JSON");
    remove_descriptions(&mut schema);
    schema
}

fn remove_descriptions(schema: &mut Value) {
    match schema {
        Value::Object(fields) => {
            // <llm-prose>
            // A message can have a `description` field whose schema is an object, so we
            // remove only string values.
            // </llm-prose>
            fields.retain(|name, value| name != "description" || !value.is_string());
            fields.values_mut().for_each(remove_descriptions);
        }
        Value::Array(values) => values.iter_mut().for_each(remove_descriptions),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

// <llm-prose>
/// Returns every protocol version ever defined. `ProtocolVersion::ALL` includes only
/// versions the daemon still speaks, while later versions still use types from older
/// ones.
// </llm-prose>
pub fn history() -> impl Iterator<Item = ProtocolVersion> {
    (1..=ProtocolVersion::LATEST.0).map(ProtocolVersion)
}

#[test]
fn schemas_are_up_to_date_and_released_ones_never_change() {
    for version in history() {
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas");
        let path = directory.join(format!("v{version}.json"));
        let current = schema_of(version);
        if ProtocolVersion::NEWEST_RELEASED.is_none_or(|released| released < version) {
            expectorate::assert_contents(path, &current);
            continue;
        }
        let released = fs::read_to_string(path).expect("the version has a schema");
        assert!(
            without_descriptions(&released) == without_descriptions(&current),
            "version {version} is released, so its types can't change any more. Undo the \
             change, and add a version instead (see docs/protocol-versions.md)"
        );
    }
}

#[test]
fn only_unreleased_versions_have_a_fingerprint() {
    for version in history() {
        let is_released =
            ProtocolVersion::NEWEST_RELEASED.is_some_and(|released| version <= released);
        assert_eq!(version.fingerprint().is_none(), is_released, "version {version}");
    }
}

#[test]
fn versions_count_up() {
    let ProtocolVersion(oldest) = ProtocolVersion::ALL[0];
    let ProtocolVersion(latest) = ProtocolVersion::LATEST;
    let expected: Vec<_> = (oldest..=latest).map(ProtocolVersion).collect();
    assert_eq!(ProtocolVersion::ALL.to_vec(), expected);
}

#[test]
fn the_latest_schema_is_the_one_of_the_latest_version() {
    assert_eq!(ProtocolVersion::LATEST_SCHEMA, schema_of(ProtocolVersion::LATEST));
}
