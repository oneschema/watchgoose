// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
#[cfg(target_os = "linux")]
use rustix::fs::{CWD, RenameFlags, renameat_with};
use rustix::process::geteuid;
use serde_json::{Value, json};
use std::{
    fs, iter,
    os::unix::fs::symlink,
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

// <llm-prose>
/// `receive_cancellation` needs these fields.
// </llm-prose>
fn subscribe(client: &mut Client, root: &Path) {
    client.subscribe(root, "s", &json!({"fields": ["name", "exists"]}));
}

// <llm-prose>
/// Before cancellation, the daemon doesn't know whether files are gone, so it must not
/// report `exists: false`. Except on Linux, existing files can still be reported again
/// first.
// </llm-prose>
fn receive_cancellation(client: &mut Client) -> Value {
    client.receive_until(|message| {
        let is_canceled = message["canceled"] == json!(true);
        if !is_canceled {
            let is_repeated = reported_existence(message).values().all(|exists| *exists);
            let can_repeat = !cfg!(target_os = "linux");
            assert!(can_repeat && is_repeated, "the watch just ends: {message}");
        }
        is_canceled
    })
}

// <llm-prose>
// On Linux and illumos, renaming a directory above the root generates no event, so
// watchgoose looks up the root path about once a second while a subscriber waits.
// </llm-prose>
#[test]
fn subscribers_hear_that_a_directory_above_the_root_was_renamed() {
    for is_replaced in [false, true] {
        let daemon = Daemon::start();
        let mut client = daemon.connect();
        let dir = temp_root();
        let parent = dir.join("parent");
        let root = parent.join("root");
        fs::create_dir_all(&root).expect("directories created");
        watch(&mut client, &root);
        subscribe(&mut client, &root);
        fs::rename(&parent, dir.join("elsewhere")).expect("directory renamed");
        if is_replaced {
            fs::write(&parent, "").expect("file written");
        }
        let message = receive_cancellation(&mut client);
        // <llm-prose>
        // With `is_replaced`, the daemon can look up the root between the rename and the
        // write while nothing is at `parent`.
        // </llm-prose>
        let missing = "No such file or directory";
        let reasons: &[&str] =
            if is_replaced { &["Not a directory", missing] } else { &[missing] };
        let actual = message["reason"].as_str().expect("there is a reason");
        assert!(reasons.iter().any(|reason| actual.contains(reason)), "{actual}");
        assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
    }
}

#[test]
fn a_watch_ends_if_a_directory_above_it_becomes_a_symlink() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let dir = temp_root();
    for (parent, file) in [("old", "f1"), ("new", "f2")] {
        let root = dir.join(parent).join("root");
        fs::create_dir_all(&root).expect("directories created");
        fs::write(root.join(file), "").expect("file written");
    }
    let root = dir.join("old/root");
    watch(&mut client, &root);
    subscribe(&mut client, &root);
    fs::rename(dir.join("old"), dir.join("elsewhere")).expect("directory renamed");
    symlink(dir.join("new"), dir.join("old")).expect("symlink created");

    // <llm-prose>
    // The daemon can look up the root before `symlink` runs and find it missing.
    // </llm-prose>
    let message = receive_cancellation(&mut client);
    let new_root = dir.join("new/root");
    let reason = message["reason"].as_str().expect("there is a reason");
    let moved = format!("{} is now {}", root.display(), new_root.display());
    assert!(
        reason.contains(&moved) || reason.contains("No such file or directory"),
        "{reason}"
    );
    let answer = client.send(&json!(["watch", root]));
    assert_eq!(answer["watch"], json!(new_root), "{answer}");
    let answer = client.query(&new_root, &json!({"fields": ["name"]}));
    assert_eq!(names(&answer), set(&["f2"]));
}

#[test]
fn watch_project_never_picks_a_watch_that_ignores_the_directory() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"ignore_dirs": ["skip"]}));
    let project = root.join("skip/project");
    fs::create_dir_all(&project).expect("directories created");
    let answer = client.send(&json!(["watch-project", project]));
    assert_eq!(answer["watch"], json!(project), "{answer}");
    assert_eq!(answer.get("relative_path"), None, "{answer}");
    fs::write(project.join("a"), "").expect("file written");
    let answer = client.query(&project, &json!({"fields": ["name"]}));
    assert_eq!(names(&answer), set(&["a"]));
}

