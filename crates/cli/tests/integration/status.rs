// SPDX-License-Identifier: MPL-2.0

use crate::harness::{
    terminal::{in_terminal, terminal_tool},
    *,
};
use serde::{
    Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_bser::bytestring::ByteString;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, symlink},
    },
    path::{Path, PathBuf},
    process,
};
use tempfile::TempDir;
use watchgoose_types::{
    config::{IgnoreRule, IgnoreSource, IgnoredPart, Setting, SettingSource},
    daemon_status::{DaemonStatus, LogTarget},
    error::{OtherBuild, RequestError, UnsupportedVersion},
    hello::HelloAnswer,
    limits::LimitKind,
    path_status::{
        DirectoryContents, DiskEntry, Entry, IgnoredPath, InView, KnownPath, OnDisk,
        PathCoverage, PathState, PathStatus, UncoveredPath, WatchedPath,
    },
    paths::PathBytes,
    root_status::{
        AssertedState, EventSource, FinishedRun, RootState, RootStatus, RunOutcome,
        Signal, StatePhase, Subscription, TreeState, Trigger, TriggerDefinition,
        WatchedRoot,
    },
    stat::{
        Access, DeviceId, FileId, FileKind, GroupId, Permissions, Stat, Timestamp,
        UnixAccess, UserId,
    },
    uncovered::{LookedAtBy, UncoveredExample, UncoveredGroup, UncoveredReason},
    units::{ByteSize, Millis, ProcessId},
    version::{ProtocolVersion, SchemaFingerprint},
};

fn keys(value: &Value) -> Vec<&str> {
    value.as_object().expect("it is an object").keys().map(String::as_str).collect()
}

#[test]
fn the_status_has_every_root_and_client() {
    let (daemon, mut client, root) = start_watching_files(&["src/a.c"]);
    let other = watched_root(&mut client);
    // <llm-prose>
    // We know the daemon has accepted `second` only once it answers a request.
    // </llm-prose>
    let mut second = daemon.connect();
    second.send(&json!(["version"]));
    client.query(&root, &json!({}));
    let status = client.send(&json!(["debug-status"]));
    assert_eq!(keys(&status), ["clients", "roots", "version", "watchgoose_process"]);
    assert_eq!(
        keys(&status["watchgoose_process"]),
        ["memory_bytes", "peak_memory_bytes"],
        "{status}"
    );
    let roots = status["roots"].as_array().expect("roots is a list");
    let mut paths: Vec<_> = roots.iter().map(|root| root["path"].clone()).collect();
    paths.sort_by_key(Value::to_string);
    let mut expected = vec![json!(root), json!(other)];
    expected.sort_by_key(Value::to_string);
    assert_eq!(paths, expected);
    let queried = roots.iter().find(|status| status["path"] == json!(root));
    let queried = queried.expect("the root is listed");
    assert_eq!(
        keys(queried),
        [
            "cancelled",
            "case_sensitive",
            "crawl-status",
            "done_initial",
            "path",
            "queries",
            "recrawl_info",
            "uptime",
            "watcher",
            "watchgoose_checks",
            "watchgoose_queries",
            "watchgoose_syncs",
            "watchgoose_uncovered",
            "watchgoose_view",
        ]
    );
    let pid = json!(process::id());
    assert_eq!(queried["watchgoose_queries"]["recent"][0]["client-pid"], pid, "{status}");
    let clients = status["clients"].as_array().expect("clients is a list");
    let pids: Vec<_> = clients.iter().map(|client| &client["peer"]["pid"]).collect();
    assert_eq!(pids, [&pid, &pid], "{status}");
    assert!(clients.iter().all(|client| client["since"].is_u64()), "{status}");

    let answer = client.send(&json!(["debug-root-status", root]));
    assert_eq!(keys(&answer["root_status"]), keys(queried));
}

#[test]
fn a_client_that_has_left_isnt_in_the_status() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let mut other = daemon.connect();
    other.send(&json!(["version"]));
    drop(other);
    let has_left = || connections(&mut client) == 1;
    wait_until(RECEIVE_TIMEOUT, "the other client is gone", has_left);
}

#[test]
fn the_watcher_info_has_watchmans_outer_shape() {
    let (_daemon, mut client, root) = start_watching_files(&["src/a.c"]);
    client.query(&root, &json!({}));
    let answer = client.send(&json!(["debug-watcher-info", root]));
    let info = &answer["watcher-debug-info"];
    assert_eq!(keys(info), ["view", "watcher"], "{answer}");
    let expected = ["deleted", "directories", "files"];
    assert_eq!(keys(&info["view"]), expected);
    assert_eq!(info["view"]["files"], json!(1), "{answer}");
    assert_eq!(
        keys(&info["watcher"]),
        [
            "total_event_count",
            "watchgoose_journal",
            "watchgoose_lost_events",
            "watchgoose_uncovered",
            "watchgoose_volume",
            "watchgoose_watches"
        ]
    );
    assert_eq!(info["watcher"]["watchgoose_watches"], json!(2), "{answer}");
}

