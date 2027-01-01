// SPDX-License-Identifier: MPL-2.0

use super::{
    commands::May,
    disk::Change,
    interest::Interest,
    listing::Promise,
    roots::Announcing,
    steps::{Command, Pick, Source, StateLabel, Sync},
    world::{CLIENTS, PATIENCE, Saved, World},
};
use crate::registry::testing::block;
use std::{collections::BTreeSet, mem, thread, time::Instant};

impl World {
    pub(super) fn check(&mut self) {
        let everything = Command::Query {
            source: Source::New(Interest::everything()),
            sync: Sync::Normal,
            looks_itself: false,
        };
        self.ask(Pick::FIRST, everything.clone(), May::Succeed);
        if !self.builds.is_empty() {
            self.check_builds();
            self.ask(Pick::FIRST, everything, May::Succeed);
        }
        self.announce();
        match self.announcing {
            Announcing::WhenTold => {
                let mistakes = self.deliver_all();
                let disk = &self.disk;
                assert!(mistakes.is_empty(), "{mistakes:#?}\n{disk:#?}");
            }
            Announcing::ByItself => {
                self.wait_for("the clients hear of every change", Self::deliver_all);
            }
        }
    }

    pub(super) fn deliver_all(&mut self) -> Vec<String> {
        self.deliver_to_all();
        let states: BTreeSet<StateLabel> = self.states.keys().copied().collect();
        let mut mistakes = Vec::new();
        for (number, client) in self.clients.iter().enumerate() {
            for (name, followed) in &client.subscriptions {
                assert_eq!(followed.asserted, followed.policies_in(&states));
                if followed.is_holding() || (followed.defers_vcs && self.disk.is_locked())
                {
                    continue;
                }
                let listing = &followed.listing;
                let found =
                    listing.mistakes(&self.disk, Promise::Announced, self.may_be_made);
                if followed.is_owed_a_message {
                    mistakes.push(format!("client {number}, {name}: it gets no message"));
                }
                mistakes.extend(found.into_iter().map(|mistake| {
                    format!("client {number}, {name}: {mistake}\n{followed:#?}")
                }));
            }
        }
        mistakes
    }

    pub(super) fn let_go_and_check(mut self) {
        self.now.0 += 1;
        self.look();
        self.change(Change::UnlockVcs);
        for build in self.builds.values_mut() {
            build.release();
        }
        for (state, client) in self.states.clone() {
            let client = Pick::exactly(client);
            self.ask(client, Command::LeaveState(state), May::Succeed);
        }
        for client in 0..CLIENTS {
            let subscriptions = &self.clients[client].subscriptions;
            let names: Vec<&'static str> = subscriptions.keys().copied().collect();
            for name in names {
                let resume = Command::SetPaused { name, is_paused: false };
                self.ask(Pick::exactly(client), resume, May::Succeed);
            }
        }
        assert_eq!(block(self.root.states()), []);
        self.check();
        // <llm-prose>
        // Hard links or repeated reports can let a query list files that a subscription
        // hears about only at the next background check.
        // </llm-prose>
        if !self.may_repeat && !self.disk.has_linked() {
            self.check_terms_with_clocks();
        }
        for saved in mem::take(&mut self.saved) {
            self.now.0 += 1;
            self.saved = vec![saved];
            let resume = Command::Query {
                source: Source::Resume(Pick::FIRST),
                sync: Sync::Normal,
                looks_itself: false,
            };
            self.ask(Pick::FIRST, resume, May::Succeed);
        }
        for (cursor, listing) in self.cursors.clone() {
            let interest = listing.interest;
            let query = Command::QueryCursor { cursor, interest, sync: Sync::Normal };
            self.ask(Pick::FIRST, query, May::Succeed);
        }
        for (starts, build) in &self.old_builds {
            assert!(build.starts() <= *starts, "a deleted trigger doesn't run");
        }
    }

    pub(super) fn check_terms_with_clocks(&mut self) {
        for client in 0..CLIENTS {
            let subscriptions = &self.clients[client].subscriptions;
            let with_clocks = subscriptions
                .iter()
                .filter(|(_, followed)| followed.listing.interest.term.has_clock());
            let with_clocks: Vec<(&'static str, Interest)> = with_clocks
                .map(|(name, followed)| (*name, followed.listing.interest.clone()))
                .collect();
            for (name, interest) in with_clocks {
                let query = Command::Query {
                    source: Source::New(interest),
                    sync: Sync::Normal,
                    looks_itself: false,
                };
                self.ask(Pick::FIRST, query, May::Succeed);
                let Saved { listing: complete, .. } =
                    self.saved.last().expect("the query saves its list").clone();
                self.wait_for("a list is the same as a new one", |world| {
                    world.announce();
                    world.deliver(client);
                    let followed = &world.clients[client].subscriptions[name];
                    followed.listing.differences(&complete, &world.disk)
                });
            }
        }
    }

    pub(super) fn wait_for<F>(&mut self, what: &str, mistakes: F)
    where
        F: Fn(&mut Self) -> Vec<String>,
    {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let mistakes = mistakes(self);
            if mistakes.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: {mistakes:#?}\n{:#?}\n{:#?}",
                self.disk,
                self.builds
            );
            thread::yield_now();
        }
    }
}
