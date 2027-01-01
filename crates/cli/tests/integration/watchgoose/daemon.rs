// SPDX-License-Identifier: MPL-2.0

use super::{answer, error, parse, start_in_foreground, utf8};
use crate::harness::*;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    os::unix::{
        fs::{MetadataExt, symlink},
        net::UnixListener,
    },
    path::Path,
    process::Child,
    thread,
};
use tempfile::TempDir;
use watchgoose_types::{
    daemon_status::{DaemonStatus, LogTarget},
    paths::PathBytes,
};

#[test]
fn the_daemon_starts_and_stops() {
    let dir = ToolDir::new();
    let started = |is_new: bool| json!({"socket": socket(dir.path()), "is_new": is_new});
    let stopped = |was_running: bool| json!({"was_running": was_running});
    assert_eq!(answer(dir.path(), &["stop"]), stopped(false));
    for _ in 0..3 {
        assert_eq!(answer(dir.path(), &["start"]), started(true));
        assert_eq!(answer(dir.path(), &["start"]), started(false));
        assert_eq!(answer(dir.path(), &["stop"]), stopped(true));
        let lock = File::open(socket(dir.path()).with_added_extension("lock"));
        let lock = lock.expect("the daemon created this file");
        lock.try_lock().expect("the daemon has given up its lock");
    }
}

#[test]
fn the_socket_is_named_without_starting_a_daemon() {
    let dir = ToolDir::new();
    let path = socket(dir.path());
    let named = json!({"socket": path});
    assert_eq!(answer(dir.path(), &["socket"]), named);
    assert!(!path.exists(), "no daemon runs");
    let text = Outcome::of_success(watchgoose(dir.path()).arg("socket"));
    assert_eq!(text, format!("{}\n", path.display()));
    answer(dir.path(), &["start"]);
    assert_eq!(answer(dir.path(), &["socket"]), named);
}

#[test]
fn a_relative_socket_is_in_the_current_directory() {
    let daemon = Daemon::start();
    let mut command = watchgoose(daemon.dir.path());
    let state = state_dir(daemon.dir.path());
    command.current_dir(state).args(["--socket=sock", "--json", "start"]);
    let answer: Value = parse(&Outcome::of_success(&mut command));
    assert_eq!(answer["socket"], json!(socket(daemon.dir.path())), "{answer}");
}

#[test]
fn only_one_of_several_starts_is_new() {
    let dir = ToolDir::new();
    for _ in 0..5 {
        let started = thread::scope(|scope| {
            let starts = [(); 8].map(|()| scope.spawn(|| answer(dir.path(), &["start"])));
            starts.map(|start| start.join().expect("the daemon is running"))
        });
        let new = started.iter().filter(|answer| answer["is_new"] == json!(true)).count();
        assert_eq!(new, 1, "{started:?}");
        answer(dir.path(), &["stop"]);
    }
}

#[test]
fn a_daemon_that_ends_before_it_answers_hasnt_started() {
    let dir = ToolDir::new();
    let socket = dir.path().join("mine");
    let listener = UnixListener::bind(&socket).expect("socket created");
    let failed = thread::scope(|scope| {
        let start = scope.spawn(|| {
            let mut start = watchgoose(dir.path());
            Outcome::of(start.arg("--socket").arg(&socket).arg("start"))
        });
        drop(listener.accept().expect("the tool connects"));
        start.join().expect("the tool ends")
    });
    assert_eq!((failed.code, &*failed.stdout), (Some(1), ""), "{}", failed.stderr);
}

fn users_daemon() -> (ToolDir, TempPath, Vec<u8>) {
    let dir = ToolDir::started();
    let root = temp_root();
    answer(dir.path(), &["watch", utf8(&root)]);
    let saved =
        fs::read(state_dir(dir.path()).join("state")).expect("the watch is saved");
    (dir, root, saved)
}

fn assert_untouched(dir: &ToolDir, root: &Path, saved: &[u8]) {
    let state = fs::read(state_dir(dir.path()).join("state")).expect("file read");
    assert_eq!(state, saved);
    assert_eq!(paths_in(&answer(dir.path(), &["list"])), [json!(root)]);
}

