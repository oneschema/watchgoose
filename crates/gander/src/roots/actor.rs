// SPDX-License-Identifier: MPL-2.0

use super::live::LiveRoots;
use crate::{
    actor::{Job, RootActor, RootParts, Unwatched},
    error::{EndReason, Error},
    events::EventSources,
    ignore::{AppliedIgnore, IgnoreChoice},
    mailbox::{Inbox, ask, mailbox},
    options::WatchOptions,
    root::RootHandle,
    runtime::{now, output_of},
    ticks::Ticks,
    view::View,
};
use iddqd::{IdOrdItem, id_upcast};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    runtime::Handle,
    select,
    sync::{Notify, mpsc::UnboundedSender, oneshot},
    task::{JoinSet, spawn_blocking},
};
use watchgoose_core::{
    directory_fds::DirectoryFds, engine::Engine, full_crawls::FullCrawls, path::RelPath,
};
use watchgoose_sys::{
    Backend, DirFileSystem, EventReach, LatePackets, NativePlatform, RequestMemory,
    ResolvedRoot, request_memory,
};

#[derive(Clone, Debug)]
pub(crate) struct RootsHandle {
    mailbox: UnboundedSender<Message>,
    runtime: Handle,
}

impl RootsHandle {
    pub(crate) fn spawn(
        reach: EventReach,
        directory_fds: DirectoryFds,
        runtime: Handle,
    ) -> Self {
        let (mailbox, inbox) = mailbox();
        let has_late = Arc::new(Notify::new());
        let notice = has_late.clone();
        let (memory, late) = request_memory(move || notice.notify_one());
        let actor = RootsActor {
            inbox,
            roots: LiveRoots::default(),
            opening: JoinSet::new(),
            reach,
            directory_fds,
            memory,
            late,
            has_late,
        };
        runtime.spawn(actor.run());
        Self { mailbox, runtime }
    }

    pub(crate) async fn watch(
        &self,
        path: &Path,
        options: WatchOptions,
    ) -> Result<RootHandle, Error> {
        let to_resolve = path.to_owned();
        let resolving =
            self.runtime.spawn_blocking(move || ResolvedRoot::new(&to_resolve));
        let resolved = output_of(resolving.await).ok_or(Error::GanderStopped)?;
        let root = resolved.map_err(|error| Error::cant_watch(path, &error))?;
        let request = |reply| Message::Watch(WatchRequest { root, options, reply });
        ask(&self.mailbox, request).await.ok_or(Error::GanderStopped)?
    }

    pub(crate) async fn unwatch(&self, root: RootHandle) -> Result<(), Error> {
        let unwatched = root.clone();
        let request = |reply| Message::Unwatch { root: unwatched, reply };
        let Some(was_watched) = ask(&self.mailbox, request).await else {
            return Err(root.why_it_ended().await);
        };
        // <llm-prose>
        // A sync can still be running even if somebody else already ended the watch, so
        // we wait until it finishes and everything closes.
        // </llm-prose>
        root.closed().await;
        if was_watched { Ok(()) } else { Err(root.why_it_ended().await) }
    }

    pub(crate) async fn paths(&self) -> Result<Vec<PathBuf>, Error> {
        let paths = ask(&self.mailbox, |reply| Message::Paths { reply }).await;
        paths.ok_or(Error::GanderStopped)
    }
}

enum Message {
    Watch(WatchRequest),
    Unwatch { root: RootHandle, reply: oneshot::Sender<bool> },
    Paths { reply: oneshot::Sender<Vec<PathBuf>> },
}

struct WatchRequest {
    root: ResolvedRoot,
    options: WatchOptions,
    reply: Asker,
}

// <llm-prose>
/// Callers share a watch only if they chose the same options.
// </llm-prose>
#[derive(Debug, PartialEq, Eq)]
struct Choice {
    ignore: IgnoreChoice,
    full_crawls: FullCrawls,
}

impl Choice {
    fn new(options: &WatchOptions) -> Self {
        let WatchOptions { ignore, full_crawls } = options;
        Self { ignore: IgnoreChoice::new(ignore), full_crawls: *full_crawls }
    }
}

