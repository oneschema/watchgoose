// SPDX-License-Identifier: MPL-2.0

use super::imp::{rename_subscription, since_main, slow_pattern, write_slow_name};
use crate::{
    error::CommandError,
    names::SubscriptionName,
    registry::testing::{TestRoot, block, git},
    root::RequestedSync,
    session::{
        subscription::FlushOutcome,
        testing::{TestSession, a_minute, assert_files, sub},
    },
    value::{Object, Value, object},
};
use std::{
    fs, slice,
    sync::{Arc, mpsc},
};

fn subscribed_since_main(
    expression: Value,
    defer: &[&str],
    drop: &[&str],
) -> (TestSession, Value) {
    let mut test = TestSession::new();
    let dir = test.root.path();
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["commit", "-q", "--allow-empty", "-m", "one"]);
    git(dir, &["switch", "-q", "-c", "work"]);
    let spec = object([
        ("since", since_main()),
        ("expression", expression),
        ("fields", Value::Array(vec![Value::text("name")])),
    ]);
    let messages = test
        .subscribe_with(&spec, false, false, defer, drop)
        .expect("the subscription is valid");
    let base = base_of(&messages[1]);
    (test, base)
}

fn c_files() -> Value {
    Value::Array(["suffix", "c"].map(Value::text).to_vec())
}

fn base_of(message: &Object) -> Value {
    let scm = message["clock"].get("scm").expect("the clock has a merge base");
    scm.get("mergebase").expect("the merge base is known").clone()
}

fn move_main(test: &TestSession) -> Value {
    let dir = test.root.path();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "two"]);
    git(dir, &["update-ref", "refs/heads/main", "HEAD"]);
    Value::text(git(dir, &["rev-parse", "HEAD"]))
}

#[track_caller]
fn assert_message(message: &Object, base: &Value, files: &[&str], warning: Option<&str>) {
    assert_eq!(message.get("canceled"), None, "{message:?}");
    assert_eq!(base_of(message), *base, "{message:?}");
    assert_eq!(message["is_fresh_instance"], Value::Bool(false), "{message:?}");
    assert_files(slice::from_ref(message), files);
    let listed = message["files"].as_array().expect("there is a list");
    assert_eq!(listed.len(), files.len(), "each file is listed once: {message:?}");
    let given = message.get("warning").and_then(Value::as_str);
    match warning {
        None => assert_eq!(given, None),
        Some(text) => {
            let given = given.expect("there is a warning");
            assert!(given.contains(text), "{given}");
        }
    }
}

#[track_caller]
fn only(messages: Vec<Object>) -> Object {
    let [message] = <[Object; 1]>::try_from(messages).expect("there is one message");
    message
}

#[test]
fn a_new_merge_base_is_announced_once_git_works_again() {
    let (mut test, first) = subscribed_since_main(c_files(), &[], &[]);
    let config = test.root.path().join(".git/config");
    let working = fs::read(&config).expect("Git has a config file");
    test.write("a.c");
    let second = move_main(&test);

    fs::write(&config, "[broken").expect("file written");
    test.write_and_announce("b.c");
    let message = only(test.handle_events());
    assert_message(&message, &first, &["a.c", "b.c"], Some("bad config line"));
    block(test.root.tell_subscribers());
    assert_eq!(test.handle_events(), [], "the client knows that Git fails");

    fs::write(&config, working).expect("file written");
    block(test.root.tell_subscribers());
    let message = only(test.handle_events());
    assert_message(&message, &second, &["b.c"], None);
    block(test.root.tell_subscribers());
    assert_eq!(test.handle_events(), []);
}

#[test]
fn a_client_without_new_files_hears_that_git_fails_and_works_again() {
    let (mut test, base) = subscribed_since_main(c_files(), &[], &[]);
    git(test.root.path(), &["branch", "-q", "-m", "main", "away"]);
    block(test.root.tell_subscribers());
    let message = only(test.handle_events());
    assert_message(&message, &base, &[], Some("no commit is called `main`"));
    git(test.root.path(), &["branch", "-q", "-m", "away", "main"]);
    block(test.root.tell_subscribers());
    assert_message(&only(test.handle_events()), &base, &[], None);
}

