// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, Read, Write},
    os::windows::{ffi::OsStringExt, io::AsRawHandle},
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
    assert_eq!(answer["watchgoose_config"], json!(config));

    let capabilities = run_tool(&daemon, &["list-capabilities"])["capabilities"].take();
    let capabilities = capabilities.as_array().expect("it is a list");
    assert!(capabilities.contains(&json!("cmd-query")), "{capabilities:?}");
    assert!(capabilities.contains(&json!("cmd-trigger")), "{capabilities:?}");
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
    output(watchgoose(daemon.dir.path()).arg("stop"));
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

#[test]
fn start_runs_a_daemon_in_the_background() {
    let dir = ToolDir::new();
    let run = |name: &str| -> Value {
        let mut command = watchgoose(dir.path());
        let answer = Outcome::of_success(command.args(["--json", name]));
        serde_json::from_str(&answer).expect("the answer is JSON")
    };
    let started = |is_new: bool| json!({"socket": socket(dir.path()), "is_new": is_new});
    assert_eq!(run("start"), started(true));
    let pid = daemon_pid(dir.path());
    assert_eq!(run("start"), started(false));
    assert_eq!(daemon_pid(dir.path()), pid, "it is the same daemon");
    assert_eq!(run("stop"), json!({"was_running": true}));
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
    ToolDir::started();
    drop(files);
}

