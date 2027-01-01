// SPDX-License-Identifier: MPL-2.0

use crate::harness::{RECEIVE_TIMEOUT, git, output, wait_until};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::TempDir;

// <llm-prose>
/// Putting this at `venv/bin/python` keeps `watchman-compat.sh` from creating a
/// virtualenv.
// </llm-prose>
const FAKE_PYTHON: &str = r#"#!/bin/sh
case "$1" in
    setup.py) exec sh setup.py ;;
    *) cat "$WORK/src/watchman/integration/name" ;;
esac
"#;

fn write_program(path: &Path, contents: &str) {
    fs::write(path, contents).expect("file written");
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).expect("mode set");
}

struct Checkouts {
    dir: TempDir,
}

impl Checkouts {
    fn new() -> Self {
        let this = Self { dir: TempDir::new().expect("directory created") };
        let bin = this.work().join("venv/bin");
        fs::create_dir_all(&bin).expect("directories created");
        write_program(&bin.join("python"), FAKE_PYTHON);
        write_program(&bin.join("pip"), "#!/bin/sh\n");
        this
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn add(&self, name: &str, setup: &str) -> PathBuf {
        let checkout = self.dir.path().join(name);
        let watchman = checkout.join("watchman");
        for part in ["integration", "python"] {
            fs::create_dir_all(watchman.join(part)).expect("directories created");
        }
        fs::write(watchman.join("integration/name"), name).expect("file written");
        fs::write(watchman.join("python/setup.py"), setup).expect("file written");
        checkout
    }

    fn script(&self, checkout: &Path) -> Command {
        let mut script = Command::new("bash");
        script
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/watchman-compat.sh"))
            .arg(checkout)
            .env("WATCHGOOSE_COMPAT_DIR", self.work())
            .env("WATCHGOOSE_BINARY", env!("CARGO_BIN_EXE_watchgoose"))
            .env("WORK", self.work());
        script
    }
}

#[test]
fn a_copy_that_isnt_finished_is_never_used() {
    let checkouts = Checkouts::new();
    let good = checkouts.add("good", "exit 0");
    let bad = checkouts.add("bad", "exit 1");
    let used = || output(&mut checkouts.script(&good)).stdout;
    assert_eq!(used(), b"good");
    let failed = checkouts.script(&bad).output().expect("bash ran");
    assert!(!failed.status.success(), "preparing this checkout fails");
    assert_eq!(used(), b"good");
}

// <llm-prose>
// Git sets `GIT_DIR` in hooks. If the script looked at that repository, it would miss the
// checkout's new commit.
// </llm-prose>
#[test]
fn a_new_commit_is_tested_even_from_a_hook_of_another_repository() {
    let checkouts = Checkouts::new();
    let checkout = checkouts.add("first", "exit 0");
    let other = checkouts.add("other", "exit 0");
    for repository in [&checkout, &other] {
        git(repository, &["init", "-q"]);
        git(repository, &["add", "-A"]);
        git(repository, &["commit", "-q", "-m", "one"]);
    }
    let used = || {
        let mut script = checkouts.script(&checkout);
        output(script.env("GIT_DIR", other.join(".git"))).stdout
    };
    assert_eq!(used(), b"first");
    fs::write(checkout.join("watchman/integration/name"), "second")
        .expect("file written");
    git(&checkout, &["commit", "-q", "-a", "-m", "two"]);
    assert_eq!(used(), b"second");
}

const COMPAT_TESTS: &str = r#"
import os
import signal
import subprocess
import sys
import unittest


def start_daemon():
    path = os.environ["TMPDIR"] + "/sock"
    program = "import signal; signal.pause()"
    daemon = subprocess.Popen([sys.executable, "-c", program, path], start_new_session=True)
    with open(os.environ["DAEMON_PIDS"], "a") as pids:
        pids.write(f"{daemon.pid}\n")


class Tests(unittest.TestCase):
    def test_passes(self):
        pass

    def test_fails(self):
        self.fail("the known difference")

    def test_two_failures(self):
        for message in ("the known difference", "something else"):
            with self.subTest(message):
                self.fail(message)

    def test_raises(self):
        raise RuntimeError("the known difference")

    def test_exits(self):
        os._exit(0)

    def test_crashes(self):
        os.kill(os.getpid(), signal.SIGABRT)

    def test_hangs(self):
        while True:
            signal.pause()

    def test_leaves_daemon(self):
        start_daemon()

