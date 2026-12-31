// SPDX-License-Identifier: MPL-2.0

use super::{Session, response};
use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec},
    error::CommandError,
    events::{SessionEvent, SubscriptionEvent},
    names::SubscriptionName,
    query::{Position, Query},
    root::{
        QueryOutput, Registration, RequestedSync, Root, RootEvent, Snapshot, TimeLimit,
        Unsent, is_vcs_busy,
    },
    value::{Object, Value, add_warning},
};
use iddqd::{IdOrdItem, id_upcast};
use std::{collections::BTreeSet, iter, mem, sync::Arc};
use tracing::warn;
use watchy::{
    UnreadablePath,
    view::{Doubts, View},
};

impl Session {
    pub async fn subscribe(
        &mut self,
        root: &Arc<Root>,
        name: SubscriptionName,
        new: NewSubscription,
    ) -> Result<Vec<Object>, CommandError> {
        let NewSubscription { query, defer_vcs, directory_changes, spec } = new;
        let mut answer = response([("subscribe", Value::text(name.to_string()))]);
        if self.subscriptions.contains_key(&name) {
            let message = format!("subscription name '{name}' is not unique");
            let must_be_unique = root
                .config()
                .get("enforce_unique_subscription_names")
                .map_err(CommandError::failed)?
                .unwrap_or(false);
            if must_be_unique {
                return Err(CommandError::failed(message));
            }
            add_warning(&mut answer, Some(message));
        }
        // <llm-prose>
        // We subscribe before running the query, because otherwise we would miss files
        // that change in between.
        // </llm-prose>
        let info = Value::object([
            ("name", Value::text(name.to_string())),
            ("client", Value::text(self.id.to_string())),
            ("pid", Value::Int(self.peer.pid.map_or(0, |pid| pid.0.into()))),
            ("query", spec),
        ]);
        let registration =
            root.subscribe(name.clone(), info, self.events.clone()).await?;
        let query = Arc::new(query);
        let output = root.query(&query, &self.caller).await?;
        if let Some(reason) = root.end_reason() {
            return Err(CommandError::query_exec(reason));
        }
        answer.insert("clock".to_owned(), Value::text(output.clock.to_string()));
        add_warning(&mut answer, output.warning.as_ref());
        let since = match &query.since {
            Some(ClockSpec::Clock(clock)) => Some(*clock),
            Some(ClockSpec::Timestamp(_) | ClockSpec::Cursor(_)) | None => None,
        };
        let mut subscription = Subscription {
            name: name.clone(),
            root: root.clone(),
            registration,
            query,
            position: output.position(),
            unreadable: Vec::new(),
            has_lost_events: false,
            is_failing: false,
            defer_vcs,
            directory_changes,
            is_paused: false,
        };
        // <llm-prose>
        // The answer carries the warning even if `message_for` returns `None`, so
        // `note_failing` must run here.
        // </llm-prose>
        subscription.note_failing(output.is_failing);
        let files = subscription.message_for(output, since);
        // <llm-prose>
        // Replacing an existing subscription only here lets the client keep it if the new
        // query fails.
        // </llm-prose>
        self.unsubscribe(&name);
        self.subscriptions.insert_overwrite(subscription);
        Ok(iter::once(answer).chain(files).collect())
    }

    pub fn unsubscribe(&mut self, name: &SubscriptionName) -> bool {
        self.subscriptions.remove(name).is_some()
    }

    pub fn subscriptions_on(&self, root: &Root) -> BTreeSet<SubscriptionName> {
        self.subscriptions
            .iter()
            .filter(|subscription| subscription.root.era() == root.era())
            .map(|subscription| subscription.name.clone())
            .collect()
    }

    pub fn check_subscribed(&self, name: &SubscriptionName) -> Result<(), CommandError> {
        self.subscriptions.get(name).map(drop).ok_or_else(|| no_such_subscription(name))
    }

    pub fn check_subscribed_on(
        &self,
        name: &SubscriptionName,
        root: &Root,
    ) -> Result<(), CommandError> {
        let subscription =
            self.subscriptions.get(name).ok_or_else(|| no_such_subscription(name))?;
        if subscription.root.era() == root.era() {
            return Ok(());
        }
        Err(CommandError::failed(format!(
            "subscription '{name}' is on root '{}' different from command root '{}'",
            subscription.root.path().display(),
            root.path().display()
        )))
    }

