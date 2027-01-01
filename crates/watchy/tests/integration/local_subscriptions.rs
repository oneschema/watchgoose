// SPDX-License-Identifier: MPL-2.0

#[cfg(unix)]
use crate::helpers::{LONG_WAIT, set_mode};
use crate::{
    helpers::{PATIENCE, root_is_missing, test_dir},
    mirror::changed_paths,
};
#[cfg(unix)]
use rustix::process::geteuid;
use std::{
    fs,
    future::ready,
    time::{Duration, Instant},
};
use tokio::{select, task::yield_now};
#[cfg(unix)]
use watchy::{
    CHECK_INTERVAL, Errno, HiddenPaths, Ignore, LocalWatchy, RelPath, SyncMode,
    UnreadablePath, Visibility, Wait, WaitOutcome, WatchOptions,
};
use watchy::{EndReason, Error, Query, Watchy};

#[tokio::test]
async fn an_answer_that_nobody_fetched_ends_with_the_watch() {
    let dir = test_dir();
    let root = Watchy::new().watch(dir.path()).await.expect("root watched");
    let mut results = root.subscribe(Query::default(), Duration::ZERO);
    select! {
        biased;
        _ = results.next() => panic!("the task hasn't run yet"),
        () = ready(()) => {}
    }
    // <llm-prose>
    // The root's task answers the first request before the second one.
    // </llm-prose>
    for _ in 0..2 {
        root.clock().await.expect("root is there");
    }
    root.local().expect("it is in this process").unwatch().await.expect("root unwatched");
    let ended =
        Error::WatchEnded { root: root.path().to_owned(), reason: EndReason::Unwatched };
    assert_eq!(results.next().await, Err(ended));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_recovers_when_the_root_comes_back() {
    let base = test_dir();
    let path = base.path().join("root");
    let moved = base.path().join("moved");
    fs::create_dir(&path).expect("directory created");
    let root = Watchy::new().watch(&path).await.expect("root watched");
    let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
    subscription
        .next_timeout(PATIENCE)
        .await
        .expect("root is there")
        .expect("first result");

    fs::rename(&path, &moved).expect("root moved");
    let error = loop {
        match subscription.next_timeout(PATIENCE).await {
            Ok(result) => assert!(result.is_some(), "the caller is told about the root"),
            Err(error) => break error,
        }
    };
    assert_eq!(error, root_is_missing(&root));

    fs::write(moved.join("new"), "new").expect("file written");
    fs::rename(&moved, &path).expect("root moved back");
    let end = Instant::now() + PATIENCE;
    loop {
        assert!(Instant::now() < end, "the subscription recovers");
        match subscription.next_timeout(PATIENCE).await {
            Ok(result) => {
                let changes = result.expect("the new file is reported").changes;
                if changed_paths(&changes).iter().any(|path| path == "new") {
                    break;
                }
            }
            // <llm-prose>
            // Even after the root is back, `next_timeout` can still return the old error
            // because it waits before querying and a wait doesn't trigger a sync. Until
            // watchy retries on its own a second after the failed sync, every wait fails.
            // </llm-prose>
            Err(error) => assert_eq!(error, root_is_missing(&root)),
        }
        yield_now().await;
    }
}

// <llm-prose>
// Linux and illumos generate no event for a rename above the root. Because a syncing
// query also looks up the root's path, some queries below use `SyncMode::None` to show
// that a wait alone notices it.
// </llm-prose>
//
// <llm-prose>
// On Windows, watchy holds an open file handle on the root, which prevents renaming any
// directory above it.
// </llm-prose>
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_notices_a_change_above_the_root() {
    let base = test_dir();
    let project = |name: &str| {
        let project = base.path().join(name);
        fs::create_dir_all(project.join("src")).expect("directories created");
        project
    };
    let current = project("current");
    let root = Watchy::new().watch(current.join("src")).await.expect("root watched");
    let after = root.clock().await.expect("query answered");
    let next = project("next");
    fs::write(next.join("src/new"), "new").expect("file written");

    fs::rename(&current, base.path().join("old")).expect("project moved away");
    fs::rename(&next, &current).expect("project moved here");
    let mut subscription = root.subscribe(
        Query { since: Some(after), sync: SyncMode::None, ..Query::default() },
        Duration::ZERO,
    );
    let end = Instant::now() + PATIENCE;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the other tree is noticed");
        // <llm-prose>
        // Watchy may sync between the two renames while nothing is at `current`, causing
        // that sync to fail and the subscription to return its error for about a second.
        // </llm-prose>
        if let Ok(Some(result)) = subscription.next_timeout(left).await
            && changed_paths(&result.changes).iter().any(|path| path == "new")
        {
            break;
        }
    }

    let after = root.clock().await.expect("query answered");
    fs::rename(&current, &next).expect("project moved away");
    let start = Instant::now();
    let mut wait = Wait { after, settle: Duration::ZERO, timeout: Some(LONG_WAIT) };
    let error = loop {
        // <llm-prose>
        // The wait can return `Changed` first because the root is new. We fetch the newer
        // clock without a sync so the query isn't what notices the rename.
        // </llm-prose>
        match root.wait(wait).await {
            Ok(WaitOutcome::Changed) => {
                let without_sync = Query { sync: SyncMode::None, ..Query::default() };
                wait.after =
                    root.query(without_sync).await.expect("query answered").clock;
            }
            Ok(WaitOutcome::TimedOut) => panic!("the waiter hears that the root is gone"),
            Err(error) => break error,
        }
    };
    assert_eq!(error, root_is_missing(&root));
    assert!(start.elapsed() < LONG_WAIT / 2, "the root is missed during a wait");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_directory_that_cant_be_read_isnt_kept_secret() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let dir = test_dir();
    let below = dir.path().join("dir");
    fs::create_dir(&below).expect("directory created");
    fs::write(below.join("file"), "").expect("file written");
    set_mode(&below, 0);
    let path = RelPath::new(b"dir").expect("path is valid");
    let hidden = HiddenPaths::new({
        let path = path.clone();
        move |candidate| {
            if *candidate == path { Visibility::Hidden } else { Visibility::Reported }
        }
    });
    let options =
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
    let unreadable = vec![UnreadablePath { path, error: Errno::from_unix(13) }];
    // <llm-prose>
    // On illumos, restoring read permission on `below` generates no event. Only a
    // background check notices it, so we wait longer than the interval between checks.
    // </llm-prose>
    let patience = CHECK_INTERVAL + PATIENCE;
    for (mode, expected) in [(0, &unreadable), (0o700, &Vec::new()), (0, &unreadable)] {
        set_mode(&below, mode);
        let end = Instant::now() + patience;
        loop {
            assert!(Instant::now() < end, "the subscription hears about {expected:?}");
            let next =
                subscription.next_timeout(patience).await.expect("the root is there");
            if next.is_some_and(|result| result.unreadable == *expected) {
                break;
            }
        }
    }
    set_mode(&below, 0o700);
}