#[test]
fn a_socket_is_enough_for_a_separate_daemon() {
    let (dir, root, saved) = users_daemon();
    let place = temp_root();
    let other = temp_root();
    let socket = place.join("a.sock");
    let files = place.join("a.sock.files");
    let option = format!("--socket={}", socket.display());
    let run = |args: &[&str]| answer(dir.path(), &[&[&*option], args].concat());

    Outcome::of_failure(watchgoose(dir.path()).args([&option, "list"]), 3);
    assert_eq!(run(&["stop"]), json!({"was_running": false}));
    let left = fs::read_dir(&place).expect("directory read").count();
    assert_eq!(left, 0, "only starting a daemon creates files");

    assert_eq!(run(&["start"])["is_new"], json!(true));
    let started = run(&["watch", utf8(&other)]);
    assert_eq!(started["is_new"], json!(true), "{started}");
    assert_eq!(paths_in(&run(&["list"])), [json!(*other)], "it has only its own watch");
    let status: DaemonStatus =
        serde_json::from_value(run(&["daemon-status"])).expect("valid");
    let log = files.join("log").into_os_string().into_encoded_bytes();
    assert_eq!(status.log, LogTarget::File(Some(PathBytes(log))));
    assert_eq!(fs::metadata(&files).expect("there is one").mode() & 0o777, 0o700);
    assert_untouched(&dir, &root, &saved);

    assert_eq!(run(&["stop"]), json!({"was_running": true}));
    assert_eq!(run(&["start"])["is_new"], json!(true));
    assert_eq!(paths_in(&run(&["list"])), [json!(*other)], "it restores its own watch");
    run(&["stop"]);
    assert_untouched(&dir, &root, &saved);
}

#[test]
fn the_default_socket_by_name_is_still_the_users_daemon() {
    let (dir, root, saved) = users_daemon();
    answer(dir.path(), &["stop"]);
    let link = temp_root();
    symlink(state_dir(dir.path()), link.join("link")).expect("symlink created");
    for socket in [socket(dir.path()), link.join("link/sock")] {
        let option = format!("--socket={}", socket.display());
        answer(dir.path(), &[&option, "start"]);
        assert_untouched(&dir, &root, &saved);
        answer(dir.path(), &["stop"]);
    }
}

#[test]
fn a_daemon_doesnt_start_with_the_state_of_a_newer_version() {
    let (dir, root, saved) = users_daemon();
    answer(dir.path(), &["stop"]);
    let state = state_dir(dir.path()).join("state");
    // <llm-prose>
    // `\x03` is BSER's type code for an 8-bit integer.
    // </llm-prose>
    let field = b"state_version\x03";
    let at = saved.windows(field.len()).position(|bytes| bytes == field);
    let version = at.expect("the format is in there") + field.len();
    let mut newer = saved.clone();
    newer[version] = 100;
    fs::write(&state, &newer).expect("file written");

    let error = error(dir.path(), &["start"]);
    let expected = "are saved in format 100, from a newer version";
    assert!(error.contains(expected), "{error}");
    assert!(error.contains("or move the file away"), "{error}");
    assert_eq!(fs::read(&state).expect("file read"), newer);
    assert!(!state.with_added_extension("bad").exists(), "it isn't damaged");
    Outcome::of_failure(watchgoose(dir.path()).arg("list"), 3);

    fs::write(&state, &saved).expect("file written");
    answer(dir.path(), &["start"]);
    assert_untouched(&dir, &root, &saved);
}

#[test]
fn a_daemon_doesnt_use_one_file_for_two_things() {
    let (dir, root, saved) = users_daemon();
    let state_dir = state_dir(dir.path());
    let link = dir.path().join("link");
    symlink(&state_dir, &link).expect("symlink created");
    for (option, file, what) in [
        ("pidfile", state_dir.join("state"), ["pidfile", "state file"]),
        ("logfile", link.join("state"), ["log", "state file"]),
        ("pidfile", link.join("sock.lock"), ["lock file", "pidfile"]),
        ("pidfile", link.join("state.lock"), ["pidfile", "lock of the state file"]),
        ("statefile", state_dir.join("sock"), ["socket", "state file"]),
        ("pidfile", link.join("state.bad"), ["pidfile", "copy of a damaged state file"]),
    ] {
        let option = format!("--{option}={}", file.display());
        let mut watchman = command(dir.path());
        watchman.args([&option, "--foreground"]);
        let error = Outcome::of(&mut watchman).stderr;
        let [one, other] = what;
        let expected = format!("can't be both the {one} and the {other} of the daemon");
        assert!(error.contains(&expected), "{option}: {error}");
        assert_eq!(fs::read(state_dir.join("state")).expect("file read"), saved);
    }
    answer(dir.path(), &["start"]);
    assert_untouched(&dir, &root, &saved);
}

