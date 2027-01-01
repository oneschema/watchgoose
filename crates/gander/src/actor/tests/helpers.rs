// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Each sync job reads the simulated tree as soon as it runs, then holds its result until
//! the test calls `StartedJob::finish`, letting tests act in between.
// </llm-prose>

use crate::{
    actor::{Job, RootActor, RootParts, Unwatched},
    error::{EndReason, Error},
    events::EventSources,
    root::RootHandle,
    runtime::now,
    schedule::Checks,
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
    view::{Latest, View},
};
use hegel::{TestCase, generators as gs};
use std::{env, future::pending, iter, pin::pin, sync::Arc, time::Duration};
use tokio::{
    runtime::{Builder, Handle},
    select,
    sync::{mpsc, oneshot},
    task::{AbortHandle, JoinHandle, LocalSet, spawn_local, yield_now},
    time::timeout,
};
use watchgoose_core::{
    engine::{Engine, Limits, SyncMode},
    errno::Errno,
    full_crawls::FullCrawls,
    inotify::Inotify,
    path::RelPath,
    platform::Platform,
    store::{Stamp, Which},
};
use watchgoose_sim::{
    dirs::SimDirs,
    fs::{CaseRule, Op},
    inotify::SimInotify,
    world::{SharedWorld, World},
};

type SimPlatform = Inotify<SimDirs, SimInotify>;

pub(super) const SECOND: Duration = Duration::from_secs(1);
pub(super) const HOUR: Duration = Duration::from_secs(3600);
// <llm-prose>
/// Advancing the clock this far keeps newly created files from being reported as changed
/// again.
// </llm-prose>
pub(super) const LONG_ENOUGH_TO_SETTLE: Duration = Duration::from_secs(10);
pub(super) const ROOT: &str = "/root";
pub(super) const NORMAL: Option<SyncMode> = Some(SyncMode::Normal);
pub(super) const EVENTS: Option<SyncMode> = Some(SyncMode::Events);
pub(super) const EVENTS_ONLY: Option<SyncMode> = Some(SyncMode::EventsOnly);
pub(super) const CHECK: Option<SyncMode> = Some(SyncMode::Check);
pub(super) const CRAWL: Option<SyncMode> = Some(SyncMode::Crawl);
// <llm-prose>
/// `FIONREAD`, the second system call of a sync, asks how many event bytes are waiting.
// </llm-prose>
pub(super) const COUNT_EVENTS: u64 = 2;
// <llm-prose>
/// Reading the inotify queue is the third system call of a sync. If it fails with `EIO`,
/// the simulator drops the events it would have returned.
// </llm-prose>
pub(super) const READ_EVENTS: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Finish {
    Normally,
    WithPanic,
}

// <llm-prose>
/// A job started by the root's task. Dropping it without calling `finish` or `cancel`
/// leaves the job unfinished forever.
// </llm-prose>
pub(super) struct StartedJob {
    pub(super) mode: Option<SyncMode>,
    finish: oneshot::Sender<Finish>,
    task: oneshot::Receiver<AbortHandle>,
}

impl StartedJob {
    pub(super) fn finish(self, finish: Finish) {
        self.finish.send(finish).expect("the job waits for the test");
    }

    pub(super) async fn cancel(self) {
        self.task.await.expect("the job was started").abort();
    }
}

pub(super) struct TestRoot {
    pub(super) world: SharedWorld,
    pub(super) root: RootHandle,
    pub(super) stop: Option<oneshot::Sender<Unwatched>>,
    pub(super) started: mpsc::UnboundedReceiver<StartedJob>,
}

impl TestRoot {
    pub(super) fn new(setup: &[Op]) -> Self {
        Self::with_limits(setup, Limits::default())
    }

