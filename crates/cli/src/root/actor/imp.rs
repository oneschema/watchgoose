// SPDX-License-Identifier: MPL-2.0

use super::{hashes::HashWarmer, states::StateSync};
#[cfg(test)]
use crate::inspect::Inspect;
use crate::{
    error::CommandError,
    names::{CursorName, StateName},
    registry::{IdleAnswer, Subscribers},
    root::{
        EndCause, Root, Snapshot, SyncError, TimeLimit, WatchEnd,
        barrier::{BarrierFailures, Losses, describe_loss},
        comparisons::{ComparisonRequest, run_comparisons},
        cursors::Cursors,
        guards::{AssertedState, Registration},
        journal::{JournalLog, JournalNews, describe_unusable},
        queries::Queries,
        subscriber::{Subscriber, SubscriberId},
    },
    runtime::sleep_until_time,
    states::{Departure, StateId, States},
    value::Value,
};
use gander::{
    Clock as LibraryClock, SyncMode, Wait, WaitOutcome,
    mailbox::Inbox,
    view::{Failing, Tick, View},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, mem,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    select,
    sync::{oneshot, watch},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use watchgoose_types::root_status::{
    self as status, EventProblem, QueryStatus, Subscription,
};

pub(in crate::root) const RETRY_DELAY: Duration = Duration::from_secs(1);
// <llm-prose>
/// Because removing the last trigger sends no message here, waits with listeners time out
/// after this duration so we notice.
// </llm-prose>
const MAX_WAIT: Duration = Duration::from_secs(1);
const IDLE_REASON: &str = "it has had no activity, and has no triggers or subscriptions. Set \
                           idle_reap_age_seconds in .watchmanconfig to change how long that takes";

pub(in crate::root) type Reply<T> = oneshot::Sender<T>;

#[derive(Debug)]
pub(in crate::root) enum Message {
    Synced {
        mode: SyncMode,
        view: Snapshot,
        reply: Reply<()>,
    },
    NewListener,
    AnnounceRecovery,
    CountRecrawl {
        reply: Reply<()>,
    },
    FindCursor {
        name: CursorName,
        reply: Reply<Option<Tick>>,
    },
    MoveCursor {
        name: CursorName,
        tick: Tick,
    },
    Cursors {
        reply: Reply<BTreeMap<CursorName, Tick>>,
    },
    Subscribe {
        subscriber: Subscriber,
        registration: Registration,
        reply: Reply<(Registration, BTreeSet<StateName>)>,
    },
    Unsubscribe {
        id: SubscriberId,
    },
    Subscribers {
        reply: Reply<Vec<Value>>,
    },
    EnterState {
        name: StateName,
        metadata: Option<Value>,
        limit: TimeLimit,
        reply: Reply<Result<AssertedState, CommandError>>,
    },
    LeaveState {
        id: StateId,
        metadata: Option<Value>,
        limit: TimeLimit,
        reply: Reply<Option<SyncError>>,
    },
    AbandonState {
        id: StateId,
    },
    States {
        reply: Reply<Vec<Value>>,
    },
    DescribeQueries {
        reply: Reply<(Value, Value)>,
    },
    Activity {
        reply: Reply<RootActivity>,
    },
    TellSubscribers {
        reply: Reply<()>,
    },
    ForgetDeleted {
        min_age: Duration,
        reply: Reply<Result<(), SyncError>>,
    },
    #[cfg(test)]
    Inspect(Inspect<RootActor>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::root) struct RootStatus {
    // <llm-prose>
    /// The tick of the newest sync the daemon requested, used by `Root::now`. Forgetting
    /// deletions raises it too.
    // </llm-prose>
    pub(in crate::root) synced: Tick,
    pub(in crate::root) recrawls: u64,
    pub(in crate::root) ended: Option<WatchEnd>,
}

#[derive(Debug)]
pub struct RootActivity {
    pub queries: QueryStatus,
    pub subscriptions: Vec<Subscription>,
    pub states: Vec<status::AssertedState>,
    pub event_problem: Option<EventProblem>,
}

#[derive(Debug)]
pub enum End {
    Watch(WatchEnd),
    Daemon,
}

pub struct RootActor {
    pub(in crate::root) root: Arc<Root>,
    inbox: Inbox<Message>,
    pub(super) status: watch::Sender<RootStatus>,
    pub(super) states: States,
    cursors: Cursors,
    queries: Queries,
    pub(super) subscribers: BTreeMap<SubscriberId, Subscriber>,
    pub(in crate::root) last_left: Instant,
    barrier_failures: BarrierFailures,
    pub(in crate::root) losses: Losses,
    journal: JournalLog,
    has_warned: bool,
    pub(super) max_failing_sync: Duration,
    // <llm-prose>
    /// When we last ended subscriptions because syncs kept failing, so subscriptions
    /// added afterwards get the full `max_failing_sync`.
    // </llm-prose>
    pub(super) gave_up: Option<Instant>,
    // <llm-prose>
    /// Set after warning a client that syncs are failing, so we announce once failures
    /// stop.
    // </llm-prose>
    owes_recovery: bool,
    pub(super) jobs: JoinSet<Finished>,
    // <llm-prose>
    /// Uses a `JoinSet` so dropping the actor aborts the task.
    // </llm-prose>
    comparer: JoinSet<()>,
    pub(in crate::root) look: Look,
    // <llm-prose>
    /// Cancels the running wait. It is `None` if that wait is for listeners.
    // </llm-prose>
    pub(super) quiet_wait: Option<CancellationToken>,
    pub(in crate::root) announced: LibraryClock,
    forgotten: Tick,
    pub(super) warmer: Option<HashWarmer>,
    next_gc: Option<Instant>,
    // <llm-prose>
    /// `None` means idle reaping is disabled, or we are waiting for the registry's
    /// answer.
    // </llm-prose>
    next_idle_check: Option<Instant>,
}

impl RootActor {
    pub(in crate::root) fn new(
        root: Arc<Root>,
        inbox: Inbox<Message>,
        comparisons: Inbox<ComparisonRequest>,
        queries: Queries,
        status: watch::Sender<RootStatus>,
        view: &View,
        max_failing_sync: Duration,
    ) -> Self {
        let now = Instant::now();
        let settings = root.settings;
        let next_idle_check = settings.idle_reap_age.and_then(|age| now.checked_add(age));
        let warmer = settings.warm_hashes.then(HashWarmer::default);
        let mut comparer = JoinSet::new();
        comparer.spawn(run_comparisons(root.clone(), comparisons));
        Self {
            root,
            inbox,
            status,
            states: States::default(),
            cursors: Cursors::default(),
            queries,
            subscribers: BTreeMap::new(),
            last_left: now,
            barrier_failures: BarrierFailures::default(),
            losses: Losses::default(),
            journal: JournalLog::default(),
            has_warned: false,
            max_failing_sync,
            gave_up: None,
            owes_recovery: false,
            jobs: JoinSet::new(),
            comparer,
            look: Look::SyncAt(now),
            quiet_wait: None,
            announced: view.clock(),
            forgotten: view.forgotten().through.tick,
            warmer,
            next_gc: settings.gc_interval.and_then(|interval| now.checked_add(interval)),
            next_idle_check,
        }
    }

    pub fn root(&self) -> &Arc<Root> {
        &self.root
    }

    pub async fn run(mut self, mut end: oneshot::Receiver<End>) -> PathBuf {
        let end = loop {
            let next = self.next_wakeup();
            select! {
                biased;
                // <llm-prose>
                // If the sender is dropped without a message, the registry itself is
                // gone.
                // </llm-prose>
                end = &mut end => break end.unwrap_or(End::Daemon),
                Some(job) = self.jobs.join_next() => {
                    self.finish(job.expect("a job of a root ends normally"));
                }
                Some(ended) = self.comparer.join_next() => {
                    ended.expect("the task for comparisons doesn't panic");
                }
                () = self.root.started_queries.half_full() => {
                    self.queries.read();
                    // <llm-prose>
                    // Because `select!` is biased and this branch comes before `inbox`,
                    // rapidly failing queries could keep `started_queries` half full and
                    // starve messages.
                    // </llm-prose>
                    if let Some(message) = self.inbox.try_recv() {
                        self.handle(message);
                    }
                }
                Some(message) = self.inbox.recv() => self.handle(message),
                () = sleep_until_time(next) => {}
            }
            // <llm-prose>
            // A steady stream of messages can starve the timer branch in the biased
            // `select!`, so we start due jobs after every wakeup.
            // </llm-prose>
            self.start_due_jobs(Instant::now());
        };
        self.end(end).await
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Synced { mode, view, reply } => {
                self.note_synced(mode, &view);
                let _ = reply.send(());
            }
            Message::NewListener => self.end_quiet_wait(),
            Message::AnnounceRecovery => self.owes_recovery = true,
            Message::CountRecrawl { reply } => {
                self.status.send_modify(|status| status.recrawls += 1);
                let _ = reply.send(());
            }
            Message::FindCursor { name, reply } => {
                let _ = reply.send(self.cursors.get(&name));
            }
            Message::MoveCursor { name, tick } => self.cursors.advance(&name, tick),
            Message::Cursors { reply } => {
                let _ = reply.send(self.cursors.ticks());
            }
            Message::Subscribe { subscriber, registration, reply } => {
                self.subscribers.insert(registration.id(), subscriber);
                self.end_quiet_wait();
                // <llm-prose>
                // If the caller has left, `reply.send` drops `registration`, which
                // removes the subscriber.
                // </llm-prose>
                let _ = reply.send((registration, self.states.announced()));
            }
            Message::Unsubscribe { id } => {
                if self.subscribers.remove(&id).is_some() {
                    self.last_left = Instant::now();
                }
            }
            Message::Subscribers { reply } => {
                let infos = self.subscribers.values().map(|s| s.info.clone());
                let _ = reply.send(infos.collect());
            }
            Message::EnterState { name, metadata, limit, reply } => {
                match self.states.begin(&name) {
                    Ok(id) => self.sync_for_state(limit, move |result| {
                        Finished::EnterSynced { id, name, metadata, result, reply }
                    }),
                    Err(error) => {
                        let _ = reply.send(Err(error));
                    }
                }
            }
            Message::LeaveState { id, metadata, limit, reply } => {
                self.states.begin_leaving(id);
                self.sync_for_state(limit, move |result| Finished::LeaveSynced {
                    id,
                    metadata,
                    result,
                    reply,
                });
            }
            Message::AbandonState { id } => self.leave_state(id, Departure::Abandoned),
            Message::States { reply } => {
                let _ = reply.send(self.states.to_values());
            }
            Message::DescribeQueries { reply } => {
                let not_recorded = self.root.started_queries.not_recorded();
                let _ = reply.send(self.queries.describe(not_recorded));
            }
            Message::Activity { reply } => {
                let subscriptions = self.subscribers.values().map(Subscriber::status);
                let not_recorded = self.root.started_queries.not_recorded();
                let _ = reply.send(RootActivity {
                    queries: self.queries.status(not_recorded),
                    subscriptions: subscriptions.collect(),
                    states: self.states.to_status(),
                    event_problem: self.barrier_failures.problem(),
                });
            }
            Message::TellSubscribers { reply } => {
                self.tell_subscribers();
                let _ = reply.send(());
            }
            Message::ForgetDeleted { min_age, reply } => {
                self.start_forgetting(min_age, Some(reply));
            }
            #[cfg(test)]
            Message::Inspect(Inspect(run)) => run(self),
        }
    }

    pub(super) fn finish(&mut self, job: Finished) {
        match job {
            Finished::Synced(result) => match result {
                Ok(view) => {
                    self.note_synced(SyncMode::Events, &view);
                    self.start_wait();
                }
                Err(error) => self.handle_failure(Instant::now(), &error),
            },
            Finished::Waited(result) => match result {
                Ok(News::Nothing) => self.start_wait(),
                Ok(News::Changed) => match self.announce() {
                    Ok(()) => self.start_wait(),
                    Err(error) => self.handle_failure(Instant::now(), &error),
                },
                Ok(News::Moved(end)) => self.request_end(end),
                Err(error) => self.handle_failure(Instant::now(), &error),
            },
            Finished::EnterSynced { id, name, metadata, result, reply } => {
                match self.note_state_sync(result) {
                    StateSync::Worked => {
                        let asserted = AssertedState::new(name, id, &self.root);
                        // <llm-prose>
                        // If the client has left, `reply.send` drops `asserted`, which
                        // ends the state.
                        // </llm-prose>
                        let answer = || drop(reply.send(Ok(asserted)));
                        self.finish_begin_state(id, metadata, answer);
                    }
                    StateSync::Failed(error) => {
                        self.abandon_begin_state(id);
                        let _ = reply.send(Err(error.for_state(&name)));
                    }
                    StateSync::EndsWatch => {}
                }
            }
            Finished::LeaveSynced { id, metadata, result, reply } => {
                let error = match self.note_state_sync(result) {
                    StateSync::Worked => None,
                    StateSync::Failed(error) => {
                        warn!("state-leave sync failed: {error}");
                        Some(error)
                    }
                    StateSync::EndsWatch => return,
                };
                self.leave_state(id, Departure::Left { metadata });
                let _ = reply.send(error);
            }
            Finished::Forgotten { result, reply } => {
                let result = result.and_then(|()| self.note_forgotten());
                // <llm-prose>
                // Forgetting fails only if the library's watch has ended or crashed, in
                // which case our wait or sync fails too.
                // </llm-prose>
                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
            Finished::Warmed(warmed) => self.finish_warming(warmed),
            Finished::AskedIfIdle(answer) => match answer {
                IdleAnswer::Ended => {}
                IdleAnswer::AskAgain(at) => self.next_idle_check = at,
            },
        }
    }

    // --- Syncs ---

    pub(super) fn note_synced(&mut self, mode: SyncMode, synced: &View) {
        let clock = synced.clock();
        let path = self.root.path().display();
        match mode {
            SyncMode::Normal | SyncMode::Events => {
                if let Some(failure) = self.barrier_failures.note(clock, synced.crawl()) {
                    warn!(
                        "{path}: every query is slow, because it has to read the whole tree \
                         instead of using events: {}",
                        describe_loss(&failure)
                    );
                }
            }
            // <llm-prose>
            // A crawl skips the barrier, so it can't show whether barriers work. `None`
            // syncs only if nothing has read the tree yet.
            // </llm-prose>
            SyncMode::Crawl | SyncMode::None => {}
        }
        if self.has_warned && self.failing().is_none() {
            self.has_warned = false;
            info!("{path}: changes can be read again");
        }
        // <llm-prose>
        // Syncs that make up for events that were only late don't end a wait, so
        // `announce` won't log them.
        // </llm-prose>
        if let Ok(view) = self.root.watched.view() {
            self.log_losses(&view);
        }
        self.status.send_modify(|status| match mode {
            SyncMode::Normal | SyncMode::Events | SyncMode::Crawl => {
                status.synced = status.synced.max(clock.tick());
            }
            SyncMode::None => {}
        });
    }

    fn log_losses(&mut self, view: &View) {
        let root = self.root.path();
        let path = root.display();
        for line in self.losses.note(view) {
            info!("{path}: {line}");
        }
        for news in self.journal.note(view.watcher()) {
            match news {
                JournalNews::Unusable { step, error } => {
                    warn!("{path}: {}", describe_unusable(root, step, error));
                }
                JournalNews::WorksAgain => {
                    info!("{path}: the change journal of the volume can be used again");
                }
                JournalNews::Lost(reason) => info!(
                    "{path}: every file has to be looked at again, because records of the \
                     volume's change journal are missing: {reason}"
                ),
            }
        }
    }

    pub(super) fn handle_failure(&mut self, now: Instant, error: &SyncError) {
        if error.ends_watch() {
            self.request_end(error.into());
        } else {
            if !mem::replace(&mut self.has_warned, true) {
                warn!(
                    "{}: changes can't be read: {error}. Trying again until it works",
                    self.root.path().display()
                );
            }
            // <llm-prose>
            // A wait returns immediately while syncs are failing, so we sync first.
            // </llm-prose>
            self.look = Look::SyncAt(now + RETRY_DELAY);
        }
    }

    fn failing(&self) -> Option<Failing> {
        self.root.watched.view().ok()?.failing()
    }

    // <llm-prose>
    /// While syncs fail, subscribers hear nothing and clients would think nothing
    /// changed. The watch and its triggers remain because the cause can go away.
    // </llm-prose>
    pub(crate) fn end_stale_subscriptions(&mut self, now: Instant) {
        let Some(failing) = self.failing() else { return };
        if self.stale_at(failing).is_none_or(|at| at > now) {
            return;
        }
        self.gave_up = Some(now);
        // <llm-prose>
        // These subscriptions kept the root from being idle, so without updating
        // `last_left` the watch could end before clients can subscribe again.
        // </llm-prose>
        self.last_left = now;
        let error = SyncError::unreadable(&self.root, failing.error);
        let reason = format!("changes to the root can't be read: {error}");
        for subscriber in mem::take(&mut self.subscribers).values() {
            subscriber.announce_failed(&reason);
        }
    }

    fn stale_at(&self, Failing { since, .. }: Failing) -> Option<Instant> {
        let since = self.gave_up.map_or(since, |at| at.max(since));
        (!self.subscribers.is_empty()).then(|| since + self.max_failing_sync)
    }

    // --- Announcing changes ---

    pub(in crate::root) fn start_wait(&mut self) {
        self.look = Look::Running;
        let root = self.root.clone();
        let has_listeners =
            !self.subscribers.is_empty() || self.root.settled.receiver_count() > 0;
        let wait = Wait {
            after: self.announced,
            settle: self.root.settings.settle,
            timeout: has_listeners.then_some(MAX_WAIT),
        };
        // <llm-prose>
        // Without listeners, `wait_for_events` saves CPU time: it doesn't make the
        // library crawl after lost events or look at uncovered paths (such as on NFS).
        //
        // A change found late still reaches clients, because the view records it under
        // the tick of the sync that finds it, which is newer than any clock they already
        // have.
        // </llm-prose>
        let end = CancellationToken::new();
        self.quiet_wait = (!has_listeners).then(|| end.clone());
        self.jobs.spawn(async move {
            let news = News::wait(&root, wait, has_listeners);
            let news = end.run_until_cancelled(news).await;
            Finished::Waited(news.unwrap_or(Ok(News::Nothing)))
        });
    }

    fn end_quiet_wait(&mut self) {
        if let Some(end) = self.quiet_wait.take() {
            end.cancel();
        }
    }

    pub(crate) fn announce(&mut self) -> Result<(), SyncError> {
        // <llm-prose>
        // If we read the clock after announcing, a change could land in the view after a
        // subscriber queries it and still be included in `announced`, so the subscriber
        // wouldn't hear about it until something else changes.
        // </llm-prose>
        let view = self.root.watched.view()?;
        self.announced = view.clock();
        self.log_losses(&view);
        drop(view);
        self.announce_settled();
        self.warm_hashes();
        Ok(())
    }

    pub(in crate::root) fn announce_settled(&self) {
        self.tell_subscribers();
        self.root.settled.send_replace(());
    }

    pub(super) fn tell_subscribers(&self) {
        for subscriber in self.subscribers.values() {
            subscriber.announce_settled();
        }
    }

    // --- Timers ---

    fn next_wakeup(&self) -> Option<Instant> {
        let sync = match self.look {
            Look::SyncAt(at) => Some(at),
            Look::Running | Look::Never => None,
        };
        let stale = self.failing().and_then(|failing| self.stale_at(failing));
        let timers = [self.next_gc, self.next_idle_check, sync, stale];
        timers.into_iter().flatten().min()
    }

    fn start_due_jobs(&mut self, now: Instant) {
        self.end_stale_subscriptions(now);
        if self.owes_recovery && self.failing().is_none() {
            self.owes_recovery = false;
            self.announce_settled();
        }
        match self.look {
            Look::SyncAt(at) if at <= now => {
                self.look = Look::Running;
                let root = self.root.clone();
                self.jobs.spawn(async move {
                    Finished::Synced(root.sync_library(SyncMode::Events, None).await)
                });
            }
            Look::SyncAt(_) | Look::Running | Look::Never => {}
        }
        if self.next_gc.is_some_and(|at| at <= now) {
            let settings = self.root.settings;
            self.start_forgetting(settings.gc_age, None);
            self.next_gc = settings.gc_interval.and_then(|i| now.checked_add(i));
        }
        if self.next_idle_check.is_some_and(|at| at <= now) {
            self.ask_if_idle(now);
        }
    }

    fn start_forgetting(
        &mut self,
        min_age: Duration,
        reply: Option<Reply<Result<(), SyncError>>>,
    ) {
        let root = self.root.clone();
        self.jobs.spawn(async move {
            let result = root.watched.forget_deleted(min_age).await;
            Finished::Forgotten { result: result.map_err(SyncError::from), reply }
        });
    }

    fn note_forgotten(&mut self) -> Result<(), SyncError> {
        let view = self.root.watched.view()?;
        let forgotten = view.forgotten().through.tick;
        self.cursors.forget_before(forgotten);
        if mem::replace(&mut self.forgotten, forgotten) != forgotten {
            // <llm-prose>
            // Forgetting deletions can force a client to get a complete list. That
            // answer's clock must be from after those deletions were forgotten, or the
            // client's next query gets a complete list again, and `Root::now` could
            // otherwise return an older clock.
            // </llm-prose>
            let now = view.clock().tick();
            self.status.send_modify(|status| status.synced = status.synced.max(now));
            // <llm-prose>
            // Forgetting deletions changes no files, so our wait won't end, but it can
            // still change which files a `since` term matches.
            // </llm-prose>
            self.announce_settled();
        }
        Ok(())
    }

    pub(crate) fn subscribers(&self) -> Subscribers {
        Subscribers { count: self.subscribers.len(), last_left: self.last_left }
    }

    pub(in crate::root) fn ask_if_idle(&mut self, now: Instant) {
        self.next_idle_check = None;
        let root = self.root.clone();
        let subscribers = self.subscribers();
        self.jobs.spawn(async move {
            let answer = root.registry.end_if_idle(&root, subscribers, now, IDLE_REASON);
            Finished::AskedIfIdle(answer.await)
        });
    }

    // --- The end ---

    pub(super) fn request_end(&mut self, end: WatchEnd) {
        self.look = Look::Never;
        self.root.registry.request_end(&self.root, end);
    }

    async fn end(self, end: End) -> PathBuf {
        let (root, status) = self.drop_requests(end);
        // <llm-prose>
        // `unwatch` fails only if the library's watch has already ended, for example
        // because it crashed.
        // </llm-prose>
        let _ = root.watched.clone().unwatch().await;
        // <llm-prose>
        // `Root::closed` unblocks when `status` drops, so we keep it until `unwatch`
        // finishes.
        // </llm-prose>
        drop(status);
        root.path().to_owned()
    }

    // <llm-prose>
    /// Publishes `status.ended` before dropping `self`'s pending requests, so waiting
    /// callers get the reason without waiting for the library.
    // </llm-prose>
    fn drop_requests(self, end: End) -> (Arc<Root>, watch::Sender<RootStatus>) {
        let Self { root, status, subscribers, .. } = self;
        let (end, is_exit) = match end {
            End::Watch(end) => (end, false),
            End::Daemon => {
                let reason = "the daemon is exiting".to_owned();
                (WatchEnd { reason, cause: EndCause::DaemonExits }, true)
            }
        };
        let reason = end.reason.clone();
        status.send_modify(|status| status.ended = Some(end));
        if !is_exit {
            warn!("{}: the watch ends: {reason}", root.path().display());
            for subscriber in subscribers.values() {
                subscriber.announce_cancelled(&reason);
            }
        }
        (root, status)
    }

    // --- Tests ---

    #[cfg(test)]
    pub(crate) fn keep_quiet(&mut self) {
        self.look = Look::Never;
        self.next_gc = None;
        self.next_idle_check = None;
    }

    #[cfg(test)]
    pub(in crate::root) fn is_busy(&self) -> bool {
        !self.jobs.is_empty()
    }
}

impl fmt::Debug for RootActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootActor").field("root", &self.root).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::root) enum Look {
    SyncAt(Instant),
    Running,
    Never,
}

pub(super) enum News {
    Nothing,
    Changed,
    Moved(WatchEnd),
}

impl News {
    async fn wait(
        root: &Root,
        wait: Wait,
        has_listeners: bool,
    ) -> Result<Self, SyncError> {
        let outcome = if has_listeners {
            root.watched.wait(wait).await
        } else {
            root.watched.wait_for_events(wait).await
        };
        match outcome? {
            WaitOutcome::Changed => {}
            WaitOutcome::TimedOut => return Ok(Self::Nothing),
        }
        // <llm-prose>
        // If a directory above the root was replaced with a symlink, these changes may
        // belong to another directory, so we end the watch instead of announcing them.
        // </llm-prose>
        Ok(match root.moved().await {
            Some(end) => Self::Moved(end),
            None => Self::Changed,
        })
    }
}

pub(super) enum Finished {
    Synced(Result<Snapshot, SyncError>),
    Waited(Result<News, SyncError>),
    EnterSynced {
        id: StateId,
        name: StateName,
        metadata: Option<Value>,
        result: Result<Snapshot, SyncError>,
        reply: Reply<Result<AssertedState, CommandError>>,
    },
    LeaveSynced {
        id: StateId,
        metadata: Option<Value>,
        result: Result<Snapshot, SyncError>,
        reply: Reply<Option<SyncError>>,
    },
    Forgotten {
        result: Result<(), SyncError>,
        reply: Option<Reply<Result<(), SyncError>>>,
    },
    Warmed(Tick),
    AskedIfIdle(IdleAnswer),
}
