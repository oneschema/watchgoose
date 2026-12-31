// SPDX-License-Identifier: MPL-2.0

#[cfg(target_os = "linux")]
use super::inotify;
use super::{
    Examination, LookLimits,
    facts::{
        Daemon, DaemonProcess, Facts, Inotify, Known, OtherDaemon, Project, Root,
        why_unfinished,
    },
    programs::Programs,
};
#[cfg(target_os = "linux")]
use crate::system::peer_of;
use crate::{
    bser,
    build::{VERSION as PROGRAM_VERSION, find_program_modified},
    config::{RootConfig, Settings, unknown_settings},
    conversation::{BSER, Conversation, ConversationError, JSON, request},
    lock::LockOwner,
    old_config::OldFile,
    paths::Paths,
    pdu::ReadError,
    registry::SavedPaths,
    runtime::blocking,
    status::config::{daemon_config, project_config},
    system::{
        DirectoryState, ToolStream, check_vantage, connect, directory_state,
        is_not_running, lock_owner, lock_path,
    },
    utf8::AcceptedStrings,
    value::Value,
};
use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use tokio::{join, task::JoinSet, time::timeout};
use watchy::{ProjectConfig, wire::Wire};
use watchy_types::{
    daemon_status::DaemonStatus,
    hello::{HelloAnswer, Incompatible, OtherProgram, RequestOptions},
    paths::PathBytes,
    root_status::RootState,
    units::ProcessId,
    version::ProtocolVersion,
};

const PAUSE: Duration = Duration::from_millis(20);

// <llm-prose>
/// Blocking tasks can't be canceled, so `look` keeps running after `limit` expires.
// </llm-prose>
pub async fn within<T, F>(limit: Duration, look: F) -> Known<T>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let looked = timeout(limit, blocking(look)).await;
    looked.map_err(|_| format!("it took more than {} seconds", limit.as_secs()))
}

pub async fn facts(examination: &Examination) -> Facts {
    let Examination { paths, config, system_root, limits, .. } = examination;
    let answer = within(limits.daemon, {
        let examination = examination.clone();
        move || ask_daemon(&examination)
    });
    let daemon = match answer.await {
        Ok(daemon) => daemon,
        Err(_) => {
            let lock = lock_path(paths);
            unanswering(*limits, move || lock_owner(&lock)).await
        }
    };
    let state_dir = paths.state_file.parent().unwrap_or(&paths.state_file).to_owned();
    let saved_watches = within(limits.files, {
        let state_file = paths.state_file.clone();
        move || SavedPaths::read(&state_file)
    });
    let saved_watches = saved_watches.await.flatten();
    let (
        program_modified,
        old_files,
        state_directory,
        programs,
        other_daemons,
        inotify,
        roots,
    ) = join!(
        within(limits.files, || {
            find_program_modified().map_err(|error| error.to_string())
        }),
        within(limits.files, OldFile::find_all),
        look_at_directory(state_dir, *limits),
        within(limits.programs, || Programs::find().map_err(|error| error.to_string())),
        list_other_daemons(system_root, &paths.socket, daemon.process().id, *limits),
        look_at_inotify(system_root, *limits),
        look_at_roots(&daemon, &saved_watches, *limits),
    );
    let user = match config {
        Ok(Ok(config)) => config.clone(),
        Ok(Err(_)) | Err(_) => Arc::default(),
    };
    let lost_restriction =
        old_files.map(|files| files.iter().find_map(|file| file.lost_restriction(&user)));
    let site_spawner = within(limits.files, move || user.check_site_spawner());
    let site_spawner = site_spawner.await;
    let config = config
        .clone()
        .map(|config| config.map(|config| daemon_config(&config, AcceptedStrings::Any)));
    Facts {
        program_modified: program_modified.flatten(),
        program_version: PROGRAM_VERSION,
        daemon,
        other_daemons,
        state_directory,
        saved_watches,
        inotify,
        programs: programs.flatten(),
        config,
        site_spawner,
        lost_restriction,
        roots,
    }
}

// --- The daemon ---

fn silent(paths: &Paths, why: String) -> Daemon {
    Daemon::silent(why, lock_owner(&lock_path(paths)))
}

// <llm-prose>
/// The lock file can be on the same file system that kept the daemon from answering.
// </llm-prose>
async fn unanswering<F>(limits: LookLimits, find_owner: F) -> Daemon
where
    F: FnOnce() -> LockOwner + Send + 'static,
{
    let owner = within(limits.files, find_owner).await.unwrap_or(LockOwner::Nobody);
    let seconds = limits.daemon.as_secs();
    Daemon::silent(format!("it didn't answer within {seconds} seconds"), owner)
}

