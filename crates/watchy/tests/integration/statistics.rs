// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use crate::helpers::set_mode;
use crate::helpers::test_dir;
use std::fs;
use watchy::{CrawlReason, LocalWatchy, SyncMode, stats::ViewSize};

// <llm-prose>
// Watchy also syncs in the background, so we can't know the exact number of syncs.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syncs_and_their_reasons_are_counted() {
    let dir = test_dir();
    fs::create_dir(dir.path().join("dir")).expect("directory created");
    fs::write(dir.path().join("dir/file"), "").expect("file written");
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.sync(SyncMode::Normal, None).await.expect("root synced");
    let before = root.stats().await.expect("root is watched");
    assert!(before.syncs.worked > 0, "{before:?}");
    assert_eq!(before.syncs.crawls[&CrawlReason::FirstSync], 1);
    assert!(before.watcher.watches > 0, "{before:?}");
    let size = ViewSize { files: 1, directories: 2, deleted: 0 };
    assert_eq!(before.view, size, "the root is a directory too");

    fs::remove_file(dir.path().join("dir/file")).expect("file removed");
    root.sync(SyncMode::Normal, None).await.expect("root synced");
    let after = root.stats().await.expect("root is watched");
    assert!(after.watcher.events > before.watcher.events, "{after:?}");

    root.sync(SyncMode::Crawl, None).await.expect("root synced");
    let after = root.stats().await.expect("root is watched");
    assert!(after.syncs.worked > before.syncs.worked, "{after:?}");
    assert_eq!(after.syncs.crawls[&CrawlReason::Requested], 1);
    let crawl = after.syncs.last_crawl.expect("there was a crawl");
    let slowest = after.syncs.slowest.expect("there was a sync");
    assert!(slowest >= crawl.took);
    assert_eq!(after.syncs.failed, 0);
    assert_eq!(after.view, ViewSize { files: 0, deleted: 1, ..size });
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_of_the_roots_permissions_counts_as_a_crawl() {
    let dir = test_dir();
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.sync(SyncMode::Normal, None).await.expect("root synced");
    let before = root.stats().await.expect("root is watched");
    assert_eq!(before.syncs.crawls.get(&CrawlReason::RootChanged), None);
    set_mode(dir.path(), 0o750);
    root.sync(SyncMode::Normal, None).await.expect("root synced");
    let after = root.stats().await.expect("root is watched");
    assert!(after.syncs.crawls[&CrawlReason::RootChanged] > 0, "{after:?}");
    assert_eq!(after.syncs.crawls[&CrawlReason::FirstSync], 1);
}