// --- The protocol ---

fn ask<T: DeserializeOwned>(client: &mut Client, request: &Value) -> T {
    let answer = client.send(&in_newest_version(request.clone()));
    assert_eq!(answer.get("error"), None, "{answer}");
    assert_eq!(answer.get("warning"), None, "{answer}");
    serde_json::from_value(answer).expect("the answer is valid")
}

fn in_newest_version(mut request: Value) -> Value {
    let arguments = request.as_array_mut().expect("a request is a list");
    if arguments[0] != "watchgoose-hello" {
        arguments.push(json!({"protocol_version": ProtocolVersion::LATEST}));
    }
    request
}

fn bytes(path: &Path) -> PathBytes {
    PathBytes(path.as_os_str().as_encoded_bytes().to_vec())
}

#[test]
fn hello_says_which_versions_the_daemon_speaks_and_which_daemon_it_is() {
    let hello = |daemon: &Daemon| -> HelloAnswer {
        ask(&mut daemon.connect(), &json!(["watchgoose-hello"]))
    };
    let first = Daemon::start();
    let answer = hello(&first);
    assert_eq!(answer.protocol_versions, ProtocolVersion::ALL);
    assert_eq!(answer.daemon_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(answer.fingerprint, ProtocolVersion::LATEST.fingerprint());
    assert_eq!(answer.instance_id.0.len(), 32);
    assert_eq!(hello(&first), answer);
    let second = Daemon::start_in(first.stop());
    assert_ne!(hello(&second).instance_id, answer.instance_id);
}

#[test]
fn a_status_says_its_version_and_other_versions_are_refused() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    for request in [
        json!(["daemon-status"]),
        json!(["daemon-status", {}]),
        json!(["daemon-status", {"protocol_version": null}]),
        json!(["daemon-status", {"protocol_version": 1}]),
    ] {
        assert_eq!(client.send(&request)["protocol_version"], json!(1), "{request}");
    }
    let answer = client.send(&json!(["daemon-status", {"protocol_version": 1000}]));
    let latest = ProtocolVersion::LATEST;
    assert_eq!(answer["protocol_version"], json!(latest));
    let error = answer["error"].as_str().expect("there is an error");
    assert!(error.contains("doesn't speak version 1000 of the protocol"), "{error}");
    let details: RequestError =
        serde_json::from_value(answer["watchgoose_error"].clone())
            .expect("the error has details");
    let expected = UnsupportedVersion {
        requested: ProtocolVersion(1000),
        supported: ProtocolVersion::ALL.to_vec(),
    };
    assert_eq!(details, RequestError::UnsupportedVersion(expected));
    let ours = latest.fingerprint();
    let same =
        json!(["daemon-status", {"protocol_version": latest, "fingerprint": ours}]);
    let answer = client.send(&same);
    assert_eq!((answer.get("error"), &answer["fingerprint"]), (None, &json!(ours)));
    let other = json!({"protocol_version": latest, "fingerprint": "another one"});
    let other = client.send(&json!(["daemon-status", other]));
    let details: RequestError = serde_json::from_value(other["watchgoose_error"].clone())
        .expect("it has details");
    let requested = SchemaFingerprint("another one".to_owned());
    let expected = OtherBuild { requested, supported: ours };
    assert_eq!(details, RequestError::OtherBuild(expected));
    for request in [json!(["daemon-status", "now"]), json!(["daemon-status", {}, {}])] {
        let answer = client.send(&request);
        assert!(answer["error"].is_string(), "{request}");
        assert_eq!(
            answer.get("protocol_version"),
            None,
            "no version is known: {request}"
        );
    }
    for request in [json!(["root-status"]), json!(["path-status", "relative"])] {
        let answer = client.send(&request);
        assert!(answer["error"].is_string(), "{request}");
        assert_eq!(answer["protocol_version"], json!(1), "{request}");
    }
}

#[test]
fn bser_clients_get_the_same_status() {
    let (_daemon, mut client, root) = start_watching_files(&["a"]);
    let request =
        ("path-status", root.join("a").to_str().expect("it is UTF-8").to_owned());
    let from_bser: PathStatus = client.send_bser(&in_newest_version(json!(request)));
    let from_json: PathStatus = ask(&mut client, &json!(request));
    assert_eq!(from_bser.path, from_json.path);
    let from_bser = watched_path(from_bser);
    let from_json = watched_path(from_json);
    assert_eq!(entry_of(&from_bser), entry_of(&from_json));
    assert_eq!(known(&from_bser).coverage, known(&from_json).coverage);
}

