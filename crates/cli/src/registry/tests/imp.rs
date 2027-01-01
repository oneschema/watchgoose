// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser,
    environment::Limits,
    events::{EventSender, SessionEvent},
    names::SubscriptionName,
    registry::{
        IfNotWatched, Project, Registry, Resolved,
        actor::{IdleAnswer, Message, Subscribers},
        imp::PROJECT_FILES,
        state_file::{ENCODING, FORMAT, FORMAT_FIELD, ReadStateFile, StateLock},
        testing::{
            TestRoot, block, registry_with_config, runtime, start_registry, trigger,
            wait_until, watch_quietly, watched_paths,
        },
    },
    root::{Root, RootEvent, TimeLimit},
    sync_gate::SyncGate,
    user_config::UserConfig,
    value::Value,
};
use gander::{EndReason, RelPath, SyncMode, mailbox::mailbox};
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    sync::{Arc, mpsc as std_mpsc},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    runtime::Builder,
    sync::oneshot,
    task::{JoinSet, yield_now},
    time::timeout,
};

pub(in crate::registry) fn registry(state_file: &Path) -> Registry {
    let config = Arc::new(UserConfig::default());
    let state_file = Some(state_file.to_owned());
    start_registry(config, state_file, Limits::default(), runtime())
}

pub(super) fn read_state_file(state_file: &Path) -> ReadStateFile {
    let read = ReadStateFile::new(state_file.to_owned(), StateLock::Missing);
    read.expect("the format is known")
}

pub(super) fn load(state_file: &Path) -> Registry {
    let registry = registry_with_config(UserConfig::default());
    block(async {
        registry.load(read_state_file(state_file)).await;
        for path in registry.paths().await.expect("the registry is running") {
            registry.find(&path).await.expect("the registry is running");
        }
        registry.retry_save().await;
    });
    registry
}

pub(in crate::registry) fn state(entries: Vec<Value>) -> Value {
    Value::object([
        (FORMAT_FIELD, Value::Int(FORMAT)),
        ("watched", Value::Array(entries)),
    ])
}

pub(in crate::registry) fn state_entry(path: &Path, triggers: Vec<Value>) -> Value {
    Value::object([("path", Value::path(path)), ("triggers", Value::Array(triggers))])
}

pub(super) fn write_state(state_file: &Path, state: &Value) {
    let contents = bser::encode(state, ENCODING);
    fs::write(state_file, contents).expect("file written");
}

pub(in crate::registry) fn read_state(state_file: &Path) -> Value {
    let bytes = fs::read(state_file).expect("the state was saved");
    bser::read_file(&bytes).expect("the state is BSER")
}

pub(super) struct SavedWatch {
    pub(super) root: PathBuf,
    pub(super) state_file: PathBuf,
    pub(super) contents: Value,
    _dir: TempDir,
}

impl SavedWatch {
    pub(super) fn new() -> Self {
        let temp = tempfile::tempdir().expect("directory created");
        let dir = temp.path().canonicalize().expect("directory exists");
        let root = dir.join("root");
        fs::create_dir(&root).expect("directory created");
        let contents = state(vec![state_entry(&root, vec![trigger("t", "true")])]);
        let state_file = dir.join("state");
        write_state(&state_file, &contents);
        Self { root, state_file, contents, _dir: temp }
    }

    pub(super) fn is_saved(&self) -> bool {
        read_state(&self.state_file).is_same_as(&self.contents)
    }
}

#[test]
fn a_watch_that_ends_with_the_daemon_gives_no_reason() {
    let dir = TempDir::new().expect("directory created");
    let one = TempDir::new().expect("directory created");
    let two = TempDir::new().expect("directory created");
    let registry = registry(&dir.path().join("state"));
    let watch = |path| block(registry.resolve(path, IfNotWatched::Watch));
    let first = watch(one.path()).expect("the root is watched");
    let second = watch(two.path()).expect("the root is watched");
    block(registry.end_watch(&first, "watch-del")).expect("the registry is running");
    let reason = "watch-del".to_owned();
    assert_eq!(block(first.end_for_program()), Some(EndReason::ByDaemon { reason }));
    block(registry.shut_down());
    assert_eq!(block(second.end_for_program()), None);
}

