// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Watchy can report an unchanged path as changed if it reads the path within two seconds
//! of a change. These tests create their files right before watching them, so this
//! happens here.
// </llm-prose>

use crate::{
    backend::watchy,
    helpers::{LONG_WAIT, LinkedRoot, PATIENCE, test_dir},
};
use std::{
    fs,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use tokio::spawn;
use watchy::{Changes, Query, SyncMode, Uncovered, Wait, WaitOutcome};

const FOREIGN_CLOCK: &str = "c:0000000000000001:999999";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_very_long_wait_is_answered_when_something_changes() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let after = root.clock().await.expect("query answered");
    let timeout = Some(Duration::MAX);
    let settle = Duration::ZERO;
    let waiting = {
        let root = root.clone();
        spawn(async move { root.wait(Wait { after, settle, timeout }).await })
    };
    fs::write(dir.path().join("new"), "new").expect("file written");
    let outcome = waiting.await.expect("the wait returns");
    assert_eq!(outcome, Ok(WaitOutcome::Changed));
    let never_settles =
        Wait { after, settle: Duration::MAX, timeout: Some(Duration::ZERO) };
    assert_eq!(root.wait(never_settles).await, Ok(WaitOutcome::TimedOut));
    root.clock().await.expect("the root still answers");
}

// <llm-prose>
// The settle time must exceed the one-second interval between a waiting caller's syncs.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn syncs_that_find_nothing_dont_put_off_settling() {
    let dir = test_dir();
    fs::write(dir.path().join("file"), "file").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    let settle = Duration::from_millis(1_500);
    let wait = Wait {
        after: FOREIGN_CLOCK.parse().expect("clock is valid"),
        settle,
        timeout: Some(PATIENCE),
    };
    assert_eq!(root.wait(wait).await, Ok(WaitOutcome::Changed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_known_change_ends_a_wait_that_has_no_time() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let after = root.clock().await.expect("query answered");
    fs::write(dir.path().join("new"), "new").expect("file written");
    root.clock().await.expect("query answered");
    let wait = Wait { after, settle: Duration::ZERO, timeout: Some(Duration::ZERO) };
    assert_eq!(root.wait(wait).await, Ok(WaitOutcome::Changed));
}

// <llm-prose>
// `link` is a second hard link to `root/file` outside the root. On Linux and macOS,
// writing through it generates no event for `root/file`, so the wait hears about the
// write only if watchy runs a background check during it.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_notices_what_events_miss() {
    let dir = LinkedRoot::new();
    let root = watchy().await.watch(&dir.path).await.expect("root watched");
    let before = root.query(Query::default()).await.expect("query answered");
    assert_eq!(before.uncovered.get(&Uncovered::SeveralLinks), Some(&1));
    let contents = "changed";
    fs::write(&dir.link, contents).expect("file written");

    let start = Instant::now();
    let mut after = before.clock;
    let mut size = None;
    // <llm-prose>
    // Watchy can report the new root as changed, so one wait may not be enough.
    // </llm-prose>
    while size != Some(contents.len() as u64) {
        let timeout = Some(LONG_WAIT);
        let wait = Wait { after, settle: Duration::ZERO, timeout };
        assert_eq!(root.wait(wait).await, Ok(WaitOutcome::Changed));
        let found = Query { sync: SyncMode::None, ..Query::default() };
        let found = root.query(found).await.expect("query answered");
        after = found.clock;
        let Changes::Fresh { files } = found.changes else {
            panic!("there was no clock")
        };
        let mut files = files.iter();
        let file = files.find(|file| file.path.as_bytes() == b"file");
        size = file.and_then(|file| file.state.stat()).map(|stat| stat.size);
    }
    assert!(start.elapsed() < LONG_WAIT / 2, "the change is found during a wait");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steady_events_dont_hide_what_events_miss() {
    let dir = LinkedRoot::new();
    let root = watchy().await.watch(&dir.path).await.expect("root watched");
    let mut after = root.clock().await.expect("query answered");

    let busy = dir.path.join("busy");
    let (stop, stopped) = mpsc::channel::<()>();
    let writer = thread::spawn(move || {
        let interval = Duration::from_millis(300);
        while stopped.recv_timeout(interval) == Err(RecvTimeoutError::Timeout) {
            fs::write(&busy, "busy").expect("file written");
        }
    });
    fs::write(&dir.link, "changed").expect("file written");
    let end = Instant::now() + LONG_WAIT;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the write is found while other files change");
        let wait = Wait { after, settle: Duration::ZERO, timeout: Some(left) };
        root.wait(wait).await.expect("wait answered");
        let without_sync = Query { sync: SyncMode::None, ..Query::default() };
        let found = root.query(without_sync).await.expect("query answered");
        after = found.clock;
        let Changes::Fresh { files } = found.changes else {
            panic!("the query has no clock")
        };
        let file = files.iter().find(|file| file.path.as_bytes() == b"file");
        let stat = file.expect("the file is there").state.stat();
        if stat.expect("the file can be read").size == 7 {
            break;
        }
    }
    drop(stop);
    writer.join().expect("no panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_on_a_clock_that_the_watch_never_had_returns_after_settling() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let clock = root.clock().await.expect("query answered").to_string();
    let (watch, _) = clock.rsplit_once(':').expect("the clock has a tick");
    for after in [FOREIGN_CLOCK, &format!("{watch}:999999")] {
        let after = after.parse().expect("clock is valid");
        let settle = Duration::from_millis(100);
        let outcome = root.wait(Wait { after, settle, timeout: Some(PATIENCE) }).await;
        assert_eq!(outcome, Ok(WaitOutcome::Changed));
    }
}