// --- Daemon ---

#[test]
fn the_daemon_status_is_about_this_daemon() {
    let dir = temp_root();
    write_config(&dir.path, "settle = '30ms'");
    let daemon = Daemon::start_in(dir.dir);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let status: DaemonStatus = ask(&mut client, &json!(["daemon-status"]));
    assert_eq!(status.process_id, ProcessId(daemon.child.id()));
    assert_eq!(status.socket, Some(bytes(&socket(daemon.dir.path()))));
    let memory = status.memory.expect("Linux says how much memory it uses");
    assert!(memory.now > ByteSize(0) && memory.now <= memory.peak, "{memory:?}");
    let file = status.config.file.expect("there is a home directory");
    assert_eq!(
        (file.path, file.exists),
        (Some(bytes(&config_file(daemon.dir.path()))), true)
    );
    let settle = Setting { value: Millis(30), source: SettingSource::User };
    assert_eq!(status.config.settings.settle_ms, settle);
    let [limit] = status.limits.as_slice() else { panic!("Linux has one limit") };
    assert_eq!((&limit.kind, limit.used_by_watchgoose), (&LimitKind::InotifyWatches, 1));
    let allowed = fs::read_to_string("/proc/sys/fs/inotify/max_user_watches");
    let allowed = allowed.expect("the limit is known").trim().parse().ok();
    assert_eq!(limit.allowed, allowed);
    let paths: Vec<_> = status.roots.iter().map(|root| &root.path).collect();
    assert_eq!(paths, [&bytes(&root)]);
}

// --- Roots ---

fn ask_root(client: &mut Client, path: &Path) -> WatchedRoot {
    let status: RootStatus = ask(client, &json!(["root-status", path]));
    match status.state {
        RootState::Watched(watched) => *watched,
        state @ (RootState::NotWatched | RootState::Restoring | RootState::Ended(_)) => {
            panic!("{state:?} isn't watched")
        }
    }
}

#[test]
fn the_root_status_has_what_happens_in_the_root() {
    let (daemon, mut client, root) = start_watching_files(&["src/a", "b"]);
    client.query(&root, &json!({}));
    client.query(&root, &json!({}));
    set_trigger(
        &mut client,
        &root,
        &json!({"name": "build", "command": ["true"], "expression": "false"}),
        "created",
    );
    client.subscribe(&root, "editor", &json!({}));
    let mut other = daemon.connect();
    other.send(&json!(["state-enter", root, "busy"]));
    let status = ask_root(&mut other, &root.join("src"));
    let TreeState::Read(tree) = status.tree else { panic!("{status:?} was read") };
    assert!(!tree.lacks_changes);
    assert_eq!((status.size.files, status.size.directories), (2, 2));
    assert_eq!(
        (status.events.source, status.events.registered),
        (EventSource::Inotify, 2)
    );
    assert_eq!((status.events.losses, status.events.problem), (None, None));
    assert_eq!((status.queries.count, status.queries.running), (3, 0));
    let times = status.queries.times.expect("queries were answered");
    assert!(times.usual_us <= times.slowest_us, "{times:?}");
    assert_eq!(status.uncovered, []);
    let process_id = Some(ProcessId(process::id()));
    let subscription = Subscription { name: "editor".to_owned(), process_id };
    assert_eq!(status.subscriptions, [subscription]);
    let build = Trigger {
        name: "build".to_owned(),
        definition: Some(TriggerDefinition {
            command: vec![PathBytes(b"true".to_vec())],
            relative_root: None,
            expression: Some(json!("false")),
        }),
        was_restored: false,
        running: None,
        last_run: None,
    };
    assert_eq!(status.triggers, [build]);
    let state = AssertedState { name: "busy".to_owned(), phase: StatePhase::Asserted };
    assert_eq!(status.states, [state]);

    let answer = other.send(&json!(["debug-get-asserted-states", root]));
    let expected = json!({
        "version": answer["version"],
        "root": root,
        "states": [{"name": "busy", "state": "Asserted"}],
    });
    assert_eq!(answer, expected);
}

fn trigger_status(client: &mut Client, root: &Path, name: &str) -> Trigger {
    let mut triggers = ask_root(client, root).triggers.into_iter();
    triggers.find(|trigger| trigger.name == name).expect("the trigger is listed")
}

fn last_run(client: &mut Client, root: &Path, name: &str) -> FinishedRun {
    let mut last = None;
    wait_until(RECEIVE_TIMEOUT, "the run ends", || {
        let status = trigger_status(client, root, name);
        last = status.last_run.filter(|_| status.running.is_none());
        last.is_some()
    });
    last.expect("the wait has found it")
}

