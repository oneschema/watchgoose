// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::Clock,
    error::{EndReason, Error},
    events::EventSources,
    ignore::IgnoreRules,
    mailbox::{Inbox, mailbox},
    reasons::CrawlReason,
    root::{Published, RootHandle},
    runtime::{catch_panic, now, sleep_until_time},
    schedule::{Checks, Demand, Requested, Schedule, SyncOutcome},
    stats::{PastLoss, PastSync, RootStats, SyncStats},
    sync::WaitOutcome,
    ticks::RootTicks,
    view::{Failing, View},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::pending,
    mem,
    panic::resume_unwind,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    select,
    sync::{oneshot, watch},
    task::{JoinError, JoinHandle, spawn_blocking},
};
use watchy_core::{
    engine::{self, Engine, RootUnavailable, SyncMode},
    path::RelPath,
    platform::Platform,
};
use watchy_sys::DirFileSystem;

// <llm-prose>
/// Draining several messages at once lets callers that asked together share a sync, while
/// the cap stops a steady stream of messages from delaying the rest of the loop.
// </llm-prose>
const MESSAGES_PER_WAKEUP: usize = 16;

pub(crate) type Reply<T> = oneshot::Sender<T>;

#[derive(Debug)]
pub(crate) struct Unwatched;

#[derive(Debug)]
pub(crate) enum Message {
    Sync(SyncRequest),
    Wait(Waiter),
    ForgetDeleted(ForgetRequest),
    LookAgain { paths: Vec<RelPath>, reply: Reply<()> },
    Stats(Reply<RootStats>),
}

#[derive(Debug)]
pub(crate) struct SyncRequest {
    pub(crate) requested: Requested,
    pub(crate) max_age: Option<Duration>,
    pub(crate) asked: Instant,
    pub(crate) reply: Reply<Result<Arc<View>, Error>>,
}

impl SyncRequest {
    // <llm-prose>
    /// Any sync that satisfies a higher value also satisfies a lower one.
    // </llm-prose>
    fn strictness(&self) -> (bool, Option<Instant>) {
        match self.max_age {
            None => (true, None),
            Some(age) => (false, self.asked.checked_sub(age)),
        }
    }
}

// <llm-prose>
/// Accepted syncs still run even after the caller leaves. Keeping only the strictest
/// abandoned request per sync kind prevents them from piling up while a slow sync runs.
// </llm-prose>
pub(super) fn merge_abandoned(syncs: &mut Vec<SyncRequest>) {
    let mut strictest: BTreeMap<Requested, SyncRequest> = BTreeMap::new();
    for request in syncs.extract_if(.., |request| request.reply.is_closed()) {
        let kept = strictest.get(&request.requested);
        if kept.is_none_or(|kept| kept.strictness() < request.strictness()) {
            strictest.insert(request.requested, request);
        }
    }
    syncs.extend(strictest.into_values());
}

#[derive(Debug)]
pub(crate) struct ForgetRequest {
    pub(crate) min_age: Duration,
    pub(crate) reply: Reply<()>,
}

#[derive(Debug)]
pub(crate) struct Waiter {
    pub(crate) after: Clock,
    pub(crate) settle: Duration,
    pub(crate) checks: Checks,
    pub(crate) deadline: Option<Instant>,
    pub(crate) reply: Reply<Result<WaitOutcome, Error>>,
}

impl Waiter {
    // <llm-prose>
    /// A loss of events that's new to the caller skips the settle time. Otherwise a crawl
    /// might run first, and the caller would never learn that the view lacked changes.
    // </llm-prose>
    fn settles_at(&self, view: &View) -> Option<Instant> {
        // <llm-prose>
        // Because callers get clocks only from views and `view` is the newest snapshot, a
        // later tick can't belong to this watch. Treating it like a clock from another
        // watch avoids waiting until this watch reaches that tick.
        // </llm-prose>
        let after = view.tick_of(self.after).filter(|after| *after <= view.store.now());
        if after.is_some_and(|after| view.last_news() <= after) {
            return None;
        }
        let has_new_loss = after.is_some_and(|after| view.has_new_loss_since(after));
        let settle = if has_new_loss { Duration::ZERO } else { self.settle };
        view.last_news_at().checked_add(settle)
    }
}

pub(super) const MAX_SUSPECTS: usize = 10_000;

// <llm-prose>
/// Past `MAX_SUSPECTS`, we drop the paths and crawl on the next sync. That isn't a loss
/// of events, so existing clocks stay valid.
// </llm-prose>
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Suspects {
    Paths(BTreeSet<RelPath>),
    TooMany,
}