type Asker = oneshot::Sender<Result<RootHandle, Error>>;

const LATE_PACKETS_INTERVAL: Duration = Duration::from_secs(1);

struct RootsActor {
    inbox: Inbox<Message>,
    roots: LiveRoots,
    opening: JoinSet<Opened>,
    reach: EventReach,
    directory_fds: DirectoryFds,
    // <llm-prose>
    /// On Windows, a request's memory can outlive its root (see "Request buffer lifetime"
    /// in `docs/design.md`).
    // </llm-prose>
    memory: RequestMemory,
    late: LatePackets,
    has_late: Arc<Notify>,
}

impl RootsActor {
    async fn run(mut self) {
        let mut late_ticks = Ticks::every(cfg!(windows).then_some(LATE_PACKETS_INTERVAL));
        // <llm-prose>
        // We run the timer only while late requests are pending, so a process whose roots
        // all stay open isn't woken up needlessly.
        // </llm-prose>
        let mut late_requests = 0;
        loop {
            select! {
                message = self.inbox.recv() => match message {
                    Some(message) => self.handle(message),
                    None => break,
                },
                () = self.has_late.notified() => late_requests = self.late.poll(),
                () = late_ticks.tick(), if late_requests > 0 => {
                    late_requests = self.late.poll();
                }
                Some(opened) = self.opening.join_next() => match output_of(opened) {
                    Some(opened) => self.finish_opening(opened),
                    None => return,
                },
            }
        }
        self.wait_for_late_packets(late_ticks).await;
    }

    // <llm-prose>
    /// On Windows, requests can finish after their roots end. Dropping `late` before then
    /// would leak their memory and count it as lost.
    // </llm-prose>
    async fn wait_for_late_packets(self, mut late_ticks: Ticks) {
        let Self { roots, opening, memory, mut late, .. } = self;
        // <llm-prose>
        // `late.is_done()` stays false while any root's watch or `RequestMemory` is still
        // alive.
        // </llm-prose>
        drop((roots, opening, memory));
        late_ticks
            .until(|| {
                late.poll();
                late.is_done()
            })
            .await;
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Watch(request) => self.watch(request),
            Message::Unwatch { root, reply } => {
                let _ = reply.send(self.unwatch(&root));
            }
            Message::Paths { reply } => {
                let open = self.roots.live().iter().filter(|root| match &root.state {
                    RootState::Opening { .. } => false,
                    RootState::Open(_) => true,
                });
                let _ = reply.send(open.map(|root| root.path.clone()).collect());
            }
        }
    }

    fn watch(&mut self, request: WatchRequest) {
        let path = request.root.as_path().to_owned();
        let choice = Choice::new(&request.options);
        let Some(mut watched) = self.roots.live().get_mut(path.as_path()) else {
            self.open(path, choice, request);
            return;
        };
        let is_same_choice = watched.choice == choice;
        match &mut watched.state {
            RootState::Opening { waiting, .. } => waiting.push(request),
            RootState::Open(open) => {
                let _ = request.reply.send(if is_same_choice {
                    Ok(open.handle.clone())
                } else {
                    Err(Error::WatchedWithOtherRules { root: path })
                });
            }
        }
    }

    fn open(&mut self, path: PathBuf, choice: Choice, request: WatchRequest) {
        let WatchRequest { root, options, reply } = request;
        let WatchOptions { ignore, full_crawls } = options;
        let state = RootState::Opening { first: reply, waiting: Vec::new() };
        self.roots.live().insert_overwrite(Root { path: path.clone(), choice, state });
        let reach = self.reach;
        let fds = self.directory_fds.clone();
        let memory = self.memory.clone();
        self.opening.spawn(async move {
            let dir = path.clone();
            let opening = spawn_blocking(move || {
                refuse_full_crawls(&dir, full_crawls)?;
                let backend = Backend::open(root, reach, fds, &memory)
                    .map_err(|error| Error::cant_watch(&dir, &error))?;
                let applied = AppliedIgnore::new(ignore, &dir);
                let AppliedIgnore { rules, hidden } =
                    applied.map_err(|error| error.cant_watch(&dir))?;
                Ok((backend, rules, Arc::new(View::new(hidden, now()))))
            });
            let result = match opening.await {
                Ok(Ok((backend, rules, view))) => {
                    event_sources(&backend).map(|sources| {
                        let root = backend.root.as_path().to_owned();
                        let mut engine = Engine::new(backend.platform);
                        engine.set_full_crawls(full_crawls);
                        OpenRoot::new(RootParts { root, rules, view, engine, sources })
                    })
                }
                Ok(Err(error)) => Err(error),
                Err(error) if error.is_panic() => Err(Error::WatchEnded {
                    root: path.clone(),
                    reason: EndReason::Crashed,
                }),
                Err(_) => Err(Error::GanderStopped),
            };
            Opened { path, result }
        });
    }

    fn finish_opening(&mut self, opened: Opened) {
        let Opened { path, result } = opened;
        let root = self.roots.live().remove(path.as_path());
        let root = root.expect("the root was being opened");
        let Root { path, choice, state } = root;
        let RootState::Opening { first, waiting } = state else {
            panic!("only a root that is open can be replaced or removed");
        };
        match result {
            Ok(open) => {
                let _ = first.send(Ok(open.handle.clone()));
                let state = RootState::Open(open);
                self.roots.live().insert_overwrite(Root { path, choice, state });
                for request in waiting {
                    self.watch(request);
                }
            }
            Err(error) => {
                let _ = first.send(Err(error.clone()));
                for request in waiting {
                    // <llm-prose>
                    // The ignore choice itself can cause opening to fail, for example if
                    // `.watchmanconfig` is invalid, so requests with a different choice
                    // try again.
                    // </llm-prose>
                    if Choice::new(&request.options) == choice {
                        let _ = request.reply.send(Err(error.clone()));
                    } else {
                        self.watch(request);
                    }
                }
            }
        }
    }

    fn unwatch(&mut self, root: &RootHandle) -> bool {
        let roots = self.roots.live();
        let is_watched =
            roots.get(root.path()).is_some_and(|watched| match &watched.state {
                RootState::Opening { .. } => false,
                RootState::Open(open) => open.handle.is_same_watch(root),
            });
        if is_watched
            && let Some(watched) = roots.remove(root.path())
            && let RootState::Open(open) = watched.state
        {
            let _ = open.stop.send(Unwatched);
        }
        is_watched
    }
}