    // <llm-prose>
    /// Returns a subscription's unsent changes for `flush-subscriptions`.
    ///
    /// `sync` must be from a sync the caller just ran. This returns changes even if the
    /// subscription is paused or waiting.
    // </llm-prose>
    pub async fn flush(
        &mut self,
        name: &SubscriptionName,
        sync: RequestedSync,
    ) -> Result<FlushOutcome, CommandError> {
        let RequestedSync { snapshot, limit } = sync;
        let mut subscription =
            self.subscriptions.get_mut(name).ok_or_else(|| no_such_subscription(name))?;
        let limit = Some(limit);
        let message =
            subscription.changes(Doubts::Include, snapshot, limit, &self.caller).await;
        let result = message.map(|message| match message {
            Some(message) => FlushOutcome::Synced(message),
            None => FlushOutcome::NothingToSend,
        });
        drop(subscription);
        Ok(result.unwrap_or_else(|error| {
            FlushOutcome::Failed(self.end_subscription(name, &error))
        }))
    }

    pub fn cancel(&mut self, name: &SubscriptionName, reason: &str) -> Option<Object> {
        let subscription = self.subscriptions.remove(name)?;
        Some(subscription.cancelled_message(reason))
    }

    // <llm-prose>
    /// We end a failing subscription instead of retrying, because the next query would
    /// most likely fail too.
    // </llm-prose>
    fn end_subscription(
        &mut self,
        name: &SubscriptionName,
        error: &CommandError,
    ) -> Object {
        warn!("subscription {name} ends: {error}");
        let subscription =
            self.subscriptions.remove(name).expect("the subscription exists");
        match subscription.root.end_reason() {
            Some(reason) => subscription.cancelled_message(&reason),
            None => {
                let mut message = subscription.end_message();
                message.insert("error".to_owned(), Value::Text(error.to_string()));
                message
            }
        }
    }

    pub async fn set_paused(
        &mut self,
        name: &SubscriptionName,
        is_paused: bool,
    ) -> Result<bool, CommandError> {
        let mut subscription =
            self.subscriptions.get_mut(name).ok_or_else(|| no_such_subscription(name))?;
        let was_paused = mem::replace(&mut subscription.is_paused, is_paused);
        if was_paused && !is_paused {
            // <llm-prose>
            // While paused, the subscription ignored change announcements, so we trigger
            // another one in case it has unsent changes.
            // </llm-prose>
            subscription.root.tell_subscribers().await;
        }
        Ok(was_paused)
    }

    pub async fn handle_event(&mut self, event: SessionEvent) -> Vec<Object> {
        let SubscriptionEvent { name, id, event } = match event {
            SessionEvent::Log(line) => return vec![line],
            SessionEvent::Subscription(event) => event,
        };
        let subscription = self.subscriptions.get_mut(&name);
        let Some(mut subscription) = subscription.filter(|s| s.registration.id() == id)
        else {
            return Vec::new();
        };
        let result = match event {
            RootEvent::Settled(settled) => {
                settled.acknowledge();
                let messages = subscription.handle_settled(&self.caller).await;
                messages.map(|message| message.into_iter().collect())
            }
            RootEvent::Failed { reason } => Err(CommandError::failed(reason)),
            RootEvent::Cancelled { reason } => {
                drop(subscription);
                return self.cancel(&name, &reason).into_iter().collect();
            }
        };
        drop(subscription);
        result.unwrap_or_else(|error| vec![self.end_subscription(&name, &error)])
    }
}

#[derive(Debug)]
pub(super) struct Subscription {
    name: SubscriptionName,
    root: Arc<Root>,
    registration: Registration,
    query: Arc<Query>,
    // <llm-prose>
    /// Changes up to `position.since` have been sent.
    // </llm-prose>
    position: Position,
    unreadable: Vec<UnreadablePath>,
    has_lost_events: bool,
    is_failing: bool,
    defer_vcs: bool,
    directory_changes: bool,
    is_paused: bool,
}

