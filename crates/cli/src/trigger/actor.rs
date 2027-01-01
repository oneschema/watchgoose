// SPDX-License-Identifier: MPL-2.0

use super::{
    TriggerDefinition, TriggerSpec,
    command::{Outputs, PipeReader, Prepared, StartError},
    definition::Input,
};
use crate::{
    caller::Caller,
    conversions::io_error,
    names::TriggerName,
    query::{Audience, Position},
    root::{QueryOutput, Readiness, Root},
    runtime::{blocking, sleep_until_time},
    system::{ChildExits, CommandId, Exit, RunningCommand, outcome_of},
    utf8::AcceptedStrings,
};
use gander::view::Tick;
use iddqd::{IdOrdItem, id_upcast};
use std::{
    convert::Infallible,
    fmt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{
    select,
    sync::{oneshot, watch},
    task::{JoinHandle, spawn_blocking},
    time::{sleep, timeout, timeout_at},
};
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, debug, error, info, info_span, warn};
use watchgoose_types::root_status::RunOutcome;

const FIRST_SYNC_RETRY: Duration = Duration::from_secs(1);
const FIRST_START_RETRY: Duration = Duration::from_secs(1);
const LAST_START_RETRY: Duration = Duration::from_secs(60);
const FIRST_READER_RETRY: Duration = Duration::from_millis(10);
const LAST_READER_RETRY: Duration = Duration::from_millis(500);
// <llm-prose>
/// This exceeds `KILL_TIMEOUT` so the command has time to exit after `SIGKILL`.
// </llm-prose>
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

// <llm-prose>
/// After stopping a command for newer changes, we leave the next one undisturbed for this
/// long. It can't be forever, or a command that never exits (such as a server) would be
/// restarted only once.
// </llm-prose>
pub(super) const UNDISTURBED: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct Trigger {
    spec: Arc<TriggerSpec>,
    origin: Origin,
    activity: watch::Receiver<TriggerActivity>,
    stop: CancellationToken,
    stopping: StoppingTrigger,
}

impl Trigger {
    // <llm-prose>
    /// The new task waits for `predecessor` (an earlier trigger with the same name) to
    /// finish before doing anything, so the old and new commands never run at the same
    /// time.
    // </llm-prose>
    pub fn spawn(
        root: Arc<Root>,
        spec: TriggerSpec,
        origin: Origin,
        socket: PathBuf,
        predecessor: Option<JoinHandle<()>>,
    ) -> Self {
        let spec = Arc::new(spec);
        let stop = CancellationToken::new();
        let settled = root.settles();
        let label = format!("trigger {} {}", spec.name, root.path().display());
        let (report, stopped) = oneshot::channel();
        let (activity, seen_activity) = watch::channel(TriggerActivity::default());
        let actor = TriggerActor::new(
            root,
            spec.clone(),
            origin,
            socket,
            stop.clone(),
            predecessor,
            activity,
        );
        let span = info_span!("trigger", label = %label);
        let task = tokio::spawn(actor.run(settled, report).instrument(span));
        Self {
            spec,
            origin,
            activity: seen_activity,
            stop,
            stopping: StoppingTrigger { stopped, task },
        }
    }

    pub fn name(&self) -> &TriggerName {
        self.spec.name()
    }

    pub fn definition(&self) -> &TriggerDefinition {
        self.spec.definition()
    }

    pub fn listed(&self) -> ListedTrigger {
        ListedTrigger {
            spec: self.spec.clone(),
            origin: self.origin,
            activity: self.activity.borrow().clone(),
        }
    }

    pub fn stop(self) -> StoppingTrigger {
        self.stop.cancel();
        self.stopping
    }
}

impl IdOrdItem for Trigger {
    type Key<'a> = &'a TriggerName;

    fn key(&self) -> &TriggerName {
        self.spec.name()
    }

    id_upcast!();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    New,
    // <llm-prose>
    /// A client replaced an earlier trigger with the same name, whose command may have
    /// run.
    // </llm-prose>
    Replacement,
    StateFile,
}

#[derive(Clone, Debug)]
pub struct ListedTrigger {
    pub spec: Arc<TriggerSpec>,
    pub origin: Origin,
    pub activity: TriggerActivity,
}

#[derive(Clone, Debug, Default)]
pub struct TriggerActivity {
    pub running: Option<Run>,
    pub last: Option<EndedRun>,
}