pub(super) struct Root {
    path: PathBuf,
    choice: Choice,
    state: RootState,
}

impl Root {
    pub(super) fn is_live(&self) -> bool {
        match &self.state {
            RootState::Opening { .. } => true,
            RootState::Open(open) => open.handle.is_watching(),
        }
    }
}

impl IdOrdItem for Root {
    type Key<'a> = &'a Path;

    fn key(&self) -> &Path {
        &self.path
    }

    id_upcast!();
}

enum RootState {
    Opening { first: Asker, waiting: Vec<WatchRequest> },
    Open(OpenRoot),
}

struct OpenRoot {
    handle: RootHandle,
    // <llm-prose>
    /// Dropping this still ends the root's task, but without reporting `unwatch`.
    // </llm-prose>
    stop: oneshot::Sender<Unwatched>,
}

impl OpenRoot {
    fn new(parts: RootParts<NativePlatform>) -> Self {
        let runtime = Handle::current();
        let pool = runtime.clone();
        let start_job = move |job: Job<NativePlatform>| pool.spawn_blocking(|| job.run());
        let (actor, handle, stop) = RootActor::new(parts, runtime.clone(), start_job);
        runtime.spawn(async move {
            let ended = actor.run().await;
            let _ = spawn_blocking(move || drop(ended)).await;
        });
        Self { handle, stop }
    }
}

fn refuse_full_crawls(root: &Path, full_crawls: FullCrawls) -> Result<(), Error> {
    if !full_crawls.refuses(&RelPath::root()) {
        return Ok(());
    }
    let found =
        DirFileSystem::of(root).map_err(|error| Error::cant_watch(root, &error))?;
    if !found.needs_full_crawls() {
        return Ok(());
    }
    let path = RelPath::root();
    let reason = EndReason::NeedsFullCrawls { path, file_system: found.name };
    Err(Error::CantWatch {
        path: root.to_owned(),
        reason: reason.to_string(),
        error: None,
    })
}

