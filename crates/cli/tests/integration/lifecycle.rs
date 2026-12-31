// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    process::{Pid, Signal, getpgid, getpgrp, kill_process},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

// <llm-prose>
// When a test takes too long, nextest signals its process group without running `drop`.
// </llm-prose>
#[test]
fn a_test_that_is_ended_takes_its_daemon_along() {
    let daemon = Daemon::start();
    let group = getpgid(Some(Pid::from_child(&daemon.child))).expect("the daemon runs");
    assert_eq!(group, getpgrp());
}

#[test]
fn a_daemon_that_cant_start_is_reported_at_once() {
    for log_level in ["--log-level=0", "--log-level=1"] {
        let dir = ToolDir::new();
        let started = Instant::now();
        let output = command(dir.path())
            .args([log_level, "--logfile=/nonexistent/log", "version"])
            .output()
            .expect("command ran");
        // <llm-prose>
        // `watchy` retries for 20 seconds after a transient startup failure, and a log
        // file that can't be opened isn't one.
        // </llm-prose>
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!output.status.success(), "{log_level}: {}", output.status);
        let stderr = String::from_utf8(output.stderr).expect("the output is UTF-8");
        let count = stderr.matches("/nonexistent/log").count();
        assert_eq!(count, 1, "{log_level}: {stderr}");
    }
}

#[test]
fn each_stop_signal_ends_the_daemon_cleanly() {
    for signal in [Signal::HUP, Signal::INT, Signal::TERM] {
        let mut daemon = Daemon::start();
        kill_process(Pid::from_child(&daemon.child), signal).expect("signal sent");
        let status = daemon.child.wait().expect("the daemon is a child");
        assert!(status.success(), "{signal:?}: {status}");
        assert!(!socket(daemon.dir.path()).exists(), "{signal:?} removes the socket");
    }
}

#[test]
fn a_client_waits_until_the_last_daemon_has_released_its_lock() {
    let dir = ToolDir::new();
    output(command(dir.path()).arg("version"));
    output(command(dir.path()).arg("shutdown-server"));
    let log = state_dir(dir.path()).join("log");
    let lock = File::open(socket(dir.path()).with_added_extension("lock"));
    let lock = lock.expect("the daemon created this file");
    lock.lock().expect("the lock can be taken");
    thread::scope(|scope| {
        let client = scope.spawn(|| output(command(dir.path()).arg("version")));
        wait_until(RECEIVE_TIMEOUT, "the new daemon finds the lock", || {
            fs::read_to_string(&log).expect("log read").contains("another daemon")
        });
        lock.unlock().expect("the lock can be released");
        client.join().expect("the client gets an answer");
    });
}

#[test]
fn a_daemon_that_was_killed_is_replaced() {
    let dir = ToolDir(Daemon::start().kill());
    assert!(socket(dir.path()).exists(), "a killed daemon leaves its socket behind");
    output(command(dir.path()).arg("version"));
}

#[test]
fn a_blocked_log_doesnt_hold_up_the_daemon() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    // <llm-prose>
    // The daemon buffers 16 MiB for an unread log pipe, so logging 20 MiB forces it to
    // drop lines.
    // </llm-prose>
    command.args(["--logfile=-", "--log-level=2"]).stderr(Stdio::piped());
    let mut daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let text = "x".repeat(1024 * 1024);
    let mut log = |text: &str| {
        let answer = client.send(&json!(["log", "error", text]));
        assert_eq!(answer["logged"], json!(true), "{answer}");
    };
    for _ in 0..20 {
        log(&text);
    }
    // <llm-prose>
    // The daemon emits the missing-lines count right before the next line that fits.
    // </llm-prose>
    log("a short line");
    let mut stderr =
        BufReader::new(daemon.child.stderr.take().expect("stderr is a pipe"));
    let mut line = String::new();
    for expected in
        [" log lines are missing here, because stderr wasn't read\n", "] a short line\n"]
    {
        while !line.ends_with(expected) {
            line.clear();
            assert_ne!(stderr.read_line(&mut line).expect("the log can be read"), 0);
        }
    }
    drop(stderr);
    daemon.stop();
}

