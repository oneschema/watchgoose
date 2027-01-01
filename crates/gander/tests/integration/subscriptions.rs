// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
use crate::helpers::LinkedRoot;
#[cfg(unix)]
use crate::helpers::set_mode;
use crate::{
    backend::gander,
    helpers::{PATIENCE, reliable, test_dir},
    mirror::changed_paths,
};
#[cfg(unix)]
use gander::CHECK_INTERVAL;
use gander::{Changes, Filter, OnFresh, Query, Subscription};
#[cfg(unix)]
use rustix::process::geteuid;
#[cfg(target_os = "linux")]
use std::time::Instant;
use std::{fs, future::ready, time::Duration};
use tokio::{select, task::yield_now, time::timeout};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_sees_changes_as_they_happen() {
    let dir = test_dir();
    let root = gander().await.watch(dir.path()).await.expect("root watched");
    let mut subscription = root.subscribe(Query::default(), Duration::from_millis(20));
    subscription
        .next_timeout(PATIENCE)
        .await
        .expect("root is there")
        .expect("first result");
    for name in ["one", "two", "three"] {
        fs::write(dir.path().join(name), name).expect("file written");
        loop {
            let result =
                subscription.next_timeout(PATIENCE).await.expect("root is there");
            let result = result.expect("the change is reported");
            if changed_paths(&result.changes).iter().any(|path| path == name) {
                break;
            }
        }
    }
}

// <llm-prose>
// This test runs on a single thread so that the request's task can't run while
// `results.next()` is polled.
// </llm-prose>
#[tokio::test]
async fn a_caller_that_drops_each_call_at_once_hears_of_a_change() {
    let dir = test_dir();
    let root = gander().await.watch(dir.path()).await.expect("root watched");
    let mut results = root.subscribe(Query::default(), Duration::ZERO);
    let hears_of = async |results: &mut Subscription, name: &str| loop {
        select! {
            biased;
            result = results.next() => {
                let changes = result.expect("root is there").changes;
                if changed_paths(&changes).iter().any(|path| path == name) {
                    return;
                }
            }
            () = ready(()) => yield_now().await,
        }
    };
    let first = timeout(PATIENCE, hears_of(&mut results, ".")).await;
    first.expect("the first result comes");
    for name in ["new", "newer"] {
        fs::write(dir.path().join(name), "").expect("file written");
        let seen = timeout(PATIENCE, hears_of(&mut results, name)).await;
        seen.expect("the change is reported");
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_reports_unreadable_directories_that_dont_match() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let dir = test_dir();
    let hidden = dir.path().join("hidden");
    fs::create_dir(&hidden).expect("directory created");
    let root = gander().await.watch(dir.path()).await.expect("root watched");
    let filter = Filter::Glob("**/*.rs".to_owned());
    let query = Query { filter, ..Query::default() };
    let mut subscription = root.subscribe(query, Duration::ZERO);
    for (mode, unreadable) in [(0o700, vec![]), (0o000, vec!["hidden"]), (0o700, vec![])]
    {
        set_mode(&hidden, mode);
        // <llm-prose>
        // On illumos, making a directory readable again generates no event, so gander
        // notices only on a background check.
        // </llm-prose>
        let result = subscription.next_timeout(CHECK_INTERVAL + PATIENCE).await;
        let result = result.expect("root is there").expect("there is a result");
        let paths: Vec<_> = result
            .unreadable
            .iter()
            .map(|unreadable| unreadable.path.to_string())
            .collect();
        assert_eq!(paths, unreadable, "after mode {mode:o}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_results_have_only_what_changed_and_matches() {
    let dir = test_dir();
    fs::write(dir.path().join("a.txt"), "a").expect("file written");
    let root = gander().await.watch(dir.path()).await.expect("root watched");
    let filter = Filter::Glob("*.txt".to_owned());
    let query = Query { filter, ..Query::default() };
    let mut subscription = root.subscribe(query, Duration::ZERO);
    let first = subscription.next().await;
    assert_eq!(changed_paths(&first.expect("root is there").changes), ["a.txt"]);

    let check = |changes: &Changes| {
        let Changes::Delta { changed, removed } = changes else {
            panic!("later results are deltas")
        };
        assert!(!changed.is_empty() || !removed.is_empty(), "a result has changes");
    };
    fs::write(dir.path().join("ignored"), "").expect("file written");
    // <llm-prose>
    // `clock` syncs, so the next wait ends immediately. The subscription can still report
    // `a.txt` again because it's new (see the top of `waits.rs`).
    // </llm-prose>
    root.clock().await.expect("query answered");
    let short = Duration::from_millis(200);
    if let Some(result) = subscription.next_timeout(short).await.expect("root is there") {
        check(&result.changes);
    }
    fs::write(dir.path().join("b.txt"), "b").expect("file written");
    loop {
        let result = subscription.next_timeout(PATIENCE).await;
        let changes = result.expect("root is there").expect("there is a result").changes;
        check(&changes);
        if changed_paths(&changes).iter().any(|path| path == "b.txt") {
            break;
        }
    }
}

// <llm-prose>
// Writing through `link` generates no event under the root. Because `file` was written
// just before gander read it, another write so soon after could leave the same metadata.
// Its timestamps can't be trusted yet, so queries list it (a doubt) until the next check.
// A subscription mustn't repeat `file` on every report, or a tool that queries and writes
// a log on each report would keep triggering itself.
// </llm-prose>
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_doesnt_repeat_what_only_queries_doubt() {
    const ROUNDS: u32 = 20;
    let dir = LinkedRoot::new();
    let root = gander().await.watch(&dir.path).await.expect("root watched");
    let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
    subscription.next().await.expect("the root is there");
    let start = Instant::now();
    fs::write(&dir.link, "changed").expect("file written");
    let mut reports = 0;
    for round in 0..ROUNDS {
        root.clock().await.expect("query answered");
        let log = format!("log{round}");
        fs::write(dir.path.join(&log), "").expect("file written");
        root.clock().await.expect("query answered");
        loop {
            let report = subscription.next().await.expect("the root is there");
            let paths = changed_paths(&report.changes);
            reports += u32::from(paths.contains(&"file".to_owned()));
            if !paths.contains(&log) {
                continue;
            }
            let later = root.since(report.clock).await.expect("query answered");
            if start.elapsed() < Duration::from_secs(1) {
                let listed = changed_paths(&later.changes);
                assert!(listed.contains(&"file".to_owned()), "{listed:?}");
            }
            break;
        }
    }
    let checks = start.elapsed().as_secs() / CHECK_INTERVAL.as_secs() + 1;
    assert!(u64::from(reports) <= 1 + checks, "{reports} reports, {checks} checks");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_can_leave_out_the_files_of_its_first_result() {
    let dir = test_dir();
    fs::write(dir.path().join("old"), "").expect("file written");
    let root = gander().await.watch(dir.path()).await.expect("root watched");
    let omit =
        Query { sync: reliable(), on_fresh: OnFresh::OmitFiles, ..Query::default() };
    let mut subscription = root.subscribe(omit, Duration::ZERO);
    let first = subscription.next().await.expect("query answered");
    assert_eq!(first.changes, Changes::FreshWithoutFiles);
    fs::write(dir.path().join("new"), "").expect("file written");
    loop {
        let next = subscription.next().await.expect("query answered");
        let Changes::Delta { changed, .. } = next.changes else {
            panic!("the clock is from this root")
        };
        if changed.iter().any(|file| file.path.as_bytes() == b"new") {
            break;
        }
    }
}
