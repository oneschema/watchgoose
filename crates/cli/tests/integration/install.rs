// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::{Value, json};
#[cfg(windows)]
use std::ffi::OsString;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::{
    env::{consts::EXE_SUFFIX, join_paths},
    fs,
    path::{Path, PathBuf},
    process::Command,
};
#[cfg(windows)]
use std::{
    io::{BufRead, BufReader, Read},
    process::Stdio,
};
use tempfile::TempDir;

struct Computer {
    dir: TempDir,
}

impl Computer {
    fn new() -> Self {
        let this = Self { dir: TempDir::new().expect("directory created") };
        for name in ["first", "bin", "last"] {
            fs::create_dir(this.path(name)).expect("directory created");
        }
        fs::copy(BINARY, this.program("bin", "watchgoose")).expect("program copied");
        this
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn program(&self, dir: &str, name: &str) -> PathBuf {
        self.path(dir).join(format!("{name}{EXE_SUFFIX}"))
    }

    fn command<P: AsRef<Path>>(&self, program: P) -> Command {
        let path = ["first", "bin", "last"].map(|name| self.path(name));
        let mut command = Command::new(program.as_ref());
        command
            .env("PATH", join_paths(path).expect("there is no separator in them"))
            .env("HOME", self.dir.path());
        command
    }

    fn change(&self, action: &str, args: &[&str]) -> Command {
        let mut command = self.command(self.program("bin", "watchgoose"));
        command.args([action, "--no-service", "--json"]).args(args);
        command
    }

    fn assert_changes(&self, action: &str, args: &[&str], status: &str) {
        let answer = Outcome::of_success(&mut self.change(action, args));
        assert_eq!(parts(&answer), ["disabled", status], "{answer}");
        let answer: Value = serde_json::from_str(&answer).expect("it is JSON");
        let file = self.program("bin", "watchman");
        let file = file.to_str().expect("it is UTF-8").replace('\\', "/");
        let expected = json!({"status": status, "file": file, "reason": null});
        assert_eq!(answer["watchman"], expected);
    }

    fn refused(&self, action: &str, args: &[&str], reason: &str) -> String {
        let Outcome { code, stdout, stderr } =
            Outcome::of(&mut self.change(action, args));
        assert_eq!(code, Some(1), "{stderr}");
        assert_eq!(parts(&stdout), ["disabled", "failed"], "{stdout}");
        let answer: Value = serde_json::from_str(&stdout).expect("it is JSON");
        assert_eq!(answer["watchman"]["reason"], json!(reason), "{stderr}");
        stderr
    }
}

fn parts(answer: &str) -> [String; 2] {
    let answer: Value = serde_json::from_str(answer).expect("it is JSON");
    ["service", "watchman"]
        .map(|part| answer[part]["status"].as_str().expect("it is a text").to_owned())
}

fn write_program(path: &Path) {
    fs::write(path, "#!/bin/sh\n").expect("file written");
    #[cfg(unix)]
    set_mode(path, 0o700);
}

#[test]
fn clients_find_watchgoose_as_watchman_until_it_is_removed() {
    let computer = Computer::new();
    let mut bare = computer.command("watchgoose");
    let answer = Outcome::of_success(bare.args(["install", "--no-service", "--json"]));
    assert_eq!(parts(&answer), ["disabled", "installed"], "{answer}");
    computer.assert_changes("install", &[], "already_installed");

    let mut passed_through = computer.command(BINARY);
    let expected = Outcome::of_success(passed_through.args(["watchman", "--version"]));
    let version = Outcome::of_success(computer.command("watchman").arg("--version"));
    assert_eq!(version, expected);

    let mut uninstall = computer.change("uninstall", &[]);
    uninstall.env("PATH", "");
    let answer = Outcome::of_success(&mut uninstall);
    assert_eq!(parts(&answer), ["disabled", "removed"], "PATH doesn't matter here");
    assert!(!computer.program("bin", "watchman").exists());
    computer.assert_changes("uninstall", &[], "absent");
    assert!(computer.program("bin", "watchgoose").exists());
}

#[test]
fn a_service_that_fails_leaves_watchman_alone() {
    let computer = Computer::new();
    for (action, advice) in [("install", true), ("uninstall", false)] {
        // <llm-prose>
        // This option makes the service fail before calling the real service manager.
        // </llm-prose>
        let state = format!("--test-state-dir={}", computer.dir.path().display());
        let mut command = computer.command(computer.program("bin", "watchgoose"));
        let outcome = Outcome::of(command.args([action, "--json", &state]));
        assert_eq!(outcome.code, Some(1));
        assert_eq!(parts(&outcome.stdout), ["failed", "skipped"], "{}", outcome.stdout);
        assert!(outcome.stdout.contains("\"service_failed\""), "{}", outcome.stdout);
        assert!(outcome.stderr.contains("always uses the default socket"));
        let has_advice = outcome.stderr.contains("watchgoose install --no-service");
        assert_eq!(has_advice, advice, "{}", outcome.stderr);
        assert!(!computer.program("bin", "watchman").exists());
    }
}

#[test]
fn nothing_is_installed_if_watchman_cant_be() {
    let computer = Computer::new();
    write_program(&computer.program("last", "watchman"));
    // <llm-prose>
    // If the check didn't come first, this option would make the service fail before the
    // real service manager is called.
    // </llm-prose>
    let state = format!("--test-state-dir={}", computer.dir.path().display());
    let mut command = computer.command(computer.program("bin", "watchgoose"));
    let outcome = Outcome::of(command.args(["install", "--json", &state]));
    assert_eq!(outcome.code, Some(1));
    assert_eq!(parts(&outcome.stdout), ["skipped", "failed"], "{}", outcome.stdout);
    assert!(outcome.stdout.contains("\"other_watchman\""), "{}", outcome.stdout);
    for part in ["Nothing was changed", "`watchgoose install --no-watchman`"] {
        assert!(outcome.stderr.contains(part), "{}", outcome.stderr);
    }
    assert!(!computer.program("bin", "watchman").exists());
}

#[test]
fn a_watchman_of_ours_stays_valid() {
    let computer = Computer::new();
    computer.assert_changes("install", &[], "installed");
    write_program(&computer.program("last", "watchman"));
    computer.assert_changes("install", &[], "already_installed");
    write_program(&computer.program("first", "watchman"));
    computer.refused("install", &[], "not_first_in_path");
}

#[test]
fn a_directory_that_programs_dont_search_first_is_refused() {
    let computer = Computer::new();
    let elsewhere = computer.path("elsewhere");
    fs::create_dir(&elsewhere).expect("directory created");
    let dir = |path: &Path| format!("--watchman-dir={}", path.display());
    let error = computer.refused("install", &[&dir(&elsewhere)], "not_in_path");
    assert!(error.contains("isn't in PATH"), "{error}");
    let missing = computer.path("missing");
    for not_a_dir in [Path::new("bin"), &missing, &computer.program("bin", "watchgoose")]
    {
        let mut install = computer.change("install", &[&dir(not_a_dir)]);
        let error = Outcome::of_failure(&mut install, 2);
        assert!(error.contains("a directory that exists"), "{error}");
    }
    assert!(!missing.exists());

    let bin = dir(&computer.path("bin"));
    let earlier = computer.program("first", "watchman");
    write_program(&earlier);
    for args in [&[][..], &[&*bin]] {
        let error = computer.refused("install", args, "other_watchman");
        assert!(error.contains("left untouched"), "{error}");
    }
    fs::remove_file(&earlier).expect("file removed");

    write_program(&computer.program("last", "watchman"));
    computer.refused("install", &[], "other_watchman");
    assert_eq!(fs::read_dir(computer.path("bin")).expect("directory read").count(), 1);
    computer.assert_changes("install", &[&bin], "installed");
    computer.assert_changes("uninstall", &[&bin], "removed");
}

#[test]
fn a_file_that_exists_stays_as_it_is() {
    let computer = Computer::new();
    let file = computer.program("bin", "watchman");
    write_program(&file);
    for action in ["install", "uninstall"] {
        computer.refused(action, &[], "not_ours");
        assert_eq!(fs::read(&file).expect("file read"), b"#!/bin/sh\n");
    }
    assert_eq!(fs::read_dir(computer.path("bin")).expect("directory read").count(), 2);

    fs::remove_file(&file).expect("file removed");
    fs::create_dir(&file).expect("directory created");
    for action in ["install", "uninstall"] {
        computer.refused(action, &[], "not_ours");
        assert!(file.is_dir());
    }
}

#[cfg(unix)]
#[test]
fn a_symlink_to_something_else_stays_as_it_is() {
    let computer = Computer::new();
    let file = computer.path("bin/watchman");
    for target in [Path::new("/no/such/file"), Path::new("watchgoose"), Path::new(BINARY)]
    {
        symlink(target, &file).expect("symlink created");
        for action in ["install", "uninstall"] {
            computer.refused(action, &[], "not_ours");
            assert_eq!(fs::read_link(&file).expect("it is a symlink"), target);
        }
        fs::remove_file(&file).expect("symlink removed");
    }
}

#[cfg(unix)]
#[test]
fn a_directory_of_a_package_manager_is_only_used_by_name() {
    let computer = Computer::new();
    let nix = computer.path(".nix-profile");
    fs::create_dir(&nix).expect("directory created");
    fs::copy(BINARY, nix.join("watchgoose")).expect("program copied");
    let run = |args: &[&str]| {
        let mut command = computer.command(nix.join("watchgoose"));
        command.env("PATH", &nix).args(["install", "--no-service", "--json"]).args(args);
        command
    };
    let outcome = Outcome::of(&mut run(&[]));
    assert_eq!(outcome.code, Some(1));
    assert!(outcome.stdout.contains("\"package_directory\""), "{}", outcome.stdout);
    assert!(!nix.join("watchman").exists());
    let chosen = format!("--watchman-dir={}", nix.display());
    let answer = Outcome::of_success(&mut run(&[&chosen]));
    assert_eq!(parts(&answer), ["disabled", "installed"]);
}

#[cfg(unix)]
#[test]
fn the_symlink_survives_an_update_through_another_symlink() {
    let computer = Computer::new();
    let watchgoose = computer.path("bin/watchgoose");
    for version in ["1", "2"] {
        fs::create_dir(computer.path(version)).expect("directory created");
        fs::copy(BINARY, computer.path(version).join("watchgoose"))
            .expect("program copied");
    }
    let point_to = |version: &str| {
        fs::remove_file(&watchgoose).expect("file removed");
        symlink(computer.path(version).join("watchgoose"), &watchgoose)
            .expect("symlink created");
    };
    point_to("1");
    computer.assert_changes("install", &[], "installed");
    assert_eq!(
        fs::read_link(computer.path("bin/watchman")).expect("a symlink"),
        watchgoose
    );
    point_to("2");
    fs::remove_dir_all(computer.path("1")).expect("directory deleted");
    Outcome::of_success(computer.command("watchman").arg("--version"));
    computer.assert_changes("install", &[], "already_installed");
    computer.assert_changes("uninstall", &[], "removed");
}

#[cfg(unix)]
#[test]
fn a_file_that_cant_be_created_is_a_failure() {
    let computer = Computer::new();
    set_mode(&computer.path("bin"), 0o500);
    let error = computer.refused("install", &[], "cannot_create");
    set_mode(&computer.path("bin"), 0o700);
    assert!(error.contains("can't create"), "{error}");
    assert!(!computer.program("bin", "watchman").exists());
}

#[cfg(windows)]
#[test]
fn the_starter_is_ours_however_the_path_is_written() {
    let computer = Computer::new();
    let watchgoose = computer.program("bin", "watchgoose");
    let uppercase = watchgoose.with_file_name("WATCHGOOSE.EXE");
    let mut verbatim = OsString::from(r"\\?\");
    verbatim.push(&watchgoose);
    for other in [uppercase, verbatim.into()] {
        computer.assert_changes("install", &[], "installed");
        for (action, status) in
            [("install", "already_installed"), ("uninstall", "removed")]
        {
            let mut command = computer.command(&other);
            let answer =
                Outcome::of_success(command.args([action, "--no-service", "--json"]));
            assert_eq!(
                parts(&answer),
                ["disabled", status],
                "{}: {answer}",
                other.display()
            );
        }
        assert!(watchgoose.exists());
    }
}

#[cfg(windows)]
#[test]
fn a_copy_isnt_ours() {
    let computer = Computer::new();
    let file = computer.program("bin", "watchman");
    fs::copy(BINARY, &file).expect("program copied");
    for action in ["install", "uninstall"] {
        computer.refused(action, &[], "not_ours");
        assert!(!file.is_symlink());
        assert!(file.exists());
    }
}

#[cfg(windows)]
#[test]
fn the_starter_passes_on_arguments_input_and_exit_code() {
    let computer = Computer::new();
    computer.assert_changes("install", &[], "installed");
    let file = |name: &str| computer.program("bin", name);

    let odd = [r#"a "quoted" one"#, r"ends with \", "", "ä%PATH%"];
    let run = |program: &Path, first: &[&str]| {
        let mut command = computer.command(program);
        let outcome = Outcome::of(command.args(first).arg("--no-spawn").args(odd));
        (outcome.code, outcome.stdout, outcome.stderr)
    };
    let direct = run(&file("watchgoose"), &["watchman"]);
    assert_ne!(direct.0, Some(0));
    assert_eq!(run(&file("watchman"), &[]), direct);

    fs::remove_file(file("watchgoose")).expect("file removed");
    let error = Outcome::of_failure(&mut computer.command(file("watchman")), 1);
    assert!(
        error.contains("can't start") && error.contains("watchgoose install"),
        "{error}"
    );
}

#[cfg(windows)]
#[test]
fn killing_the_starter_ends_watchgoose() {
    let computer = Computer::new();
    computer.assert_changes("install", &[], "installed");
    let mut starter = computer.command(computer.program("bin", "watchman"));
    use_directory(&mut starter, computer.dir.path());
    starter.args(["--foreground", "--logfile=-"]).stderr(Stdio::piped());
    let mut starter = starter.spawn().expect("the starter runs");
    // <llm-prose>
    // Only the daemon writes to this log, and it is closed once neither process is running.
    // </llm-prose>
    let mut log = BufReader::new(starter.stderr.take().expect("it is a pipe"));
    let mut text = String::new();
    log.read_line(&mut text).expect("the daemon has started");
    assert!(!text.contains("can't start"), "{text}");
    starter.kill().expect("the starter is killed");
    log.read_to_string(&mut text).expect("the daemon ends too");
    starter.wait().expect("the starter has ended");
}
