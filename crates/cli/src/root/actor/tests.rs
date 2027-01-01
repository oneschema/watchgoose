// SPDX-License-Identifier: MPL-2.0

use super::{RootActor, imp::Look};
use crate::{
    events::{EventReceiver, EventSender, SessionEvent},
    names::SubscriptionName,
    registry::testing::{
        MovedAway, TestRoot, block, wait_until, watched_paths, write_unnoticed,
    },
    root::{Root, SyncError, guards::Registration, subscriber::RootEvent},
    value::Value,
};
use gander::SyncMode;
use std::{
    mem,
    path::PathBuf,
    slice,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

const FAILED: SyncError = SyncError::TimedOut(Duration::from_secs(1));
pub(super) const PATIENCE: Duration = Duration::from_secs(30);

pub(in crate::root) fn subscribe(root: &Arc<Root>) -> (Registration, EventReceiver) {
    let (events, received) = EventSender::new();
    let subscribed =
        block(root.subscribe(SubscriptionName::new("sub"), None, Value::Null, events));
    let (registration, _) = subscribed.expect("the root is watched");
    (registration, received)
}

fn root_event(event: SessionEvent) -> RootEvent {
    let SessionEvent::Subscription(announcement) = event else {
        panic!("a root only sends announcements: {event:?}");
    };
    announcement.event
}

pub(super) fn next_event(events: &mut EventReceiver) -> Option<RootEvent> {
    events.try_receive().map(root_event)
}

pub(super) fn wait_for_event(events: &mut EventReceiver) -> RootEvent {
    let event = block(async { timeout(PATIENCE, events.receive()).await });
    let event = event.expect("the subscriber hears of something");
    root_event(event.expect("the subscription goes on"))
}

// --- Looking for changes ---

#[test]
fn a_failure_is_followed_by_another_sync() {
    let test = TestRoot::new();
    let root = &test.root;
    {
        let mut hooks = root.hooks();
        hooks.requested_modes.clear();
        hooks.next_failure = Some(FAILED);
    }
    block(root.inspect(|actor| actor.look = Look::SyncAt(Instant::now())));
    wait_until("the root syncs again", || root.hooks().requested_modes.len() == 2);
    let modes = mem::take(&mut root.hooks().requested_modes);
    assert_eq!(modes, [SyncMode::Events, SyncMode::Events]);
}

// <llm-prose>
// The task can receive a failure and a later success in either order, and forgetting
// deletions can advance the view in between.
// </llm-prose>
#[test]
fn a_failure_that_is_over_doesnt_end_subscriptions() {
    for is_success_first in [false, true] {
        let test = TestRoot::new();
        let root = &test.root;
        let (_registration, _events) = subscribe(root);
        drop(MovedAway::new(root));
        let synced = block(root.sync_library(SyncMode::Events, None));
        let synced = synced.expect("the root is there again");
        block(root.watched.forget_deleted(Duration::ZERO)).expect("it is watched");
        block(root.inspect(move |actor| {
            let now = Instant::now();
            let fail = |actor: &mut RootActor| actor.handle_failure(now, &FAILED);
            if is_success_first {
                actor.note_synced(SyncMode::Events, &synced);
                fail(actor);
            } else {
                fail(actor);
                actor.note_synced(SyncMode::Events, &synced);
            }
            actor.end_stale_subscriptions(now + Duration::from_secs(3600));
        }));
        assert_eq!(block(root.subscriber_info()).len(), 1, "{is_success_first}");
        assert_eq!(root.warning(&root.view_for_test(), &[]), None);
    }
}

#[test]
fn subscriptions_end_without_a_second_failure() {
    let test = TestRoot::new();
    let (_registration, mut events) = subscribe(&test.root);
    let _away = MovedAway::new(&test.root);
    block(test.root.inspect(|actor| {
        actor.max_failing_sync = Duration::from_millis(100);
    }));
    let event = wait_for_event(&mut events);
    assert!(matches!(event, RootEvent::Failed { .. }), "{event:?}");
}

#[test]
fn nobody_reads_the_tree_again_for_a_root_without_listeners() {
    let test = TestRoot::new();
    let root = &test.root;
    let is_lossy = || root.view_for_test().events_lost_since().is_some();
    write_unnoticed(&test.root);
    let lost = root.view_for_test().clock();
    block(root.inspect(RootActor::start_wait));
    wait_until("the loss is announced", || {
        block(root.inspect(move |actor| actor.announced >= lost))
    });
    assert!(is_lossy());
    let view = root.view_for_test();
    let unlogged = block(root.inspect(move |actor| actor.losses.note(&view)));
    assert_eq!(unlogged, Vec::<String>::new(), "the loss is in the log");

    let (_registration, mut events) = subscribe(root);
    wait_for_event(&mut events);
    assert!(!is_lossy());
}

fn start_quiet_wait(root: &Root) -> CancellationToken {
    block(root.inspect(|actor| {
        // <llm-prose>
        // Any unannounced news would end the wait on its own.
        // </llm-prose>
        actor.announce().expect("the root is watched");
        actor.start_wait();
        actor.quiet_wait.clone().expect("nobody listens")
    }))
}

#[test]
fn a_new_listener_ends_the_wait_without_listeners() {
    let test = TestRoot::new();
    let wait = start_quiet_wait(&test.root);
    let _listener = test.root.settles();
    assert!(block(test.root.inspect(move |_| wait.is_cancelled())));
}

#[test]
fn a_new_subscriber_ends_the_wait_without_listeners() {
    let test = TestRoot::new();
    let wait = start_quiet_wait(&test.root);
    let (_registration, _events) = subscribe(&test.root);
    assert!(block(test.root.inspect(move |_| wait.is_cancelled())));
}

// --- Idle roots ---

pub(in crate::root) fn finish_jobs(root: &Arc<Root>) {
    wait_until("the jobs end", || !block(root.inspect(|actor| actor.is_busy())));
}

#[test]
fn a_root_that_keeps_failing_can_be_idle() {
    let test = TestRoot::new();
    let root = &test.root;
    let now = Instant::now();
    let age = root.idle_reap_age().expect("there is a default");
    block(root.inspect(move |actor| {
        actor.handle_failure(now, &FAILED);
        actor.ask_if_idle(now);
    }));
    finish_jobs(root);
    assert_eq!(watched_paths(&test.registry), slice::from_ref(&root.path()));
    block(root.inspect(move |actor| {
        actor.handle_failure(now + age, &FAILED);
        actor.ask_if_idle(now + age);
    }));
    block(root.closed());
    assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
}

#[test]
fn a_watch_goes_on_after_failures_have_ended_its_subscriptions() {
    let test = TestRoot::new();
    let root = &test.root;
    let (_registration, _events) = subscribe(root);
    let age = root.idle_reap_age().expect("there is a default");
    let _away = MovedAway::new(root);
    let fail_at = |now| {
        block(root.inspect(move |actor| {
            actor.end_stale_subscriptions(now);
            actor.ask_if_idle(now);
        }));
    };
    // <llm-prose>
    // By `first`, only the subscription keeps the root from being idle until the failure
    // below ends it.
    // </llm-prose>
    let first = Instant::now() + 2 * age;
    block(root.inspect(move |actor| actor.gave_up = Some(first)));
    fail_at(first);
    assert_eq!(block(root.subscriber_info()).len(), 1);
    let minute = Duration::from_secs(60);
    fail_at(first + minute);
    finish_jobs(root);
    assert_eq!(block(root.subscriber_info()), []);
    assert_eq!(watched_paths(&test.registry), slice::from_ref(&root.path()));

    // <llm-prose>
    // Later failures must not keep the root from going idle.
    // </llm-prose>
    fail_at(first + age);
    finish_jobs(root);
    assert_eq!(watched_paths(&test.registry), slice::from_ref(&root.path()));
    fail_at(first + minute + age);
    block(root.closed());
    assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
}
