// SPDX-License-Identifier: MPL-2.0

use super::{
    client::{Edge, Transition},
    commands::{May, Meaning},
    listing::{Listing, Promise},
    messages::Delivery,
    roots::Announcing,
    steps::{Generator, OnState, StateLabel, Sync},
    world::World,
};
use crate::value::{Object, Value};
use std::{collections::BTreeSet, iter, mem};

impl World {
    pub(super) fn conclude(
        &mut self,
        client: usize,
        meaning: Meaning,
        mut messages: Vec<Object>,
        may: May,
        meanwhile: Meanwhile,
    ) {
        // <llm-prose>
        // `subscribe` answers before sending files, while `flush-subscriptions` answers
        // after.
        // </llm-prose>
        let answer =
            messages.iter().position(|message| !message.contains_key("unilateral"));
        let answer = messages.remove(answer.expect("there is an answer"));
        if let Some(error) = answer.get("error") {
            assert_eq!(messages, [], "a command that fails has no other messages");
            self.check_error(client, &meaning, error, may);
            return;
        }
        let is_quiet = meanwhile == Meanwhile::Nothing;
        match meaning {
            Meaning::Query { listing, cursor, sync, asked_at } => {
                // <llm-prose>
                // Another query may have used the same cursor while this one ran.
                // </llm-prose>
                let mut listing =
                    cursor.map_or(listing, |cursor| self.cursors[cursor].clone());
                if is_quiet && self.lost_at.is_some_and(|lost| listing.moment < lost) {
                    let is_fresh = answer["is_fresh_instance"] == Value::Bool(true);
                    assert!(
                        is_fresh || sync == Sync::Skip,
                        "a clock from before a loss is useless: {answer:?}"
                    );
                }
                listing.moment = self.now;
                listing.fold(&answer, &self.disk);
                let is_synced = sync != Sync::Skip;
                if is_synced && is_quiet {
                    listing.check(&self.disk, Promise::Queried, self.may_be_made);
                    self.note_sync();
                }
                self.save(listing.clone(), is_synced.then_some(asked_at));
                if let Some(cursor) = cursor {
                    self.cursors.insert(cursor, listing);
                }
            }
            Meaning::QueryChosen { generator, listing } => {
                if is_quiet && !self.may_be_made {
                    listing.check_chosen(&answer, &self.disk, generator);
                }
            }
            Meaning::QueryCompared { mut listing } => {
                assert_eq!(answer["is_fresh_instance"], Value::Bool(true));
                listing.fold(&answer, &self.disk);
                if is_quiet {
                    listing.check(&self.disk, Promise::Queried, self.may_be_made);
                    self.note_sync();
                }
            }
            Meaning::Clock { interest, sync: _ } => {
                let mut listing = Listing::new(interest.of_names(), false);
                listing.clock = answer["clock"].clone();
                listing.look(&self.disk);
                self.save(listing, None);
            }
            Meaning::Subscribe { name, mut followed } => {
                assert_eq!(answer["subscribe"], Value::text(name));
                let asserted = answer["asserted-states"].as_str_list();
                let asserted = asserted.expect("the states have names");
                let expected = self
                    .states
                    .keys()
                    .filter(|state| followed.policies[state] != OnState::SendAnyway);
                if meanwhile != Meanwhile::Everything {
                    let expected: BTreeSet<&str> =
                        expected.map(|state| state.name()).collect();
                    let asserted: BTreeSet<&str> = asserted.iter().copied().collect();
                    assert_eq!(asserted, expected);
                }
                let states = StateLabel::ALL.into_iter();
                followed.asserted =
                    states.filter(|state| asserted.contains(&state.name())).collect();
                followed.drops_exactly = is_quiet;
                followed.listing.clock = answer["clock"].clone();
                followed.listing.list_directories(iter::empty(), &self.disk);
                assert!(messages.len() <= 1, "there is one list of files: {messages:?}");
                for message in &messages {
                    followed.listing.fold(message, &self.disk);
                }
                if is_quiet {
                    let listing = &followed.listing;
                    listing.check(&self.disk, Promise::Queried, self.may_be_made);
                    self.note_sync();
                }
                self.save(followed.listing.clone(), None);
                self.clients[client].subscriptions.insert(name, *followed);
            }
            Meaning::Unsubscribe { name } => {
                let removed = self.clients[client].subscriptions.remove(name);
                assert_eq!(answer["deleted"], Value::Bool(removed.is_some()));
            }
            Meaning::Flush { only } => {
                for message in messages {
                    self.receive_files(client, &message, Delivery::Flush(meanwhile));
                }
                if is_quiet {
                    self.note_sync();
                }
                self.check_flush(client, only, &answer, meanwhile);
            }
            Meaning::SetPaused { name, is_paused } => {
                let followed = self.clients[client].subscriptions.get_mut(name);
                let followed = followed.expect("only a known one is paused");
                let was_paused = mem::replace(&mut followed.is_paused, is_paused);
                let change = Value::object([
                    ("old", Value::Bool(was_paused)),
                    ("new", Value::Bool(is_paused)),
                ]);
                assert_eq!(answer["paused"], Value::object([(name, change)]));
            }
            Meaning::EnterState { state, metadata } => {
                let holder = self.states.insert(state, client);
                assert!(
                    holder.is_none() || meanwhile == Meanwhile::Everything,
                    "only one client at a time can be in {state:?}"
                );
                self.recent_states.insert(state);
                if is_quiet {
                    self.note_sync();
                }
                self.note_transition(Edge::Enter, state, Some(metadata), meanwhile);
            }
            Meaning::LeaveState { state, metadata } => {
                if self.states.get(&state) == Some(&client) {
                    self.states.remove(&state);
                }
                let warning = answer.get("warning").and_then(Value::as_str);
                let has_failed = warning.is_some_and(|w| w.contains("failed"));
                assert!(!has_failed || may == May::Fail, "{answer:?}");
                if has_failed {
                    self.expect_late_changes(state);
                } else if is_quiet {
                    self.note_sync();
                }
                self.note_transition(Edge::Leave, state, Some(metadata), meanwhile);
            }
        }
    }

