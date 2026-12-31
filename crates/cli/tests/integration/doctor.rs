// SPDX-License-Identifier: MPL-2.0

use crate::harness::{terminal::words, *};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{fs::symlink, net::UnixListener},
    path::{Path, PathBuf},
    process::Command,
};

const WATCHES: &str = "proc/sys/fs/inotify/max_user_watches";

struct Patient {
    dir: ToolDir,
    bin: TempPath,
    system: TempPath,
}

impl Patient {
    fn new() -> Self {
        let this = Self { dir: ToolDir::new(), bin: temp_root(), system: temp_root() };
        symlink(BINARY, this.bin.join("watchy")).expect("symlink created");
        symlink(BINARY, this.bin.join("watchman")).expect("symlink created");
        for directory in ["etc/sysctl.d", "proc/sys/fs/inotify"] {
            fs::create_dir_all(this.system.join(directory)).expect("directories created");
        }
        for (limit, value) in
            [(WATCHES, 1000), ("proc/sys/fs/inotify/max_user_instances", 128)]
        {
            fs::write(this.system.join(limit), format!("{value}\n"))
                .expect("file written");
        }
        this
    }

    fn watchy(&self) -> Command {
        let mut command = watchy(self.dir.path());
        command.env("PATH", &self.bin.path);
        command
    }

    fn doctor(&self, args: &[&str]) -> Command {
        let mut command = self.watchy();
        command.arg("doctor").arg("--test-system-root").arg(&self.system.path).args(args);
        command
    }

    fn show_process(&self, id: u32) {
        let process = self.system.join("proc").join(id.to_string());
        symlink(format!("/proc/{id}"), process).expect("symlink created");
    }

    fn files(&self) -> Vec<(PathBuf, Option<Vec<u8>>)> {
        let mut files = Vec::new();
        let mut waiting = vec![
            self.dir.path().to_owned(),
            self.system.path.clone(),
            self.bin.path.clone(),
        ];
        while let Some(path) = waiting.pop() {
            if path.is_dir() && !path.is_symlink() {
                let entries = fs::read_dir(&path).expect("directory read");
                waiting.extend(entries.map(|entry| entry.expect("entry read").path()));
                files.push((path, None));
            } else {
                let contents = fs::read(&path).ok();
                files.push((path, contents));
            }
        }
        files.sort();
        files
    }
}

impl Outcome {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).expect("it is JSON")
    }

    fn check(&self, name: &str) -> Value {
        let answer = self.json();
        let mut checks = answer["checks"].as_array().expect("there is a list").iter();
        let check = checks.find(|check| check["check"] == name);
        check.expect("the check is there").clone()
    }
}

fn troubles(patient: &Patient) -> Vec<(String, String)> {
    let outcome = Outcome::of(&mut patient.doctor(&["--json"]));
    let answer = outcome.json();
    let checks = answer["checks"].as_array().expect("there is a list");
    let text = |value: &Value| value.as_str().expect("it is a text").to_owned();
    let found: Vec<_> = checks
        .iter()
        .map(|check| (text(&check["check"]), text(&check["result"])))
        .filter(|(_, result)| result != "fine")
        .collect();
    let is_well = found.iter().all(|(_, result)| result == "note");
    assert_eq!(outcome.code, Some(i32::from(!is_well)), "{answer}");
    found
}

fn found(check: &str, result: &str) -> Vec<(String, String)> {
    vec![(check.to_owned(), result.to_owned())]
}

#[test]
fn a_healthy_system_gets_one_line_and_nothing_changes() {
    let patient = Patient::new();
    let before = patient.files();
    let without_daemon = Outcome::of(&mut patient.doctor(&[]));
    assert_eq!(without_daemon.code, Some(0), "{}", without_daemon.stdout);
    assert!(without_daemon.stdout.starts_with("✓ These checks found no problems"));
    assert_eq!(without_daemon.stdout.lines().count(), 1, "{}", without_daemon.stdout);
    assert_eq!(patient.files(), before);

    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let with_daemon = Outcome::of(&mut patient.doctor(&[]));
    assert_eq!((with_daemon.code, with_daemon.stderr.as_str()), (Some(0), ""));
    assert_eq!(with_daemon.stdout.lines().count(), 1, "{}", with_daemon.stdout);
}

