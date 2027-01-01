// SPDX-License-Identifier: MPL-2.0

use super::{parse, text};
use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufReader, Write},
    os::unix::net::UnixListener,
    path::Path,
    process::{Child, Stdio},
    thread,
    time::Duration,
};

const STOPPED_PROCESS: &str = "4242";

fn answer_stop(listener: &UnixListener) {
    let (mut stream, _) = listener.accept().expect("the tool connects");
    let mut requests = BufReader::new(stream.try_clone().expect("descriptor cloned"));
    for expected in ["[\"get-pid\"]\n", "[\"shutdown-server\"]\n"] {
        let request = read_message(&mut requests).expect("there is a request");
        assert_eq!(text(&request), expected);
        writeln!(stream, "{{\"pid\": {STOPPED_PROCESS}}}").expect("answer sent");
    }
}

fn daemon_that_goes_on(dir: &Path) -> (File, Child) {
    create_state_dir(dir);
    let lock_path = socket(dir).with_added_extension("lock");
    fs::write(&lock_path, STOPPED_PROCESS).expect("file written");
    let lock = File::open(&lock_path).expect("file opened");
    lock.lock().expect("nobody has the lock");
    let listener = UnixListener::bind(socket(dir)).expect("socket created");
    let stop = watchgoose(dir)
        .args(["--json", "stop"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("command started");
    answer_stop(&listener);
    (lock, stop)
}

#[test]
fn stop_waits_until_the_daemon_has_ended() {
    let dir = ToolDir::new();
    let (lock, mut stop) = daemon_that_goes_on(dir.path());
    // <llm-prose>
    // This sleep gives `watchgoose stop` a chance to exit early. It can't fail on a slow
    // machine because the tool can't exit while we hold `lock`.
    // </llm-prose>
    thread::sleep(Duration::from_millis(100));
    assert_eq!(stop.try_wait().expect("the tool is a child"), None);
    lock.unlock().expect("the lock is held");
    let output = stop.wait_with_output().expect("the tool ends");
    assert_eq!(parse::<Value>(text(&output.stdout)), json!({"was_running": true}));
}

#[test]
fn stop_doesnt_wait_for_the_next_daemon() {
    let dir = ToolDir::new();
    let (lock, stop) = daemon_that_goes_on(dir.path());
    fs::write(socket(dir.path()).with_added_extension("lock"), "4243")
        .expect("file written");
    let output = stop.wait_with_output().expect("the tool ends");
    assert_eq!(parse::<Value>(text(&output.stdout)), json!({"was_running": true}));
    drop(lock);
}

fn stop_without_socket(dir: &Path) -> (File, Child) {
    create_state_dir(dir);
    let lock =
        File::create(socket(dir).with_added_extension("lock")).expect("file created");
    lock.lock().expect("nobody has the lock");
    let mut stop = watchgoose(dir);
    stop.args(["--json", "stop"]).stdout(Stdio::piped()).stderr(Stdio::piped());
    (lock, stop.spawn().expect("command started"))
}

#[test]
fn stop_waits_for_a_daemon_that_is_ending_already() {
    let dir = ToolDir::new();
    let (lock, mut stop) = stop_without_socket(dir.path());
    // <llm-prose>
    // As in `stop_waits_until_the_daemon_has_ended`, a slow machine can't make this fail.
    // </llm-prose>
    thread::sleep(Duration::from_millis(100));
    assert_eq!(stop.try_wait().expect("the tool is a child"), None);
    lock.unlock().expect("the lock is held");
    let output = stop.wait_with_output().expect("the tool ends");
    assert_eq!(parse::<Value>(text(&output.stdout)), json!({"was_running": true}));
}

#[test]
fn stop_waits_for_a_daemon_that_is_starting_and_stops_it() {
    let dir = ToolDir::new();
    let (lock, stop) = stop_without_socket(dir.path());
    let listener = UnixListener::bind(socket(dir.path())).expect("socket created");
    answer_stop(&listener);
    lock.unlock().expect("the lock is held");
    let output = stop.wait_with_output().expect("the tool ends");
    assert_eq!(parse::<Value>(text(&output.stdout)), json!({"was_running": true}));
}
