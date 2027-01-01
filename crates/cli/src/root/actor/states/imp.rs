// SPDX-License-Identifier: MPL-2.0

#[cfg(test)]
use crate::error::CommandError;
use crate::{
    names::StateName,
    root::{
        Snapshot, SyncError, TimeLimit,
        actor::{RootActor, imp::Finished},
    },
    states::{Departure, Entry, StateChange, StateId, Transition},
    value::{Value, object},
};
use gander::view::Tick;
use std::sync::Arc;

impl RootActor {
    pub(in crate::root::actor) fn sync_for_state<F>(
        &mut self,
        limit: TimeLimit,
        finish: F,
    ) where
        F: FnOnce(Result<Snapshot, SyncError>) -> Finished + Send + 'static,
    {
        let root = self.root.clone();
        self.jobs.spawn(async move {
            let synced = root.sync_library(root.sync_mode(), Some(limit)).await;
            #[cfg(test)]
            if synced.is_ok() {
                root.pause_after_sync().await;
            }
            finish(synced)
        });
    }

    pub(in crate::root::actor) fn note_state_sync(
        &mut self,
        result: Result<Snapshot, SyncError>,
    ) -> StateSync {
        match result {
            Ok(view) => {
                self.note_synced(self.root.sync_mode(), &view);
                StateSync::Worked
            }
            Err(error) if error.ends_watch() => {
                self.request_end((&error).into());
                StateSync::EndsWatch
            }
            Err(error) => StateSync::Failed(error),
        }
    }

    // <llm-prose>
    /// Announces that asserted state `id` has begun, holding back both the announcement
    /// and `answer` if an older state with the same name is still leaving (see `States`).
    ///
    /// For `state-enter`, sync first so the client's earlier changes are recorded before
    /// the state begins. Otherwise, a subscription that drops changes made during the
    /// state could drop those too. `answer` runs after the announcement so the client's
    /// later changes belong to the state.
    // </llm-prose>
    pub(crate) fn finish_begin_state<F>(
        &mut self,
        id: StateId,
        metadata: Option<Value>,
        answer: F,
    ) where
        F: FnOnce() + Send + 'static,
    {
        let tick = self.transition_tick();
        let Some(name) = self.states.name(id).cloned() else { return };
        let change = self.state_change(Transition::Enter, name, tick, metadata);
        let entry = Entry { change, answer: Box::new(answer) };
        let first = self.states.finish_begin(id, entry);
        self.announce_entry(first);
    }

    pub(crate) fn abandon_begin_state(&mut self, id: StateId) {
        let next = self.states.remove(id);
        self.announce_entry(next);
    }

    fn announce_entry(&mut self, entry: Option<Entry>) {
        if let Some(Entry { change, answer }) = entry {
            self.announce_state(change);
            answer();
        }
    }

    // <llm-prose>
    /// For `state-leave`, sync before calling this. Otherwise, watchgoose might record
    /// the client's last writes after the state ends, and a subscription that drops
    /// changes during the state would receive them.
    ///
    /// Still call this if that sync fails, because subscriptions may be deferring changes
    /// until the state ends. Reply to the client afterwards so its later changes aren't
    /// part of the state.
    // </llm-prose>
    pub(crate) fn leave_state(&mut self, id: StateId, departure: Departure) {
        let tick = self.transition_tick();
        let Some(name) = self.states.name(id).cloned() else { return };
        let (metadata, is_abandoned) = match departure {
            Departure::Left { metadata } => (metadata, false),
            Departure::Abandoned => (None, true),
        };
        let mut left = self.state_change(Transition::Leave, name, tick, metadata);
        if is_abandoned {
            left.payload.insert("abandoned".to_owned(), Value::Bool(true));
        }
        self.announce_state(left);
        // <llm-prose>
        // A waiting state with the same name must be announced after the `Leave` above,
        // or subscribers would think no state with this name is asserted.
        // </llm-prose>
        let next = self.states.remove(id);
        self.announce_entry(next);
        // <llm-prose>
        // Subscriptions that deferred changes during the state can send them now. Without
        // waking them, they wouldn't be notified until the next file change, which might
        // never happen.
        // </llm-prose>
        self.tell_subscribers();
    }

    fn announce_state(&mut self, change: StateChange) {
        let change = Arc::new(change);
        for subscriber in self.subscribers.values_mut() {
            subscriber.announce_state(change.clone());
        }
    }

    // <llm-prose>
    /// After a root crashes, there is no view. Falling back to `status.synced` can yield
    /// an older tick than an earlier result, but all clocks of a crashed root are
    /// invalid.
    // </llm-prose>
    fn transition_tick(&self) -> Tick {
        match self.root.watched.view() {
            Ok(view) => self.root.now(&view),
            Err(_) => self.status.borrow().synced,
        }
    }

    fn state_change(
        &self,
        transition: Transition,
        name: StateName,
        tick: Tick,
        metadata: Option<Value>,
    ) -> StateChange {
        let mut payload = object([
            ("root", Value::path(self.root.path())),
            (transition.key(), Value::text(name.to_string())),
        ]);
        if let Some(metadata) = metadata {
            payload.insert("metadata".to_owned(), metadata);
        }
        StateChange { transition, name, tick, payload }
    }

    #[cfg(test)]
    pub(crate) fn begin_state(
        &mut self,
        name: &StateName,
    ) -> Result<StateId, CommandError> {
        self.states.begin(name)
    }

    #[cfg(test)]
    pub(crate) fn begin_leaving_state(&mut self, id: StateId) {
        self.states.begin_leaving(id);
    }
}

pub(in crate::root::actor) enum StateSync {
    Worked,
    Failed(SyncError),
    // <llm-prose>
    /// The sync error ends the watch, so we drop `reply` instead of answering. That makes
    /// `Root::ask` wait for the watch to end and return the reason.
    // </llm-prose>
    EndsWatch,
}
