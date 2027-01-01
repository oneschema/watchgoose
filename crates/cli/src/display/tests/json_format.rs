// SPDX-License-Identifier: MPL-2.0

use super::samples::root::{
    ended_root, first_read_root, restoring_root, root_with_failed_triggers,
};
use crate::{
    display::{
        answers::{
            InstallationAnswer, ListAnswer, ListedRoot, PartStatus, ServicePart,
            SkipReason, SocketAnswer, StartAnswer, StopAnswer, UnwatchAnswer,
            VersionAnswer, WatchAnswer, WatchmanPart,
        },
        overview::Overview,
    },
    doctor::{
        answer::{
            CheckAnswer, CommandAnswer, DoctorAnswer, FixAnswer, FixedAnswer,
            SubjectAnswer,
        },
        report::Topic,
    },
};
use schemars::{JsonSchema, Schema, SchemaGenerator, generate::SchemaSettings};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
use watchgoose_types::{
    daemon_status::DaemonStatus, path_status::PathStatus, paths::PathBytes,
    root_status::RootStatus, stat::Timestamp, units::ProcessId, version::ProtocolVersion,
};

// <llm-prose>
/// Keep `docs/watchman-compatibility.md` in sync, because it tells scripts to expect new
/// values in these enums.
// </llm-prose>
const OPEN_ENUMS: [&str; 10] = [
    "EventProblem",
    "EventSource",
    "FullCrawls",
    "IgnoreSource",
    "LimitKind",
    "LogTarget",
    "LossReason",
    "RunOutcome",
    "SettingSource",
    "UncoveredReason",
];

fn format_1() -> Value {
    let settings = SchemaSettings::draft2020_12().for_serialize();
    let mut generator = settings.into_generator();
    let mut commands = Map::new();
    let mut add = |name: &str, schema: fn(&mut SchemaGenerator) -> Schema| {
        commands.insert(name.to_owned(), schema(&mut generator).into());
    };
    add("watchgoose", of::<Overview>);
    add("watchgoose daemon-status", of::<DaemonStatus>);
    add("watchgoose doctor", of::<DoctorAnswer>);
    add("watchgoose install", of::<InstallationAnswer>);
    add("watchgoose list", of::<ListAnswer>);
    add("watchgoose path-status", of::<PathStatus>);
    add("watchgoose root-status", of::<RootStatus>);
    add("watchgoose socket", of::<SocketAnswer>);
    add("watchgoose start", of::<StartAnswer>);
    add("watchgoose stop", of::<StopAnswer>);
    add("watchgoose uninstall", of::<InstallationAnswer>);
    add("watchgoose unwatch", of::<UnwatchAnswer>);
    add("watchgoose version", of::<VersionAnswer>);
    add("watchgoose watch", of::<WatchAnswer>);
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": "What each command prints with --json",
        "properties": commands,
        "$defs": generator.take_definitions(true),
    })
}

fn of<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

#[test]
fn the_json_format_only_gets_additions() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("schemas/json-format-1.json");
    let current = format_1();
    // <llm-prose>
    // Running this check before `assert_contents` prevents `EXPECTORATE=overwrite` from
    // accepting a breaking change.
    // </llm-prose>
    if ProtocolVersion::NEWEST_RELEASED.is_some() {
        let earlier = fs::read_to_string(&path).expect("format 1 has a schema");
        let earlier = serde_json::from_str(&earlier).expect("the schema is JSON");
        let breaks = Comparison::of(&earlier, &current);
        assert_eq!(breaks, [""; 0], "see docs/protocol-versions.md");
    }
    let text = serde_json::to_string_pretty(&current).expect("a schema is JSON");
    expectorate::assert_contents(path, &format!("{text}\n"));
}

