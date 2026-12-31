// SPDX-License-Identifier: MPL-2.0

mod doubts;
mod forgotten_clocks;
mod lost_events;
mod merge_bases;
mod resuming;
mod states;

use super::*;
use crate::{
    registry::testing::{
        TestRoot, block, git, rename_during_failing_sync, rename_with_gates,
    },
    session::testing::{TestSession, a_minute, assert_files, files_in, fold, sub},
    value::object,
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    path::{Path, PathBuf},
    time::SystemTime,
};

// <llm-prose>
/// PCRE gives up after too many steps on the file `write_slow_name` creates, causing
/// queries with this pattern to fail.
// </llm-prose>
fn slow_pattern() -> Value {
    Value::Array(vec![Value::text("pcre"), Value::text("(a+)+$")])
}

fn since_main() -> Value {
    let scm = Value::object([("mergebase-with", Value::text("main"))]);
    Value::object([("scm", scm)])
}

fn write_slow_name(test: &TestSession) {
    let path = test.root.path().join("a".repeat(20) + "b");
    fs::write(path, "").expect("file written");
    block(test.root.sync_fully(None)).expect("the root can be read");
}

// <llm-prose>
/// `TestSession`'s helpers always subscribe as `sub`, so this frees that name.
// </llm-prose>
fn rename_subscription(test: &mut TestSession, name: &str) {
    let mut renamed = test.session.subscriptions.remove(&sub()).expect("it exists");
    renamed.name = SubscriptionName::new(name);
    test.session.subscriptions.insert_overwrite(renamed);
}

#[test]
fn a_failed_command_pauses_nothing() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    test.take_messages();
    for invalid in [Value::Bool(true), Value::Int(1)] {
        let changes = Value::object([("sub", Value::Bool(true)), ("unknown", invalid)]);
        let request = vec![Value::text("debug-set-subscriptions-paused"), changes];
        let answer = test.answer(request);
        assert!(answer.contains_key("error"), "{answer:?}");
    }
    test.write_and_announce("file");
    assert_files(&test.handle_events(), &["file"]);
}

#[test]
fn a_setting_decides_if_a_name_can_be_used_twice() {
    for must_be_unique in [false, true] {
        let config =
            format!(r#"{{"enforce_unique_subscription_names": {must_be_unique}}}"#);
        let mut test = TestSession::on(TestRoot::with_config(&config));
        let id = |test: &TestSession| {
            let subscription = test.session.subscriptions.get(&sub());
            subscription.expect("it exists").registration.id()
        };
        test.subscribe_to_files(&[], &[]);
        let first = id(&test);
        let files = Value::Array(["type", "f"].map(Value::text).to_vec());
        let second = test.subscribe(files, &[], &[]);
        let message = "subscription name 'sub' is not unique";
        if must_be_unique {
            assert_eq!(second, Err(CommandError::failed(message)));
            assert_eq!(id(&test), first);
        } else {
            let messages = second.expect("the old subscription is replaced");
            assert_eq!(messages[0]["warning"], Value::text(message));
            assert_ne!(id(&test), first);
        }
        assert_eq!(block(test.root.subscriber_info()).len(), 1);
    }
}

#[test]
fn a_flush_sends_the_changes_that_its_own_sync_found() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    test.take_messages();
    fs::write(test.root.path().join("file"), "").expect("file written");
    let renamed = test.root.clone();
    test.root.hooks().before_search = Some(Box::new(move || {
        rename_during_failing_sync(&renamed, "file", "renamed");
    }));
    assert_files(&test.flush_with_command(60_000)[..1], &["file"]);
    block(test.root.sync_fully(None)).expect("the root can be read");
    assert_files(&test.take_messages(), &["file", "one", "renamed", "two"]);
}

// --- Git's lock file ---

#[test]
fn a_subscription_waits_for_the_lock_file() {
    for (since, defer_vcs, waits) in [
        (Value::Null, false, false),
        (Value::Null, true, true),
        (since_main(), false, true),
    ] {
        let mut test = TestSession::new();
        let dir = test.root.path().to_owned();
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let spec = object([
            ("since", since),
            ("expression", Value::Array(["suffix", "c"].map(Value::text).to_vec())),
            ("fields", Value::Array(vec![Value::text("name")])),
        ]);
        test.subscribe_with(&spec, defer_vcs, false, &[], &[])
            .expect("the subscription is valid");
        test.take_messages();

        let position = |test: &TestSession| {
            let subscription = test.session.subscriptions.get(&sub());
            subscription.expect("it exists").position
        };
        let before = position(&test);
        test.write(".git/index.lock");
        test.write_and_announce("new.c");
        let during = test.handle_events();
        if waits {
            assert_eq!(during, []);
            assert_eq!(position(&test), before, "`new.c` hasn't been passed on");
        } else {
            assert_files(&during, &["new.c"]);
        }

        fs::remove_file(dir.join(".git/index.lock")).expect("file removed");
        block(test.root.sync_fully(None)).expect("the root can be read");
        block(test.root.tell_subscribers());
        assert_files(&test.handle_events(), if waits { &["new.c"] } else { &[] });
    }
}

// --- Changes of the directory itself ---

