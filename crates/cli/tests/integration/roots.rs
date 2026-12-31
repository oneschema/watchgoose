// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::process::geteuid;
use serde_json::{Value, json};
use std::{
    fs, iter,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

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
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let clock = client.query(&root, &json!({}))["clock"].clone();
    set_mode(&root, 0o300);
    let answer = client.send(&json!(["query", root, {"since": clock}]));
    // <llm-prose>
    // Cleanup can't delete `root` without read permission, so we restore `0o700` before
    // the assertions in case one fails.
    // </llm-prose>
    set_mode(&root, 0o700);
    let reason = format!(
        "opendir({}) -> Permission denied (os error 13). Root is inaccessible",
        root.display()
    );
    // <llm-prose>
    // The daemon can notice the mode change and end the watch before the query arrives,
    // making `not_watched` an acceptable error too.
    // </llm-prose>
    let not_watched = format!("directory {} is not watched", root.display());
    let error = answer["error"].as_str().expect("the query fails");
    assert!(error.ends_with(&reason) || error.ends_with(&not_watched), "{error}");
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