impl Default for Suspects {
    fn default() -> Self {
        Self::Paths(BTreeSet::new())
    }
}

impl Suspects {
    pub(super) fn add(&mut self, new: Self) {
        match (&mut *self, new) {
            (Self::Paths(paths), Self::Paths(new)) => {
                paths.extend(new);
                if paths.len() > MAX_SUSPECTS {
                    *self = Self::TooMany;
                }
            }
            (Self::TooMany, Self::Paths(_) | Self::TooMany)
            | (Self::Paths(_), Self::TooMany) => *self = Self::TooMany,
        }
    }

    pub(super) fn are_none(&self) -> bool {
        match self {
            Self::Paths(paths) => paths.is_empty(),
            Self::TooMany => false,
        }
    }
}

pub(crate) struct RootActor<P: Platform, S> {
    root: PathBuf,
    inbox: Inbox<Message>,
    stop: oneshot::Receiver<Unwatched>,
    publisher: watch::Sender<Published>,
    view: Arc<View>,
    engine: Option<OpenEngine<P>>,
    sources: EventSources,
    start_job: S,
    job: Option<RunningJob<P>>,
    syncs: Vec<SyncRequest>,
    forgets: Vec<ForgetRequest>,
    suspects: Suspects,
    ticks: RootTicks,
    peek_is_due: bool,
    waiters: Vec<Waiter>,
    schedule: Schedule,
    history: SyncHistory,
}

