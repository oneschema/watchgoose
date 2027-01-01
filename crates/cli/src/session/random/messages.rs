// SPDX-License-Identifier: MPL-2.0

use super::{
    answers::Meanwhile,
    client::{Edge, Transition},
    listing::Promise,
    roots::Announcing,
    steps::OnState,
    world::{CLIENTS, PATIENCE, World},
};
use crate::{
    events::{SessionEvent, SubscriptionEvent},
    registry::testing::block,
    root::RootEvent,
    value::{Object, Value},
};
use std::{collections::BTreeSet, time::Duration};
use tokio::time::timeout;
use watchy::{RelPath, view::Tick};

// <llm-prose>
/// The first background check, after at least 10 seconds, can report a recent write
/// again.
// </llm-prose>
const BEFORE_FIRST_CHECK: Duration = Duration::from_secs(8);

impl World {
    pub(super) fn announce(&mut self) {
        match self.announcing {
            Announcing::WhenTold => {
                let announced = block(self.root.inspect(|actor| actor.announce()));
                announced.expect("the root is watched");
            }
            Announcing::ByItself => {}
        }
    }

    pub(super) fn deliver(&mut self, client: usize) {
        while let Some(event) = self.clients[client].events.try_receive() {
            let changed_at = tick_of_state(&event);
            let handled = self.clients[client].session.handle_event(event);
            let messages = block(async { timeout(PATIENCE, handled).await });
            for message in messages.expect("the event is handled in time") {
                self.receive(client, &message, changed_at);
            }
        }
        for followed in self.clients[client].subscriptions.values_mut() {
            let missing = followed.unheard.drain(..).filter(|next| next.is_certain);
            let missing: Vec<Transition> = missing.collect();
            assert!(missing.is_empty(), "each state is announced: {missing:#?}");
        }
    }

    pub(super) fn deliver_to_all(&mut self) {
        for client in 0..CLIENTS {
            self.deliver(client);
        }
    }

    fn receive(&mut self, client: usize, message: &Object, changed_at: Option<Tick>) {
        assert_eq!(message["unilateral"], Value::Bool(true));
        assert_eq!(message["root"], Value::path(self.root.path()));
        if message.contains_key("canceled") {
            assert!(self.is_watch_over, "the subscription goes on: {message:?}");
            assert_eq!(message.get("error"), None);
            assert!(message.contains_key("reason"));
            let followed = self.clients[client].subscription_in(message);
            assert!(followed.unheard.iter().all(|next| !next.is_certain));
            let name = message["subscription"].as_str().expect("a name is text");
            self.clients[client].subscriptions.remove(name);
            return;
        }
        if message.contains_key("files") {
            self.receive_files(client, message, Delivery::Event);
            return;
        }
        let root = self.root.path().to_owned();
        let followed = self.clients[client].subscription_in(message);
        let was_dropping = followed.does(OnState::Drop, &followed.asserted);
        let Transition { edge, state, moment, .. } = followed.hear(message, &root);
        let begins_to_drop = edge == Edge::Enter
            && followed.policies[&state] == OnState::Drop
            && !was_dropping;
        if begins_to_drop && followed.listing.has_dropped_since(moment) {
            // <llm-prose>
            // This message arrived late, so the daemon may send extra files.
            // </llm-prose>
            followed.drops_exactly = false;
        }
        let is_boundary = begins_to_drop
            // <llm-prose>
            // If the daemon was behind, the message's clock is newer than the state and
            // `at_boundary` would expect too much.
            // </llm-prose>
            && changed_at == Some(Tick(tick_of(&message["clock"])))
            && !followed.is_holding()
            && !followed.defers_vcs;
        let clock = message["clock"].clone();
        let mut listing = followed.listing.clone();
        if is_boundary {
            listing = listing.at_boundary(clock, moment, &self.disk);
        } else {
            listing.clock = clock;
        }
        self.save(listing, None);
    }

