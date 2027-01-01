// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec, MergeBase, ScmClock, clock_value},
    error::CommandError,
    events::{SessionEvent, SubscriptionEvent},
    held::HeldChanges,
    names::{StateName, SubscriptionName},
    query::{Position, Query},
    root::{
        CheckedBase, QueryOutput, Registration, RequestedSync, Root, RootEvent, Snapshot,
        TimeLimit, Unsent, is_vcs_busy,
    },
    session::{Session, response},
    states::{StateChange, Transition},
    value::{Object, Value, add_warning},
};
use gander::{
    UnreadablePath,
    view::{Doubts, Tick, View},
};
use iddqd::{IdOrdItem, id_upcast};
use std::{collections::BTreeSet, iter, mem, sync::Arc};
use tracing::{info, warn};

impl Session {
    pub async fn subscribe(
        &mut self,
        root: &Arc<Root>,
        name: SubscriptionName,
        new: NewSubscription,
    ) -> Result<Vec<Object>, CommandError> {
        let NewSubscription { mut query, policies, defer_vcs, directory_changes, spec } =
            new;
        query.drops_changes = policies.iter().any(|policy| policy.policy == Policy::Drop);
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
        let (registration, asserted) = root
            .subscribe(name.clone(), self.peer.pid, info, self.events.clone())
            .await?;
        let query = Arc::new(query);
        let output = root.query(&query, &self.caller).await?;
        if let Some(reason) = root.end_reason() {
            return Err(CommandError::query_exec(reason));
        }
        answer.insert("clock".to_owned(), output.clock_value());
        let states = asserted
            .iter()
            .filter(|state| policies.iter().any(|policy| policy.state == **state));
        let states = states.map(|state| Value::text(state.to_string())).collect();
        answer.insert("asserted-states".to_owned(), Value::Array(states));
        add_warning(&mut answer, output.warning.as_ref());
        let (since, client_base) = match &query.since {
            Some(ClockSpec::Clock(clock)) => (Some(*clock), None),
            Some(ClockSpec::SourceControl(ScmClock { clock, base })) => {
                (Some(*clock), Some(base.clone()))
            }
            Some(ClockSpec::Timestamp(_) | ClockSpec::Cursor(_)) | None => (None, None),
        };
        let mut subscription = Subscription {
            name: name.clone(),
            root: root.clone(),
            registration,
            query,
            position: output.position(),
            held: HeldChanges::default(),
            unreadable: Vec::new(),
            has_lost_events: false,
            is_failing: false,
            policies,
            asserted,
            // <llm-prose>
            // With `scm`, we wait for Git's lock file to disappear even if `defer_vcs` is
            // false, so we don't compare during a checkout.
            // </llm-prose>
            defer_vcs: defer_vcs || client_base.is_some(),
            directory_changes,
            merge_base: client_base,
            scm_failure: None,
            is_paused: false,
        };
        // <llm-prose>
        // The answer carries the warning even if `message_for` returns `None`, so
        // `note_failing` must run here.
        // </llm-prose>
        subscription.note_failing(output.is_failing);
        let files = subscription.message_for(output, since, false);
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
    /// `sync` must be from a sync the caller just ran, and its time limit also applies to
    /// Git and jj. This returns changes even if the subscription is paused or waiting,
    /// except that during an asserted state that drops changes it returns only changes
    /// from before that state began.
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
        let result = if subscription.is_asserted(Policy::Drop) {
            let earlier = subscription.held_changes(snapshot, limit, &self.caller).await;
            earlier.map(|earlier| FlushOutcome::Dropped { earlier })
        } else {
            let message = subscription
                .changes(Doubts::Include, snapshot, limit, &self.caller)
                .await;
            message.map(|message| match message {
                Some(message) => FlushOutcome::Synced(message),
                None => FlushOutcome::NothingToSend,
            })
        };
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
            RootEvent::State(change) => {
                subscription.handle_state_change(&change, &self.caller).await
            }
            RootEvent::Failed { reason } => Err(CommandError::failed(reason)),
            RootEvent::Cancelled { reason } => {
                drop(subscription);
                return self.cancel(&name, &reason).into_iter().collect();
            }
        };
        // <llm-prose>
        // If the watch has ended, `Cancelled` is still in our queue, and state changes can
        // come before it. Ending the subscription now would lose them.
        // </llm-prose>
        let is_watch_over = subscription.root.end_reason().is_some();
        drop(subscription);
        match result {
            Ok(messages) => messages,
            Err(_) if is_watch_over => Vec::new(),
            Err(error) => vec![self.end_subscription(&name, &error)],
        }
    }
}

