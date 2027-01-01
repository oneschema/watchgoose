// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{PATIENCE, assert_goes_quiet, test_dir},
    mirror::changed_paths,
};
#[cfg(target_os = "illumos")]
use std::{
    collections::BTreeMap,
    process::{self, Command},
    thread,
};
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, task::yield_now};
use watchy::{
    Changes, HiddenPaths, Ignore, LocalWatchy, Query, RelPath, SyncMode, Visibility,
    Wait, WaitOutcome, WatchOptions,
};
#[cfg(target_os = "illumos")]
use watchy::{Errno, Uncovered};

// <llm-prose>
// Callers may hold a lock that the visibility function also acquires, so queries without
// a sync mustn't invoke it.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_without_a_sync_doesnt_call_the_visibility_function() {
    let dir = test_dir();
    let calls = Arc::new(AtomicUsize::new(0));
    let hidden = HiddenPaths::new({
        let calls = calls.clone();
        move |path| {
            if !path.is_root() {
                return Visibility::Reported;
            }
            calls.fetch_add(1, Ordering::Relaxed);
            Visibility::Hidden
        }
    });
    let options =
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    let clock = root.query(Query::default()).await.expect("query answered").clock;
    let before = calls.load(Ordering::Relaxed);
    let query = Query { since: Some(clock), sync: SyncMode::None, ..Query::default() };
    root.query(query).await.expect("query answered");
    assert_eq!(calls.load(Ordering::Relaxed), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_visibility_callback_can_ask_for_the_roots() {
    let dir = test_dir();
    fs::write(dir.path().join("file"), "").expect("file written");
    let watchy = LocalWatchy::new();
    let hidden = HiddenPaths::new({
        let watchy = watchy.clone();
        move |_| {
            let roots =
                Handle::current().block_on(watchy.roots()).expect("the task is running");
            assert!(roots.len() <= 1);
            Visibility::Reported
        }
    });
    let options =
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
    let root = watchy.watch_with(dir.path(), options).await.expect("root watched");
    let result = root.query(Query::default()).await.expect("query answered");
    assert_eq!(changed_paths(&result.changes), [".", "file"]);
    // <llm-prose>
    // Dropping `root` and `watchy` wouldn't end this watch because the callback holds a
    // clone of `watchy` (see `HiddenPaths::new`).
    // </llm-prose>
    root.unwatch().await.expect("the root is watched");
}

// <llm-prose>
// Watchy must still watch `build` because a file inside it can have another, non-hidden
// name such as `link`.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hidden_paths_are_watched_and_not_reported() {
    let dir = test_dir();
    let build = dir.path().join("build");
    fs::create_dir(&build).expect("directory created");
    let hidden = HiddenPaths::new(|path| {
        let build = RelPath::new(b"build").expect("path is valid");
        if path.is_root() {
            Visibility::Hidden
        } else if path.is_at_or_below(&build) {
            Visibility::HiddenWithContents
        } else {
            Visibility::Reported
        }
    });
    let options =
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
    let root =
        LocalWatchy::new().watch_with(dir.path(), options).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    assert_eq!(first.changes, Changes::Fresh { files: vec![] });
    let before = first.clock;

    let file = build.join("file");
    fs::write(&file, "").expect("file written");
    let link = dir.path().join("link");
    fs::remove_file(&file).expect("file removed");
    fs::write(&file, "").expect("file written");
    let delta = root.since(before).await.expect("query answered");
    assert_eq!(delta.changes, Changes::Delta { changed: vec![], removed: vec![] });
    let timeout = Some(Duration::ZERO);
    let wait = Wait { after: before, settle: Duration::ZERO, timeout };
    assert_eq!(root.wait(wait).await, Ok(WaitOutcome::TimedOut));

    // <llm-prose>
    // Writing through `build/file` may generate no event naming `link`, so we crawl to
    // make watchy look at `link`.
    // </llm-prose>
    fs::hard_link(&file, &link).expect("link created");
    let before = root.clock().await.expect("query answered");
    fs::write(&file, "contents").expect("file written");
    let crawl = Query { since: Some(before), sync: SyncMode::Crawl, ..Query::default() };
    let delta = root.query(crawl).await.expect("query answered");
    assert!(changed_paths(&delta.changes).contains(&"link".to_owned()), "{delta:?}");
}

// <llm-prose>
// On illumos, `port_associate` still returns success when an event port is full even
// though it watches nothing, so watchy tracks used slots itself and keeps `SPARE` slots
// free.
// </llm-prose>
#[cfg(target_os = "illumos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_beyond_the_limit_of_the_port_are_uncovered() {
    const LIMIT: usize = 300;
    const SPARE: usize = 64;
    const FILES: usize = 500;
    let status = Command::new("prctl")
        .args(["-t", "basic", "-n", "process.max-port-events", "-v", &LIMIT.to_string()])
        .args(["-s", &process::id().to_string()])
        .status();
    assert!(status.expect("prctl started").success(), "the limit is lower now");

    let dir = test_dir();
    let file = |index| format!("f{index}");
    for index in 0..FILES {
        fs::write(dir.path().join(file(index)), "old").expect("file written");
    }
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    // <llm-prose>
    // On illumos, a path becomes covered only after watchy holds its association for 30
    // seconds and verifies it with the kernel, which the first crawl below does.
    // </llm-prose>
    thread::sleep(Duration::from_secs(31));
    let crawl = async |since| {
        let query = Query { since, sync: SyncMode::Crawl, ..Query::default() };
        root.query(query).await.expect("query answered")
    };
    let before = crawl(None).await;
    let refused = FILES + 1 - (LIMIT - SPARE);
    let expected = BTreeMap::from([(Uncovered::Refused(Errno::from_unix(11)), refused)]);
    assert_eq!(before.uncovered, expected);
    for index in 0..FILES {
        fs::write(dir.path().join(file(index)), "new contents").expect("file written");
    }
    let mut expected: Vec<String> = (0..FILES).map(file).collect();
    expected.sort_unstable();
    let after = crawl(Some(before.clock)).await;
    let mut changed = changed_paths(&after.changes);
    // <llm-prose>
    // Watchy first listed the root with timestamps too recent to trust, so queries can
    // still report `.` until the next background check.
    // </llm-prose>
    changed.retain(|path| path != ".");
    assert_eq!(changed, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_are_handled_while_nobody_asks() {
    let dir = test_dir();
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    fs::write(dir.path().join("new"), "new").expect("file written");
    let end = Instant::now() + PATIENCE;
    let without_sync = Query { sync: SyncMode::None, ..Query::default() };
    loop {
        let known = root.query(without_sync.clone()).await.expect("query answered");
        if changed_paths(&known.changes) == [".", "new"] {
            break;
        }
        assert!(Instant::now() < end, "a background sync finds the file");
        yield_now().await;
    }
    assert_goes_quiet(&root).await;
}