    pub(super) fn with_limits(setup: &[Op], limits: Limits) -> Self {
        let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
        for op in setup.iter().chain([&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE)]) {
            world.borrow_mut().apply(op);
        }
        let platform: SimPlatform =
            Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world.clone()));
        Self::on(world, platform, limits)
    }

    // <llm-prose>
    /// The first directory created after this is on a network file system.
    // </llm-prose>
    pub(super) fn with_full_crawls(full_crawls: FullCrawls) -> Self {
        let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
        world.borrow_mut().fs.has_remote_dirs = true;
        let mut engine = Engine::<SimPlatform>::new(Inotify::new(
            SimDirs::new(world.clone()),
            SimInotify::new(world.clone()),
        ));
        engine.set_full_crawls(full_crawls);
        Self::with_engine(world, engine)
    }

    pub(super) fn unwatch(&mut self) {
        let stop = self.stop.take();
        let _ = stop.map(|stop| stop.send(Unwatched));
    }

    pub(super) fn on<P: Platform + 'static>(
        world: SharedWorld,
        platform: P,
        limits: Limits,
    ) -> Self {
        let mut engine = Engine::new(platform);
        engine.set_limits(limits);
        Self::with_engine(world, engine)
    }

    #[expect(clippy::disallowed_methods, reason = "nobody waits for a started job")]
    fn with_engine<P: Platform + 'static>(world: SharedWorld, engine: Engine<P>) -> Self {
        // <llm-prose>
        // Without event sources, new events never wake the root's task.
        // </llm-prose>
        let parts = RootParts {
            root: ROOT.into(),
            rules: None,
            view: Arc::new(View::new(None, now())),
            engine,
            sources: EventSources::default(),
        };
        let (starts, started) = mpsc::unbounded_channel();
        let start_job = move |job: Job<P>| {
            let (finish, finished) = oneshot::channel();
            let (has_task, task) = oneshot::channel();
            let start = StartedJob { mode: job.work.mode(), finish, task };
            starts.send(start).expect("the test listens for jobs");
            let task = spawn_local(async move {
                let result = job.run();
                match finished.await {
                    Ok(Finish::Normally) => result,
                    Ok(Finish::WithPanic) => panic!("this test wants a crash"),
                    Err(_) => pending().await,
                }
            });
            let _ = has_task.send(task.abort_handle());
            task
        };
        let (actor, root, stop) = RootActor::new(parts, Handle::current(), start_job);
        spawn_local(async move { drop(actor.run().await) });
        Self { world, root, stop: Some(stop), started }
    }

    // <llm-prose>
    /// Finishes the initial crawl and one `Events` sync.
    ///
    /// That sync marks the root as in use, so tests that need a root not in use call
    /// `new`.
    // </llm-prose>
    pub(super) async fn synced(setup: &[Op]) -> Self {
        let mut test = Self::new(setup);
        test.finish_first_syncs().await;
        test
    }

    pub(super) async fn finish_first_syncs(&mut self) {
        self.next_job(EVENTS_ONLY).await.finish(Finish::Normally);
        self.sync(QuerySync::Events).await.expect("the root is there");
    }

    pub(super) fn apply(&self, op: Op) {
        self.world.borrow_mut().apply(&op);
    }

    pub(super) async fn next_job(&mut self, mode: Option<SyncMode>) -> StartedJob {
        let job = self.started.recv().await.expect("the actor is running");
        assert_eq!(job.mode, mode);
        job
    }

    pub(super) async fn run_job(&mut self, mode: Option<SyncMode>) {
        self.next_job(mode).await.finish(Finish::Normally);
        settle().await;
    }

    pub(super) async fn started_jobs(&mut self) -> Vec<StartedJob> {
        settle().await;
        iter::from_fn(|| self.started.try_recv().ok()).collect()
    }

    pub(super) async fn finish_jobs_during<F: Future>(
        &mut self,
        future: F,
    ) -> (F::Output, Vec<Option<SyncMode>>) {
        let mut future = pin!(future);
        let mut modes = Vec::new();
        loop {
            select! {
                output = &mut future => return (output, modes),
                Some(job) = self.started.recv() => {
                    modes.push(job.mode);
                    job.finish(Finish::Normally);
                }
            }
        }
    }

    pub(super) async fn sync(&mut self, mode: QuerySync) -> Result<Arc<View>, Error> {
        let root = self.root.clone();
        self.finish_jobs_during(root.sync(mode, None)).await.0
    }

    pub(super) fn ask_for_sync(
        &self,
        mode: QuerySync,
        timeout: Option<Duration>,
    ) -> JoinHandle<Result<Arc<View>, Error>> {
        let root = self.root.clone();
        spawn_local(async move { root.sync(mode, timeout).await })
    }

    pub(super) fn ask_to_wait(
        &self,
        wait: Wait,
        checks: Checks,
    ) -> JoinHandle<Result<WaitOutcome, Error>> {
        let root = self.root.clone();
        spawn_local(async move { root.wait(wait, checks).await })
    }

    pub(super) fn view(&self) -> Arc<View> {
        self.root.view().expect("the root hasn't crashed")
    }

    pub(super) fn missing(&self) -> Error {
        Error::RootUnavailable { root: ROOT.into(), error: Errno::from_unix(2) }
    }

    pub(super) fn not_watched(&self) -> Error {
        Error::WatchEnded { root: ROOT.into(), reason: EndReason::Unwatched }
    }

    pub(super) fn crashed(&self) -> Error {
        Error::WatchEnded { root: ROOT.into(), reason: EndReason::Crashed }
    }
}