#[test]
fn two_daemons_never_share_a_state_file() {
    let (dir, root, saved) = users_daemon();
    let place = temp_root();
    let other = temp_root();
    let option = format!("--sockname={}", place.join("sock").display());
    let second = |args: &[&str]| {
        let mut command = command(dir.path());
        command.arg(&option).args(args);
        command
    };
    let refused = Outcome::of_failure(&mut second(&["--foreground"]), 1);
    let owner = format!("belongs to another daemon (process {})", daemon_pid(dir.path()));
    for expected in [&*owner, "--statefile", "--no-save-state"] {
        assert!(refused.contains(expected), "{refused}");
    }
    assert_untouched(&dir, &root, &saved);

    let start_second = |args: &[&str]| {
        start_in_foreground(second(args).arg("--foreground"), || second(&["version"]))
    };
    let stop_second = |mut daemon: Child| {
        Outcome::of_success(&mut second(&["shutdown-server"]));
        let status = daemon.wait().expect("it is a child");
        assert!(status.success(), "{status}");
    };
    let own_state = format!("--statefile={}", place.join("state").display());
    for own in ["--no-save-state", &own_state] {
        let daemon = start_second(&[own]);
        let watched = Outcome::of_success(second(&["watch"]).arg(&*other));
        assert_eq!(parse::<Value>(&watched)["watch"], json!(*other), "{own}");
        let list: Value = parse(&Outcome::of_success(&mut second(&["watch-list"])));
        assert_eq!(list["roots"], json!([*other]), "{own}");
        stop_second(daemon);
        assert_untouched(&dir, &root, &saved);
    }
    answer(dir.path(), &["stop"]);
    let daemon = start_second(&[]);
    let list: Value = parse(&Outcome::of_success(&mut second(&["watch-list"])));
    assert_eq!(list["roots"], json!([*root]), "nobody else has the file now");
    stop_second(daemon);
}

#[test]
fn a_daemon_that_cant_save_still_starts() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.arg("--statefile=/no such directory/state");
    let daemon = Daemon::start_with(dir, command);
    let root = temp_root();
    let watched = Outcome::of_success(daemon.tool().arg("watch").arg(&*root));
    let watched: Value = parse(&watched);
    let warning = watched["warning"].as_str().expect("there is a warning");
    assert!(warning.contains("can't be saved to /no such directory/state"), "{warning}");
}

#[test]
fn a_started_daemon_only_keeps_the_variables_that_it_needs() {
    let dir = ToolDir::new();
    let mut start = watchgoose(dir.path());
    start.env("GIT_DIR", "/somewhere/.git").env("UNKNOWN_TO_WATCHGOOSE", "1");
    start.env("LC_TIME", "C").env("https_proxy", "http://localhost:1");
    start.env("XDG_CONFIG_HOME", dir.path().join("config"));
    start.env("SSH_AUTH_SOCK", dir.path().join("agent"));
    start.env("JJ_CONFIG", dir.path().join("jj.toml"));
    output(start.arg("start"));
    let environment = format!("/proc/{}/environ", daemon_pid(dir.path()));
    let environment = fs::read(environment).expect("the daemon runs");
    let names = environment.split(|byte| *byte == 0).filter_map(|variable| {
        str::from_utf8(variable.split(|byte| *byte == b'=').next()?).ok()
    });
    let names: BTreeSet<&str> = names.collect();
    for kept in [
        "PATH",
        "HOME",
        "USER",
        "LC_TIME",
        "https_proxy",
        "XDG_CONFIG_HOME",
        "SSH_AUTH_SOCK",
        "JJ_CONFIG",
    ] {
        assert!(names.contains(kept), "{kept}: {names:?}");
    }
    for dropped in ["GIT_DIR", "UNKNOWN_TO_WATCHGOOSE", "WATCHMAN_CONFIG_FILE"] {
        assert!(!names.contains(dropped), "{dropped}: {names:?}");
    }
}
