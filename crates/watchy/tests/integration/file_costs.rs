// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
use crate::helpers::PATIENCE;
use crate::{
    files::{expect_size, next, write},
    helpers::test_dir,
};
use std::time::Duration;
#[cfg(target_os = "linux")]
use std::{fs, pin::pin, time::Instant};
use tokio::{
    runtime::{Builder, Handle},
    task::spawn_blocking,
    time::{pause, sleep, timeout},
};
#[cfg(target_os = "linux")]
use tokio::{select, task::yield_now};
use watchy::Watchy;

const HOUR: Duration = Duration::from_secs(3_600);

#[test]
fn only_a_waiting_caller_causes_wakeups() {
    let runtime = Builder::new_current_thread().enable_all().build();
    runtime.expect("runtime created").block_on(async {
        let dir = test_dir();
        let path = dir.path().join("settings");
        write(&path, "");
        let settings = Watchy::new().watch_file(&path).await.expect("file watched");
        let mut changes = settings.subscribe(Duration::ZERO);
        next(&mut changes).await;
        // <llm-prose>
        // Leaving these events unread would keep the task awake.
        // </llm-prose>
        write(&path, "x");
        expect_size(&mut changes, 1).await;
        pause();
        let parks = || Handle::current().metrics().worker_park_count(0);
        const PARKS_FOR_A_TIMER: u64 = 10;

        let before = parks();
        assert!(timeout(HOUR, changes.next()).await.is_err(), "nothing changes");
        let while_waiting = parks() - before;
        // <llm-prose>
        // The task notices the dropped subscription only on its next wake-up.
        // </llm-prose>
        drop(changes);
        sleep(HOUR).await;
        let before = parks();
        sleep(HOUR).await;
        let while_unused = parks() - before;

        assert!(while_waiting >= 360, "{while_waiting}");
        assert!(while_unused <= PARKS_FOR_A_TIMER, "{while_unused}");
    });
}

#[cfg(target_os = "linux")]
fn inotify_watches() -> usize {
    let files = fs::read_dir("/proc/self/fdinfo").expect("directory listed");
    let info = files.filter_map(|file| fs::read_to_string(file.ok()?.path()).ok());
    info.map(|info| info.matches("inotify wd:").count()).sum()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_dropped_handle_ends_its_watch() {
    let dir = test_dir();
    let watchy = Watchy::new();
    let mut files = Vec::new();
    for name in ["a", "b"] {
        let path = dir.path().join(name);
        write(&path, "");
        let file = watchy.watch_file(&path).await.expect("file watched");
        file.query().await.expect("the runtime is running");
        files.push(file);
    }
    assert_eq!(inotify_watches(), 3, "both files, and their directory");
    let a = files.remove(0);
    let changes = a.subscribe(Duration::ZERO);
    drop(a);
    files[0].query().await.expect("the runtime is running");
    assert_eq!(inotify_watches(), 3, "the subscription keeps the watch");
    drop(changes);
    files[0].query().await.expect("the runtime is running");
    assert_eq!(inotify_watches(), 2, "one file, and the directory");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handle_can_be_dropped_during_a_look() {
    let dir = test_dir();
    let watchy = Watchy::new();
    let other = watchy.watch_file(dir.path().join("other")).await.expect("file watched");
    other.query().await.expect("the runtime is running");
    let before = inotify_watches();
    let path = dir.path().join("a/settings");
    fs::create_dir(dir.path().join("a")).expect("directory created");
    write(&path, "");
    for yields in 0..200 {
        let file = watchy.watch_file(&path).await.expect("file watched");
        let mut query = Box::pin(file.query());
        for _ in 0..yields {
            select! {
                biased;
                _ = &mut query => break,
                () = yield_now() => {}
            }
        }
        drop(query);
        drop(file);
    }
    // <llm-prose>
    // The task handles any remaining looks before answering these queries.
    // </llm-prose>
    for _ in 0..2 {
        other.query().await.expect("the runtime is running");
    }
    assert_eq!(inotify_watches(), before);
}

#[test]
fn an_unused_watch_hears_nothing_from_a_busy_directory() {
    let runtime = Builder::new_current_thread().enable_all().build();
    runtime.expect("runtime created").block_on(async {
        let dir = test_dir();
        let path = dir.path().join("settings");
        let settings = Watchy::new().watch_file(&path).await.expect("file watched");
        settings.query().await.expect("the runtime is running");
        let parks = || Handle::current().metrics().worker_park_count(0);
        let before = parks();
        let busy = dir.path().to_owned();
        let writing = spawn_blocking(move || {
            for file in 0..5_000 {
                write(&busy.join(file.to_string()), "");
            }
        });
        writing.await.expect("no panic");
        let parks = parks() - before;
        assert!(parks <= 10, "{parks}");
    });
}

// <llm-prose>
// Tokio's clock is paused, so no check of the file can find the change.
// </llm-prose>
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_caller_that_asks_all_the_time_delays_no_event() {
    let dir = test_dir();
    let watchy = Watchy::new();
    let busy = watchy.watch_file(dir.path().join("busy")).await.expect("file watched");
    let missing = busy.query().await.expect("the runtime is running");
    let path = dir.path().join("settings");
    let settings = watchy.watch_file(&path).await.expect("file watched");
    let mut changes = settings.subscribe(Duration::ZERO);
    next(&mut changes).await;
    pause();
    write(&path, "x");
    let mut waiting = pin!(changes.next());
    let end = Instant::now() + PATIENCE;
    let seen = loop {
        select! {
            biased;
            seen = &mut waiting => break seen,
            _ = busy.next_after(missing.clock, Duration::ZERO) => panic!("it is missing"),
            () = yield_now() => assert!(Instant::now() < end, "the event is read"),
        }
    };
    let seen = seen.expect("the runtime is running");
    assert_eq!(seen.state.stat().map(|stat| stat.size), Some(1));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_entries_of_a_large_tree_take_one_watch() {
    let dir = test_dir();
    for index in 0..100 {
        let sub = dir.path().join(format!("{index}/deep"));
        fs::create_dir_all(sub).expect("directories created");
    }
    let entries = Watchy::new().watch_entries(dir.path()).await.expect("watched");
    entries.clock().await.expect("root is there");
    assert_eq!(inotify_watches(), 1);
    fs::create_dir(dir.path().join("new")).expect("directory created");
    entries.clock().await.expect("root is there");
    assert_eq!(inotify_watches(), 1);
}
