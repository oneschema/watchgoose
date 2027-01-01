// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{PATIENCE, test_dir};
use std::{env, ffi::OsStr, path::Path, process::Command, thread, time::Instant};

// <llm-prose>
/// Runs `body` in a process that can mount file systems without superuser privileges.
///
/// `test` must be the calling test's full name, such as `mounts::mounts_are_noticed`. If
/// the system doesn't allow this, the test passes without running `body`.
// </llm-prose>
pub(crate) fn with_mount_privileges<F: FnOnce()>(test: &str, body: F) {
    const IS_UNSHARED: &str = "WATCHGOOSE_TEST_IS_UNSHARED";
    if env::var_os(IS_UNSHARED).is_some() {
        return body();
    }
    let unshare = |program: &OsStr| {
        let mut command = Command::new("unshare");
        command.arg("-rm").arg(program);
        command
    };
    let probe = unshare("mount".as_ref()).args(["-t", "tmpfs", "tmpfs", "/"]).output();
    if !probe.as_ref().is_ok_and(|probe| probe.status.success()) {
        println!("skipped: this system doesn't let the test mount: {probe:?}");
        return;
    }
    let this_binary = env::current_exe().expect("the test's binary is known");
    // <llm-prose>
    // The child process can't remove directories with active mounts, so we place them
    // under `dir` and clean it up after the child exits.
    // </llm-prose>
    let dir = test_dir();
    let output = unshare(this_binary.as_ref())
        .args(["--exact", test, "--nocapture"])
        .env(IS_UNSHARED, "1")
        .env("WATCHGOOSE_TEST_DIR", dir.path())
        .output()
        .expect("unshare started");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // <llm-prose>
    // A misspelled or renamed `test` causes the child process to run zero tests and still
    // exit successfully.
    // </llm-prose>
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{test} passed below unshare: {}\n{stdout}\n{stderr}",
        output.status,
    );
}

pub(crate) fn run_mount(kind: &str, options: &str, at: &Path) {
    run(
        "mount",
        &["-t", kind, "-o", options, kind]
            .map(Path::new)
            .into_iter()
            .chain([at])
            .collect::<Vec<_>>(),
    );
}

pub(crate) fn run(program: &str, args: &[&Path]) {
    let status = Command::new(program).args(args).status().expect("command started");
    assert!(status.success(), "{program} {args:?} worked");
}

// <llm-prose>
// `umount` fails if anything on the file system is open, and a sync can hold a directory
// open there.
// </llm-prose>
pub(crate) fn unmount(at: &Path) {
    let end = Instant::now() + PATIENCE;
    loop {
        let output = Command::new("umount").arg(at).output().expect("command started");
        if output.status.success() {
            return;
        }
        assert!(Instant::now() < end, "umount {at:?} worked: {output:?}");
        thread::yield_now();
    }
}
