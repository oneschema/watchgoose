// SPDX-License-Identifier: MPL-2.0

use super::{
    AssertedState, EndCause, Registration, RootActivity, RootActor, Snapshot, SyncError,
    TimeLimit, Unsent, WatchEnd,
    actor::{Message, RETRY_DELAY, Reply, RootStatus},
    comparisons::ComparisonRequest,
    evaluation::{Evaluation, Scope},
    queries::{StartedQueries, Step},
    subscriber::Subscriber,
};
use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec, Era, MergeBase, clock_value},
    config::{RootConfig, Settings, WrongType},
    content::{CacheStats, DiskRoot, HashCache},
    error::CommandError,
    events::EventSender,
    held::HeldChanges,
    names::{CursorName, StateName, SubscriptionName},
    query::{Audience, Freshness, Position, Query, Settle},
    registry::{Registry, WatchKey},
    rows::{Files, RowName},
    runtime::{FreeOnPool, blocking},
    system::{canonicalize, plain_path},
    utf8::LeftOut,
    value::Value,
};
#[cfg(test)]
use crate::{
    inspect::Inspect,
    sync_gate::{HeldSyncs, SyncGate},
};
use gander::{
    Changes, EndReason, Error as LibraryError, LocalRoot, Query as LibraryQuery,
    QueryResult, RelPath, SyncMode, UnreadablePath, Wait,
    mailbox::mailbox,
    stats::RootStats,
    view::{Doubts, Tick, View},
    wire::Wire,
};
#[cfg(test)]
use std::sync::{Mutex, MutexGuard};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use watchgoose_sys::CaseSensitivity;
use watchgoose_types::{request::WatchId, units::ProcessId};

pub(super) const RECRAWL_REASON: &str = "debug-recrawl";
const RETIRED_SETTING: &str = "watchgoose_trust_fsevents";
pub(super) const SYNC_TIMEOUT: Duration = Duration::from_secs(60);
const VCS_LOCKS: [&str; 2] = [".git/index.lock", ".hg/wlock"];

// <llm-prose>
/// A handle to the task in `actor` that owns a root's mutable state.
///
/// The mailbox is unbounded, but it can't grow without bound because callers wait for
/// each request's answer, and other messages are sent at most once per query,
/// subscription, or asserted state. The exception is `Message::AnnounceRecovery`, which
/// a subscription sends each time it looks at the root's view while syncs fail. The
/// mailbox stays bounded because a subscription only looks when the task wakes it up.
// </llm-prose>
pub struct Root {
    pub(super) era: Era,
    config: RootConfig,
    pub(super) settings: Settings,
    pub(super) case: CaseSensitivity,
    pub(super) started: Instant,
    pub(super) watched: FreeOnPool<LocalRoot>,
    pub(super) messages: mpsc::UnboundedSender<Message>,
    pub(super) comparisons: mpsc::UnboundedSender<ComparisonRequest>,
    // <llm-prose>
    /// Caps `comparisons` at one waiting request so callers that give up and retry can't
    /// pile up requests while a comparison takes minutes.
    // </llm-prose>
    pub(super) comparison_room: Arc<Semaphore>,
    pub(super) started_queries: StartedQueries,
    pub(super) status: watch::Receiver<RootStatus>,
    pub(super) settled: watch::Sender<()>,
    pub(super) hashes: FreeOnPool<HashCache>,
    pub(super) registry: Registry,
    #[cfg(test)]
    hooks: Mutex<TestHooks>,
    #[cfg(test)]
    sync_gate: Arc<SyncGate>,
}