impl<P, S> RootActor<P, S>
where
    P: Platform,
    S: FnMut(Job<P>) -> JoinHandle<JobResult<P>>,
{
    pub(crate) fn new(
        parts: RootParts<P>,
        runtime: Handle,
        start_job: S,
    ) -> (Self, RootHandle, oneshot::Sender<Unwatched>) {
        let RootParts { root, rules, view, engine, sources } = parts;
        let (mailbox, inbox) = mailbox();
        let (publisher, published) = watch::channel(Published::Watching(view.clone()));
        let (stop, stopped) = oneshot::channel();
        let engine = OpenEngine { engine, _is_open: publisher.clone() };
        let handle =
            RootHandle { root: root.clone(), rules, mailbox, published, runtime };
        let actor = Self {
            root,
            inbox,
            stop: stopped,
            publisher,
            view,
            engine: Some(engine),
            sources,
            start_job,
            job: None,
            syncs: Vec::new(),
            forgets: Vec::new(),
            suspects: Suspects::default(),
            ticks: RootTicks::every(P::TICK),
            peek_is_due: false,
            waiters: Vec::new(),
            schedule: Schedule::new(now()),
            history: SyncHistory::default(),
        };
        (actor, handle, stop)
    }

    pub(crate) fn run(self) -> impl Future<Output = Option<OpenEngine<P>>> {
        // <llm-prose>
        // We create `Publisher` outside the `async` block because the runtime can shut
        // down before the first poll.
        // </llm-prose>
        let publisher = Publisher(self.publisher.clone());
        async move {
            catch_panic(self.run_until_it_ends()).await.unwrap_or_else(|panic| {
                publisher.0.send_replace(Published::Crashed);
                resume_unwind(panic)
            })
        }
    }

    async fn run_until_it_ends(mut self) -> Option<OpenEngine<P>> {
        let last = loop {
            let next = self.next_wakeup();
            // <llm-prose>
            // We don't listen for events while a job runs because we can't start a sync.
            // </llm-prose>
            let listens = self.job.is_none()
                && self.schedule.listens_for_events(self.view.facts(), now());
            // <llm-prose>
            // We use `biased` so test runs are deterministic, which means no branch may
            // starve the ones below it.
            // </llm-prose>
            select! {
                biased;
                stop = &mut self.stop => break match stop {
                    Ok(Unwatched) => Published::Unwatched(self.view.clone()),
                    Err(_) => Published::WatchyStopped(self.view.clone()),
                },
                result = RunningJob::finished(&mut self.job) => match result {
                    Ok(result) => if let Some(reason) = self.finish_job(result, now()) {
                        let view = self.view.clone();
                        break Published::Refused { view, reason };
                    },
                    Err(error) => {
                        self.job = None;
                        break if error.is_panic() {
                            Published::Crashed
                        } else {
                            Published::WatchyStopped(self.view.clone())
                        };
                    }
                },
                arrived = self.sources.arrived(), if listens => match arrived {
                    Ok(()) => self.schedule.note_events(),
                    Err(_) => break Published::WatchyStopped(self.view.clone()),
                },
                // <llm-prose>
                // `has_arrived` mustn't call the file system, which can take a long time,
                // for example on a frozen volume. A job does the rest.
                // </llm-prose>
                () = self.ticks.tick(), if listens => {
                    let has_arrived = match &mut self.engine {
                        Some(open) => open.engine.has_arrived(),
                        None => false,
                    };
                    self.peek_is_due =
                        has_arrived || self.ticks.is_look_due();
                }
                message = self.inbox.recv() => match message {
                    Some(message) => {
                        let waiters = self.waiters.len();
                        self.receive_waiting(message);
                        if self.waiters.len() > waiters {
                            self.ticks.note_activity();
                        }
                    }
                    None => break Published::WatchyStopped(self.view.clone()),
                },
                () = sleep_until_time(next) => {}
            }
            let now = now();
            // <llm-prose>
            // We prune abandoned waiters before scheduling work so a dropped wait can't
            // trigger a background check.
            // </llm-prose>
            self.waiters.retain(|waiter| !waiter.reply.is_closed());
            self.answer_covered_syncs(now);
            self.start_job_if_needed(now);
            self.answer_waiters(now);
        };
        self.end(last).await
    }

    fn receive_waiting(&mut self, first: Message) {
        self.receive(first);
        for _ in 1..MESSAGES_PER_WAKEUP {
            let Some(message) = self.inbox.try_recv() else { return };
            self.receive(message);
        }
    }

    fn receive(&mut self, message: Message) {
        match message {
            Message::Sync(request) => self.syncs.push(request),
            Message::Wait(waiter) => self.waiters.push(waiter),
            Message::ForgetDeleted(request) => self.forgets.push(request),
            Message::LookAgain { paths, reply } => {
                self.suspects.add(Suspects::Paths(paths.into_iter().collect()));
                self.note_suspects();
                let _ = reply.send(());
            }
            Message::Stats(reply) => {
                let _ = reply.send(self.stats(now()));
            }
        }
    }

    fn stats(&self, now: Instant) -> RootStats {
        let SyncHistory {
            worked,
            failed,
            crawls,
            losses,
            last_loss_noticed,
            last,
            slowest,
            last_crawl,
        } = &self.history;
        let ago = |at: Instant| now.saturating_duration_since(at);
        let past =
            |sync: &EndedSync| PastSync { ended_ago: ago(sync.ended), took: sync.took };
        let last_loss = self.view.last_loss().zip(*last_loss_noticed);
        let running = self.job.as_ref().filter(|job| job.syncs_view);
        RootStats {
            syncs: SyncStats {
                worked: *worked,
                failed: *failed,
                crawls: crawls.clone(),
                last: last.as_ref().map(past),
                last_crawl: last_crawl.as_ref().map(past),
                slowest: *slowest,
                running_for: running.map(|job| ago(job.started)),
            },
            losses: *losses,
            last_loss: last_loss.map(|(loss, noticed)| PastLoss {
                reason: loss.reason,
                noticed_ago: ago(noticed),
            }),
            watcher: *self.view.watcher(),
            view: self.view.size(),
            uncovered: self.view.uncovered(),
            checks: self.schedule.check_status(self.demand(), now),
        }
    }

    fn note_suspects(&mut self) {
        let facts = self.view.facts();
        if !self.suspects.are_none() && self.schedule.listens_for_events(facts, now()) {
            self.schedule.note_events();
        }
    }

    // <llm-prose>
    /// If the sync met a directory that this watch refuses, its view is incomplete, so we
    /// return why and publish nothing.
    // </llm-prose>
    fn finish_job(&mut self, result: JobResult<P>, now: Instant) -> Option<EndReason> {
        let job = self.job.take().expect("the job that has finished was running");
        let JobResult { engine, done } = result;
        let mut refused = None;
        match done {
            Done::Refused(reason) => refused = Some(reason),
            Done::Updated { view, synced } => {
                self.finish_update(job, *view, synced, &engine.engine, now);
            }
            Done::Peeked { is_sync_due: true } => {
                self.schedule.note_events();
                self.ticks.note_activity();
            }
            Done::Peeked { is_sync_due: false } => {}
        }
        self.engine = Some(engine);
        refused
    }

    fn finish_update(
        &mut self,
        job: RunningJob<P>,
        mut view: View,
        synced: Option<Synced>,
        engine: &Engine<P>,
        now: Instant,
    ) {
        view.note_news_since(&self.view, now);
        let old_view = mem::replace(&mut self.view, Arc::new(view));
        if let Some(synced) = synced {
            self.note_sync(synced, engine, &old_view, job.started, now);
        }

        // <llm-prose>
        // We publish before replying so any caller that hears about a change sees it in
        // the newest snapshot.
        // </llm-prose>
        self.publisher.send_replace(Published::Watching(self.view.clone()));
        let answer = self.failure().map_or_else(|| Ok(self.view.clone()), Err);
        for request in job.syncs {
            let _ = request.reply.send(answer.clone());
        }
        for request in job.forgets {
            let _ = request.reply.send(());
        }
        // <llm-prose>
        // Dropping the old snapshot can take too long for a Tokio task (up to 17
        // milliseconds after a sync changes most of a million-file tree).
        // </llm-prose>
        spawn_blocking(move || drop(old_view));
    }

    fn note_sync(
        &mut self,
        synced: Synced,
        engine: &Engine<P>,
        old_view: &View,
        started: Instant,
        now: Instant,
    ) {
        let Synced { mode, suspects, result } = synced;
        let outcome = match result {
            Ok(took) => {
                let crawl = engine.last_crawl();
                let sync = EndedSync { ended: now, took: now - started };
                self.history.note(sync, crawl);
                let has_doubts = self.view.has_doubts();
                SyncOutcome::Worked { took, crawl, has_doubts }
            }
            Err(RootUnavailable(_)) => {
                self.history.failed += 1;
                self.suspects.add(suspects);
                SyncOutcome::Failed
            }
        };
        self.schedule.note_sync(mode, outcome, started, now);
        if self.view.last_loss() != old_view.last_loss() {
            self.history.losses += 1;
            self.history.last_loss_noticed = Some(now);
        }
        // <llm-prose>
        // We skip rearming event sources after a failed sync because the schedule retries
        // it after a second.
        // </llm-prose>
        if result.is_ok() {
            let has_events = self.sources.rearm();
            if has_events || engine.has_pending() {
                self.schedule.note_events();
            }
        }
        self.note_suspects();
    }

    // <llm-prose>
    /// We also run this after a job finishes so requests arriving during a sync can reuse
    /// it. Subscriptions that keep timing out rely on this.
    // </llm-prose>
    fn answer_covered_syncs(&mut self, now: Instant) {
        for request in mem::take(&mut self.syncs) {
            let SyncRequest { requested, max_age, asked, .. } = request;
            if max_age.is_some_and(|age| self.view.has_recent_sync(requested, asked, age))
            {
                self.schedule.note_use(now);
                let _ = request.reply.send(Ok(self.view.clone()));
            } else {
                self.syncs.push(request);
            }
        }
        merge_abandoned(&mut self.syncs);
    }

    fn start_job_if_needed(&mut self, now: Instant) {
        let mode = self.schedule.due(now, self.demand());
        let has_update = mode.is_some() || !self.forgets.is_empty();
        if !has_update && !self.peek_is_due {
            return;
        }
        let Some(engine) = self.engine.take() else { return };
        if has_update {
            self.start_update(engine, mode, now);
        } else {
            self.peek_is_due = false;
            self.ticks.note_look();
            let view = self.view.clone();
            let root = self.root.clone();
            let task = (self.start_job)(Job { root, engine, view, work: Work::Peek });
            self.job = Some(RunningJob::new(task, now));
        }
    }

    fn start_update(
        &mut self,
        engine: OpenEngine<P>,
        mode: Option<SyncMode>,
        now: Instant,
    ) {
        if !self.syncs.is_empty() {
            self.schedule.note_use(now);
        }
        let forgets = mem::take(&mut self.forgets);
        let min_age = forgets.iter().map(|request| request.min_age).min();
        let sync = mode.map(|mode| {
            self.peek_is_due = false;
            self.ticks.note_look();
            let suspects = mem::take(&mut self.suspects);
            let mode = match suspects {
                Suspects::Paths(_) => mode,
                Suspects::TooMany => SyncMode::Crawl,
            };
            SyncWork { mode, suspects, started: now }
        });
        let syncs_view = sync.is_some();
        // <llm-prose>
        // A due check can run even when a caller requested a crawl. Unless events were
        // lost, a check reads less than a crawl, so crawl callers keep waiting.
        // </llm-prose>
        let is_check = sync.as_ref().is_some_and(|sync| sync.mode == SyncMode::Check);
        let reads_everything = !is_check || self.view.facts().has_lost_events;
        let answers = |request: &mut SyncRequest| {
            reads_everything || request.requested < Requested::Crawl
        };
        let syncs = self.syncs.extract_if(.., answers).collect();
        let work = Work::Update { min_age, sync };
        let view = self.view.clone();
        let root = self.root.clone();
        let task = (self.start_job)(Job { root, engine, view, work });
        self.job =
            Some(RunningJob { syncs_view, syncs, forgets, ..RunningJob::new(task, now) });
    }

    fn answer_waiters(&mut self, now: Instant) {
        let failure = self.failure();
        for waiter in mem::take(&mut self.waiters) {
            let has_settled = self.settles_at(&waiter, now).is_some_and(|settled| {
                settled <= now
                    && waiter.deadline.is_none_or(|deadline| settled <= deadline)
            });
            let answer = if let Some(error) = &failure {
                Err(error.clone())
            } else if has_settled {
                if waiter.checks.are_wanted() {
                    self.schedule.note_use(now);
                }
                Ok(WaitOutcome::Changed)
            } else if waiter.deadline.is_some_and(|deadline| deadline <= now) {
                Ok(WaitOutcome::TimedOut)
            } else {
                self.waiters.push(waiter);
                continue;
            };
            let _ = waiter.reply.send(answer);
        }
    }

    // <llm-prose>
    /// After a loss of events, a wait that wants checks waits for the owed crawl. If
    /// events are lost again during or soon after that crawl, we answer anyway, or a
    /// system that always loses events would never report anything.
    // </llm-prose>
    fn settles_at(&self, waiter: &Waiter, now: Instant) -> Option<Instant> {
        if waiter.checks.are_wanted() && self.schedule.owes_crawl(self.view.facts(), now)
        {
            return None;
        }
        waiter.settles_at(&self.view)
    }

    fn failure(&self) -> Option<Error> {
        let Failing { error, .. } = self.view.failing()?;
        Some(Error::RootUnavailable { root: self.root.clone(), error })
    }

    fn demand(&self) -> Demand {
        Demand {
            requested: self.syncs.iter().map(|request| request.requested).max(),
            waiting: self.waiters.iter().map(|waiter| waiter.checks).max(),
            view: self.view.facts(),
        }
    }

    fn next_wakeup(&self) -> Option<Instant> {
        let now = now();
        let settled =
            self.waiters.iter().filter_map(|waiter| self.settles_at(waiter, now));
        let deadlines = self.waiters.iter().filter_map(|waiter| waiter.deadline);
        // <llm-prose>
        // An already-due sync would wake the loop repeatedly while a job is running.
        // </llm-prose>
        let sync = match self.job {
            Some(_) => None,
            None => self.schedule.next(self.demand()),
        };
        settled.chain(deadlines).chain(sync).min()
    }

    // <llm-prose>
    /// Dropping the reply channels without answering makes callers read the end reason
    /// from the published state.
    // </llm-prose>
    async fn end(self, last: Published) -> Option<OpenEngine<P>> {
        let Self {
            inbox,
            publisher,
            view,
            engine,
            sources,
            job,
            syncs,
            forgets,
            waiters,
            ..
        } = self;
        publisher.send_replace(last);
        let task = job.map(|job| job.task);
        // <llm-prose>
        // We drop these before awaiting a running job so callers are notified
        // immediately.
        // </llm-prose>
        drop((inbox, syncs, forgets, waiters, sources, view));
        match task {
            Some(task) => task.await.ok().map(|result| result.engine),
            None => engine,
        }
    }
}