#[test]
fn a_saved_watch_that_didnt_return_is_reported_until_it_is_watched_again() {
    let patient = Patient::new();
    let above = temp_root();
    let root = above.join("p");
    fs::create_dir(&root).expect("directory created");
    output(patient.watchy().arg("start"));
    let mut client = Client::connect(&socket(patient.dir.path()));
    client.send(&json!(["watch", root]));
    client.send(&json!(["trigger", root, {"name": "t", "command": ["true"]}]));
    drop(client);
    assert_eq!(troubles(&patient), []);

    output(patient.watchy().arg("stop"));
    assert_eq!(troubles(&patient), found("daemon", "note"));
    let config = root.join(".watchmanconfig");
    fs::write(&config, r#"{"ignore_vcs": 1}"#).expect("file written");
    output(patient.watchy().arg("start"));
    let missing = || found("directories", "warning");
    assert_eq!(troubles(&patient), missing());

    fs::write(&config, "{}").expect("file written");
    assert_eq!(troubles(&patient), missing(), "the daemon doesn't try again by itself");
    let watch = |path: &Path| {
        output(command(patient.dir.path()).arg("watch").arg(path));
    };
    watch(&above);
    assert_eq!(
        troubles(&patient),
        missing(),
        "a watch of the directory above isn't enough"
    );
    watch(&root);
    assert_eq!(troubles(&patient), []);
}

#[test]
fn a_state_file_that_is_gone_is_reported_until_the_daemon_writes_it_again() {
    let patient = Patient::new();
    let first = temp_root();
    output(patient.watchy().arg("watch").arg(&*first));
    assert_eq!(troubles(&patient), []);
    fs::remove_file(state_dir(patient.dir.path()).join("state")).expect("file removed");
    assert_eq!(troubles(&patient), found("saved_watches", "warning"));
    let second = temp_root();
    output(patient.watchy().arg("watch").arg(&*second));
    assert_eq!(troubles(&patient), []);
}

#[test]
fn settings_that_no_daemon_can_start_with_are_a_problem_without_a_daemon_too() {
    let patient = Patient::new();
    write_config(patient.dir.path(), "start-daemon-with = '/no/such/program'");
    assert_eq!(troubles(&patient), found("settings", "problem"));
    let failed = Outcome::of(patient.watchy().arg("start"));
    assert_eq!(failed.code, Some(1), "{}", failed.stderr);
}

#[test]
fn a_daemon_that_doesnt_answer_doesnt_hold_up_the_doctor() {
    let patient = Patient::new();
    create_state_dir(patient.dir.path());
    let _listener =
        UnixListener::bind(socket(patient.dir.path())).expect("socket created");
    // <llm-prose>
    // We omit `--test-system-root` so `doctor` uses its real limits. The other checks
    // then inspect this machine, so we check only `daemon`.
    // </llm-prose>
    let outcome = Outcome::of(patient.watchy().args(["doctor", "--json"]));
    assert_eq!(outcome.check("daemon")["result"], json!("problem"), "{}", outcome.stdout);
}

fn other_build() -> Vec<u8> {
    let mut contents = fs::read(BINARY).expect("the program can be read");
    contents.push(0);
    contents
}

#[test]
fn doctor_runs_no_other_program_to_find_out_what_it_is() {
    let patient = Patient::new();
    let watchman = patient.bin.join("watchman");
    let script = format!("#!/bin/sh\n: > {}/ran\n", patient.dir.path().display());
    for (contents, expected) in [
        (other_build(), found("watchman", "warning")),
        (b"\x7fELF get-sockname".to_vec(), found("watchman", "note")),
        (b"\x7fELF something else".to_vec(), found("watchman", "note")),
        (script.into_bytes(), found("watchman", "note")),
        (Vec::new(), found("watchman", "note")),
    ] {
        fs::remove_file(&watchman).expect("file removed");
        fs::write(&watchman, contents).expect("file written");
        set_mode(&watchman, 0o700);
        let before = patient.files();
        assert_eq!(troubles(&patient), expected);
        assert!(patient.files() == before, "doctor only reads");
    }
    fs::remove_file(&watchman).expect("file removed");
    assert_eq!(troubles(&patient), found("watchman", "note"));
}

#[test]
fn a_watchman_that_is_the_other_watchy_is_only_reported_once() {
    let patient = Patient::new();
    let watchy = patient.bin.join("watchy");
    fs::remove_file(&watchy).expect("file removed");
    fs::write(&watchy, other_build()).expect("file written");
    set_mode(&watchy, 0o700);
    fs::remove_file(patient.bin.join("watchman")).expect("file removed");
    symlink("watchy", patient.bin.join("watchman")).expect("symlink created");
    assert_eq!(troubles(&patient), found("programs", "warning"));
    let text = Outcome::of(&mut patient.doctor(&[])).stdout;
    assert!(words(&text).join(" ").contains("are different builds"), "{text}");
}

#[test]
fn a_wrapper_script_is_no_problem() {
    let patient = Patient::new();
    let watchy = patient.bin.join("watchy");
    fs::remove_file(&watchy).expect("file removed");
    fs::write(&watchy, format!("#!/bin/sh\nexec {BINARY} \"$@\"\n"))
        .expect("file written");
    set_mode(&watchy, 0o700);
    assert_eq!(troubles(&patient), found("programs", "note"));
}

#[test]
fn a_daemon_with_its_own_socket_is_only_information() {
    let patient = Patient::new();
    let other = Daemon::start();
    let id = other.child.id();
    patient.show_process(id);
    assert_eq!(troubles(&patient), found("other_daemons", "note"));
    let note = Outcome::of(&mut patient.doctor(&["--json"])).check("other_daemons");
    assert_eq!(note["subject"], json!({"directory": null, "process_id": id}));
    let line = format!("watchy --socket {} stop", socket(other.dir.path()).display());
    assert_eq!(note["fix"]["commands"], json!([{"line": line}]));
    other.connect().send(&json!(["version"]));
}

#[test]
fn a_directory_in_the_json_is_the_same_as_in_list() {
    let patient = Patient::new();
    let dir = temp_root();
    let root = dir.join("a`b");
    fs::create_dir(&root).expect("directory created");
    fs::write(root.join(".watchmanconfig"), r#"{"x`. Run `evil": 1}"#)
        .expect("file written");
    output(patient.watchy().arg("watch").arg(&root));
    let settings =
        Outcome::of(&mut patient.doctor(&["--json"])).check("project_settings");
    assert_eq!(settings["subject"]["directory"], json!(root));
    let what = settings["what"].as_str().expect("it is a text");
    assert!(!what.contains("x`. Run `evil"), "it isn't our advice: {what}");
}

#[test]
fn verbose_lists_what_is_fine() {
    let patient = Patient::new();
    let text = Outcome::of(&mut patient.doctor(&["--verbose"])).stdout;
    assert!(text.lines().count() > 8 && text.contains("Saved watches: "), "{text}");
}

#[test]
fn the_daemons_files_are_checked() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    output(patient.watchy().arg("stop"));
    assert_eq!(troubles(&patient), []);
    let state_dir = state_dir(patient.dir.path());

    set_mode(&state_dir, 0o755);
    assert_eq!(troubles(&patient), found("state_directory", "warning"));
    set_mode(&state_dir, 0o777);
    assert_eq!(troubles(&patient), found("state_directory", "problem"));
    set_mode(&state_dir, 0o700);

    let state = state_dir.join("state");
    let saved = fs::read(&state).expect("file read");
    fs::write(&state, &saved[..saved.len() - 1]).expect("file written");
    let both = [
        ("saved_watches".to_owned(), "problem".to_owned()),
        ("directories".to_owned(), "unknown".to_owned()),
    ];
    assert_eq!(troubles(&patient), both);
    fs::write(&state, saved).expect("file written");

    fs::remove_dir(&root.path).expect("directory removed");
    assert_eq!(troubles(&patient), found("directories", "problem"));
    fs::create_dir(&root.path).expect("directory created");
}

#[test]
fn a_project_is_checked_with_and_without_a_daemon() {
    let patient = Patient::new();
    let root = temp_root();
    output(patient.watchy().arg("watch").arg(&*root));
    let config = root.join(".watchmanconfig");
    let write = |text: &str| fs::write(&config, text).expect("file written");
    write(r#"{"settle": 30}"#);
    assert_eq!(
        troubles(&patient),
        found("project_settings", "warning"),
        "it has changed"
    );
    write("{");
    assert_eq!(troubles(&patient), found("project_settings", "problem"));
    output(patient.watchy().arg("stop"));
    for (text, result) in [
        ("{", "problem"),
        (r#"{"settle": "x"}"#, "problem"),
        (r#"{"ignore_dirs": [""]}"#, "warning"),
        (r#"{"ignore-dirs": ["x"]}"#, "note"),
    ] {
        write(text);
        assert_eq!(troubles(&patient), found("project_settings", result), "{text}");
    }
    write(r#"{"settle": 30}"#);
    assert_eq!(troubles(&patient), []);
}

pub fn doctor_for_terminal(command: &mut Command, system: &Path) {
    for directory in ["etc/sysctl.d", "proc/sys/fs/inotify"] {
        fs::create_dir_all(system.join(directory)).expect("directories created");
    }
    command.arg("doctor").arg("--test-system-root").arg(system).env("PATH", "/none");
}
