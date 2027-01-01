// SPDX-License-Identifier: MPL-2.0

use std::{env, path::Path, process::Command};

pub const SEES_MOUNTS: &str = "WATCHGOOSE_TEST_SEES_MOUNTS";

// <llm-prose>
/// Runs `script` in a new mount namespace, then re-runs test `name` inside it with
/// `socket` and `root` passed in `SEES_MOUNTS`. Returns `false` if this system doesn't
/// allow mounting.
// </llm-prose>
pub fn run_with_mounts(name: &str, script: &str, socket: &Path, root: &Path) -> bool {
    let program = env::current_exe().expect("the test has a path");
    let script = format!("{script} && exec \"$@\"");
    let mut command = Command::new("unshare");
    command.args(["-rm", "sh", "-ec", &script, "sh"]).arg(program);
    command.args(["--exact", "--nocapture", name]).current_dir(root);
    command.env(SEES_MOUNTS, env::join_paths([socket, root]).expect("there is no colon"));
    let output = command.output().expect("unshare is installed");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let is_allowed = Command::new("unshare").args(["-rm", "true"]).status();
    if !is_allowed.expect("unshare is installed").success() {
        println!("skipped: this system doesn't let the test mount: {stderr}");
        return false;
    }
    assert!(stdout.contains("1 passed"), "{script}: {stdout}\n{stderr}");
    true
}
