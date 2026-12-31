// SPDX-License-Identifier: MPL-2.0

use super::{answer, parse};
use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs::File,
    os::unix::{fs::symlink, net::UnixListener},
    thread,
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
    let text = Outcome::of_success(watchy(dir.path()).arg("socket"));
    assert_eq!(text, format!("{}\n", path.display()));
    answer(dir.path(), &["start"]);
    assert_eq!(answer(dir.path(), &["socket"]), named);
}

#[test]
fn a_relative_socket_is_in_the_current_directory() {
    let daemon = Daemon::start();
    let mut command = watchy(daemon.dir.path());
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
            let mut start = watchy(dir.path());
            Outcome::of(start.arg("--socket").arg(&socket).arg("start"))
        });
        drop(listener.accept().expect("the tool connects"));
        start.join().expect("the tool ends")
    });
    assert_eq!((failed.code, &*failed.stdout), (Some(1), ""), "{}", failed.stderr);
}

#[test]
fn a_daemon_doesnt_use_one_file_for_two_things() {
    let dir = ToolDir::new();
    let state_dir = create_state_dir(dir.path());
    let link = dir.path().join("link");
    symlink(&state_dir, &link).expect("symlink created");
    for (option, file, what) in [
        ("pidfile", state_dir.join("state"), ["pidfile", "state file"]),
        ("logfile", link.join("state"), ["log", "state file"]),
        ("pidfile", link.join("sock.lock"), ["lock file", "pidfile"]),
        ("statefile", state_dir.join("sock"), ["socket", "state file"]),
    ] {
        let option = format!("--{option}={}", file.display());
        let mut watchman = command(dir.path());
        watchman.args([&option, "--foreground"]);
        let error = Outcome::of(&mut watchman).stderr;
        let [one, other] = what;
        let expected = format!("can't be both the {one} and the {other} of the daemon");
        assert!(error.contains(&expected), "{option}: {error}");
    }
}
