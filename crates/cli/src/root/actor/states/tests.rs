// SPDX-License-Identifier: MPL-2.0

use crate::{
    error::CommandError,
    events::{EventReceiver, EventSender},
    names::{StateName, SubscriptionName},
    registry::testing::{TestRoot, block, wait_until, watched_paths},
    root::{
        Root, SyncError, TimeLimit,
        actor::{
            Message,
            tests::{PATIENCE, finish_jobs, next_event, subscribe, wait_for_event},
        },
        guards::{AssertedState, Registration},
        subscriber::{RootEvent, Subscriber},
    },
    states::{Departure, StateChange, Transition},
    value::Value,
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeSet, VecDeque},
    fs,
    path::PathBuf,
    pin::pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    sync::oneshot::{self, Receiver, error::TryRecvError},
    time::timeout,
};
use watchy::view::Tick;

fn state_changes(events: &mut EventReceiver) -> Vec<Arc<StateChange>> {
    let mut changes = Vec::new();
    while let Some(event) = next_event(events) {
        match event {
            RootEvent::State(change) => changes.push(change),
            RootEvent::Settled(settled) => settled.acknowledge(),
            RootEvent::Cancelled { .. } | RootEvent::Failed { .. } => {
                panic!("the subscription goes on: {event:?}")
            }
        }
    }
    changes
}

fn state_name(name: &str) -> StateName {
    StateName::new(name).expect("the name is short")
}

fn enter(root: &Root, name: &str) -> Receiver<Result<AssertedState, CommandError>> {
    let (reply, answer) = oneshot::channel();
    let limit = TimeLimit::new(Duration::from_secs(60));
    let name = state_name(name);
    root.send(Message::EnterState { name, metadata: None, limit, reply });
    answer
}

fn leave(root: &Root, state: AssertedState) -> Receiver<Option<SyncError>> {
    let (reply, answer) = oneshot::channel();
    let limit = TimeLimit::new(Duration::from_secs(60));
    let id = state.into_id();
    root.send(Message::LeaveState { id, metadata: None, limit, reply });
    answer
}

#[test]
fn a_state_can_be_entered_again_while_it_ends() {
    let test = TestRoot::new();
    let root = &test.root;
    let (_registration, mut events) = subscribe(root);
    let first = enter(root, "busy").blocking_recv().expect("there is an answer");
    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    let left = leave(root, first.expect("the name is free"));
    let second = enter(root, "busy");
    drop(held);
    assert_eq!(left.blocking_recv(), Ok(None));
    let second = second.blocking_recv().expect("there is an answer");
    let _second = second.expect("the first state is ending");
    let transitions = state_changes(&mut events).into_iter().map(|c| c.transition);
    let expected = [Transition::Enter, Transition::Leave, Transition::Enter];
    assert_eq!(transitions.collect::<Vec<_>>(), expected);
}

#[test]
fn a_client_is_only_in_a_state_once_subscribers_have_heard_of_it() {
    let test = TestRoot::new();
    let root = &test.root;
    let (_registration, mut events) = subscribe(root);
    let first = enter(root, "busy").blocking_recv().expect("there is an answer");
    let id = first.expect("the name is free").into_id();
    block(root.inspect(move |actor| actor.begin_leaving_state(id)));
    let mut second = enter(root, "busy");
    finish_jobs(root);
    assert_eq!(second.try_recv().err(), Some(TryRecvError::Empty));
    assert_eq!(state_changes(&mut events).len(), 1);

    let departure = Departure::Left { metadata: None };
    block(root.inspect(move |actor| actor.leave_state(id, departure)));
    let second = second.try_recv().expect("there is an answer");
    let _second = second.expect("the first state has ended");
    let transitions = state_changes(&mut events).into_iter().map(|c| c.transition);
    let expected = [Transition::Leave, Transition::Enter];
    assert_eq!(transitions.collect::<Vec<_>>(), expected);
}

