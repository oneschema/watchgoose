// SPDX-License-Identifier: MPL-2.0

use super::{
    IfNotWatched, Registry, RootInUse,
    actor::{IdleAnswer, Message, RegistryActor},
    state_file::{StateFile, StateLock},
};
#[cfg(target_os = "linux")]
use crate::{
    clock::Clock,
    query::Query,
    trigger::{TriggerDefinition, TriggerSpec},
    value::Value,
};
use crate::{
    environment::{Environment, Limits},
    inspect::Inspect,
    logging::{Log, Threshold},
    paths::LogTarget,
    root::Root,
    runtime::{self, Workers},
    server::{ClientList, StopRequest},
    session::{DaemonStart, Host},
    system::raise_file_limit,
    user_config::UserConfig,
};
#[cfg(target_os = "linux")]
use gander::RelPath;
use gander::SyncMode;
#[cfg(target_os = "linux")]
use rustix::{
    fs::{AtFlags, CWD, Timespec, Timestamps, UTIME_NOW, utimensat},
    process::{Resource, Rlimit, getrlimit, setrlimit},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, LazyLock},
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "linux")]
use std::{
    fs::Permissions,
    os::unix::fs::{PermissionsExt, symlink},
    sync::mpsc as std_mpsc,
};
use tempfile::TempDir;
use tokio::runtime::Handle;
#[cfg(target_os = "linux")]
use tokio::{
    runtime::{Builder, Runtime},
    sync::OwnedSemaphorePermit,
};
#[cfg(target_os = "linux")]
use watchgoose_sys::CaseSensitivity;

#[cfg(target_os = "linux")]
pub(crate) fn small_runtime() -> Runtime {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(1).max_blocking_threads(1).enable_all();
    builder.build().expect("the runtime can start")
}

#[cfg(target_os = "linux")]
pub(crate) fn block_pool(runtime: &Runtime) -> std_mpsc::Sender<()> {
    let (starts, has_started) = std_mpsc::channel();
    let (release, released) = std_mpsc::channel::<()>();
    runtime.spawn_blocking(move || {
        starts.send(()).expect("the test waits for this");
        released.recv().expect_err("nothing is sent");
    });
    has_started.recv().expect("the job has started");
    release
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let identity = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
    let mut command = Command::new("git");
    // <llm-prose>
    // Git sets `GIT_DIR` in hooks and during `git rebase --exec`. If tests run from
    // either, they must not modify that repository.
    // </llm-prose>
    for (name, _) in env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }
    command.args(identity).args(args).current_dir(dir);
    command.env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1");
    let output = command.output().expect("git is installed");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?} works: {errors}");
    String::from_utf8(output.stdout).expect("it is UTF-8").trim_end().to_owned()
}

pub(crate) fn runtime() -> Handle {
    static RUNTIME: LazyLock<Handle> = LazyLock::new(|| {
        // <llm-prose>
        // macOS defaults to 256 file descriptors per process, and an event stream's
        // descriptors are released only some time after the stream closes, so tests that
        // watch repeatedly would run out.
        // </llm-prose>
        raise_file_limit().expect("the limit can be raised");
        runtime::start(Workers::One).expect("the runtime can start")
    });
    RUNTIME.clone()
}

pub(crate) fn block<F: Future>(future: F) -> F::Output {
    runtime().block_on(future)
}

pub(crate) fn watched_paths(registry: &Registry) -> Vec<PathBuf> {
    block(registry.paths()).expect("the registry is running")
}

#[cfg(target_os = "linux")]
pub(crate) fn parse_query(entries: &[(&str, Value)]) -> Arc<Query> {
    let spec = entries.iter().map(|(key, value)| ((*key).to_owned(), value.clone()));
    let query = Query::parse(&spec.collect(), CaseSensitivity::Sensitive);
    Arc::new(query.expect("the query is valid"))
}

#[cfg(target_os = "linux")]
pub(crate) fn trigger(name: &str, command: &str) -> Value {
    Value::object([
        ("name", Value::text(name)),
        ("command", Value::Array(vec![Value::text(command)])),
        ("expression", Value::Array(vec![Value::text("false")])),
    ])
}

