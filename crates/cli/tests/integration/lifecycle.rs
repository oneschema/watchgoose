// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::{
    fs::{Mode, OFlags, fcntl_getfl, fcntl_setfl, open},
    process::{Pid, Signal, geteuid, getpgid, getpgrp, kill_process},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt, symlink},
        net::UnixStream,
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

#[test]
fn a_log_that_is_a_pipe_needs_a_reader() {
    let dir = ToolDir::new();
    let pipe = named_pipe();
    let log = create_state_dir(dir.path()).join("log");
    symlink(&*pipe, &log).expect("symlink created");
    let start = || watchgoose(dir.path()).arg("start").output().expect("command ran");
    let failed = start();
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(!failed.status.success(), "{stderr}");
    let expected = format!(
        "can't open the log file {}: nobody reads this named pipe",
        log.display()
    );
    assert!(stderr.contains(&expected), "{stderr}");

    let reader = open(&*pipe, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty());
    let reader = reader.expect("the pipe can be opened");
    let started = start();
    let stderr = String::from_utf8_lossy(&started.stderr);
    assert!(started.status.success(), "{stderr}");
    fcntl_setfl(&reader, OFlags::empty()).expect("flags set");
    let mut line = String::new();
    BufReader::new(File::from(reader)).read_line(&mut line).expect("the log is read");
    assert!(line.contains(": [main] "), "{line}");
}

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
    let with_level = ["--log-level=0", "--log-level=1"]
        .map(|level| ["start", "--foreground", level, "--logfile=/nonexistent/log"]);
    for args in [&["start"][..], &with_level[0], &with_level[1]] {
        let dir = ToolDir::new();
        let log = create_state_dir(dir.path()).join("log");
        symlink("/nonexistent/log", &log).expect("symlink created");
        let started = Instant::now();
        let output = watchgoose(dir.path()).args(args).output().expect("command ran");
        // <llm-prose>
        // `watchgoose` retries for 20 seconds after a transient startup failure, and a
        // log file that can't be opened isn't one.
        // </llm-prose>
        assert!(started.elapsed() < Duration::from_secs(20));
        assert!(!output.status.success(), "{args:?}: {}", output.status);
        let stderr = String::from_utf8(output.stderr).expect("the output is UTF-8");
        let count = stderr.matches("can't open the log file").count();
        assert_eq!(count, 1, "{args:?}: {stderr}");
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
fn start_waits_until_the_last_daemon_has_released_its_lock() {
    let dir = ToolDir::started();
    output(command(dir.path()).arg("shutdown-server"));
    let log = state_dir(dir.path()).join("log");
    let lock = File::open(socket(dir.path()).with_added_extension("lock"));
    let lock = lock.expect("the daemon created this file");
    lock.lock().expect("the lock can be taken");
    thread::scope(|scope| {
        let start = scope.spawn(|| output(watchgoose(dir.path()).arg("start")));
        wait_until(RECEIVE_TIMEOUT, "the new daemon finds the lock", || {
            fs::read_to_string(&log).expect("log read").contains("another daemon")
        });
        lock.unlock().expect("the lock can be released");
        start.join().expect("the new daemon starts");
    });
}

#[test]
fn watches_and_triggers_survive_a_restart() {
    let (daemon, mut client, root) = start_watching_files(&["a.c"]);
    let runs = CommandRuns::new();
    let script = "{ echo \"since $WATCHMAN_SINCE\"; sort; } > \"$0\"";
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "c"],
        "command": ["sh", "-c", script, runs.pipe],
        "stdin": "NAME_PER_LINE",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    runs.wait_for(|output| output == "since \na.c\n");
    fs::write(root.join("b.c"), "").expect("file written");
    runs.wait_for(|output| output.starts_with("since c:") && output.contains("b.c\n"));
    let clock = client.send(&json!(["clock", root]))["clock"].clone();

    let state = daemon.stop();
    assert!(!socket(state.path()).exists(), "a clean shutdown removes the socket");
    let daemon = Daemon::start_in(state);
    let mut client = daemon.connect();
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([root]));
    let triggers = client.send(&json!(["trigger-list", root]));
    assert_eq!(triggers["triggers"], json!([trigger]));
    let status = client.send(&json!(["root-status", root]));
    let restored = &status["state"]["watched"]["triggers"][0];
    assert_eq!(restored["was_restored"], json!(true), "{status}");
    runs.wait_for(|output| output == "since \na.c\nb.c\n");
    let answer = client.query(&root, &json!({"since": clock}));
    assert!(is_fresh(&answer), "{answer}");
}

