// SPDX-License-Identifier: MPL-2.0

mod client_list;
mod stop_request;

pub use client_list::ClientList;
pub use stop_request::StopRequest;

use crate::{
    connection::Connection,
    environment::{Environment, Limits},
    lock::{DaemonLock, LockError},
    logging::{Log, Threshold},
    own_files::OwnFiles,
    paths::Paths,
    peer::ClientId,
    runtime::{self, Workers, sleep_until_time},
    session::{Host, Mode, WATCHMAN_VERSION},
    system::{
        ListenError, Listener, StopSignal, StopSignals, Stream, lock_path, peer_of,
    },
    value::Value,
};
use client_list::StatusReply;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    convert::Infallible,
    io, mem, process,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    select,
    sync::mpsc,
    task::{self, JoinSet, spawn},
    time::{Instant as TokioInstant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, error, info, info_span, warn};
use watchy::mailbox::Inbox;
use watchy_types::units::ProcessId;

const HARMLESS_ACCEPT_ERRORS: [io::ErrorKind; 2] =
    [io::ErrorKind::Interrupted, io::ErrorKind::ConnectionAborted];
// <llm-prose>
/// Exceeds all per-step shutdown timeouts combined, so it fires only if something stalls
/// without its own timeout.
// </llm-prose>
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(30);
const LAST_LINE_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(transparent)]
    Listen(#[from] ListenError),
    #[error("can't start the daemon's threads: {0}{hint}", hint = thread_limit_hint(.0))]
    Runtime(io::Error),
    #[error("can't set up signal handling: {0}")]
    Signals(io::Error),
}

fn thread_limit_hint(error: &io::Error) -> &'static str {
    if error.kind() == io::ErrorKind::WouldBlock {
        ". You or your container may have too many processes and threads. Stop some, or raise the \
         limit (`ulimit -u`, or `pids.max` of a container), and start the daemon again"
    } else {
        ""
    }
}

#[derive(Debug)]
pub struct Server {
    service: Service,
    signals: StopSignals,
    // <llm-prose>
    /// Dropping this signals [`StopRequest::send_and_wait`] that the listener has closed.
    // </llm-prose>
    stop_requests: mpsc::Receiver<()>,
    runtime: Handle,
    log: Log,
    lock: DaemonLock,
    _pid_lock: Option<DaemonLock>,
}

impl Server {
    // <llm-prose>
    /// Binds the listener so clients can connect immediately, but answers wait until
    /// `run` starts.
    // </llm-prose>
    pub fn start(
        paths: Paths,
        limits: Limits,
        log_level: Threshold,
    ) -> Result<Self, ServerError> {
        // <llm-prose>
        // We must acquire the daemon's lock before calling `Listener::bind`, because on
        // Unix `bind` deletes any existing socket at that path, which could belong to
        // another daemon.
        // </llm-prose>
        let lock = DaemonLock::acquire(&lock_path(&paths))?;
        let pid_lock =
            paths.pid_file.as_deref().map(DaemonLock::acquire_pid_file).transpose()?;

        let runtime =
            runtime::start(Workers::OnePerCore).map_err(ServerError::Runtime)?;
        let entered = runtime.enter();
        let signals = StopSignals::register().map_err(ServerError::Signals)?;
        let listener = Listener::bind(paths.socket)?;
        drop(entered);

        let socket = listener.address().to_owned();
        let environment = Arc::new(Environment { socket, limits });
        let (stop, stop_requests) = StopRequest::new();
        let log = Log::start(&runtime, log_level);
        let (clients, status_requests) = ClientList::new();
        let mode = Mode::Daemon { stop, log: log.clone(), clients };
        let service = Service {
            listener,
            host: Host { environment, log: paths.log, mode },
            clients: JoinSet::new(),
            statuses: Vec::new(),
            status_requests,
            leave: CancellationToken::new(),
            #[cfg(test)]
            rounds: Arc::default(),
        };
        Ok(Self {
            service,
            signals,
            stop_requests,
            runtime,
            log,
            lock,
            _pid_lock: pid_lock,
        })
    }

