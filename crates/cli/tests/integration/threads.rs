// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::{io::Errno, process::geteuid};
use std::{
    io::{self},
    process::Command,
};
use tempfile::TempDir;

fn limits_dont_apply() -> bool {
    let is_root = geteuid().is_root();
    if is_root {
        println!("skipped: Linux doesn't limit the number of root's threads");
    }
    is_root
}

#[test]
fn a_daemon_without_threads_says_why_it_cant_start() {
    if limits_dont_apply() {
        return;
    }
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.arg("--foreground");
    let mut limited = Command::new("prlimit");
    limited.args(["--nproc=1:", "--"]);
    let output = run_with(limited, &command).output().expect("the daemon starts");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let reason = io::Error::from_raw_os_error(Errno::AGAIN.raw_os_error());
    let expected =
        format!("can't start the daemon's threads: {reason}. You or your container");
    assert!(stderr.contains(&expected), "{stderr}");
}
