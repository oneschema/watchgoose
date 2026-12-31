// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use std::{collections::BTreeSet, thread};

// <llm-prose>
// Because `output` reads until every writer closes the pipe, this test also shows that
// the daemon didn't inherit the pipe.
// </llm-prose>
#[test]
fn many_clients_that_start_at_once_share_one_daemon() {
    let dir = ToolDir::new();
    let pids: BTreeSet<u64> = thread::scope(|scope| {
        let clients: Vec<_> =
            (0..16).map(|_| scope.spawn(|| daemon_pid(dir.path()))).collect();
        clients.into_iter().map(|c| c.join().expect("client finished")).collect()
    });
    assert_eq!(pids.len(), 1, "{pids:?}");
}