// <llm-prose>
// The state file adds nesting around a trigger's definition. If that made the file
// unreadable, the next daemon would lose every watch.
// </llm-prose>
#[test]
fn a_trigger_is_remembered_however_deep_it_is() {
    let (mut daemon, mut client, root) = start_watching();
    let other_root = watched_root(&mut client);
    let list = json!(["trigger-list", root]).to_string() + "\n";
    let mut expected = 0;
    for (name, request) in [
        ("json", deep_trigger_in_json as fn(&Path, &str, usize) -> Vec<u8>),
        ("bser", deep_trigger_in_bser),
    ] {
        // <llm-prose>
        // The daemon allows 100 nesting levels, and the trigger definition counts as one,
        // so 99 nested lists pass while 100 fail.
        // </llm-prose>
        for (depth, is_accepted) in [(99, true), (100, false)] {
            let mut client = daemon.connect();
            let request = request(&root, &format!("{name}-{depth}"), depth);
            client.stream.get_mut().write_all(&request).expect("request sent");
            // <llm-prose>
            // `receive` parses JSON, while a BSER request gets a BSER answer.
            // </llm-prose>
            assert_ne!(client.stream.fill_buf().expect("there is an answer"), b"");
            expected += usize::from(is_accepted);
            let triggers = daemon.connect().exchange_text(&list);
            let count = triggers.matches("\"command\"").count();
            assert_eq!(count, expected, "{name} with {depth} levels: {triggers}");
        }
        let before = daemon.connect().exchange_text(&list);
        daemon = Daemon::start_in(daemon.stop());
        let mut client = daemon.connect();
        assert_eq!(client.exchange_text(&list), before);
        let mut roots = [&*root, &*other_root];
        roots.sort();
        assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!(roots));
        // <llm-prose>
        // The tool receives JSON here and can't parse more than 127 levels.
        // </llm-prose>
        output(daemon.tool().arg("trigger-list").arg(&*root));
    }
}

