// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Write},
    os::windows::io::AsRawHandle,
};
use tempfile::TempDir;

fn run_tool(daemon: &Daemon, args: &[&str]) -> Value {
    let output = output(daemon.tool().arg("--no-pretty").args(args));
    serde_json::from_slice(&output.stdout).expect("the answer is JSON")
}

#[test]
fn a_daemon_answers_and_stops() {
    let daemon = Daemon::start();
    let answer = run_tool(&daemon, &["get-sockname"]);
    let pipe = socket(daemon.dir.path());
    assert_eq!(answer["sockname"], json!(pipe));
    assert_eq!(answer["named_pipe"], json!(pipe));
    daemon.stop();
}

#[test]
fn stop_waits_for_a_daemon_with_its_own_state_file() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    // <llm-prose>
    // A daemon running as administrator accepts a state file only in this directory.
    // </llm-prose>
    let state_file = dir.path().join("state").join("mine");
    command.arg(format!("--statefile={}", state_file.display()));
    let mut daemon = Daemon::start_with(dir, command);
    output(watchy(daemon.dir.path()).arg("stop"));
    let status = daemon.child.try_wait().expect("the daemon is a child");
    assert!(status.is_some_and(|status| status.success()), "it has ended: {status:?}");
}

#[test]
fn a_second_daemon_with_the_same_files_exits() {
    let daemon = Daemon::start();
    let second = command(daemon.dir.path()).arg("--foreground").output();
    let second = second.expect("the second daemon runs");
    assert!(!second.status.success(), "{second:?}");
    let message = String::from_utf8_lossy(&second.stderr);
    let expected = format!("another daemon (process {}) is using it", daemon.child.id());
    assert!(message.contains(&expected), "{message}");
}

// <llm-prose>
// With 30,000 files open, the pipes `output` creates get high handle numbers, which the
// tool inherits. If the daemon inherited them too, `output` would wait until the daemon
// exits.
// </llm-prose>
#[test]
fn the_daemon_doesnt_inherit_a_pipe_with_a_high_number() {
    let open = |_| fs::File::open("NUL").expect("NUL can be opened");
    let files: Vec<_> = (0..30_000).map(open).collect();
    let (pipe, _writer) = io::pipe().expect("pipe created");
    assert!(pipe.as_raw_handle().addr() > 100_000, "{pipe:?}");
    let dir = ToolDir::new();
    daemon_pid(dir.path());
    drop(files);
}

#[test]
fn a_daemon_that_cant_start_is_reported() {
    let dir = ToolDir::new();
    let log = r"Z:\no such directory\log";
    let output = command(dir.path()).args(["--logfile", log, "version"]).output();
    let output = output.expect("the tool runs");
    assert!(!output.status.success(), "{output:?}");
    let message = String::from_utf8(output.stderr).expect("the output is UTF-8");
    assert_eq!(message.matches(log).count(), 1, "{message}");
}

// <llm-prose>
// Because the answer includes the unknown command, it doesn't fit in the pipe. The daemon
// gives the client some seconds to read it and then must exit anyway.
// </llm-prose>
#[test]
fn a_client_that_never_reads_doesnt_keep_the_daemon_alive() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let request = json!(["x".repeat(1_000_000)]).to_string() + "\n";
    client.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
    client.stream.fill_buf().expect("the answer begins");
    daemon.stop();
    drop(client);
}