impl Root {
    pub fn create(
        watched: LocalRoot,
        daemon_started: SystemTime,
        config: RootConfig,
        case: CaseSensitivity,
        registry: Registry,
        max_failing_sync: Duration,
        #[cfg(test)] sync_gate: Arc<SyncGate>,
    ) -> Result<RootActor, CommandError> {
        let settings = Settings::new(&config)
            .map_err(|error: WrongType| CommandError::RootResolve(error.to_string()))?;
        // <llm-prose>
        // A client could miss a change made after subscribing if the root's task read its
        // initial view only after starting, because the task waits for changes after this
        // view.
        // </llm-prose>
        let view = watched.view();
        let view = view.map_err(|error| CommandError::RootResolve(error.to_string()))?;
        if config.file.contains_key(RETIRED_SETTING) {
            warn!(
                "{}: the setting {RETIRED_SETTING} has no effect any more, because queries \
                 now use events on every system. Remove it from the config file. To read the \
                 whole tree in each query instead, set watchgoose_always_crawl to true",
                plain_path(watched.path()).display()
            );
        }
        let (messages, received) = mailbox();
        let (comparisons, requests) = mailbox();
        let (started_queries, queries) = StartedQueries::new();
        let (status_sender, status) = watch::channel(RootStatus::default());
        let root = Self {
            era: Era::new(daemon_started, view.clock().to_message().watch),
            config,
            settings,
            case,
            started: Instant::now(),
            watched: FreeOnPool::new(watched),
            messages,
            comparisons,
            comparison_room: Arc::new(Semaphore::new(1)),
            started_queries,
            status,
            settled: watch::Sender::new(()),
            hashes: FreeOnPool::new(HashCache::new(settings.max_hashes)),
            registry,
            #[cfg(test)]
            hooks: Mutex::default(),
            #[cfg(test)]
            sync_gate,
        };
        let root = Arc::new(root);
        Ok(RootActor::new(
            root,
            received,
            requests,
            queries,
            status_sender,
            &view,
            max_failing_sync,
        ))
    }

    // <llm-prose>
    /// Returns the path for answers and messages. Open files in the root with `on_disk`.
    // </llm-prose>
    pub fn path(&self) -> &Path {
        plain_path(self.watched.path())
    }

