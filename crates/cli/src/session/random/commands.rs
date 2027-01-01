// SPDX-License-Identifier: MPL-2.0

use super::{
    answers::Meanwhile,
    client::Followed,
    interest::{Interest, OldClock, Term},
    listing::Listing,
    steps::{Batch, Command, Generator, Pick, Source, StateLabel, Sync},
    world::{CLIENTS, MAX_SAVED, Saved, World},
};
use crate::value::{Object, Value, object};
use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

impl World {
    pub(super) fn command(&mut self, name: &str, args: &[Value]) -> Object {
        let mut request = vec![Value::text(name), Value::path(self.root.path())];
        request.extend_from_slice(args);
        let request = Value::Array(request);
        let mut messages = self.clients[0].answer(&request);
        let answer = messages.pop().expect("there is an answer");
        assert_eq!(answer.get("error"), None);
        answer
    }

    pub(super) fn ask(&mut self, client: Pick, command: Command, may: May) {
        let Some(Request { client, value, meaning }) = self.request(client, command)
        else {
            return;
        };
        let messages = self.clients[client].answer(&value);
        self.look();
        self.conclude(client, meaning, messages, may, Meanwhile::Nothing);
    }

    // <llm-prose>
    /// We rely on the client's later messages to catch any effect from the failed
    /// command.
    // </llm-prose>
    pub(super) fn fail_batch(&mut self, client: Pick, batch: Batch) {
        let client = client.of(CLIENTS).expect("there are clients");
        self.deliver(client);
        let names = self.clients[client].subscriptions.keys().copied();
        let names: Vec<&'static str> = names.collect();
        let root = Value::path(self.root.path());
        let pause = |is_paused: bool, invalid: Value| {
            let known = names.iter().map(|name| (*name, Value::Bool(is_paused)));
            let changes = known.chain([("unknown", invalid)]);
            let changes = changes.map(|(name, value)| (name.to_owned(), value));
            let name = Value::text("debug-set-subscriptions-paused");
            vec![name, Value::Object(changes.collect())]
        };
        let request = match batch {
            Batch::PauseUnknown => pause(true, Value::Bool(true)),
            Batch::PauseWithoutBoolean => pause(true, Value::Int(1)),
            Batch::ResumeUnknown => pause(false, Value::Bool(false)),
            Batch::FlushUnknown => {
                let names = names.iter().copied().chain(["unknown"]).map(Value::text);
                let options = Value::object([
                    ("sync_timeout", Value::Int(60_000)),
                    ("subscriptions", Value::Array(names.collect())),
                ]);
                vec![Value::text("flush-subscriptions"), root, options]
            }
            Batch::ReplaceWithInvalid => {
                let Some(name) = names.first() else { return };
                let options = Value::object([
                    ("defer", Value::Array(vec![Value::text("build")])),
                    ("drop", Value::Int(1)),
                ]);
                vec![Value::text("subscribe"), root, Value::text(*name), options]
            }
        };
        let answer = self.clients[client].answer(&Value::Array(request));
        assert_eq!(answer.len(), 1, "{answer:?}");
        assert!(answer[0].contains_key("error"), "{answer:?}");
    }

