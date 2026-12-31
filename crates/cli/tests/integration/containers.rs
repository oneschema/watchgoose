// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    os::unix::{fs::MetadataExt, net::UnixListener},
    process::Output,
    thread::{self, JoinHandle},
};
use tempfile::TempDir;

struct FakeDaemon {
    dir: TempDir,
    requests: JoinHandle<Vec<String>>,
}

impl FakeDaemon {
    fn start(vantage: Value) -> Self {
        let dir = TempDir::new().expect("directory created");
        create_state_dir(dir.path());
        let listener = UnixListener::bind(socket(dir.path())).expect("socket created");
        let requests = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("the tool connects");
            let reader = BufReader::new(stream.try_clone().expect("descriptor cloned"));
            let mut commands = Vec::new();
            for line in reader.lines() {
                let line = line.expect("the tool sends JSON");
                let request: Value = serde_json::from_str(&line).expect("it is JSON");
                let command = request[0].as_str().expect("there is a command");
                let mut answer = json!({"version": "1", "command": command});
                if command == "get-sockname" {
                    let answer = answer.as_object_mut().expect("it is an object");
                    answer.extend(vantage.as_object().expect("it is an object").clone());
                }
                commands.push(command.to_owned());
                writeln!(stream, "{answer}").expect("the tool reads the answer");
            }
            commands
        });
        Self { dir, requests }
    }

    fn run(self, args: &[&str]) -> (Output, Vec<String>) {
        self.run_with_input(args, &Value::Null)
    }

    fn run_with_input(self, args: &[&str], input: &Value) -> (Output, Vec<String>) {
        let file = self.dir.path().join("input");
        fs::write(&file, input.to_string()).expect("input written");
        let mut tool = command(self.dir.path());
        tool.args(["--no-spawn", "--no-local"]).args(args);
        tool.stdin(File::open(file).expect("the file is there"));
        let output = tool.output().expect("the tool runs");
        (output, self.requests.join().expect("no panic"))
    }
}

fn elsewhere() -> Value {
    json!({"watchy_root": "1:2", "watchy_container": "podman-other"})
}

fn text(output: &[u8]) -> String {
    String::from_utf8(output.to_vec()).expect("the output is UTF-8")
}

#[test]
fn a_daemon_that_sees_other_files_is_refused() {
    let (output, commands) = FakeDaemon::start(elsewhere()).run(&["watch-list"]);
    assert!(!output.status.success());
    assert_eq!(text(&output.stdout), "");
    assert_eq!(commands, ["get-sockname"], "the command itself isn't sent");
    let root = fs::metadata("/").expect("there is a root directory");
    let stderr = text(&output.stderr);
    for expected in [
        "1:2 in the container podman-other",
        &format!("{}:{} ", root.dev(), root.ino()),
        "watchy stop",
        "--unix-listener-path",
    ] {
        assert!(stderr.contains(expected), "{expected}: {stderr}");
    }
}

#[test]
fn a_daemon_that_sees_other_files_can_be_stopped() {
    let (output, commands) = FakeDaemon::start(elsewhere()).run(&["shutdown-server"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(commands, ["shutdown-server"]);
}

#[test]
fn the_user_can_pick_a_daemon_that_sees_other_files() {
    let daemon = FakeDaemon::start(elsewhere());
    let path = format!("--unix-listener-path={}", socket(daemon.dir.path()).display());
    let (output, commands) = daemon.run(&[&path, "watch-list"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(commands, ["watch-list"]);
}

#[test]
fn a_daemon_that_isnt_watchy_still_works_but_the_tool_warns() {
    let (output, commands) = FakeDaemon::start(json!({})).run(&["watch-list"]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(commands, ["get-sockname", "watch-list"]);
    let stderr = text(&output.stderr);
    assert!(stderr.contains("doesn't say which file system it sees"), "{stderr}");
    assert!(!stderr.contains("watchy stop"), "{stderr}");
}

// <llm-prose>
// Like Watchman, `FakeDaemon` would accept `shutdown-server` even with unknown options.
// </llm-prose>
#[test]
fn another_program_isnt_asked_to_stop_only_if_it_can_save() {
    let request = json!(["shutdown-server", {"only_if_saved": true}]);
    let daemon = FakeDaemon::start(json!({}));
    let socket = socket(daemon.dir.path());
    let (output, commands) = daemon.run_with_input(&["-j"], &request);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(commands, ["watchy-hello"]);
    let answer: Value = serde_json::from_slice(&output.stdout).expect("it is JSON");
    let error = answer["error"].as_str().expect("there is an error");
    let expected = format!("listens on {} wasn't stopped", socket.display());
    assert!(error.contains(&expected), "{error}");

    let request = json!(["shutdown-server", {"only_if_saved": false}]);
    let (output, commands) =
        FakeDaemon::start(json!({})).run_with_input(&["-j"], &request);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(commands, ["shutdown-server"]);
}

#[test]
fn a_daemon_that_sees_the_same_files_is_used_without_a_word() {
    let daemon = Daemon::start();
    let output = output(daemon.tool().arg("get-sockname"));
    assert_eq!(text(&output.stderr), "");
    let answer: Value = serde_json::from_slice(&output.stdout).expect("it is JSON");
    let root = fs::metadata("/").expect("there is a root directory");
    let expected = format!("{}:{}", root.dev(), root.ino());
    assert_eq!(answer["watchy_root"], json!(expected), "{answer}");
    assert_eq!(answer["sockname"], json!(socket(daemon.dir.path())), "{answer}");
}
