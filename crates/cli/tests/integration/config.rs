// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("the messages are UTF-8")
}

fn log(dir: &Path) -> String {
    output(command(dir).args(["--no-spawn", "shutdown-server"]));
    fs::read_to_string(state_dir(dir).join("log")).expect("log read")
}

#[test]
fn nothing_starts_with_a_broken_config() {
    let dir = ToolDir::new();
    write_config(dir.path(), "settle = 20");
    let expected = format!(
        "{}:1: `settle` must be a string with a number and a unit, for example \
         `settle = \"20ms\"`\n\n    settle = 20\n",
        config_file(dir.path()).display()
    );
    for args in [&["watch-list"][..], &["--foreground"], &["--no-spawn", "version"]] {
        let output = command(dir.path()).args(args).output().expect("the tool runs");
        assert!(!output.status.success(), "{args:?}");
        assert!(stderr(&output).ends_with(&expected), "{args:?}: {}", stderr(&output));
    }
    assert!(!socket(dir.path()).exists(), "no daemon was started");
}

#[test]
fn a_running_daemon_can_be_used_with_a_broken_config() {
    let daemon = Daemon::start();
    write_config(daemon.dir.path(), "ignore_dirs = []");
    let output = output(daemon.tool().arg("watch-list"));
    let stderr = stderr(&output);
    assert!(stderr.contains("the daemon that is running keeps its settings"), "{stderr}");
    assert!(stderr.contains("Names have hyphens here: `ignore-dirs`"), "{stderr}");
}

#[test]
fn settings_in_watchmans_file_arent_lost_without_a_word() {
    let dir = ToolDir::new();
    let old = dir.path().join(".watchman.json");
    fs::write(&old, r#"{"root_restrict_files": [".git"]}"#).expect("file written");
    let expected = format!("watchy doesn't read {} any more", old.display());
    let first = output(command(dir.path()).arg("version"));
    assert!(stderr(&first).contains(&expected), "{}", stderr(&first));
    let second = output(command(dir.path()).arg("version"));
    assert_eq!(stderr(&second), "");
    let log = log(dir.path());
    assert_eq!(log.matches(&expected).count(), 1, "{log}");
}

#[test]
fn a_daemon_with_another_config_file_is_noticed() {
    let dir = ToolDir::new();
    let other = dir.path().join("other.toml");
    fs::write(&other, "ignore-dirs = ['target']").expect("file written");
    let option = format!("--config-file={}", other.display());
    let first = output(command(dir.path()).args([&option, "get-sockname"]));
    assert_eq!(stderr(&first), "");
    let answer: Value = serde_json::from_slice(&first.stdout).expect("it is JSON");
    assert_eq!(answer["watchy_config"], json!(other), "{answer}");

    let second = output(command(dir.path()).arg("watch-list"));
    let warning = stderr(&second);
    let default = config_file(dir.path());
    for expected in [
        format!("the daemon has its settings from {}", other.display()),
        format!("in {}", default.display()),
        "watchy stop".to_owned(),
        format!("`watchy start --config-file {}`", default.display()),
    ] {
        assert!(warning.contains(&expected), "{expected}: {warning}");
    }

    fs::remove_file(&other).expect("file removed");
    fs::remove_file(&default).expect("file removed");
    let third = output(command(dir.path()).arg("watch-list"));
    assert_eq!(stderr(&third), "");
    let log = log(dir.path());
    let expected = format!("the settings are from {}", other.display());
    assert!(log.contains(&expected), "{log}");
}

#[test]
fn a_low_priority_is_only_a_warning() {
    let dir = ToolDir::new();
    let mut nice = Command::new("nice");
    nice.args(["-n", "5"]);
    output(run_with(nice, &command(dir.path())).arg("version"));
    let log = log(dir.path());
    assert!(log.contains("the daemon runs at a low priority"), "{log}");
}

#[test]
fn the_user_can_name_a_program_that_starts_the_daemon() {
    let dir = ToolDir::new();
    let program = dir.path().join("start");
    fs::write(&program, "#!/bin/sh\necho \"$@\" > \"$HOME/args\"\nexit 7\n")
        .expect("file written");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).expect("mode set");
    write_config(dir.path(), &format!("start-daemon-with = {}", json!(program)));
    let output = command(dir.path()).arg("version").output().expect("the tool runs");
    assert!(!output.status.success());
    let stderr = stderr(&output);
    let expected = format!("{}: exited with status 7", program.display());
    assert!(stderr.contains(&expected), "{stderr}");
    let args = fs::read_to_string(dir.path().join("args")).expect("the program ran");
    for expected in [
        format!("--unix-listener-path={}", socket(dir.path()).display()),
        format!("--config-file={}", config_file(dir.path()).display()),
    ] {
        assert!(args.contains(&expected), "{args}");
    }
}