#[derive(Clone, Copy, Debug)]
pub struct Run {
    pub started: Instant,
    pub files: usize,
}

#[derive(Clone, Debug)]
pub struct EndedRun {
    pub run: Run,
    pub ended: Instant,
    pub outcome: RunOutcome,
}

#[derive(Debug)]
pub struct StoppingTrigger {
    pub stopped: oneshot::Receiver<Result<(), StillRunning>>,
    // <llm-prose>
    /// Finishes only once this trigger's command and every predecessor's command have
    /// exited, however long that takes.
    // </llm-prose>
    pub task: JoinHandle<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub struct StillRunning(pub(super) Option<CommandId>);

impl fmt::Display for StillRunning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("its command ")?;
        if let Some(pid) = self.0 {
            write!(f, "(process {pid}) ")?;
        }
        write!(
            f,
            "is still running {} seconds after watchgoose tried to stop it. It may run \
             as another user, or have left its process group. Stop it by hand if it \
             shouldn't keep running",
            STOP_TIMEOUT.as_secs()
        )
    }
}

pub(super) struct TriggerActor {
    root: Arc<Root>,
    pub(super) spec: Arc<TriggerSpec>,
    socket: PathBuf,
    stop: CancellationToken,
    pub(super) predecessor: Option<JoinHandle<()>>,
    // <llm-prose>
    /// An exited child may belong to another trigger, so we check our own command each
    /// time.
    // </llm-prose>
    pub(super) exits: ChildExits,
    pub(super) known: Known,
    // <llm-prose>
    /// Saved before starting the command so we can roll `known` back if we stop it, since
    /// it may not have handled its files yet.
    // </llm-prose>
    known_before_command: Option<Known>,
    was_stopped: bool,
    // <llm-prose>
    /// We don't stop the running command before this time. We set it only after stopping
    /// the previous command, so a command that writes into the root can't keep
    /// interrupting itself.
    // </llm-prose>
    pub(super) undisturbed_until: Option<Instant>,
    pub(super) must_look_again: bool,
    pub(super) ready_at: Option<Instant>,
    // <llm-prose>
    /// We keep outputs open here after waiting for a reader, so the reader doesn't get
    /// EOF while the command can't start yet (for example, because files keep changing).
    // </llm-prose>
    outputs: Option<Outputs>,
    // <llm-prose>
    /// Backoff delay for retryable start failures (see `StartError::is_retryable`).
    /// Without retrying, the command wouldn't run for its files until the next change.
    // </llm-prose>
    start_retry: Duration,
    pub(super) command: CommandState,
    pub(super) activity: watch::Sender<TriggerActivity>,
}

impl TriggerActor {
    pub(super) fn new(
        root: Arc<Root>,
        spec: Arc<TriggerSpec>,
        origin: Origin,
        socket: PathBuf,
        stop: CancellationToken,
        predecessor: Option<JoinHandle<()>>,
        activity: watch::Sender<TriggerActivity>,
    ) -> Self {
        Self {
            root,
            spec,
            socket,
            stop,
            predecessor,
            exits: ChildExits::new(),
            known: match origin {
                Origin::New => Known::Nothing,
                Origin::Replacement | Origin::StateFile => Known::TooLittle,
            },
            known_before_command: None,
            was_stopped: false,
            undisturbed_until: None,
            must_look_again: false,
            ready_at: None,
            outputs: None,
            start_retry: FIRST_START_RETRY,
            command: CommandState::Nothing,
            activity,
        }
    }

    async fn run(
        mut self,
        settled: watch::Receiver<()>,
        report: oneshot::Sender<Result<(), StillRunning>>,
    ) {
        // <llm-prose>
        // Canceling drops `follow` wherever it's waiting, so state that must outlive it
        // lives in `self` for `finish` to clean up. An in-flight search or preparation
        // job keeps running on the blocking pool, but nothing takes its result, so it
        // can't start a command or change its output file.
        // </llm-prose>
        let stop = self.stop.clone();
        if let Some(never) = stop.run_until_cancelled(self.follow(settled)).await {
            match never {}
        }
        if timeout(STOP_TIMEOUT, self.finish()).await.is_ok() {
            let _ = report.send(Ok(()));
        } else {
            let still_running = self.still_running();
            error!("trigger {} was stopped, but {still_running}", self.spec.name);
            let _ = report.send(Err(still_running));
            self.finish().await;
            info!("the command of trigger {} has ended", self.spec.name);
        }
    }