#[test]
fn nothing_stays_behind_if_a_client_leaves_before_its_answer() {
    let test = TestRoot::new();
    let root = &test.root;
    let (_registration, mut events) = subscribe(root);
    let transitions_until_the_end = |events: &mut EventReceiver| {
        let mut transitions = Vec::new();
        loop {
            match wait_for_event(events) {
                RootEvent::State(change) => {
                    let is_abandoned = change.payload.contains_key("abandoned");
                    transitions.push((change.transition, is_abandoned));
                    if change.transition == Transition::Leave {
                        return transitions;
                    }
                }
                RootEvent::Settled(settled) => settled.acknowledge(),
                event @ (RootEvent::Cancelled { .. } | RootEvent::Failed { .. }) => {
                    panic!("the subscription goes on: {event:?}")
                }
            }
        }
    };
    for new_file in ["a", "b"] {
        let held = root.hold_syncs();
        fs::write(root.path().join(new_file), "").expect("file written");
        drop(enter(root, "busy"));
        held.wait_for_sync();
        assert_eq!(block(root.states()).len(), 1, "the name is reserved during the sync");
        drop(held);
        let expected = [(Transition::Enter, false), (Transition::Leave, true)];
        assert_eq!(transitions_until_the_end(&mut events), expected);
        assert_eq!(block(root.states()), []);

        let state = enter(root, "busy").blocking_recv().expect("there is an answer");
        drop(leave(root, state.expect("the name is free")));
        let expected = [(Transition::Enter, false), (Transition::Leave, false)];
        assert_eq!(transitions_until_the_end(&mut events), expected);
        assert_eq!(block(root.states()), []);
    }

    let (events, _) = EventSender::new();
    let registration = Registration::new(root);
    let name = SubscriptionName::new("other");
    let subscriber = Subscriber::new(name, registration.id(), None, Value::Null, events);
    let (reply, _) = oneshot::channel();
    root.send(Message::Subscribe { subscriber, registration, reply });
    // <llm-prose>
    // We need two requests to see the removal. Handling `Subscribe` drops `registration`
    // and queues `Unsubscribe`, so once the first request is answered, `Unsubscribe` is
    // guaranteed to run before the second.
    // </llm-prose>
    block(root.subscriber_info());
    assert_eq!(block(root.subscriber_info()).len(), 1);
}

#[test]
fn a_caller_hears_at_once_why_the_watch_has_ended() {
    let test = TestRoot::new();
    let root = &test.root;
    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    held.wait_for_sync();
    let error = block(async {
        let name = state_name("busy");
        let limit = TimeLimit::new(Duration::from_secs(60));
        let mut entering = pin!(root.enter_state(&name, None, limit));
        // <llm-prose>
        // A zero timeout still polls `entering` once, which sends the request.
        // </llm-prose>
        timeout(Duration::ZERO, &mut entering).await.expect_err("the sync is held");
        assert_eq!(root.states().await.len(), 1, "the name is reserved");
        root.registry.request_end(root, "the test ends it".into());
        entering.await.expect_err("the watch has ended")
    });
    let expected = SyncError::Ended("the test ends it".to_owned());
    assert_eq!(error, expected.for_state(&state_name("busy")));
    drop(held);
}

// <llm-prose>
// The second client's answer waits for the first client's state to end. Holding a sync
// prevents the library from ending the watch, so an answer that waited for the library
// wouldn't arrive within `PATIENCE`.
// </llm-prose>
#[test]
fn a_client_that_waits_for_another_state_hears_at_once_that_the_watch_has_ended() {
    let test = TestRoot::new();
    let root = &test.root;
    let first = enter(root, "busy").blocking_recv().expect("there is an answer");
    let id = first.expect("the name is free").into_id();
    block(root.inspect(move |actor| actor.begin_leaving_state(id)));
    let mut second = enter(root, "busy");
    finish_jobs(root);
    assert_eq!(second.try_recv().err(), Some(TryRecvError::Empty));

    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    held.wait_for_sync();
    root.registry.request_end(root, "the test ends it".into());
    let answer = block(async { timeout(PATIENCE, second).await });
    drop(held);
    answer.expect("the answer doesn't wait for the sync").expect_err("it is dropped");
}