#[cfg(target_os = "linux")]
pub(crate) fn trigger_spec(root: &Root, name: &str, command: &str) -> TriggerSpec {
    let definition = TriggerDefinition::new(trigger(name, command));
    TriggerSpec::parse(definition, root).expect("the trigger is valid")
}

pub(crate) fn wait_until<F: FnMut() -> bool>(what: &str, mut is_done: F) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !is_done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::yield_now();
    }
}

pub(crate) fn start_registry(
    config: Arc<UserConfig>,
    state_file: Option<PathBuf>,
    limits: Limits,
    runtime: Handle,
) -> Registry {
    let socket = PathBuf::from("/unused");
    let environment = Arc::new(Environment::new(config, socket, limits));
    let registry = Registry::start(environment, &runtime);
    if let Some(state_file) = state_file {
        let save = |actor: &mut RegistryActor| {
            actor.saver.open(StateFile::new(state_file, StateLock::Missing));
        };
        let message = Message::Inspect(Inspect(Box::new(save)));
        registry.messages.send(message).expect("the registry is running");
    }
    registry
}

impl Registry {
    #[cfg(target_os = "linux")]
    pub(crate) fn hold_lookups(&self) -> OwnedSemaphorePermit {
        let all = u32::try_from(self.environment.limits.lookups).expect("it is small");
        let all = self.lookups.clone().try_acquire_many_owned(all);
        all.expect("nobody looks up a path")
    }

    pub(crate) async fn take_saves(&self) -> usize {
        self.inspect(|actor| actor.saver.take_saves()).await
    }
}

pub(crate) fn registry_with_config(config: UserConfig) -> Registry {
    start_registry(Arc::new(config), None, Limits::default(), runtime())
}

// <llm-prose>
/// By default, the root's task doesn't look for changes, though the library still syncs
/// in the background when files change.
// </llm-prose>
pub(crate) struct TestRoot {
    pub(crate) registry: Registry,
    pub(crate) root: Arc<Root>,
    _dir: TempDir,
}

pub(crate) struct MovedAway {
    from: PathBuf,
    to: PathBuf,
}

impl MovedAway {
    pub(crate) fn new(root: &Root) -> Self {
        let from = root.path().to_owned();
        let to = from.with_added_extension("away");
        fs::rename(&from, &to).expect("root renamed");
        block(root.sync_library(SyncMode::Events, None)).expect_err("the root is gone");
        Self { from, to }
    }
}

// <llm-prose>
/// Unlike `MovedAway`, this leaves no file marked as changed afterward. It has no effect
/// for the superuser.
// </llm-prose>
#[cfg(target_os = "linux")]
pub(crate) struct ClosedAbove(PathBuf);

#[cfg(target_os = "linux")]
impl ClosedAbove {
    pub(crate) fn new(root: &Root) -> Self {
        let above = root.path().parent().expect("the root is in a directory");
        let this = Self(above.to_owned());
        this.set_mode(0o000);
        block(root.sync_library(SyncMode::Events, None)).expect_err("it is closed");
        this
    }

    fn set_mode(&self, mode: u32) {
        let permissions = Permissions::from_mode(mode);
        fs::set_permissions(&self.0, permissions).expect("permissions set");
    }
}

#[cfg(target_os = "linux")]
impl Drop for ClosedAbove {
    fn drop(&mut self) {
        self.set_mode(0o700);
    }
}