#[test]
fn a_log_that_is_full_from_the_start_doesnt_hold_up_the_daemon() {
    let dir = TempDir::new().expect("directory created");
    let (reader, mut writer) = io::pipe().expect("pipe created");
    let flags = fcntl_getfl(&writer).expect("the pipe is open");
    fcntl_setfl(&writer, flags | OFlags::NONBLOCK).expect("flags set");
    while writer.write(b"x").is_ok() {}
    fcntl_setfl(&writer, flags).expect("flags set");
    let mut command = command(dir.path());
    command.arg("--logfile=-").stderr(writer);
    let daemon = Daemon::start_with(dir, command);
    drop(reader);
    daemon.stop();
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LoggedLine {
    level: String,
    text: String,
}

#[test]
fn a_clients_log_level_applies_once_it_has_the_answer() {
    let daemon = Daemon::start();
    let mut reader = daemon.connect();
    let mut writer = daemon.connect();
    let mut received = Vec::new();
    let mut set_level = |level: &str| {
        let mut message = reader.send(&json!(["log-level", level]));
        while message.get("log_level").is_none() {
            received.push(message);
            message = reader.receive();
        }
    };
    let mut log = |level: &str, text: &str| {
        let answer = writer.send(&json!(["log", level, text]));
        assert_eq!(answer["logged"], json!(true), "{answer}");
    };
    log("error", "before");
    set_level("debug");
    log("debug", "first");
    log("error", "second");
    set_level("error");
    log("debug", "third");
    log("error", "fourth");
    set_level("off");
    log("error", "fifth");
    // <llm-prose>
    // A second `off` drains any log messages sent after the first one.
    // </llm-prose>
    set_level("off");

    let lines = received.iter().filter_map(|message| {
        assert_eq!(message["unilateral"], json!(true), "{message}");
        let line = message["log"].as_str().expect("it is a log line");
        let (_, text) = line.split_once("[client=")?;
        let (_, text) = text.split_once("] ").expect("the process ID is in brackets");
        let level = message["level"].as_str().expect("it is a string").to_owned();
        Some(LoggedLine { level, text: text.to_owned() })
    });
    // <llm-prose>
    // An earlier connection's `accepted client` log (such as from `Daemon::start`) can
    // still arrive here.
    // </llm-prose>
    let is_logged_by_test = |line: &LoggedLine| {
        !line.text.starts_with("dispatch_command") && line.text != "accepted client\n"
    };
    let lines: Vec<_> = lines.filter(is_logged_by_test).collect();
    let expected = [("debug", "first\n"), ("error", "second\n"), ("error", "fourth\n")];
    let expected = expected.map(|(level, text)| LoggedLine {
        level: level.to_owned(),
        text: text.to_owned(),
    });
    assert_eq!(lines, expected);
}

#[test]
fn the_global_log_level_applies_to_the_log_file() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    for (level, text) in [("debug", "first"), ("error", "second"), ("off", "third")] {
        let answer = client.send(&json!(["global-log-level", level]));
        assert_eq!(answer["log_level"], json!(level), "{answer}");
        client.send(&json!(["log", "debug", format!("debug {text}")]));
        client.send(&json!(["log", "error", format!("error {text}")]));
    }
    // <llm-prose>
    // At `error`, the daemon logs its exit when stopping.
    // </llm-prose>
    client.send(&json!(["global-log-level", "error"]));
    let dir = daemon.stop();
    let log = fs::read_to_string(state_dir(dir.path()).join("log")).expect("log read");
    let texts = ["debug ", "error "].map(|start| {
        let texts =
            log.lines().filter_map(|line| line.split_once("] ")?.1.strip_prefix(start));
        texts.collect::<Vec<_>>()
    });
    assert_eq!(texts, [vec!["first"], vec!["first", "second"]]);
    assert!(log.ends_with("[listener] Exiting from service\n"), "{log}");
}

#[test]
fn an_explicit_encoding_applies_to_the_version_too() {
    let dir = TempDir::new().expect("directory created");
    let args = ["--no-spawn", "--pretty", "--output-encoding=json", "version"];
    let answer = output(command(dir.path()).args(args)).stdout;
    let answer: Value = serde_json::from_slice(&answer).expect("answer is JSON");
    assert!(answer["version"].is_string(), "{answer}");

    let answer = output(command(dir.path()).args(["--no-spawn", "--pretty", "version"]));
    let answer = String::from_utf8(answer.stdout).expect("answer is UTF-8");
    assert!(answer.starts_with("version: "), "{answer}");
}