// <llm-prose>
/// While starting or shutting down, a daemon holds the lock without listening, so we
/// retry.
// </llm-prose>
fn ask_daemon(examination: &Examination) -> Daemon {
    let deadline = Instant::now() + examination.limits.unfinished;
    loop {
        let daemon = try_daemon(examination);
        let Daemon::NotListening(_) = daemon else { return daemon };
        if Instant::now() >= deadline {
            return daemon;
        }
        thread::sleep(PAUSE);
    }
}

fn try_daemon(examination: &Examination) -> Daemon {
    let paths = &examination.paths;
    match connect(&paths.socket) {
        Ok(stream) => ask_running_daemon(&stream, examination)
            .unwrap_or_else(|error| silent(paths, error.to_string())),
        Err(error) if is_not_running(&error) => match lock_owner(&lock_path(paths)) {
            LockOwner::Daemon(owner) => Daemon::NotListening(owner),
            LockOwner::Nobody => Daemon::NotRunning,
        },
        Err(error) => Daemon::CantConnect(error.to_string()),
    }
}

fn ask_running_daemon(
    stream: &ToolStream,
    examination: &Examination,
) -> Result<Daemon, ConversationError> {
    let paths = &examination.paths;
    let mut conversation = Conversation::new(stream);
    if !examination.names_socket {
        let answer = conversation.exchange(&request("get-sockname", &[]), JSON)?;
        if check_vantage(&answer, &paths.socket, |_| {}).is_err() {
            return Ok(Daemon::SeesOtherFiles);
        }
    }
    let mut process = look_at_process(stream, &examination.spawn_args);

    let answer = conversation.exchange(&request("watchy-hello", &[]), BSER)?;
    if let Some(error) = answer.get("error").and_then(Value::as_str) {
        return Ok(match OtherProgram::from_hello_error(error) {
            Some(OtherProgram { answer }) => {
                Daemon::OtherProgram { socket: paths.socket.clone(), answer }
            }
            None => silent(paths, error.to_owned()),
        });
    }
    let Ok(hello) = bser::from_value::<HelloAnswer>(&answer) else {
        let program_version = PROGRAM_VERSION.to_owned();
        let error =
            Incompatible::UnreadableAnswer { program_version, daemon_version: None };
        return Ok(Daemon::Incompatible { error, process, program_modified: None });
    };
    process.instance_id = Some(hello.instance_id.clone());
    match Incompatible::pick_version(PROGRAM_VERSION, &hello) {
        Ok(version) => {
            ask_for_status(&mut conversation, examination, version, hello, process)
        }
        Err(error) => {
            let program_modified = hello.program_modified;
            Ok(Daemon::Incompatible { error, process, program_modified })
        }
    }
}

fn ask_for_status(
    conversation: &mut Conversation<'_>,
    examination: &Examination,
    version: ProtocolVersion,
    hello: HelloAnswer,
    process: DaemonProcess,
) -> Result<Daemon, ConversationError> {
    let unreadable = Incompatible::UnreadableAnswer {
        program_version: PROGRAM_VERSION.to_owned(),
        daemon_version: Some(hello.daemon_version),
    };
    let program_modified = hello.program_modified;
    let options = bser::to_value(&RequestOptions::from(version));
    let options = options.expect("the options fit into a message");
    let status_request = request("daemon-status", &[options]);
    let deadline = Instant::now() + examination.limits.unfinished;
    loop {
        let answer = match conversation.exchange(&status_request, BSER) {
            Err(ConversationError::Receive(ReadError::Json(_) | ReadError::Bser(_))) => {
                let error = unreadable;
                return Ok(Daemon::Incompatible { error, process, program_modified });
            }
            answer => answer?,
        };
        if let Some(error) = answer.get("error").and_then(Value::as_str) {
            return Ok(silent(&examination.paths, error.to_owned()));
        }
        let Ok(status) = bser::from_value::<DaemonStatus>(&answer) else {
            let error = unreadable;
            return Ok(Daemon::Incompatible { error, process, program_modified });
        };
        let is_finished =
            status.roots.iter().all(|root| why_unfinished(&root.state).is_none());
        if is_finished || Instant::now() >= deadline {
            let warning = answer.get("warning");
            let save_warning = warning.and_then(Value::as_str).map(str::to_owned);
            let status = Box::new(status);
            return Ok(Daemon::Running { status, process, save_warning });
        }
        thread::sleep(PAUSE);
    }
}