    pub fn log(&self) -> &Log {
        &self.log
    }

    // <llm-prose>
    /// Calling this from a Tokio task panics in `block_on`.
    // </llm-prose>
    pub fn run(mut self) {
        let _span = info_span!("listener", label = "listener").entered();
        let pid = ProcessId::current();
        info!("Watchy {WATCHMAN_VERSION} starting up as process {pid}");
        self.runtime.clone().block_on(async {
            let start = TokioInstant::now();
            let own_files = OwnFiles {
                lock: self.lock.own_file().clone(),
                socket: self.service.listener.own_file().clone(),
            };
            let limits = self.service.host.environment.limits;
            let signal = select! {
                signal = self.signals.receive() => Some(signal),
                _ = self.stop_requests.recv() => None,
                lost = own_files.wait_for_loss(start, limits.own_files) => {
                    error!(
                        "{lost}. New clients can't reach this daemon any more, or another \
                         daemon can use its files, so it exits"
                    );
                    None
                }
                never = self.service.accept_clients() => match never {},
            };
            self.shut_down(signal).await;
        });
    }

    // <llm-prose>
    /// Shutdown must happen in this order:
    ///
    /// - Close the socket before answering `shutdown-server`, so a client with that
    ///   answer can't reconnect here.
    /// - Drop `lock` and `_pid_lock` last.
    ///
    /// If another process deleted our lock file, another daemon may be running, so the
    /// listener leaves the socket file alone.
    // </llm-prose>
    async fn shut_down(self, signal: Option<StopSignal>) {
        let Self {
            service, signals, stop_requests, runtime, log, lock, _pid_lock, ..
        } = self;
        let forced_exit = runtime.spawn(force_exit(signals, signal, log));
        let Service { listener, host, mut clients, leave, status_requests, .. } = service;
        let socket = listener.address().to_owned();
        if let Err(error) = listener.close(lock.own_file().clone()).await {
            error!("can't stop listening on {}: {error}", socket.display());
        }
        drop(stop_requests);
        drop(status_requests);
        leave.cancel();
        let limit = host.environment.limits.close;
        let all_closed = async { while clients.join_next().await.is_some() {} };
        if timeout(limit, all_closed).await.is_err() {
            let count = clients.len();
            warn!("{count} clients are disconnected, because they are still busy");
            // <llm-prose>
            // Task aborts take effect only at yield points, so without this timeout a
            // non-yielding task would keep the daemon running and holding its locks.
            // </llm-prose>
            if timeout(limit, clients.shutdown()).await.is_err() {
                error!(
                    "the tasks of {} clients don't end, which is a bug in watchy. The daemon \
                     exits without them",
                    clients.len()
                );
            }
        }
        info!("Exiting from service");
        forced_exit.abort();
    }
}

// <llm-prose>
/// Exits the process if shutdown exceeds `SHUTDOWN_LIMIT` or the same signal arrives
/// twice. A different signal doesn't count because systemd can send `SIGTERM` and
/// `SIGHUP` together when a session ends.
// </llm-prose>
async fn force_exit(mut signals: StopSignals, signal: Option<StopSignal>, log: Log) {
    let repeated = async {
        let mut received = Vec::from_iter(signal);
        loop {
            let next = signals.receive().await;
            if received.contains(&next) {
                return;
            }
            received.push(next);
        }
    };
    let reason = match timeout(SHUTDOWN_LIMIT, repeated).await {
        Ok(()) => "the daemon was told to stop again, so it exits immediately".to_owned(),
        Err(_) => format!(
            "stopping takes more than {} seconds, so the daemon exits without waiting any longer",
            SHUTDOWN_LIMIT.as_secs()
        ),
    };
    // <llm-prose>
    // Writing the final log line can block on a full pipe.
    // </llm-prose>
    spawn(async {
        sleep(LAST_LINE_TIMEOUT).await;
        process::exit(1);
    });
    log.finish_with("listener", &reason);
    process::exit(1);
}