// <llm-prose>
// Because the client missed a forgotten deletion, watchgoose can't build a delta from its
// clock, but it can still compare the tree with the new merge base.
// </llm-prose>
#[test]
fn a_new_merge_base_after_a_forgotten_deletion_gives_a_fresh_message() {
    for is_empty_if_fresh in [false, true] {
        let (mut test, first) = subscribed_since_main(c_files(), &[], &[]);
        if is_empty_if_fresh {
            let mut subscription =
                test.session.subscriptions.get_mut(&sub()).expect("it exists");
            Arc::make_mut(&mut subscription.query).empty_on_fresh_instance = true;
        }
        test.write("gone.c");
        test.write("committed.c");
        fs::remove_file(test.root.path().join("gone.c")).expect("file removed");
        block(test.root.sync_fully(None)).expect("the root can be read");
        test.forget_deleted();
        let second = move_main(&test);
        test.write("new.c");
        block(test.root.tell_subscribers());
        let message = only(test.handle_events());
        assert_eq!(message["is_fresh_instance"], Value::Bool(true), "{message:?}");
        let since = message["since"].get("scm").and_then(|scm| scm.get("mergebase"));
        assert_eq!(since, Some(&first), "{message:?}");
        assert_eq!(base_of(&message), second, "{message:?}");
        let expected: &[_] = if is_empty_if_fresh { &[] } else { &["new.c"] };
        assert_files(&[message], expected);
        block(test.root.tell_subscribers());
        assert_eq!(test.handle_events(), []);
    }
}

// <llm-prose>
// A message containing only held changes doesn't query Git, so the `again.c` message
// still carries the old warning even after `main` is restored.
// </llm-prose>
#[test]
fn held_changes_are_sent_although_git_fails() {
    let (mut test, base) = subscribed_since_main(c_files(), &["build"], &["checkout"]);
    let build = test.enter("build");
    test.write_and_announce("held.c");
    let checkout = test.enter("checkout");
    test.write_and_announce("dropped.c");
    test.leave(checkout);
    test.leave(build);
    git(test.root.path(), &["branch", "-q", "-m", "main", "away"]);
    test.write_and_announce("new.c");
    let warning = Some("no commit is called `main`");
    assert_message(&only(test.file_messages()), &base, &["held.c", "new.c"], warning);

    git(test.root.path(), &["branch", "-q", "-m", "away", "main"]);
    let build = test.enter("build");
    test.write_and_announce("again.c");
    let checkout = test.enter("checkout");
    test.leave(build);
    assert_message(&only(test.file_messages()), &base, &["again.c"], warning);
    test.leave(checkout);
    assert_message(&only(test.file_messages()), &base, &[], None);
}

#[test]
fn each_flush_says_that_git_fails() {
    let (mut test, base) = subscribed_since_main(c_files(), &[], &[]);
    git(test.root.path(), &["branch", "-q", "-m", "main", "away"]);
    for _ in 0..2 {
        let warning = Some("no commit is called `main`");
        assert_message(&only(test.take_messages()), &base, &[], warning);
    }
    git(test.root.path(), &["branch", "-q", "-m", "away", "main"]);
    assert_message(&only(test.take_messages()), &base, &[], None);
    assert_eq!(test.take_messages(), []);
}

#[test]
fn a_flush_has_one_time_limit_for_all_subscriptions() {
    let (mut test, first) = subscribed_since_main(c_files(), &[], &[]);
    rename_subscription(&mut test, "compared");
    test.subscribe(c_files(), &[], &[]).expect("the subscription is valid");
    test.write("a.c");
    let second = move_main(&test);
    test.write("b.c");

    let limit = a_minute();
    let (release, released) = mpsc::channel::<()>();
    test.root.hooks().before_comparison = Some(Box::new(move || {
        limit.end();
        released.recv().expect_err("nothing is sent");
    }));
    let sync = RequestedSync { snapshot: test.root.snapshot_for_test(), limit };
    let mut flush = |name: &str| {
        let name = SubscriptionName::new(name);
        let outcome = block(test.session.flush(&name, sync.clone()));
        match outcome.expect("the subscription exists") {
            FlushOutcome::Synced(message) => message,
            outcome @ (FlushOutcome::NothingToSend
            | FlushOutcome::Dropped { .. }
            | FlushOutcome::Failed(_)) => panic!("there is news: {outcome:?}"),
        }
    };
    let warning = Some("wasn't compared with the merge base within 60000 milliseconds");
    assert_message(&flush("compared"), &first, &["a.c", "b.c"], warning);
    assert_files(&[flush("sub")], &["a.c", "b.c"]);
    let warning = Some("didn't find the merge base within 60000 milliseconds");
    assert_message(&flush("compared"), &first, &[], warning);
    drop(release);

    let messages = test.flush_with_command(0);
    let [message, answer] = messages.as_slice() else {
        panic!("there is a message and an answer: {messages:?}");
    };
    assert_message(message, &second, &["b.c"], None);
    assert_eq!(answer["synced"], Value::Array(vec![Value::text("compared")]));
}