    pub fn on_disk(&self) -> DiskRoot<'_> {
        DiskRoot::new(&self.watched)
    }

    pub fn watch_id(&self) -> WatchId {
        self.era.watch()
    }

    pub fn library(&self) -> &LocalRoot {
        &self.watched
    }

    pub fn config(&self) -> &RootConfig {
        &self.config
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn watched_for(&self) -> Duration {
        self.started.elapsed()
    }

    pub async fn stats(&self) -> Option<RootStats> {
        self.watched.stats().await.ok()
    }

    pub async fn activity(&self) -> Option<RootActivity> {
        self.ask(|reply| Message::Activity { reply }).await.ok()
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    pub fn case(&self) -> CaseSensitivity {
        self.case
    }

    pub(super) fn sync_mode(&self) -> SyncMode {
        if self.settings.always_crawl { SyncMode::Crawl } else { SyncMode::Normal }
    }

    pub(crate) fn era(&self) -> Era {
        self.era
    }

    pub(crate) fn key(&self) -> WatchKey {
        WatchKey { path: self.path().to_owned(), era: self.era }
    }

    pub(crate) fn idle_reap_age(&self) -> Option<Duration> {
        self.settings.idle_reap_age
    }

    pub fn readiness(&self, view: &View) -> Readiness {
        // <llm-prose>
        // If syncs start working again without finding a change, nothing is announced, so
        // the trigger must look again itself.
        // </llm-prose>
        if view.failing().is_some() {
            return Readiness::NotYet { ready_at: Some(Instant::now() + RETRY_DELAY) };
        }
        if view.lacks_changes() || is_vcs_busy(view) {
            return Readiness::NotYet { ready_at: None };
        }
        let changed = view.last_news_at();
        if changed.elapsed() >= self.settings.settle {
            return Readiness::Ready;
        }
        Readiness::NotYet { ready_at: changed.checked_add(self.settings.settle) }
    }

    pub fn announce_recovery(&self) {
        self.send(Message::AnnounceRecovery);
    }

    // <llm-prose>
    /// Returns a receiver notified after file changes, after lost events or recovery from
    /// them, and after forgotten deletions. Each receiver counts as a listener.
    // </llm-prose>
    pub fn settles(&self) -> watch::Receiver<()> {
        let receiver = self.settled.subscribe();
        self.send(Message::NewListener);
        receiver
    }

    pub async fn synced_clock(
        &self,
        freshness: Freshness,
        asked: Instant,
    ) -> Result<ClockOutput, SyncError> {
        let view = match freshness {
            // <llm-prose>
            // Because this answer includes no files, we skip syncing when `sync_timeout`
            // is 0.
            // </llm-prose>
            Freshness::AllowStale => Snapshot::new(self.watched.view()?),
            Freshness::Within(_) => self.sync(freshness, asked).await?.snapshot,
        };
        Ok(ClockOutput {
            clock: Clock { era: self.era, tick: self.now(&view) },
            warning: self.warning(&view, &view.unreadable()),
        })
    }

    #[cfg(test)]
    pub(crate) fn latest_clock(&self) -> Clock {
        Clock { era: self.era, tick: self.now(&self.view_for_test()) }
    }

    // <llm-prose>
    /// Picks the tick for an answer's clock without advancing it when a background sync
    /// finds nothing.
    ///
    /// Because the library also syncs in the background, we don't return
    /// `view.clock().tick()` directly. We cap `synced` at the snapshot's clock because
    /// `synced` can come from a sync that finished after this snapshot was taken.
    /// Otherwise, the client would never hear about changes in between.
    // </llm-prose>
    pub(super) fn now(&self, view: &View) -> Tick {
        let synced = self.status.borrow().synced;
        view.last_change().max(synced.min(view.clock().tick()))
    }

    pub fn view(&self) -> Result<Arc<View>, CommandError> {
        self.watched.view().map_err(CommandError::failed)
    }

    // <llm-prose>
    /// Returns the newest snapshot for a subscription or trigger reacting to a change.
    ///
    /// Requests that synced must use their own sync's snapshot instead. If a sync failed
    /// partway through, this snapshot can leave out existing files, so check
    /// `View::is_torn`.
    // </llm-prose>
    pub fn announced_snapshot(&self) -> Result<Snapshot, CommandError> {
        self.view().map(Snapshot::new)
    }

    pub async fn sync_fully(
        &self,
        limit: Option<TimeLimit>,
    ) -> Result<Snapshot, SyncError> {
        self.update(self.sync_mode(), limit).await
    }

    // <llm-prose>
    /// Returns a time limit measured from `asked` so anything the caller waits for next
    /// shares the same timeout.
    // </llm-prose>
    pub async fn sync(
        &self,
        freshness: Freshness,
        asked: Instant,
    ) -> Result<RequestedSync, SyncError> {
        let (mode, timeout) = match freshness {
            Freshness::Within(timeout) => (self.sync_mode(), timeout),
            // <llm-prose>
            // A `sync_timeout` of 0 skips syncing, except `SyncMode::None` still syncs if
            // the tree has never been read so the answer won't silently omit files.
            // </llm-prose>
            Freshness::AllowStale => (SyncMode::None, SYNC_TIMEOUT),
        };
        let limit = TimeLimit::since(asked, timeout);
        let snapshot = self.update(mode, Some(limit)).await?;
        #[cfg(test)]
        self.pause_after_sync().await;
        Ok(RequestedSync { snapshot, limit })
    }

    pub async fn recrawl(&self) -> Result<(), CommandError> {
        let _ = self.ask(|reply| Message::CountRecrawl { reply }).await;
        info!("{}: {RECRAWL_REASON}: scheduling a tree recrawl", self.path().display());
        self.update(SyncMode::Crawl, None)
            .await
            .map(drop)
            .map_err(|error| CommandError::failed(format!("the recrawl failed: {error}")))
    }

    // <llm-prose>
    /// Syncs the view, notifies the root's task, and ends the watch if the root is lost.
    // </llm-prose>
    pub async fn update(
        &self,
        mode: SyncMode,
        limit: Option<TimeLimit>,
    ) -> Result<Snapshot, SyncError> {
        match self.sync_library(mode, limit).await {
            Ok(view) => {
                let synced = view.clone();
                // <llm-prose>
                // We wait for the root's task to publish this sync's tick so a client's
                // next answer can't get an older clock.
                // </llm-prose>
                let _ =
                    self.ask(|reply| Message::Synced { mode, view: synced, reply }).await;
                Ok(view)
            }
            Err(error) => {
                if !error.ends_watch() {
                    return Err(error);
                }
                let _ = self.registry.end_watch(self, &error).await;
                // <llm-prose>
                // Another caller may have ended the watch while this sync ran, and its
                // reason is more informative than the library's error.
                // </llm-prose>
                let ended = self.end_reason();
                Err(ended.map_or(error, SyncError::Ended))
            }
        }
    }

    pub(crate) async fn sync_library(
        &self,
        mode: SyncMode,
        limit: Option<TimeLimit>,
    ) -> Result<Snapshot, SyncError> {
        #[cfg(test)]
        {
            let mut hooks = self.hooks();
            hooks.requested_modes.push(mode);
            hooks.sync_requested.notify_one();
            if let Some(error) = hooks.next_failure.take() {
                return Err(error);
            }
        }
        if let Some(limit) = limit.filter(|limit| limit.left().is_zero()) {
            return Err(SyncError::TimedOut(limit.timeout));
        }
        let synced = self.watched.sync_view(mode, limit.map(TimeLimit::left)).await;
        synced
            .map(Snapshot::new)
            .map_err(|error| SyncError::from(error).with_limit(limit))
    }

    pub async fn query(
        self: &Arc<Self>,
        query: &Arc<Query>,
        caller: &Caller,
    ) -> Result<QueryOutput, CommandError> {
        if let Some(id) = &query.request_id {
            debug!("request_id = {id}");
        }
        let now = Instant::now();
        let first = match query.settle {
            Some(_) => Step::WaitingForSettle,
            None => Step::WaitingForSync { since: now },
        };
        let progress = self.started_queries.add(caller, now, first);
        // <llm-prose>
        // Settling uses its own timeout, so we start the sync timeout afterward.
        // </llm-prose>
        let asked = match query.settle {
            Some(settle) => {
                caller.unless_gone(self.wait_until_settled(settle)).await??;
                progress.wait_for_sync();
                Instant::now()
            }
            None => caller.asked,
        };
        // <llm-prose>
        // We read the cursor before syncing so it can't be newer than the view.
        // </llm-prose>
        let (cursor, base) = match &query.since {
            Some(ClockSpec::Cursor(name)) => {
                let name = name.clone();
                let found = self.ask(|reply| Message::FindCursor { name, reply }).await;
                (found.map_err(|error| error.for_query())?, None)
            }
            Some(ClockSpec::SourceControl(since)) => (None, Some(&since.base)),
            Some(ClockSpec::Clock(_) | ClockSpec::Timestamp(_)) | None => (None, None),
        };
        let synced = caller.unless_gone(self.sync(query.freshness, asked)).await?;
        let RequestedSync { snapshot, limit } =
            synced.map_err(|error| error.for_query())?;
        progress.generate();
        let scope = Scope::Requested { cursor };
        let output =
            self.answer_client(query, base, scope, snapshot, Some(limit), caller);
        let output = output.await?;
        if let Some(ClockSpec::Cursor(name)) = &query.since {
            #[cfg(test)]
            self.run_hook(|hooks| &mut hooks.before_cursor_moves);
            // <llm-prose>
            // A client that left right after the search won't receive this answer, so we
            // mustn't advance the cursor.
            // </llm-prose>
            caller.check()?;
            self.send(Message::MoveCursor {
                name: name.clone(),
                tick: output.clock.tick,
            });
        }
        progress.succeed(output.files.len());
        Ok(output)
    }

    pub async fn query_for_program(
        &self,
        query: LibraryQuery,
        doubts: Doubts,
        caller: &Caller,
    ) -> Result<QueryResult, LibraryError> {
        let since = Instant::now();
        let progress =
            self.started_queries.add(caller, since, Step::WaitingForSync { since });
        let query = LibraryQuery { sync: self.mode_for_program(query.sync), ..query };
        let result = self.watched.query_with(query, doubts).await?;
        progress.succeed(count_paths(&result.changes));
        Ok(result)
    }

    pub fn mode_for_program(&self, mode: SyncMode) -> SyncMode {
        match mode {
            SyncMode::Normal => self.sync_mode(),
            SyncMode::Events | SyncMode::Crawl | SyncMode::None => mode,
        }
    }

    // <llm-prose>
    /// `client_base` is the merge base the client already has for an `scm` query or
    /// subscription. It is `None` without `scm`, when sending only a subscription's held
    /// changes, or after Git or jj failed for a subscription.
    ///
    /// If `client_base` doesn't match the current merge base, the answer lists the files
    /// that differ from that commit regardless of `scope`.
    // </llm-prose>
    pub(super) async fn answer_client(
        self: &Arc<Self>,
        query: &Arc<Query>,
        client_base: Option<&MergeBase>,
        scope: Scope,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<QueryOutput, CommandError> {
        let evaluation = Evaluation {
            root: self.clone(),
            query: query.clone(),
            audience: Audience::Client,
            scope,
            caller: caller.clone(),
        };
        let Some(client_base) = client_base else {
            return evaluation.answer(snapshot, None, limit).await;
        };
        let with = client_base.with.clone();
        let found = self.find_merge_base(&with, limit, caller).await?;
        let merge_base = MergeBase { with, commit: Some(found.commit.to_string()) };
        let new_base = (merge_base != *client_base).then_some(found);
        let output = evaluation.answer(snapshot, new_base, limit).await?;
        let merge_base = CheckedBase { base: merge_base, failure: None };
        Ok(QueryOutput { merge_base: Some(merge_base), ..output })
    }

    // <llm-prose>
    /// Searches the newest view without syncing. Triggers call this because the root
    /// wakes them only after the view has the changes.
    // </llm-prose>
    pub async fn changes_since(
        self: &Arc<Self>,
        query: &Arc<Query>,
        position: Option<Position>,
        audience: Audience,
        caller: &Caller,
    ) -> Result<QueryOutput, CommandError> {
        let evaluation = Evaluation {
            root: self.clone(),
            query: query.clone(),
            audience,
            scope: Scope::ChangesSince(position),
            caller: caller.clone(),
        };
        evaluation.answer(self.announced_snapshot()?, None, None).await
    }

    // <llm-prose>
    /// Builds a subscription answer for the unsent changes in `snapshot`, including
    /// held-back ones (see `HeldChanges`).
    ///
    /// If Git or jj fails or takes too long, the answer stays relative to the client's
    /// existing `base` and still includes every unsent change.
    // </llm-prose>
    pub async fn unsent_changes(
        self: &Arc<Self>,
        query: &Arc<Query>,
        base: Option<&MergeBase>,
        unsent: Unsent,
        snapshot: Snapshot,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<QueryOutput, CommandError> {
        let unsent = Arc::new(unsent);
        let Some(base) = base else {
            let scope = Scope::Unsent(unsent);
            return self.answer_client(query, None, scope, snapshot, limit, caller).await;
        };
        let limit = Some(TimeLimit::or_default(limit));
        let scope = Scope::Unsent(unsent.clone());
        let checked =
            self.answer_client(query, Some(base), scope, snapshot.clone(), limit, caller);
        let output = match checked.await {
            Err(CommandError::SourceControl(cause)) => {
                let scope = Scope::Unsent(unsent);
                let output =
                    self.answer_client(query, None, scope, snapshot, limit, caller);
                let merge_base = CheckedBase { base: base.clone(), failure: Some(cause) };
                QueryOutput { merge_base: Some(merge_base), ..output.await? }
            }
            checked => checked?,
        };
        match self.end_reason() {
            None => Ok(output),
            Some(reason) => Err(CommandError::failed(reason)),
        }
    }

    pub async fn hold_changes(
        &self,
        mut held: HeldChanges,
        since: Tick,
        through: Tick,
        directory_changes: bool,
    ) -> Result<HeldChanges, CommandError> {
        let view = self.view()?;
        Ok(blocking(move || {
            held.hold(&view, since, through, directory_changes);
            held
        })
        .await)
    }

    // <llm-prose>
    /// Syncs using `SyncMode::Events` to skip looking at all uncovered paths again, since
    /// the query already synced and passed the changed files to the library.
    ///
    /// Returns `None` if the sync fails, unless the failure ends the watch, because the
    /// client has to hear about that.
    // </llm-prose>
    pub(super) async fn sync_again(
        &self,
        limit: Option<TimeLimit>,
        caller: &Caller,
    ) -> Result<Option<Snapshot>, CommandError> {
        let synced = self.update(SyncMode::Events, Some(TimeLimit::or_default(limit)));
        let synced = caller.unless_gone(synced).await?;
        #[cfg(test)]
        if synced.is_ok() {
            self.pause_after_sync().await;
        }
        match synced {
            Ok(snapshot) => Ok(Some(snapshot)),
            Err(error) if error.ends_watch() => Err(error.for_query()),
            Err(error) => {
                warn!(
                    "a file changed while a query read it, and the query can't run again: \
                     {error}"
                );
                Ok(None)
            }
        }
    }

    // <llm-prose>
    /// Watchgoose may have missed a change, so we tell the library even if nobody reads
    /// these files again. The library fails here only if the watch has ended.
    // </llm-prose>
    pub(super) async fn look_again(&self, changed: Vec<RelPath>) {
        if !changed.is_empty() {
            let _ = self.watched.look_again(changed).await;
        }
    }

    pub(super) async fn wait_until_settled(
        &self,
        settle: Settle,
    ) -> Result<(), CommandError> {
        let failed =
            |error: String| CommandError::query_exec(format!("waitForSettle: {error}"));
        let timed_out = || {
            failed(format!(
                "timed out waiting for settle {}ms in {}ms",
                settle.period.as_millis(),
                settle.timeout.as_millis()
            ))
        };
        let sync_failed = |error: SyncError| match error {
            SyncError::TimedOut(_) => timed_out(),
            SyncError::Library(_)
            | SyncError::RootUnreadable { .. }
            | SyncError::FullCrawls(_)
            | SyncError::Ended(_) => failed(error.to_string()),
        };
        let limit = TimeLimit::new(settle.timeout);
        loop {
            if limit.left().is_zero() {
                return Err(timed_out());
            }
            self.sync_fully(Some(limit)).await.map_err(sync_failed)?;
            let (after, quiet_for) = {
                let view =
                    self.watched.view().map_err(|error| failed(error.to_string()))?;
                (view.clock(), view.last_news_at().elapsed())
            };
            if quiet_for >= settle.period {
                return Ok(());
            }
            let rest = settle.period - quiet_for;
            let timeout = rest.min(limit.left());
            self.watched
                .wait(Wait { after, settle: Duration::ZERO, timeout: Some(timeout) })
                .await
                .map_err(|error| failed(error.to_string()))?;
        }
    }

    // <llm-prose>
    /// Dropping the returned `Registration` removes the subscriber. The subscriber must
    /// treat the returned states as asserted and receives all later announcements.
    // </llm-prose>
    pub async fn subscribe(
        &self,
        name: SubscriptionName,
        process: Option<ProcessId>,
        info: Value,
        events: EventSender,
    ) -> Result<(Registration, BTreeSet<StateName>), CommandError> {
        let registration = Registration::new(self);
        let subscriber = Subscriber::new(name, registration.id(), process, info, events);
        self.ask(|reply| Message::Subscribe { subscriber, registration, reply })
            .await
            .map_err(|_| CommandError::failed("root was cancelled"))
    }

    pub async fn subscriber_info(&self) -> Vec<Value> {
        let infos = self.ask(|reply| Message::Subscribers { reply }).await;
        infos.unwrap_or_default()
    }

    pub async fn tell_subscribers(&self) {
        let _ = self.ask(|reply| Message::TellSubscribers { reply }).await;
    }

    // <llm-prose>
    /// Dropping the returned `AssertedState` ends the state. Reserving the name, syncing,
    /// and starting it happen in one message to the root's task, so the name doesn't stay
    /// reserved if the caller stops waiting.
    // </llm-prose>
    pub async fn enter_state(
        &self,
        name: &StateName,
        metadata: Option<Value>,
        limit: TimeLimit,
    ) -> Result<AssertedState, CommandError> {
        let owned = name.clone();
        self.ask(|reply| Message::EnterState { name: owned, metadata, limit, reply })
            .await
            .map_err(|error| error.for_state(name))?
    }

    // <llm-prose>
    /// Ends the state even when the sync fails, returning the error in that case.
    // </llm-prose>
    pub async fn leave_state(
        &self,
        state: AssertedState,
        metadata: Option<Value>,
        limit: TimeLimit,
    ) -> Option<SyncError> {
        let id = state.into_id();
        let left = self.ask(|reply| Message::LeaveState { id, metadata, limit, reply });
        left.await.unwrap_or_else(Some)
    }

    pub async fn states(&self) -> Vec<Value> {
        self.ask(|reply| Message::States { reply }).await.unwrap_or_default()
    }

    // <llm-prose>
    /// Returns a `WatchEnd` if the root's path now resolves to a different path.
    ///
    /// For example, if `/a/b` is watched and `/a` becomes a symlink to `/c`, commands for
    /// `/a/b` look for a root at `/c/b` and won't find this watch.
    // </llm-prose>
    pub(crate) async fn moved(&self) -> Option<WatchEnd> {
        let path = self.path().to_owned();
        blocking(move || moved(&path)).await
    }

    pub(crate) async fn closed(&self) {
        let mut status = self.status.clone();
        while status.changed().await.is_ok() {}
    }

    pub async fn cursors(&self) -> BTreeMap<CursorName, Tick> {
        self.ask(|reply| Message::Cursors { reply }).await.unwrap_or_default()
    }

    pub async fn forget_deleted(&self, min_age: Duration) -> Result<(), SyncError> {
        self.ask(|reply| Message::ForgetDeleted { min_age, reply }).await?
    }

    pub fn hash_stats(&self) -> CacheStats {
        self.hashes.stats()
    }

    pub(super) async fn ask<T, F>(&self, message: F) -> Result<T, SyncError>
    where
        F: FnOnce(Reply<T>) -> Message,
    {
        let (reply, answer) = oneshot::channel();
        self.send(message(reply));
        self.receive(answer).await
    }

    pub(super) async fn receive<T>(
        &self,
        answer: oneshot::Receiver<T>,
    ) -> Result<T, SyncError> {
        match answer.await {
            Ok(answer) => Ok(answer),
            // <llm-prose>
            // The root's task drops requests only when the watch has ended or is about
            // to.
            // </llm-prose>
            Err(_) => Err(self.why_it_ended().await),
        }
    }

    pub(super) async fn why_it_ended(&self) -> SyncError {
        let end = self.wait_for_end().await;
        let reason = end.map(|end| end.reason);
        SyncError::Ended(reason.unwrap_or_else(|| "root was cancelled".to_owned()))
    }

    pub(crate) fn end_reason(&self) -> Option<String> {
        self.status.borrow().ended.as_ref().map(|end| end.reason.clone())
    }

    async fn wait_for_end(&self) -> Option<WatchEnd> {
        let mut status = self.status.clone();
        status.wait_for(|status| status.ended.is_some()).await.ok()?.ended.clone()
    }

    // <llm-prose>
    /// Waits until the watch ends, returning `None` when the whole daemon is exiting.
    // </llm-prose>
    pub async fn end_for_program(&self) -> Option<EndReason> {
        let WatchEnd { reason, cause } = self.wait_for_end().await?;
        match cause {
            EndCause::DaemonExits => None,
            EndCause::RootLost(error) => Some(EndReason::RootUnavailable { error }),
            EndCause::FullCrawlsRefused => Some(EndReason::RefusedByDaemon { reason }),
            EndCause::Other => Some(EndReason::ByDaemon { reason }),
        }
    }

    pub(super) fn send(&self, message: Message) {
        // <llm-prose>
        // Sending fails if the watch has ended, and callers that need an answer notice
        // when their reply channel drops.
        // </llm-prose>
        let _ = self.messages.send(message);
    }

    #[cfg(test)]
    pub(crate) fn view_for_test(&self) -> Arc<View> {
        self.view().expect("the library hasn't crashed")
    }

    #[cfg(test)]
    pub(crate) fn snapshot_for_test(&self) -> Snapshot {
        Snapshot::new(self.view_for_test())
    }

    #[cfg(test)]
    pub(crate) fn hold_syncs(&self) -> HeldSyncs {
        SyncGate::close(&self.sync_gate)
    }

    #[cfg(test)]
    pub(crate) fn hooks(&self) -> MutexGuard<'_, TestHooks> {
        self.hooks.lock().expect("no thread panicked with this lock")
    }

    #[cfg(test)]
    pub(super) async fn pause_after_sync(&self) {
        let hook = {
            let mut hooks = self.hooks();
            hooks.syncs_of_requests += 1;
            hooks.after_sync.take()
        };
        if let Some(run) = hook {
            blocking(run).await;
        }
    }

    // <llm-prose>
    /// A hook can set another hook, so we drop the lock before running it.
    // </llm-prose>
    #[cfg(test)]
    pub(crate) fn run_hook<F>(&self, select: F)
    where
        F: FnOnce(&mut TestHooks) -> &mut Option<TestHook>,
    {
        let hook = select(&mut self.hooks()).take();
        if let Some(run) = hook {
            run();
        }
    }

    #[cfg(test)]
    pub(crate) async fn inspect<T, F>(&self, run: F) -> T
    where
        T: Send + 'static,
        F: FnOnce(&mut RootActor) -> T + Send + 'static,
    {
        let result = self.ask(|reply| {
            Message::Inspect(Inspect(Box::new(move |actor| {
                let _ = reply.send(run(actor));
            })))
        });
        result.await.expect("the root is watched")
    }
}

impl fmt::Debug for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Root").field("path", &self.path()).finish_non_exhaustive()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        debug!("root: final ref on {}", self.path().display());
    }
}