#[test]
fn golden_answers_only_get_additions() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("golden/json-format-1.jsonl");
    let home = |path: &str| PathBytes(format!("/home/user/{path}").into_bytes());
    let socket = || PathBytes(b"/run/user/1000/watchgoose/sock".to_vec());
    let subject = |directory, process_id| Some(SubjectAnswer { directory, process_id });
    let note = CheckAnswer {
        check: Topic::OtherDaemons,
        subject: subject(None, Some(ProcessId(7))),
        result: "note",
        what: "what was found".to_owned(),
        meaning: Some("what it means".to_owned()),
        fix: Some(FixAnswer {
            by: "user",
            advice: "what to do".to_owned(),
            commands: vec![CommandAnswer { line: "watchgoose stop".to_owned() }],
        }),
    };
    let fine = CheckAnswer {
        subject: None,
        result: "fine",
        meaning: None,
        fix: None,
        ..note.clone()
    };
    let fixed = FixedAnswer {
        check: Topic::WatchLimit,
        subject: subject(Some(home("src")), None),
        result: "failed",
        error: Some("what went wrong".to_owned()),
    };
    let listed =
        ListedRoot { path: home("src"), files: Some(7), failed_triggers: Some(1) };
    let answers = [
        json!(["watchgoose", Overview::Daemon(None)]),
        json!([
            "watchgoose doctor",
            DoctorAnswer { checks: vec![note, fine], fixes: None }
        ]),
        json!([
            "watchgoose doctor --fix",
            DoctorAnswer { checks: Vec::new(), fixes: Some(vec![fixed]) },
        ]),
        json!(["watchgoose list", ListAnswer { roots: vec![listed] }]),
        json!(["watchgoose socket", SocketAnswer { socket: socket() }]),
        json!(["watchgoose start", StartAnswer { socket: socket(), is_new: true }]),
        json!(["watchgoose stop", StopAnswer { was_running: false }]),
        json!([
            "watchgoose unwatch",
            UnwatchAnswer { root: home("src"), deleted_triggers: None }
        ]),
        json!([
            "watchgoose version",
            VersionAnswer {
                version: "0.1.0".to_owned(),
                program_modified: Some(Timestamp { secs: 1_798_592_400, nanos: 5 }),
            },
        ]),
        json!([
            "watchgoose watch",
            WatchAnswer { path: home("src/a"), root: home("src"), is_new: false },
        ]),
        json!([
            "watchgoose install",
            InstallationAnswer {
                service: ServicePart {
                    file: Some(home(".config/systemd/user/watchgoose.service")),
                    ..ServicePart::new(PartStatus::Installed)
                },
                watchman: WatchmanPart {
                    status: PartStatus::Skipped,
                    file: Some(home("bin/watchman")),
                    reason: Some(SkipReason::NotInPath),
                },
            },
        ]),
    ];
    if ProtocolVersion::NEWEST_RELEASED.is_some() {
        let earlier = fs::read_to_string(&path).expect("format 1 has golden answers");
        assert!(earlier.lines().count() <= answers.len(), "no response was removed");
        for (earlier, answer) in earlier.lines().zip(&answers) {
            let earlier = serde_json::from_str(earlier).expect("the answer is JSON");
            assert!(has_all_of(answer, &earlier), "{answer} has all of {earlier}");
        }
    }
    let lines = answers.iter().map(|answer| format!("{answer}\n"));
    expectorate::assert_contents(path, &lines.collect::<String>());
}

#[test]
fn the_list_only_has_numbers_that_are_known() {
    let listed = |root: RootStatus| {
        let ListedRoot { path: _, files, failed_triggers } = root.into();
        (files, failed_triggers)
    };
    assert_eq!(listed(restoring_root()), (None, None));
    assert_eq!(listed(ended_root()), (None, None));
    assert_eq!(listed(first_read_root()), (None, Some(0)));
    assert_eq!(listed(root_with_failed_triggers()), (Some(149_798), Some(6)));
}

