// SPDX-License-Identifier: MPL-2.0

use crate::{
    helpers::{PATIENCE, runtime, test_dir},
    mirror::changed_paths,
};
use std::{
    fs,
    future::ready,
    pin::{Pin, pin},
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{runtime::Builder, select, spawn, task::yield_now, time::timeout};
use watchy::{
    EndReason, Error, HiddenPaths, Ignore, LocalRoot, LocalWatchy, Query, SyncMode,
    Visibility, Wait, WaitOutcome, WatchOptions,
};

// <llm-prose>
/// Pauses a sync inside `HiddenPaths` at any path ending in `name` until a send on
/// `open`. Once the `Gate` is dropped, syncs pass straight through.
// </llm-prose>
struct Gate {
    open: mpsc::Sender<()>,
    reached: mpsc::Receiver<()>,
}

fn gate(name: &'static str) -> (Gate, WatchOptions) {
    let (open, opened) = mpsc::channel();
    let (reaches, reached) = mpsc::channel();
    let at_gate = Mutex::new((reaches, opened));
    let hidden = HiddenPaths::new(move |path| {
        if path.to_path_buf().ends_with(name) {
            let at_gate = at_gate.lock().expect("no panic");
            let _ = at_gate.0.send(());
            let _ = at_gate.1.recv();
        }
        Visibility::Reported
    });
    (
        Gate { open, reached },
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() },
    )
}

async fn watch_with_gate(
    watchy: &LocalWatchy,
    name: &'static str,
) -> (TempDir, LocalRoot, Gate) {
    let dir = test_dir();
    let (gate, options) = gate(name);
    let root = watchy.watch_with(dir.path(), options).await.expect("root watched");
    root.clock().await.expect("the root is there");
    (dir, root, gate)
}

#[test]
fn one_blocking_thread_is_enough() {
    let mut builder = Builder::new_multi_thread();
    let builder = builder.worker_threads(2).max_blocking_threads(1).enable_all();
    let runtime = builder.build().expect("runtime created");
    runtime.block_on(async {
        let watchy = LocalWatchy::new();
        let (dir, root, gate) = watch_with_gate(&watchy, "slow").await;
        let other_dir = test_dir();
        let other = watchy.watch(other_dir.path()).await.expect("root watched");
        let known = root.view().expect("the view is whole");
        fs::write(dir.path().join("slow"), "").expect("file written");
        let ask = |root: &LocalRoot, sync| {
            let root = root.clone();
            spawn(async move { root.query(Query { sync, ..Query::default() }).await })
        };
        let syncing = ask(&root, SyncMode::Normal);
        gate.reached.recv().expect("the sync has the only thread");

        assert_eq!(root.view().expect("nobody waits").clock(), known.clock());
        let after = known.clock();
        let limit = Duration::from_millis(20);
        let wait = Wait { after, settle: Duration::ZERO, timeout: Some(limit) };
        assert_eq!(root.wait(wait).await, Ok(WaitOutcome::TimedOut));
        let limited = Query { timeout: Some(limit), ..Query::default() };
        let timed_out = Error::TimedOut { root: other.path().to_owned(), timeout: limit };
        assert_eq!(other.query(limited).await, Err(timed_out), "no thread is free");

        let searches = [(); 3]
            .map(|()| ask(&root, SyncMode::None))
            .into_iter()
            .chain([ask(&other, SyncMode::Normal), ask(&root, SyncMode::Crawl)]);
        let searches: Vec<_> = searches.collect();
        let cancelled = ask(&root, SyncMode::None);
        yield_now().await;
        cancelled.abort();
        gate.open.send(()).expect("the sync is waiting");
        let result = syncing.await.expect("no panic").expect("the root is there");
        assert_eq!(changed_paths(&result.changes), [".", "slow"]);
        for search in searches {
            let result = timeout(PATIENCE, search).await.expect("the pool isn't stuck");
            result.expect("no panic").expect("the root is there");
        }
        root.unwatch().await.expect("the root is watched");
        other.clock().await.expect("the other root goes on");
    });
}

