// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Looks run on Tokio's blocking pool because a system call can block indefinitely, for
//! example on a network file system.
// </llm-prose>

use crate::{
    error::{EndReason, Error},
    events::EventSources,
    mailbox::{Inbox, ask, mailbox},
    runtime::{catch_panic, now, output_of, sleep_until_time},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    select,
    sync::{mpsc, oneshot, watch},
    task::{JoinError, JoinSet},
};
use watchgoose_core::file_watch::{
    Answer, FileClock, FileKey, FilePath, FileSys, FileWatchId, FileWatches, Look,
    Observation, Registered, StartedLook, Turn, Wanted,
};
use watchgoose_sys::{
    EventSource, OpenError,
    file_watch::{FileCalls, NativeQueue},
};

const MESSAGES_PER_TURN: usize = 16;
// <llm-prose>
/// A stalled look keeps a blocking-pool thread that syncs also need.
// </llm-prose>
const MOST_LOOKS: usize = 128;
const REGISTER_RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug)]
pub(crate) struct FilesHandle {
    mailbox: mpsc::UnboundedSender<Message>,
    runtime: Handle,
}

impl FilesHandle {
    pub(crate) fn spawn() -> Self {
        let (mailbox, inbox) = mailbox();
        let runtime = Handle::current();
        runtime.spawn(watch_files(inbox));
        Self { mailbox, runtime }
    }

