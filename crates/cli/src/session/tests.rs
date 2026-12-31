// SPDX-License-Identifier: MPL-2.0

use super::{testing::TestSession, *};
use crate::{
    registry::testing::{TestRoot, block, block_pool, small_runtime},
    utf8::AcceptedStrings,
};
use std::{
    borrow::Cow, collections::BTreeMap, ffi::OsStr, fs, os::unix::ffi::OsStrExt,
    path::Path, thread,
};
use tokio_util::sync::CancellationToken;
use watchy::SyncMode;

// --- Debug commands ---

impl TestSession {
    async fn debug(&mut self, command: &str) -> Object {
        let mut request = vec![Value::text(command)];
        if command != "debug-status" {
            request.push(Value::path(self.root.path()));
        }
        self.session.answer(&Value::Array(request)).await.into_messages().remove(0)
    }
}

fn object_in<'a>(object: &'a Object, field: &str) -> &'a Object {
    object[field].as_object().expect("it is an object")
}

#[test]
fn debug_status_answers_while_a_root_is_stuck() {
    let mut test = TestSession::new();
    let dir = tempfile::tempdir().expect("directory created");
    let watching = test.test_root.registry.resolve(dir.path(), IfNotWatched::Watch);
    let other = block(watching).expect("the root can be watched");
    block(other.update(SyncMode::Normal, None)).expect("the root can be read");
    let root = test.root.clone();
    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    thread::scope(|scope| {
        let stuck = scope.spawn(|| block(root.update(SyncMode::Normal, None)));
        held.wait_for_sync();
        let answer = block(test.debug("debug-status"));
        let roots = answer["roots"].as_array().expect("roots is a list");
        let roots = roots.iter().map(|status| {
            let status = status.as_object().expect("it is an object");
            (status["path"].as_path().expect("it is a path"), status)
        });
        let roots: BTreeMap<Cow<'_, Path>, &Object> = roots.collect();
        assert_eq!(roots.len(), 2, "{answer:?}");
        assert_eq!(roots[other.path()]["done_initial"], Value::Bool(true));
        // <llm-prose>
        // We don't assert that `other` has no sync running, because its task can start
        // one in the background.
        // </llm-prose>
        let syncs = object_in(roots[root.path()], "watchy_syncs");
        assert!(syncs["running_for_ms"].as_int().is_some(), "{syncs:?}");
        drop(held);
        stuck.join().expect("no panic").expect("the root can be read");
    });
}

#[test]
fn debug_commands_dont_need_the_blocking_pool() {
    let runtime = small_runtime();
    let test_root = TestRoot::on_runtime("{}", runtime.handle().clone());
    let mut test = TestSession::on(test_root);
    let release = block_pool(&runtime);
    runtime.block_on(async {
        let answer = test.debug("debug-status").await;
        let roots = answer["roots"].as_array().expect("roots is a list");
        assert_eq!(roots.len(), 1, "{answer:?}");
        let answer = test.debug("debug-root-status").await;
        assert!(!object_in(&answer, "root_status").is_empty());
        let answer = test.debug("debug-watcher-info").await;
        let info = object_in(&answer, "watcher-debug-info");
        assert!(!object_in(info, "watcher").is_empty());
    });
    drop(release);
    drop(test);
}

#[test]
fn debug_commands_dont_keep_a_root() {
    let mut test = TestSession::new();
    let before = test.test_root.end_if_idle(Instant::now());
    for command in ["debug-status", "debug-root-status", "debug-watcher-info"] {
        block(test.debug(command));
        let after = test.test_root.end_if_idle(Instant::now());
        assert_eq!(after, before, "{command} doesn't change when the root is idle");
    }
    block(test.debug("clock"));
    assert_ne!(test.test_root.end_if_idle(Instant::now()), before);
}

#[test]
fn a_root_that_isnt_utf8_doesnt_hide_the_others() {
    let mut test = TestSession::new();
    let dir = tempfile::tempdir().expect("directory created");
    let odd = dir.path().join(OsStr::from_bytes(b"\xff"));
    fs::create_dir(&odd).expect("directory created");
    let watching = test.test_root.registry.resolve(&odd, IfNotWatched::Watch);
    let _odd = block(watching).expect("the root can be watched");
    let listed = |answer: &Object| answer["roots"].as_array().map(<[Value]>::len);
    assert_eq!(listed(&block(test.debug("debug-status"))), Some(2));
    test.session.caller =
        Caller::client(CancellationToken::new(), AcceptedStrings::OnlyUtf8);
    let answer = block(test.debug("debug-status"));
    assert_eq!(listed(&answer), Some(1));
    let warning = answer["warning"].as_str().expect("it is a string");
    assert!(warning.contains("UTF-8"), "{warning}");
}

// --- A daemon that is exiting ---

#[test]
fn no_command_mistakes_a_daemon_that_exits_for_one_without_watches() {
    let mut test = TestSession::new();
    let root = Value::path(test.root.path());
    block(test.test_root.registry.shut_down());
    for (command, args) in [
        ("watch-list", vec![]),
        ("watch-del", vec![root.clone()]),
        ("watch-del-all", vec![]),
        ("debug-status", vec![]),
        ("debug-root-status", vec![root]),
    ] {
        let request = [Value::text(command)].into_iter().chain(args).collect();
        let answer = test.answer(request);
        let error = answer.get("error").and_then(Value::as_str);
        let error = error.unwrap_or_else(|| panic!("{command} fails: {answer:?}"));
        assert!(error.ends_with("the daemon is exiting"), "{command}: {error}");
    }
}