#[derive(Debug)]
pub(in crate::session) struct Subscription {
    pub(super) name: SubscriptionName,
    root: Arc<Root>,
    pub(super) registration: Registration,
    pub(super) query: Arc<Query>,
    // <llm-prose>
    /// Changes up to `position.since` have been sent or dropped, except those still
    /// waiting in `held`.
    // </llm-prose>
    pub(super) position: Position,
    held: HeldChanges,
    unreadable: Vec<UnreadablePath>,
    has_lost_events: bool,
    is_failing: bool,
    policies: Vec<StatePolicy>,
    // <llm-prose>
    /// Asserted states as seen by this subscription, updated only from announcements (so
    /// it can lag behind the root). If we queried the root directly, it might already be
    /// in a state whose announcement is still queued, and we could treat earlier changes
    /// as made during it.
    // </llm-prose>
    asserted: BTreeSet<StateName>,
    // <llm-prose>
    /// The merge base from the last message's clock, or from the client's `since` before
    /// the first such message.
    // </llm-prose>
    merge_base: Option<MergeBase>,
    scm_failure: Option<String>,
    defer_vcs: bool,
    directory_changes: bool,
    is_paused: bool,
}

impl Subscription {
    // <llm-prose>
    /// If this fails, `self.held` has already been taken and lost, so the caller must end
    /// the subscription.
    ///
    /// `limit` is `None` for announcements and `Some` for flushes. When `limit` is
    /// `Some`, we report Git or jj failures even when there are no changes.
    // </llm-prose>
    async fn changes(
        &mut self,
        doubts: Doubts,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let oldest = self.sent_through();
        let held = mem::take(&mut self.held);
        let unsent = self.root.unsent_changes(
            &self.query,
            self.merge_base.as_ref(),
            Unsent {
                held,
                since: Some(self.position.since),
                doubts,
                forgotten: self.position.forgotten,
            },
            snapshot,
            limit,
            caller,
        );
        let output = unsent.await?;
        self.position = output.position();
        let since = Clock { tick: oldest, ..output.clock };
        let checked = output.merge_base.as_ref();
        let has_failed = checked.is_some_and(|checked| checked.failure.is_some());
        let must_send = limit.is_some() && has_failed;
        Ok(self.message_for(output, Some(since), must_send))
    }

    async fn held_changes(
        &mut self,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let Some(oldest) = self.held.oldest() else { return Ok(None) };
        let held = mem::take(&mut self.held);
        let unsent = self.root.unsent_changes(
            &self.query,
            None,
            Unsent {
                held,
                since: None,
                doubts: Doubts::LeaveOut,
                forgotten: self.position.forgotten,
            },
            snapshot,
            limit,
            caller,
        );
        let mut output = unsent.await?;
        self.position.forgotten = output.forgotten;
        let since = Clock { tick: oldest, ..output.clock };
        // <llm-prose>
        // This message contains only held changes, so we report `position.since` as its
        // `clock`. Using the newer tick would make a client that later queries since this
        // `clock` miss other changes after `position.since`.
        // </llm-prose>
        output.clock.tick = self.position.since;
        Ok(self.message_for(output, Some(since), false))
    }