#[test]
fn a_runtime_that_shuts_down_ends_its_watches() {
    // <llm-prose>
    // We hold the sync at the gate until the end to show that callers learn the watch has
    // ended while the sync is still running.
    // </llm-prose>
    let theirs = runtime();
    let (watchy, dir, root, gate) = theirs.block_on(async {
        let watchy = LocalWatchy::new();
        let (dir, root, gate) = watch_with_gate(&watchy, "slow").await;
        (watchy, dir, root, gate)
    });
    let ours = runtime();
    let known = root.view().expect("the view is whole");
    let never = Wait { after: known.clock(), settle: Duration::MAX, timeout: None };
    let waiting = ours.spawn({
        let root = root.clone();
        async move { root.wait(never).await }
    });
    fs::write(dir.path().join("slow"), "").expect("file written");
    let syncing = ours.spawn({
        let root = root.clone();
        async move { root.sync(SyncMode::Normal, None).await }
    });
    gate.reached.recv().expect("a sync is running");
    theirs.shutdown_background();

    ours.block_on(async {
        let waited = timeout(PATIENCE, waiting).await.expect("the waiter hears about it");
        assert_eq!(waited.expect("no panic"), Err(Error::WatchyStopped));
        let synced = timeout(PATIENCE, syncing).await.expect("the caller hears about it");
        assert_eq!(synced.expect("no panic"), Err(Error::WatchyStopped));
        for sync in [SyncMode::Normal, SyncMode::None] {
            assert_eq!(root.sync(sync, None).await, Err(Error::WatchyStopped));
        }
        assert_eq!(root.view().expect("the snapshot stays").clock(), known.clock());
        assert_eq!(watchy.roots().await, Err(Error::WatchyStopped));
        let error = watchy.watch(dir.path()).await.expect_err("nothing can watch it");
        assert_eq!(error, Error::WatchyStopped);
        assert_eq!(root.unwatch().await, Err(Error::WatchyStopped));
    });
    drop(gate);
}

#[test]
fn a_panic_of_the_program_isnt_a_crash_of_watchy() {
    let dir = test_dir();
    let path = dir.path().to_owned();
    let (sender, handles) = mpsc::channel();
    let program = thread::spawn(move || {
        let runtime = Builder::new_current_thread().enable_all().build();
        let runtime = runtime.expect("runtime created");
        let handles = runtime.block_on(async {
            let watchy = LocalWatchy::new();
            let root = watchy.watch(&path).await.expect("root watched");
            let file = watchy.watch_file(path.join("file")).await.expect("file watched");
            (root, file)
        });
        sender.send(handles).expect("the test waits for this");
        panic!("this test wants the program to panic");
    });
    program.join().expect_err("it panics");
    let (root, file) = handles.recv().expect("the program has sent them");
    runtime().block_on(async {
        assert_eq!(root.clock().await, Err(Error::WatchyStopped));
        assert_eq!(file.query().await, Err(Error::WatchyStopped));
    });
}

// <llm-prose>
// A current-thread runtime drops its tasks before `shutdown_background` returns.
// </llm-prose>
#[test]
fn unwatch_waits_for_a_running_sync() {
    let theirs = Builder::new_current_thread().enable_all().build();
    let theirs = theirs.expect("runtime created");
    let ours = runtime();
    let (watchy, dir, root, gate) = theirs.block_on(async {
        let watchy = LocalWatchy::new();
        let (dir, root, gate) = watch_with_gate(&watchy, "slow").await;
        (watchy, dir, root, gate)
    });
    let ended =
        Error::WatchEnded { root: root.path().to_owned(), reason: EndReason::Unwatched };
    let mut first = pin!(root.unwatch());
    let mut second = pin!(root.unwatch());
    theirs.block_on(async {
        fs::write(dir.path().join("slow"), "").expect("file written");
        let syncing = spawn({
            let root = root.clone();
            async move { root.sync(SyncMode::Normal, None).await }
        });
        while gate.reached.try_recv().is_err() {
            yield_now().await;
        }
        assert_waits(first.as_mut()).await;
        assert_waits(second.as_mut()).await;
        assert_eq!(syncing.await.expect("no panic"), Err(ended.clone()));
        // <llm-prose>
        // Requests are answered in order, so once `watchy.roots()` returns, the roots'
        // task has answered both `unwatch` calls.
        // </llm-prose>
        assert_eq!(watchy.roots().await, Ok(Vec::new()));
        assert_waits(first.as_mut()).await;
        assert_waits(second.as_mut()).await;
    });
    theirs.shutdown_background();
    ours.block_on(async {
        assert_waits(first.as_mut()).await;
        assert_waits(second.as_mut()).await;
        drop(gate);
        let ends = async { (first.await, second.await) };
        let ends = timeout(PATIENCE, ends).await.expect("the sync ends");
        assert_eq!(ends, (Ok(()), Err(ended)));
    });
}

async fn assert_waits<F: Future>(call: Pin<&mut F>) {
    select! {
        biased;
        _ = call => panic!("the sync is still running"),
        () = ready(()) => {}
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_that_arrive_during_a_sync_are_handled_while_nobody_asks() {
    const FILES: usize = 10_000;
    let watchy = LocalWatchy::new();
    let (dir, root, gate) = watch_with_gate(&watchy, "slow").await;
    fs::write(dir.path().join("slow"), "").expect("file written");
    gate.reached.recv().expect("a background sync has found the file");
    for index in 0..FILES {
        fs::write(dir.path().join(format!("f{index}")), "").expect("file written");
    }
    gate.open.send(()).expect("the sync is waiting");
    drop(gate);
    let end = Instant::now() + PATIENCE;
    while root.view().expect("the view is whole").path_count() < FILES + 2 {
        assert!(Instant::now() < end, "no event is left behind");
        yield_now().await;
    }
}