// <llm-prose>
/// Lets other tasks run without advancing the paused clock, unlike sleeping.
// </llm-prose>
pub(super) async fn settle() {
    for _ in 0..50 {
        yield_now().await;
    }
}

pub(super) fn simulate<F: Future>(test: F) -> F::Output {
    let mut builder = Builder::new_current_thread();
    builder.enable_time().start_paused(true).max_blocking_threads(1);
    let runtime = builder.build();
    LocalSet::new().block_on(&runtime.expect("runtime created"), test)
}

pub(super) fn exists(view: &View, path: &str) -> bool {
    let path = RelPath::new(path.as_bytes()).expect("path is valid");
    view.file(&path).is_some_and(|file| file.exists())
}

pub(super) fn contents(view: &View) -> Vec<(RelPath, Latest, Stamp, Stamp)> {
    let mut files = view.files(&RelPath::root(), Which::Everything);
    let mut contents = Vec::new();
    while let Some((path, file)) = files.next() {
        contents.push((path.to_path(), file.state(), file.created(), file.changed()));
    }
    contents
}

pub(super) fn create(name: &str) -> Op {
    Op::Create(format!("root/{name}").as_str().into())
}

// <llm-prose>
/// A hard link outside the root leaves `linked` uncovered, giving background checks
/// something to look at.
// </llm-prose>
pub(super) fn hard_link() -> [Op; 2] {
    [create("linked"), Op::Link("root/linked".into(), "out/link".into())]
}

pub(super) fn doubtful_hard_link() -> [Op; 4] {
    let [file, link] = hard_link();
    [Op::AdvanceClock(HOUR), file, link, Op::TurnBackClock(HOUR)]
}

pub(super) fn remove_root() -> Op {
    Op::Rename("root".into(), "moved".into())
}

pub(super) fn wait_from(
    view: &View,
    settle: Duration,
    timeout: Option<Duration>,
) -> Wait {
    Wait { after: view.clock(), settle, timeout }
}

pub(super) async fn next_check(
    test: &mut TestRoot,
    within: Duration,
) -> Option<Duration> {
    let start = now();
    next_check_job(test, within).await?.finish(Finish::Normally);
    Some(now() - start)
}

pub(super) async fn next_check_job(
    test: &mut TestRoot,
    within: Duration,
) -> Option<StartedJob> {
    loop {
        let next = timeout(within, test.started.recv()).await;
        let job = next.ok()?.expect("the actor is running");
        if job.mode == CHECK {
            return Some(job);
        }
        job.finish(Finish::Normally);
    }
}

#[hegel::composite]
pub(super) fn millis(tc: &TestCase, max: u64) -> Duration {
    Duration::from_millis(tc.draw(gs::integers::<u64>().max_value(max)))
}

pub(super) fn scale() -> u64 {
    match env::var("WATCHGOOSE_TEST_SCALE") {
        Ok(scale) => scale.parse().expect("WATCHGOOSE_TEST_SCALE is a number"),
        Err(_) => 1,
    }
}
