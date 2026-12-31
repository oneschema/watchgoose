// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::{
    io::Errno,
    process::{Pid, Resource, Rlimit, Signal, geteuid, getrlimit, kill_process, prlimit},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    process::Command,
    thread,
    time::Duration,
};
use tempfile::TempDir;

// <llm-prose>
/// Tokio stops idle pool threads after 10 seconds, so waiting 11 seconds leaves only
/// threads the daemon keeps on purpose.
// </llm-prose>
const LONGER_THAN_TOKIO_KEEPS_THREADS: Duration = Duration::from_secs(11);

const CLIENTS: usize = 20;

fn limits_dont_apply() -> bool {
    let is_root = geteuid().is_root();
    if is_root {
        println!("skipped: Linux doesn't limit the number of root's threads");
    }
    is_root
}

fn set_thread_limit(daemon: &Daemon, limit: Rlimit) {
    let pid = Pid::from_child(&daemon.child);
    prlimit(Some(pid), Resource::Nproc, limit).expect("the daemon's limit can change");
}

#[test]
fn a_daemon_goes_on_while_no_thread_can_be_started() {
    if limits_dont_apply() {
        return;
    }
    let (daemon, mut client, root) = start_watching();
    thread::sleep(LONGER_THAN_TOKIO_KEEPS_THREADS);
    let before = getrlimit(Resource::Nproc);
    set_thread_limit(&daemon, Rlimit { current: Some(1), ..before });

    fs::write(root.join("during"), "").expect("file written");
    let mut subscriber = daemon.connect();
    let query = json!({"fields": ["name"]});
    assert_eq!(names(&subscriber.subscribe(&root, "s", &query)), set(&["during"]));
    fs::write(root.join("later"), "").expect("file written");
    let has = |message: &Value, name: &str| names(message).contains(&name.into());
    subscriber.receive_until(|message| has(message, "later"));
    assert_eq!(names(&client.query(&root, &query)), set(&["during", "later"]));

    let mut clients: Vec<Client> = (0..CLIENTS).map(|_| daemon.connect()).collect();
    let other_root = temp_root();
    for client in &mut clients {
        let requests = format!(
            "{}\n{}\n",
            json!(["watch", *other_root]),
            json!(["query", *root, query])
        );
        client.stream.get_mut().write_all(requests.as_bytes()).expect("requests sent");
    }
    for client in &mut clients {
        assert_eq!(client.receive()["watch"], json!(*other_root));
        assert_eq!(names(&client.receive()), set(&["during", "later"]));
    }

    set_thread_limit(&daemon, before);
    fs::write(root.join("after"), "").expect("file written");
    subscriber.receive_until(|message| has(message, "after"));
    assert_eq!(names(&client.query(&root, &query)), set(&["after", "during", "later"]));
}

fn start_with_small_pool() -> (Daemon, Client, TempPath) {
    let started = start_watching();
    let limits = getrlimit(Resource::Nproc);
    set_thread_limit(&started.0, Rlimit { current: Some(1), ..limits });
    started
}

fn hang_all_threads(daemon: &Daemon) -> Vec<(Client, TempPath)> {
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let watch_stuck_root = || {
        let root = temp_root();
        make_stuck(&root);
        let mut client = daemon.connect();
        let request = format!("{}\n", json!(["watch", *root]));
        client.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
        (client, root)
    };
    let waiting = (0..CLIENTS).map(|_| watch_stuck_root()).collect();
    let query = json!(["query", *root, {"fields": ["name"], "sync_timeout": 100}]);
    wait_until(RECEIVE_TIMEOUT, "all threads hang", || {
        client.send(&query).get("error").is_some()
    });
    waiting
}

#[test]
fn a_daemon_whose_threads_all_hang_answers_and_ends() {
    if limits_dont_apply() {
        return;
    }
    let (mut daemon, mut client, root) = start_with_small_pool();
    let _waiting = hang_all_threads(&daemon);
    let query = json!(["query", *root, {"fields": ["name"], "sync_timeout": 100}]);
    let error = client.send(&query)["error"].to_string();
    assert!(error.contains("timed out"), "{error}");
    client.send(&json!(["version"]));
    let listed = client.send(&json!(["watch-list"]));
    let listed =
        listed["roots"].as_array().expect("roots is a list").contains(&json!(*root));
    assert!(listed, "the root is still watched");

    let pid = Pid::from_child(&daemon.child);
    for signal in [Signal::TERM, Signal::HUP] {
        kill_process(pid, signal).expect("signal sent");
    }
    let status = daemon.child.wait().expect("the daemon ends");
    assert!(status.success(), "{status}");
}

#[test]
fn a_second_signal_ends_a_daemon_that_is_slow_to_stop() {
    if limits_dont_apply() {
        return;
    }
    let (mut daemon, _client, _root) = start_with_small_pool();
    let _waiting = hang_all_threads(&daemon);
    let pid = Pid::from_child(&daemon.child);
    kill_process(pid, Signal::TERM).expect("signal sent");
    let socket = socket(daemon.dir.path());
    wait_until(RECEIVE_TIMEOUT, "the daemon starts to stop", || !socket.exists());
    kill_process(pid, Signal::TERM).expect("signal sent");
    let status = daemon.child.wait().expect("the daemon ends");
    assert_eq!(status.code(), Some(1), "{status}");
    let log = fs::read_to_string(state_dir(daemon.dir.path()).join("log"));
    let log = log.expect("the log is there");
    assert!(log.contains("was told to stop again, so it exits immediately"), "{log}");
    drop(daemon.kill());
}

#[test]
fn a_daemon_without_threads_says_why_it_cant_start() {
    if limits_dont_apply() {
        return;
    }
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.arg("--foreground");
    let mut limited = Command::new("prlimit");
    limited.args(["--nproc=1:", "--"]);
    let output = run_with(limited, &command).output().expect("the daemon starts");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let reason = io::Error::from_raw_os_error(Errno::AGAIN.raw_os_error());
    let expected =
        format!("can't start the daemon's threads: {reason}. You or your container");
    assert!(stderr.contains(&expected), "{stderr}");
}