fn has_all_of(later: &Value, earlier: &Value) -> bool {
    match (later, earlier) {
        (Value::Object(later), Value::Object(earlier)) => {
            earlier.iter().all(|(name, earlier)| {
                later.get(name).is_some_and(|later| has_all_of(later, earlier))
            })
        }
        (Value::Array(later), Value::Array(earlier)) => {
            later.len() == earlier.len()
                && later
                    .iter()
                    .zip(earlier)
                    .all(|(later, earlier)| has_all_of(later, earlier))
        }
        _ => later == earlier,
    }
}

#[test]
fn an_answer_with_more_fields_has_all_of_the_earlier_one() {
    let earlier = json!({"a": [{"b": 1}], "c": null});
    for (later, has_all) in [
        (json!({"a": [{"b": 1, "d": 2}], "c": null, "e": 3}), true),
        (json!({"a": [{"b": 2}], "c": null}), false),
        (json!({"a": [{"b": 1}]}), false),
        (json!({"a": [{"b": 1}, {"b": 1}], "c": null}), false),
    ] {
        assert_eq!(has_all_of(&later, &earlier), has_all, "{later}");
    }
}

struct Comparison<'a> {
    earlier: &'a Value,
    later: &'a Value,
    compared: BTreeSet<(&'a str, &'a str)>,
    breaks: Vec<String>,
}

impl<'a> Comparison<'a> {
    fn of(earlier: &'a Value, later: &'a Value) -> Vec<String> {
        let compared = BTreeSet::new();
        let mut comparison = Self { earlier, later, compared, breaks: Vec::new() };
        comparison.compare("", earlier, later);
        comparison.breaks
    }

    fn compare(&mut self, at: &str, earlier: &'a Value, later: &'a Value) {
        let names = [earlier, later].map(|schema| schema["$ref"].as_str());
        if let [Some(earlier), Some(later)] = names
            && !self.compared.insert((earlier, later))
        {
            return;
        }
        let earlier = definition(self.earlier, earlier);
        let later = definition(self.later, later);

        for part in ["type", "items"] {
            if earlier[part].is_null() != later[part].is_null() {
                self.breaks.push(format!("{at} has another type"));
                return;
            }
        }
        if earlier["type"] != later["type"] {
            self.breaks.push(format!("{at} has another type"));
        }
        if !earlier["items"].is_null() {
            self.compare(&format!("{at}[]"), &earlier["items"], &later["items"]);
        }
        let always = |schema: &'a Value| {
            let fields = schema["required"].as_array().into_iter().flatten();
            fields.filter_map(Value::as_str).collect::<BTreeSet<_>>()
        };
        for field in always(earlier).difference(&always(later)) {
            self.breaks.push(format!("{at}.{field} can be missing"));
        }
        for (field, schema) in earlier["properties"].as_object().into_iter().flatten() {
            match later["properties"].get(field) {
                Some(later) => self.compare(&format!("{at}.{field}"), schema, later),
                None => self.breaks.push(format!("{at}.{field} is gone")),
            }
        }
        let is_open = has_any_name(earlier);
        let earlier = variants(earlier);
        let mut later = variants(later);
        for (name, schema) in earlier {
            match later.remove(name) {
                Some(later) => self.compare(&format!("{at}={name}"), schema, later),
                None => self.breaks.push(format!("{at}={name} is gone")),
            }
        }
        if !is_open {
            let new = later.keys().map(|name| format!("{at}={name} is new"));
            self.breaks.extend(new);
        }
    }
}

fn definition<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    match schema["$ref"].as_str() {
        Some(name) => {
            let definition = root.pointer(name.trim_start_matches('#'));
            definition.expect("the schema has its definitions")
        }
        None => schema,
    }
}

fn has_any_name(schema: &Value) -> bool {
    let mut alternatives = schema["anyOf"].as_array().into_iter().flatten();
    alternatives.any(|schema| {
        let is_restricted = ["enum", "const"].iter().any(|key| !schema[key].is_null());
        schema["type"] == "string" && !is_restricted
    })
}