// <llm-prose>
// Writing the file during `checkout` drops it from normal updates, so only the merge-base
// comparison evaluates `slow_pattern` against it.
// </llm-prose>
#[test]
fn an_expression_that_fails_still_ends_the_subscription() {
    let (mut test, _) = subscribed_since_main(slow_pattern(), &[], &["checkout"]);
    let checkout = test.enter("checkout");
    write_slow_name(&test);
    test.leave(checkout);
    let dir = test.root.path();
    git(dir, &["commit", "-q", "--allow-empty", "-m", "two"]);
    git(dir, &["update-ref", "refs/heads/main", "HEAD"]);
    let messages = test.handle_events();
    let message = messages.last().expect("there is a message");
    assert_eq!(message["canceled"], Value::Bool(true), "{message:?}");
    let error = message["error"].as_str().expect("there is an error");
    assert!(error.contains("(a+)+$"), "{error}");
}

#[test]
fn an_answer_from_after_the_end_of_the_watch_is_discarded() {
    let (mut test, _) = subscribed_since_main(c_files(), &[], &[]);
    test.write("a.c");
    move_main(&test);
    end_watch_before_the_next_search(&test);
    block(test.root.tell_subscribers());
    let message = only(test.handle_events());
    assert_cancelled(&message, "sub");
}

#[test]
fn a_subscription_hears_that_its_repository_and_then_its_root_is_deleted() {
    let (mut test, base) = subscribed_since_main(c_files(), &[], &[]);
    let dir = test.root.path().to_owned();
    fs::remove_dir_all(dir.join(".git")).expect("directory removed");
    test.write_and_announce("a.c");
    let warning = Some("This root does not support SCM-aware queries.");
    assert_message(&only(test.handle_events()), &base, &["a.c"], warning);

    fs::remove_dir_all(&dir).expect("directory removed");
    block(test.root.sync_fully(None)).expect_err("the root is gone");
    let message = only(test.handle_events());
    assert_eq!(message["canceled"], Value::Bool(true), "{message:?}");
    let reason = message["reason"].as_str().expect("there is a reason");
    assert!(reason.contains("Root is inaccessible"), "{reason}");
    assert_eq!(message.get("error"), None, "{message:?}");
}

// --- The end of the watch ---

fn end_watch_before_the_next_search(test: &TestSession) {
    let root = test.root.clone();
    let registry = test.test_root.registry.clone();
    test.root.hooks().before_search = Some(Box::new(move || {
        let ended = block(registry.end_watch(&root, "the test ends it"));
        ended.expect("the root is watched");
    }));
}

#[track_caller]
fn assert_cancelled(message: &Object, name: &str) {
    assert_eq!(message["subscription"], Value::text(name), "{message:?}");
    assert_eq!(message["canceled"], Value::Bool(true), "{message:?}");
    assert_eq!(message["reason"], Value::text("the test ends it"), "{message:?}");
    for field in ["error", "files", "clock"] {
        assert_eq!(message.get(field), None, "{message:?}");
    }
}

#[test]
fn a_flush_delivers_no_files_after_the_end_of_the_watch() {
    let mut test = TestSession::new();
    let names = ["a", "b", "sub"];
    for name in ["a", "b"] {
        test.subscribe(c_files(), &[], &[]).expect("the subscription is valid");
        rename_subscription(&mut test, name);
    }
    test.subscribe(c_files(), &[], &[]).expect("the subscription is valid");
    test.write("a.c");
    let root = test.root.clone();
    let registry = test.test_root.registry.clone();
    test.root.hooks().before_search = Some(Box::new(move || {
        let ended = block(registry.end_watch(&root, "the test ends it"));
        ended.expect("the root is watched");
        root.hooks().before_search = Some(Box::new(|| {}));
    }));
    let mut messages = test.flush_with_command(60_000);
    let answer = messages.pop().expect("there is an answer");
    assert!(test.root.hooks().before_search.is_some(), "no other search starts");
    assert_eq!(messages.len(), names.len(), "{messages:?}");
    for (message, name) in messages.iter().zip(names) {
        assert_cancelled(message, name);
    }
    for list in ["synced", "no_sync_needed", "dropped"] {
        assert_eq!(answer[list], Value::Array(Vec::new()), "{answer:?}");
    }
    assert_eq!(test.handle_events(), []);
}