    pub(super) async fn follow(
        &mut self,
        mut settled: watch::Receiver<()>,
    ) -> Infallible {
        self.wait_for_predecessor().await;
        // <llm-prose>
        // A new trigger runs once for existing files. We sync first because if the system
        // lost events while the root had no triggers or subscriptions, the daemon may not
        // have crawled the tree again since that loss, so its view can be missing
        // changes.
        //
        // We pass no timeout because retrying would start a new sync, so a tree whose
        // sync exceeds the timeout could never start the trigger.
        // </llm-prose>
        loop {
            let Err(error) = self.root.sync_fully(None).await else { break };
            warn!("trigger {} can't start yet, and tries again: {error}", self.spec.name);
            let _ = timeout(FIRST_SYNC_RETRY, settled.changed()).await;
        }
        self.evaluate().await;
        loop {
            self.look_again_after_exit().await;
            select! {
                changed = settled.changed() => {
                    changed.expect("the trigger holds the root, which has the sender");
                    self.evaluate().await;
                }
                () = sleep_until_time(self.ready_at) => self.evaluate().await,
                () = self.exits.next(self.command.running()) => {}
            }
        }
    }

    // <llm-prose>
    /// Calling `finish` again after dropping it resumes where it left off, which `run`
    /// relies on.
    // </llm-prose>
    pub(super) async fn finish(&mut self) {
        self.wait_for_predecessor().await;
        // <llm-prose>
        // We can't abandon a starting command, or it could launch with nobody left to
        // stop it. If starting fails, there's nothing to stop.
        // </llm-prose>
        let _ = self.wait_until_started().await;
        self.stop_command().await;
    }

    async fn wait_for_predecessor(&mut self) {
        if let Some(task) = &mut self.predecessor {
            task.await.expect("a trigger's task ends normally");
            self.predecessor = None;
        }
    }

    pub(super) async fn look_again_after_exit(&mut self) {
        self.reap_if_exited();
        if self.command.running().is_none() && self.must_look_again {
            self.evaluate().await;
        }
    }

    pub(super) async fn evaluate(&mut self) {
        self.reap_if_exited();
        self.must_look_again = false;
        if let Some(until) = self.undisturbed_until
            && self.command.running().is_some()
            && Instant::now() < until
        {
            self.must_look_again = true;
            self.ready_at = Some(until);
            return;
        }
        while let Some(changes) = self.find_changes().await {
            match timeout(STOP_TIMEOUT, self.stop_command()).await {
                Ok(FilesOfCommand::Handled) => match self.start(changes).await {
                    Start::Tried => return,
                    Start::WaitedForReader => {}
                },
                // <llm-prose>
                // `changes` may not include files that the stopped command was given.
                // </llm-prose>
                Ok(FilesOfCommand::GivenBack) => {}
                Err(_) => {
                    error!(
                        "trigger {} can't run again yet, because {}",
                        self.spec.name,
                        self.still_running()
                    );
                    // <llm-prose>
                    // Stopping the command can take hours, so we free `changes` before
                    // waiting.
                    // </llm-prose>
                    drop(changes);
                    self.stop_command().await;
                }
            }
        }
    }

    async fn find_changes(&mut self) -> Option<Changes> {
        self.ready_at = None;
        let position = match self.known {
            Known::Through(position) => Some(position),
            Known::Nothing | Known::TooLittle => None,
        };
        let accepted = match self.spec.stdin {
            Input::Json => AcceptedStrings::OnlyUtf8,
            Input::Nothing | Input::NamePerLine => AcceptedStrings::Any,
        };
        // <llm-prose>
        // This check is only an optimization. Without it, a new trigger would search the
        // whole tree repeatedly while files keep changing.
        // </llm-prose>
        if let Ok(view) = self.root.view()
            && let Readiness::NotYet { ready_at } = self.root.readiness(&view)
        {
            self.ready_at = ready_at;
            return None;
        }
        let caller = Caller::trigger(self.stop.clone(), accepted);
        let query = &self.spec.query;
        let changes =
            self.root.changes_since(query, position, Audience::Trigger, &caller);
        let output = match changes.await {
            Ok(output) => output,
            Err(error) => {
                warn!("error running trigger \"{}\" query: {error}", self.spec.name);
                return None;
            }
        };
        let next = output.position();
        if output.names.is_empty() {
            // <llm-prose>
            // Like Watchman, we don't run the command with no files. If this was a
            // complete list and the command may still remember earlier files, it still
            // needs a complete list later (see `Known::TooLittle`).
            // </llm-prose>
            self.known = match self.known {
                Known::Through(_) | Known::TooLittle if output.is_fresh_instance => {
                    Known::TooLittle
                }
                Known::Nothing | Known::Through(_) | Known::TooLittle => {
                    Known::Through(next)
                }
            };
            self.outputs = None;
            return None;
        }
        // <llm-prose>
        // `changes_since` may have used a newer view than the one we checked above.
        // </llm-prose>
        if let Readiness::NotYet { ready_at } = output.readiness {
            self.ready_at = ready_at;
            return None;
        }
        let since = position
            .filter(|_| !output.is_fresh_instance)
            .map(|Position { since, .. }| since);
        Some(Changes { output, since, next })
    }