#[test]
fn the_root_status_says_how_each_trigger_ended() {
    let (_daemon, mut client, root) = start_watching_files(&["a", "b"]);
    let shell = |script: &str| json!(["sh", "-c", script]);
    let kill = Signal { number: 9, name: Some("SIGKILL".to_owned()) };
    for (name, command, expected) in [
        ("fine", shell("exit 0"), RunOutcome::Exited(0)),
        ("fails", shell("exit 3"), RunOutcome::Exited(3)),
        ("killed", shell("kill -9 $$"), RunOutcome::Signalled(kill)),
    ] {
        let trigger = json!({"name": name, "command": command});
        set_trigger(&mut client, &root, &trigger, "created");
        let run = last_run(&mut client, &root, name);
        assert_eq!((run.outcome, run.files), (expected, 2), "{name}");
    }
    let missing = json!({"name": "missing", "command": ["/no/such/program"]});
    set_trigger(&mut client, &root, &missing, "created");
    match last_run(&mut client, &root, "missing").outcome {
        RunOutcome::NotStarted(Some(error)) => {
            assert!(error.starts_with("can't run /no/such/program in "), "{error}");
        }
        outcome @ (RunOutcome::Exited(_)
        | RunOutcome::Signalled(_)
        | RunOutcome::NotStarted(None)
        | RunOutcome::Replaced
        | RunOutcome::Unknown(_)
        | RunOutcome::Other(_)) => panic!("{outcome:?} isn't an error"),
    }

    let daemon = client.send(&json!(["daemon-status"]));
    let text = daemon.to_string();
    assert!(text.contains("\"missing\"") && !text.contains("/no/such"), "{text}");
    assert!(!text.contains("exit 3"), "commands can contain secrets: {text}");
    let status: DaemonStatus = ask(&mut client, &json!(["daemon-status"]));
    let RootState::Watched(watched) = &status.roots[0].state else {
        panic!("{status:?} has the root")
    };
    let outcomes = watched.triggers.iter().map(|trigger| {
        assert_eq!(trigger.definition, None);
        trigger.last_run.as_ref().map(|run| run.outcome.clone())
    });
    assert!(outcomes.collect::<Vec<_>>().contains(&Some(RunOutcome::NotStarted(None))));
}

#[test]
fn a_running_trigger_doesnt_hold_up_the_status() {
    let (_daemon, mut client, root) = start_watching_files(&["a"]);
    let runs = CommandRuns::new();
    let script = "echo run > \"$0\"; exec sleep 1000";
    let trigger = shell_trigger(script, &runs.pipe);
    set_trigger(&mut client, &root, &trigger, "created");
    runs.wait_for(|output| output == "run\n");
    let is_running = |client: &mut Client, is_wanted: fn(&Trigger) -> bool| {
        let mut status = None;
        wait_until(RECEIVE_TIMEOUT, "the command runs", || {
            let now = trigger_status(client, &root, "t");
            let is_found = now.running.is_some() && is_wanted(&now);
            status = Some(now);
            is_found
        });
        status.expect("the wait has asked")
    };
    let first = is_running(&mut client, |_| true);
    assert_eq!(first.last_run, None);

    fs::write(root.join("b"), "").expect("file written");
    runs.wait_for(|output| output == "run\n");
    let second = is_running(&mut client, |trigger| trigger.last_run.is_some());
    let replaced = second.last_run.expect("the wait has checked it");
    assert_eq!(replaced.outcome, RunOutcome::Replaced);
    let running = second.running.expect("the wait has checked it");
    assert_eq!((replaced.files, running.files), (1, 2), "the first file is there again");
    client.send(&json!(["trigger-del", root, "t"]));
}

#[test]
fn a_trigger_with_other_strings_is_only_shown_to_clients_that_can_read_them() {
    #[derive(Serialize)]
    struct Definition {
        name: &'static str,
        command: Vec<PathBytes>,
    }

    let (daemon, mut client, root) = start_watching();
    let expected = vec![PathBytes(b"true".to_vec()), PathBytes(b"\xff".to_vec())];
    let trigger = Definition { name: "t", command: expected.clone() };
    let mut bser = daemon.connect();
    let _: IgnoredAny = bser.send_bser(&("trigger", &*root, trigger));
    let status: RootStatus =
        bser.send_bser(&in_newest_version(json!(["root-status", &*root])));
    let RootState::Watched(status) = status.state else { panic!("{status:?}") };
    let definition = status.triggers[0].definition.as_ref();
    assert_eq!(definition.map(|definition| &definition.command), Some(&expected));
    assert_eq!(trigger_status(&mut client, &root, "t").definition, None);
}