// <llm-prose>
/// Like `Root::moved`, for a job on the blocking pool.
// </llm-prose>
pub fn moved(root: &Path) -> Option<WatchEnd> {
    // <llm-prose>
    // We leave errors such as a missing root to the next sync, which fails too and ends
    // the watch with an error explaining why.
    // </llm-prose>
    let resolved = canonicalize(root).ok()?;
    (resolved != root).then(|| {
        let reason = format!(
            "{} is now {}, because a directory above it was replaced with a symlink. Watch \
             it again under that name",
            root.display(),
            resolved.display()
        );
        reason.into()
    })
}

pub fn is_vcs_busy(view: &View) -> bool {
    VCS_LOCKS.iter().any(|lock| {
        let lock = RelPath::new(lock.as_bytes()).expect("lock paths are valid");
        view.file(&lock).is_some_and(|file| file.exists())
    })
}

pub fn count_paths(changes: &Changes) -> usize {
    match changes {
        Changes::Fresh { files } => files.len(),
        Changes::FreshWithoutFiles => 0,
        Changes::Delta { changed, removed } => changed.len() + removed.len(),
    }
}

#[cfg(test)]
pub(crate) type TestHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestHooks {
    pub(crate) requested_modes: Vec<SyncMode>,
    pub(crate) sync_requested: Arc<Notify>,
    pub(crate) next_failure: Option<SyncError>,
    // <llm-prose>
    /// Runs after a command's sync succeeds, and again each time a query syncs again.
    // </llm-prose>
    pub(crate) after_sync: Option<TestHook>,
    pub(crate) syncs_of_requests: usize,
    // <llm-prose>
    /// Runs after the query syncs and finishes any comparison, and is skipped for queries
    /// that need no job.
    // </llm-prose>
    pub(crate) before_search: Option<TestHook>,
    // <llm-prose>
    /// Runs after the search drops the snapshot and before the query reads any file
    /// contents.
    // </llm-prose>
    pub(crate) after_search: Option<TestHook>,
    pub(crate) before_comparison: Option<TestHook>,
    pub(crate) before_cursor_moves: Option<TestHook>,
    pub(crate) before_redirect: Option<TestHook>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    NotYet {
        // <llm-prose>
        /// `None` when the tree must be read again first or a lock file must clear. The
        /// root announces both.
        // </llm-prose>
        ready_at: Option<Instant>,
    },
}