impl Subscription {
    // <llm-prose>
    /// `limit` is `None` for announcements and `Some` for flushes.
    // </llm-prose>
    async fn changes(
        &mut self,
        doubts: Doubts,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let since = self.position.since;
        let unsent = self.root.unsent_changes(
            &self.query,
            Unsent { since, doubts, forgotten: self.position.forgotten },
            snapshot,
            limit,
            caller,
        );
        let output = unsent.await?;
        self.position = output.position();
        let since = Clock { tick: since, ..output.clock };
        Ok(self.message_for(output, Some(since)))
    }

    fn message_for(
        &mut self,
        output: QueryOutput,
        since: Option<Clock>,
    ) -> Option<Object> {
        let has_changes = !output.files.is_empty()
            || output.left_out.files > 0
            || output.is_fresh_instance;
        let is_news = has_changes
            || (self.directory_changes && output.has_directory_changed)
            || output.unreadable != self.unreadable
            || output.has_lost_events != self.has_lost_events
            || (self.is_failing && !output.is_failing);
        if !is_news {
            return None;
        }
        self.unreadable = output.unreadable;
        self.has_lost_events = output.has_lost_events;
        self.note_failing(output.is_failing);
        let mut message = response([
            ("is_fresh_instance", Value::Bool(output.is_fresh_instance)),
            ("clock", Value::text(output.clock.to_string())),
            ("files", output.files.into()),
            ("root", Value::path(self.root.path())),
            ("subscription", Value::text(self.name.to_string())),
            ("unilateral", Value::Bool(true)),
        ]);
        if let Some(since) = since {
            message.insert("since".to_owned(), Value::text(since.to_string()));
        }
        add_warning(&mut message, output.warning);
        Some(message)
    }

    fn note_failing(&mut self, is_failing: bool) {
        self.is_failing = is_failing;
        if is_failing {
            self.root.announce_recovery();
        }
    }

    // <llm-prose>
    /// We use `reason` instead of `error` here, because an `error` field would make the
    /// client treat it as a failure and miss that the watch ended.
    // </llm-prose>
    fn cancelled_message(&self, reason: &str) -> Object {
        let mut message = self.end_message();
        message.insert("reason".to_owned(), Value::text(reason));
        message
    }

    fn end_message(&self) -> Object {
        response([
            ("unilateral", Value::Bool(true)),
            ("canceled", Value::Bool(true)),
            ("subscription", Value::text(self.name.to_string())),
            ("root", Value::path(self.root.path())),
        ])
    }

    async fn handle_settled(
        &mut self,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let snapshot = self.root.announced_snapshot()?;
        if self.is_holding(&snapshot) {
            Ok(None)
        } else {
            self.changes(Doubts::LeaveOut, snapshot, None, caller).await
        }
    }

    // <llm-prose>
    /// - Waiting for `git checkout` and the like needs no timer, because the root
    ///   announces the lock file's removal like any other change.
    /// - When a sync fails halfway, the torn view can lack existing files (which we would
    ///   report as deleted) or the lock file itself.
    // </llm-prose>
    fn is_holding(&self, view: &View) -> bool {
        let is_torn = view.is_torn();
        if is_torn {
            self.root.announce_recovery();
        }
        is_torn || self.is_paused || (self.defer_vcs && is_vcs_busy(view))
    }
}

impl IdOrdItem for Subscription {
    type Key<'a> = &'a SubscriptionName;

    fn key(&self) -> &SubscriptionName {
        &self.name
    }

    id_upcast!();
}

pub struct NewSubscription {
    pub query: Query,
    pub defer_vcs: bool,
    // <llm-prose>
    /// Whether to send a message when the root or `relative_root` directory itself
    /// changes, even if no file matches.
    ///
    /// Other clients must not get these messages. For example, `watchman-make` starts a
    /// build for each message, and that build can create a file in the root.
    // </llm-prose>
    pub directory_changes: bool,
    pub spec: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FlushOutcome {
    Synced(Object),
    NothingToSend,
    Failed(Object),
}

fn no_such_subscription(name: &SubscriptionName) -> CommandError {
    CommandError::failed(format!(
        "this client does not have a subscription named '{name}'"
    ))
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