// <llm-prose>
// `watchman_client` encodes paths as byte strings when jj registers this trigger.
// </llm-prose>
#[test]
fn the_trigger_of_jj_is_shown() {
    #[derive(Serialize)]
    struct Definition<E> {
        name: &'static str,
        command: [&'static str; 4],
        expression: E,
    }

    let (daemon, mut client, root) = start_watching();
    let command = ["jj", "--quiet", "util", "snapshot"];
    let [git, jj] =
        [".git", ".jj"].map(|name| ByteString::from(name.as_bytes().to_vec()));
    let names = ("name", [&git, &jj], "wholename");
    let expression = ("not", ("anyof", names, ("dirname", &git), ("dirname", &jj)));
    let trigger = Definition { name: "jj-background-monitor", command, expression };
    let _: IgnoredAny = daemon.connect().send_bser(&("trigger", &*root, trigger));
    let definition =
        trigger_status(&mut client, &root, "jj-background-monitor").definition;
    let expected = TriggerDefinition {
        command: command.map(|word| PathBytes(word.as_bytes().to_vec())).to_vec(),
        relative_root: None,
        expression: Some(json!([
            "not",
            [
                "anyof",
                ["name", [".git", ".jj"], "wholename"],
                ["dirname", ".git"],
                ["dirname", ".jj"]
            ]
        ])),
    };
    assert_eq!(definition, Some(expected));
}

#[test]
fn uncovered_and_unreadable_paths_have_examples() {
    let (_daemon, mut client, root) = start_watching_files(&["1"]);
    for link in ["2", "3", "4"] {
        fs::hard_link(root.join("1"), root.join(link)).expect("link created");
    }
    fs::create_dir(root.join("closed")).expect("directory created");
    set_mode(&root.join("closed"), 0o000);
    client.query(&root, &json!({}));
    let status = ask_root(&mut client, &root);
    let daemon: DaemonStatus = ask(&mut client, &json!(["daemon-status"]));
    set_mode(&root.join("closed"), 0o700);
    let group = |reason, count, examples: &[&str]| UncoveredGroup {
        reason,
        looked_at_by: LookedAtBy::QueriesAndChecks,
        count,
        examples: examples
            .iter()
            .map(|name| UncoveredExample { path: bytes(&root.join(name)) })
            .collect(),
    };
    let expected = [
        group(UncoveredReason::Unreadable, 1, &["closed"]),
        group(UncoveredReason::SeveralLinks, 4, &["1", "2", "3"]),
    ];
    assert_eq!(status.uncovered, expected);
    let [unreadable] = status.unreadable.examples.as_slice() else {
        panic!("one directory can't be read: {:?}", status.unreadable)
    };
    assert_eq!(
        (&unreadable.path, unreadable.error.code),
        (&bytes(&root.join("closed")), Some(13))
    );

    let RootState::Watched(in_daemon) = &daemon.roots[0].state else {
        panic!("{daemon:?} watches the root")
    };
    assert!(in_daemon.uncovered.iter().all(|group| group.examples.is_empty()));
    assert_eq!((in_daemon.unreadable.count, in_daemon.unreadable.examples.len()), (1, 0));
}

#[test]
fn each_setting_has_its_source() {
    let dir = temp_root();
    write_config(&dir.path, "settle = '30ms'\nignore-dirs = ['out']");
    let daemon = Daemon::start_in(dir.dir);
    let mut client = daemon.connect();
    let project = json!({"ignore_dirs": ["target"], "idle_reap_age_seconds": 7});
    let root = configured_root(&mut client, &project);
    let config = ask_root(&mut client, &root).config;
    let user = Setting { value: Millis(30), source: SettingSource::User };
    assert_eq!(config.settle_ms, user);
    let project = Setting { value: Some(Millis(7000)), source: SettingSource::Project };
    assert_eq!(config.idle_timeout_ms, project);
    assert_eq!(config.gc_age_ms.source, SettingSource::Default);
    let rules = config
        .ignored
        .iter()
        .map(|rule| (rule.directory.0.as_slice(), rule.source.clone()));
    let expected: [(&[u8], _); 6] = [
        (b"out", IgnoreSource::UserIgnoreDirs),
        (b"target", IgnoreSource::ProjectIgnoreDirs),
        (b".git", IgnoreSource::DefaultIgnoreVcs),
        (b".svn", IgnoreSource::DefaultIgnoreVcs),
        (b".hg", IgnoreSource::DefaultIgnoreVcs),
        (b".jj", IgnoreSource::DefaultIgnoreVcs),
    ];
    assert_eq!(rules.collect::<Vec<_>>(), expected);
}

#[test]
fn asking_about_another_directory_doesnt_watch_it() {
    let (_daemon, mut client, root) = start_watching();
    let other = temp_root();
    let status: RootStatus = ask(&mut client, &json!(["root-status", other]));
    assert_eq!((status.path, status.state), (bytes(&other), RootState::NotWatched));
    let status: PathStatus = ask(&mut client, &json!(["path-status", other.join("a")]));
    assert_eq!(status.state, PathState::NotWatched);
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([root]));
}