    fn message_for(
        &mut self,
        output: QueryOutput,
        since: Option<Clock>,
        must_send: bool,
    ) -> Option<Object> {
        let has_changes = !output.files.is_empty()
            || output.left_out.files > 0
            || output.is_fresh_instance;
        // <llm-prose>
        // When sending only held changes, we don't look up a new merge base, so we keep
        // the previous one and any Git or jj failure.
        // </llm-prose>
        let (base, failure) = match output.merge_base {
            Some(CheckedBase { base, failure }) => (Some(base), failure),
            None => (self.merge_base.clone(), self.scm_failure.clone()),
        };
        let is_news = must_send
            || has_changes
            || (self.directory_changes && output.has_directory_changed)
            || base != self.merge_base
            || failure.is_some() != self.scm_failure.is_some()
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
            ("clock", clock_value(output.clock, base.as_ref())),
            ("files", output.files.into()),
            ("root", Value::path(self.root.path())),
            ("subscription", Value::text(self.name.to_string())),
            ("unilateral", Value::Bool(true)),
        ]);
        if let Some(since) = since {
            let since = clock_value(since, self.merge_base.as_ref());
            message.insert("since".to_owned(), since);
        }
        add_warning(&mut message, output.warning);
        add_warning(&mut message, self.note_merge_base(base, failure));
        Some(message)
    }

    fn note_merge_base(
        &mut self,
        base: Option<MergeBase>,
        failure: Option<String>,
    ) -> Option<String> {
        let root = self.root.path().display();
        let name = &self.name;
        match (&self.scm_failure, &failure) {
            (None, Some(cause)) => {
                warn!("{root}: subscription {name} can't check its merge base: {cause}")
            }
            (Some(_), None) => {
                info!("{root}: subscription {name} can check its merge base again");
            }
            (None, None) | (Some(_), Some(_)) => {}
        }
        self.merge_base = base;
        self.scm_failure = failure;
        let MergeBase { with, commit } = self.merge_base.as_ref()?;
        let commit = commit.as_ref()?;
        let cause = self.scm_failure.as_ref()?;
        Some(format!(
            "Couldn't check the merge base with `{with}`: {cause}. Using the last known merge \
             base {commit}. Watchgoose tries again after the next change in the root, \
             and for each flush-subscriptions"
        ))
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

    // <llm-prose>
    /// While a state that drops changes is asserted, we don't advance `position.since`.
    /// The state may already have ended with its end announcement still in our queue, so
    /// we can't yet tell which files changed after it ended.
    // </llm-prose>
    async fn handle_settled(
        &mut self,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let snapshot = self.root.announced_snapshot()?;
        if self.is_holding(&snapshot) {
            Ok(None)
        } else if self.is_asserted(Policy::Drop) {
            self.held_changes(snapshot, None, caller).await
        } else {
            self.changes(Doubts::LeaveOut, snapshot, None, caller).await
        }
    }

    async fn handle_state_change(
        &mut self,
        change: &StateChange,
        caller: &Caller,
    ) -> Result<Vec<Object>, CommandError> {
        let mut messages = Vec::new();
        let drops = self
            .policies
            .contains(&StatePolicy { state: change.name.clone(), policy: Policy::Drop });
        if drops {
            let is_dropping = self.is_asserted(Policy::Drop);
            if change.transition == Transition::Enter && !is_dropping {
                match self.start_dropping(change.tick, caller).await {
                    Ok(held) => messages.extend(held),
                    // <llm-prose>
                    // The client still hears of this state, and then of the watch's end.
                    // </llm-prose>
                    Err(_) if self.root.end_reason().is_some() => {}
                    Err(error) => return Err(error),
                }
            } else {
                // <llm-prose>
                // Either another dropping state is already asserted or this one is
                // ending, so changes up to `change.tick` happened during a dropping
                // state.
                // </llm-prose>
                self.drop_through(change.tick);
            }
        }
        match change.transition {
            Transition::Enter => self.asserted.insert(change.name.clone()),
            Transition::Leave => self.asserted.remove(&change.name),
        };
        let mut message = change.payload.clone();
        let clock = Clock { era: self.root.era(), tick: self.sent_through() };
        message.extend(response([
            ("unilateral", Value::Bool(true)),
            ("subscription", Value::text(self.name.to_string())),
            ("clock", Value::text(clock.to_string())),
        ]));
        messages.push(message);
        Ok(messages)
    }

    async fn start_dropping(
        &mut self,
        began: Tick,
        caller: &Caller,
    ) -> Result<Option<Object>, CommandError> {
        let held = mem::take(&mut self.held);
        let since = self.position.since;
        let held = self.root.hold_changes(held, since, began, self.directory_changes);
        self.held = held.await?;
        self.drop_through(began);
        let snapshot = self.root.announced_snapshot()?;
        if self.is_holding(&snapshot) {
            return Ok(None);
        }
        self.held_changes(snapshot, None, caller).await
    }

    fn drop_through(&mut self, tick: Tick) {
        self.position.since = self.position.since.max(tick);
    }

    // <llm-prose>
    /// Every change up to this tick has been sent or dropped, so a client that
    /// resubscribes with this clock as `since` misses nothing.
    ///
    /// State messages carry this clock instead of the state's own tick, because a client
    /// that saved the state's tick would miss deferred changes.
    // </llm-prose>
    fn sent_through(&self) -> Tick {
        let since = self.position.since;
        self.held.oldest().map_or(since, |held| held.min(since))
    }

    // <llm-prose>
    /// - Dropping states aren't checked here, because held changes can still be sent
    ///   during them.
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
        is_torn
            || self.is_paused
            || self.is_asserted(Policy::Defer)
            || (self.defer_vcs && is_vcs_busy(view))
    }

    fn is_asserted(&self, policy: Policy) -> bool {
        self.policies
            .iter()
            .any(|p| p.policy == policy && self.asserted.contains(&p.state))
    }
}

impl IdOrdItem for Subscription {
    type Key<'a> = &'a SubscriptionName;

    fn key(&self) -> &SubscriptionName {
        &self.name
    }

    id_upcast!();
}

// <llm-prose>
/// If both `Defer` and `Drop` states are asserted, changes are dropped.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Defer,
    Drop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePolicy {
    pub state: StateName,
    pub policy: Policy,
}

pub struct NewSubscription {
    pub query: Query,
    pub policies: Vec<StatePolicy>,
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
    Dropped { earlier: Option<Object> },
    Failed(Object),
}

fn no_such_subscription(name: &SubscriptionName) -> CommandError {
    CommandError::failed(format!(
        "this client does not have a subscription named '{name}'"
    ))
}
