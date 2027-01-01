// SPDX-License-Identifier: MPL-2.0

use super::{
    exchange::{Daemon, Failure, decode_answer, read_answer},
    stream::Stream,
};
use crate::{
    clock::WatchId,
    error::{EndReason, Error},
    mailbox::{Inbox, ask, mailbox},
    runtime::catch_panic,
    wire::Wire,
};
use iddqd::{IdOrdItem, IdOrdMap, id_upcast};
use std::{
    fmt,
    future::pending,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    select,
    sync::{mpsc::UnboundedSender, oneshot, watch},
    task::{AbortHandle, Id, JoinSet},
    time::{sleep, timeout},
};
use watchgoose_types::{error::RequestError, version::ProtocolVersion};

const PATIENCE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
pub(super) struct LeasesHandle(UnboundedSender<Message>);

impl LeasesHandle {
    pub(super) fn spawn(daemon: Arc<Daemon>) -> Self {
        let (mailbox, inbox) = mailbox();
        let leases =
            Leases { daemon, inbox, held: IdOrdMap::new(), open: JoinSet::new() };
        tokio::spawn(leases.run());
        Self(mailbox)
    }

    // <llm-prose>
    /// `stream` must be registered on the same runtime that `spawn` ran on.
    // </llm-prose>
    pub(super) async fn add(
        &self,
        path: PathBuf,
        watch: WatchId,
        stream: Stream,
    ) -> Result<WatchEnd, Error> {
        let request = |reply| Message::Add { path, watch, stream, reply };
        ask(&self.0, request).await.ok_or(Error::GanderStopped)
    }

    pub(super) async fn paths(&self) -> Result<Vec<PathBuf>, Error> {
        let paths = ask(&self.0, |reply| Message::Paths { reply }).await;
        paths.ok_or(Error::GanderStopped)
    }
}

#[derive(Clone, Debug)]
pub(super) struct WatchEnd(watch::Receiver<Option<Ended>>);

impl WatchEnd {
    // <llm-prose>
    /// Once the watch's end can be observed, no call may succeed or time out, even with
    /// an earlier answer. Because of that, this must wrap everything a call does,
    /// including its timeout.
    // </llm-prose>
    pub(super) async fn unless_ended<T, F>(
        &self,
        root: &Path,
        call: F,
    ) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        if let Some(ended) = self.error_if_ended(root) {
            return Err(ended);
        }
        let answer = select! {
            biased;
            error = self.end_of_watch(root) => Err(error),
            answer = call => answer,
        };
        match (self.error_if_ended(root), answer) {
            (None, answer) => answer,
            // <llm-prose>
            // The request's error can be more specific, such as the daemon exiting.
            // </llm-prose>
            (Some(Error::DaemonGone { .. }), Err(gone @ Error::DaemonGone { .. })) => {
                Err(gone)
            }
            (Some(ended), _) => Err(ended),
        }
    }

    // <llm-prose>
    /// Callers must run this inside `unless_ended`.
    // </llm-prose>
    pub(super) async fn answer<T, F>(
        &self,
        path: &Path,
        timeout: Option<Duration>,
        asked: F,
    ) -> Result<T, Error>
    where
        F: Future<Output = Result<(T, Stream), Failure>>,
    {
        match asked.await {
            Ok((answer, _stream)) => Ok(answer),
            Err(Failure::Refused(RequestError::NotWatched)) => {
                Err(self.why_it_ended(path).await)
            }
            Err(failure) => Err(failure.about(path, timeout)),
        }
    }

    // <llm-prose>
    /// When the daemon is gone, we wait `PATIENCE` because the request's own connection
    /// normally fails too and can give a more specific reason. A replacement daemon may
    /// have accepted that connection without answering yet, so we don't wait forever.
    // </llm-prose>
    async fn end_of_watch(&self, root: &Path) -> Error {
        let mut end = self.0.clone();
        let Ok(ended) = end.wait_for(Option::is_some).await.map(|ended| ended.clone())
        else {
            return Error::GanderStopped;
        };
        let ended = ended.expect("we have waited for it");
        match &ended {
            Ended::Watch(_) => {}
            Ended::Daemon { .. } => sleep(PATIENCE).await,
        }
        ended.error(root)
    }

    async fn why_it_ended(&self, root: &Path) -> Error {
        let mut end = self.0.clone();
        let ended = match timeout(PATIENCE, end.wait_for(Option::is_some)).await {
            Ok(Ok(ended)) => ended.clone().expect("we have waited for it"),
            Ok(Err(_)) => return Error::GanderStopped,
            Err(_) => {
                let reason = "it doesn't say why".to_owned();
                Ended::Watch(EndReason::ByDaemon { reason })
            }
        };
        ended.error(root)
    }

    fn error_if_ended(&self, root: &Path) -> Option<Error> {
        // <llm-prose>
        // If the channel closes without a reason, `connect_watchgoose`'s runtime has shut
        // down.
        // </llm-prose>
        let has_ended = self.0.has_changed().is_err();
        let error = self.0.borrow().as_ref().map(|ended| ended.clone().error(root));
        error.or_else(|| has_ended.then_some(Error::GanderStopped))
    }
}