    async fn start(&mut self, changes: Changes) -> Start {
        let Changes { output, since, next } = changes;
        let files = output.names.len();
        let root = self.root.clone();
        let spec = self.spec.clone();
        let socket = self.socket.clone();
        let outputs = self.outputs.take();
        // <llm-prose>
        // Only the final `spawn` job may start the command or change an output file.
        //
        // Earlier jobs can block on an unreachable network file system. If the trigger is
        // stopped, we abandon them, and by the time they resume, the files may belong to
        // a newer trigger. We keep `spawn`'s handle in `self.command` so the trigger
        // doesn't finish before `spawn` does.
        // </llm-prose>
        let prepare = move || spec.prepare(&root, &socket, output, since, outputs);
        let started = match blocking(prepare).await {
            Ok(Prepared::Ready(prepared)) => {
                self.command =
                    CommandState::Starting(spawn_blocking(move || prepared.spawn()));
                self.wait_until_started().await
            }
            Ok(Prepared::NoReader(outputs)) => {
                let opened = self.wait_for_readers(outputs).await;
                match opened {
                    Ok(outputs) => {
                        self.outputs = Some(outputs);
                        return Start::WaitedForReader;
                    }
                    Err(error) => Err(error),
                }
            }
            Err(error) => Err(error),
        };
        match started {
            Ok(()) => {
                self.start_retry = FIRST_START_RETRY;
                self.known_before_command = Some(self.known);
                self.known = Known::Through(next);
                self.undisturbed_until =
                    self.was_stopped.then(|| Instant::now() + UNDISTURBED);
                let run = Run { started: Instant::now(), files };
                self.activity.send_modify(|activity| activity.running = Some(run));
                debug!("posix_spawnp: {}", self.spec.name);
            }
            // <llm-prose>
            // We don't advance `self.known`, so the next run still includes these files.
            // </llm-prose>
            Err(error) => self.handle_failed_start(error, files),
        }
        Start::Tried
    }

    fn handle_failed_start(&mut self, error: StartError, files: usize) {
        let retry = error.is_retryable().then_some(self.start_retry);
        let next_try = retry.map_or_else(String::new, |pause| {
            format!(". It is tried again in {} s", pause.as_secs())
        });
        warn!(
            "trigger {}:{} failed: {error}{next_try}",
            self.root.path().display(),
            self.spec.name
        );
        // <llm-prose>
        // Watchman logs this even when the command fails to start, and clients that parse
        // the log look for it.
        // </llm-prose>
        info!("posix_spawnp: {}", self.spec.name);
        let now = Instant::now();
        if let Some(pause) = retry {
            self.ready_at = Some(now + pause);
            self.start_retry = (pause * 2).min(LAST_START_RETRY);
        }
        self.note_end(EndedRun {
            run: Run { started: now, files },
            ended: now,
            outcome: RunOutcome::NotStarted(Some(error.to_string())),
        });
        if let StartError::RootMoved(end) = error {
            self.root.registry().request_end(&self.root, end);
        }
    }

    // <llm-prose>
    /// We sleep in this task rather than waiting on a blocking thread, so stopping the
    /// trigger leaves no thread behind.
    // </llm-prose>
    async fn wait_for_readers(
        &self,
        mut outputs: Outputs,
    ) -> Result<Outputs, StartError> {
        let mut retry = FIRST_READER_RETRY;
        loop {
            sleep(retry).await;
            retry = (retry * 2).min(LAST_READER_RETRY);
            let root = self.root.clone();
            let opened = blocking(move || {
                let reader = outputs.open_special(&root)?;
                Ok((outputs, reader))
            });
            let reader;
            (outputs, reader) = opened.await?;
            match reader {
                PipeReader::NotMissing => return Ok(outputs),
                PipeReader::Missing => {}
            }
        }
    }

