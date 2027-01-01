// SPDX-License-Identifier: MPL-2.0

mod client_list;
mod state_lock;
mod stop_request;

pub use client_list::ClientList;
pub use stop_request::StopRequest;

use crate::{
    connection::Connection,
    display::human::in_parentheses,
    environment::{Environment, Limits},
    heap,
    lock::{DaemonLock, LockError},
    logging::{Log, Threshold},
    lost_requests::warn_about_lost_requests,
    own_files::OwnFiles,
    paths::{Paths, Persistence},
    peer::ClientId,
    registry::{NewerState, ReadStateFile, Registry},
    runtime::{self, Workers, blocking, sleep_until_time},
    session::{DaemonStart, Host, WATCHMAN_VERSION},
    system::{
        ListenError, Listener, StopSignal, StopSignals, Stream, lock_path, peer_of,
        prepare_signals,
    },
    user_config::UserConfig,
    value::Value,
};
use client_list::StatusReply;
use state_lock::lock_state_file;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    convert::Infallible,
    io, mem,
    path::PathBuf,
    process,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    select,
    sync::mpsc,
    task::{self, JoinSet, spawn},
    time::{Instant as TokioInstant, MissedTickBehavior, interval_at, sleep, timeout},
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
const RELEASE_PERIOD: Duration = Duration::from_secs(60);

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error(
        "{} belongs to another daemon{}. If two daemons shared it, each would overwrite the \
         watches that the other one has saved. Stop the other one first, or start this one with \
         --statefile and a file of its own, or with --no-save-state",
        path.display(),
        in_parentheses(*owner)
    )]
    StateFileInUse { path: PathBuf, owner: Option<ProcessId> },
    #[error(transparent)]
    Listen(#[from] ListenError),
    #[error(transparent)]
    NewerState(#[from] NewerState),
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
    state_file: Option<ReadStateFile>,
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
        config: Arc<UserConfig>,
        persistence: Persistence,
        limits: Limits,
        log_level: Threshold,
    ) -> Result<Self, ServerError> {
        // <llm-prose>
        // We must acquire the daemon's lock before calling `Listener::bind`, because on
        // Unix `bind` deletes any existing socket at that path, which could belong to
        // another daemon.
        // </llm-prose>
        let lock = DaemonLock::acquire(&lock_path(&paths))?;
        let state_file = match persistence {
            Persistence::StateFile => {
                let state_lock = lock_state_file(&paths, &lock)?;
                Some(ReadStateFile::new(paths.state_file, state_lock)?)
            }
            Persistence::None => None,
        };
        let pid_lock =
            paths.pid_file.as_deref().map(DaemonLock::acquire_pid_file).transpose()?;

        prepare_signals().map_err(ServerError::Signals)?;
        let runtime =
            runtime::start(Workers::OnePerCore).map_err(ServerError::Runtime)?;
        let entered = runtime.enter();
        let signals = StopSignals::register().map_err(ServerError::Signals)?;
        let listener = Listener::bind(paths.socket)?;
        drop(entered);

        let socket = listener.address().to_owned();
        let environment = Arc::new(Environment::new(config, socket, limits));
        let registry = Registry::start(environment.clone(), &runtime);
        let (stop, stop_requests) = StopRequest::new();
        let log = Log::start(&runtime, log_level);
        let (clients, status_requests) = ClientList::new();
        let service = Service {
            listener,
            host: Host {
                environment,
                registry,
                log: log.clone(),
                log_target: paths.log,
                stop,
                clients,
                start: DaemonStart::now(),
            },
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
            state_file,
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

    pub fn directory_limit(&self) -> usize {
        self.service.host.environment.directory_fds.limit()
    }

    // <llm-prose>
    /// Calling this from a Tokio task panics in `block_on`.
    // </llm-prose>
    pub fn run(mut self) -> Result<(), String> {
        let _span = info_span!("listener", label = "listener").entered();
        let pid = ProcessId::current();
        info!("Watchy {WATCHMAN_VERSION} starting up as process {pid}");
        self.runtime.clone().block_on(async {
            let registry = self.service.host.registry.clone();
            #[cfg(test)]
            let rounds = self.service.rounds.clone();
            // <llm-prose>
            // Sharing one start time aligns both loops so an idle daemon wakes up once a
            // minute for both by default.
            // </llm-prose>
            let start = TokioInstant::now();
            let own_files = OwnFiles {
                lock: self.lock.own_file().clone(),
                socket: self.service.listener.own_file().clone(),
            };
            let limits = self.service.host.environment.limits;
            let serve = async {
                if let Some(state_file) = self.state_file.take() {
                    registry.load(state_file).await;
                }
                select! {
                    never = self.service.accept_clients() => never,
                    never = release_memory(
                        &registry,
                        start,
                        #[cfg(test)]
                        &rounds,
                    ) => never,
                }
            };
            let (signal, result) = select! {
                signal = self.signals.receive() => (Some(signal), Ok(())),
                _ = self.stop_requests.recv() => (None, Ok(())),
                lost = own_files.wait_for_loss(start, limits.own_files) => {
                    error!(
                        "{lost}. New clients can't reach this daemon any more, or another \
                         daemon can use its files, so it exits"
                    );
                    (None, Err("the daemon has lost its socket or its lock".to_owned()))
                }
                never = serve => match never {},
                never = warn_about_lost_requests() => match never {},
            };
            self.shut_down(signal).await;
            result
        })
    }

    // <llm-prose>
    /// Shutdown must happen in this order:
    ///
    /// - Close the socket before answering `shutdown-server`, so a client with that
    ///   answer can't reconnect here.
    /// - Shut down the registry after client tasks end, so it saves changes from clients
    ///   still being served.
    /// - Drop `lock` and `_pid_lock` last. The state file's lock stays in `StateFile` (on
    ///   Windows, it's `lock`), keeping other daemons from writing before our final save.
    ///
    /// If another process deleted our lock file, another daemon may be running, so the
    /// listener leaves the socket file alone and the registry doesn't overwrite the state
    /// file.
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
        host.registry.shut_down().await;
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
    log.finish_with(
        "listener",
        &format!("{reason}. Commands of triggers may go on running"),
    );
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

async fn release_memory(
    registry: &Registry,
    start: TokioInstant,
    #[cfg(test)] rounds: &AtomicU64,
) -> Infallible {
    let mut released_at = None;
    let mut ticks = interval_at(start + RELEASE_PERIOD, RELEASE_PERIOD);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        #[cfg(test)]
        rounds.fetch_add(1, Ordering::SeqCst);
        ticks.tick().await;
        // <llm-prose>
        // After a burst of changes, glibc keeps freed memory (about 25 MB for 57,000
        // files) that an idle daemon would hold onto until its next large answer.
        // Releasing it walks the whole heap, so we run it only if a root found a change
        // since the last release.
        //
        // We capture `now` first so a change during the release triggers another release
        // on the next round.
        // </llm-prose>
        let now = Instant::now();
        if registry.last_news_at().await > released_at {
            blocking(heap::release).await;
            released_at = Some(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::registry::{IfNotWatched, testing::block};
    use crate::{
        paths::{DefaultFiles, PathOptions},
        registry::testing::wait_until,
        system::{ToolStream, connect, default_address, prepare_state_dir},
    };
    #[cfg(unix)]
    use rustix::fs::{CWD, FileType, Mode as FileMode, mknodat};
    #[cfg(unix)]
    use std::{env, sync::mpsc};
    use std::{
        fs,
        io::{BufRead, BufReader, Write},
        path::PathBuf,
        thread::{self, JoinHandle},
    };
    use tempfile::TempDir;
    #[cfg(unix)]
    use tokio::task::block_in_place;

    struct TestServer {
        dir: TempDir,
        socket: PathBuf,
        rounds: Arc<AtomicU64>,
        thread: JoinHandle<Result<(), String>>,
    }

    impl TestServer {
        fn start(persistence: Persistence, limits: Limits) -> Self {
            Self::start_with(persistence, limits, |_| {})
        }

        fn start_with<F>(persistence: Persistence, limits: Limits, prepare: F) -> Self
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
            let config = Arc::new(UserConfig::default());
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
            let server = Server::start(paths, config, persistence, limits, log_level);
            let mut server = server.expect("the daemon can start");
            prepare(&mut server);
            let rounds = server.service.rounds.clone();
            Self { dir, socket, rounds, thread: thread::spawn(move || server.run()) }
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
            let result = self.thread.join().expect("the daemon doesn't panic");
            assert_eq!(result, Ok(()));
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
        for persistence in [Persistence::StateFile, Persistence::None] {
            let server = TestServer::start(persistence, Limits::default());
            let mut client = server.connect();
            client.send(&["version"]);
            // <llm-prose>
            // The client can get its first answer before the two loops start their
            // sleeping rounds.
            // </llm-prose>
            let rounds = idle_rounds(&server, &mut client);
            assert!(rounds <= 2, "{persistence:?}: {rounds}");
            drop(client);
            server.stop();
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_daemon_that_cant_save_waits_until_it_tries_again() {
        let mut registry = None;
        let limits = Limits::default();
        let server = TestServer::start_with(Persistence::StateFile, limits, |server| {
            registry = Some(server.service.host.registry.clone());
        });
        let registry = registry.expect("the server has a registry");
        let mut client = server.connect();
        client.send(&["version"]);
        fs::remove_dir_all(server.dir.path().join("state")).expect("directory deleted");
        let root = server.dir.path().to_str().expect("the path is UTF-8");
        let answer = client.send(&["watch", root]);
        assert!(answer.contains("can't be saved"), "{answer}");
        assert!(block(registry.take_saves()) > 0, "it has tried to save the watch");
        let rounds = idle_rounds(&server, &mut client);
        assert!(rounds <= 2, "{rounds}");
        let saves = block(registry.take_saves());
        assert!(saves <= 1, "{saves}");
        drop(client);
        server.stop();
    }

    #[cfg(unix)]
    #[test]
    fn saving_is_tried_again_without_another_command() {
        let limits = Limits { save_retry: Duration::from_millis(1), ..Limits::default() };
        let server = TestServer::start(Persistence::StateFile, limits);
        let state_dir = server.dir.path().join("state");
        let root = server.dir.path().join("root");
        fs::create_dir(&root).expect("directory created");
        let mut client = server.connect();
        // <llm-prose>
        // The daemon writes the state file before accepting clients, so one answer proves
        // it is done.
        // </llm-prose>
        client.send(&["version"]);
        fs::remove_dir_all(&state_dir).expect("directory deleted");
        let answer = client.send(&["watch", root.to_str().expect("the path is UTF-8")]);
        assert!(answer.contains("can't be saved"), "{answer}");

        fs::create_dir(&state_dir).expect("directory created");
        wait_until("the daemon tries again", || state_dir.join("file").exists());
        drop(client);
        server.stop();
    }

    // <llm-prose>
    // The daemon keeps looking for a root after a client leaves only until `abandoned`
    // expires, so 60 seconds accommodates busy machines.
    // </llm-prose>
    #[test]
    fn a_command_goes_on_after_its_client_has_left() {
        let limits = Limits { abandoned: Duration::from_secs(60), ..Limits::default() };
        let server = TestServer::start(Persistence::None, limits);
        let [first, second] = ["first", "second"].map(|name| {
            let root = server.dir.path().join(name);
            fs::create_dir(&root).expect("directory created");
            root.into_os_string().into_string().expect("the path is UTF-8")
        });
        let mut client = server.connect();
        client.send(&["watch", &first]);
        for (request, expected) in
            [(["watch", &second], [true, true]), (["watch-del", &first], [false, true])]
        {
            let mut leaving = server.connect();
            writeln!(leaving.0.get_mut(), "{request:?}").expect("request sent");
            drop(leaving);
            wait_until("the command is done", || {
                let roots = client.send(&["watch-list"]);
                [roots.contains("first"), roots.contains("second")] == expected
            });
        }
        drop(client);
        server.stop();
    }

    // <llm-prose>
    // A FIFO with no writer makes opening `stuck` block, simulating a dead network file
    // system (see `wait_while_stuck`).
    // </llm-prose>
    #[cfg(unix)]
    #[test]
    fn a_client_that_leaves_doesnt_wait_for_a_stuck_root() {
        let limits = Limits { abandoned: Duration::ZERO, ..Limits::default() };
        let server = TestServer::start(Persistence::None, limits);
        let stuck = server.dir.path().join("stuck");
        fs::create_dir(&stuck).expect("directory created");
        let mode = FileMode::RUSR | FileMode::WUSR;
        mknodat(CWD, stuck.join(".watchy-test-stuck"), FileType::Fifo, mode, 0)
            .expect("FIFO created");
        let stuck = stuck.to_str().expect("the path is UTF-8");
        let mut client = server.connect();
        let mut clients = || {
            let status = client.send(&["debug-status"]);
            status.matches("\"since\"").count()
        };
        for command in ["watch", "watch-project"] {
            let mut leaving = server.connect();
            let request = [command, stuck];
            writeln!(leaving.0.get_mut(), "{request:?}").expect("request sent");
            while clients() < 2 {}
            drop(leaving);
            wait_until(&format!("{command} ends without its client"), || clients() <= 1);
        }
        drop(client);
        server.stop();
    }

    #[cfg(unix)]
    #[test]
    fn a_client_that_never_yields_doesnt_keep_the_daemon_alive() {
        let limits = Limits { close: Duration::from_millis(50), ..Limits::default() };
        let (go_on, held) = mpsc::channel::<()>();
        let (sender, result) = mpsc::channel();
        let server = TestServer::start_with(Persistence::StateFile, limits, |server| {
            let registry = server.service.host.registry.clone();
            let task = async move {
                let watched = block_in_place(|| {
                    held.recv().expect_err("nothing is sent");
                    let dir = env::temp_dir();
                    let watching = registry.resolve(&dir, IfNotWatched::Watch);
                    Handle::current().block_on(watching).map(drop)
                });
                sender.send(watched).expect("the test waits for this");
            };
            server.service.clients.spawn_on(task, &server.runtime);
        });
        let root = server.dir.path().join("root");
        fs::create_dir(&root).expect("directory created");
        let mut client = server.connect();
        client.send(&["watch", root.to_str().expect("the path is UTF-8")]);
        client.send(&["shutdown-server"]);
        let TestServer { dir, thread, .. } = server;
        wait_until("the daemon exits", || thread.is_finished());

        let state_file = dir.path().join("state/file");
        let saved = fs::read(&state_file).expect("the state was saved");
        drop(go_on);
        let watched = result.recv().expect("the task goes on");
        watched.expect_err("the registry is shut down");
        assert_eq!(fs::read(&state_file).expect("the state is there"), saved);
    }

    #[test]
    fn a_daemon_that_stops_waits_until_its_answers_are_read() {
        let limits = Limits { close: Duration::from_secs(60), ..Limits::default() };
        let server = TestServer::start(Persistence::None, limits);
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
        let result = server.thread.join().expect("the daemon doesn't panic");
        assert_eq!(result, Ok(()));
    }
}