// <llm-prose>
/// A PID reported by the daemon could be from another PID namespace.
// </llm-prose>
#[cfg(target_os = "linux")]
fn look_at_process(stream: &ToolStream, spawn_args: &[OsString]) -> DaemonProcess {
    let peer = peer_of(stream).ok().and_then(|peer| peer.pid);
    peer.map_or_else(DaemonProcess::default, |id| DaemonProcess::look(id, spawn_args))
}

#[cfg(not(target_os = "linux"))]
fn look_at_process(_stream: &ToolStream, _spawn_args: &[OsString]) -> DaemonProcess {
    DaemonProcess::default()
}

#[cfg(target_os = "linux")]
async fn list_other_daemons(
    system_root: &Path,
    socket: &Path,
    own: Option<ProcessId>,
    limits: LookLimits,
) -> Option<Known<Vec<OtherDaemon>>> {
    let system_root = system_root.to_owned();
    let socket = socket.to_owned();
    let list = move || OtherDaemon::list(&system_root, own, &socket);
    let daemons = within(limits.programs, list).await;
    Some(daemons.and_then(|daemons| daemons.map_err(|error| error.to_string())))
}

#[cfg(not(target_os = "linux"))]
async fn list_other_daemons(
    _system_root: &Path,
    _socket: &Path,
    _own: Option<ProcessId>,
    _limits: LookLimits,
) -> Option<Known<Vec<OtherDaemon>>> {
    None
}

// --- Files and limits ---

async fn look_at_directory(
    directory: PathBuf,
    limits: LookLimits,
) -> Option<Known<DirectoryState>> {
    let state = within(limits.files, move || directory_state(&directory)).await;
    match state {
        Ok(None) => None,
        Ok(Some(state)) => Some(state.map_err(|error| error.to_string())),
        Err(why) => Some(Err(why)),
    }
}

#[cfg(target_os = "linux")]
async fn look_at_inotify(system_root: &Path, limits: LookLimits) -> Option<Inotify> {
    let system_root = system_root.to_owned();
    let looked = within(limits.programs, move || inotify::look(&system_root)).await;
    Some(looked.unwrap_or_else(|why| Inotify {
        is_host_limit: false,
        watches: Err(why.clone()),
        instances: Err(why),
    }))
}

#[cfg(not(target_os = "linux"))]
async fn look_at_inotify(_system_root: &Path, _limits: LookLimits) -> Option<Inotify> {
    None
}

// --- Watched directories ---

async fn look_at_roots(
    daemon: &Daemon,
    saved: &Known<SavedPaths>,
    limits: LookLimits,
) -> Vec<Root> {
    let roots = daemon.roots();
    let mut known: Vec<(PathBytes, Option<RootState>)> =
        roots.iter().map(|root| (root.path.clone(), Some(root.state.clone()))).collect();
    // <llm-prose>
    // If the daemon can't save, the state file may still list watches that have ended.
    // </llm-prose>
    if let Ok(saved) = saved
        && daemon.save_warning().is_none()
    {
        let paths = saved.as_slice().iter().map(|saved| &saved.path);
        let missing = paths.filter(|path| roots.iter().all(|root| root.path != **path));
        known.extend(missing.map(|path| (path.clone(), None)));
    }
    let mut looks = JoinSet::new();
    for (index, (path, state)) in known.into_iter().enumerate() {
        looks.spawn(async move { (index, look_at_root(path, state, limits).await) });
    }
    let mut roots = looks.join_all().await;
    roots.sort_by_key(|(index, _)| *index);
    roots.into_iter().map(|(_, root)| root).collect()
}

async fn look_at_root(
    path: PathBytes,
    state: Option<RootState>,
    limits: LookLimits,
) -> Root {
    let Ok(directory) = PathBuf::from_message(path.clone()) else {
        let unknown = "its path can't be used on this system".to_owned();
        return Root { path, state, opened: Err(unknown.clone()), project: Err(unknown) };
    };
    let open = {
        let directory = directory.clone();
        move || fs::read_dir(directory).map(drop).map_err(|error| error.to_string())
    };
    let opened = within(limits.files, open).await;
    // <llm-prose>
    // If opening the directory timed out, reading inside it would probably time out too
    // and tie up another thread.
    // </llm-prose>
    let project = match &opened {
        Ok(_) => within(limits.files, move || read_project(&directory)).await,
        Err(reason) => Err(reason.clone()),
    };
    Root { path, state, opened, project }
}