#[test]
fn a_query_fails_once_the_root_is_gone() {
    let (_daemon, mut client, root) = start_watching();
    let TempPath { path: root, dir } = root;
    dir.close().expect("directory deleted");
    let answer = client.send(&json!(["query", root, {}]));
    let error = answer["error"].as_str().expect("there is an error");
    assert!(error.contains("No such file or directory"), "{error}");
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
}

#[test]
fn a_root_that_cant_be_listed_isnt_empty() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    let clock = client.query(&root, &json!({}))["clock"].clone();
    let mut subscriber = daemon.connect();
    subscribe(&mut subscriber, &root);
    set_mode(&root, 0o300);
    let answer = client.send(&json!(["query", root, {"since": clock}]));
    let message = receive_cancellation(&mut subscriber);
    // <llm-prose>
    // Cleanup can't delete `root` without read permission, so we restore `0o700` before
    // the assertions in case one fails.
    // </llm-prose>
    set_mode(&root, 0o700);
    let reason = format!(
        "opendir({}) -> Permission denied (os error 13). Root is inaccessible",
        root.display()
    );
    assert_eq!(message["reason"], json!(reason), "{message}");
    // <llm-prose>
    // The daemon can notice the mode change and end the watch before the query arrives,
    // making `not_watched` an acceptable error too.
    // </llm-prose>
    let not_watched = format!("directory {} is not watched", root.display());
    let error = answer["error"].as_str().expect("the query fails");
    assert!(error.ends_with(&reason) || error.ends_with(&not_watched), "{error}");
}

const LOST_TRIGGERS: &str = "This also removes its triggers: `t`. Watching this path again \
                             won't restore them";

fn log_of(daemon: Daemon) -> String {
    let dir = daemon.stop();
    fs::read_to_string(state_dir(dir.path()).join("log")).expect("log read")
}

fn watch_with_trigger(client: &mut Client, root: &Path) {
    watch(client, root);
    set_trigger(client, root, &json!({"name": "t", "command": ["true"]}), "created");
}

#[test]
fn the_log_names_the_triggers_that_a_lost_root_had() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    watch_with_trigger(&mut client, &root);
    fs::remove_dir(&*root).expect("directory deleted");
    let answer = client.send(&json!(["query", *root, {}]));
    assert!(answer["error"].is_string(), "{answer}");
    let log = log_of(daemon);
    let expected = format!(
        "{}: the watch ends: opendir({0}) -> No such file or directory (os error 2). Root is \
         inaccessible. {LOST_TRIGGERS}",
        root.display()
    );
    assert_eq!(log.matches(&expected).count(), 1, "{log}");
}

#[test]
fn the_log_names_the_triggers_that_an_unreadable_root_had() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    watch_with_trigger(&mut client, &root);
    set_mode(&root, 0o300);
    let answer = client.send(&json!(["query", *root, {}]));
    set_mode(&root, 0o700);
    assert!(answer["error"].is_string(), "{answer}");
    let log = log_of(daemon);
    assert_eq!(log.matches(LOST_TRIGGERS).count(), 1, "{log}");
}

#[test]
fn deleting_a_watch_or_stopping_the_daemon_doesnt_warn_about_triggers() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let [deleted, kept] = [temp_root(), temp_root()];
    for root in [&deleted, &kept] {
        watch_with_trigger(&mut client, root);
    }
    let answer = client.send(&json!(["watch-del", *deleted]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    let log = log_of(daemon);
    assert!(!log.contains("removes its triggers"), "{log}");
}

// <llm-prose>
// `RENAME_EXCHANGE` swaps the directories atomically, so the daemon never sees the root
// missing.
// </llm-prose>
#[cfg(target_os = "linux")]
#[test]
fn a_replaced_root_keeps_its_triggers() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let dir = temp_root();
    let [root, other] = ["root", "other"].map(|name| dir.join(name));
    for path in [&root, &other] {
        fs::create_dir(path).expect("directory created");
    }
    watch_with_trigger(&mut client, &root);
    renameat_with(CWD, &root, CWD, &other, RenameFlags::EXCHANGE)
        .expect("directories exchanged");
    client.query(&root, &json!({}));
    let triggers = client.send(&json!(["trigger-list", root]));
    assert_eq!(triggers["triggers"][0]["name"], json!("t"), "{triggers}");
    let log = log_of(daemon);
    assert!(!log.contains("removes its triggers"), "{log}");
}

