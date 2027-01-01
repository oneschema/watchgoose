// SPDX-License-Identifier: MPL-2.0

use super::imp::{slow_pattern, write_slow_name};
use crate::{
    events::{SessionEvent, SubscriptionEvent},
    names::StateName,
    registry::testing::{MovedAway, TestRoot, block},
    root::{RootEvent, SyncError},
    session::{
        Session, StateArgs, response,
        subscription::FlushOutcome,
        testing::{TestSession, a_minute, assert_files, sub},
    },
    states::{StateChange, Transition},
    value::{Object, Value},
};
use std::{fs, mem, os::unix::fs::symlink, slice, sync::Arc, time::Duration};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(30);

#[test]
fn dropped_changes_are_the_ones_during_the_state() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    test.write_and_announce("before");
    let id = test.enter("busy");
    assert_files(&test.take_messages(), &["before"]);

    test.write_and_announce("during");
    test.leave(id);
    test.write_and_announce("after");
    assert_files(&test.take_messages(), &["after"]);
}

#[test]
fn a_change_after_a_state_is_announced_even_if_the_client_is_busy() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    let id = test.enter("busy");
    test.handle_events();
    test.write_and_announce("during");
    test.leave(id);
    test.write_and_announce("after");
    assert_files(&test.handle_events(), &["after"]);
}

#[test]
fn a_change_that_is_announced_before_the_state_ends_isnt_dropped() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    test.enter("busy");
    test.handle_events();
    let ended_at = test.root.latest_clock().tick;
    test.write_and_announce("after");
    assert_files(&test.handle_events(), &[]);

    // <llm-prose>
    // The subscription still considers `busy` asserted, so we deliver a synthetic `Leave`
    // event at `ended_at`, before `after` was written.
    // </llm-prose>
    let subscription = test.session.subscriptions.get(&sub()).expect("it exists");
    let leave = StateChange {
        transition: Transition::Leave,
        name: StateName::new("busy").expect("the name is short"),
        tick: ended_at,
        payload: Object::new(),
    };
    let event = SessionEvent::Subscription(SubscriptionEvent {
        name: sub(),
        id: subscription.registration.id(),
        event: RootEvent::State(Arc::new(leave)),
    });
    block(test.session.handle_event(event));
    assert_files(&test.take_messages(), &["after"]);
}

#[test]
fn a_state_that_never_began_drops_nothing() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    let name = StateName::new("busy").expect("the name is short");
    let id = block(test.root.inspect(move |actor| actor.begin_state(&name)));
    test.write("pending");
    let id = id.expect("the state isn't asserted");
    block(test.root.inspect(move |actor| actor.abandon_begin_state(id)));
    assert_files(&test.take_messages(), &["pending"]);
}

#[test]
fn a_state_that_begins_during_another_sends_nothing_that_is_dropped() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["first", "second"]);
    let first = test.enter("first");
    test.write("during first");
    let second = test.enter("second");
    assert_files(&test.handle_events(), &[]);

    test.write("during both");
    test.leave(first);
    test.leave(second);
    test.write_and_announce("after");
    assert_files(&test.take_messages(), &["after"]);
}

#[test]
fn deferred_changes_survive_a_state_that_drops_changes() {
    for leaves_deferring_state_first in [false, true] {
        let mut test = TestSession::new();
        test.subscribe_to_files(&["build"], &["checkout"]);
        let build = test.enter("build");
        test.write_and_announce("deferred");
        let checkout = test.enter("checkout");
        assert_files(&test.handle_events(), &[]);

        test.write_and_announce("dropped");
        // <llm-prose>
        // Watchgoose remembers only the last two changes of a path, so two writes here
        // erase the record that `deferred` changed before `checkout`.
        // </llm-prose>
        test.write("deferred");
        test.write_and_announce("deferred");
        assert_files(&test.handle_events(), &[]);

        if leaves_deferring_state_first {
            test.leave(build);
            assert_files(&test.handle_events(), &["deferred"]);
            test.leave(checkout);
            assert_files(&test.handle_events(), &[]);
        } else {
            test.leave(checkout);
            assert_files(&test.handle_events(), &[]);
            test.leave(build);
            assert_files(&test.handle_events(), &["deferred"]);
        }
        test.write_and_announce("after");
        assert_files(&test.take_messages(), &["after"]);
    }
}