#[test]
fn a_daemon_that_cant_start_is_reported() {
    let dir = ToolDir::new();
    let log = r"Z:\no such directory\log";
    let output =
        watchgoose(dir.path()).args(["start", "--foreground", "--logfile", log]).output();
    let output = output.expect("the tool runs");
    assert!(!output.status.success(), "{output:?}");
    let message = String::from_utf8(output.stderr).expect("the output is UTF-8");
    assert_eq!(message.matches(log).count(), 1, "{message}");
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
        let answer = client.query(&path, &json!({"fields": ["name"]}));
        assert_eq!(names(&answer), set(&["dir", "dir/file"]), "{}", path.display());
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
fn queries_take_both_separators() {
    let files = ["a/b/file", "a/other"];
    let (_daemon, mut client, root) = start_watching_files(&files);
    for (query, expected) in [
        (json!({"relative_root": r"a\b"}), &["file"][..]),
        (json!({"path": [r"a\b"]}), &["a/b/file"]),
        (json!({"expression": ["dirname", r"a\b"]}), &["a/b/file"]),
        (json!({"expression": ["name", r"a\b\file", "wholename"]}), &["a/b/file"]),
        (json!({"expression": ["match", "a/*/file", "wholename"]}), &["a/b/file"]),
        (json!({"glob": ["**/other"]}), &["a/other"]),
    ] {
        let mut query = query;
        query["fields"] = json!(["name"]);
        let answer = client.query(&root, &query);
        assert_eq!(names(&answer), set(expected), "{query}");
    }
}

#[test]
fn a_change_reaches_a_later_query_and_a_subscriber() {
    let daemon = Daemon::start_with_events();
    let mut client = daemon.connect();
    let root = temp_root();
    fs::create_dir(root.join("dir")).expect("directory created");
    watch(&mut client, &root);
    let answer = client.query(&root, &json!({"fields": ["name"]}));
    let mut subscriber = daemon.connect();
    let first = subscriber.subscribe(&root, "s", &json!({"fields": ["name"]}));
    assert_eq!(first["root"], json!(root), "{first}");

    fs::write(root.join(r"dir\new"), "").expect("file written");
    subscriber.wait_for_file("dir/new");
    let since = json!({"since": answer["clock"], "fields": ["name", "exists", "new"]});
    let answer = client.query(&root, &since);
    assert!(!is_fresh(&answer), "{answer}");
    assert_eq!(reported_existence(&answer).get(&"dir/new".into()), Some(&true));
}

// <llm-prose>
// ReFS doesn't report every deletion, so this test relies on the daemon crawling. See
// `write_config` in `harness/imp.rs`, which sets `always-crawl` to true except on Linux.
// </llm-prose>
#[test]
fn a_deletion_reaches_a_later_query() {
    let (_daemon, mut client, root) = start_watching_files(&["dir/file"]);
    let answer = client.query(&root, &json!({"fields": ["name"]}));
    fs::remove_file(root.join(r"dir\file")).expect("file deleted");
    let since = json!({"since": answer["clock"], "fields": ["name", "exists"]});
    let answer = client.query(&root, &since);
    assert_eq!(reported_existence(&answer).get(&"dir/file".into()), Some(&false));
}

#[test]
fn a_restarted_daemon_watches_the_same_roots() {
    let (daemon, _client, root) = start_watching();
    let state = state_dir(daemon.dir.path()).join("state");
    let dir = daemon.stop();
    let saved = fs::read(state).expect("the state was saved");
    let shown = root.to_str().expect("it is UTF-8");
    let is_saved = saved.windows(shown.len()).any(|bytes| bytes == shown.as_bytes());
    assert!(is_saved, "{}", String::from_utf8_lossy(&saved));
    let daemon = Daemon::start_in(dir);
    let answer = daemon.connect().send(&json!(["watch-list"]));
    assert_eq!(answer["roots"], json!([shown]), "{answer}");
}

#[test]
fn directories_in_the_config_file_take_both_separators() {
    let dir = TempDir::new().expect("directory created");
    write_config(dir.path(), r#"ignore-dirs = ['a\b', "c/d"]"#);
    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let root = temp_root();
    for file in ["a/b/file", "a/file", "c/d/file"] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("it has one")).expect("created");
        fs::write(path, "").expect("file written");
    }
    let config = json!({"ignore_dirs": [r"x\y"]}).to_string();
    fs::write(root.join(".watchmanconfig"), config).expect("file written");
    fs::create_dir_all(root.join("x/y/z")).expect("directory created");
    watch(&mut client, &root);
    let answer = client.query(&root, &json!({"fields": ["name"]}));
    let expected = [".watchmanconfig", "a", "a/file", "c", "x"];
    assert_eq!(names(&answer), set(&expected));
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
fn a_name_that_isnt_unicode_only_reaches_clients_with_bser() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let odd = OsString::from_wide(&[u16::from(b'x'), 0xD800]);
    fs::write(root.join(&odd), "").expect("file written");
    fs::write(root.join("plain"), "").expect("file written");
    watch(&mut client, &root);
    let query = json!({"fields": ["name"]});
    let answer = client.query(&root, &query);
    assert_eq!(names(&answer), set(&["plain"]), "{answer}");
    assert!(answer["warning"].is_string(), "{answer}");
    let answer: BserFiles = daemon.connect().send_bser(&(
        "query",
        root.to_str(),
        json!({"fields": ["name"]}),
    ));
    let mut files: Vec<Vec<u8>> =
        answer.files.into_iter().map(|name| name.into_bytes()).collect();
    files.sort();
    assert_eq!(files, [b"plain".to_vec(), b"x\xED\xA0\x80".to_vec()]);
}

// <llm-prose>
// Without `\\?\`, Windows opens `notes` for `notes.`, and a device for `nul`.
// </llm-prose>
#[test]
fn files_with_odd_names_can_be_read() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let odd = ["notes.", "name ", "nul"];
    let on_disk = |name: &str| format!(r"\\?\{}\{name}", native(&root).display());
    for name in odd {
        fs::write(on_disk(name), name).expect("file written");
    }
    fs::write(root.join("notes"), "another file").expect("file written");
    watch(&mut client, &root);
    let fields = ["name", "content.sha1hex", "atime"];
    let answer = client.query(&root, &json!({"fields": fields}));
    let files = answer["files"].as_array().expect("it is a list");
    for name in odd {
        let file = files.iter().find(|file| file["name"] == json!(name));
        let file = file.expect("the file is listed");
        assert_eq!(file["content.sha1hex"], json!(sha1_of(name.as_bytes())), "{file}");
        assert!(file["atime"].is_number(), "{file}");
        fs::remove_file(on_disk(name)).expect("file deleted");
    }
}

