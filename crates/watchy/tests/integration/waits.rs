// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Watchy can report an unchanged path as changed if it reads the path within two seconds
//! of a change. These tests create their files right before watching them, so this
//! happens here.
// </llm-prose>

use crate::{
    backend::watchy,
    helpers::{PATIENCE, test_dir},
};
use std::{fs, time::Duration};
use tokio::spawn;
use watchy::{Wait, WaitOutcome};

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
