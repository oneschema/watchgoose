// SPDX-License-Identifier: MPL-2.0

use super::parse;
use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs::{self},
    os::unix::fs::symlink,
    path::Path,
    process::Command,
};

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
fn a_mistake_says_what_to_type_instead() {
    let dir = ToolDir::new();
    let mistake = |args: &[&str]| Outcome::of_failure(watchy(dir.path()).args(args), 2);
    let typo = mistake(&["strat"]);
    assert!(typo.contains("'start'"), "{typo}");
    for args in [&["--no-spawn", "get-sockname"][..], &["-j"], &["start", "--pretty"]] {
        let option = mistake(args);
        assert!(option.contains("start with `watchy watchman`"), "{option}");
    }
    for args in [&["--foreground", "--log-level=abc"][..], &["--log-level=abc", "-f"]] {
        let of_daemon = Outcome::of_failure(watchy(dir.path()).args(args), 1);
        assert!(of_daemon.contains("'abc' for '--log-level"), "{of_daemon}");
    }
    let of_watch = mistake(&["start", "-f"]);
    assert!(of_watch.contains("'-f'"), "{of_watch}");
    let unknown = mistake(&["--no-such-option"]);
    assert!(!unknown.contains("Watchman"), "{unknown}");
    let too_late = mistake(&["--json", "watchman", "get-sockname"]);
    let too_late: Value = parse(&too_late);
    let error = too_late["error"].as_str().expect("there is an error");
    assert!(error.contains("has to be the first argument"), "{error}");
    assert!(!socket(dir.path()).exists());
}
