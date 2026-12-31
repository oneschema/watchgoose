// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! The root's task loop never awaits the library or the registry directly. Any work that
//! has to wait for them runs in a spawned task whose result comes back to the loop.
//! Messages that change `RootStatus` publish the update before replying.
// </llm-prose>

mod hashes;

use super::{
    Root, Snapshot, SyncError, WatchEnd,
    barrier::{BarrierFailures, Losses, describe_loss},
    cursors::Cursors,
    journal::{JournalLog, JournalNews, describe_unusable},
    queries::Queries,
};
#[cfg(test)]
use crate::inspect::Inspect;
use crate::{
    names::CursorName, registry::IdleAnswer, runtime::sleep_until_time, value::Value,
};
use hashes::HashWarmer;
use std::{
    collections::BTreeMap,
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
use tracing::{info, warn};
use watchy::{
    Clock as LibraryClock, SyncMode, Wait, WaitOutcome,
    mailbox::Inbox,
    view::{Failing, Tick, View},
};

pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);
const IDLE_REASON: &str = "it has had no activity. Set \
                           idle_reap_age_seconds in .watchmanconfig to change how long that takes";

pub(super) type Reply<T> = oneshot::Sender<T>;

#[derive(Debug)]
pub(super) enum Message {
    Synced {
        mode: SyncMode,
        view: Snapshot,
        reply: Reply<()>,
    },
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
    DescribeQueries {
        reply: Reply<(Value, Value)>,
    },
    ForgetDeleted {
        min_age: Duration,
        reply: Reply<Result<(), SyncError>>,
    },
    #[cfg(test)]
    Inspect(Inspect<RootActor>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RootStatus {
    // <llm-prose>
    /// The tick of the newest sync the daemon requested, used by `Root::now`. Forgetting
    /// deletions raises it too.
    // </llm-prose>
    pub(super) synced: Tick,
    pub(super) recrawls: u64,
    pub(super) ended: Option<WatchEnd>,
}

#[derive(Debug)]
pub enum End {
    Watch(WatchEnd),
    Daemon,
}

pub struct RootActor {
    pub(super) root: Arc<Root>,
    inbox: Inbox<Message>,
    status: watch::Sender<RootStatus>,
    cursors: Cursors,
    queries: Queries,
    barrier_failures: BarrierFailures,
    pub(super) losses: Losses,
    journal: JournalLog,
    has_warned: bool,
    jobs: JoinSet<Finished>,
    pub(super) look: Look,
    pub(super) announced: LibraryClock,
    forgotten: Tick,
    warmer: Option<HashWarmer>,
    next_gc: Option<Instant>,
    // <llm-prose>
    /// `None` means idle reaping is disabled, or we are waiting for the registry's
    /// answer.
    // </llm-prose>
    next_idle_check: Option<Instant>,
}

impl RootActor {
    pub(super) fn new(
        root: Arc<Root>,
        inbox: Inbox<Message>,
        queries: Queries,
        status: watch::Sender<RootStatus>,
        view: &View,
    ) -> Self {
        let now = Instant::now();
        let settings = root.settings;
        let next_idle_check = settings.idle_reap_age.and_then(|age| now.checked_add(age));
        let warmer = settings.warm_hashes.then(HashWarmer::default);
        Self {
            root,
            inbox,
            status,
            cursors: Cursors::default(),
            queries,
            barrier_failures: BarrierFailures::default(),
            losses: Losses::default(),
            journal: JournalLog::default(),
            has_warned: false,
            jobs: JoinSet::new(),
            look: Look::SyncAt(now),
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
            Message::DescribeQueries { reply } => {
                let not_recorded = self.root.started_queries.not_recorded();
                let _ = reply.send(self.queries.describe(not_recorded));
            }
            Message::ForgetDeleted { min_age, reply } => {
                self.start_forgetting(min_age, Some(reply));
            }
            #[cfg(test)]
            Message::Inspect(Inspect(run)) => run(self),
        }
    }

    fn finish(&mut self, job: Finished) {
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

    fn note_synced(&mut self, mode: SyncMode, synced: &View) {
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

    fn handle_failure(&mut self, now: Instant, error: &SyncError) {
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

    // --- Announcing changes ---

    pub(super) fn start_wait(&mut self) {
        self.look = Look::Running;
        let root = self.root.clone();
        let wait = Wait {
            after: self.announced,
            settle: self.root.settings.settle,
            timeout: None,
        };
        // <llm-prose>
        // `wait_for_events` saves CPU time: it doesn't make the
        // library crawl after lost events or look at uncovered paths (such as on NFS).
        //
        // A change found late still reaches clients, because the view records it under
        // the tick of the sync that finds it, which is newer than any clock they already
        // have.
        // </llm-prose>
        self.jobs.spawn(async move { Finished::Waited(News::wait(&root, wait).await) });
    }

    pub(crate) fn announce(&mut self) -> Result<(), SyncError> {
        let view = self.root.watched.view()?;
        self.announced = view.clock();
        self.log_losses(&view);
        drop(view);
        self.warm_hashes();
        Ok(())
    }

    // --- Timers ---

    fn next_wakeup(&self) -> Option<Instant> {
        let sync = match self.look {
            Look::SyncAt(at) => Some(at),
            Look::Running | Look::Never => None,
        };
        let timers = [self.next_gc, self.next_idle_check, sync];
        timers.into_iter().flatten().min()
    }

    fn start_due_jobs(&mut self, now: Instant) {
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
        }
        Ok(())
    }

    pub(super) fn ask_if_idle(&mut self, now: Instant) {
        self.next_idle_check = None;
        let root = self.root.clone();
        self.jobs.spawn(async move {
            let answer = root.registry.end_if_idle(&root, now, IDLE_REASON);
            Finished::AskedIfIdle(answer.await)
        });
    }

    // --- The end ---

    fn request_end(&mut self, end: WatchEnd) {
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
        let Self { root, status, .. } = self;
        let (end, is_exit) = match end {
            End::Watch(end) => (end, false),
            End::Daemon => {
                let reason = "the daemon is exiting".to_owned();
                (WatchEnd { reason }, true)
            }
        };
        let reason = end.reason.clone();
        status.send_modify(|status| status.ended = Some(end));
        if !is_exit {
            warn!("{}: the watch ends: {reason}", root.path().display());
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
    pub(super) fn is_busy(&self) -> bool {
        !self.jobs.is_empty()
    }
}

impl fmt::Debug for RootActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootActor").field("root", &self.root).finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Look {
    SyncAt(Instant),
    Running,
    Never,
}

enum News {
    Nothing,
    Changed,
    Moved(WatchEnd),
}

impl News {
    async fn wait(root: &Root, wait: Wait) -> Result<Self, SyncError> {
        let outcome = root.watched.wait_for_events(wait).await;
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

enum Finished {
    Synced(Result<Snapshot, SyncError>),
    Waited(Result<News, SyncError>),
    Forgotten {
        result: Result<(), SyncError>,
        reply: Option<Reply<Result<(), SyncError>>>,
    },
    Warmed(Tick),
    AskedIfIdle(IdleAnswer),
}

#[cfg(all(test, target_os = "linux"))]
pub(super) mod tests;