impl Drop for MovedAway {
    fn drop(&mut self) {
        fs::rename(&self.to, &self.from).expect("root renamed back");
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct ReplacedAbove {
    above: PathBuf,
    away: PathBuf,
}

#[cfg(target_os = "linux")]
impl ReplacedAbove {
    pub(crate) fn new(root: &Root) -> Self {
        let above = root.path().parent().expect("the root is in a directory").to_owned();
        let away = above.with_added_extension("away");
        fs::rename(&above, &away).expect("directory renamed");
        fs::create_dir_all(away.join("new/root")).expect("directories created");
        symlink(away.join("new"), &above).expect("symlink created");
        Self { above, away }
    }
}

#[cfg(target_os = "linux")]
impl Drop for ReplacedAbove {
    fn drop(&mut self) {
        fs::remove_file(&self.above).expect("symlink removed");
        fs::rename(&self.away, &self.above).expect("directory renamed back");
    }
}

#[cfg(target_os = "linux")]
struct NoMoreFiles(Rlimit);

#[cfg(target_os = "linux")]
impl NoMoreFiles {
    fn new() -> Self {
        let limits = getrlimit(Resource::Nofile);
        // <llm-prose>
        // The runtime already uses descriptors below 4, and a lower limit would make
        // duplicating a descriptor fail with a different error.
        // </llm-prose>
        setrlimit(Resource::Nofile, Rlimit { current: Some(4), ..limits })
            .expect("limit lowered");
        Self(limits)
    }
}

#[cfg(target_os = "linux")]
impl Drop for NoMoreFiles {
    fn drop(&mut self) {
        setrlimit(Resource::Nofile, self.0).expect("limit raised");
    }
}

// <llm-prose>
/// Leaves neither `from` nor `to` in the newest view, and creates the files `one` and
/// `two` in the root.
// </llm-prose>
#[cfg(target_os = "linux")]
pub(crate) fn rename_during_failing_sync(root: &Arc<Root>, from: &str, to: &str) {
    rename_with_gates(root, from, to, ["one", "two"]);
    let view = root.view_for_test();
    let is_known = |name: &str| {
        let path = RelPath::new(name.as_bytes()).expect("path is valid");
        view.file(&path).is_some_and(|file| file.exists())
    };
    assert_eq!([from, to, "two"].map(is_known), [false, false, true]);
}

// <llm-prose>
/// Renames `from` to `to` during a failing sync. `from` must be directly in the root, and
/// `one` and `two` must never have been used.
///
/// 1. The first sync stops at `one` while we touch `from` to generate an event and create
///    `two`.
/// 2. The second sync lists the root and stops at `two`, and we rename `from`.
/// 3. The second sync doesn't find `from` and tries to list the root again, which fails
///    because the process can't open more files.
// </llm-prose>
#[cfg(target_os = "linux")]
pub(crate) fn rename_with_gates(
    root: &Arc<Root>,
    from: &str,
    to: &str,
    [one, two]: [&str; 2],
) {
    let at = |name: &str| root.path().join(name);
    let sync = || {
        let root = root.clone();
        let sync = async move { root.sync_library(SyncMode::Events, None).await };
        runtime().spawn(sync)
    };
    let held = root.hold_syncs();
    fs::write(at(one), "").expect("file written");
    let first = sync();
    held.wait_for_sync();
    let now = Timespec { tv_sec: 0, tv_nsec: UTIME_NOW };
    let now = Timestamps { last_access: now, last_modification: now };
    utimensat(CWD, at(from), &now, AtFlags::SYMLINK_NOFOLLOW).expect("times set");
    fs::write(at(two), "").expect("file written");
    let second = sync();
    held.wait_for_next_sync();
    fs::rename(at(from), at(to)).expect("file renamed");
    let no_files = NoMoreFiles::new();
    drop(held);
    let (_, second) = block(async { (first.await, second.await) });
    drop(no_files);
    let second = second.expect("the sync doesn't panic");
    let error = second.map(drop).expect_err("the root can't be listed again");
    assert!(error.to_string().contains("Too many open files"), "{error}");
}

pub(crate) fn watch_quietly(
    registry: &Registry,
    path: &Path,
    runtime: &Handle,
) -> Arc<Root> {
    let actor = runtime.block_on(registry.open(path, Arc::default()));
    let mut actor = actor.expect("the root can be watched");
    actor.keep_quiet();
    let root = runtime.block_on(registry.add(actor));
    Arc::clone(&root.expect("the registry is running").root)
}

impl TestRoot {
    pub(crate) fn new() -> Self {
        Self::with_config("{}")
    }

    pub(crate) fn with_config(config: &str) -> Self {
        Self::on_runtime(config, runtime())
    }

    pub(crate) fn on_runtime(config: &str, runtime: Handle) -> Self {
        Self::start(config, runtime, watch_quietly)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn looking_for_changes(config: &str) -> Self {
        Self::start(config, runtime(), |registry, path, runtime| {
            let root = registry.resolve(path, IfNotWatched::Watch);
            let root = runtime.block_on(root).expect("the root can be watched");
            Arc::clone(&root)
        })
    }

    fn start<F>(config: &str, runtime: Handle, watch: F) -> Self
    where
        F: FnOnce(&Registry, &Path, &Handle) -> Arc<Root>,
    {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().canonicalize().expect("directory exists").join("root");
        fs::create_dir(&path).expect("directory created");
        if config != "{}" {
            let file = path.join(".watchmanconfig");
            fs::write(file, config).expect("file written");
        }
        let config = Arc::new(UserConfig::default());
        let registry = start_registry(config, None, Limits::default(), runtime.clone());
        let root = watch(&registry, &path, &runtime);
        runtime.block_on(root.sync_fully(None)).expect("the root can be read");
        Self { registry, root, _dir: dir }
    }

    pub(crate) fn host(&self) -> Host {
        let registry = self.registry.clone();
        Host {
            environment: registry.environment.clone(),
            registry,
            log: Log::start(&runtime(), Threshold::Off),
            log_target: LogTarget::Stderr,
            stop: StopRequest::new().0,
            clients: ClientList::new().0,
            start: DaemonStart::now(),
        }
    }

    pub(crate) fn end_if_idle(&self, now: Instant) -> IdleAnswer {
        let subscribers = block(self.root.inspect(|actor| actor.subscribers()));
        let reason = "the test ends it";
        let answer = self.registry.end_if_idle(&self.root, subscribers, now, reason);
        block(answer)
    }

    // <llm-prose>
    /// Linking the file outside the root makes queries report it for about two seconds
    /// after each write, even if it looks unchanged.
    // </llm-prose>
    #[cfg(target_os = "linux")]
    pub(crate) fn create_linked(&self, name: &str) {
        let file = self.root.path().join(name);
        fs::write(&file, "").expect("file written");
        let above = self.root.path().parent().expect("the root is in a directory");
        fs::hard_link(&file, above.join(name)).expect("link created");
        block(self.root.sync_fully(None)).expect("the root can be read");
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn has_doubt(&self, name: &str) -> bool {
        let path = RelPath::new(name.as_bytes()).expect("path is valid");
        let view = self.root.view_for_test();
        view.file(&path).expect("the file is there").has_doubt()
    }

    pub(crate) fn begin_command(&self) -> RootInUse {
        let root = block(self.registry.resolve(self.root.path(), IfNotWatched::Fail));
        root.expect("the root is watched")
    }
}

// <llm-prose>
/// Writes to `dir/file` so the kernel drops the event, leaving the library aware of the
/// loss without having crawled yet. Returns the clock from before the write.
// </llm-prose>
#[cfg(target_os = "linux")]
pub(crate) fn write_unnoticed(root: &Root) -> Clock {
    let limit = fs::read_to_string("/proc/sys/fs/inotify/max_queued_events");
    let limit = limit.expect("the limit is known");
    let limit: usize = limit.trim().parse().expect("the limit is a number");
    let dir = root.path().join("dir");
    let file = dir.join("file");
    fs::create_dir_all(&dir).expect("directory created");
    fs::write(&file, "").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let before = root.latest_clock();
    let loss = || root.view_for_test().last_loss().map(|loss| loss.noticed);
    let earlier = loss();
    let held = root.hold_syncs();
    // <llm-prose>
    // A sync stops only for a name new to the library.
    // </llm-prose>
    let new = root.path().join(format!("after-{before}"));
    fs::write(new, "").expect("file written");
    held.wait_for_sync();
    // <llm-prose>
    // Each iteration generates at least two events, filling the queue so the kernel drops
    // the event for the write below.
    // </llm-prose>
    let other = root.path().join("other");
    for _ in 0..=limit / 2 {
        fs::write(&other, "").expect("file written");
        fs::remove_file(&other).expect("file removed");
    }
    fs::write(&file, "not-empty").expect("file written");
    drop(held);
    while loss() == earlier {
        thread::yield_now();
    }
    before
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        block(self.registry.shut_down());
    }
}
