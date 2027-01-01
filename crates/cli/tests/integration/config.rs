// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("the messages are UTF-8")
}

fn log(dir: &Path) -> String {
    output(command(dir).arg("shutdown-server"));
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
    for args in [&["start"][..], &["start", "--foreground"]] {
        let output = watchgoose(dir.path()).args(args).output().expect("the tool runs");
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
    assert!(stderr.contains("Did you mean `ignore-dirs`?"), "{stderr}");
}

#[test]
fn settings_in_watchmans_file_arent_lost_without_a_word() {
    let dir = ToolDir::new();
    let old = dir.path().join(".watchman.json");
    fs::write(&old, r#"{"root_restrict_files": [".git"]}"#).expect("file written");
    let expected = format!("watchgoose doesn't read {}, so ", old.display());
    let first = output(watchgoose(dir.path()).arg("start"));
    assert!(stderr(&first).contains(&expected), "{}", stderr(&first));
    let second = output(watchgoose(dir.path()).arg("start"));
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
    output(watchgoose(dir.path()).args([&option, "start"]));
    let first = output(command(dir.path()).args([&option, "get-sockname"]));
    assert_eq!(stderr(&first), "");
    let answer: Value = serde_json::from_slice(&first.stdout).expect("it is JSON");
    assert_eq!(answer["watchgoose_config"], json!(other), "{answer}");

    let second = output(command(dir.path()).arg("watch-list"));
    let warning = stderr(&second);
    let default = config_file(dir.path());
    for expected in [
        format!("the daemon has its settings from {}", other.display()),
        format!("in {}", default.display()),
        "watchgoose stop".to_owned(),
        format!("`watchgoose start --config-file {}`", default.display()),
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
    output(run_with(nice, &watchgoose(dir.path())).arg("start"));
    let log = log(dir.path());
    assert!(log.contains("the daemon runs at a low priority"), "{log}");
}

#[test]
fn a_setting_that_started_the_daemon_says_what_to_do_instead() {
    let dir = ToolDir::new();
    write_config(dir.path(), "start-daemon-with = '/usr/bin/start'");
    let error = Outcome::of_failure(watchgoose(dir.path()).arg("start"), 1);
    let expected = format!(
        "error: {}:1: `start-daemon-with` doesn't exist any more. Remove it, and let a service \
         manager run `watchgoose start --foreground` instead\n\n    \
         start-daemon-with = '/usr/bin/start'\n",
        config_file(dir.path()).display()
    );
    assert_eq!(error, expected);
}
