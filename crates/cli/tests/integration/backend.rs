// SPDX-License-Identifier: MPL-2.0

use crate::harness::{RECEIVE_TIMEOUT, command, run_with, socket, wait_until};
use gander::Gander;
use std::{
    os::unix::net::UnixStream,
    process::{Child, Command, Stdio},
    sync::OnceLock,
};
use tempfile::TempDir;

// <llm-prose>
/// The library tests included by `contract.rs` call this instead of `Gander::new`.
// </llm-prose>
pub(crate) async fn gander() -> Gander {
    static DAEMON: OnceLock<SharedDaemon> = OnceLock::new();
    let daemon = DAEMON.get_or_init(SharedDaemon::start);
    Gander::connect_to(socket(daemon.dir.path())).await.expect("connected")
}

struct SharedDaemon {
    dir: TempDir,
    // <llm-prose>
    /// Statics are never dropped, so this shell waits for its stdin to close when the
    /// test process exits, then stops the daemon and deletes `dir`.
    // </llm-prose>
    _shell: Child,
}

impl SharedDaemon {
    fn start() -> Self {
        const SCRIPT: &str = "dir=$1; shift; \"$@\" --foreground </dev/null & \
                              read _; kill $!; wait $!; rm -r \"$dir\"";
        let dir = TempDir::new().expect("directory created");
        let mut shell = Command::new("sh");
        shell.args(["-c", SCRIPT, "sh"]).arg(dir.path());
        let mut shell = run_with(shell, &command(dir.path()));
        let log = Stdio::null;
        let shell = shell.stdin(Stdio::piped()).stdout(log()).stderr(log()).spawn();
        let shell = shell.expect("the shell starts");
        let path = socket(dir.path());
        let is_listening = || UnixStream::connect(&path).is_ok();
        wait_until(RECEIVE_TIMEOUT, "the daemon starts listening", is_listening);
        Self { dir, _shell: shell }
    }
}
