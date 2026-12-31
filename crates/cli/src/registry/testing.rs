// SPDX-License-Identifier: MPL-2.0

use super::*;
#[cfg(target_os = "linux")]
use crate::clock::Clock;
use crate::{
    environment::Limits,
    paths::LogTarget,
    runtime::{self, Workers},
    session::{Host, Mode},
    system::raise_file_limit,
};
#[cfg(target_os = "linux")]
use std::sync::mpsc as std_mpsc;
use std::{fs, sync::LazyLock, thread, time::Duration};
use tempfile::TempDir;
#[cfg(target_os = "linux")]
use tokio::runtime::{Builder, Runtime};
use watchy::SyncMode;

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

pub(crate) fn wait_until<F: FnMut() -> bool>(what: &str, mut is_done: F) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !is_done() {
        assert!(Instant::now() < deadline, "{what}");
        thread::yield_now();
    }
}

pub(crate) fn start_registry(
    config: Arc<UserConfig>,
    limits: Limits,
    runtime: Handle,
) -> Registry {
    let socket = PathBuf::from("/unused");
    let environment = Arc::new(Environment::new(config, socket, limits));
    Registry::start(environment, &runtime)
}

pub(crate) fn registry_with_config(config: UserConfig) -> Registry {
    start_registry(Arc::new(config), Limits::default(), runtime())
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

impl Drop for MovedAway {
    fn drop(&mut self) {
        fs::rename(&self.to, &self.from).expect("root renamed back");
    }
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
        let registry = start_registry(config, Limits::default(), runtime.clone());
        let root = watch(&registry, &path, &runtime);
        runtime
            .block_on(root.update(SyncMode::Normal, None))
            .expect("the root can be read");
        Self { registry, root, _dir: dir }
    }

    pub(crate) fn host(&self, mode: Mode) -> Host {
        let registry = self.registry.clone();
        let environment = registry.environment.clone();
        Host { environment, registry, log: LogTarget::Stderr, mode }
    }

    pub(crate) fn end_if_idle(&self, now: Instant) -> IdleAnswer {
        let reason = "the test ends it";
        let answer = self.registry.end_if_idle(&self.root, now, reason);
        block(answer)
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
    block(root.update(SyncMode::Normal, None)).expect("the root can be read");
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
