// SPDX-License-Identifier: MPL-2.0

use crate::helpers::test_dir;
use watchy::LocalWatchy;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syncs_that_fail_are_counted() {
    let dir = test_dir();
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    dir.close().expect("directory removed");
    root.clock().await.expect_err("the root is gone");
    let stats = root.stats().await.expect("root is watched");
    assert!(stats.syncs.failed > 0, "{stats:?}");
}
