// SPDX-License-Identifier: MPL-2.0

mod site_spawner;
pub mod spawn;

use super::daemon::DaemonOptions;
use crate::{
    commands::server::{CONFIG_FIELD, ONLY_IF_SAVED},
    conversation::{Conversation, JSON, request},
    conversions,
    display::{
        command_line::{Arg, Shell},
        human::in_parentheses,
    },
    lock::{LockError, LockOwner},
    old_config::OldFile,
    paths::{DefaultFiles, LogTarget, PathOptions, Paths},
    registry::NewerState,
    system::{
        StoppingProcess, ToolStream, Warn, canonicalize, check_vantage, connect,
        is_not_running, lock_path, open_and_lock, stop_sharing_handles,
    },
    user_config::{self, UserConfig},
    value::Value,
};
use site_spawner::run_site_spawner;
use spawn::{Spawned, daemon_args, spawn_daemon};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use thiserror::Error;
use watchy_sys::absolute;
use watchy_types::{hello::InstanceId, units::ProcessId};

const SPAWN_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
const FIRST_RETRY: Duration = Duration::from_millis(10);
const LAST_RETRY: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, Default)]
pub struct Location {
    pub socket: Option<PathBuf>,
    pub config_file: Option<PathBuf>,
    pub test_state_dir: Option<PathBuf>,
    pub default_files: DefaultFiles,
}

impl Location {
    pub fn paths(&self, options: &DaemonOptions) -> Result<Paths, String> {
        self.path_options(options).resolve().map_err(|error| error.to_string())
    }

    pub fn find_paths(&self, options: &DaemonOptions) -> Result<Paths, String> {
        self.path_options(options).find().map_err(|error| error.to_string())
    }

    fn path_options(&self, options: &DaemonOptions) -> PathOptions {
        PathOptions {
            socket: self.socket.clone(),
            state_file: options.statefile.clone(),
            log_file: options.logfile.clone(),
            pid_file: options.pidfile.clone(),
            test_state_dir: self.test_state_dir.clone(),
            default_files: self.default_files,
        }
    }

    pub fn config_file(&self) -> Result<Option<PathBuf>, String> {
        let Some(path) = &self.config_file else {
            return Ok(user_config::default_path());
        };
        absolute(path).map(Some).map_err(|error| {
            format!("--config-file={} can't be used: {error}", path.display())
        })
    }
}

pub fn load_config(path: Option<&Path>) -> Result<Arc<UserConfig>, String> {
    let config = path.map_or_else(|| Ok(UserConfig::default()), UserConfig::read);
    config.map(Arc::new).map_err(|error| error.to_string())
}

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error(
        "can't connect to the daemon on {}: {error}{}",
        socket.display(),
        reason.as_deref().map(|reason| format!("\n{reason}")).unwrap_or_default()
    )]
    CannotConnect { socket: PathBuf, error: io::Error, reason: Option<String> },
    #[error("{0}")]
    Failed(String),
}

impl From<String> for LaunchError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteSpawner {
    AsConfigured,
    Ignored,
}

#[derive(Debug)]
pub struct Started {
    pub stream: ToolStream,
    pub is_new: Option<bool>,
}

#[derive(Debug)]
pub enum Connection {
    Running(ToolStream),
    NotRunning(io::Error),
}

#[derive(Debug)]
struct Stopping {
    id: ProcessId,
    process: Option<StoppingProcess>,
}

impl Stopping {
    fn has_ended(&self) -> Result<bool, String> {
        let Some(process) = &self.process else { return Ok(true) };
        process.has_ended().map_err(|error| {
            format!("can't tell whether process {} has ended: {error}", self.id)
        })
    }
}

pub struct Launcher {
    location: Location,
    options: DaemonOptions,
    site_spawner: SiteSpawner,
    warn: Warn,
    pub paths: Paths,
    config_file: Option<PathBuf>,
    pub config: Result<Arc<UserConfig>, String>,
}

impl Launcher {
    pub fn new(
        location: Location,
        options: DaemonOptions,
        site_spawner: SiteSpawner,
        warn: Warn,
    ) -> Result<Self, String> {
        let config_file = location.config_file()?;
        let config = load_config(config_file.as_deref());
        let paths = location.paths(&options)?;
        Ok(Self { location, options, site_spawner, warn, paths, config_file, config })
    }

    pub fn connect(&self) -> Result<Connection, LaunchError> {
        match connect(&self.paths.socket) {
            Ok(stream) => {
                if let Err(error) = &self.config {
                    (self.warn)(&format!(
                        "the daemon that is running keeps its settings, but the next one won't \
                         start until this is fixed:\n{error}"
                    ));
                }
                Ok(Connection::Running(stream))
            }
            Err(error) if is_not_running(&error) => Ok(Connection::NotRunning(error)),
            Err(error) => Err(self.cannot_connect(error, None)),
        }
    }

    pub fn cannot_connect(
        &self,
        error: io::Error,
        reason: Option<String>,
    ) -> LaunchError {
        LaunchError::CannotConnect { socket: self.paths.socket.clone(), error, reason }
    }

