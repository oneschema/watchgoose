// SPDX-License-Identifier: MPL-2.0

use super::{answer, parse};
use crate::harness::{terminal::in_terminal, *};
use serde_json::{Value, json};
use std::{
    fs::{self},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};
use watchy_types::daemon_status::DaemonStatus;

fn installed() -> TempPath {
    let dir = temp_root();
    fs::copy(BINARY, dir.join("watchy")).expect("program copied");
    symlink("watchy", dir.join("watchman")).expect("symlink created");
    dir
}

fn run_as(program: &Path, first_args: &[&str], dir: &Path) -> Command {
    let mut command = Command::new(program);
    command.args(first_args);
    use_directory(&mut command, dir);
    command
}

#[test]
fn a_symlink_called_watchman_is_watchman() {
    let bin = installed();
    let dir = ToolDir::new();
    let watchman = |args: &[&str]| {
        Outcome::of_success(run_as(&bin.join("watchman"), &[], dir.path()).args(args))
    };
    assert_eq!(watchman(&[]), "", "it only starts the daemon");
    let answer: Value = parse(&watchman(&["get-sockname"]));
    assert_eq!(answer["sockname"], json!(socket(dir.path())), "{answer}");
    let version = Outcome::of_success(command(dir.path()).arg("--version"));
    assert_eq!(watchman(&["--version"]), version);
    let status = watchman(&["daemon-status"]);
    parse::<DaemonStatus>(&status);
    let (is_success, status) =
        in_terminal(run_as(&bin.join("watchman"), &[], dir.path()).arg("daemon-status"));
    assert!(is_success);
    serde_json::from_str::<DaemonStatus>(&status).expect("it is JSON in a terminal too");
}

#[test]
fn a_daemon_starts_whatever_the_program_is_called() {
    let bin = installed();
    for name in ["watchman", "watchman.exe", "watchy", "other"] {
        let program = bin.join(format!("only-{name}")).join(name);
        fs::create_dir(program.parent().expect("it has a parent")).expect("created");
        fs::copy(BINARY, &program).expect("program copied");
        let dir = ToolDir::new();
        let first_args: &[&str] =
            if name.starts_with("watchman") { &[] } else { &["watchman"] };
        let mut command = run_as(&program, first_args, dir.path());
        let answer: Value = parse(&Outcome::of_success(command.arg("get-sockname")));
        assert_eq!(answer["sockname"], json!(socket(dir.path())), "{name}");
    }
}

#[test]
fn a_program_that_starts_the_daemon_can_use_the_old_and_the_new_way() {
    for start in ["--foreground \"$@\"", "\"$@\" --foreground", "daemon \"$@\""] {
        let dir = ToolDir::new();
        let program = dir.path().join("start");
        let script = format!("#!/bin/sh\nexec '{BINARY}' {start} &\n");
        fs::write(&program, script).expect("file written");
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))
            .expect("mode set");
        write_config(dir.path(), &format!("start-daemon-with = {}", json!(program)));
        let started = answer(dir.path(), &["start"]);
        let expected = json!({"socket": socket(dir.path()), "is_new": null});
        assert_eq!(started, expected, "{start}");
        answer(dir.path(), &["stop"]);
        let answer = Outcome::of_success(command(dir.path()).arg("get-sockname"));
        let answer: Value = parse(&answer);
        assert_eq!(answer["sockname"], json!(socket(dir.path())), "{start}");
    }
}

#[test]
fn a_mistake_says_what_to_type_instead() {
    let dir = ToolDir::new();
    let mistake = |args: &[&str]| Outcome::of_failure(watchy(dir.path()).args(args), 2);
    let of_watchman = mistake(&["watch-project", "/tmp"]);
    assert!(of_watchman.contains("  watchy watchman watch-project\n"), "{of_watchman}");
    let typo = mistake(&["root-statsu"]);
    assert!(typo.contains("'root-status'"), "{typo}");
    for args in
        [&["--no-spawn", "get-sockname"][..], &["-j"], &["root-status", "--pretty"]]
    {
        let option = mistake(args);
        assert!(option.contains("start with `watchy watchman`"), "{option}");
    }
    for args in [&["--foreground", "--log-level=abc"][..], &["--log-level=abc", "-f"]] {
        let of_daemon = Outcome::of_failure(watchy(dir.path()).args(args), 1);
        assert!(of_daemon.contains("'abc' for '--log-level"), "{of_daemon}");
    }
    let of_watch = mistake(&["watch", "-f"]);
    assert!(of_watch.contains("'-f'"), "{of_watch}");
    let unknown = mistake(&["--no-such-option"]);
    assert!(!unknown.contains("Watchman"), "{unknown}");
    let too_late = mistake(&["--json", "watchman", "get-sockname"]);
    let too_late: Value = parse(&too_late);
    let error = too_late["error"].as_str().expect("there is an error");
    assert!(error.contains("has to be the first argument"), "{error}");
    assert!(!socket(dir.path()).exists());
}