#[test]
fn the_user_can_limit_which_directories_are_watched() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    for path in ["repo/.git", "repo/src", "other"] {
        fs::create_dir_all(dir.join(path)).expect("directories created");
    }
    fs::write(dir.join("other/.watchmanconfig"), "{}").expect("file written");
    let registry = registry_with_config(UserConfig {
        path: Some("/config.toml".into()),
        only_watch_directories_with: Some(vec![".jj".into(), ".git".into()]),
        ..UserConfig::default()
    });
    let watch = |path| block(registry.resolve(&dir.join(path), IfNotWatched::Watch));
    watch("repo").expect("it has `.git`");
    let project =
        block(registry.resolve_project(&dir.join("repo/src"), IfNotWatched::Watch));
    assert_eq!(project.expect("it is in a project").root.path(), dir.join("repo"));
    let refused = "none of `.jj`, `.git`. The setting `only-watch-directories-with` in \
                   /config.toml only allows";
    for path in ["repo/src", "other"] {
        let error = watch(path).expect_err("it has neither").to_string();
        let expected = format!("{} has {refused}", dir.join(path).display());
        assert!(error.contains(&expected), "{error}");
    }
    let error = block(registry.resolve_project(&dir.join("other"), IfNotWatched::Watch));
    let error = error.expect_err("it has neither").to_string();
    assert!(error.contains(refused), "{error}");
    block(registry.shut_down());
}

#[test]
fn a_project_doesnt_contain_what_it_ignores() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    for path in ["outer/repo/.git", "outer/repo/src", "outer/repo/skip/deep"] {
        fs::create_dir_all(dir.join(path)).expect("directories created");
    }
    for name in ["objects", "refs"] {
        fs::create_dir(dir.join("outer/repo/.git").join(name))
            .expect("directory created");
    }
    let ignores_skip = r#"{"ignore_dirs": ["skip"]}"#;
    let config = dir.join("outer/repo/.watchmanconfig");
    fs::write(&config, ignores_skip).expect("file written");
    let registry = registry_with_config(UserConfig::default());
    let watch = |path| {
        let root = block(registry.resolve(&dir.join(path), IfNotWatched::Watch));
        root.expect("the root can be watched")
    };
    let project_of = |path| {
        let before = watched_paths(&registry);
        let path = dir.join(path);
        let project = block(registry.resolve_project(&path, IfNotWatched::Watch));
        let Project { root, relative_path } = project.expect("the directory exists");
        if !before.iter().any(|path| path == root.path()) {
            block(registry.end_watch(&root, "the test ends it"))
                .expect("the registry is running");
        }
        let root = root.path().strip_prefix(&dir).expect("it is in the test's directory");
        (root.to_owned(), relative_path)
    };
    let project = |root: &str, path: &str| (PathBuf::from(root), PathBuf::from(path));

    let own = project("outer/repo/skip/deep", "");
    assert_eq!(project_of("outer/repo/skip/deep"), own, "no watch");
    assert_eq!(project_of("outer/repo/src"), project("outer/repo", "src"));

    let _repo = watch("outer/repo");
    assert_eq!(project_of("outer/repo/skip/deep"), own, "ignored by the watch");
    assert_eq!(project_of("outer/repo/src"), project("outer/repo", "src"));
    assert_eq!(
        project_of("outer/repo/.git/refs/../objects/.."),
        project("outer/repo", ".git")
    );

    fs::write(&config, "{}").expect("file written");
    assert_eq!(project_of("outer/repo/skip/deep"), own, "the watch has the old rules");
    fs::write(&config, ignores_skip).expect("file written");

    let _skip = watch("outer/repo/skip");
    let in_skip = project("outer/repo/skip", "deep");
    assert_eq!(project_of("outer/repo/skip/deep"), in_skip, "a watch inside");

    let _outer = watch("outer");
    let in_outer = project("outer", "repo/skip/deep");
    assert_eq!(project_of("outer/repo/skip/deep"), in_outer, "a watch outside");
    block(registry.shut_down());
}