#[derive(Debug)]
struct Service {
    listener: Listener,
    host: Host,
    clients: JoinSet<()>,
    statuses: Vec<(task::Id, Value)>,
    status_requests: Inbox<StatusReply>,
    leave: CancellationToken,
    #[cfg(test)]
    rounds: Arc<AtomicU64>,
}

impl Service {
    async fn accept_clients(&mut self) -> Infallible {
        let mut next_id = ClientId(1);
        let mut is_out_of_resources = false;
        // <llm-prose>
        // A failed `accept` leaves the connection queued and would fail again immediately
        // without a pause. Pausing inside `select!` keeps other branches running, since
        // people run `debug-status` in that situation.
        // </llm-prose>
        let mut paused_until = None;
        loop {
            #[cfg(test)]
            self.rounds.fetch_add(1, Ordering::SeqCst);
            let accepted = select! {
                accepted = self.listener.accept(), if paused_until.is_none() => accepted,
                () = sleep_until_time(paused_until) => {
                    paused_until = None;
                    continue;
                }
                Some(ended) = self.clients.join_next_with_id() => {
                    let (ended, ()) = ended.expect("a client's task ends normally");
                    self.statuses.retain(|(client, _)| *client != ended);
                    continue;
                }
                Some(reply) = self.status_requests.recv() => {
                    let statuses = self.statuses.iter().map(|(_, status)| status.clone());
                    let _ = reply.send(statuses.collect());
                    continue;
                }
            };
            let was_out_of_resources = mem::take(&mut is_out_of_resources);
            match accepted {
                Ok(stream) => {
                    if let Err(error) = self.start_client(next_id, stream) {
                        error!("a client can't be served: {error}");
                    }
                    next_id = ClientId(next_id.0 + 1);
                }
                Err(error) if HARMLESS_ACCEPT_ERRORS.contains(&error.kind()) => {}
                Err(error) => {
                    if !was_out_of_resources {
                        warn!(
                            "can't accept connections: {error}. Trying again until it works"
                        );
                    }
                    is_out_of_resources = true;
                    paused_until = Some(Instant::now() + ACCEPT_RETRY);
                }
            }
            if was_out_of_resources && !is_out_of_resources {
                info!("connections can be accepted again");
            }
        }
    }

