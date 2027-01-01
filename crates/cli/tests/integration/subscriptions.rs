// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::Duration,
};

#[test]
fn a_subscription_reports_files_that_stop_matching() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    fs::write(root.join("a"), "").expect("file written");
    // <llm-prose>
    // The daemon must know `dir` is a directory first. If `dir` came and went between
    // syncs, it could have been a file, and the daemon would report it too.
    // </llm-prose>
    fs::create_dir(root.join("dir")).expect("directory created");
    watch(&mut client, &root);
    let query = json!({"expression": ["type", "f"], "fields": ["name", "exists"]});
    let first = client.subscribe(&root, "files", &query);
    assert!(is_fresh(&first), "{first}");
    assert_eq!(first["files"], json!([{"name": "a", "exists": true}]));

    fs::remove_file(root.join("a")).expect("file removed");
    fs::rename(root.join("dir"), root.join("a")).expect("directory renamed");
    let expected = json!([{"name": "a", "exists": false}]);
    let next = client.receive();
    assert_eq!(next["files"], expected, "{next}");
    // <llm-prose>
    // A query run that finds nothing sends no message, so `since` can be later than the
    // first message's `clock`.
    // </llm-prose>
    assert!(next["since"].is_string(), "{next}");
}

#[test]
fn changes_in_an_ignored_directory_dont_hold_up_a_subscription() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    // <llm-prose>
    // The daemon reads events roughly every 50 milliseconds, well within the
    // 200-millisecond settle time. If writes to `build/log` counted as changes, the root
    // would never settle.
    // </llm-prose>
    let config = json!({"ignore_dirs": ["build"], "settle": 200}).to_string();
    fs::write(root.join(".watchmanconfig"), config).expect("file written");
    fs::create_dir(root.join("build")).expect("directory created");
    watch(&mut client, &root);
    let first = client.subscribe(&root, "all", &json!({"fields": ["name"]}));
    assert_eq!(names(&first), set(&[".watchmanconfig"]));

    let busy = root.join("build/log");
    thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
                fs::write(&busy, "x").expect("file written");
            }
        });
        fs::write(root.join("source"), "").expect("file written");
        let changed = names(&client.receive());
        assert!(changed.contains(&"source".into()), "{changed:?}");
        drop(stop);
    });
}

#[test]
fn only_a_client_that_asks_hears_of_changes_without_files() {
    let daemon = Daemon::start();
    for (relative_root, asks) in [("", false), ("", true), ("src", false), ("src", true)]
    {
        let mut client = daemon.connect();
        let required = json!({"required": ["watchgoose_directory_changes"]});
        let answer = client.send(&json!(["version", required]));
        assert_eq!(answer.get("error"), None, "{answer}");
        let root = watched_root(&mut client);
        let dir = root.join(relative_root);
        fs::create_dir_all(&dir).expect("directory created");
        let query = json!({
            "relative_root": relative_root, "expression": ["suffix", "c"], "fields": ["name"],
            "watchgoose_directory_changes": asks,
        });
        client.subscribe(&root, "sources", &query);
        fs::write(dir.join("x.txt"), "").expect("file written");
        fs::remove_file(dir.join("x.txt")).expect("file removed");
        if asks {
            let message = client.receive();
            assert_eq!(names(&message), set(&[]), "{message}");
            assert!(!is_fresh(&message), "{message}");
            continue;
        }
        let options = json!({"sync_timeout": 30_000});
        let flushed = client.send(&json!(["flush-subscriptions", root, options]));
        assert_eq!(flushed["no_sync_needed"], json!(["sources"]), "{flushed}");
        fs::write(dir.join("a.c"), "").expect("file written");
        let message = client.receive();
        assert_eq!(names(&message), set(&["a.c"]), "{message}");
    }
}

#[test]
fn hashing_a_large_file_doesnt_hold_up_a_subscription() {
    // <llm-prose>
    // `large` needs to be the first file the daemon hashes, so we ignore
    // `.watchmanconfig`.
    // </llm-prose>
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let config =
        json!({"content_hash_warming": true, "ignore_dirs": [".watchmanconfig"]});
    let root = configured_root(&mut client, &config);
    client.subscribe(&root, "all", &json!({"fields": ["name"]}));

    // <llm-prose>
    // We size this sparse file outside the root so the daemon can't hash it while it's
    // empty. At full size, hashing it takes minutes.
    // </llm-prose>
    let outside = temp_root();
    let large = File::create(outside.join("large")).expect("file created");
    large.set_len(1 << 40).expect("size set");
    fs::rename(outside.join("large"), root.join("large")).expect("file moved");
    client.wait_for_file("large");
    // <llm-prose>
    // A cache miss means hashing `large` has started, because the daemon checks its cache
    // right before reading a file.
    // </llm-prose>
    let mut other = daemon.connect();
    let mut stats = || other.send(&json!(["debug-contenthash", root]));
    wait_until(RECEIVE_TIMEOUT, "the hashing starts", || {
        stats()["cacheMiss"] != json!(0)
    });
    fs::write(root.join("small"), "").expect("file written");
    client.wait_for_file("small");
    let stats = stats();
    assert_eq!(stats["cacheStore"], json!(0), "`large` is still being hashed: {stats}");
}