// <llm-prose>
// After picking `project`, `resolve_project` blocks on `.watchgoose-test-stuck` before
// reading the config and opening the watch.
// </llm-prose>
#[test]
fn a_project_that_ignores_the_directory_by_the_time_it_is_watched_isnt_used() {
    let ignores_sub = r#"{"ignore_dirs": ["sub"]}"#;
    for is_watched_by_another in [false, true] {
        let dir = tempfile::tempdir().expect("directory created");
        let root = dir.path().canonicalize().expect("directory exists").join("project");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).expect("directories created");
        let config = root.join(".watchmanconfig");
        fs::write(&config, "{}").expect("file written");
        let fifo = root.join(".watchgoose-test-stuck");
        mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR).expect("FIFO created");
        let registry = registry_with_config(UserConfig::default());
        let project = runtime().spawn({
            let registry = registry.clone();
            let sub = sub.clone();
            async move { registry.resolve_project(&sub, IfNotWatched::Watch).await }
        });
        let held = open(&fifo, OFlags::WRONLY, Mode::empty()).expect("FIFO opened");
        fs::remove_file(&fifo).expect("FIFO removed");
        fs::write(&config, ignores_sub).expect("file written");
        let other = is_watched_by_another.then(|| {
            let other = block(registry.resolve(&root, IfNotWatched::Watch));
            fs::write(&config, "{}").expect("file written");
            other.expect("the root can be watched")
        });
        drop(held);
        let project = block(project).expect("the task ran");
        let Project { root, relative_path } = project.expect("the directory exists");
        assert_eq!(root.path(), sub, "{is_watched_by_another}");
        assert_eq!(relative_path, Path::new(""));
        drop(other);
        block(registry.shut_down());
    }
}

#[test]
fn a_watch_that_was_found_and_then_deleted_isnt_started_again() {
    let dir = tempfile::tempdir().expect("directory created");
    let top = dir.path().canonicalize().expect("directory exists");
    let project = top.join("project");
    fs::create_dir_all(project.join(".git")).expect("directories created");
    let registry = registry_with_config(UserConfig::default());
    let watched = block(registry.resolve(&top, IfNotWatched::Watch));
    let mut watch = Some(watched.expect("the directory can be watched").key());
    let (messages, mut inbox) = mailbox();
    let proxy = Registry { messages, ..registry.clone() };
    let direct = registry.messages.clone();
    let forwarding = runtime().spawn(async move {
        while let Some(message) = inbox.recv().await {
            let is_find = matches!(message, Message::Find { .. });
            direct.send(message).expect("the registry is running");
            if is_find && let Some(watch) = watch.take() {
                let (reply, _) = oneshot::channel();
                let end = "the test ends it".into();
                let message = Message::EndWatch { watch, end, reply };
                direct.send(message).expect("the registry is running");
            }
        }
    });
    let found = block(proxy.resolve_project(&project, IfNotWatched::Watch));
    let project = found.expect("the directory exists");
    assert_eq!(project.relative_path, Path::new("project"));
    assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
    forwarding.abort();
    block(registry.shut_down());
}

#[test]
fn the_name_of_a_marker_counts_more_than_its_distance() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let registry = registry_with_config(UserConfig::default());
    for (index, names) in PROJECT_FILES.windows(2).enumerate() {
        let top = dir.join(index.to_string());
        fs::create_dir_all(top.join("inner/src")).expect("directories created");
        for (parent, name) in [("", names[0]), ("inner", names[1])] {
            fs::write(top.join(parent).join(name), "{}").expect("file written");
        }
        let project =
            block(registry.resolve_project(&top.join("inner/src"), IfNotWatched::Watch));
        let Project { root, relative_path } = project.expect("it is in a project");
        assert_eq!(root.path(), top, "{names:?}");
        assert_eq!(relative_path, Path::new("inner/src"), "{names:?}");
    }
    block(registry.shut_down());
}

#[test]
fn a_project_can_refuse_to_be_watched() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    fs::create_dir(dir.join(".git")).expect("directory created");
    let marker = dir.join(".nowatchman");
    fs::write(&marker, "").expect("file written");
    let registry = registry_with_config(UserConfig::default());
    let error = block(registry.resolve_project(&dir, IfNotWatched::Watch))
        .expect_err("it refuses");
    let error = error.to_string();
    let expected = format!("Found .nowatchman at {}", marker.display());
    assert!(error.ends_with(&expected), "{error}");
    block(registry.shut_down());
}