    pub(super) fn receive_files(
        &mut self,
        client: usize,
        message: &Object,
        delivery: Delivery,
    ) {
        match delivery {
            Delivery::Event => self.look(),
            // <llm-prose>
            // The disk may have changed since the flush, and the caller knows which state
            // the flush must match.
            // </llm-prose>
            Delivery::Flush(_) => {}
        }
        // <llm-prose>
        // Spawning a trigger's command can inherit a file descriptor the test is writing
        // to, delaying the close event. For a file written during a state, that event can
        // arrive after the state ends, and the daemon rightly reports it.
        // </llm-prose>
        let has_started_commands = !self.builds.is_empty() || !self.old_builds.is_empty();
        let is_exact = !self.may_repeat
            && self.announcing == Announcing::WhenTold
            && self.root.watched_for() < BEFORE_FIRST_CHECK
            && !has_started_commands;
        let is_locked = self.is_lock_known;
        let followed = self.clients[client].subscription_in(message);
        if delivery == Delivery::Event {
            let is_holding = followed.is_holding() || (followed.defers_vcs && is_locked);
            assert!(!is_holding, "nothing is sent now: {message:?}\n{followed:#?}");
            // <llm-prose>
            // With `Announcing::ByItself`, the root can have crawled again since this
            // message.
            // </llm-prose>
            if self.announcing == Announcing::WhenTold {
                let is_torn = self.root.view_for_test().is_torn();
                assert!(!is_torn, "files can be missing now: {message:?}");
            }
        }
        let is_exact = is_exact
            && followed.drops_exactly
            && !followed.has_late_changes
            && followed.unheard.is_empty()
            && match delivery {
                Delivery::Event => true,
                Delivery::Flush(meanwhile) => meanwhile == Meanwhile::Nothing,
            };
        if is_exact {
            let mut leaked = followed.listing.leaked_in(message, &self.disk);
            if let Delivery::Flush(_) = delivery {
                // <llm-prose>
                // Like queries, flushes list files with doubts until the next check (see
                // "Files that changed too recently to trust" in `docs/design.md`).
                // </llm-prose>
                let view = self.root.view_for_test();
                leaked.retain(|path| {
                    let path = RelPath::new(path.as_str().as_bytes());
                    let file = view.file(&path.expect("the path is valid"));
                    !file.is_some_and(|file| file.has_doubt())
                });
            }
            assert!(leaked.is_empty(), "{leaked:?} are dropped: {message:?}");
        }
        followed.is_owed_a_message = false;
        followed.listing.fold(message, &self.disk);
        let listing = followed.listing.clone();
        self.save(listing, None);
    }

    pub(super) fn check_flush(
        &mut self,
        client: usize,
        only: Option<&'static str>,
        answer: &Object,
        meanwhile: Meanwhile,
    ) {
        let subscriptions = &self.clients[client].subscriptions;
        let names = |key: &str| {
            let names = answer[key].as_str_list().expect("the names are text");
            names.into_iter().collect::<BTreeSet<&str>>()
        };
        let dropped = names("dropped");
        let up_to_date: BTreeSet<&str> =
            names("synced").union(&names("no_sync_needed")).copied().collect();
        for (name, followed) in subscriptions {
            if only.is_some_and(|only| only != *name) {
                assert!(!dropped.contains(name) && !up_to_date.contains(name));
                continue;
            }
            let is_dropping = followed.does(OnState::Drop, &followed.asserted);
            assert_eq!(dropped.contains(name), is_dropping, "{answer:?}");
            assert_eq!(up_to_date.contains(name), !is_dropping, "{answer:?}");
            if meanwhile == Meanwhile::Nothing {
                followed.listing.check(&self.disk, Promise::Queried, self.may_be_made);
                assert!(!followed.is_owed_a_message || is_dropping, "{followed:#?}");
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Delivery {
    Event,
    Flush(Meanwhile),
}

fn tick_of_state(event: &SessionEvent) -> Option<Tick> {
    match event {
        SessionEvent::Subscription(SubscriptionEvent { event, .. }) => match event {
            RootEvent::State(change) => Some(change.tick),
            RootEvent::Settled(_)
            | RootEvent::Cancelled { .. }
            | RootEvent::Failed { .. } => None,
        },
        SessionEvent::Log(_) => None,
    }
}

pub(super) fn tick_of(clock: &Value) -> u64 {
    let tick = clock.as_str().and_then(|clock| clock.rsplit_once(':'));
    tick.expect("the tick comes last").1.parse().expect("a tick is a number")
}