#[derive(Clone, Debug)]
enum Ended {
    Watch(EndReason),
    Daemon { socket: PathBuf, reason: String },
}

impl Ended {
    fn error(self, path: &Path) -> Error {
        match self {
            Self::Watch(reason) => Error::WatchEnded { root: path.to_owned(), reason },
            Self::Daemon { socket, reason } => Error::DaemonGone { socket, reason },
        }
    }
}

#[derive(Debug)]
enum Message {
    Add {
        path: PathBuf,
        watch: WatchId,
        stream: Stream,
        reply: oneshot::Sender<WatchEnd>,
    },
    Paths {
        reply: oneshot::Sender<Vec<PathBuf>>,
    },
}

#[derive(Debug)]
struct Lease {
    path: PathBuf,
    watch: WatchId,
    end: watch::Sender<Option<Ended>>,
    connection: AbortHandle,
}

impl IdOrdItem for Lease {
    type Key<'a> = (&'a Path, WatchId);

    fn key(&self) -> (&Path, WatchId) {
        (&self.path, self.watch)
    }

    id_upcast!();
}

#[derive(Debug)]
struct ClosedLease {
    path: PathBuf,
    watch: WatchId,
    ended: Ended,
}

struct Leases {
    daemon: Arc<Daemon>,
    inbox: Inbox<Message>,
    held: IdOrdMap<Lease>,
    open: JoinSet<ClosedLease>,
}

impl Leases {
    async fn run(mut self) {
        loop {
            select! {
                message = self.inbox.recv() => match message {
                    Some(message) => self.handle(message),
                    None => return,
                },
                Some(ended) = self.open.join_next_with_id() => {
                    // <llm-prose>
                    // `or_crash` catches panics, so an error here means `add` aborted the
                    // task.
                    // </llm-prose>
                    if let Ok((connection, closed)) = ended {
                        self.end(connection, closed);
                    }
                }
            }
        }
    }

    fn handle(&mut self, message: Message) {
        match message {
            Message::Add { path, watch, stream, reply } => {
                let end = self.add(path, watch, stream);
                let _ = reply.send(end);
            }
            Message::Paths { reply } => {
                // <llm-prose>
                // A directory can have leases for an ended watch and its replacement at
                // the same time.
                // </llm-prose>
                let mut paths: Vec<_> =
                    self.held.iter().map(|lease| lease.path.clone()).collect();
                paths.dedup();
                let _ = reply.send(paths);
            }
        }
    }

    // <llm-prose>
    /// We keep the new connection because an earlier one for the same watch may be about
    /// to end.
    // </llm-prose>
    fn add(&mut self, path: PathBuf, watch: WatchId, stream: Stream) -> WatchEnd {
        let connection = self.open.spawn({
            let daemon = self.daemon.clone();
            let path = path.clone();
            async move {
                let ended = or_crash(read_end(&daemon, stream)).await;
                ClosedLease { path, watch, ended }
            }
        });
        let end = match self.held.remove((path.as_path(), watch)) {
            Some(earlier) => {
                earlier.connection.abort();
                earlier.end
            }
            None => watch::Sender::new(None),
        };
        let watch_end = WatchEnd(end.subscribe());
        self.held.insert_overwrite(Lease { path, watch, end, connection });
        watch_end
    }

    fn end(&mut self, connection: Id, closed: ClosedLease) {
        let ClosedLease { path, watch, ended } = closed;
        let key = (path.as_path(), watch);
        if self.held.get(&key).is_some_and(|lease| lease.connection.id() == connection) {
            let lease = self.held.remove(key).expect("it was there just now");
            lease.end.send_replace(Some(ended));
        }
    }
}

// <llm-prose>
/// A lease task must always produce a reason before ending. Otherwise callers would
/// mistake it for a shut-down runtime, and `Leases` would keep the watch's path.
// </llm-prose>
async fn or_crash<F: Future<Output = Ended>>(end: F) -> Ended {
    catch_panic(end).await.unwrap_or(Ended::Watch(EndReason::Crashed))
}