    fn start_client(&mut self, id: ClientId, stream: Stream) -> io::Result<()> {
        let peer = peer_of(&stream)?;
        let host = self.host.clone();
        let connection = Connection::new(id, host, peer, stream, self.leave.clone());
        let span = info_span!("client", label = %connection.label());
        let task = self.clients.spawn(connection.run().instrument(span));
        // <llm-prose>
        // Unlike Watchman, we omit the client's command line because it can name files,
        // and `debug-status` output should be safe to share.
        // </llm-prose>
        let pid = peer.pid.map_or(Value::Null, |ProcessId(pid)| {
            Value::object([("pid", Value::Int(pid.into()))])
        });
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let since = Value::Int(since.as_secs().cast_signed());
        let status = Value::object([("peer", pid), ("since", since)]);
        self.statuses.push((task.id(), status));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        paths::{DefaultFiles, PathOptions},
        system::{ToolStream, connect, default_address, prepare_state_dir},
    };
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        path::PathBuf,
        thread::{self, JoinHandle},
    };
    use tempfile::TempDir;

    struct TestServer {
        _dir: TempDir,
        socket: PathBuf,
        rounds: Arc<AtomicU64>,
        thread: JoinHandle<()>,
    }

    impl TestServer {
        fn start(limits: Limits) -> Self {
            Self::start_with(limits, |_| {})
        }

        fn start_with<F>(limits: Limits, prepare: F) -> Self
        where
            F: FnOnce(&mut Server),
        {
            let dir = tempfile::tempdir().expect("directory created");
            let state_dir = dir.path().join("state");
            if cfg!(windows) {
                prepare_state_dir(Some(state_dir.clone())).expect("directory created");
            } else {
                fs::create_dir(&state_dir).expect("directory created");
            }
            let paths = PathOptions {
                socket: Some(default_address(dir.path())),
                state_file: Some(state_dir.join("file")),
                log_file: Some(dir.path().join("log")),
                pid_file: None,
                test_state_dir: Some(state_dir),
                default_files: DefaultFiles::OfUser,
            };
            let paths = paths.resolve().expect("the paths are valid");
            let socket = paths.socket.clone();
            let log_level = Threshold::Errors;
            let server = Server::start(paths, limits, log_level);
            let mut server = server.expect("the daemon can start");
            prepare(&mut server);
            let rounds = server.service.rounds.clone();
            Self {
                _dir: dir,
                socket,
                rounds,
                thread: thread::spawn(move || server.run()),
            }
        }

        fn connect(&self) -> TestClient {
            let stream = connect(&self.socket).expect("the daemon is listening");
            // <llm-prose>
            // Pipe handles don't support timeouts, so on Windows nextest stops a test
            // that gets stuck.
            // </llm-prose>
            #[cfg(unix)]
            for set in [ToolStream::set_read_timeout, ToolStream::set_write_timeout] {
                set(&stream, Some(Duration::from_secs(60))).expect("timeout set");
            }
            TestClient(BufReader::new(stream))
        }

        fn stop(self) {
            self.connect().send(&["shutdown-server"]);
            self.thread.join().expect("the daemon doesn't panic");
        }
    }

    struct TestClient(BufReader<ToolStream>);

    impl TestClient {
        fn send(&mut self, request: &[&str]) -> String {
            writeln!(self.0.get_mut(), "{request:?}").expect("request sent");
            self.receive()
        }

        fn receive(&mut self) -> String {
            let mut answer = String::new();
            self.0.read_line(&mut answer).expect("the answer can be read");
            answer
        }
    }

    fn idle_rounds(server: &TestServer, client: &mut TestClient) -> u64 {
        let before = server.rounds.load(Ordering::SeqCst);
        for _ in 0..1000 {
            client.send(&["version"]);
        }
        server.rounds.load(Ordering::SeqCst) - before
    }

    #[test]
    fn a_daemon_with_nothing_to_accept_waits() {
        let server = TestServer::start(Limits::default());
        let mut client = server.connect();
        client.send(&["version"]);
        // <llm-prose>
        // The client can get its first answer before the two loops start their
        // sleeping rounds.
        // </llm-prose>
        let rounds = idle_rounds(&server, &mut client);
        assert!(rounds <= 2, "{rounds}");
        drop(client);
        server.stop();
    }

    #[test]
    fn a_daemon_that_stops_waits_until_its_answers_are_read() {
        let limits = Limits { close: Duration::from_secs(60), ..Limits::default() };
        let server = TestServer::start(limits);
        let command = "x".repeat(1_000_000);
        let mut slow = server.connect();
        writeln!(slow.0.get_mut(), "{:?}", [&command]).expect("request sent");
        // <llm-prose>
        // Once the answer starts arriving, the daemon has written as much as it can.
        // </llm-prose>
        assert!(!slow.0.fill_buf().expect("the answer begins").is_empty());
        server.connect().send(&["shutdown-server"]);
        let too_early = Instant::now() + Duration::from_millis(200);
        while Instant::now() < too_early {
            assert!(!server.thread.is_finished(), "nobody has read the answer");
            thread::yield_now();
        }
        let answer = slow.receive();
        assert!(answer.contains(&command) && answer.ends_with('\n'));
        server.thread.join().expect("the daemon doesn't panic");
    }
}
