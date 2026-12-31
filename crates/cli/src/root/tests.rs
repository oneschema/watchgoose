// SPDX-License-Identifier: MPL-2.0
mod losses;

use super::{actor::Look, *};
use crate::{
    registry::{
        IdleAnswer, IfNotWatched,
        testing::{TestRoot, block, watched_paths},
    },
    value::Value,
};
use rustix::io::Errno as RawErrno;
use std::{
    fs::{self},
    future::ready,
    mem,
    path::PathBuf,
    pin::pin,
};
use tokio::{select, time::timeout};
use watchy::{Errno, ErrnoKind, Error as LibraryError, Wait};

#[test]
fn a_timeout_covers_waiting_for_the_library() {
    let test = TestRoot::new();
    let timeout = Duration::from_millis(50);
    let held = test.root.hold_syncs();
    fs::write(test.root.path().join("file"), "").expect("file written");
    let result = block(
        test.root
            .update(SyncMode::Events, Some(TimeLimit::since(Instant::now(), timeout))),
    );
    let error = result.expect_err("the sync has to wait");
    assert_eq!(error.to_string(), SyncError::TimedOut(timeout).to_string());
    drop(held);
    block(test.root.update(SyncMode::Normal, None)).expect("syncs go on");
}

#[test]
fn an_answer_never_has_a_newer_clock_than_its_files() {
    let test = TestRoot::new();
    let root = &test.root;
    let snapshot = root.view_for_test();
    fs::write(root.path().join("file"), "").expect("file written");
    block(root.update(SyncMode::Normal, None)).expect("the root is there");
    assert!(root.now(&snapshot) <= snapshot.clock().tick());
    assert!(root.now(&root.view_for_test()) > snapshot.clock().tick());
}

// <llm-prose>
/// The sync with the returned mode may still be running when this returns.
// </llm-prose>
fn wait_for_mode(root: &Root) -> SyncMode {
    let requested = root.hooks().sync_requested.clone();
    loop {
        let modes = mem::take(&mut root.hooks().requested_modes);
        if let Some(mode) = modes.first() {
            return *mode;
        }
        let requested =
            async { timeout(Duration::from_secs(30), requested.notified()).await };
        block(requested).expect("something asks for a sync");
    }
}

// <llm-prose>
/// Creates `file` in the root with a hard link outside it, so writes through `link`
/// generate no event.
// </llm-prose>
struct LinkedFile {
    _outside: tempfile::TempDir,
}

impl LinkedFile {
    fn new(root: &Root) -> Self {
        let outside = tempfile::tempdir().expect("directory created");
        let link = outside.path().join("link");
        fs::write(&link, "old").expect("file written");
        fs::hard_link(&link, root.path().join("file")).expect("link created");
        block(root.update(SyncMode::Normal, None)).expect("the root can be read");
        Self { _outside: outside }
    }
}

// <llm-prose>
// Two hard links make `file` uncovered so watchy runs background checks, and an active
// `wait` ensures another check is always scheduled.
// </llm-prose>
#[test]
fn the_status_says_when_the_next_check_is_due() {
    let test = TestRoot::new();
    let root = &test.root;
    let _linked = LinkedFile::new(root);
    let after = root.view_for_test().clock();
    let never = Wait { after, settle: Duration::MAX, timeout: None };
    let status = block(async {
        let mut waiting = pin!(root.watched.wait(never));
        select! {
            biased;
            _ = &mut waiting => panic!("nothing settles for that long"),
            () = ready(()) => {}
        }
        root.status().await
    });
    let checks = status.as_object().and_then(|status| status.get("watchy_checks"));
    let checks = checks.and_then(Value::as_object).expect("the root is watched");
    for name in ["last_took_ms", "ms_since_last", "ms_until_next"] {
        assert!(checks[name].as_unsigned().is_some(), "{name}: {checks:?}");
    }
}

#[test]
fn a_daemon_that_exits_unwatches_its_roots() {
    let test = TestRoot::new();
    block(test.registry.shut_down());
    let error = block(test.root.watched.sync(SyncMode::Events, None));
    error.expect_err("the library doesn't watch the root any more");
}