fn deep_trigger_in_json(root: &Path, name: &str, depth: usize) -> Vec<u8> {
    let not = depth - 1;
    let deep = "[\"not\",".repeat(not) + "[\"true\"]" + &"]".repeat(not);
    let root = json!(root);
    let definition =
        format!(r#"{{"name": "{name}", "command": ["true"], "expression": {deep}}}"#);
    format!("[\"trigger\", {root}, {definition}]\n").into_bytes()
}

fn deep_trigger_in_bser(root: &Path, name: &str, depth: usize) -> Vec<u8> {
    const ARRAY: u8 = 0x00;
    const OBJECT: u8 = 0x01;
    const INT8: u8 = 0x03;
    let int32 = |value: usize| {
        let value = i32::try_from(value).expect("the length is small");
        [&[0x05][..], &value.to_ne_bytes()].concat()
    };
    let string = |bytes: &[u8]| [&[0x02][..], &int32(bytes.len()), bytes].concat();
    let body = [
        &[ARRAY, INT8, 3][..],
        &string(b"trigger"),
        &string(root.as_os_str().as_bytes()),
        &[OBJECT, INT8, 3],
        &string(b"name"),
        &string(name.as_bytes()),
        &string(b"command"),
        &[ARRAY, INT8, 1],
        &string(b"true"),
        &string(b"expression"),
        &[&[ARRAY, INT8, 2][..], &string(b"not")].concat().repeat(depth - 1),
        &[ARRAY, INT8, 1],
        &string(b"true"),
    ]
    .concat();
    [&[0x00, 0x01][..], &int32(body.len()), &body].concat()
}

#[test]
fn a_daemon_that_was_killed_is_replaced() {
    let dir = ToolDir(Daemon::start().kill());
    assert!(socket(dir.path()).exists(), "a killed daemon leaves its socket behind");
    output(watchgoose(dir.path()).arg("start"));
}

fn own_files(dir: &Path) -> (u64, Vec<u8>) {
    let socket = fs::symlink_metadata(socket(dir)).expect("the socket is there");
    let state = fs::read(state_dir(dir).join("state")).expect("the state is saved");
    (socket.ino(), state)
}

// <llm-prose>
// Deleting the state directory removes its lock, allowing a second daemon to start.
// </llm-prose>
#[test]
fn a_daemon_leaves_the_files_of_the_next_one_alone() {
    let first = Daemon::start();
    let mut client = first.connect();
    let roots = [temp_root(), temp_root()];
    watch(&mut client, &roots[0]);
    let dir = first.dir.path().to_owned();
    fs::remove_dir_all(state_dir(&dir)).expect("directory deleted");

    output(watchgoose(&dir).arg("start"));
    let mut next = Client::connect(&socket(&dir));
    watch(&mut next, &roots[1]);
    let before = own_files(&dir);
    let answer = client.send(&json!(["watch-del", roots[0]]));
    let warning = answer["warning"].as_str().expect("there is a warning");
    assert!(warning.contains("another daemon (process "), "{warning}");
    assert_eq!(own_files(&dir), before);

    let _dir = ToolDir(first.stop());
    assert_eq!(own_files(&dir), before);
    next.send(&json!(["version"]));
    Client::connect(&socket(&dir)).send(&json!(["version"]));
}

// <llm-prose>
// We pause the first daemon with SIGSTOP so it can't exit before the second one starts.
// </llm-prose>
#[test]
fn a_daemon_whose_directory_was_deleted_ends_by_itself() {
    let dir = TempDir::new().expect("directory created");
    let log = dir.path().join("first-log");
    let mut first = command(dir.path());
    first.arg("--test-own-files-period=1").arg(format!("--logfile={}", log.display()));
    let mut first = Daemon::start_with(dir, first);
    let dir = first.dir.path().to_owned();
    let root = temp_root();
    let ran = dir.join("ran");
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "c"],
        "command": ["sh", "-c", format!("echo ran >> {}", ran.display())],
    });
    let mut client = first.connect();
    watch(&mut client, &root);
    set_trigger(&mut client, &root, &trigger, "created");

    let pid = Pid::from_child(&first.child);
    kill_process(pid, Signal::STOP).expect("signal sent");
    fs::remove_dir_all(state_dir(&dir)).expect("directory deleted");
    output(watchgoose(&dir).arg("start"));
    let mut next = Client::connect(&socket(&dir));
    watch(&mut next, &root);
    set_trigger(&mut next, &root, &trigger, "created");
    let before = own_files(&dir);
    kill_process(pid, Signal::CONT).expect("signal sent");
    let mut status = None;
    wait_until(RECEIVE_TIMEOUT, "the first daemon ends", || {
        status = first.child.try_wait().expect("the daemon is a child");
        status.is_some()
    });
    let code = status.and_then(|status| status.code());
    assert_eq!(code, Some(1), "a service manager starts it again");
    assert_eq!(own_files(&dir), before);
    let log = fs::read_to_string(log).expect("the log is there");
    let lock = state_dir(&dir).join("sock.lock");
    let expected = format!("{} was replaced with another file", lock.display());
    assert!(log.contains(&expected), "{log}");

    let _dir = ToolDir(first.kill());
    fs::write(root.join("a.c"), "").expect("file written");
    let output = || fs::read_to_string(&ran).unwrap_or_default();
    wait_until(RECEIVE_TIMEOUT, "the trigger runs", || !output().is_empty());
    next.send(&json!(["shutdown-server"]));
    assert_eq!(output(), "ran\n");
}