#[test]
fn a_subscription_doesnt_start_after_the_end_of_the_watch() {
    let mut test = TestSession::new();
    test.write("a.c");
    end_watch_before_the_next_search(&test);
    let error = Err(CommandError::query_exec("the test ends it"));
    assert_eq!(test.subscribe(c_files(), &[], &[]), error);
    assert_eq!(test.handle_events(), []);
}

#[test]
fn a_subscription_doesnt_survive_a_view_of_another_watch() {
    let (mut test, _) = subscribed_since_main(c_files(), &[], &[]);
    test.write("a.c");
    move_main(&test);
    let other = TestRoot::new();
    let sync =
        RequestedSync { snapshot: other.root.snapshot_for_test(), limit: a_minute() };
    let outcome = block(test.session.flush(&sub(), sync));
    let outcome = outcome.expect("the subscription exists");
    let FlushOutcome::Failed(message) = outcome else {
        panic!("the subscription ends: {outcome:?}");
    };
    let error = message["error"].as_str().expect("there is an error");
    assert!(error.contains("from another watch"), "{message:?}");
}

// --- Outages at an unusual moment ---

// <llm-prose>
// Because the first message had no files, the client never saw `early.c`. Once Git
// recovers, the next message has `is_fresh_instance: false`, yet still reports everything
// differing from the new merge base, including `early.c`.
// </llm-prose>
#[test]
fn a_recovery_after_a_fresh_message_without_files_has_all_differences() {
    let (mut test, first) = subscribed_since_main(c_files(), &[], &[]);
    {
        let subscription = test.session.subscriptions.get_mut(&sub());
        let query = &mut subscription.expect("it exists").query;
        Arc::make_mut(query).empty_on_fresh_instance = true;
    }
    let dir = test.root.path().to_owned();
    git(&dir, &["branch", "-q", "-m", "main", "away"]);
    test.write("early.c");
    test.write("gone.c");
    fs::remove_file(dir.join("gone.c")).expect("file removed");
    block(test.root.sync_fully(None)).expect("the root can be read");
    test.forget_deleted();
    block(test.root.tell_subscribers());
    let message = only(test.handle_events());
    assert_eq!(message["is_fresh_instance"], Value::Bool(true), "{message:?}");
    assert_eq!(base_of(&message), first);
    assert!(message.contains_key("warning"), "{message:?}");
    assert_files(&[message], &[]);

    git(&dir, &["commit", "-q", "--allow-empty", "-m", "two"]);
    git(&dir, &["branch", "-q", "main"]);
    let second = Value::text(git(&dir, &["rev-parse", "HEAD"]));
    test.write_and_announce("late.c");
    let files = ["early.c", "late.c"];
    assert_message(&only(test.handle_events()), &second, &files, None);
}

#[test]
fn a_flush_during_a_dropped_state_keeps_the_warning() {
    let (mut test, base) = subscribed_since_main(c_files(), &["build"], &["checkout"]);
    git(test.root.path(), &["branch", "-q", "-m", "main", "away"]);
    let warning = Some("no commit is called `main`");
    assert_message(&only(test.take_messages()), &base, &[], warning);
    git(test.root.path(), &["branch", "-q", "-m", "away", "main"]);

    let build = test.enter("build");
    test.write_and_announce("held.c");
    let checkout = test.enter("checkout");
    test.write_and_announce("dropped.c");
    test.handle_events();
    let limit = a_minute();
    limit.end();
    let outcome = test.flush(limit).expect("the subscription exists");
    let FlushOutcome::Dropped { earlier: Some(message) } = outcome else {
        panic!("a change is held: {outcome:?}");
    };
    assert_message(&message, &base, &["held.c"], warning);
    test.leave(checkout);
    test.leave(build);
    assert_message(&only(test.file_messages()), &base, &[], None);
}