#[test]
fn a_path_that_ends_in_dots_is_resolved() {
    let (_daemon, mut client, root) = start_watching_files(&["src/a"]);
    let above: RootStatus = ask(&mut client, &json!(["root-status", root.join("..")]));
    assert_eq!(above.state, RootState::NotWatched);
    ask_root(&mut client, &root.join("src/.."));

    let above: PathStatus = ask(&mut client, &json!(["path-status", root.join("..")]));
    assert_eq!(above.state, PathState::NotWatched);
    let status: PathStatus =
        ask(&mut client, &json!(["path-status", root.join("src/..")]));
    assert_eq!(status.path, bytes(&root));
    for command in ["root-status", "path-status"] {
        let answer = client.send(&json!([command, root.join("missing/..")]));
        let error = answer["error"].as_str().expect("the path can't be resolved");
        assert!(error.contains("can't look up"), "{error}");
    }
}

#[test]
fn a_missing_path_below_a_symlink_to_the_root_is_in_the_root() {
    let (daemon, mut client, root) = start_watching_files(&["dir/sub/x", "gone/x"]);
    client.query(&root, &json!({}));
    let link = daemon.dir.path().join("link");
    symlink(&root, &link).expect("symlink created");
    for name in ["dir", "gone"] {
        fs::remove_dir_all(root.join(name)).expect("directory removed");
    }
    fs::write(root.join("dir"), "").expect("file written");
    for name in ["dir/sub/x", "gone/x"] {
        let request = json!(["path-status", link.join(name)]);
        let status: PathStatus = ask(&mut client, &request);
        assert_eq!(status.path, bytes(&root.join(name)));
        assert_eq!(watched_path(status).on_disk, OnDisk::Missing, "{name}");
        ask_root(&mut client, &link.join(name));
    }
    for command in ["root-status", "path-status"] {
        let answer = client.send(&json!([command, link.join("gone/../x")]));
        let error = answer["error"].as_str().expect("the path can't be resolved");
        assert!(error.contains("can't look up"), "{error}");
    }
}

// --- Paths ---

fn watched_path(status: PathStatus) -> WatchedPath {
    match status.state {
        PathState::Watched(watched) => *watched,
        state @ (PathState::NotWatched
        | PathState::Restoring(_)
        | PathState::Ignored(_)) => panic!("{state:?} isn't watched"),
    }
}

fn ask_path(client: &mut Client, path: &Path) -> WatchedPath {
    watched_path(ask(client, &json!(["path-status", path])))
}

fn known(path: &WatchedPath) -> &KnownPath {
    path.known.as_ref().expect("the tree has been read")
}

fn entry_of(path: &WatchedPath) -> &Entry {
    match &known(path).in_view {
        InView::Present(present) => &present.entry,
        state @ (InView::NeverSeen | InView::Deleted(_)) => {
            panic!("{state:?} isn't there")
        }
    }
}