// <llm-prose>
/// We compare only the project's settings, so default user settings are enough.
// </llm-prose>
fn read_project(directory: &Path) -> Result<Project, String> {
    let project = ProjectConfig::read(directory).map_err(|error| error.to_string())?;
    let mistake = project.mistakes.first().map(ToString::to_string);
    let config = RootConfig::new(directory, project, Arc::default());
    let config = config.map_err(|error| error.error.to_string())?;
    let settings = Settings::new(&config).map_err(|error| error.to_string())?;
    Ok(Project {
        unknown_settings: unknown_settings(&config.file),
        mistake,
        settings: project_config(&config, &settings),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{self, Workers};
    #[cfg(target_os = "linux")]
    use crate::{
        paths::PathOptions,
        registry::testing::{block_pool, small_runtime},
    };
    use std::sync::mpsc;

    // <llm-prose>
    // No blocking task can finish here, so any fact that comes back known bypassed
    // `within`.
    // </llm-prose>
    #[cfg(target_os = "linux")]
    #[test]
    fn every_look_has_a_limit() {
        let dir = tempfile::tempdir().expect("directory created");
        let options = PathOptions {
            test_state_dir: Some(dir.path().to_owned()),
            ..PathOptions::default()
        };
        let limits = LookLimits {
            files: Duration::ZERO,
            daemon: Duration::ZERO,
            unfinished: Duration::ZERO,
            programs: Duration::ZERO,
        };
        let examination = Examination {
            system_root: dir.path().to_owned(),
            paths: options.find().expect("the paths are valid"),
            config: Err("it hangs".to_owned()),
            names_socket: false,
            spawn_args: Vec::new(),
            limits,
        };
        let runtime = small_runtime();
        let release = block_pool(&runtime);
        let facts = runtime.block_on(facts(&examination));
        let path = PathBytes(b"/".to_vec());
        let root = runtime.block_on(look_at_root(path, None, limits));
        drop(release);

        let Facts {
            program_modified,
            program_version: _,
            daemon,
            other_daemons,
            state_directory,
            saved_watches,
            inotify,
            programs,
            config: _,
            site_spawner,
            lost_restriction,
            roots,
        } = facts;
        let Inotify { is_host_limit: _, watches, instances } =
            inotify.expect("Linux has these limits");
        let Root { path: _, state: _, opened, project } = root;
        let is_known = [
            ("program_modified", program_modified.is_ok()),
            ("other_daemons", other_daemons.expect("Linux lists them").is_ok()),
            ("state_directory", state_directory.expect("it isn't missing").is_ok()),
            ("saved_watches", saved_watches.is_ok()),
            ("watches", watches.is_ok()),
            ("instances", instances.is_ok()),
            ("programs", programs.is_ok()),
            ("site_spawner", site_spawner.is_ok()),
            ("lost_restriction", lost_restriction.is_ok()),
            ("opened", opened.is_ok()),
            ("project", project.is_ok()),
        ];
        let known = is_known.iter().filter(|(_, is_known)| *is_known);
        assert_eq!(known.collect::<Vec<_>>(), Vec::<&(&str, bool)>::new());
        let Daemon::Silent { why: _, process: None } = daemon else {
            panic!("nobody could ask the daemon: {daemon:?}")
        };
        assert_eq!(roots.len(), 0, "the list of roots couldn't be read");
    }

    #[test]
    fn nothing_waits_longer_than_its_limit() {
        let runtime = runtime::start(Workers::One).expect("the runtime can start");
        let (release, released) = mpsc::channel::<()>();
        let hangs = within(Duration::ZERO, move || released.recv());
        let why = runtime.block_on(hangs).expect_err("the sender doesn't send");
        assert_eq!(why, "it took more than 0 seconds");
        drop(release);
    }

    #[test]
    fn a_lock_file_that_cant_be_read_doesnt_hold_up_the_doctor() {
        let runtime = runtime::start(Workers::One).expect("the runtime can start");
        let (release, released) = mpsc::channel::<()>();
        let hangs = move || {
            let _ = released.recv_timeout(Duration::from_secs(10));
            LockOwner::Daemon(Some(ProcessId(1)))
        };
        let limits = LookLimits { files: Duration::ZERO, ..LookLimits::default() };
        let daemon = runtime.block_on(unanswering(limits, hangs));
        let Daemon::Silent { why, process } = daemon else {
            panic!("the daemon didn't answer: {daemon:?}")
        };
        assert_eq!(why, "it didn't answer within 5 seconds");
        assert_eq!(process, None, "it doesn't wait for the lock file");
        drop(release);
    }
}