#[test]
fn a_message_about_held_changes_has_a_clock_from_before_later_ones() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    test.write("before");
    let id = test.enter("busy");
    test.write("during");
    test.leave(id);
    test.write("after");
    let messages = test.handle_events();
    let first = messages.first().expect("the subscription hears about `before`");
    assert_files(slice::from_ref(first), &["before"]);

    let state = messages.iter().find(|message| message.contains_key("state-enter"));
    let state = state.expect("the subscription hears about the state");
    assert_eq!(first["clock"], state["clock"]);
}

#[test]
fn a_file_that_is_held_twice_is_still_new() {
    let mut test = TestSession::new();
    let files = Value::Array(["type", "f"].map(Value::text).to_vec());
    test.subscribe_to_fields(&["name", "new"], files, &["build"], &["checkout"])
        .expect("the subscription is valid");
    let build = test.enter("build");
    for _ in 0..2 {
        test.write("file");
        let checkout = test.enter("checkout");
        test.leave(checkout);
    }
    test.leave(build);
    let messages = test.handle_events();
    let tables = messages.iter().filter_map(|message| {
        let Value::Table(table) = message.get("files")? else {
            panic!("the subscription asks for two fields: {message:?}");
        };
        Some(table)
    });
    let rows: Vec<&[Value]> = tables.flat_map(|table| table.rows()).collect();
    assert_eq!(rows, [[Value::Bytes(b"file".to_vec()), Value::Bool(true)].as_slice()]);
}

fn state_args(sync_timeout: Duration) -> StateArgs {
    let name = StateName::new("busy").expect("the name is short");
    StateArgs { name, metadata: None, sync_timeout }
}

const LONG_ENOUGH: Duration = Duration::from_secs(60);
// <llm-prose>
/// Makes `enter_state` and `leave_state` syncs fail. The `state-enter` and `state-leave`
/// commands replace a `sync_timeout` of 0 with the default instead.
// </llm-prose>
const TOO_SHORT: Duration = Duration::ZERO;

#[test]
fn a_state_starts_and_ends_after_what_the_client_did_before() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    let root = test.root.path().to_owned();
    let write = |name: &str| fs::write(root.join(name), "").expect("file written");
    write("before");
    let command = test.test_root.begin_command();
    block(test.session.enter_state(command, state_args(LONG_ENOUGH)))
        .expect("the state isn't asserted");
    assert_files(&test.take_messages(), &["before"]);

    write("during");
    let command = test.test_root.begin_command();
    let sync_error = block(test.session.leave_state(command, state_args(LONG_ENOUGH)));
    assert_eq!(sync_error, Ok(None));
    block(test.root.sync_fully(None)).expect("the root can be read");
    assert_files(&test.take_messages(), &[]);
}

#[test]
fn a_client_that_has_the_answer_is_in_the_next_state() {
    for timeout in [60_000, 0] {
        let mut test = TestSession::new();
        test.subscribe_to_files(&[], &["busy"]);
        let root = test.root.path().to_owned();
        let write = |name| fs::write(root.join(name), "").expect("file written");
        write("before");
        for (command, next_file) in [("state-enter", "during"), ("state-leave", "after")]
        {
            let options = Value::object([
                ("name", Value::text("busy")),
                ("sync_timeout", Value::Int(timeout)),
            ]);
            let request = [Value::text(command), Value::path(&root), options];
            let answer = test.answer(request.to_vec());
            assert_eq!(answer.get("error"), None);
            write(next_file);
        }
        block(test.root.sync_fully(None)).expect("the root can be read");
        assert_files(&test.take_messages(), &["after", "before"]);
    }
}