#[test]
fn only_the_documented_enums_can_get_new_names() {
    let format = format_1();
    let types = format["$defs"].as_object().expect("it has definitions");
    let open = types.iter().filter(|(_, schema)| has_any_name(schema));
    let open: Vec<_> = open.map(|(name, _)| name.as_str()).collect();
    assert_eq!(open, OPEN_ENUMS);
}

fn variants(schema: &Value) -> BTreeMap<&str, &Value> {
    static NOTHING: Value = Value::Null;
    let mut variants = BTreeMap::new();
    let alternatives = ["oneOf", "anyOf"].map(|key| schema[key].as_array());
    for schema in alternatives.into_iter().flatten().flatten().chain([schema]) {
        let strings = schema["enum"].as_array().into_iter().flatten();
        for name in strings.chain(schema.get("const")).filter_map(Value::as_str) {
            variants.insert(name, &NOTHING);
        }
    }
    for schema in alternatives.into_iter().flatten().flatten() {
        let fields = schema["properties"].as_object();
        match fields.map(|fields| fields.iter().collect::<Vec<_>>()).as_deref() {
            Some([(name, contents)]) => {
                variants.insert(name, contents);
            }
            Some(_) => panic!("a variant is an object with one field: {schema}"),
            None if schema["type"] == "null" => {
                variants.insert("null", &NOTHING);
            }
            None if schema.get("$ref").is_some() => {
                variants.insert("(value)", schema);
            }
            None => {}
        }
    }
    variants
}

#[test]
fn changes_that_break_scripts_are_found() {
    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code)]
    enum EventSource {
        Inotify,
        #[serde(untagged)]
        Other(String),
    }

    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    #[expect(dead_code)]
    enum Phase {
        Asserted,
        Ended(Option<u32>),
    }

    #[derive(JsonSchema)]
    #[expect(dead_code)]
    struct Root {
        sources: Vec<EventSource>,
        phase: Option<Phase>,
        below: Vec<Root>,
    }

    let settings = SchemaSettings::draft2020_12().for_serialize();
    let mut generator = settings.into_generator();
    let schema = generator.subschema_for::<Root>();
    let earlier = json!({
        "properties": {"root": schema},
        "$defs": generator.take_definitions(true),
    });
    let after = |change: fn(&mut Value)| {
        let mut later = earlier.clone();
        change(&mut later["$defs"]);
        assert_ne!(later, earlier, "the change has an effect");
        Comparison::of(&earlier, &later)
    };
    let none = Vec::<String>::new();
    assert_eq!(Comparison::of(&earlier, &earlier), none);
    let new_field = after(|types| {
        types["Root"]["properties"]["new"] = json!({"type": "string"});
        types["Root"]["required"] = json!(["below", "new", "phase", "sources"]);
    });
    assert_eq!(new_field, none);
    let new_source = after(|types| {
        types["EventSource"]["anyOf"][0]["enum"] = json!(["inotify", "fanotify"]);
    });
    assert_eq!(new_source, none);

    for (breaks, expected) in [
        (
            after(|types| {
                types["Phase"]["oneOf"][0]["enum"] = json!(["asserted", "leaving"]);
            }),
            ".root.phase=(value)=leaving is new",
        ),
        (
            after(|types| types["EventSource"]["anyOf"][0]["enum"] = json!(["fanotify"])),
            ".root.sources[]=inotify is gone",
        ),
        (
            after(|types| {
                let ended = &mut types["Phase"]["oneOf"][1]["properties"]["ended"];
                ended["type"] = json!("integer");
            }),
            ".root.phase=(value)=ended has another type",
        ),
        (
            after(|types| types["Root"]["required"] = json!(["below", "sources"])),
            ".root.phase can be missing",
        ),
        (
            after(|types| {
                let fields = types["Root"]["properties"].as_object_mut();
                fields.expect("it has fields").remove("phase");
            }),
            ".root.phase is gone",
        ),
        (
            after(|types| types["Root"]["properties"]["below"] = json!({"type": "null"})),
            ".root.below has another type",
        ),
    ] {
        assert_eq!(breaks, [expected]);
    }
}