#[test]
fn a_project_and_the_user_can_both_ignore_directories() {
    let dir = tempfile::tempdir().expect("directory created");
    for name in ["project", "user", "seen"] {
        fs::create_dir(dir.path().join(name)).expect("directory created");
    }
    let project = r#"{"ignore_dirs": ["project"]}"#;
    fs::write(dir.path().join(".watchmanconfig"), project).expect("file written");
    let registry = registry_with_config(UserConfig {
        ignore_dirs: vec![RelPath::new(b"user").expect("path is valid")],
        ..UserConfig::default()
    });
    let root = block(registry.resolve(dir.path(), IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    block(root.sync_fully(None)).expect("the root can be read");
    let view = root.view_for_test();
    let is_known = |name: &str| {
        let path = RelPath::new(name.as_bytes()).expect("path is valid");
        view.file(&path).is_some()
    };
    assert_eq!(["project", "user", "seen"].map(is_known), [false, false, true]);

    fs::write(dir.path().join(".watchmanconfig"), "{}").expect("file written");
    assert_eq!(block(registry.end_watch(&root, "the test ends it")), Ok(true));
    let root = block(registry.resolve(dir.path(), IfNotWatched::Watch));
    let root = root.expect("the root can be watched again");
    block(root.sync_fully(None)).expect("the root can be read");
    let project = RelPath::new(b"project").expect("path is valid");
    assert!(root.view_for_test().file(&project).is_some());
    block(registry.shut_down());
}

#[test]
fn the_error_for_a_file_says_once_that_it_isnt_a_directory() {
    let dir = tempfile::tempdir().expect("directory created");
    let file = dir.path().canonicalize().expect("directory exists").join("file");
    fs::write(&file, "").expect("file written");
    let error =
        block(registry(&dir.path().join("state")).resolve(&file, IfNotWatched::Watch))
            .expect_err("a file can't be watched");
    let file = file.display();
    let expected =
        format!("opendir({file}) -> can't watch `{file}`, because it isn't a directory");
    assert!(error.to_string().ends_with(&expected), "{error}");
}

fn is_end(event: SessionEvent) -> bool {
    let SessionEvent::Subscription(event) = event else { panic!("nothing is logged") };
    match event.event {
        RootEvent::Cancelled { .. } => true,
        RootEvent::Settled(_) | RootEvent::State(_) | RootEvent::Failed { .. } => false,
    }
}

#[test]
fn a_root_that_has_ended_cant_be_found() {
    let test = TestRoot::new();
    for _ in 0..100 {
        let root = block(test.registry.resolve(test.root.path(), IfNotWatched::Watch));
        let root = root.expect("the root can be watched");
        let (events, mut received) = EventSender::new();
        let subscribed = block(root.subscribe(
            SubscriptionName::new("sub"),
            None,
            Value::Null,
            events,
        ));
        let _registration = subscribed.expect("the root is watched");
        thread::scope(|scope| {
            scope.spawn(|| block(test.registry.end_watch(&root, "the test ends it")));
            while !is_end(block(received.receive()).expect("the watch ends")) {}
            let found = block(test.registry.resolve(root.path(), IfNotWatched::Fail));
            found.expect_err("the old root isn't in the list any more");
        });
    }
}

#[test]
fn a_root_that_another_client_has_just_watched_counts_as_in_use() {
    let test = TestRoot::new();
    let second = block(test.registry.open(test.root.path(), Arc::default()));
    let second = second.expect("the root can be watched");
    let in_use = block(test.registry.add(second));
    let Resolved { root: in_use, is_new } = in_use.expect("there is a root already");
    assert_eq!((in_use.era(), is_new), (test.root.era(), false));
    let far_future = Instant::now() + Duration::from_secs(1 << 30);
    let end_if_idle = || test.end_if_idle(far_future);
    let answer = end_if_idle();
    assert!(answer != IdleAnswer::Ended, "a command uses the root");
    drop(in_use);
    assert_eq!(end_if_idle(), IdleAnswer::Ended);
}

#[test]
fn an_ended_watch_has_no_effect_on_a_new_one_at_its_path() {
    let test = TestRoot::new();
    let TestRoot { registry, root: old, .. } = &test;
    let old_command = test.begin_command();
    assert_eq!(block(registry.end_watch(old, "the test ends it")), Ok(true));
    let new = watch_quietly(registry, old.path(), &runtime());
    let new_command = test.begin_command();
    assert_eq!(new_command.era(), new.era());

    assert_eq!(block(registry.end_watch(old, "the test ends it")), Ok(false));
    assert_eq!(watched_paths(registry), [new.path()]);
    drop(old_command);
    let last_left = Instant::now();
    let subscribers = Subscribers { count: 0, last_left };
    let far_future = last_left + Duration::from_secs(1 << 30);
    let end_if_idle = || {
        let reason = "the test ends it";
        block(registry.end_if_idle(&new, subscribers, far_future, reason))
    };
    assert!(end_if_idle() != IdleAnswer::Ended, "a command uses the root");
    drop(new_command);
    assert_eq!(end_if_idle(), IdleAnswer::Ended);
}

#[test]
fn a_command_ends_a_root_that_has_moved() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    for name in ["old", "new"] {
        fs::create_dir_all(dir.join(name).join("root")).expect("directories created");
    }
    let registry = registry(&dir.join("state"));
    let path = dir.join("old/root");
    // <llm-prose>
    // Without `watch_quietly`, the root's task could end the watch itself.
    // </llm-prose>
    let old = watch_quietly(&registry, &path, &runtime());
    fs::rename(dir.join("old"), dir.join("elsewhere")).expect("directory renamed");
    symlink(dir.join("new"), dir.join("old")).expect("symlink created");

    let error = block(registry.resolve(&path, IfNotWatched::Fail));
    let error = error.expect_err("the new directory isn't watched").to_string();
    let new_path = dir.join("new/root");
    let expected = format!("directory {} is not watched", new_path.display());
    assert!(error.ends_with(&expected), "{error}");
    assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
    assert!(
        !block(registry.end_watch(&old, "the test ends it")).expect("it is running"),
        "the old watch has ended"
    );

    let new = block(registry.resolve(&path, IfNotWatched::Watch));
    assert_eq!(new.expect("the root can be watched").path(), new_path);
}

#[test]
fn the_top_of_the_file_system_cant_be_watched() {
    let dir = tempfile::tempdir().expect("directory created");
    let error = block(
        registry(&dir.path().join("state")).resolve(Path::new("/"), IfNotWatched::Watch),
    )
    .expect_err("the whole system is too much");
    assert!(error.to_string().ends_with("cannot watch \"/\""), "{error}");
}

#[test]
fn a_path_that_became_a_symlink_isnt_opened() {
    let saved = SavedWatch::new();
    let link = saved.root.with_file_name("link");
    symlink(&saved.root, &link).expect("symlink created");
    let registry = registry(&saved.state_file);
    let opened = block(registry.open(&link, Arc::default()));
    opened.map(drop).expect_err("the config would be from another directory");
}

// --- File systems that hang ---

const LOOKUPS: usize = 2;

#[test]
fn lookups_that_hang_leave_threads_for_roots() {
    let mut builder = Builder::new_multi_thread();
    builder.worker_threads(1).max_blocking_threads(LOOKUPS + 1).enable_all();
    let runtime = builder.build().expect("the runtime can start");
    let limits = Limits { lookups: LOOKUPS, ..Limits::default() };
    let config = Arc::new(UserConfig::default());
    let registry = start_registry(config, None, limits, runtime.handle().clone());
    let dir = tempfile::tempdir().expect("directory created");
    let path = dir.path().canonicalize().expect("directory exists");
    let root = runtime.block_on(registry.resolve(&path, IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let mut settled = root.settles();

    let mut releases = Vec::new();
    runtime.block_on(async {
        let mut clients = JoinSet::new();
        for _ in 0..LOOKUPS + 10 {
            let registry = registry.clone();
            let (release, released) = std_mpsc::channel::<()>();
            releases.push(release);
            clients.spawn(async move { registry.look_up(move || released.recv()).await });
        }
        while registry.lookups.available_permits() > 0 {
            yield_now().await;
        }
        clients.shutdown().await;
    });
    fs::write(path.join("file"), "").expect("file written");
    runtime.block_on(async {
        let limit = Some(TimeLimit::since(Instant::now(), Duration::from_secs(30)));
        root.sync_fully(limit).await.expect("the root can be read");
        let announced = timeout(Duration::from_secs(30), settled.changed()).await;
        announced.expect("listeners hear of it").expect("the root goes on");
        // <llm-prose>
        // `is_known_to_be_canonical` can return `false` while any process mounts or
        // unmounts something, making `resolve` wait for a lookup permit that the blocked
        // lookups hold. We time out each try after `attempt` and retry.
        // </llm-prose>
        let find = async {
            let attempt = Duration::from_secs(1);
            loop {
                let find = registry.resolve(&path, IfNotWatched::Fail);
                if let Ok(found) = timeout(attempt, find).await {
                    break found;
                }
            }
        };
        let found = timeout(Duration::from_secs(30), find).await;
        found.expect("the root is found without a lookup").expect("it is watched");
    });
    drop(releases);
}

#[test]
fn a_request_that_hangs_counts_until_its_job_ends() {
    let registry = registry_with_config(UserConfig::default());
    let dir = tempfile::tempdir().expect("directory created");
    let pipe = dir.path().join(".watchgoose-test-stuck");
    mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).expect("pipe created");
    let lookups = &registry.lookups;
    let all = Limits::default().lookups;
    let request = {
        let registry = registry.clone();
        let path = dir.path().to_owned();
        async move { registry.resolve(&path, IfNotWatched::Watch).await.map(drop) }
    };
    let request = runtime().spawn(request);
    // <llm-prose>
    // With `WRONLY | NONBLOCK`, opening the FIFO fails until the job reads it.
    // </llm-prose>
    let options = OFlags::WRONLY | OFlags::NONBLOCK;
    let mut writer = None;
    wait_until("the job reads the pipe", || {
        writer = open(&pipe, options, Mode::empty()).ok();
        writer.is_some()
    });
    assert_eq!(lookups.available_permits(), all - 1);
    request.abort();
    let ended = block(request).expect_err("the client has left");
    assert!(ended.is_cancelled());
    assert_eq!(lookups.available_permits(), all - 1);
    drop(writer);
    wait_until("the job ends", || lookups.available_permits() == all);
}

#[test]
fn a_watch_that_takes_too_long_to_end_isnt_waited_for() {
    let dir = tempfile::tempdir().expect("directory created");
    let limits = Limits { unwatch: Duration::from_millis(100), ..Limits::default() };
    let registry = start_registry(Arc::default(), None, limits, runtime());
    let root = block(registry.resolve(dir.path(), IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let synced = block(root.update(SyncMode::Events, None));
    synced.expect("the root can be read");
    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    held.wait_for_sync();
    assert_eq!(block(registry.end_watch(&root, "watch-del")), Ok(true));
    let reason = "watch-del".to_owned();
    assert_eq!(block(root.end_for_program()), Some(EndReason::ByDaemon { reason }));
    block(registry.shut_down());
    assert!(block(registry.resolve(root.path(), IfNotWatched::Fail)).is_err());
    drop(held);
}

#[test]
fn a_root_whose_sync_hangs_can_be_deleted() {
    let dir = tempfile::tempdir().expect("directory created");
    let limits = Limits { unwatch: Duration::from_millis(100), ..Limits::default() };
    let registry = start_registry(Arc::default(), None, limits, runtime());
    type Delete = fn(&Registry, &Root);
    let deletions: [Delete; 3] = [
        |registry, root| {
            assert_eq!(block(registry.end_watch(root, "the test ends it")), Ok(true));
        },
        |registry, root| {
            let deleted = block(registry.forget_watch(root.path(), "deleted"));
            assert_eq!(deleted, Ok(Some(root.path().to_owned())));
        },
        |registry, root| {
            let deleted = block(registry.end_all("the test ends it"));
            assert_eq!(deleted, Ok(vec![root.path().to_owned()]));
        },
    ];
    for (number, delete) in deletions.into_iter().enumerate() {
        let root = block(registry.resolve(dir.path(), IfNotWatched::Watch));
        let root = root.expect("the root can be watched");
        block(root.sync_fully(None)).expect("the root can be read");
        let held = root.hold_syncs();
        let file = root.path().join(number.to_string());
        fs::write(file, "").expect("file written");
        held.wait_for_sync();
        delete(&registry, &root);
        assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
        drop(held);
    }
    block(registry.shut_down());
}

#[test]
fn the_status_shows_a_first_crawl_that_hangs() {
    let registry = registry_with_config(UserConfig::default());
    let dir = tempfile::tempdir().expect("directory created");
    fs::write(dir.path().join("file"), "").expect("file written");
    let path = dir.path().canonicalize().expect("directory exists");
    // <llm-prose>
    // The library starts the first crawl automatically, so the gate must be closed before
    // opening the root.
    // </llm-prose>
    let gate = Arc::default();
    let held = SyncGate::close(&gate);
    let actor = block(registry.open(&path, gate)).expect("the root can be watched");
    let added = block(registry.add(actor)).expect("the registry is running");
    let root = added.root;
    held.wait_for_sync();
    let look = || {
        let status = block(root.status());
        let status = status.as_object().expect("it is an object");
        let crawl = status["crawl-status"].as_str().expect("it is a string");
        (status["done_initial"].as_bool(), crawl.to_owned())
    };
    let (is_done, crawl) = look();
    assert_eq!(is_done, Some(false));
    assert!(crawl.starts_with("crawling for "), "{crawl}");
    drop(held);

    block(root.sync_fully(None)).expect("the root can be read");
    let (is_done, crawl) = look();
    assert_eq!(is_done, Some(true));
    assert!(crawl.starts_with("crawl completed "), "{crawl}");
}