#[cfg(target_os = "linux")]
#[test]
fn durations_in_a_config_file_can_be_huge() {
    for name in ["gc_interval_seconds", "idle_reap_age_seconds", "gc_age_seconds"] {
        let daemon = Daemon::start();
        let mut client = daemon.connect();
        let root = configured_root(&mut client, &json!({name: i64::MAX}));
        let first = client.subscribe(&root, "all", &json!({"fields": ["name"]}));
        assert_eq!(names(&first), set(&[".watchmanconfig"]));
        fs::write(root.join("file"), "").expect("file written");
        // <llm-prose>
        // Notifying a subscriber adds `idle_reap_age_seconds` and `gc_interval_seconds`
        // to timestamps, which would panic on plain `+`.
        //
        // `gc_age_seconds` isn't used for a day, so for it this checks only that the
        // watch works.
        // </llm-prose>
        assert!(names(&client.receive()).contains(&"file".into()));
    }
}

// <llm-prose>
// On macOS, `max-open-directories` caps open directories across all roots. Each root here
// has three directories, so the second root gets only one.
// </llm-prose>
#[test]
fn roots_share_the_configured_limit_on_directories() {
    let dir = TempDir::new().expect("directory created");
    write_config(dir.path(), "max-open-directories = 4");
    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let roots = [(); 2].map(|()| {
        let root = temp_root();
        fs::create_dir_all(root.join("a/b")).expect("directories created");
        watch(&mut client, &root);
        client.query(&root, &json!({"fields": ["name"]}));
        root
    });
    let counts = roots.each_ref().map(|root| {
        let status = client.send(&json!(["debug-root-status", root]));
        status["root_status"]["watchgoose_uncovered"]["unregistered"].clone()
    });
    let expected = if cfg!(target_os = "macos") {
        [Value::Null, json!(2)]
    } else {
        [Value::Null, Value::Null]
    };
    assert_eq!(counts, expected);
}