#[test]
fn a_path_has_what_the_view_and_the_disk_have() {
    let (_daemon, mut client, root) = start_watching_files(&["dir/a", "dir/b", "gone"]);
    fs::write(root.join("dir/a"), "12345").expect("file written");
    fs::hard_link(root.join("dir/b"), root.join("link")).expect("link created");
    symlink("dir", root.join("symlink")).expect("symlink created");
    client.query(&root, &json!({}));
    fs::remove_file(root.join("gone")).expect("file removed");
    client.query(&root, &json!({}));

    let file = ask_path(&mut client, &root.join("dir/a"));
    let metadata = fs::metadata(root.join("dir/a")).expect("the file is there");
    let expected = Stat {
        kind: FileKind::File,
        size: ByteSize(5),
        access: Access::Unix(UnixAccess {
            permissions: Permissions(metadata.mode() & 0o7777),
            user: UserId(metadata.uid()),
            group: GroupId(metadata.gid()),
        }),
        links: 1,
        modified: Timestamp {
            secs: metadata.mtime(),
            nanos: metadata.mtime_nsec() as u32,
        },
        changed: Timestamp {
            secs: metadata.ctime(),
            nanos: metadata.ctime_nsec() as u32,
        },
        created: None,
        device: DeviceId(metadata.dev()),
        file: FileId(metadata.ino().into()),
    };
    assert_eq!(entry_of(&file), &Entry::File(expected));
    assert_eq!(file.on_disk, OnDisk::Present(DiskEntry { stat: expected, target: None }));
    assert_eq!(known(&file).coverage, PathCoverage::Covered);

    let through_symlink = ask_path(&mut client, &root.join("symlink/a"));
    assert_eq!(entry_of(&through_symlink), entry_of(&file));
    let link = ask_path(&mut client, &root.join("symlink"));
    let OnDisk::Present(DiskEntry { stat, target }) = &link.on_disk else {
        panic!("{link:?} is there")
    };
    assert_eq!((stat.kind, stat.size), (FileKind::Symlink, ByteSize(3)));
    assert_eq!(target, &Some(PathBytes(b"dir".to_vec())));
    assert_eq!(entry_of(&link), &Entry::File(*stat));
    for (given, expected) in [
        ("symlink", "symlink"),
        ("symlink/", "dir"),
        ("symlink/.", "dir"),
        ("dir/a/", "dir/a"),
        ("missing/", "missing"),
    ] {
        let given = format!("{}/{given}", root.display());
        let status: PathStatus = ask(&mut client, &json!(["path-status", given]));
        let expected = root.join(expected);
        assert_eq!(status.path.0, expected.as_os_str().as_bytes(), "{given}");
    }

    let linked = ask_path(&mut client, &root.join("link"));
    let expected = UncoveredPath {
        reason: UncoveredReason::SeveralLinks,
        looked_at_by: LookedAtBy::QueriesAndChecks,
        directory: None,
    };
    assert_eq!(known(&linked).coverage, PathCoverage::Uncovered(expected));

    let contents_of = |path: &WatchedPath| match entry_of(path) {
        Entry::Directory(directory) => directory.contents.clone(),
        entry @ (Entry::File(_) | Entry::Unreadable(_)) => panic!("{entry:?}"),
    };
    let dir = ask_path(&mut client, &root.join("dir"));
    assert_eq!(contents_of(&dir), DirectoryContents::Entries(2));
    let of_root = ask_path(&mut client, &root);
    assert_eq!(contents_of(&of_root), DirectoryContents::Entries(3));

    let gone = ask_path(&mut client, &root.join("gone"));
    let InView::Deleted(deleted) = known(&gone).in_view else { panic!("{gone:?}") };
    let last_known = deleted.last_known.expect("watchgoose has seen the file");
    assert_eq!((last_known.kind, last_known.size), (FileKind::File, ByteSize(0)));
    assert_eq!(gone.on_disk, OnDisk::Missing);
    let never = ask_path(&mut client, &root.join("missing/file"));
    assert_eq!(known(&never).in_view, InView::NeverSeen);
    assert_eq!(never.on_disk, OnDisk::Missing);
}

#[test]
fn a_file_in_a_closed_directory_is_uncovered_because_of_the_directory() {
    let (_daemon, mut client, root) = start_watching_files(&["closed/a"]);
    set_mode(&root.join("closed"), 0o000);
    client.query(&root, &json!({}));
    let file = ask_path(&mut client, &root.join("closed/a"));
    set_mode(&root.join("closed"), 0o700);
    let expected = UncoveredPath {
        reason: UncoveredReason::Unreadable,
        looked_at_by: LookedAtBy::QueriesAndChecks,
        directory: Some(bytes(&root.join("closed"))),
    };
    assert_eq!(known(&file).coverage, PathCoverage::Uncovered(expected));
    assert!(matches!(file.on_disk, OnDisk::Unknown(_)), "{file:?}");
}

#[test]
fn an_ignored_path_names_the_rule() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"ignore_dirs": ["target"]}));
    let mut ask = |name: &str| -> PathStatus {
        ask(&mut client, &json!(["path-status", root.join(name)]))
    };
    let ignored = |directory: &[u8], part, source| {
        let rule = IgnoreRule { directory: PathBytes(directory.to_vec()), part, source };
        let on_disk = OnDisk::Missing;
        PathState::Ignored(Box::new(IgnoredPath { root: bytes(&root), rule, on_disk }))
    };
    let of_project =
        ignored(b"target", IgnoredPart::Directory, IgnoreSource::ProjectIgnoreDirs);
    assert_eq!(ask("target").state, of_project);
    assert_eq!(ask("target/debug/a").state, of_project);
    let of_vcs = ignored(
        b".git",
        IgnoredPart::SubdirectoryContents,
        IgnoreSource::DefaultIgnoreVcs,
    );
    assert_eq!(ask(".git/objects/ab").state, of_vcs);
    fs::create_dir(root.join("target")).expect("directory created");
    let PathState::Ignored(target) = ask("target").state else { panic!("it is ignored") };
    let OnDisk::Present(entry) = target.on_disk else { panic!("{target:?} is there") };
    assert_eq!(entry.stat.kind, FileKind::Dir);
    let lock = watched_path(ask(".git/index.lock"));
    assert_eq!(known(&lock).in_view, InView::NeverSeen);
}

// --- The command-line tool ---