#[test]
fn a_state_command_that_misses_the_root_ends_the_watch() {
    for is_leaving in [false, true] {
        let test = TestRoot::new();
        let root = &test.root;
        let limit = TimeLimit::new(Duration::from_secs(60));
        let name = state_name("busy");
        let state = is_leaving.then(|| {
            let state = block(root.enter_state(&name, None, limit));
            state.expect("the state isn't asserted")
        });
        let (_registration, mut events) = subscribe(root);
        fs::remove_dir_all(root.path()).expect("directory removed");
        let has_failed = match state {
            Some(state) => block(root.leave_state(state, None, limit)).is_some(),
            None => block(root.enter_state(&name, None, limit)).is_err(),
        };
        assert!(has_failed);
        assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
        block(root.closed());
        let Some(RootEvent::Cancelled { reason }) = next_event(&mut events) else {
            panic!("the subscriber hears that the watch has ended");
        };
        assert!(reason.contains("Root is inaccessible"), "{reason}");
    }
}

#[derive(Default)]
struct Clients {
    entering: VecDeque<(&'static str, Receiver<Result<AssertedState, CommandError>>)>,
    leaving: Vec<Receiver<Option<SyncError>>>,
    held: Vec<AssertedState>,
}

impl Clients {
    fn step(&mut self, tc: &TestCase, root: &Arc<Root>, step: usize) {
        let name = tc.draw(gs::sampled_from(vec!["a", "b"]));
        match tc.draw(gs::integers::<u8>().max_value(9)) {
            0..=2 => self.entering.push_back((name, enter(root, name))),
            3 => drop(enter(root, name)),
            4 | 5 => self.receive_answer(),
            6 if !self.held.is_empty() => {
                self.leaving.push(leave(root, self.held.remove(0)));
            }
            7 if !self.held.is_empty() => drop(leave(root, self.held.remove(0))),
            8 if !self.held.is_empty() => drop(self.held.remove(0)),
            _ => {
                let path = root.path().join(step.to_string());
                fs::write(path, "").expect("file written");
            }
        }
    }

    fn receive_answer(&mut self) {
        let Some((name, answer)) = self.entering.pop_front() else { return };
        match answer.blocking_recv().expect("there is an answer") {
            Ok(state) => self.held.push(state),
            Err(error) => {
                let expected =
                    format!("state {name} is already Asserted or PendingEnter");
                assert_eq!(error, CommandError::failed(expected));
            }
        }
    }
}

#[hegel::test(test_cases = 200)]
fn subscribers_hear_of_states_in_order(tc: TestCase) {
    let test = TestRoot::new();
    let root = &test.root;
    let (_registration, mut events) = subscribe(root);
    let mut clients = Clients::default();
    for step in 0..tc.draw(gs::integers::<usize>().max_value(20)) {
        clients.step(&tc, root, step);
    }
    while !clients.entering.is_empty() {
        clients.receive_answer();
    }
    for answer in clients.leaving {
        assert_eq!(answer.blocking_recv(), Ok(None));
    }
    clients.held.clear();
    wait_until("all states end", || block(root.states()).is_empty());

    let mut asserted = BTreeSet::new();
    let mut latest = Tick(0);
    let mut has_just_ended = None;
    for change in state_changes(&mut events) {
        let ended = has_just_ended.replace(change.name.clone());
        match change.transition {
            // <llm-prose>
            // A held-back `Enter` keeps the tick from when its state began, which can be
            // older than `latest`.
            // </llm-prose>
            Transition::Enter if ended.as_ref() == Some(&change.name) => {}
            Transition::Enter | Transition::Leave => {
                assert!(change.tick >= latest, "{change:?} comes after {latest:?}");
            }
        }
        latest = latest.max(change.tick);
        let is_news = match change.transition {
            Transition::Enter => asserted.insert(change.name.clone()),
            Transition::Leave => asserted.remove(&change.name),
        };
        assert!(is_news, "{change:?} changes something");
    }
    assert_eq!(asserted, BTreeSet::new());
}