// <llm-prose>
// A directory is briefly moved to `relative_root`'s parent. For `a/b`, the client may
// have seen `a/b/x` there, even though events name only `a`.
// </llm-prose>
#[test]
fn a_missing_directory_that_was_there_for_a_while_is_announced() {
    for (relative_root, asks) in [("a/b", false), ("a/b", true), ("c/d/e", true)] {
        let mut test = TestSession::new();
        fs::create_dir(test.root.path().join("c")).expect("directory created");
        block(test.root.sync_fully(None)).expect("the root can be read");
        test.subscribe_below(relative_root, asks);
        test.take_messages();
        let outside = tempfile::tempdir().expect("directory created");
        let outside = outside.path().join("moved");
        let top = Path::new(relative_root).parent().expect("it has a parent");
        let inside = test.root.path().join(top);
        fs::create_dir_all(outside.join("b/x")).expect("directories created");
        fs::rename(&outside, &inside).expect("directory moved");
        fs::rename(&inside, &outside).expect("directory moved");
        block(test.root.sync_fully(None)).expect("the root can be read");
        block(test.root.tell_subscribers());
        assert_eq!(test.handle_events().len(), usize::from(asks), "{relative_root}");
    }
}

#[test]
fn a_directory_change_from_before_a_state_is_announced() {
    for (relative_root, asks) in [("", false), ("", true), ("src", true)] {
        let mut test = TestSession::new();
        let dir = test.root.path().join(relative_root);
        fs::create_dir_all(&dir).expect("directory created");
        block(test.root.sync_fully(None)).expect("the root can be read");
        test.subscribe_below(relative_root, asks);
        test.take_messages();
        // <llm-prose>
        // Because nothing inside the directory changes, there is no path to hold.
        // </llm-prose>
        let dir = File::open(dir).expect("the directory can be opened");
        dir.set_modified(SystemTime::UNIX_EPOCH).expect("time set");
        block(test.root.sync_fully(None)).expect("the root can be read");
        test.enter("checkout");
        let messages = test.handle_events();
        let has_files = messages.iter().map(|message| message.contains_key("files"));
        let expected = if asks { &[true, false][..] } else { &[false] };
        assert_eq!(has_files.collect::<Vec<_>>(), expected, "{messages:?}");
    }
}

// --- Failing queries ---

#[test]
fn a_subscription_that_cant_start_leaves_the_old_one_alone() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    write_slow_name(&test);
    test.subscribe(slow_pattern(), &[], &[]).expect_err("the query fails");
    assert_eq!(block(test.root.subscriber_info()).len(), 1);
    test.write_and_announce("later");
    let messages = test.handle_events();
    assert!(files_in(&messages).contains(Path::new("later")), "{messages:?}");
}

#[test]
fn a_failing_subscription_doesnt_lose_the_changes_of_others() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    rename_subscription(&mut test, "healthy");
    test.subscribe(slow_pattern(), &[], &[]).expect("there is no file yet");
    test.write("file");
    write_slow_name(&test);

    let names = ["healthy", "sub", "sub"].map(Value::text);
    let options = Value::object([
        ("sync_timeout", Value::Int(60_000)),
        ("subscriptions", Value::Array(names.to_vec())),
    ]);
    let root = Value::path(test.root.path());
    let request = vec![Value::text("flush-subscriptions"), root, options];
    let messages = block(test.session.answer(&Value::Array(request))).into_messages();
    let [changes, ended, answer] = messages.as_slice() else {
        panic!("there is a message for each subscription, and an answer: {messages:?}");
    };
    assert_eq!(changes["subscription"], Value::text("healthy"));
    assert_eq!(ended["subscription"], Value::text("sub"));
    assert_eq!(ended["canceled"], Value::Bool(true));
    assert!(ended.contains_key("error"));
    assert_eq!(answer["synced"], Value::Array(vec![Value::text("healthy")]));
}

// --- Syncs that fail halfway ---

// <llm-prose>
// The sync after a failed one crawls. If that crawl fails too, the newest view lacks the
// contents of any directory it couldn't open (such as `.git`'s lock file), though the
// directory itself is in the view.
// </llm-prose>
#[test]
fn nothing_is_sent_from_a_view_that_lacks_files() {
    for defer_vcs in [false, true] {
        let mut test = TestSession::new();
        for name in [".git", "dir"] {
            fs::create_dir(test.root.path().join(name)).expect("directory created");
        }
        for name in [".git/index.lock", "dir/file", "a"] {
            test.write(name);
        }
        let spec = object([
            ("expression", Value::Array(["type", "f"].map(Value::text).to_vec())),
            ("fields", Value::Array(["name", "exists"].map(Value::text).to_vec())),
        ]);
        let messages = test.subscribe_with(&spec, defer_vcs, false, &[], &[]);
        let mut files = BTreeSet::new();
        fold(&mut files, &messages.expect("the subscription is valid"));
        let before = files.clone();

        rename_with_gates(&test.root, "a", "b", ["one", "two"]);
        rename_with_gates(&test.root, "b", "c", ["three", "four"]);
        block(test.root.tell_subscribers());
        assert_eq!(test.handle_events(), []);

        fs::remove_file(test.root.path().join(".git/index.lock")).expect("file removed");
        block(test.root.sync_fully(None)).expect("the root can be read");
        // <llm-prose>
        // The root's task announces recovery before answering `states()`.
        // </llm-prose>
        block(test.root.states());
        fold(&mut files, &test.handle_events());
        let names = ["c", "dir/file", "four", "one", "three", "two"].map(PathBuf::from);
        assert_eq!(files, names.into(), "{before:?} was known before");
    }
}