    pub(super) fn check_error(
        &self,
        client: usize,
        meaning: &Meaning,
        error: &Value,
        may: May,
    ) {
        let is_expected = match meaning {
            Meaning::EnterState { state, .. } => self.recent_states.contains(state),
            Meaning::LeaveState { state, .. } => self.states.get(state) != Some(&client),
            // <llm-prose>
            // As in Watchman, a fresh `glob` query fails if `relative_root` isn't a
            // directory.
            // </llm-prose>
            Meaning::QueryChosen { generator: Generator::Glob, listing } => {
                listing.interest.relative_root.is_some()
            }
            Meaning::QueryChosen { .. }
            | Meaning::QueryCompared { .. }
            | Meaning::Query { .. }
            | Meaning::Clock { .. }
            | Meaning::Subscribe { .. }
            | Meaning::Unsubscribe { .. }
            | Meaning::Flush { .. }
            | Meaning::SetPaused { .. } => false,
        };
        assert!(is_expected || may == May::Fail, "{meaning:?} works: {error:?}");
    }

    pub(super) fn note_sync(&mut self) {
        self.is_lock_known = self.disk.is_locked();
        self.disk.note_sync(self.now);
    }

    pub(super) fn note_transition(
        &mut self,
        edge: Edge,
        state: StateLabel,
        metadata: Option<i64>,
        meanwhile: Meanwhile,
    ) {
        let is_overlapping = meanwhile == Meanwhile::Everything;
        let states: BTreeSet<StateLabel> = self.states.keys().copied().collect();
        let others: BTreeSet<StateLabel> =
            states.iter().copied().filter(|other| *other != state).collect();
        for client in &mut self.clients {
            // <llm-prose>
            // This state adds one announcement per subscription, so extra events mean the
            // daemon was behind.
            // </llm-prose>
            let had_events = client.events.len() > client.subscriptions.len();
            for followed in client.subscriptions.values_mut() {
                let policy = followed.policies[&state];
                let is_new = is_overlapping && followed.started == self.now;
                if is_new && policy != OnState::SendAnyway {
                    let is_asserted = followed.asserted.contains(&state);
                    if is_asserted == (edge == Edge::Enter) {
                        continue;
                    }
                }
                if edge == Edge::Enter && policy == OnState::Drop {
                    let is_exact = !had_events
                        && meanwhile == Meanwhile::Nothing
                        && self.announcing == Announcing::WhenTold;
                    let was_dropping = followed.does(OnState::Drop, &others);
                    followed.drops_exactly =
                        is_exact && (followed.drops_exactly || !was_dropping);
                }
                followed.unheard.push_back(Transition {
                    edge,
                    state,
                    metadata,
                    moment: self.now,
                    is_certain: !is_new || policy != OnState::SendAnyway,
                });
            }
        }
    }

    // <llm-prose>
    /// When an asserted state ends without a sync, a change made during it can be found
    /// and sent after the state ends.
    // </llm-prose>
    pub(super) fn expect_late_changes(&mut self, state: StateLabel) {
        for client in &mut self.clients {
            for followed in client.subscriptions.values_mut() {
                followed.has_late_changes |= followed.policies[&state] == OnState::Drop;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Meanwhile {
    Nothing,
    FilesChanged,
    Everything,
}
