// SPDX-License-Identifier: MPL-2.0

use super::{answer, parse, start_in_foreground};
use crate::harness::{terminal::in_terminal, *};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};
use tempfile::TempDir;
use watchgoose_types::daemon_status::DaemonStatus;

fn installed() -> TempPath {
    let dir = temp_root();
    fs::copy(BINARY, dir.join("watchgoose")).expect("program copied");
    symlink("watchgoose", dir.join("watchman")).expect("symlink created");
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
    let dir = ToolDir::started();
    let watchman = |args: &[&str]| {
        Outcome::of_success(run_as(&bin.join("watchman"), &[], dir.path()).args(args))
    };
    assert_eq!(watchman(&[]), "", "it only connects");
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
    let copy = |name: &str| {
        let program = bin.join(format!("only-{name}")).join(name);
        fs::create_dir(program.parent().expect("it has a parent")).expect("created");
        fs::copy(BINARY, &program).expect("program copied");
        program
    };
    for name in ["watchman", "watchman.exe"] {
        let dir = TempDir::new().expect("directory created");
        let command = run_as(&copy(name), &[], dir.path());
        Daemon::start_with(dir, command).stop();
    }
    for name in ["watchgoose", "other"] {
        let dir = ToolDir::new();
        let mut command = run_as(&copy(name), &[], dir.path());
        let answer: Value =
            parse(&Outcome::of_success(command.args(["--json", "start"])));
        let expected = json!({"socket": socket(dir.path()), "is_new": true});
        assert_eq!(answer, expected, "{name}");
    }
}

#[test]
fn a_service_manager_can_use_both_command_lines() {
    for args in [&["start", "--foreground"][..], &["watchman", "--foreground"]] {
        let dir = ToolDir::new();
        let mut command = run_as(Path::new(BINARY), args, dir.path());
        let mut daemon = start_in_foreground(&mut command, || {
            let mut list = watchgoose(dir.path());
            list.arg("list");
            list
        });
        assert_eq!(answer(dir.path(), &["stop"]), json!({"was_running": true}));
        let status = daemon.wait().expect("it is a child");
        assert!(status.success(), "{args:?}: {status}");
    }
}

#[test]
fn only_a_daemon_in_the_foreground_takes_its_options() {
    let dir = ToolDir::new();
    for option in [
        "--logfile=/log",
        "--log-level=1",
        "--pidfile=/pid",
        "--statefile=/state",
        "--no-save-state",
        "--test-own-files-period=1",
    ] {
        let error =
            Outcome::of_failure(watchgoose(dir.path()).args(["start", option]), 2);
        assert!(error.contains("--foreground"), "{option}: {error}");
    }
    for gone in ["daemon", "--foreground"] {
        Outcome::of_failure(watchgoose(dir.path()).arg(gone), 2);
    }
    assert!(!socket(dir.path()).exists());
}

#[test]
fn a_daemon_in_the_foreground_takes_no_command() {
    let dir = ToolDir::new();
    for args in [&["--foreground", "version"][..], &["-f", "-j"]] {
        let error = Outcome::of_failure(command(dir.path()).args(args), 1);
        assert!(error.contains("so leave out the command"), "{args:?}: {error}");
    }
    assert!(!socket(dir.path()).exists());
}

#[test]
fn a_mistake_says_what_to_type_instead() {
    let dir = ToolDir::new();
    let mistake =
        |args: &[&str]| Outcome::of_failure(watchgoose(dir.path()).args(args), 2);
    let of_watchman = mistake(&["watch-project", "/tmp"]);
    assert!(
        of_watchman.contains("  watchgoose watchman watch-project\n"),
        "{of_watchman}"
    );
    let typo = mistake(&["root-statsu"]);
    assert!(typo.contains("'root-status'"), "{typo}");
    for args in
        [&["--no-spawn", "get-sockname"][..], &["-j"], &["root-status", "--pretty"]]
    {
        let option = mistake(args);
        assert!(option.contains("start with `watchgoose watchman`"), "{option}");
    }
    let of_daemon = mistake(&["start", "--foreground", "--log-level=abc"]);
    assert!(of_daemon.contains("'abc' for '--log-level"), "{of_daemon}");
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