// <llm-prose>
/// Watches `above/root` so the test can move the root away by renaming `above`, which
/// generates no event on Linux. Renaming the root itself would end the watch.
// </llm-prose>
fn watch_below(client: &mut Client, above: &Path) -> PathBuf {
    let root = above.join("root");
    fs::create_dir_all(root.join("src")).expect("directory created");
    fs::write(root.join("src/a"), "").expect("file written");
    client.send(&json!(["watch", root]));
    client.query(&root, &json!({}));
    root
}

#[test]
fn no_command_vouches_for_a_root_that_was_moved_away() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let dir = temp_root();
    let root = watch_below(&mut client, &dir.join("above"));
    fs::rename(dir.join("above"), dir.join("away")).expect("directory renamed");

    let status: DaemonStatus = ask(&mut client, &json!(["daemon-status"]));
    let RootState::Watched(in_daemon) = &status.roots[0].state else {
        panic!("{status:?} watches the root")
    };
    let trees = [
        in_daemon.tree.clone(),
        ask_root(&mut client, &root).tree,
        ask_path(&mut client, &root).tree,
        ask_path(&mut client, &root.join("src/a")).tree,
    ];
    for tree in &trees {
        let TreeState::Failing(failing) = tree else { panic!("{tree:?}: it is gone") };
        assert_eq!(failing.error.code, Some(2));
    }

    let path = |path: &Path| path.to_str().expect("it is UTF-8").to_owned();
    for command in [
        vec!["daemon-status".to_owned()],
        vec!["root-status".to_owned(), path(&root)],
        vec!["path-status".to_owned(), path(&root)],
        vec!["path-status".to_owned(), path(&root.join("src/a"))],
    ] {
        let mut tool = terminal_tool(daemon.dir.path());
        let (_, text) = in_terminal(tool.args(&command).env("NO_COLOR", "1"));
        assert!(text.contains("can't be read"), "{text}");
        for claim in ["up to date", "every change"] {
            assert!(!text.contains(claim), "{text}");
        }
    }
    fs::rename(dir.join("away"), dir.join("above")).expect("directory renamed back");
    assert!(matches!(ask_root(&mut client, &root).tree, TreeState::Read(_)));
}

#[test]
fn json_leaves_out_what_isnt_utf8_unless_the_question_is_about_it() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    let log = dir.path().join(OsStr::from_bytes(b"log\xff"));
    command.arg("--logfile").arg(&log);
    let daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let dir = temp_root();
    let odd = dir.join(OsStr::from_bytes(b"odd\xff"));
    fs::create_dir(&odd).expect("directory created");
    fs::write(odd.join("file"), "").expect("file written");
    let mut bser = daemon.connect();
    let _: IgnoredAny = bser.send_bser(&("watch", bytes(&odd)));

    let request = in_newest_version(json!(["daemon-status"]));
    let answer = client.send(&request);
    assert_eq!(answer.get("error"), None, "{answer}");
    let warning = answer["warning"].as_str().expect("there is a warning");
    assert!(
        warning.starts_with("1 root whose path isn't UTF-8 was left out"),
        "{warning}"
    );
    let status: DaemonStatus = serde_json::from_value(answer).expect("it is complete");
    assert_eq!(status.log, LogTarget::File(None));
    let paths: Vec<_> = status.roots.iter().map(|root| &root.path).collect();
    assert_eq!(paths, [&bytes(&root)]);
    let status: DaemonStatus = bser.send_bser(&request);
    assert_eq!((status.log, status.roots.len()), (LogTarget::File(Some(bytes(&log))), 2));

    let link = dir.join("link");
    symlink(&odd, &link).expect("symlink created");
    for command in ["root-status", "path-status"] {
        let answer = client.send(&json!([command, link.join("file")]));
        let error = answer["error"].as_str().expect("it can't be answered");
        assert!(error.starts_with("the response has a path that isn't UTF-8"), "{error}");
        assert_eq!(answer["protocol_version"], json!(1), "{answer}");
    }
}

#[test]
fn a_symlink_target_that_isnt_utf8_is_left_out_of_json_only() {
    let (_daemon, mut client, root) = start_watching();
    let target = OsStr::from_bytes(b"\xff");
    symlink(target, root.join("link")).expect("symlink created");
    let path = root.join("link").to_str().expect("it is UTF-8").to_owned();
    let request = ("path-status", path);
    let target_of = |status: PathStatus| match watched_path(status).on_disk {
        OnDisk::Present(entry) => entry.target,
        on_disk @ (OnDisk::Missing | OnDisk::Unknown(_)) => panic!("{on_disk:?}"),
    };
    let answer = client.send_bser(&in_newest_version(json!(request)));
    assert_eq!(target_of(answer), Some(PathBytes(b"\xff".to_vec())));
    assert_eq!(target_of(ask(&mut client, &json!(request))), None);
}
