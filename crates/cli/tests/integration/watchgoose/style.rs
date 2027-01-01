// SPDX-License-Identifier: MPL-2.0

use crate::{
    doctor::doctor_for_terminal,
    harness::{
        terminal::{open_terminal, read_terminal, terminal_tool, words},
        *,
    },
};
use rustix::termios::{Winsize, tcsetwinsize};
use serde_json::json;
use std::{
    collections::HashMap,
    fs,
    io::{BufReader, Write},
    os::unix::net::UnixListener,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
};

// <llm-prose>
/// A proxy socket that forwards requests to the daemon and caches their answers.
///
/// Repeated requests get the same answer so two runs of a command print the same uptime,
/// for example.
// </llm-prose>
struct Recorder {
    socket: PathBuf,
}

impl Recorder {
    fn start(daemon: &Daemon) -> Self {
        let socket = daemon.dir.path().join("recorder");
        let listener = UnixListener::bind(&socket).expect("socket created");
        let mut client = daemon.connect();
        thread::spawn(move || {
            let mut answers = HashMap::new();
            for stream in listener.incoming() {
                let stream = stream.expect("the tool connects");
                let mut requests = BufReader::new(&stream);
                while let Some(request) = read_message(&mut requests) {
                    let answer = answers.entry(request).or_insert_with_key(|request| {
                        client.stream.get_mut().write_all(request).expect("request sent");
                        read_message(&mut client.stream).expect("the daemon answers")
                    });
                    (&stream).write_all(answer).expect("answer sent");
                }
            }
        });
        Self { socket }
    }
}

fn run_in_terminals(command: &mut Command) -> Outcome {
    let [(stdout, tool_stdout), (stderr, tool_stderr)] = [(); 2].map(|()| {
        let (terminal, tool) = open_terminal();
        let size = Winsize { ws_row: 24, ws_col: 60, ws_xpixel: 0, ws_ypixel: 0 };
        tcsetwinsize(&terminal, size).expect("size set");
        (terminal, tool)
    });
    let child = command.stdout(tool_stdout).stderr(tool_stderr).spawn();
    let mut child = child.expect("command started");
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let stderr = thread::spawn(move || read_terminal(stderr));
    let stdout = read_terminal(stdout);
    let stderr = stderr.join().expect("the terminal can be read");
    Outcome { code: child.wait().expect("command ran").code(), stdout, stderr }
}

fn assert_same_everywhere<F: FnMut() -> Command>(mut command: F) {
    let shown = run_in_terminals(&mut command());
    let piped = Outcome::of(&mut command());
    let name = format!("{:?}", command().get_args());
    assert_eq!(shown.code, piped.code, "{name}: {} {}", shown.stderr, piped.stderr);
    for (shown, piped) in [(shown.stdout, &piped.stdout), (shown.stderr, &piped.stderr)] {
        assert!(!piped.contains('\u{1b}'), "{name}: {piped}");
        assert_eq!(words(&shown), words(piped), "{name}");
    }
    assert_ne!((&piped.stdout, &piped.stderr), (&String::new(), &String::new()));
}

#[test]
fn a_terminal_changes_only_the_style() {
    let (daemon, mut client, root) = start_watching_files(&["src/a", "b"]);
    client.query(&root, &json!({}));
    let recorder = Recorder::start(&daemon);
    let stopped = ToolDir::new();
    let commands: [&[&str]; 19] = [
        &[],
        &["watch"],
        &["watch", "src"],
        &["watch", "missing"],
        &["unwatch", "src"],
        &["unwatch"],
        &["list"],
        &["start"],
        &["socket"],
        &["daemon-status"],
        &["root-status"],
        &["root-status", "/"],
        &["path-status", "src/a"],
        &["path-status", "missing"],
        &["--help"],
        &["help", "root-status"],
        &["--version"],
        &["version"],
        &["statsu"],
    ];
    let run_after_stop = |args: &[&str]| {
        output(watchgoose(stopped.path()).arg("stop"));
        let _ = fs::remove_file(state_dir(stopped.path()).join("state"));
        let mut command = terminal_tool(stopped.path());
        command.current_dir(&*root).args(args);
        command
    };
    for format in ["--color=auto", "--json"] {
        for args in commands {
            assert_same_everywhere(|| {
                let mut command = terminal_tool(daemon.dir.path());
                command.arg(format!("--socket={}", recorder.socket.display()));
                command.current_dir(&*root).arg(format).args(args);
                command
            });
            assert_same_everywhere(|| run_after_stop(&[&[format][..], args].concat()));
        }
        assert_same_everywhere(|| run_after_stop(&[format, "stop"]));
        assert_same_everywhere(|| {
            output(watchgoose(stopped.path()).arg("start"));
            let mut command = terminal_tool(stopped.path());
            command.args([format, "stop"]);
            command
        });
    }
    let system = temp_root();
    let never_used = ToolDir::new();
    for format in ["--color=auto", "--json"] {
        assert_same_everywhere(|| {
            let mut command = terminal_tool(never_used.path());
            doctor_for_terminal(command.arg(format), &system);
            command
        });
    }
}