    def test_waits_beside_daemon(self):
        start_daemon()
        while True:
            signal.pause()
"#;

struct FakeWork {
    dir: TempDir,
}

impl FakeWork {
    fn new() -> Self {
        let dir = TempDir::new().expect("directory created");
        let source = dir.path().join("src/watchman");
        for part in ["integration", "python/tests", "test/async"] {
            fs::create_dir_all(source.join(part)).expect("directories created");
        }
        for (file, contents) in [
            ("__init__.py", ""),
            ("integration/__init__.py", ""),
            ("python/tests/test_it.py", COMPAT_TESTS),
        ] {
            fs::write(source.join(file), contents).expect("file written");
        }
        Self { dir }
    }

    fn runner(&self, test: &str, when: &str, message: &str) -> Command {
        let expected_failures = self.dir.path().join("expected-failures.toml");
        let entry = format!(
            "[[test]]\nwhen = '{when}'\ntests = '.*'\nmessage = '{message}'\nreason = 'why'\n"
        );
        fs::write(&expected_failures, entry).expect("file written");
        let mut command = Command::new("python3");
        command
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../scripts/watchman-compat/run_tests.py"
            ))
            .arg("--work-dir")
            .arg(self.dir.path())
            .arg("--expected-failures")
            .arg(expected_failures)
            .arg(test)
            .env("DAEMON_PIDS", self.pid_file());
        command
    }

    fn pid_file(&self) -> PathBuf {
        self.dir.path().join("daemon-pids")
    }

    fn daemon(&self) -> Option<Pid> {
        let pids = fs::read_to_string(self.pid_file()).ok()?;
        Pid::from_raw(pids.strip_suffix('\n')?.parse().expect("there is one process ID"))
    }
}

#[test]
fn only_a_failure_with_the_right_message_is_expected() {
    let work = FakeWork::new();
    let run = |test: &str, when: &str, message: &str, timeout_secs: &str| {
        let mut runner = work.runner(test, when, message);
        let output = runner.args(["--timeout-secs", timeout_secs]).output();
        let output = output.expect("python3 is installed");
        let stdout = String::from_utf8(output.stdout).expect("it is UTF-8");
        let counts = stdout.lines().last().map(str::to_owned);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let counts = counts.unwrap_or_else(|| panic!("{test} ran: {stderr}"));
        (counts, output.status.success())
    };
    let known = "^the known difference$";
    for (test, when, message, expected) in [
        ("test_passes", "sometimes", known, ("1 passed", true)),
        ("test_passes", "always", known, ("1 unexpected pass", false)),
        ("test_fails", "always", known, ("1 expected failure", true)),
        ("test_fails", "always", "^another difference$", ("1 failed", false)),
        ("test_two_failures", "always", known, ("1 failed", false)),
        ("test_raises", "always", known, ("1 error", false)),
        ("test_exits", "always", known, ("1 crashed", false)),
        ("test_crashes", "always", known, ("1 crashed", false)),
    ] {
        let (counts, is_success) = run(test, when, message, "300");
        assert_eq!((counts.as_str(), is_success), expected, "{test} {when} {message}");
    }
    let (counts, is_success) = run("test_hangs", "always", known, "1");
    assert_eq!((counts.as_str(), is_success), ("1 timed out", false));
}

#[test]
fn a_run_stops_the_daemons_of_its_tests() {
    let work = FakeWork::new();
    output(&mut work.runner("test_leaves_daemon", "sometimes", ""));
    let daemon = work.daemon().expect("the test started a daemon");
    wait_until(RECEIVE_TIMEOUT, "the daemon ends", || test_kill_process(daemon).is_err());

    let work = FakeWork::new();
    let mut runner = work.runner("test_waits_beside_daemon", "sometimes", "");
    let mut runner = runner.stdout(Stdio::null()).spawn().expect("python3 is installed");
    wait_until(RECEIVE_TIMEOUT, "a daemon starts", || work.daemon().is_some());
    let daemon = work.daemon().expect("the test started a daemon");
    test_kill_process(daemon).expect("the daemon runs");
    kill_process(Pid::from_child(&runner), Signal::TERM).expect("signal sent");
    let status = runner.wait().expect("the run ends");
    assert_eq!(status.code(), Some(128 + Signal::TERM.as_raw()));
    wait_until(RECEIVE_TIMEOUT, "the daemon ends", || test_kill_process(daemon).is_err());
}