// <llm-prose>
// The library's path for a root starts with `\\?\`, so the repository's top directory
// (taken from that path) starts with `\\?\` too, and the daemon runs `git` with that
// directory as its working directory. For the second root (`a/b`), the daemon also has to
// work out where in the repository the root is.
// </llm-prose>
#[test]
fn a_query_can_start_at_a_merge_base() {
    let (_daemon, mut client, top) = start_watching();
    let git = |args: &[&str]| git(&native(&top), args);
    git(&["init", "-q", "-b", "main"]);
    fs::create_dir_all(top.join("a/b")).expect("directory created");
    for file in ["file", "a/file", "a/b/same", "a/b/changed"] {
        fs::write(top.join(file), "contents").expect("file written");
    }
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    git(&["switch", "-q", "-c", "work"]);
    fs::write(top.join("a/b/changed"), "other").expect("file written");
    let below = as_shown(&top.join("a/b"));
    watch(&mut client, &below);
    let query = json!({
        "since": {"scm": {"mergebase-with": "main"}},
        "expression": ["allof", ["type", "f"], ["not", ["dirname", ".git"]]],
        "fields": ["name"],
    });
    for (root, changed) in [(&*top, "a/b/changed"), (&below, "changed")] {
        let answer = client.query(root, &query);
        assert_eq!(names(&answer), set(&[changed]), "{answer}");
    }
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
    fs::write(format!(r"{path}\file"), "").expect("file written");
    let answer = client.query(Path::new(&path), &json!({"fields": ["name"]}));
    assert_eq!(names(&answer), set(&["file"]));
    let answer = client.send(&json!(["watch-del", path]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    fs::remove_dir_all(&path).expect("directory deleted");
}

// <llm-prose>
// Windows doesn't allow renaming directories above a watched root as `roots.rs` does (see
// "Known limits" in `docs/design.md`).
// </llm-prose>
#[test]
fn a_query_fails_once_the_root_is_gone() {
    let (_daemon, mut client, root) = start_watching();
    let TempPath { path: root, dir } = root;
    dir.close().expect("directory deleted");
    let answer = client.send(&json!(["query", root, {}]));
    assert!(answer["error"].is_string(), "{answer}");
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
}

#[test]
fn garbage_ends_only_its_own_connection() {
    let (daemon, mut client, root) = start_watching();
    let mut broken = daemon.connect();
    broken.stream.get_mut().write_all(b"\x01\x02\x03\n").expect("sent");
    let mut rest = Vec::new();
    broken.stream.read_to_end(&mut rest).expect("it is closed");
    client.query(&root, &json!({}));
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
    client.query(&root, &json!({"fields": ["name"]}));
    let answer = client.send(&json!(["debug-watcher-info", root]));
    let info = &answer["watcher-debug-info"]["watcher"];
    let file_system = info["watchgoose_volume"]["file_system"].as_str();
    let file_system = file_system.expect("the volume has a file system");
    assert!(["NTFS", "ReFS"].contains(&file_system), "{answer}");
    let has_warning = || {
        let log = state_dir(daemon.dir.path()).join("log");
        let log = fs::read_to_string(log).expect("the daemon has a log");
        log.contains("the change journal of")
    };
    match info["watchgoose_journal"]["state"].as_str() {
        Some("reading") => assert!(!has_warning(), "{answer}"),
        Some("unusable") => {
            assert!(info["watchgoose_journal"]["error"].is_string(), "{answer}");
            wait_until(RECEIVE_TIMEOUT, "the daemon logs a warning", has_warning);
        }
        other => panic!("the journal is read or not: {other:?} in {answer}"),
    }
}