#[test]
fn only_the_user_can_connect() {
    let daemon = Daemon::start();
    let mode = |path: &Path| {
        fs::metadata(path).expect("path exists").permissions().mode() & 0o777
    };
    assert_eq!(mode(&state_dir(daemon.dir.path())), 0o700);
    assert_eq!(mode(&socket(daemon.dir.path())), 0o600);
}

#[test]
fn garbage_ends_only_its_own_connection() {
    let daemon = Daemon::start();
    let mut healthy = daemon.connect();
    let mut broken = daemon.connect();
    let garbage = b"\x00\x01\x05\xff\xff\xff\x7f";
    broken.stream.get_mut().write_all(garbage).expect("garbage sent");
    let shutdown = broken.stream.get_mut().shutdown(Shutdown::Write);
    shutdown.expect("connection is open");
    let mut line = String::new();
    broken.stream.read_line(&mut line).expect("connection was closed cleanly");
    assert_ne!(line, "");
    line.clear();
    assert_eq!(broken.stream.read_line(&mut line).expect("connection is closed"), 0);
    let answer = healthy.send(&json!(["version"]));
    assert_eq!(answer.get("error"), None, "{answer}");
}

#[test]
fn a_new_command_never_reaches_a_daemon_that_was_told_to_stop() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let answer = client.send(&json!(["shutdown-server"]));
    assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
    let error = UnixStream::connect(socket(daemon.dir.path()));
    let error = error.expect_err("the socket is gone when the answer arrives");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_daemon_starts_although_the_tool_is_gone() {
    let dir = TempDir::new().expect("directory created");
    let (reader, writer) = io::pipe().expect("pipe created");
    drop(reader);
    let mut command = command(dir.path());
    command.arg("--spawned").stdout(writer);
    Daemon::start_with(dir, command).stop();
}

// <llm-prose>
// With closed standard streams, the lock file could get file descriptor 0, 1, or 2, and
// redirecting them later would release the lock. Rust prevents this by opening
// `/dev/null` on them before `main`.
// </llm-prose>
#[test]
fn a_daemon_without_standard_streams_keeps_its_lock() {
    let dir = TempDir::new().expect("directory created");
    let mut shell = Command::new("sh");
    shell.args(["-c", "exec \"$0\" \"$@\" <&- >&- 2>&-"]);
    let command = run_with(shell, &command(dir.path()));
    let daemon = Daemon::start_with(dir, command);
    let lock = File::open(socket(daemon.dir.path()).with_added_extension("lock"));
    let lock = lock.expect("the daemon created this file");
    let error = lock.try_lock().expect_err("the daemon has the lock");
    assert_eq!(io::Error::from(error).kind(), io::ErrorKind::WouldBlock);
    daemon.stop();
}

// <llm-prose>
// With musl, the daemon has no way to return memory to the system, so this requires
// glibc.
// </llm-prose>
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn memory_is_given_back_after_large_requests() {
    const MAX_KEPT: MemorySize = MemorySize { kib: 16 * 1024 };
    let daemon = Daemon::start();
    let before = MemorySize::of(&daemon);
    let large = json!(["get-sockname", vec!["a file name of some length"; 200_000]]);
    let small = json!(["get-sockname"]);
    // <llm-prose>
    // We keep `clients` connected until after measuring because disconnecting returns
    // memory too. Once `small` is answered, `large`'s memory has been returned.
    // </llm-prose>
    let clients: Vec<Client> = (0..6)
        .map(|_| {
            let mut client = daemon.connect();
            client.send(&large);
            client.send(&small);
            client
        })
        .collect();
    let after = MemorySize::of(&daemon);
    assert!(after.kib < before.kib + MAX_KEPT.kib, "{before:?} grew to {after:?}");
    drop(clients);
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[derive(Clone, Copy, Debug)]
struct MemorySize {
    kib: u64,
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
impl MemorySize {
    fn of(daemon: &Daemon) -> Self {
        let path = format!("/proc/{}/smaps_rollup", daemon.child.id());
        let rollup = fs::read_to_string(path).expect("the daemon is running");
        let anonymous = rollup.lines().find_map(|line| line.strip_prefix("Anonymous:"));
        let anonymous = anonymous.expect("the kernel lists anonymous memory");
        let kib = anonymous.trim().trim_end_matches(" kB").parse();
        Self { kib: kib.expect("the size is a number") }
    }
}