#[test]
fn a_setting_that_has_no_effect_any_more_is_in_the_log() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"watchgoose_trust_fsevents": false}));
    let dir = daemon.stop();
    let log = fs::read_to_string(state_dir(dir.path()).join("log")).expect("log read");
    let expected = format!(
        "{}: the setting watchgoose_trust_fsevents has no effect any more",
        root.display()
    );
    assert_eq!(log.matches(&expected).count(), 1, "{log}");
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
    let daemon = Daemon::start();
    let args = ["--pretty", "--output-encoding=json", "version"];
    let answer = output(daemon.tool().args(args)).stdout;
    let answer: Value = serde_json::from_slice(&answer).expect("answer is JSON");
    assert!(answer["version"].is_string(), "{answer}");

    let answer = output(daemon.tool().args(["--pretty", "version"]));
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
fn a_deleted_watch_stays_deleted_after_a_restart() {
    let (daemon, mut client, root) = start_watching();
    let other = watched_root(&mut client);
    let answer = client.send(&json!(["watch-del", other]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");

    // <llm-prose>
    // Killing the daemon checks that `watch-del` itself saved the state file.
    // </llm-prose>
    let daemon = Daemon::start_in(daemon.kill());
    let mut client = daemon.connect();
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([root]));
}

#[test]
fn a_deleted_trigger_stays_deleted_after_a_restart() {
    let (daemon, mut client, root) = start_watching();
    let trigger = json!({"name": "t", "command": ["true"], "expression": ["false"]});
    set_trigger(&mut client, &root, &trigger, "created");
    let answer = client.send(&json!(["trigger-del", root, "t"]));
    assert_eq!(answer["deleted"], json!(true), "{answer}");
    let daemon = Daemon::start_in(daemon.kill());
    let mut client = daemon.connect();
    assert_eq!(client.send(&json!(["trigger-list", root]))["triggers"], json!([]));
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

// <llm-prose>
// `not_reading`'s answer echoes the 20 MiB name, which won't fit in the socket buffer.
// </llm-prose>
#[test]
fn busy_clients_dont_keep_the_daemon_from_exiting() {
    let (mut daemon, mut client, root) = start_watching();
    let mut log = daemon.connect();
    let answer = log.send(&json!(["log-level", "debug"]));
    assert_eq!(answer["log_level"], json!("debug"), "{answer}");
    let send = |request: String| {
        let mut other = daemon.connect();
        other.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
        other
    };
    let half = send("[\"ver".to_owned());
    let week = 7 * 24 * 60 * 60 * 1000_u64;
    let settle = json!({"settle_period": week, "settle_timeout": week});
    let waiting = send(json!(["query", root, settle]).to_string() + "\n");
    log.wait_for_command("query");
    let mut not_reading = send(json!(["x".repeat(20 << 20)]).to_string() + "\n");
    let start = not_reading.stream.fill_buf().expect("the answer starts to arrive");
    assert_ne!(start, b"");

    let answer = client.send(&json!(["shutdown-server"]));
    assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
    // <llm-prose>
    // The daemon must exit without a signal, whereas `stop` would send one.
    // </llm-prose>
    let status = daemon.child.wait().expect("the daemon is a child");
    assert!(status.success(), "{status}");
    drop((half, waiting, not_reading));
}

#[test]
fn a_change_right_before_the_daemon_stops_isnt_lost() {
    let (mut daemon, _client, root) = start_watching();
    let list = json!(["trigger-list", root]);
    let mut expected = Vec::new();
    for number in 0..10 {
        let mut client = daemon.connect();
        let mut stopping = daemon.connect();
        let name = format!("t{number}");
        let trigger = json!({"name": name, "command": ["true"], "expression": ["false"]});
        set_trigger(&mut client, &root, &trigger, "created");
        expected.push(trigger);
        let answer = stopping.send(&json!(["shutdown-server"]));
        assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
        daemon = Daemon::start_in(daemon.stop());
        let answer = daemon.connect().send(&list);
        assert_eq!(answer["triggers"], json!(expected), "{answer}");
    }
}

#[test]
fn a_change_that_is_answered_while_the_daemon_stops_isnt_lost() {
    let (mut daemon, _client, root) = start_watching();
    for number in 0..20 {
        let mut client = daemon.connect();
        let mut stopping = daemon.connect();
        let name = format!("t{number}");
        let trigger = json!({"name": name, "command": ["true"], "expression": ["false"]});
        let request = json!(["trigger", root, trigger]).to_string() + "\n";
        client.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
        stopping.send(&json!(["shutdown-server"]));
        let mut answer = String::new();
        // <llm-prose>
        // If the daemon closed the connection before reading the request, `read_line` can
        // return an error instead of EOF.
        // </llm-prose>
        let was_answered = client.stream.read_line(&mut answer).is_ok_and(|len| len > 0);
        daemon = Daemon::start_in(daemon.stop());
        let answer = daemon.connect().send(&json!(["trigger-list", root]));
        let triggers = answer["triggers"].as_array().expect("triggers is a list");
        assert!(!was_answered || triggers.contains(&trigger), "{answer}");
    }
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
// Linux reports process ID 0 for a client outside the daemon's PID namespace.
// </llm-prose>
#[cfg(target_os = "linux")]
#[test]
fn a_client_outside_the_daemons_pid_namespace_is_served() {
    const UNSHARE: [&str; 2] = ["-Urpf", "--kill-child"];
    let allowed = Command::new("unshare").args(UNSHARE).arg("true").output();
    if !allowed.is_ok_and(|output| output.status.success()) {
        println!("skipped: this system doesn't allow new namespaces");
        return;
    }
    let dir = TempDir::new().expect("directory created");
    let mut unshare = Command::new("unshare");
    unshare.args(UNSHARE);
    let command = run_with(unshare, &command(dir.path()));
    let daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    client.subscribe(&root, "s", &json!({"fields": ["name"]}));
    let answer = client.send(&json!(["debug-get-subscriptions", root]));
    let info = &answer["subscribers"][0]["info"];
    assert_eq!(info["pid"], json!(0), "{answer}");
    // <llm-prose>
    // Dropping `daemon` sends SIGTERM to `unshare`, which ignores it while the daemon
    // runs. Stopping the daemon directly makes `unshare` exit too.
    // </llm-prose>
    let answer = client.send(&json!(["shutdown-server"]));
    assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
}

#[test]
fn an_idle_root_ends_by_itself() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let _root = configured_root(&mut client, &json!({"idle_reap_age_seconds": 1}));
    wait_until(RECEIVE_TIMEOUT, "the watch ends after a second", || {
        client.send(&json!(["watch-list"]))["roots"] == json!([])
    });
}

#[test]
fn other_users_can_look_but_not_change_anything() {
    let (daemon, mut owner, root) = start_watching();
    let unwatched = temp_root();
    let mut other = daemon.connect();
    let answer = other.send(&json!(["debug-drop-privs"]));
    assert_eq!(answer["owner"], json!(false), "{answer}");

    let answer = other.send(&json!(["list-capabilities"]));
    let capabilities = answer["capabilities"].as_array().expect("it is a list");
    let capabilities = capabilities.iter().filter_map(Value::as_str);
    let mut commands: Vec<_> =
        capabilities.filter_map(|name| name.strip_prefix("cmd-")).collect();
    commands.sort_unstable();
    // <llm-prose>
    // The daemon checks the caller before validating arguments, so bare command names
    // work.
    // </llm-prose>
    commands.retain(|command| {
        let answer = other.send(&json!([command]));
        let refusal = format!("you must be the process owner to execute '{command}'");
        !answer["error"].as_str().is_some_and(|error| error.ends_with(&refusal))
    });
    let for_everybody = [
        "clock",
        "debug-status",
        "find",
        "flush-subscriptions",
        "get-log",
        "get-sockname",
        "list-capabilities",
        "log",
        "query",
        "since",
        "subscribe",
        "unsubscribe",
        "version",
        "watch",
        "watch-list",
        "watch-project",
        "watchgoose-hello",
    ];
    assert_eq!(commands, for_everybody);
    for command in ["watch", "watch-project"] {
        let answer = other.send(&json!([command, unwatched]));
        let error = answer["error"].as_str().expect("the command is refused");
        let expected =
            "is not watched (this may be because you are not the process owner)";
        assert!(error.ends_with(expected), "{error}");
        let answer = other.send(&json!([command, root]));
        assert_eq!(answer["watch"], json!(root), "{answer}");
    }
    other.query(&root, &json!({}));
    assert_eq!(owner.send(&json!(["watch-list"]))["roots"], json!([root]));
}

#[test]
fn a_watch_that_cant_be_restored_can_be_deleted() {
    for command in ["watch-del", "watch-del-all"] {
        let (daemon, _client, root) = start_watching();
        let dir = daemon.stop();
        fs::write(root.join(".watchmanconfig"), "not json").expect("file written");
        let daemon = Daemon::start_in(dir);
        let mut client = daemon.connect();
        // <llm-prose>
        // The daemon restores watches while already serving clients, so `clock` waits
        // until restoring `root` fails.
        // </llm-prose>
        let answer = client.send(&json!(["clock", root]));
        assert!(answer.get("error").is_some(), "{answer}");
        assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
        if command == "watch-del" {
            let answer = client.send(&json!(["watch-del", root]));
            assert_eq!(answer["watch-del"], json!(true), "{answer}");
            assert_eq!(answer["root"], json!(root), "{answer}");
            let answer = client.send(&json!(["watch-del", root]));
            assert!(answer.get("error").is_some(), "{answer}");
        } else {
            let answer = client.send(&json!(["watch-del-all"]));
            assert_eq!(answer["roots"], json!([root]), "{answer}");
        }

        let dir = daemon.stop();
        fs::remove_file(root.join(".watchmanconfig")).expect("file removed");
        let daemon = Daemon::start_in(dir);
        let mut client = daemon.connect();
        assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
    }
}

#[test]
fn the_tool_can_delete_a_watch_that_it_cant_reach() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let dir = temp_root();
    let secret = dir.join("secret");
    let root = secret.join("root");
    fs::create_dir_all(&root).expect("directories created");
    watch(&mut client, &root);
    let state = daemon.stop();
    set_mode(&secret, 0);
    let daemon = Daemon::start_in(state);
    let watch_del = |path: &Path| {
        let mut command = daemon.tool();
        // <llm-prose>
        // This path is intentionally relative: the tool must make it absolute even though
        // it can't resolve it.
        // </llm-prose>
        command.current_dir(&dir).arg("watch-del").arg(path);
        command.output().expect("command ran")
    };
    let output = watch_del(Path::new("secret/root"));
    set_mode(&secret, 0o700);
    let answer: Value = serde_json::from_slice(&output.stdout).expect("answer is JSON");
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    assert_eq!(answer["root"], json!(root), "{answer}");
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