#[derive(Debug, Default)]
struct SyncHistory {
    worked: u64,
    failed: u64,
    crawls: BTreeMap<CrawlReason, u64>,
    losses: u64,
    last_loss_noticed: Option<Instant>,
    last: Option<EndedSync>,
    slowest: Option<Duration>,
    last_crawl: Option<EndedSync>,
}

impl SyncHistory {
    fn note(&mut self, sync: EndedSync, crawl: Option<engine::CrawlReason>) {
        self.worked += 1;
        self.last = Some(sync);
        self.slowest = self.slowest.max(Some(sync.took));
        if let Some(reason) = crawl {
            *self.crawls.entry(reason.into()).or_default() += 1;
            self.last_crawl = Some(sync);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct EndedSync {
    ended: Instant,
    took: Duration,
}

pub(crate) struct RootParts<P> {
    pub(crate) root: PathBuf,
    pub(crate) rules: Option<Arc<IgnoreRules>>,
    pub(crate) view: Arc<View>,
    pub(crate) engine: Engine<P>,
    pub(crate) sources: EventSources,
}

pub(crate) struct Job<P> {
    root: PathBuf,
    engine: OpenEngine<P>,
    view: Arc<View>,
    pub(super) work: Work,
}

#[derive(Debug)]
pub(super) enum Work {
    Update { min_age: Option<Duration>, sync: Option<SyncWork> },
    Peek,
}

#[cfg(test)]
impl Work {
    pub(super) fn mode(&self) -> Option<SyncMode> {
        match self {
            Self::Update { sync, .. } => sync.as_ref().map(|sync| sync.mode),
            Self::Peek => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct SyncWork {
    mode: SyncMode,
    suspects: Suspects,
    started: Instant,
}

impl<P: Platform> Job<P> {
    pub(crate) fn run(self) -> JobResult<P> {
        let Self { root, engine: mut open, view, work } = self;
        let engine = &mut open.engine;
        let (min_age, sync) = match work {
            Work::Update { min_age, sync } => (min_age, sync),
            Work::Peek => {
                let is_sync_due = engine.peek(&view.store);
                return JobResult { engine: open, done: Done::Peeked { is_sync_due } };
            }
        };
        let mut view = View::clone(&view);
        if let Some(min_age) = min_age {
            view.store.advance();
            engine.forget_deleted(min_age, &mut view.store);
        }
        let synced = sync.map(|SyncWork { mode, suspects, started }| {
            if let Suspects::Paths(paths) = &suspects {
                engine.look_again(paths.iter().cloned().collect());
            }
            Synced { mode, suspects, result: view.sync(mode, started, engine) }
        });
        if let Some(path) = engine.refused_dir() {
            let path = path.clone();
            // <llm-prose>
            // If the directory was unmounted in the meantime, we get the file system below
            // it, which isn't the reason. On macOS, a volume that reports every change can
            // be the reason too.
            // </llm-prose>
            let found = DirFileSystem::of(&root.join(path.to_path_buf())).ok();
            let file_system = found
                .filter(|it| it.needs_full_crawls() || cfg!(target_os = "macos"))
                .and_then(|it| it.name);
            let reason = EndReason::NeedsFullCrawls { path, file_system };
            return JobResult { engine: open, done: Done::Refused(reason) };
        }
        JobResult { engine: open, done: Done::Updated { view: Box::new(view), synced } }
    }
}

pub(crate) struct JobResult<P> {
    engine: OpenEngine<P>,
    done: Done,
}

enum Done {
    Updated { view: Box<View>, synced: Option<Synced> },
    Peeked { is_sync_due: bool },
    Refused(EndReason),
}

struct Synced {
    mode: SyncMode,
    suspects: Suspects,
    result: Result<Duration, RootUnavailable>,
}

struct RunningJob<P> {
    task: JoinHandle<JobResult<P>>,
    started: Instant,
    syncs_view: bool,
    syncs: Vec<SyncRequest>,
    forgets: Vec<ForgetRequest>,
}

impl<P> RunningJob<P> {
    fn new(task: JoinHandle<JobResult<P>>, started: Instant) -> Self {
        Self { task, started, syncs_view: false, syncs: Vec::new(), forgets: Vec::new() }
    }

    async fn finished(job: &mut Option<Self>) -> Result<JobResult<P>, JoinError> {
        match job {
            Some(job) => (&mut job.task).await,
            None => pending().await,
        }
    }
}

// <llm-prose>
/// Keeps a `Published` sender alive as long as the engine is open.
///
/// `RootHandle::closed` returns once all senders are dropped, and the engine must already
/// be closed by then. Because a sync can still hold the engine after the root's task ends
/// (for example, during runtime shutdown), it needs its own sender. Keep `engine` first
/// so Rust drops it before `_is_open`.
// </llm-prose>
pub(crate) struct OpenEngine<P> {
    engine: Engine<P>,
    _is_open: watch::Sender<Published>,
}

// <llm-prose>
/// Publishes `WatchyStopped` on drop if the runtime shuts down before the root's task
/// finishes.
// </llm-prose>
struct Publisher(watch::Sender<Published>);

impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.send_if_modified(|published| {
            let Published::Watching(view) = published else { return false };
            *published = Published::WatchyStopped(view.clone());
            true
        });
    }
}