    fn note_end(&self, ended: EndedRun) {
        self.activity.send_replace(TriggerActivity { running: None, last: Some(ended) });
    }

    async fn wait_until_started(&mut self) -> Result<(), StartError> {
        let CommandState::Starting(job) = &mut self.command else { return Ok(()) };
        let spawned = job.await.expect("the job that starts a command ends normally");
        self.command = CommandState::Nothing;
        self.command = CommandState::Running(spawned?);
        Ok(())
    }

    // <llm-prose>
    /// This future can be dropped and called again.
    // </llm-prose>
    async fn stop_command(&mut self) -> FilesOfCommand {
        let mut files = FilesOfCommand::Handled;
        loop {
            if let Some(ended) = self.reap_if_exited() {
                files = ended;
            }
            let CommandState::Running(running) = &mut self.command else { return files };
            match running.signal() {
                Some(kill_at) => {
                    let _ = timeout_at(kill_at, self.exits.next(Some(running))).await;
                }
                None => self.exits.next(Some(running)).await,
            }
        }
    }

    pub(super) fn reap_if_exited(&mut self) -> Option<FilesOfCommand> {
        let CommandState::Running(running) = &mut self.command else { return None };
        let (files, outcome) = match running.reap_if_exited() {
            Exit::NotYet => return None,
            Exit::ByItself(status) => {
                self.was_stopped = false;
                if !status.success() {
                    warn!(
                        "the command of trigger {} on {} failed: {status}",
                        self.spec.name,
                        self.root.path().display()
                    );
                }
                (FilesOfCommand::Handled, outcome_of(status))
            }
            Exit::Stopped => {
                self.was_stopped = true;
                self.take_files_back();
                (FilesOfCommand::GivenBack, RunOutcome::Replaced)
            }
            Exit::Unknown(error) => {
                error!(
                    "can't wait for the command of trigger {} to exit: {error}",
                    self.spec.name
                );
                self.take_files_back();
                (FilesOfCommand::GivenBack, RunOutcome::Unknown(io_error(&error)))
            }
        };
        self.command = CommandState::Nothing;
        self.known_before_command = None;
        let running = self.activity.borrow().running;
        if let Some(run) = running {
            self.note_end(EndedRun { run, ended: Instant::now(), outcome });
        }
        Some(files)
    }

    fn take_files_back(&mut self) {
        self.known = match self.known_before_command.take() {
            // <llm-prose>
            // The stopped command received a complete list and may have recorded files
            // deleted since then. Only another complete list tells it they're gone.
            // </llm-prose>
            Some(Known::Nothing | Known::TooLittle) => Known::TooLittle,
            Some(before @ Known::Through(_)) => before,
            None => self.known,
        };
    }

    pub(super) fn still_running(&self) -> StillRunning {
        StillRunning(match &self.command {
            CommandState::Running(running) => Some(running.id()),
            CommandState::Nothing | CommandState::Starting(_) => None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Known {
    Nothing,
    Through(Position),
    // <llm-prose>
    /// The command may remember files that are gone, and watchgoose can't list which
    /// ones. The next run therefore gets every matching file with `WATCHMAN_SINCE` unset,
    /// telling the command to forget any omitted file.
    ///
    /// This state lasts until a file matches, because we never run a command with no
    /// files.
    // </llm-prose>
    TooLittle,
}

pub(super) enum FilesOfCommand {
    Handled,
    GivenBack,
}

enum Start {
    Tried,
    // <llm-prose>
    /// The command wasn't started because more files may have changed while waiting.
    // </llm-prose>
    WaitedForReader,
}

struct Changes {
    output: QueryOutput,
    since: Option<Tick>,
    next: Position,
}

pub(super) enum CommandState {
    Nothing,
    Starting(JoinHandle<Result<RunningCommand, StartError>>),
    Running(RunningCommand),
}

impl CommandState {
    pub(super) fn running(&mut self) -> Option<&mut RunningCommand> {
        match self {
            Self::Running(running) => Some(running),
            Self::Nothing | Self::Starting(_) => None,
        }
    }
}