#[test]
fn a_setting_makes_every_query_crawl() {
    for (config, chosen) in [
        (r#"{"watchy_always_crawl": false}"#, SyncMode::Normal),
        (r#"{"watchy_always_crawl": true}"#, SyncMode::Crawl),
    ] {
        let test = TestRoot::with_config(config);
        let root = &test.root;
        let take_modes = || mem::take(&mut root.hooks().requested_modes);
        take_modes();
        let long_enough = Freshness::Within(Duration::from_secs(60));
        block(root.sync(long_enough, Instant::now())).expect("the root can be read");
        assert_eq!(take_modes(), [chosen]);
        block(root.sync(Freshness::AllowStale, Instant::now()))
            .expect("the root has been read");
        assert_eq!(take_modes(), [SyncMode::None]);
        block(root.recrawl()).expect("the root can be read");
        assert_eq!(take_modes(), [SyncMode::Crawl]);
        block(root.inspect(|actor| actor.look = Look::SyncAt(Instant::now())));
        assert_eq!(wait_for_mode(root), SyncMode::Events, "nobody asks for this one");
    }
}

#[test]
fn only_losing_the_root_ends_the_watch() {
    let path = PathBuf::from("/root");
    for (error, expected) in [
        (RawErrno::NOENT, true),
        (RawErrno::NOTDIR, true),
        (RawErrno::LOOP, true),
        (RawErrno::STALE, true),
        (RawErrno::PERM, true),
        (RawErrno::ACCESS, true),
        (RawErrno::MFILE, false),
        (RawErrno::NFILE, false),
        (RawErrno::NOMEM, false),
        (RawErrno::IO, false),
    ] {
        let error = Errno::from_unix(error.raw_os_error());
        let unavailable = LibraryError::RootUnavailable { root: path.clone(), error };
        let unreadable = SyncError::from(unavailable);
        assert_eq!(unreadable.ends_watch(), expected, "{error}");
        assert_eq!(
            unreadable.to_string(),
            format!("opendir(/root) -> {error}. Root is inaccessible"),
        );
    }
    // <llm-prose>
    // Windows error 5 is access denied, and 303 means a delete is pending while a program
    // still has the file open. A pending delete can still be canceled, so we keep the
    // watch.
    // </llm-prose>
    for (error, expected) in [
        (Errno::new(ErrnoKind::Denied, 5), true),
        (Errno::new(ErrnoKind::Busy, 303), false),
    ] {
        let unavailable = LibraryError::RootUnavailable { root: path.clone(), error };
        assert_eq!(SyncError::from(unavailable).ends_watch(), expected, "{error:?}");
    }
}

#[test]
fn a_command_that_has_just_arrived_keeps_an_idle_root() {
    let test = TestRoot::new();
    let root = &test.root;
    let age = root.settings.idle_reap_age.expect("there is a default");
    let much_later = Instant::now() + 2 * age;
    let command = block(test.registry.resolve(root.path(), IfNotWatched::Fail));
    let command = command.expect("the root is watched");
    let answer = test.end_if_idle(much_later);
    let recheck = Duration::from_secs(3600);
    assert_eq!(answer, IdleAnswer::AskAgain(Some(much_later + recheck)));
    assert_eq!(watched_paths(&test.registry), [root.path()]);
    drop(command);

    assert_eq!(test.end_if_idle(much_later), IdleAnswer::Ended);
    assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
}

#[test]
fn the_idle_time_starts_when_a_command_ends() {
    let test = TestRoot::new();
    let age = test.root.settings.idle_reap_age.expect("there is a default");
    let command = test.begin_command();
    let before = Instant::now();
    drop(command);
    let answer = test.end_if_idle(before + age);
    let IdleAnswer::AskAgain(Some(idle_at)) = answer else {
        panic!("the root was used after `before`: {answer:?}");
    };
    assert!(idle_at > before + age);
    assert_eq!(test.end_if_idle(idle_at), IdleAnswer::Ended);
}