#[test]
fn a_subscription_hears_that_its_relative_root_is_gone() {
    let (_daemon, mut client, root) = start_watching_files(&["src/a.c"]);
    let query = json!({
        "relative_root": "src", "glob": ["*.c"], "fields": ["name", "exists"],
    });
    let first = client.subscribe(&root, "sources", &query);
    assert_eq!(first["files"], json!([{"name": "a.c", "exists": true}]), "{first}");

    fs::rename(root.join("src"), root.join("lib")).expect("directory renamed");
    let expected = json!([{"name": "a.c", "exists": false}]);
    let message = client.receive();
    assert_eq!(message["files"], expected, "{message}");
}

// <llm-prose>
// This matches Watchman, where subscriptions ignore the `glob`, `path`, and `suffix`
// generators.
// </llm-prose>
#[test]
fn generators_do_nothing_in_a_subscription() {
    let (daemon, _client, root) = start_watching_files(&["a.c", "b.h"]);
    let queries =
        [json!({"glob": ["*.c"]}), json!({"path": ["a.c"]}), json!({"suffix": ["c"]})];
    for (query, number) in queries.into_iter().zip(1..) {
        let mut query = query;
        query["fields"] = json!(["name", "size"]);
        query["expression"] = json!(["type", "f"]);
        let mut subscriber = daemon.connect();
        let first = subscriber.subscribe(&root, "s", &query);
        let listed = first["files"].as_array().expect("files is a list").len();
        assert_eq!(listed, 2, "{query}: {first}");
        fs::write(root.join("b.h"), "x".repeat(number)).expect("file written");
        let changed = json!({"name": "b.h", "size": number});
        // <llm-prose>
        // `fs::write` truncates the file before writing, which can be announced first.
        // </llm-prose>
        subscriber.receive_until(|message| {
            let files = message["files"].as_array().expect("files is a list");
            let is_only_b = files.iter().all(|file| file["name"] == json!("b.h"));
            assert!(is_only_b, "{query}: {message}");
            message["files"] == json!([changed])
        });
    }
}

#[test]
fn a_client_that_doesnt_read_is_disconnected() {
    let daemon = Daemon::start();
    let mut slow = daemon.connect();
    let answer = slow.send(&json!(["log-level", "debug"]));
    assert_eq!(answer["log_level"], json!("debug"), "{answer}");
    let mut client = daemon.connect();
    let text = "x".repeat(1024 * 1024);
    // <llm-prose>
    // The daemon disconnects a client rather than queuing more than 64 MiB for it.
    // </llm-prose>
    for _ in 0..100 {
        let answer = client.send(&json!(["log", "debug", text]));
        assert_eq!(answer["logged"], json!(true), "{answer}");
    }
    let mut received = Vec::new();
    slow.stream.read_to_end(&mut received).expect("the connection was closed");
    assert!(received.len() < 100 * text.len(), "{}", received.len());
}

#[test]
fn a_state_doesnt_keep_an_ended_watch_in_memory() {
    let (daemon, mut client, root) = start_watching();
    let answer = client.send(&json!(["state-enter", root, "busy"]));
    assert_eq!(answer["state-enter"], json!("busy"), "{answer}");
    let mut log = daemon.connect();
    let answer = log.send(&json!(["log-level", "debug"]));
    assert_eq!(answer["log_level"], json!("debug"), "{answer}");
    let answer = client.send(&json!(["watch-del", root]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    wait_for_log(&mut log, &format!("root: final ref on {}", root.display()));
}

#[test]
fn a_change_during_a_slow_subscription_query_is_announced() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"settle": 0}));
    // <llm-prose>
    // Hashing this 100 MiB sparse file slows the subscription query down enough to write
    // another file during it.
    // </llm-prose>
    const LARGE: u64 = 100 << 20;
    let path = root.join("large");
    let large = File::create(&path).expect("file created");
    large.set_len(LARGE).expect("size set");
    drop(large);
    let append = || {
        let large = File::options().append(true).open(&path);
        large.expect("file opened").write_all(b"x").expect("file written");
    };
    client.subscribe(&root, "s", &json!({"fields": ["name", "content.sha1hex"]}));
    let mut other = daemon.connect();
    let mut hashes_started = || {
        let stats = other.send(&json!(["debug-contenthash", root]));
        stats["cacheMiss"].as_u64().expect("the count is a number")
    };
    for number in 1..=8 {
        let before = hashes_started();
        append();
        wait_until(RECEIVE_TIMEOUT, "the hashing starts", || hashes_started() != before);
        let name = format!("small{number}");
        fs::write(root.join(&name), "").expect("file written");
        let is_small = |file: &Value| file["name"] == json!(name);
        client.receive_until(|message| {
            message["files"].as_array().expect("files is a list").iter().any(is_small)
        });
    }
}