    // <llm-prose>
    /// A new daemon exits immediately if another holds the lock, which can happen while
    /// another client is starting one or an old one is shutting down, so we retry.
    // </llm-prose>
    pub fn start(&self) -> Result<Started, LaunchError> {
        let config = &**self.config.as_ref().map_err(Clone::clone)?;
        stop_sharing_handles().map_err(|error| {
            format!("can't keep the daemon from inheriting open files: {error}")
        })?;
        // <llm-prose>
        // The daemon logs all old settings, but we also warn the user here if a setting
        // that restricted what watchy may watch no longer applies.
        // </llm-prose>
        for file in OldFile::find_all() {
            if let Some(message) = file.lost_restriction(config) {
                (self.warn)(&message);
            }
        }
        self.paths.create_dir().map_err(|error| error.to_string())?;
        let deadline = Instant::now() + SPAWN_TIMEOUT;
        let mut retry = FIRST_RETRY;
        let site_spawner = match self.site_spawner {
            SiteSpawner::AsConfigured => config.start_daemon_with.as_deref(),
            SiteSpawner::Ignored => None,
        };
        let daemon_args = &daemon_args(
            &self.location,
            &self.paths,
            &self.options,
            self.config_file.as_deref(),
        );
        if let Some(spawner) = site_spawner {
            // <llm-prose>
            // We don't see errors from a daemon started by `start-daemon-with`, so we
            // check here for a state file that this version can't read because a newer
            // version of watchy wrote it.
            // </llm-prose>
            if !self.options.no_save_state {
                NewerState::check(&self.paths.state_file)
                    .map_err(|error| error.to_string())?;
            }
            run_site_spawner(spawner, daemon_args, deadline)?;
        }
        loop {
            let spawned = match site_spawner {
                Some(_) => Spawned::Started,
                None => spawn_daemon(daemon_args, &self.paths.log, deadline),
            };
            let error = match connect(&self.paths.socket) {
                Ok(stream) => {
                    let is_new =
                        site_spawner.is_none().then(|| spawned == Spawned::Started);
                    return Ok(Started { stream, is_new });
                }
                Err(error) => error,
            };
            let (can_retry, reason) = match spawned {
                Spawned::Started => (true, String::new()),
                Spawned::Locked(reason) => (true, reason),
                Spawned::Failed(reason) => (false, reason),
            };
            if !can_retry || !is_not_running(&error) || Instant::now() >= deadline {
                let reason = match &self.paths.log {
                    LogTarget::File(log) if reason.is_empty() => {
                        format!("The daemon didn't say why. Its log is {}", log.display())
                    }
                    LogTarget::File(_) | LogTarget::Stderr => reason,
                };
                return Err(self.cannot_connect(error, Some(reason)));
            }
            thread::sleep(retry);
            retry = (retry * 2).min(LAST_RETRY);
        }
    }

    // <llm-prose>
    /// Stops only `instance`, and only if it can save its watches for the next daemon.
    /// The daemon checks that during shutdown because asking beforehand could fail or go
    /// stale by the time it stops.
    // </llm-prose>
    pub fn restart(&self, instance: &InstanceId) -> Result<(), LaunchError> {
        let config = self.config.as_ref().map_err(Clone::clone)?;
        config.check_site_spawner()?;
        NewerState::check(&self.paths.state_file).map_err(|error| error.to_string())?;
        self.stop(Some(instance))?;
        self.start().map(drop)
    }

    // <llm-prose>
    /// A daemon holding the lock without listening is starting or stopping, so we retry
    /// until we can tell it to stop or the lock is free.
    // </llm-prose>
    pub fn stop(&self, restarted: Option<&InstanceId>) -> Result<bool, LaunchError> {
        let deadline = Instant::now() + STOP_TIMEOUT;
        let mut retry = FIRST_RETRY;
        let mut was_running = false;
        let mut stopping = None;
        loop {
            if stopping.is_none() {
                match connect(&self.paths.socket) {
                    Ok(stream) => {
                        was_running = true;
                        stopping = self.shut_down(&stream, restarted)?;
                    }
                    Err(error) if is_not_running(&error) => {}
                    Err(error) => return Err(self.cannot_connect(error, None)),
                }
            }
            let told_to_stop = stopping.as_ref().map(|stopping| stopping.id);
            let still_ending = match &stopping {
                Some(stopping) if !stopping.has_ended()? => Some(stopping.id),
                Some(_) | None => None,
            };
            let running = match (still_ending, self.lock_owner()?) {
                (Some(process), _) => Some(process),
                (None, LockOwner::Nobody) => return Ok(was_running),
                (None, LockOwner::Daemon(Some(owner)))
                    if told_to_stop.is_some_and(|stopped| stopped != owner) =>
                {
                    return Ok(true);
                }
                (None, LockOwner::Daemon(owner)) => owner,
            };
            was_running = true;
            if Instant::now() >= deadline {
                let process = in_parentheses(running);
                return Err(LaunchError::Failed(format!(
                    "the daemon{process} is still running after {} seconds",
                    STOP_TIMEOUT.as_secs()
                )));
            }
            thread::sleep(retry);
            retry = (retry * 2).min(LAST_RETRY);
        }
    }