    pub(super) fn request(&mut self, client: Pick, command: Command) -> Option<Request> {
        let client = client.of(CLIENTS).expect("there are clients");
        self.deliver(client);
        let root = Value::path(self.root.path());
        let subscriptions = &self.clients[client].subscriptions;
        let request = |name: &str, options: Value| {
            Value::Array(vec![Value::text(name), root.clone(), options])
        };
        let (value, meaning) = match command {
            Command::Query { source, sync, looks_itself } => {
                let (listing, since) =
                    self.list(source, looks_itself, &BTreeSet::new())?;
                let mut spec = listing.interest.spec();
                spec.extend(since.map(|since| ("since".to_owned(), since)));
                self.query(spec, listing, None, sync)
            }
            Command::QuerySinceTime(pick) => {
                let timed = self.saved.iter().filter(|saved| saved.right_at.is_some());
                let timed: Vec<&Saved> = timed.collect();
                let Saved { listing, right_at } = timed[pick.of(timed.len())?];
                let mut spec = listing.interest.spec();
                let since = Value::Int(right_at.expect("the others are left out"));
                spec.insert("since".to_owned(), since);
                self.query(spec, listing.clone(), None, Sync::Normal)
            }
            Command::QueryCursor { cursor, interest, sync } => {
                let listing = self.cursors.entry(cursor);
                let listing = listing.or_insert_with(|| Listing::new(interest, false));
                let listing = listing.clone();
                let mut spec = listing.interest.spec();
                spec.insert("since".to_owned(), Value::text(cursor));
                self.query(spec, listing, Some(cursor), sync)
            }
            Command::QueryChosen { generator, interest, since } => {
                let saved = since.and_then(|pick| self.pick_saved(pick));
                let mut listing = match saved {
                    Some(saved) => saved.listing.clone(),
                    None => Listing::new(interest, false),
                };
                listing.looks_itself = false;
                let mut spec = listing.interest.spec();
                if saved.is_some() {
                    spec.insert("since".to_owned(), listing.clock.clone());
                }
                let (key, value) = generator.option();
                spec.insert(key.to_owned(), value);
                let meaning = Meaning::QueryChosen { generator, listing };
                (request("query", Value::Object(spec)), meaning)
            }
            Command::QueryCompared { interest, looks_itself } => {
                let committed = self.committed.as_ref()?;
                let mut listing = Listing::of_commit(interest, committed);
                listing.looks_itself = looks_itself;
                let mut spec = listing.interest.spec();
                spec.extend(listing.option());
                let scm = Value::object([("mergebase-with", Value::text("main"))]);
                spec.insert("since".to_owned(), Value::object([("scm", scm)]));
                let meaning = Meaning::QueryCompared { listing };
                (request("query", Value::Object(spec)), meaning)
            }
            Command::Clock { interest, sync } => {
                let timeout = match sync {
                    Sync::Skip => 0,
                    Sync::Normal | Sync::AfterSettling => 60_000,
                };
                let options = Value::object([("sync_timeout", Value::Int(timeout))]);
                (request("clock", options), Meaning::Clock { interest, sync })
            }
            Command::Subscribe(new) => {
                let (listing, since) =
                    self.list(new.source.clone(), new.looks_itself, &new.drops())?;
                let mut spec = listing.interest.spec();
                spec.extend(since.map(|since| ("since".to_owned(), since)));
                spec.extend(new.options());
                spec.extend(listing.option());
                let followed = Box::new(Followed::new(&new, listing, self.now));
                let name = new.name;
                let request = vec![
                    Value::text("subscribe"),
                    root.clone(),
                    Value::text(name),
                    Value::Object(spec),
                ];
                (Value::Array(request), Meaning::Subscribe { name, followed })
            }
            Command::Unsubscribe { name } => {
                (request("unsubscribe", Value::text(name)), Meaning::Unsubscribe { name })
            }
            Command::Flush { only } => {
                let mut options = object([("sync_timeout", Value::Int(60_000))]);
                let only = only.filter(|name| subscriptions.contains_key(name));
                if let Some(name) = only {
                    let names = Value::Array(vec![Value::text(name)]);
                    options.insert("subscriptions".to_owned(), names);
                }
                let options = Value::Object(options);
                (request("flush-subscriptions", options), Meaning::Flush { only })
            }
            Command::SetPaused { name, is_paused } => {
                subscriptions.get(name)?;
                let changes = Value::object([(name, Value::Bool(is_paused))]);
                let name_of_command = Value::text("debug-set-subscriptions-paused");
                let request = Value::Array(vec![name_of_command, changes]);
                (request, Meaning::SetPaused { name, is_paused })
            }
            Command::EnterState(state) => {
                let metadata = i64::from(self.now.0);
                (
                    request("state-enter", state.options(metadata)),
                    Meaning::EnterState { state, metadata },
                )
            }
            Command::LeaveState(state) => {
                let metadata = i64::from(self.now.0);
                (
                    request("state-leave", state.options(metadata)),
                    Meaning::LeaveState { state, metadata },
                )
            }
        };
        Some(Request { client, value, meaning })
    }

    pub(super) fn query(
        &self,
        mut spec: Object,
        listing: Listing,
        cursor: Option<&'static str>,
        sync: Sync,
    ) -> (Value, Meaning) {
        spec.extend(listing.option());
        match sync {
            Sync::Normal => {}
            Sync::Skip => {
                spec.insert("sync_timeout".to_owned(), Value::Int(0));
            }
            Sync::AfterSettling => {
                spec.insert("settle_period".to_owned(), Value::Int(1));
                spec.insert("settle_timeout".to_owned(), Value::Int(60_000));
            }
        }
        let root = Value::path(self.root.path());
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
        let asked_at = since_epoch.expect("the clock is after 1970").as_secs();
        let asked_at = asked_at.cast_signed();
        (
            Value::Array(vec![Value::text("query"), root, Value::Object(spec)]),
            Meaning::Query { listing, cursor, sync, asked_at },
        )
    }