#[test]
fn a_subscription_waits_for_a_source_control_command() {
    let daemon = Daemon::start();
    let mut patient = daemon.connect();
    let mut eager = daemon.connect();
    let root = watched_root(&mut patient);
    fs::create_dir(root.join(".git")).expect("directory created");
    // <llm-prose>
    // The daemon needs to see the lock before subscribing. Otherwise, a subscription
    // could check for locks before the lock appears, then find it when looking for
    // changes and legitimately report it.
    // </llm-prose>
    let lock = root.join(".git/index.lock");
    fs::write(&lock, "").expect("file written");
    let mut query = json!({"expression": ["type", "f"], "fields": ["name", "exists"]});
    let first = patient.subscribe(&root, "s", &query);
    assert_eq!(reported_existence(&first), existence(&[(".git/index.lock", true)]));
    query["defer_vcs"] = json!(false);
    eager.subscribe(&root, "s", &query);
    // <llm-prose>
    // The daemon notifies all subscriptions together, so once `eager` receives `file`,
    // `patient` would most likely have received a message too if it hadn't waited for the
    // lock.
    // </llm-prose>
    fs::write(root.join("file"), "").expect("file written");
    eager.receive_until(|message| {
        reported_existence(message).contains_key(&"file".into())
    });
    fs::remove_file(&lock).expect("file removed");
    let message = patient.receive();
    let expected = existence(&[(".git/index.lock", false), ("file", true)]);
    assert_eq!(reported_existence(&message), expected, "{message}");
}

#[test]
fn a_new_subscription_hears_once_about_each_state_it_names() {
    let (daemon, mut client, root) = start_watching();
    let mut other = daemon.connect();
    for state in ["busy", "unnamed"] {
        let answer = other.send(&json!(["state-enter", root, state]));
        assert_eq!(answer["state-enter"], json!(state), "{answer}");
    }
    let query = json!({"defer": ["busy", "busy", "idle"], "drop": ["busy"]});
    let answer = client.send(&json!(["subscribe", root, "s", query]));
    assert_eq!(answer["asserted-states"], json!(["busy"]), "{answer}");
}

#[test]
fn a_client_can_be_in_states_with_the_same_name_on_several_roots() {
    let (_daemon, mut client, first) = start_watching();
    let second = watched_root(&mut client);
    for command in ["state-enter", "state-leave"] {
        for root in [&first, &second] {
            let answer = client.send(&json!([command, root, "busy"]));
            assert_eq!(answer[command], json!("busy"), "{answer}");
        }
    }
}

#[test]
fn a_state_ends_when_its_client_disconnects() {
    let (daemon, mut client, root) = start_watching();
    client.subscribe(&root, "s", &json!({"fields": ["name"], "defer": ["busy"]}));
    let mut other = daemon.connect();
    let answer = other.send(&json!(["state-enter", root, "busy"]));
    assert_eq!(answer["state-enter"], json!("busy"), "{answer}");
    assert_eq!(client.receive()["state-enter"], json!("busy"));
    fs::write(root.join("file"), "").expect("file written");
    drop(other);
    let message = client.receive();
    assert_eq!(message["state-leave"], json!("busy"), "{message}");
    assert_eq!(message["abandoned"], json!(true), "{message}");
    client.wait_for_file("file");
}

#[test]
fn a_client_that_reads_can_receive_any_amount() {
    let daemon = Daemon::start();
    let mut reader = daemon.connect();
    let answer = reader.send(&json!(["log-level", "debug"]));
    assert_eq!(answer["log_level"], json!("debug"), "{answer}");
    let mut client = daemon.connect();
    let text = "x".repeat(1024 * 1024);
    // <llm-prose>
    // 80 MiB exceeds the daemon's per-client queue limit.
    // </llm-prose>
    for _ in 0..80 {
        let answer = client.send(&json!(["log", "debug", text]));
        assert_eq!(answer["logged"], json!(true), "{answer}");
        wait_for_log(&mut reader, &text);
    }
}

