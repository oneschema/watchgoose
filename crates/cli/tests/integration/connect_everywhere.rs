// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests what `Gander::connect_watchgoose` needs from each operating system: sockets or
//! pipes, and noticing when a client leaves. `connect.rs` tests everything else, only on
//! Linux.
// </llm-prose>

use crate::harness::*;
use gander::{Changes, Error, Query, SyncMode, TargetState};
#[cfg(unix)]
use gander::{ConnectError, Gander};
#[cfg(unix)]
use rustix::{
    io::ioctl_fionbio,
    net::{
        AddressFamily, SocketAddrUnix, SocketType, accept, bind, connect, listen, socket,
    },
};
use serde_json::json;
use std::{
    fs::{self, File},
    time::Duration,
};
#[cfg(unix)]
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    thread,
};
#[cfg(unix)]
use tempfile::TempDir;
use tokio::{spawn, task::JoinSet, time::timeout};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_hears_about_changes_until_the_watch_is_deleted() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    assert_eq!(editor.path(), root.canonicalize().expect("it exists"));
    let mut results = editor.subscribe(Query::default(), Duration::ZERO);
    results.next().await.expect("query answered");
    fs::write(root.join("new"), "").expect("file written");
    let hears_of_new = async {
        loop {
            let changes = results.next().await.expect("query answered").changes;
            let Changes::Delta { changed, .. } = changes else { continue };
            if changed.iter().any(|file| file.path.as_bytes() == b"new") {
                return;
            }
        }
    };
    timeout(RECEIVE_TIMEOUT, hears_of_new).await.expect("the change is reported");

    let clock = editor.clock().await.expect("query answered");
    let waiting = spawn(wait_forever(editor.clone(), clock));
    client.send(&json!(["watch-del", root]));
    let ended = deleted(editor.path());
    let limit = RECEIVE_TIMEOUT;
    assert_eq!(editor.clock().await, Err(ended.clone()));
    let waited = timeout(limit, waiting).await.expect("the wait ends");
    assert_eq!(waited.expect("no panic"), Err(ended));
    wait_for_no_roots(&gander).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_notices_a_dropped_wait() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    let clock = editor.clock().await.expect("query answered");
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "only the lease is left", || connections(&mut client) == 2);
    let waiting = spawn(wait_forever(editor, clock));
    wait_until(limit, "the wait has begun", || connections(&mut client) == 3);
    waiting.abort();
    wait_until(limit, "the wait has ended", || connections(&mut client) == 2);
    drop(gander);
    wait_until(limit, "the lease has ended", || connections(&mut client) == 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_daemon_is_an_error() {
    let daemon = Daemon::start();
    let root = temp_root();
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let clock = editor.clock().await.expect("query answered");
    let waiting = spawn(wait_forever(editor.clone(), clock));
    let limit = RECEIVE_TIMEOUT;
    let _dir = daemon.kill();
    let waited = timeout(limit, waiting).await.expect("the wait ends");
    let waited = waited.expect("no panic").expect_err("the daemon is gone");
    let error = editor.clock().await.expect_err("the daemon is gone");
    for error in [waited, error] {
        let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
    }
}

// <llm-prose>
// Each request opens its own connection, and the daemon can't accept them all at the same
// time. macOS then refuses connections as if no daemon were running.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_requests_at_once_are_all_answered() {
    const REQUESTS: usize = 200;
    let daemon = Daemon::start();
    let root = temp_root();
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let mut requests = JoinSet::new();
    for _ in 0..REQUESTS {
        let editor = editor.clone();
        requests.spawn(async move { editor.look_again(Vec::new()).await });
    }
    for answer in requests.join_all().await {
        assert_eq!(answer, Ok(()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_and_entries_are_watched_without_the_daemon() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let path = root.join("settings");
    let gander = connected(&daemon).await;
    let unused = connected(&daemon).await;
    let settings = gander.watch_file(&path).await.expect("file watched");
    let entries = gander.watch_entries(&root).await.expect("directory watched");
    let mut changes = settings.subscribe(Duration::ZERO);
    let first = changes.next().await.expect("query answered");
    assert_eq!(first.state, TargetState::Missing);
    let clock = entries.clock().await.expect("query answered");
    assert_eq!(gander.roots().await, Ok(Vec::new()));
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "the program has no lease", || connections(&mut client) == 1);

    let _dir = daemon.kill();
    let error = gander.watch(&root).await.expect_err("the daemon is gone");
    let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
    fs::write(&path, "x").expect("file written");
    let hears_of_it = async {
        loop {
            let seen = changes.next().await.expect("the watch goes on");
            if seen.state.stat().is_some_and(|stat| stat.size == 1) {
                return seen;
            }
        }
    };
    let seen = timeout(limit, hears_of_it).await.expect("it is reported");
    let file = File::open(settings.path()).expect("the file is there");
    assert!(seen.matches_file(&file).expect("metadata read"));

    let query = Query { since: Some(clock), sync: SyncMode::Crawl, ..Query::default() };
    let result = entries.query(query).await.expect("the watch goes on");
    let Changes::Delta { changed, .. } = &result.changes else { panic!("{result:?}") };
    let is_listed = changed.iter().any(|file| file.path.as_bytes() == b"settings");
    assert!(is_listed, "{changed:?}");

    let first_file = unused.watch_file(&path).await.expect("a first watch can start");
    let seen = first_file.query().await.expect("query answered");
    assert_eq!(seen.state.stat().map(|stat| stat.size), Some(1));
    let entries = unused.watch_entries(&root).await.expect("directory watched");
    entries.clock().await.expect("query answered");
}

// <llm-prose>
/// When the daemon's listen queue is temporarily full, Linux returns a distinct error,
/// whereas other Unix systems report it as if no daemon were running.
// </llm-prose>
#[cfg(unix)]
#[tokio::test]
async fn a_daemon_whose_queue_is_full_is_tried_again() {
    let dir = TempDir::new().expect("directory created");
    let path = dir.path().join("sock");
    let address = SocketAddrUnix::new(&path).expect("the path is short enough");
    let new_socket = || {
        let socket = socket(AddressFamily::UNIX, SocketType::STREAM, None);
        socket.expect("socket created")
    };
    let listener = new_socket();
    bind(&listener, &address).expect("socket bound");
    listen(&listener, 1).expect("the socket listens");
    let mut queued = Vec::new();
    loop {
        let client = new_socket();
        ioctl_fionbio(&client, true).expect("the socket doesn't block");
        if connect(&client, &address).is_err() {
            break;
        }
        queued.push(client);
        assert!(queued.len() < 1_000, "the queue is full at some point");
    }

    let mut connecting = pin!(Gander::connect_to(&path));
    let first_try = poll_fn(|cx| Poll::Ready(connecting.as_mut().poll(cx))).await;
    assert!(first_try.is_pending(), "it tries again: {first_try:?}");
    for _ in &queued {
        accept(&listener).expect("a client is waiting");
    }
    let accepting = thread::spawn(move || accept(&listener).map(drop));
    let error = connecting.await.expect_err("there is no answer");
    let Error::CantConnect(ConnectError::Failed { .. }) = &error else {
        panic!("{error:?}")
    };
    accepting.join().expect("no panic").expect("the library has connected");
}