#[derive(Clone, Debug)]
pub struct RequestedSync {
    pub snapshot: Snapshot,
    pub limit: TimeLimit,
}

#[derive(Clone, Debug)]
pub struct QueryOutput {
    pub clock: Clock,
    pub merge_base: Option<CheckedBase>,
    pub is_fresh_instance: bool,
    pub files: Files,
    // <llm-prose>
    /// Populated only for triggers (`Audience::Trigger`).
    // </llm-prose>
    pub names: Vec<RowName>,
    pub left_out: LeftOut,
    pub forgotten: Tick,
    pub has_lost_events: bool,
    pub is_failing: bool,
    pub readiness: Readiness,
    // <llm-prose>
    /// Whether `relative_root` (or the root, if unset) may have changed. `files` never
    /// includes that directory itself.
    // </llm-prose>
    pub has_directory_changed: bool,
    pub unreadable: Vec<UnreadablePath>,
    pub warning: Option<String>,
}

impl QueryOutput {
    pub fn clock_value(&self) -> Value {
        clock_value(self.clock, self.merge_base.as_ref().map(|checked| &checked.base))
    }

    pub fn position(&self) -> Position {
        Position { since: self.clock.tick, forgotten: self.forgotten }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedBase {
    pub base: MergeBase,
    // <llm-prose>
    /// Why the last attempt to find a new merge base and compare files with it failed.
    /// When set, `base` is the merge base the subscription's client already had.
    // </llm-prose>
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockOutput {
    pub clock: Clock,
    pub warning: Option<String>,
}