async fn read_end(daemon: &Daemon, mut stream: Stream) -> Ended {
    let error = match read_answer(&mut stream).await {
        Ok(answer) => {
            return Ended::Watch(end_reason(&answer, daemon.protocol_version));
        }
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            return Ended::Watch(unreadable_end(&error));
        }
        Err(error) => error,
    };
    match daemon.failure(&error) {
        Failure::Gone { socket, reason } => Ended::Daemon { socket, reason },
        // <llm-prose>
        // None of these shows that the watch has ended.
        // </llm-prose>
        Failure::Refused(_) | Failure::RuntimeGone | Failure::Other { .. } => {
            pending().await
        }
    }
}

fn end_reason(answer: &[u8], version: ProtocolVersion) -> EndReason {
    match decode_answer(answer, version) {
        Ok(end) => {
            EndReason::from_message(end).unwrap_or_else(|error| unreadable_end(&error))
        }
        Err(Failure::Gone { reason, .. } | Failure::Other { reason }) => {
            EndReason::ByDaemon { reason }
        }
        Err(Failure::Refused(_) | Failure::RuntimeGone) => {
            unreadable_end(&"it's an error")
        }
    }
}

fn unreadable_end<E: fmt::Display>(error: &E) -> EndReason {
    EndReason::ByDaemon { reason: format!("its reason can't be read: {error}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::running::Running;
    use std::{cell::Cell, future::ready};
    use tokio::runtime::Handle;

    #[tokio::test]
    async fn an_answer_that_nobody_fetched_ends_with_the_watch() {
        let path = Path::new("/root");
        let (socket, reason) = (PathBuf::from("/sock"), "it exits".to_owned());
        let by_daemon = EndReason::ByDaemon { reason: "a test ended it".to_owned() };
        for (ended, expected) in [
            (None, Error::GanderStopped),
            (
                Some(Ended::Watch(by_daemon.clone())),
                Error::WatchEnded { root: path.to_owned(), reason: by_daemon },
            ),
            (
                Some(Ended::Daemon { socket: socket.clone(), reason: reason.clone() }),
                Error::DaemonGone { socket, reason },
            ),
        ] {
            let (sender, receiver) = watch::channel(None);
            let end = WatchEnd(receiver);
            let runtime = Handle::current();
            let mut running = Running::default();
            let (is_done, done) = oneshot::channel();
            let is_done = Cell::new(Some(is_done));
            let start = || {
                let is_done = is_done.take().expect("the request is only started once");
                async move {
                    is_done.send(()).expect("the test waits for this");
                    Ok("an old response")
                }
            };
            select! {
                biased;
                _ = running.get(&runtime, start) => panic!("nothing has run yet"),
                () = ready(()) => {}
            }
            done.await.expect("the request is answered");
            match ended {
                Some(ended) => drop(sender.send_replace(Some(ended))),
                None => drop(sender),
            }
            let late = end.unless_ended(path, running.get(&runtime, start));
            assert_eq!(late.await, Err(expected));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_known_end_of_the_daemon_comes_before_other_errors() {
        let root = Path::new("/root");
        let gone = |reason: &str| Error::DaemonGone {
            socket: PathBuf::from("/sock"),
            reason: reason.to_owned(),
        };
        let (socket, reason) = (PathBuf::from("/sock"), "it closed".to_owned());
        let ended = Ended::Daemon { socket, reason };
        let timed_out = Error::TimedOut { root: root.to_owned(), timeout: PATIENCE };
        let failed = Error::DaemonFailed { reason: "too many files".to_owned() };
        for (error, expected) in [
            (Some(timed_out), gone("it closed")),
            (Some(failed), gone("it closed")),
            (Some(gone("it is exiting")), gone("it is exiting")),
            (None, gone("it closed")),
        ] {
            let (sender, receiver) = watch::channel(None);
            let end = WatchEnd(receiver);
            let ended = ended.clone();
            let call = async {
                sender.send_replace(Some(ended));
                match error {
                    Some(error) => Err::<(), _>(error),
                    None => pending().await,
                }
            };
            let limit = PATIENCE * 2;
            let answer = timeout(limit, end.unless_ended(root, call)).await;
            assert_eq!(answer.expect("the call ends"), Err(expected));
            let later = end.unless_ended(root, async { panic!("nothing is asked") });
            assert_eq!(later.await, Err::<(), _>(gone("it closed")));
        }
    }

    #[tokio::test]
    async fn a_lease_that_panics_has_a_reason() {
        let path = Path::new("/root");
        let ended = or_crash(async { panic!("this test wants a crash") }).await;
        let crashed =
            Error::WatchEnded { root: path.to_owned(), reason: EndReason::Crashed };
        assert_eq!(ended.error(path), crashed);
    }
}
