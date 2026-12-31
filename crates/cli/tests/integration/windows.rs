// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Read, Write},
    os::windows::io::AsRawHandle,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn native(path: &Path) -> PathBuf {
    path.to_str().expect("it is UTF-8").replace('/', r"\").into()
}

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
    let config = config_file(daemon.dir.path());
    let config = config.to_str().expect("it is UTF-8").replace('\\', "/");
    assert_eq!(answer["watchy_config"], json!(config));

    let capabilities = run_tool(&daemon, &["list-capabilities"])["capabilities"].take();
    let capabilities = capabilities.as_array().expect("it is a list");
    assert!(capabilities.contains(&json!("cmd-watch")), "{capabilities:?}");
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
// The batch file doesn't wait for the daemon, but `output` in `daemon_pid` waits until
// the daemon closes the output inherited from the batch file.
// </llm-prose>
#[test]
fn a_program_of_the_user_can_start_the_daemon() {
    let dir = ToolDir::new();
    let script = dir.path().join("start.cmd");
    let line = format!("@start \"\" /b \"{BINARY}\" --foreground %*\r\n");
    fs::write(&script, line).expect("file written");
    let setting = format!("start-daemon-with = '{}'", script.display());
    write_config(dir.path(), &setting);
    let pid = daemon_pid(dir.path());
    assert_eq!(daemon_pid(dir.path()), pid, "the daemon is still there");
}

#[test]
fn a_root_has_one_name_however_a_client_writes_it() {
    let (_daemon, mut client, root) = start_watching_files(&["dir/file"]);
    let shown = root.to_str().expect("it is UTF-8");
    let (drive, rest) = shown.split_at(1);
    for path in [
        native(&root),
        PathBuf::from(format!(r"\\?\{}", native(&root).display())),
        PathBuf::from(format!("{shown}/")),
        PathBuf::from(format!("{}{}", drive.to_lowercase(), rest.to_uppercase())),
        root.join(r"dir\.."),
    ] {
        watch_as(&mut client, &path, shown);
    }
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([shown]));
    let answer = client.send(&json!(["watch-del", native(&root)]));
    assert_eq!(answer["root"], json!(shown), "{answer}");
}

fn watch_as(client: &mut Client, path: &Path, shown: &str) {
    let answer = client.send(&json!(["watch", path]));
    assert_eq!(answer["watch"], json!(shown), "{answer}");
}

#[test]
fn a_path_without_a_drive_is_refused() {
    let (_daemon, mut client, _root) = start_watching();
    for path in [r"\src", "/src", "C:src", "src"] {
        let answer = client.send(&json!(["watch", path]));
        let error = answer["error"].as_str().expect("there is an error");
        assert!(error.contains("must be absolute"), "{path}: {error}");
    }
}

#[test]
fn a_path_of_a_device_or_another_computer_is_refused() {
    let (_daemon, mut client, _root) = start_watching();
    for path in [r"\\.\pipe\x", r"\\?\UNC\localhost\C$", r"\\localhost\C$", r"\\.\C:\"] {
        for command in ["watch", "watch-project"] {
            let answer = client.send(&json!([command, path]));
            let error = answer["error"].as_str().expect("there is an error");
            let expected = "isn't on a drive with a letter";
            assert!(error.contains(expected), "{command} {path}: {error}");
        }
    }
}

#[test]
fn a_project_is_found_from_a_directory_in_it() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    for dir in [".git", r"a\b"] {
        fs::create_dir_all(root.join(dir)).expect("directory created");
    }
    let answer = client.send(&json!(["watch-project", native(&root.join("a/b"))]));
    assert_eq!(answer["watch"], json!(root), "{answer}");
    assert_eq!(answer["relative_path"], json!("a/b"), "{answer}");
}

#[test]
fn settings_refuse_absolute_paths() {
    for path in [r"C:\src", "C:/src", r"\src", "/src", "C:src"] {
        for setting in ["ignore-dirs", "only-watch-directories-with"] {
            let dir = TempDir::new().expect("directory created");
            let file = config_file(dir.path());
            fs::create_dir_all(file.parent().expect("it has one")).expect("created");
            fs::write(&file, format!("{setting} = ['{path}']\n")).expect("file written");
            let output = command(dir.path()).arg("--foreground").output();
            let output = output.expect("the daemon runs");
            assert!(!output.status.success(), "{setting} {path}: {output:?}");
            let message = String::from_utf8_lossy(&output.stderr);
            assert!(message.contains(setting), "{path}: {message}");
        }
    }
}

#[test]
fn only_marked_directories_can_be_watched_if_the_user_wants_that() {
    let dir = TempDir::new().expect("directory created");
    write_config(dir.path(), "only-watch-directories-with = ['.marker']");
    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let root = temp_root();
    let answer = client.send(&json!(["watch", native(&root)]));
    let error = answer["error"].as_str().expect("there is an error");
    assert!(error.contains("only-watch-directories-with"), "{error}");
    fs::write(root.join(".marker"), "").expect("file written");
    fs::create_dir(root.join("below")).expect("directory created");
    let answer = client.send(&json!(["watch-project", native(&root.join("below"))]));
    assert_eq!(answer["watch"], json!(root), "{answer}");
}

#[test]
fn a_root_can_be_a_whole_name_that_needs_a_prefix() {
    let (_daemon, mut client, _root) = start_watching();
    let dir = temp_root();
    let name = "dots..";
    let path = format!(r"\\?\{}\{name}", native(&dir).display());
    fs::create_dir(&path).expect("directory created");
    let answer = client.send(&json!(["watch", path]));
    assert_eq!(answer["watch"], json!(path), "{answer}");
    let answer = client.send(&json!(["watch-del", path]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    fs::remove_dir_all(&path).expect("directory deleted");
}

#[test]
fn garbage_ends_only_its_own_connection() {
    let (daemon, mut client, root) = start_watching();
    let mut broken = daemon.connect();
    broken.stream.get_mut().write_all(b"\x01\x02\x03\n").expect("sent");
    let mut rest = Vec::new();
    broken.stream.read_to_end(&mut rest).expect("it is closed");
    let answer = client.send(&json!(["clock", root]));
    assert!(answer["clock"].is_string(), "{answer}");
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

// <llm-prose>
// Whether the volume of the test directory has a journal depends on the machine. If it
// has none, the user has to hear about it.
// </llm-prose>
#[test]
fn the_state_of_the_change_journal_is_shown() {
    let (daemon, mut client, root) = start_watching_files(&["file"]);
    client.send(&json!(["clock", root, {"sync_timeout": 60_000}]));
    let answer = client.send(&json!(["debug-watcher-info", root]));
    let info = &answer["watcher-debug-info"]["watcher"];
    let file_system = info["watchy_volume"]["file_system"].as_str();
    let file_system = file_system.expect("the volume has a file system");
    assert!(["NTFS", "ReFS"].contains(&file_system), "{answer}");
    let has_warning = || {
        let log = state_dir(daemon.dir.path()).join("log");
        let log = fs::read_to_string(log).expect("the daemon has a log");
        log.contains("the change journal of")
    };
    match info["watchy_journal"]["state"].as_str() {
        Some("reading") => assert!(!has_warning(), "{answer}"),
        Some("unusable") => {
            assert!(info["watchy_journal"]["error"].is_string(), "{answer}");
            wait_until(RECEIVE_TIMEOUT, "the daemon logs a warning", has_warning);
        }
        other => panic!("the journal is read or not: {other:?} in {answer}"),
    }
}