fn event_sources(backend: &Backend) -> Result<EventSources, Error> {
    EventSources::register(backend.event_sources.clone())
        .map_err(|error| Error::cant_watch(backend.root.as_path(), &error))
}

struct Opened {
    path: PathBuf,
    result: Result<OpenRoot, Error>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ignore::{Ignore, IgnoreRules},
        local::{LocalGander, LocalRoot},
        project_config::PROJECT_CONFIG_FILE,
        query::Query,
        schedule::Checks,
        sync::{SyncMode, Wait, WaitOutcome},
    };
    use hegel::{TestCase, generators as gs};
    #[cfg(unix)]
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    use std::{
        collections::BTreeMap,
        fs, mem,
        sync::{Mutex, mpsc as std_mpsc},
    };
    use tempfile::{TempDir, tempdir};
    use tokio::{join, runtime::Builder, time::timeout};
    use watchgoose_core::store::{HiddenPaths, Visibility};

    const PATIENCE: Duration = Duration::from_secs(60);

    fn directory_with_file() -> TempDir {
        let dir = tempdir().expect("test directory created");
        fs::write(dir.path().join("file"), "").expect("file written");
        dir
    }

    fn roots() -> RootsHandle {
        // <llm-prose>
        // macOS defaults to 256 open file descriptors, and closes an event stream's
        // descriptors only some time after the stream is released, so tests that watch
        // repeatedly would run out.
        // </llm-prose>
        #[cfg(unix)]
        {
            const ENOUGH_FILES: u64 = 4_096;
            let limits = getrlimit(Resource::Nofile);
            if limits.current.is_some_and(|files| files < ENOUGH_FILES) {
                let raised = Rlimit { current: Some(ENOUGH_FILES), ..limits };
                setrlimit(Resource::Nofile, raised).expect("the limit can be raised");
            }
        }
        RootsHandle::spawn(EventReach::Tree, DirectoryFds::default(), Handle::current())
    }

    async fn watch(roots: &RootsHandle, path: &Path) -> RootHandle {
        let root = roots.watch(path, WatchOptions::default()).await;
        root.expect("root watched")
    }

    // <llm-prose>
    /// `View::new` calls this for the root while opening, so it panics only below the
    /// root.
    // </llm-prose>
    fn crashes_during_a_sync() -> WatchOptions {
        let hidden = HiddenPaths::new(|path| {
            assert!(path.is_root(), "this test wants a crash");
            Visibility::Reported
        });
        WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crashed_root_can_be_watched_again_at_once() {
        let dir = directory_with_file();
        let roots = roots();
        for _ in 0..50 {
            let root = roots.watch(dir.path(), crashes_during_a_sync()).await;
            let root = root.expect("root watched");
            let crashed = Error::WatchEnded {
                root: root.path().to_owned(),
                reason: EndReason::Crashed,
            };
            let ended = root.sync(SyncMode::Normal, None).await.err();
            assert_eq!(ended, Some(crashed.clone()));
            assert_eq!(roots.paths().await, Ok(Vec::new()));
            assert_eq!(roots.unwatch(root.clone()).await, Err(crashed));
            let again = watch(&roots, dir.path()).await;
            assert!(!root.is_same_watch(&again));
            again.sync(SyncMode::Normal, None).await.expect("the new watch answers");
            roots.unwatch(root).await.expect_err("this watch has crashed");
            roots.unwatch(again).await.expect("the new watch goes on");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_root_can_crash_while_only_its_callback_has_a_handle() {
        let dir = directory_with_file();
        let gander = LocalGander::new();
        let (handles_exist, handles_are_gone) = std_mpsc::channel::<()>();
        let (callback_exists, callback_is_gone) = oneshot::channel::<()>();
        let handles_are_gone = Mutex::new(handles_are_gone);
        let hidden = HiddenPaths::new({
            let captured = (gander.clone(), callback_exists);
            move |path| {
                let _captured = &captured;
                if !path.is_root() {
                    let gone = handles_are_gone.lock().expect("this is the only crash");
                    let _ = gone.recv();
                    panic!("this test wants a crash");
                }
                Visibility::Reported
            }
        });
        let options =
            WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
        let root = gander.watch_with(dir.path(), options).await.expect("root watched");
        let no_time = Some(Duration::ZERO);
        root.sync(SyncMode::Events, no_time).await.expect_err("the callback is waiting");
        drop((root, gander));
        drop(handles_exist);
        let gone = timeout(PATIENCE, callback_is_gone).await;
        gone.expect("the view is dropped").expect_err("nothing is sent");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crashed_root_gives_back_its_descriptors() {
        let dir = directory_with_file();
        fs::create_dir(dir.path().join("a")).expect("directory created");
        let fds = DirectoryFds::at_most(10);
        let roots = RootsHandle::spawn(EventReach::Tree, fds.clone(), Handle::current());
        let is_crash_due = Arc::new(Mutex::new(false));
        let hidden = HiddenPaths::new({
            let is_crash_due = is_crash_due.clone();
            move |_| {
                let is_due = *is_crash_due.lock().expect("this is the only crash");
                assert!(!is_due, "this test wants a crash");
                Visibility::Reported
            }
        });
        let options =
            WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
        let root = roots.watch(dir.path(), options).await.expect("root watched");
        root.sync(SyncMode::Normal, None).await.expect("the root is there");
        assert_eq!(fds.used(), 2);
        *is_crash_due.lock().expect("nothing has crashed yet") = true;
        fs::write(dir.path().join("new"), "").expect("file written");
        root.sync(SyncMode::Normal, None).await.expect_err("the callback panicked");
        assert_eq!(fds.used(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unwatching_ends_waits_that_are_in_progress() {
        let dir = directory_with_file();
        let roots = roots();
        let root = watch(&roots, dir.path()).await;
        let again = watch(&roots, dir.path()).await;
        assert!(root.is_same_watch(&again), "watching a root again changes nothing");

        let view = root.sync(SyncMode::Normal, None).await.expect("the root is there");
        let never = Wait { after: view.clock(), settle: Duration::MAX, timeout: None };
        let waiting = {
            let root = root.clone();
            tokio::spawn(async move { root.wait(never, Checks::WhenDue).await })
        };
        let no_time = Wait { timeout: Some(Duration::ZERO), ..never };
        let outcome = root.wait(no_time, Checks::WhenDue).await;
        assert_eq!(outcome, Ok(WaitOutcome::TimedOut));
        assert_eq!(roots.unwatch(root.clone()).await, Ok(()));

        let not_watched = Error::WatchEnded {
            root: root.path().to_owned(),
            reason: EndReason::Unwatched,
        };
        assert_eq!(waiting.await.expect("no panic"), Err(not_watched.clone()));
        for sync in [SyncMode::Events, SyncMode::None] {
            let answer = root.sync(sync, None).await;
            assert_eq!(answer.err(), Some(not_watched.clone()));
        }
        assert_eq!(roots.unwatch(root).await, Err(not_watched));
        assert_eq!(roots.paths().await, Ok(Vec::new()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_old_handle_leaves_a_newer_watch_alone() {
        let dir = directory_with_file();
        let roots = roots();
        let old = watch(&roots, dir.path()).await;
        roots.unwatch(old.clone()).await.expect("the root is watched");
        let new = watch(&roots, dir.path()).await;
        roots.unwatch(old).await.expect_err("this watch has ended");
        assert_eq!(roots.paths().await, Ok(vec![new.path().to_owned()]));
        new.sync(SyncMode::Normal, None).await.expect("the new watch goes on");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn callers_that_watch_a_directory_together_share_one_watch() {
        let dir = directory_with_file();
        let roots = roots();
        for _ in 0..50 {
            drop(timeout(Duration::ZERO, watch(&roots, dir.path())).await);
            let (a, b) = join!(watch(&roots, dir.path()), watch(&roots, dir.path()));
            assert!(a.is_same_watch(&b));
            assert_eq!(roots.paths().await, Ok(vec![a.path().to_owned()]));
            roots.unwatch(a).await.expect("the root is watched");
            roots.unwatch(b).await.expect_err("both handles are for one watch");
        }
    }

    async fn watch_with_callback() -> (TempDir, LocalRoot, oneshot::Receiver<()>) {
        let dir = directory_with_file();
        let (callback_exists, callback_is_gone) = oneshot::channel::<()>();
        let hidden = HiddenPaths::new(move |_| {
            let _captured = &callback_exists;
            Visibility::Reported
        });
        let options =
            WatchOptions { ignore: Ignore::Function(hidden), ..WatchOptions::default() };
        let root = LocalGander::new().watch_with(dir.path(), options).await;
        (dir, root.expect("root watched"), callback_is_gone)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_watch_ends_once_nobody_has_a_handle() {
        let (_dir, root, callback_is_gone) = watch_with_callback().await;
        root.sync(SyncMode::Normal, None).await.expect("a handle keeps the watch going");
        drop(root);
        let gone = timeout(PATIENCE, callback_is_gone).await;
        gone.expect("the watch has ended").expect_err("nothing is sent");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_watch_ends_once_its_last_subscription_is_gone() {
        let (_dir, root, callback_is_gone) = watch_with_callback().await;
        let clock = root.clock().await.expect("the root is there");
        let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
        drop(root);
        let first = subscription.next().await;
        assert!(first.expect("a subscription keeps the watch going").clock > clock);
        drop(subscription);
        let gone = timeout(PATIENCE, callback_is_gone).await;
        gone.expect("the watch has ended").expect_err("nothing is sent");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_start_only_fails_the_same_choice() {
        let dir = directory_with_file();
        fs::write(dir.path().join(PROJECT_CONFIG_FILE), "no").expect("file written");
        let roots = roots();
        let rules = || Ignore::Rules(IgnoreRules(Vec::new()));
        let mut answers = Vec::new();
        for ignore in [Ignore::Project, Ignore::Nothing, Ignore::Project, rules()] {
            let root = ResolvedRoot::new(dir.path()).expect("the directory is there");
            let (reply, answer) = oneshot::channel();
            let options = WatchOptions { ignore, ..WatchOptions::default() };
            let message = Message::Watch(WatchRequest { root, options, reply });
            assert!(roots.mailbox.send(message).is_ok(), "the task is running");
            answers.push(answer);
        }
        let mut handles = Vec::new();
        for (answer, can_start) in answers.into_iter().zip([false, true, false, true]) {
            match (answer.await.expect("there is an answer"), can_start) {
                (Ok(handle), true) => handles.push(handle),
                (Err(Error::CantWatch { .. }), false) => {}
                (answer, _) => panic!("{answer:?}"),
            }
        }
        assert!(handles[0].is_same_watch(&handles[1]));
    }

    // --- Random orders ---

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct WatchNumber(usize);

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    struct DirIndex(usize);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ByProject(bool);

    enum Asked {
        Watch {
            expected: Option<WatchNumber>,
            answer: oneshot::Receiver<Result<RootHandle, Error>>,
        },
        Unwatch {
            was_watched: bool,
            answer: oneshot::Receiver<bool>,
        },
    }

    struct Orders {
        roots: RootsHandle,
        dirs: [TempDir; 2],
        next: WatchNumber,
        watched: BTreeMap<DirIndex, (WatchNumber, ByProject)>,
        asked: Vec<Asked>,
        handles: BTreeMap<WatchNumber, (DirIndex, RootHandle)>,
    }

    impl Orders {
        fn new() -> Self {
            Self {
                roots: roots(),
                dirs: [(); 2].map(|()| directory_with_file()),
                next: WatchNumber(0),
                watched: BTreeMap::new(),
                asked: Vec::new(),
                handles: BTreeMap::new(),
            }
        }

        async fn step(&mut self, tc: &TestCase) {
            let asked = match tc.draw(gs::integers::<u8>().max_value(9)) {
                0..=4 => {
                    let dir = DirIndex(tc.draw(gs::integers().max_value(1)));
                    self.watch(dir, ByProject(tc.draw(gs::booleans())))
                }
                5..=7 if !self.handles.is_empty() => {
                    let numbers: Vec<_> = self.handles.keys().copied().collect();
                    self.unwatch(tc.draw(gs::sampled_from(numbers)))
                }
                _ => return self.check_answers().await,
            };
            if tc.draw(gs::integers::<u8>().max_value(3)) > 0 {
                self.asked.push(asked);
            }
        }

        fn send(&self, message: Message) {
            let sent = self.roots.mailbox.send(message);
            assert!(sent.is_ok(), "the roots' task is running");
        }

        fn watch(&mut self, dir: DirIndex, by_project: ByProject) -> Asked {
            let root = ResolvedRoot::new(self.dirs[dir.0].path());
            let root = root.expect("the directory is there");
            let (reply, answer) = oneshot::channel();
            let ignore = if by_project.0 { Ignore::Project } else { Ignore::Nothing };
            let options = WatchOptions { ignore, ..WatchOptions::default() };
            self.send(Message::Watch(WatchRequest { root, options, reply }));
            let next = &mut self.next;
            let (number, choice) = *self.watched.entry(dir).or_insert_with(|| {
                let number = *next;
                next.0 += 1;
                (number, by_project)
            });
            let expected = (choice == by_project).then_some(number);
            Asked::Watch { expected, answer }
        }

        fn unwatch(&mut self, number: WatchNumber) -> Asked {
            let (dir, root) = self.handles[&number].clone();
            let (reply, answer) = oneshot::channel();
            self.send(Message::Unwatch { root, reply });
            let was_watched =
                self.watched.get(&dir).is_some_and(|(watch, _)| *watch == number);
            if was_watched {
                self.watched.remove(&dir);
            }
            Asked::Unwatch { was_watched, answer }
        }

        async fn check_answers(&mut self) {
            for asked in mem::take(&mut self.asked) {
                match asked {
                    Asked::Watch { expected, answer } => {
                        let answer = answer.await.expect("there is an answer");
                        match (expected, answer) {
                            (Some(number), Ok(root)) => self.check_handle(number, root),
                            (None, Err(Error::WatchedWithOtherRules { .. })) => {}
                            (expected, answer) => panic!("{expected:?}: {answer:?}"),
                        }
                    }
                    Asked::Unwatch { was_watched, answer } => {
                        assert_eq!(answer.await, Ok(was_watched));
                    }
                }
            }
        }

        fn check_handle(&mut self, number: WatchNumber, root: RootHandle) {
            for (other, (_, handle)) in &self.handles {
                assert_eq!(handle.is_same_watch(&root), *other == number);
            }
            let is_at = |dir: &TempDir| {
                dir.path().canonicalize().expect("the directory is there") == root.path()
            };
            let dir = self.dirs.iter().position(is_at).expect("we asked for this root");
            self.handles.insert(number, (DirIndex(dir), root));
        }

        async fn check_the_end(mut self) {
            self.check_answers().await;
            for (number, (dir, root)) in mem::take(&mut self.handles) {
                if self.watched.get(&dir).is_some_and(|(watch, _)| *watch == number) {
                    root.sync(SyncMode::Normal, None).await.expect("the watch goes on");
                } else {
                    // <llm-prose>
                    // `RootsActor` replies to `Unwatch` before the root's task stops, and
                    // a sync can still succeed until then.
                    // </llm-prose>
                    root.closed().await;
                    let not_watched = Error::WatchEnded {
                        root: root.path().to_owned(),
                        reason: EndReason::Unwatched,
                    };
                    assert_eq!(
                        root.sync(SyncMode::Normal, None).await.err(),
                        Some(not_watched)
                    );
                }
            }
        }
    }

    #[hegel::test(test_cases = 200)]
    fn every_caller_gets_the_watch_that_was_current(tc: TestCase) {
        let mut builder = Builder::new_multi_thread();
        let runtime = builder.worker_threads(2).enable_all().build();
        runtime.expect("the runtime can start").block_on(async {
            let mut orders = Orders::new();
            for _ in 0..tc.draw(gs::integers::<u8>().max_value(20)) {
                orders.step(&tc).await;
            }
            let end = timeout(PATIENCE, orders.check_the_end()).await;
            end.expect("everybody gets an answer");
        });
    }
}
