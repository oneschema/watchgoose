// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::json;
use std::io::{BufRead, Write};

#[test]
fn a_second_daemon_with_the_same_files_exits() {
    let daemon = Daemon::start();
    let second = command(daemon.dir.path()).arg("--foreground").output();
    let second = second.expect("the second daemon runs");
    assert!(!second.status.success(), "{second:?}");
    let message = String::from_utf8_lossy(&second.stderr);
    let expected = format!("another daemon (process {}) is using it", daemon.child.id());
    assert!(message.contains(&expected), "{message}");
}

// <llm-prose>
// Because the answer includes the unknown command, it doesn't fit in the pipe. The daemon
// gives the client some seconds to read it and then must exit anyway.
// </llm-prose>
#[test]
fn a_client_that_never_reads_doesnt_keep_the_daemon_alive() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let request = json!(["x".repeat(1_000_000)]).to_string() + "\n";
    client.stream.get_mut().write_all(request.as_bytes()).expect("request sent");
    client.stream.fill_buf().expect("the answer begins");
    daemon.stop();
    drop(client);
}