    // <llm-prose>
    /// `path` must be absolute.
    // </llm-prose>
    pub(crate) async fn watch(
        &self,
        path: PathBuf,
        id: FileWatchId,
    ) -> Result<FileHandle, Error> {
        let request = |reply| Message::Watch { path: path.clone(), id, reply };
        match ask(&self.mailbox, request).await {
            Some(lease) => {
                let lease = Arc::new(lease?);
                Ok(FileHandle { task: self.clone(), path: path.into(), lease })
            }
            None if self.mailbox.is_closed() => Err(Error::GanderStopped),
            None => Err(Error::WatchEnded { root: path, reason: EndReason::Crashed }),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FileHandle {
    task: FilesHandle,
    path: Arc<Path>,
    lease: Arc<Lease>,
}

impl FileHandle {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn runtime(&self) -> &Handle {
        &self.task.runtime
    }

    pub(crate) async fn query(
        &self,
        since: Option<FileClock>,
    ) -> Result<Observation, Error> {
        self.ask(|lease, reply| Message::Query { lease, since, reply }).await
    }

    pub(crate) async fn next(
        &self,
        after: FileClock,
        settle: Duration,
    ) -> Result<Observation, Error> {
        self.ask(|lease, reply| Message::Wait { lease, after, settle, reply }).await
    }

    async fn ask<F>(&self, message: F) -> Result<Observation, Error>
    where
        F: FnOnce(Arc<Lease>, Caller) -> Message,
    {
        let request = |reply| message(self.lease.clone(), reply);
        match ask(&self.task.mailbox, request).await {
            Some(answer) => Ok(answer),
            None => Err(self.why_it_ended().await),
        }
    }

    pub(crate) async fn unless_ended<T, F>(&self, call: F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        select! {
            biased;
            error = self.why_it_ended() => Err(error),
            result = call => result,
        }
    }

    // <llm-prose>
    /// A caller can see its request dropped before the task publishes a crash, so we wait
    /// for `has_crashed` instead of checking it immediately.
    // </llm-prose>
    async fn why_it_ended(&self) -> Error {
        let mut has_crashed = self.lease.has_crashed.clone();
        match has_crashed.wait_for(|has_crashed| *has_crashed).await {
            Ok(_) => Error::WatchEnded {
                root: self.path.to_path_buf(),
                reason: EndReason::Crashed,
            },
            Err(_) => Error::GanderStopped,
        }
    }
}

// <llm-prose>
/// Because `Watch` replies with a `Lease`, dropping the reply channel still ends the
/// watch if the caller is gone before receiving it.
// </llm-prose>
#[derive(Debug)]
struct Lease {
    key: FileKey,
    ended: mpsc::UnboundedSender<FileKey>,
    has_crashed: watch::Receiver<bool>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.ended.send(self.key);
    }
}

type Caller = oneshot::Sender<Observation>;

// <llm-prose>
/// Each file request carries a `Lease` because the caller can drop its own before the
/// task receives the message.
// </llm-prose>
enum Message {
    Watch {
        path: PathBuf,
        id: FileWatchId,
        reply: oneshot::Sender<Result<Lease, Error>>,
    },
    Query {
        lease: Arc<Lease>,
        since: Option<FileClock>,
        reply: Caller,
    },
    Wait {
        lease: Arc<Lease>,
        after: FileClock,
        settle: Duration,
        reply: Caller,
    },
    #[cfg(all(test, target_os = "linux"))]
    Crash,
}

struct Registration {
    key: FileKey,
    wanted: Wanted<<FileCalls as FileSys>::Object>,
    is_watched: oneshot::Sender<bool>,
}

async fn watch_files(mut inbox: Inbox<Message>) {
    loop {
        let (crash, has_crashed) = watch::channel(false);
        match catch_panic(FilesActor::new(has_crashed).run(&mut inbox)).await {
            Ok(()) => return,
            Err(_) => crash.send_replace(true),
        };
    }
}

struct FilesActor {
    ends: mpsc::UnboundedReceiver<FileKey>,
    ended: mpsc::UnboundedSender<FileKey>,
    registrations: Inbox<Registration>,
    register: mpsc::UnboundedSender<Registration>,
    looks: JoinSet<(FileKey, Look)>,
    // <llm-prose>
    /// We leave this `None` until a file is watched, because a process may have only a
    /// few kernel queues.
    // </llm-prose>
    watches: Option<FileWatches<NativeQueue, Caller>>,
    source: Option<EventSource>,
    has_crashed: watch::Receiver<bool>,
}

impl FilesActor {
    #[expect(clippy::disallowed_methods, reason = "nobody waits for `ended`")]
    fn new(has_crashed: watch::Receiver<bool>) -> Self {
        let (ended, ends) = mpsc::unbounded_channel();
        let (register, registrations) = mailbox();
        Self {
            ends,
            ended,
            registrations,
            register,
            looks: JoinSet::new(),
            watches: None,
            source: None,
            has_crashed,
        }
    }

    async fn run(mut self, inbox: &mut Inbox<Message>) {
        while self.run_once(inbox).await.is_some() {}
    }

    async fn run_once(&mut self, inbox: &mut Inbox<Message>) -> Option<()> {
        let (wakeup, listens) = self.turn();
        // <llm-prose>
        // Tokio wakes up for every event while the queue is registered, even if no task
        // is waiting on it, so we register it only when `listens` is true.
        // </llm-prose>
        let source = self.source.iter().filter(|_| listens).cloned();
        let registered = EventSources::register(source.collect());
        // <llm-prose>
        // Registration can fail transiently, for example with `ENOMEM`, so we keep
        // watches alive and retry after `REGISTER_RETRY`.
        // </llm-prose>
        let retry_at = registered.is_err().then(|| now() + REGISTER_RETRY);
        let sources = registered.unwrap_or_default();
        loop {
            select! {
                biased;
                Some(registration) = self.registrations.recv() => {
                    if self.register(registration) {
                        break;
                    }
                }
                Some(look) = self.looks.join_next() => {
                    self.finish_look(look);
                    // <llm-prose>
                    // Each turn walks all watched files, so we drain every finished look
                    // first.
                    // </llm-prose>
                    while let Some(look) = self.looks.try_join_next() {
                        self.finish_look(look);
                    }
                    break;
                }
                Some(key) = self.ends.recv() => {
                    if let Some(watches) = &mut self.watches {
                        watches.unwatch(key);
                    }
                }
                message = inbox.recv() => {
                    self.receive(message?);
                    for _ in 1..MESSAGES_PER_TURN {
                        let Some(message) = inbox.try_recv() else { break };
                        self.receive(message);
                    }
                    break;
                }
                arrived = sources.arrived(), if listens => {
                    arrived.ok()?;
                    break;
                }
                () = sleep_until_time(wakeup) => break,
                () = sleep_until_time(retry_at) => break,
            }
        }
        Some(())
    }

    fn receive(&mut self, message: Message) {
        match message {
            Message::Watch { path, id, reply } => {
                let _ = reply.send(self.watch(&path, id));
            }
            Message::Query { lease, since, reply } => {
                if self.has_made(&lease) {
                    self.watches().query(lease.key, since, reply);
                }
            }
            Message::Wait { lease, after, settle, reply } => {
                if self.has_made(&lease) {
                    self.watches().wait(lease.key, after, settle, reply, now());
                }
            }
            #[cfg(all(test, target_os = "linux"))]
            Message::Crash => {
                self.looks.spawn_blocking(|| panic!("this test wants a crash"));
            }
        }
    }

    // <llm-prose>
    /// Stale leases from before a crash point to an earlier actor's `ended` channel.
    // </llm-prose>
    fn has_made(&self, lease: &Lease) -> bool {
        lease.ended.same_channel(&self.ended)
    }

    fn watch(&mut self, path: &Path, id: FileWatchId) -> Result<Lease, Error> {
        let watches = match self.watches.take() {
            Some(watches) => watches,
            None => {
                let queue = NativeQueue::new().map_err(|source| {
                    Error::cant_watch(path, &OpenError::Events { source })
                })?;
                self.source = queue.event_source();
                FileWatches::new(queue)
            }
        };
        let path = FilePath::new(path.as_os_str().as_encoded_bytes());
        let key = self.watches.insert(watches).watch(path, id);
        Ok(Lease {
            key,
            ended: self.ended.clone(),
            has_crashed: self.has_crashed.clone(),
        })
    }

    fn turn(&mut self) -> (Option<Instant>, bool) {
        let Some(watches) = &mut self.watches else { return (None, false) };
        let room = MOST_LOOKS.saturating_sub(self.looks.len());
        let Turn { looks, wakeup, listens } =
            watches.turn(now(), room, |caller| !caller.is_closed());
        for StartedLook { key, plan } in looks {
            let register = self.register.clone();
            self.looks.spawn_blocking(move || {
                let look = plan.look(&mut FileCalls, |wanted| {
                    let (is_watched, answer) = oneshot::channel();
                    let registration = Registration { key, wanted, is_watched };
                    register.send(registration).is_ok()
                        && answer.blocking_recv().unwrap_or(false)
                });
                (key, look)
            });
        }
        (wakeup, listens)
    }

    fn watches(&mut self) -> &mut FileWatches<NativeQueue, Caller> {
        self.watches.as_mut().expect("a file has been watched")
    }

    fn register(&mut self, registration: Registration) -> bool {
        let Registration { key, wanted, is_watched: reply } = registration;
        let Registered { is_watched, turn_is_due } =
            self.watches().register(key, wanted, now());
        let _ = reply.send(is_watched);
        turn_is_due
    }

    fn finish_look(&mut self, look: Result<(FileKey, Look), JoinError>) {
        let Some((key, look)) = output_of(look) else { return };
        let answers = self.watches().finish_look(key, look, now());
        for Answer { caller, observation } in answers {
            let _ = caller.send(observation);
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::{fs, io};
    use tempfile::tempdir;
    use tokio::time::{pause, resume, timeout};
    use watchgoose_core::file_watch::FileChange;

    const PATIENCE: Duration = Duration::from_secs(60);

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn files_can_be_watched_again_after_a_look_that_panics() {
        let files = FilesHandle::spawn();
        let dir = tempdir().expect("directory created");
        let path = dir.path().join("file");
        let file = files.watch(path.clone(), FileWatchId(1)).await;
        let file = file.expect("file watched");
        let seen = file.query(None).await.expect("query answered");
        let waiting = {
            let file = file.clone();
            tokio::spawn(async move { file.next(seen.clock, Duration::ZERO).await })
        };
        assert!(files.mailbox.send(Message::Crash).is_ok(), "the task is running");
        let crashed =
            Error::WatchEnded { root: path.clone(), reason: EndReason::Crashed };
        let ended = timeout(PATIENCE, waiting).await.expect("the wait ends");
        assert_eq!(ended.expect("no panic"), Err(crashed.clone()));
        assert_eq!(file.query(None).await, Err(crashed.clone()));
        let again = files.watch(path, FileWatchId(2)).await.expect("file watched");
        again.query(None).await.expect("the new watch works");
        assert_eq!(file.query(None).await, Err(crashed), "the old one has ended");
    }

    #[tokio::test]
    async fn a_queue_that_cant_be_registered_ends_no_watch() {
        let queue = NativeQueue::new().expect("the queue can be opened");
        let source = queue.event_source().expect("inotify has a descriptor");
        let registered = EventSources::register(vec![source.clone()]);
        let registered = registered.expect("the queue is registered once");
        let again = EventSources::register(vec![source.clone()]);
        let again = again.expect_err("epoll has the descriptor already");
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);

        let (mailbox, mut inbox) = mailbox();
        let files = FilesHandle { mailbox, runtime: Handle::current() };
        let (_crash, has_crashed) = watch::channel(false);
        let mut actor = FilesActor::new(has_crashed);
        actor.watches = Some(FileWatches::new(queue));
        actor.source = Some(source);
        let task = tokio::spawn(async move { actor.run(&mut inbox).await });

        let dir = tempdir().expect("directory created");
        let path = dir.path().join("file");
        fs::write(&path, "one").expect("file written");
        let file = files.watch(path.clone(), FileWatchId(1)).await;
        let file = file.expect("file watched");
        let seen = file.query(None).await.expect("query answered");

        pause();
        let start = now();
        fs::write(&path, "three").expect("file written");
        let next = timeout(PATIENCE, file.next(seen.clock, Duration::ZERO)).await;
        let next = next.expect("the change is reported").expect("the watch goes on");
        assert_eq!(next.change, FileChange::Changed);
        assert!(now() < start + REGISTER_RETRY, "it is reported at once");
        resume();

        drop(registered);
        fs::write(&path, "seventh").expect("file written");
        let next = timeout(PATIENCE, file.next(next.clock, Duration::ZERO)).await;
        let next = next.expect("the change is reported").expect("the watch goes on");
        assert_eq!(next.change, FileChange::Changed);

        drop((file, files));
        timeout(PATIENCE, task).await.expect("the task ends").expect("it ends normally");
    }

    fn ask_about(
        actor: &mut FilesActor,
        path: &Path,
    ) -> (Arc<Lease>, oneshot::Receiver<Observation>) {
        let lease = Arc::new(actor.watch(path, FileWatchId(1)).expect("file watched"));
        let (reply, answer) = oneshot::channel();
        actor.receive(Message::Query { lease: lease.clone(), since: None, reply });
        (lease, answer)
    }

    // <llm-prose>
    // In the next two tests, each look blocks because nothing answers its registration
    // request.
    // </llm-prose>
    #[tokio::test]
    async fn few_looks_hang_at_once() {
        let dir = tempdir().expect("directory created");
        let (_mailbox, mut inbox) = mailbox();
        let (_crash, has_crashed) = watch::channel(false);
        let mut actor = FilesActor::new(has_crashed);
        let queries: Vec<_> = (0..1_000)
            .map(|index| ask_about(&mut actor, &dir.path().join(index.to_string())))
            .collect();
        for _ in 0..2 {
            actor.turn();
            assert_eq!(actor.looks.len(), MOST_LOOKS);
        }
        let answers = async {
            for (_lease, answer) in queries {
                answer.await.expect("every query gets its turn");
            }
        };
        select! {
            () = actor.run(&mut inbox) => panic!("the mailbox is open"),
            answered = timeout(PATIENCE, answers) => answered.expect("the looks end"),
        }
    }

    #[tokio::test]
    async fn one_path_has_one_hanging_look() {
        let dir = tempdir().expect("directory created");
        let path = dir.path().join("settings");
        let (_crash, has_crashed) = watch::channel(false);
        let mut actor = FilesActor::new(has_crashed);
        for _ in 0..200 {
            let query = ask_about(&mut actor, &path);
            actor.turn();
            drop(query);
            let key = actor.ends.try_recv().expect("the lease has ended");
            actor.watches().unwatch(key);
            assert_eq!(actor.looks.len(), 1);
        }
    }
}