    // <llm-prose>
    /// `Ok(None)` means the daemon didn't answer, most likely because it is already
    /// exiting.
    // </llm-prose>
    fn shut_down(
        &self,
        stream: &ToolStream,
        restarted: Option<&InstanceId>,
    ) -> Result<Option<Stopping>, String> {
        let mut conversation = Conversation::new(stream);
        let Ok(answer) = conversation.exchange(&request("get-pid", &[]), JSON) else {
            return Ok(None);
        };
        let process = answer.get("pid").and_then(Value::as_unsigned);
        let process = process.and_then(|process| u32::try_from(process).ok());
        let process = process.ok_or_else(|| {
            let error = answer.get("error").and_then(Value::as_str);
            error.unwrap_or("the daemon didn't send its process ID").to_owned()
        })?;
        let process = ProcessId(process);
        if let Some(wanted) = restarted
            && conversation.instance_id(JSON)?.as_ref() != Some(wanted)
        {
            return Err(format!(
                "another daemon is running now, as process {process}, so it wasn't stopped"
            ));
        }
        let stopping = Stopping {
            id: process,
            process: StoppingProcess::open(process)
                .inspect_err(|error| {
                    (self.warn)(&format!(
                        "can't tell when process {process} has ended: {error}. If the next \
                         daemon doesn't start, try again"
                    ));
                })
                .ok(),
        };
        let only_if_saved = Value::object([(ONLY_IF_SAVED, Value::Bool(true))]);
        let options = restarted.map(|_| only_if_saved);
        let stop = request("shutdown-server", options.as_slice());
        let answer = conversation.exchange(&stop, JSON).unwrap_or(Value::Null);
        if let Some(error) = answer.get("error").and_then(Value::as_str) {
            return Err(error.to_owned());
        }
        let warning = answer.get("warning").and_then(Value::as_str);
        if let Some(warning) = warning {
            (self.warn)(warning);
        }
        Ok(Some(stopping))
    }

    fn lock_owner(&self) -> Result<LockOwner, String> {
        let lock = lock_path(&self.paths);
        // <llm-prose>
        // `open_and_lock` creates the lock file if it doesn't exist.
        // </llm-prose>
        if fs::symlink_metadata(&lock).is_err_and(|error| is_not_running(&error)) {
            return Ok(LockOwner::Nobody);
        }
        match open_and_lock(&lock) {
            Ok(_) => Ok(LockOwner::Nobody),
            Err(LockError::Held { owner, .. }) => Ok(LockOwner::Daemon(owner)),
            Err(error) => Err(error.to_string()),
        }
    }

    // <llm-prose>
    /// The daemon listens before startup finishes, so connecting alone doesn't mean a
    /// daemon is up.
    // </llm-prose>
    pub fn wait_until_ready(&self, stream: &ToolStream) -> Result<(), String> {
        let answer = Conversation::new(stream).exchange(&request("version", &[]), JSON);
        answer.map(drop).map_err(|error| {
            format!("the daemon has ended, or can't be used: {error}. Try again")
        })
    }

    // <llm-prose>
    /// Fails if the daemon's `/` differs from ours (another container or sandbox), unless
    /// `--socket` is set.
    // </llm-prose>
    pub fn check(&self, stream: &ToolStream) -> Result<(), String> {
        if self.location.socket.is_some() {
            return Ok(());
        }
        let answer =
            Conversation::new(stream).exchange(&request("get-sockname", &[]), JSON)?;
        check_vantage(&answer, &self.paths.socket, self.warn)?;
        let used = answer.get(CONFIG_FIELD);
        let used = used.and_then(Value::as_path);
        if let (Some(used), Some(ours)) = (used, &self.config_file) {
            warn_about_other_settings(&used, ours, self.warn);
        }
        Ok(())
    }
}

fn warn_about_other_settings(used: &Path, ours: &Path, warn: Warn) {
    if used == ours || (!used.exists() && !ours.exists()) {
        return;
    }
    if let (Ok(used), Ok(ours)) = (canonicalize(used), canonicalize(ours))
        && used == ours
    {
        return;
    }
    let ours_as_word = conversions::path(ours);
    let start = [Arg::Is("start"), Arg::Is("--config-file"), Arg::Path(&ours_as_word)];
    let shell = Shell { socket: None, home: None };
    warn(&format!(
        "the daemon has its settings from {}, but for this command they are in {}. To use the \
         second file, run `{}`, and then `{}`. If something else starts your daemon, such as \
         systemd, add the option `--config-file` there",
        used.display(),
        ours.display(),
        shell.watchy(&[Arg::Is("stop")]),
        shell.watchy(&start),
    ));
}