fn cpu_time(daemon: &Daemon) -> Option<Duration> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let mut total = Duration::ZERO;
    let tasks = format!("/proc/{}/task", daemon.child.id());
    for task in fs::read_dir(tasks).expect("the daemon is running") {
        let path = task.expect("the directory can be read").path().join("schedstat");
        // <llm-prose>
        // A thread can exit after `read_dir`, leaving its `schedstat` file gone.
        // </llm-prose>
        let Ok(stats) = fs::read_to_string(path) else { continue };
        let nanos = stats.split(' ').next().expect("there are three numbers");
        total += Duration::from_nanos(nanos.parse().expect("it is a number"));
    }
    Some(total)
}

#[test]
fn running_out_of_files_doesnt_end_a_watch() {
    let dir = TempDir::new().expect("directory created");
    let mut limited = Command::new("sh");
    limited.args(["-c", "ulimit -n 64; exec \"$@\"", "sh"]);
    let command = run_with(limited, &command(dir.path()));
    let daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    fs::write(root.join("file"), "").expect("file written");

    let mut subscriber = daemon.connect();
    let first = subscriber.subscribe(&root, "s", &json!({"fields": ["name"]}));
    assert_eq!(names(&first), set(&["file"]));

    // <llm-prose>
    // Each connection uses one of the daemon's 64 file descriptors, but `connect` can
    // return before the daemon accepts it, so we retry queries until one fails.
    // </llm-prose>
    let others: Vec<Client> = (0..100).map(|_| daemon.connect()).collect();
    let request = json!(["query", root, {"fields": ["name"]}]);
    let mut answers = iter::repeat_with(|| client.send(&request)).take(1_000_000);
    let failed = answers.find(|answer| answer.get("error").is_some());
    let failed = failed.expect("the daemon runs out of descriptors");
    let error = failed["error"].as_str().expect("the error is a string");
    assert!(error.contains("Too many open files"), "{error}");

    fs::write(root.join("file"), "changed").expect("file written");
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([root]));
    // <llm-prose>
    // `sync_timeout: 0` keeps the query from opening the root itself while we wait for a
    // failing background sync to add a warning.
    // </llm-prose>
    let stale = json!(["query", root, {"fields": ["name"], "sync_timeout": 0}]);
    let mut answers = iter::repeat_with(|| client.send(&stale)).take(1_000_000);
    let unlisted = format!(
        "opendir({}) -> Too many open files (os error 24). Root is inaccessible",
        root.display()
    );
    let says_why = |answer: &Value| match answer["error"].as_str() {
        Some(error) => {
            assert!(error.ends_with(&unlisted), "{error}");
            true
        }
        None => {
            let warning = answer["warning"].as_str().unwrap_or_default();
            warning.contains("Changes to this root can't be read")
        }
    };
    answers.find(says_why).expect("an answer says that the root can't be read");
    // <llm-prose>
    // Failed syncs retry every second, so this sleep spans a retry. Retries must not use
    // much CPU or fill the log (checked below).
    // </llm-prose>
    let started = Instant::now();
    let before = cpu_time(&daemon);
    thread::sleep(Duration::from_millis(1500));
    if let (Some(before), Some(after)) = (before, cpu_time(&daemon)) {
        let used = after.saturating_sub(before);
        assert!(used < started.elapsed() / 3, "{used:?}");
    }
    drop(others);
    let mut answers = iter::repeat_with(|| client.send(&request)).take(1_000_000);
    let recovered = answers.find(|answer| answer.get("error").is_none());
    let recovered = recovered.expect("the root is still watched");
    assert_eq!(names(&recovered), set(&["file"]));
    fs::write(root.join("later"), "").expect("file written");
    subscriber.wait_for_file("later");

    // <llm-prose>
    // The daemon logs that it can accept connections again only after accepting one, so
    // we connect once more before checking the log.
    // </llm-prose>
    daemon.connect().send(&json!(["get-pid"]));

    let dir = daemon.stop();
    let log = fs::read_to_string(state_dir(dir.path()).join("log")).expect("log read");
    for (start, end) in [
        ("can't accept connections", "connections can be accepted again"),
        ("changes can't be read", "changes can be read again"),
    ] {
        let starts = log.matches(start).count();
        assert!(starts > 0, "{log}");
        assert_eq!(starts, log.matches(end).count(), "{start}: {log}");
    }
}