#[test]
fn a_write_between_two_states_isnt_dropped() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["checkout", "update"]);
    let mut first = test.other_session();
    let mut second = test.other_session();
    let root = test.root.path().to_owned();
    let run = |session: &mut Session, command: &str, state: &str| {
        let request = [Value::text(command), Value::path(&root), Value::text(state)];
        let answers =
            block(session.answer(&Value::Array(request.to_vec()))).into_messages();
        assert_eq!(answers[0].get("error"), None);
    };
    run(&mut first, "state-enter", "checkout");
    run(&mut first, "state-leave", "checkout");
    fs::write(root.join("between"), "").expect("file written");
    run(&mut second, "state-enter", "update");
    run(&mut second, "state-leave", "update");
    assert_files(&test.take_messages(), &["between"]);
}

#[test]
fn a_change_during_a_state_is_dropped_although_an_older_one_is_still_ending() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    let first = test.enter("busy");
    block(test.root.inspect(move |actor| actor.begin_leaving_state(first)));
    let second = test.enter("busy");
    test.leave(first);
    test.write_and_announce("during");
    assert_files(&test.handle_events(), &[]);
    test.leave(second);
    assert_files(&test.take_messages(), &[]);
}

#[test]
fn a_state_ends_even_if_its_sync_fails() {
    let mut test = TestSession::new();
    let command = test.test_root.begin_command();
    block(test.session.enter_state(command, state_args(LONG_ENOUGH)))
        .expect("the state isn't asserted");
    // <llm-prose>
    // Holding a sync simulates a slow one while `leave_state` runs. With a zero timeout,
    // `leave_state`'s own sync fails without calling the library, and `leave_state` must
    // not wait for the held sync or the test blocks forever.
    // </llm-prose>
    let held = test.root.hold_syncs();
    fs::write(test.root.path().join("file"), "").expect("file written");
    held.wait_for_sync();
    let command = test.test_root.begin_command();
    let sync_error = block(test.session.leave_state(command, state_args(TOO_SHORT)));
    assert_eq!(sync_error, Ok(Some(SyncError::TimedOut(TOO_SHORT))));
    assert_eq!(block(test.root.states()), []);
    drop(held);
}

// <llm-prose>
// With a symlink as the parent directory, finding the root requires resolving the path,
// which `hold_lookups` blocks.
// </llm-prose>
#[test]
fn a_state_ends_even_if_its_root_cant_be_looked_up() {
    let mut test = TestSession::new();
    let path = Value::path(test.root.path());
    let request = |command| vec![Value::text(command), path.clone(), Value::text("busy")];
    assert_eq!(test.answer(request("state-enter")).get("error"), None);
    let above = test.root.path().parent().expect("the root is in a directory").to_owned();
    let away = above.with_added_extension("away");
    fs::rename(&above, &away).expect("directory renamed");
    symlink(&away, &above).expect("symlink created");
    let lookups = test.test_root.registry.hold_lookups();
    let leave = Value::Array(request("state-leave"));
    let answer = block(async { timeout(PATIENCE, test.session.answer(&leave)).await });
    drop(lookups);
    fs::remove_file(&above).expect("symlink removed");
    fs::rename(&away, &above).expect("directory renamed back");
    let answer = answer.expect("it doesn't wait for the lookup").into_messages();
    assert_eq!(answer[0].get("error"), None);
    assert_eq!(block(test.root.states()), []);
}

#[test]
fn a_state_can_be_entered_again_after_its_sync_failed() {
    let mut test = TestSession::new();
    let command = test.test_root.begin_command();
    let failed = block(test.session.enter_state(command, state_args(TOO_SHORT)));
    failed.expect_err("the client hears that the state hasn't begun");
    assert_eq!(block(test.root.states()), []);

    let command = test.test_root.begin_command();
    block(test.session.enter_state(command, state_args(LONG_ENOUGH)))
        .expect("the state isn't asserted");
    assert_eq!(block(test.root.states()).len(), 1);
}

#[test]
fn a_state_ends_even_if_the_answer_cant_be_sent() {
    let mut test = TestSession::new();
    for (command, states_after) in [("state-enter", 1), ("state-leave", 0)] {
        let root = Value::path(test.root.path());
        let request = vec![Value::text(command), root, Value::text("busy")];
        drop(block(test.session.answer(&Value::Array(request))));
        assert_eq!(block(test.root.states()).len(), states_after, "{command}");
    }
}