// <llm-prose>
// Writing through `link` generates no event for `linked`, so only a background check
// finds it. Checks must still run while `busy` keeps changing.
// </llm-prose>
#[test]
fn a_write_through_a_link_outside_the_root_is_announced() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let outside = temp_root();
    fs::write(root.join("linked"), "").expect("file written");
    fs::hard_link(root.join("linked"), outside.join("link")).expect("link created");
    watch(&mut client, &root);
    let query = json!({"expression": ["type", "f"], "fields": ["name", "size"]});
    let first = client.subscribe(&root, "s", &query);
    assert_eq!(first["files"], json!([{"name": "linked", "size": 0}]));

    let busy = root.join("busy");
    thread::scope(|scope| {
        let (stop, stopped) = mpsc::channel::<()>();
        scope.spawn(move || {
            let pause = Duration::from_millis(300);
            while stopped.recv_timeout(pause) == Err(mpsc::RecvTimeoutError::Timeout) {
                fs::write(&busy, "x").expect("file written");
            }
        });
        fs::write(outside.join("link"), "changed").expect("file written");
        let changed = json!({"name": "linked", "size": 7});
        client.receive_until(|message| {
            message["files"].as_array().expect("files is a list").contains(&changed)
        });
        drop(stop);
    });
}

#[test]
fn a_subscription_to_a_quiet_root_hears_what_events_miss() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let outside = temp_root();
    // <llm-prose>
    // Putting `linked` directly in the root could let the daemon find the write without a
    // check, because even without an event it stats the root and looks at the files in it
    // if the root's metadata changed.
    // </llm-prose>
    fs::create_dir(root.join("dir")).expect("directory created");
    let linked = root.join("dir/linked");
    fs::write(&linked, "").expect("file written");
    fs::hard_link(&linked, outside.join("link")).expect("link created");
    watch(&mut client, &root);
    let fields = json!(["name", "size"]);
    // <llm-prose>
    // We want to subscribe while the daemon is waiting for changes without asking for
    // checks, as it does with no subscription or trigger.
    //
    // Waiting 500 milliseconds without a change gives the daemon, which announces changes
    // after 20 milliseconds by default, time to enter that wait again.
    // </llm-prose>
    client.query(&root, &json!({"settle_period": 500, "settle_timeout": 30_000}));
    client.subscribe(&root, "s", &json!({"expression": ["type", "f"], "fields": fields}));
    fs::write(outside.join("link"), "changed").expect("file written");
    let changed = json!({"name": "dir/linked", "size": 7});
    client.receive_until(|message| {
        message["files"].as_array().expect("files is a list").contains(&changed)
    });
}

#[test]
fn unsubscribing_only_looks_at_the_name() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let subscribed = watched_root(&mut client);
    let other = watched_root(&mut client);
    client.subscribe(&subscribed, "build", &json!({"fields": ["name"]}));
    let mut unsubscribe =
        |root: &Path| client.send(&json!(["unsubscribe", root, "build"]));
    let unwatched = temp_root();
    let refused = unsubscribe(&unwatched);
    assert!(refused["error"].is_string(), "{refused}");
    assert_eq!(unsubscribe(&other)["deleted"], json!(true));
    assert_eq!(unsubscribe(&subscribed)["deleted"], json!(false));
}

#[test]
fn a_subscription_cant_start_from_a_timestamp() {
    let (_daemon, mut client, root) = start_watching();
    let answer = client.send(&json!(["subscribe", root, "s", {"since": 1}]));
    let error = answer["error"].as_str().expect("the subscription is refused");
    assert!(error.contains("does not support a unix timestamp"), "{error}");
}

// <llm-prose>
// This request fits under the 32 MiB limit, but takes more than 64 MiB once decoded.
// </llm-prose>
#[test]
fn a_client_that_reads_gets_a_state_with_much_metadata() {
    let (daemon, mut subscriber, root) = start_watching();
    subscriber.subscribe(&root, "s", &json!({"fields": ["name"]}));
    let metadata: serde_json::Map<String, Value> =
        (0..900_000).map(|number| (format!("{number:0>20}"), json!(0))).collect();
    let mut client = daemon.connect();
    let request = json!(["state-enter", root, {"name": "big", "metadata": metadata}]);
    assert!(request.to_string().len() < 32 << 20, "the request is allowed");
    let answer = client.send(&request);
    assert_eq!(answer["state-enter"], json!("big"), "{answer}");
    subscriber.receive_until(|message| message.get("state-enter").is_some());
}