    pub(super) fn pick_saved(&self, pick: Pick) -> Option<&Saved> {
        self.saved.get(pick.of(self.saved.len())?)
    }

    pub(super) fn list(
        &self,
        source: Source,
        looks_itself: bool,
        drops: &BTreeSet<StateLabel>,
    ) -> Option<(Listing, Option<Value>)> {
        Some(match source {
            Source::New(interest) => {
                let interest = if looks_itself { interest.of_names() } else { interest };
                let mut listing = Listing::new(interest, looks_itself);
                listing.resume(drops);
                (listing, None)
            }
            Source::ChangedSince(interest, pick) => {
                let Listing { clock, moment, .. } = &self.pick_saved(pick)?.listing;
                let since = OldClock { clock: clock.clone(), moment: *moment };
                let since = Box::new(Term::ChangedSince(since));
                let term = Term::AllOf(Box::new(interest.term), since);
                let mut listing = Listing::new(Interest { term, ..interest }, false);
                listing.resume(drops);
                (listing, None)
            }
            Source::Resume(pick) => {
                let mut listing = self.pick_saved(pick)?.listing.clone();
                listing.resume(drops);
                listing.looks_itself = looks_itself && listing.interest.term.is_true();
                let clock = listing.clock.clone();
                (listing, Some(clock))
            }
        })
    }

    pub(super) fn save(&mut self, mut listing: Listing, right_at: Option<i64>) {
        if self.saved.len() == MAX_SAVED {
            self.saved.remove(0);
        }
        listing.moment = self.now;
        self.saved.push(Saved { listing, right_at });
    }
}

#[derive(Debug)]
pub(super) enum Meaning {
    Query { listing: Listing, cursor: Option<&'static str>, sync: Sync, asked_at: i64 },
    QueryChosen { generator: Generator, listing: Listing },
    QueryCompared { listing: Listing },
    Clock { interest: Interest, sync: Sync },
    Subscribe { name: &'static str, followed: Box<Followed> },
    Unsubscribe { name: &'static str },
    Flush { only: Option<&'static str> },
    SetPaused { name: &'static str, is_paused: bool },
    EnterState { state: StateLabel, metadata: i64 },
    LeaveState { state: StateLabel, metadata: i64 },
}

#[derive(Debug)]
pub(super) struct Request {
    pub(super) client: usize,
    pub(super) value: Value,
    pub(super) meaning: Meaning,
}

impl Meaning {
    pub(super) fn is_new_subscription(&self) -> bool {
        match self {
            Self::Subscribe { .. } => true,
            Self::Query { .. }
            | Self::QueryChosen { .. }
            | Self::QueryCompared { .. }
            | Self::Clock { .. }
            | Self::Unsubscribe { .. }
            | Self::Flush { .. }
            | Self::SetPaused { .. }
            | Self::EnterState { .. }
            | Self::LeaveState { .. } => false,
        }
    }

    pub(super) fn is_answered_without_sync(&self) -> bool {
        match self {
            Self::Query { sync, .. } | Self::Clock { sync, .. } => *sync == Sync::Skip,
            Self::Unsubscribe { .. } | Self::SetPaused { .. } => true,
            Self::QueryChosen { .. }
            | Self::QueryCompared { .. }
            | Self::Subscribe { .. }
            | Self::Flush { .. }
            | Self::EnterState { .. }
            | Self::LeaveState { .. } => false,
        }
    }

    pub(super) fn matters_to_others(&self) -> bool {
        match self {
            Self::Query { .. } | Self::EnterState { .. } | Self::LeaveState { .. } => {
                true
            }
            Self::QueryChosen { .. }
            | Self::QueryCompared { .. }
            | Self::Clock { .. }
            | Self::Subscribe { .. }
            | Self::Unsubscribe { .. }
            | Self::Flush { .. }
            | Self::SetPaused { .. } => false,
        }
    }

    pub(super) fn ends_with_its_client(&self) -> bool {
        match self {
            Self::Query { .. }
            | Self::QueryChosen { .. }
            | Self::QueryCompared { .. } => true,
            Self::Clock { .. }
            | Self::Subscribe { .. }
            | Self::Unsubscribe { .. }
            | Self::Flush { .. }
            | Self::SetPaused { .. }
            | Self::EnterState { .. }
            | Self::LeaveState { .. } => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum May {
    Succeed,
    Fail,
}