#[test]
fn the_end_of_an_old_watch_doesnt_end_a_new_subscription() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    block(test.test_root.registry.end_watch(&test.root, "the test ends it"))
        .expect("the registry is running");
    let other = TestRoot::new();
    let old_root = mem::replace(&mut test.root, other.root.clone());
    test.subscribe_to_files(&[], &[]);
    assert_eq!(test.handle_events(), Vec::<Object>::new());
    let outcome = test.flush(a_minute());
    assert_eq!(outcome, Ok(FlushOutcome::NothingToSend));
    drop(old_root);
}

#[test]
fn subscriptions_end_if_the_root_cant_be_synced_for_a_minute() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    let away = MovedAway::new(&test.root);
    let failing = test.root.view_for_test().failing().expect("the root is gone");
    let look_after = |secs| {
        let now = failing.since + Duration::from_secs(secs);
        block(test.root.inspect(move |actor| actor.end_stale_subscriptions(now)));
    };
    look_after(59);
    assert_eq!(block(test.root.subscriber_info()).len(), 1);
    look_after(60);
    assert_eq!(block(test.root.subscriber_info()), []);
    let messages = test.handle_events();
    let [message] = messages.as_slice() else {
        panic!("there is one message: {messages:?}");
    };
    assert_eq!(message["canceled"], Value::Bool(true));
    let reason = message["error"].as_str().expect("there is a reason");
    assert!(reason.contains(&failing.error.to_string()), "{reason}");
    drop(away);
    block(test.root.sync_fully(None)).expect("the root is still watched");
}

#[test]
fn a_subscription_hears_that_its_watch_has_ended() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    block(test.test_root.registry.end_watch(&test.root, "the test ends it"))
        .expect("the registry is running");
    let expected = response([
        ("unilateral", Value::Bool(true)),
        ("canceled", Value::Bool(true)),
        ("subscription", Value::text("sub")),
        ("root", Value::path(test.root.path())),
        ("reason", Value::text("the test ends it")),
    ]);
    assert_eq!(test.handle_events(), [expected]);
}

#[test]
fn a_subscription_hears_of_states_before_the_end_of_its_watch() {
    for drop in [&[][..], &["busy"]] {
        let mut test = TestSession::new();
        let files = Value::Array(vec![Value::text("type"), Value::text("f")]);
        test.subscribe_to_fields(&["name", "content.sha1hex"], files, &[], drop)
            .expect("the subscription is valid");
        test.write_and_announce("a");
        let id = test.enter("busy");
        test.leave(id);
        block(test.test_root.registry.end_watch(&test.root, "the test ends it"))
            .expect("the registry is running");
        // <llm-prose>
        // The hash of this file needs another sync, which fails now.
        // </llm-prose>
        fs::write(test.root.path().join("a"), "longer").expect("file written");
        let messages = test.handle_events();
        let heard = messages.iter().filter(|message| !message.contains_key("files"));
        let heard: Vec<_> = heard
            .flat_map(|message| {
                ["state-enter", "state-leave", "canceled"].map(|key| (key, message))
            })
            .filter(|(key, message)| message.contains_key(*key))
            .map(|(key, _)| key)
            .collect();
        assert_eq!(heard, ["state-enter", "state-leave", "canceled"], "{messages:?}");
    }
}

#[test]
fn a_subscription_that_has_ended_doesnt_keep_the_root() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    assert_eq!(block(test.root.subscriber_info()).len(), 1);
    assert!(test.session.unsubscribe(&sub()));
    assert_eq!(block(test.root.subscriber_info()), []);

    test.subscribe(slow_pattern(), &[], &[]).expect("there is no file yet");
    write_slow_name(&test);
    let outcome = test.flush(a_minute()).expect("the subscription exists");
    let FlushOutcome::Failed(_) = outcome else { panic!("the query fails: {outcome:?}") };
    assert_eq!(block(test.root.subscriber_info()), []);

    test.subscribe_to_files(&[], &[]);
    let TestSession { session, root, .. } = test;
    drop(session);
    assert_eq!(block(root.subscriber_info()), []);
}
