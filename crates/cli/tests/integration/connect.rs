// SPDX-License-Identifier: MPL-2.0

use crate::harness::{
    mounts::{SEES_MOUNTS, run_with_mounts},
    relay::{Relay, contains},
    *,
};
use gander::{
    Changes, ConnectError, EndReason, Errno, ErrnoKind, Error, Gander, IgnoreRule,
    IgnoreSource, IgnoredPart, Query, RelPath, SyncMode, Wait, WaitOutcome, WatchedRoot,
    mounts::mount_points_below, wire::Wire,
};
use rustix::process::{
    Pid, Resource, Rlimit, Signal, getrlimit, kill_process, setrlimit,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fmt::Debug,
    fs,
    future::ready,
    io::{Read, Write},
    net::Shutdown,
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tempfile::TempDir;
use tokio::{
    runtime::Builder,
    select, spawn,
    task::{block_in_place, yield_now},
    time::{Instant, timeout},
};
use watchgoose_sys::stat_path;
use watchgoose_types::{
    error::{OtherBuild, RequestError, UnsupportedVersion},
    hello::{HelloAnswer, InstanceId},
    native_stat::NativeFileId,
    request::{Answer, Request, WatchId, WatchRequest, WatchedTree},
    units::Unsigned,
    version::{ProtocolVersion, SchemaFingerprint},
    watch::StartedWatch,
};

fn wait_after(root_clock: gander::Clock) -> Wait {
    let timeout = Some(RECEIVE_TIMEOUT);
    Wait { after: root_clock, settle: Duration::ZERO, timeout }
}

fn paths(changes: &Changes) -> BTreeSet<String> {
    let files = match changes {
        Changes::Fresh { files } => files,
        Changes::FreshWithoutFiles => panic!("the query asks for the files"),
        Changes::Delta { changed, .. } => changed,
    };
    files.iter().map(|file| file.path.to_string()).collect()
}

fn set_of(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

// <llm-prose>
/// Leaves the process with no free file descriptors until dropped. Create it after
/// `Daemon` so it drops first on panic, because deleting the daemon's directory needs
/// descriptors.
// </llm-prose>
struct NoDescriptors(Rlimit);

impl NoDescriptors {
    fn new() -> Self {
        let limits = getrlimit(Resource::Nofile);
        let limited = Rlimit { current: Some(3), ..limits };
        setrlimit(Resource::Nofile, limited).expect("limit set");
        Self(limits)
    }
}

impl Drop for NoDescriptors {
    fn drop(&mut self) {
        let Self(limits) = self;
        setrlimit(Resource::Nofile, *limits).expect("limit set");
    }
}

// --- Sharing ---

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_and_a_watchman_client_share_one_watch() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let clock = client.query(&root, &json!({}))["clock"].clone();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    let after = editor.clock().await.expect("query answered");

    let waiting = {
        let editor = editor.clone();
        spawn(async move { editor.wait(wait_after(after)).await })
    };
    fs::write(root.join("new"), "").expect("file written");
    assert_eq!(waiting.await.expect("no panic"), Ok(WaitOutcome::Changed));
    let delta = editor.since(after).await.expect("query answered");
    assert_eq!(paths(&delta.changes), set_of(&[".", "new"]));
    let query = json!({"since": clock, "fields": ["name"]});
    assert_eq!(names(&client.query(&root, &query)), set(&["new"]));

    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([root]));
    let status = client.send(&json!(["debug-root-status", root]));
    let reads = &status["root_status"]["watchgoose_syncs"]["full_rereads"];
    assert_eq!(*reads, json!({"the first read of the tree": 1}), "{status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_watch_ends_every_handle() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    assert_eq!(gander.roots().await, Ok(vec![root.to_path_buf()]));
    let after = editor.clock().await.expect("query answered");
    let waiting = spawn(wait_forever(editor.clone(), after));
    client.send(&json!(["watch-del", root]));
    let ended = deleted(&root);
    assert_eq!(waiting.await.expect("no panic"), Err(ended.clone()));
    assert_eq!(editor.clock().await, Err(ended.clone()));
    assert_eq!(editor.look_again(Vec::new()).await, Err(ended.clone()));
    wait_for_no_roots(&gander).await;

    let again = gander.watch(&root).await.expect("root watched");
    assert_eq!(editor.clock().await, Err(ended));
    let result = again.since(after).await.expect("query answered");
    assert_eq!(paths(&result.changes), set_of(&["."]), "the clock is from another watch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_call_succeeds_after_the_end_of_the_watch() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    let (has_answer, answered) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let released = Mutex::new(released);
    let relay = Relay::start(&daemon, move |request, answer, mut client| {
        if contains(request, "watchgoose-query") {
            has_answer.send(()).expect("the test waits for this");
            let released = released.lock().expect("no thread has panicked");
            released.recv().expect("the test sends this");
        }
        client.write_all(&answer).expect("the client reads this");
    });
    let gander = Gander::connect_to(&relay.socket).await.expect("connected");
    let editor = gander.watch(&root).await.expect("root watched");
    let asking = spawn(async move { editor.query(Query::default()).await });
    let answered = block_in_place(|| answered.recv_timeout(RECEIVE_TIMEOUT));
    answered.expect("the daemon answers");
    client.send(&json!(["watch-del", root]));
    wait_for_no_roots(&gander).await;
    release.send(()).expect("the answer is held");
    assert_eq!(asking.await.expect("no panic"), Err(deleted(&root)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_root_ends_the_watch() {
    let daemon = Daemon::start();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    let after = editor.clock().await.expect("query answered");
    let waiting = spawn(wait_forever(editor.clone(), after));
    let path = root.to_path_buf();
    root.dir.close().expect("directory removed");
    let reason = EndReason::RootUnavailable { error: Errno::from_unix(2) };
    let gone = Error::WatchEnded { root: path.clone(), reason };
    assert_eq!(waiting.await.expect("no panic"), Err(gone.clone()));
    assert_eq!(editor.clock().await, Err(gone.clone()));
    wait_for_no_roots(&gander).await;
    assert_eq!(editor.query(Query::default()).await, Err(gone));

    fs::create_dir(&path).expect("directory created");
    let again = gander.watch(&path).await.expect("root watched");
    again.clock().await.expect("query answered");
    drop((again, editor));
    fs::remove_dir(&path).expect("directory removed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemons_settings_apply() {
    let dir = TempDir::new().expect("directory created");
    let config = "ignore-dirs = [\"build\"]\nonly-watch-directories-with = [\".git\"]";
    write_config(dir.path(), config);
    let daemon = Daemon::start_in(dir);
    let gander = connected(&daemon).await;
    let root = temp_root();
    let error = gander.watch(&root).await.expect_err("it has no `.git`");
    let Error::CantWatch { path, reason, error: None } = &error else {
        panic!("{error:?}")
    };
    assert_eq!(*path, root.path);
    assert!(reason.contains("only-watch-directories-with"), "{reason}");
    fs::create_dir(root.join(".git")).expect("directory created");
    fs::create_dir(root.join("build")).expect("directory created");
    let editor = gander.watch(&root).await.expect("root watched");
    let rules = editor.ignore_rules().expect("the daemon has rules");
    let build = IgnoreRule {
        directory: RelPath::new(b"build").expect("path is valid"),
        part: IgnoredPart::Directory,
        source: IgnoreSource::UserIgnoreDirs,
    };
    assert_eq!(rules.0[0], build);
    let result = editor.query(Query::default()).await.expect("query answered");
    assert_eq!(paths(&result.changes), set_of(&[".", ".git"]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_isnt_idle_while_a_program_has_a_handle() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let idle = json!({"idle_reap_age_seconds": 1});
    let root = configured_root(&mut client, &idle);
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    // <llm-prose>
    // Nobody holds a handle to `_unused`, so once the daemon ends it for being idle,
    // `root` would have ended too if `editor` didn't keep it alive.
    // </llm-prose>
    let _unused = configured_root(&mut client, &idle);
    let mut is_only_root =
        |roots: Value| client.send(&json!(["watch-list"]))["roots"] == roots;
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "the unused root ends", || is_only_root(json!([root])));
    editor.clock().await.expect("the root is watched");
    drop(editor);
    wait_until(limit, "the root ends without handles", || is_only_root(json!([])));
}

#[test]
fn a_lease_doesnt_need_the_runtime_that_asked_for_it() {
    let runtime = || Builder::new_multi_thread().enable_all().build().expect("it starts");
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let ours = runtime();
    let theirs = runtime();
    let gander = ours.block_on(connected(&daemon));
    let editor = theirs.block_on(gander.watch(&root)).expect("root watched");
    drop(theirs);
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "only the lease is left", || connections(&mut client) == 2);
    ours.block_on(editor.clock()).expect("the root is watched");
    assert_eq!(ours.block_on(gander.roots()), Ok(vec![root.to_path_buf()]));
    wait_until(limit, "the lease is still there", || connections(&mut client) == 2);

    client.send(&json!(["watch-del", root]));
    let ended = ours.block_on(async { timeout(limit, editor.clock()).await });
    assert_eq!(ended.expect("the lease still works"), Err(deleted(&root)));
}

#[test]
fn waits_on_another_runtime_end_with_the_one_that_connected() {
    let runtime = || Builder::new_multi_thread().enable_all().build().expect("it starts");
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let ours = runtime();
    let theirs = runtime();
    let gander = ours.block_on(connected(&daemon));
    let (editor, clock, file, seen) = ours.block_on(async {
        let editor = gander.watch(&root).await.expect("root watched");
        let clock = editor.clock().await.expect("query answered");
        let file = gander.watch_file(root.join("file")).await.expect("file watched");
        let seen = file.query().await.expect("query answered");
        (editor, clock, file, seen)
    });
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "only the lease is left", || connections(&mut client) == 2);
    let waiting = theirs.spawn(wait_forever(editor, clock));
    let waiting_for_file =
        theirs.spawn(async move { file.next_after(seen.clock, Duration::ZERO).await });
    wait_until(limit, "the daemon has the wait", || connections(&mut client) == 3);
    drop(ours);
    theirs.block_on(async {
        let ended = timeout(limit, waiting).await.expect("the wait ends");
        assert_eq!(ended.expect("no panic"), Err(Error::GanderStopped));
        let ended = timeout(limit, waiting_for_file).await.expect("the wait ends");
        assert_eq!(ended.expect("no panic"), Err(Error::GanderStopped));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_the_daemon_doesnt_replace_an_earlier_reason() {
    let daemon = Daemon::start();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    daemon.connect().send(&json!(["watch-del", root]));
    wait_for_no_roots(&gander).await;
    drop(daemon);
    assert_eq!(editor.clock().await, Err(deleted(&root)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_that_is_watched_again_keeps_one_lease() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let first = gander.watch(&root).await.expect("root watched");
    for _ in 0..5 {
        gander.watch(&root).await.expect("root watched");
    }
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "one lease is left", || connections(&mut client) == 2);
    assert_eq!(gander.roots().await, Ok(vec![root.to_path_buf()]));
    client.send(&json!(["watch-del", root]));
    let ended = deleted(&root);
    assert_eq!(first.clock().await, Err(ended), "the first handle hears of it too");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_request_of_a_dropped_call_ends_with_its_subscription() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let mut results = editor.subscribe(Query::default(), Duration::ZERO);
    results.next().await.expect("query answered");
    select! {
        biased;
        _ = results.next() => {}
        () = ready(()) => {}
    }
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "the request goes on", || connections(&mut client) == 3);
    drop(results);
    wait_until(limit, "only the lease is left", || connections(&mut client) == 2);
    editor.clock().await.expect("the watch goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_call_without_time_finds_a_change_behind_a_dropped_one() {
    let daemon = Daemon::start();
    let root = temp_root();
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let mut results = editor.subscribe(Query::default(), Duration::ZERO);
    results.next().await.expect("query answered");
    for index in 0..50 {
        let name = index.to_string();
        select! {
            biased;
            _ = results.next() => {}
            () = ready(()) => {}
        }
        fs::write(root.join(&name), "").expect("file written");
        editor.clock().await.expect("this sync finds the file");
        // <llm-prose>
        // The change is there already, so a call without a result has to come from a query
        // that took longer than the 50 milliseconds that each query gets at least.
        // </llm-prose>
        let result = loop {
            let started = Instant::now();
            let result = results.next_timeout(Duration::ZERO).await;
            match result.expect("query answered") {
                Some(result) => break result,
                None => assert!(started.elapsed() >= Duration::from_millis(50), "{name}"),
            }
        };
        assert!(paths(&result.changes).contains(&name), "{name}: {result:?}");
    }
}

// --- Mounts ---

#[test]
fn a_mount_that_only_the_program_sees_is_an_error() {
    let name = "connect::a_mount_that_only_the_program_sees_is_an_error";
    if let Some(paths) = env::var_os(SEES_MOUNTS) {
        return watch_with_mounts(&env::split_paths(&paths).collect::<Vec<_>>());
    }
    let daemon = Daemon::start();
    let root = temp_root();
    for dir in ["other/below", "same", "ignored", "plain"] {
        fs::create_dir_all(root.join(dir)).expect("directory created");
    }
    let config = r#"{"ignore_dirs": ["ignored"]}"#;
    fs::write(root.join(".watchmanconfig"), config).expect("file written");
    let socket = socket(daemon.dir.path());
    for script in [
        "mount -t tmpfs tmpfs other/below",
        "mount --bind plain other/below",
        // <llm-prose>
        // Neither changes what the watch reports, so `watch` succeeds.
        // </llm-prose>
        "mount --bind same same",
        "mount -t tmpfs tmpfs ignored",
    ] {
        if !run_with_mounts(name, script, &socket, &root) {
            return;
        }
    }
}

#[tokio::main]
async fn watch_with_mounts(paths: &[PathBuf]) {
    let [socket, root] = paths else { panic!("the outer test passes two paths") };
    let gander = Gander::connect_to(socket).await.expect("connected");
    let watched = gander.watch(root).await.map(drop);
    let other = root.join("other/below");
    let sees_other = mount_points_below(root)
        .expect("the mounts can be listed")
        .iter()
        .any(|mount| mount.as_bytes() == b"other/below");
    let expected = if sees_other {
        Err(Error::DaemonSeesSomethingElse { path: other })
    } else {
        Ok(())
    };
    assert_eq!(watched, expected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_mount_that_only_the_daemon_sees_is_an_error() {
    let dir = TempDir::new().expect("directory created");
    let root = temp_root();
    fs::create_dir(root.join("other")).expect("directory created");
    let mut unshare = Command::new("unshare");
    unshare.args(["-rm", "sh", "-ec", "mount -t tmpfs tmpfs other && exec \"$@\"", "sh"]);
    unshare.current_dir(&root.path);
    if !Command::new("unshare").args(["-rm", "true"]).status().is_ok_and(|s| s.success())
    {
        println!("skipped: this system doesn't let the test mount");
        return;
    }
    let daemon = run_with(unshare, &command(dir.path()));
    let daemon = Daemon::start_with(dir, daemon);
    let gander = connected(&daemon).await;
    let error = gander.watch(&root).await.expect_err("the daemon sees something else");
    assert_eq!(error, Error::DaemonSeesSomethingElse { path: root.join("other") });
}

// --- Clients that leave ---

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_doesnt_read_delays_nobody() {
    const FILES: usize = 20_000;
    let daemon = Daemon::start();
    let root = temp_root();
    for index in 0..FILES {
        fs::write(root.join(format!("f{index}")), "").expect("file written");
    }
    let (has_request, requests) = mpsc::channel();
    let relay = Relay::start(&daemon, move |request, answer, mut client| {
        has_request.send(request.to_vec()).expect("the test reads this");
        let _ = client.write_all(&answer);
    });
    let gander = Gander::connect_to(&relay.socket).await.expect("connected");
    let editor = gander.watch(&root).await.expect("root watched");
    let result = editor.query(Query::default()).await.expect("query answered");
    assert_eq!(paths(&result.changes).len(), FILES + 1);

    let request = requests.try_iter().last().expect("the query is a request");
    let socket = socket(daemon.dir.path());
    let mut slow = UnixStream::connect(socket).expect("the daemon is listening");
    slow.write_all(&request).expect("request sent");
    slow.read_exact(&mut [0; 100]).expect("the answer has begun");
    let again = editor.query(Query::default()).await.expect("query answered");
    assert_eq!(again.changes, result.changes);

    let mut client = daemon.connect();
    let before = connections(&mut client);
    drop(slow);
    let limit = RECEIVE_TIMEOUT;
    wait_until(limit, "the client has left", || connections(&mut client) < before);
}

// --- Daemons that go away ---

async fn every_request_fails(root: &WatchedRoot, clock: gander::Clock) {
    async fn check<T: Debug, F: Future<Output = Result<T, Error>>>(name: &str, ask: F) {
        let answer = timeout(RECEIVE_TIMEOUT, ask).await.expect("the call ends");
        let error = answer.expect_err(name);
        let Error::DaemonGone { .. } = &error else { panic!("{name}: {error:?}") };
    }
    check("query", root.query(Query::default())).await;
    check("since", root.since(clock)).await;
    check("sync", root.sync(SyncMode::Normal, None)).await;
    let wait = Wait { timeout: Some(Duration::ZERO), ..wait_after(clock) };
    check("wait", root.wait(wait)).await;
    check("look_again", root.look_again(vec![RelPath::root()])).await;
    let mut subscription = root.subscribe(Query::default(), Duration::ZERO);
    check("subscription", subscription.next()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_daemon_that_is_gone_or_replaced_is_an_error() {
    let daemon = Daemon::start();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    let clock = editor.clock().await.expect("query answered");
    let waiting = spawn(wait_forever(editor.clone(), clock));
    let dir = daemon.kill();
    let error = waiting.await.expect("no panic").expect_err("the daemon is gone");
    let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
    every_request_fails(&editor, clock).await;

    let daemon = Daemon::start_in(dir);
    every_request_fails(&editor, clock).await;
    let error = gander.watch(&root).await.expect_err("the daemon is another one");
    let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let result = editor.since(clock).await.expect("query answered");
    assert_eq!(paths(&result.changes), set_of(&["."]), "the result is a fresh one");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_known_end_of_the_daemon_comes_before_a_timeout() {
    let daemon = Daemon::start();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    let clock = editor.clock().await.expect("query answered");
    let dir = daemon.kill();
    wait_for_no_roots(&gander).await;
    let socket = socket(dir.path());
    fs::remove_file(&socket).expect("the old socket is left");
    let _next = UnixListener::bind(&socket).expect("socket created");
    let short = Some(Duration::from_millis(100));
    let query = Query { timeout: short, ..Query::default() };
    let mut results = editor.subscribe(query.clone(), Duration::ZERO);
    for error in [
        editor.query(query).await.expect_err("the daemon is gone"),
        editor.sync(SyncMode::Normal, short).await.expect_err("the daemon is gone"),
        editor.wait(wait_after(clock)).await.expect_err("the daemon is gone"),
        results.next().await.expect_err("the daemon is gone"),
    ] {
        let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_doesnt_keep_the_daemon_from_exiting() {
    let daemon = Daemon::start();
    let root = temp_root();
    let editor = connected(&daemon).await.watch(&root).await.expect("root watched");
    let after = editor.clock().await.expect("query answered");
    let mut client = daemon.connect();
    client.send(&json!(["log-level", "debug"]));
    let waiting = spawn(wait_forever(editor, after));
    client.wait_for_command("watchgoose-wait");
    daemon.stop();
    let error = waiting.await.expect("no panic").expect_err("the daemon is gone");
    let Error::DaemonGone { reason, .. } = &error else { panic!("{error:?}") };
    assert_eq!(reason, "it is exiting");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_answer_that_ends_early_is_an_error() {
    let daemon = Daemon::start();
    let root = temp_root();
    for index in 0..100 {
        fs::write(root.join(format!("f{index}")), "").expect("file written");
    }
    let max_answer = Arc::new(AtomicUsize::new(usize::MAX));
    let max = max_answer.clone();
    let relay = Relay::start(&daemon, move |_, answer, mut client| {
        let max = max.load(Ordering::Relaxed);
        let _ = client.write_all(&answer[..max.min(answer.len())]);
        if max != usize::MAX {
            let _ = client.shutdown(Shutdown::Both);
        }
    });
    let gander = Gander::connect_to(&relay.socket).await.expect("connected");
    let editor = gander.watch(&root).await.expect("root watched");
    let clock = editor.clock().await.expect("query answered");
    for left in [0, 1, 6, 7, 10] {
        max_answer.store(left, Ordering::Relaxed);
        every_request_fails(&editor, clock).await;
    }
    max_answer.store(1_000, Ordering::Relaxed);
    let error = editor.query(Query::default()).await.expect_err("the answer is longer");
    let Error::DaemonGone { .. } = &error else { panic!("{error:?}") };
}

// --- Connecting ---

struct FakeDaemon {
    socket: PathBuf,
    _dir: TempDir,
}

impl FakeDaemon {
    fn start<F>(answer: F) -> Self
    where
        F: Fn(&[u8]) -> Vec<u8> + Send + 'static,
    {
        let dir = TempDir::new().expect("directory created");
        let socket = dir.path().join("sock");
        Self::listen(&socket, answer);
        Self { socket, _dir: dir }
    }

    fn listen<F>(socket: &Path, answer: F)
    where
        F: Fn(&[u8]) -> Vec<u8> + Send + 'static,
    {
        let listener = UnixListener::bind(socket).expect("socket created");
        thread::spawn(move || {
            let mut open = Vec::new();
            for stream in listener.incoming() {
                let mut stream = stream.expect("a client has connected");
                // <llm-prose>
                // These test requests are small enough for a single `read`.
                // </llm-prose>
                let mut request = [0; 65_536];
                let len = stream.read(&mut request).unwrap_or(0);
                let request = &request[..len];
                let answer = if len > 0 { answer(request) } else { Vec::new() };
                let _ = stream.write_all(&answer);
                if answer.is_empty() || contains(request, "watchgoose-watch") {
                    open.push(stream);
                }
            }
        });
    }
}

fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    serde_bser::ser::serialize(Vec::new(), message).expect("message encoded")
}

fn hello() -> HelloAnswer {
    let root = stat_path(Path::new("/")).expect("it can be read").expect("it exists");
    HelloAnswer {
        protocol_versions: ProtocolVersion::ALL.to_vec(),
        daemon_version: "9.9.9".to_owned(),
        instance_id: InstanceId("fake".to_owned()),
        fingerprint: ProtocolVersion::LATEST.fingerprint(),
        root_directory: Some(root.id.to_message()),
        program_modified: None,
    }
}

fn command_in(request: &[u8]) -> &'static str {
    let names =
        ["watchgoose-hello", "watchgoose-watch", "watchgoose-wait", "watchgoose-query"];
    names
        .into_iter()
        .find(|name| contains(request, name))
        .expect("the test expects this command")
}

fn started_watch(
    request: &[u8],
    directory: Option<NativeFileId>,
) -> Answer<StartedWatch> {
    let (_, request): (String, Request<WatchRequest>) =
        serde_bser::from_slice(request).expect("it asks for a watch");
    let root = request.request.path;
    let path = PathBuf::from_message(root.clone()).expect("it is a path");
    let ours = stat_path(&path).expect("it can be read").expect("it exists");
    let directory = directory.unwrap_or_else(|| ours.id.to_message());
    Answer {
        protocol_version: Some(ProtocolVersion::LATEST),
        answer: Some(StartedWatch {
            target: WatchedTree { root, watch: WatchId(Unsigned(1)) },
            directory,
            mounts: Vec::new(),
            ignore_rules: Vec::new(),
        }),
        error: None,
        watchgoose_error: None,
    }
}

fn elsewhere() -> NativeFileId {
    NativeFileId { dev: Unsigned(1), ino: Unsigned(2), ino_high: Unsigned(0) }
}

async fn connect_error(answer: Vec<u8>) -> ConnectError {
    let fake = FakeDaemon::start(move |_| answer.clone());
    let error = Gander::connect_to(&fake.socket).await.expect_err("it can't be used");
    let Error::CantConnect(error) = error else { panic!("{error:?}") };
    error
}

#[tokio::test]
async fn a_daemon_without_a_common_version_is_refused() {
    let newer = HelloAnswer { protocol_versions: vec![ProtocolVersion(99)], ..hello() };
    let unknown = json!({"version": "2026.12.14.00", "error": "unknown command"});
    for (answer, expected) in [
        (
            encode(&newer),
            "the daemon is watchgoose 9.9.9, which speaks version 99 of the protocol. \
             Update this program",
        ),
        (
            encode(&unknown),
            "doesn't know watchgoose's protocol. It said: unknown command.",
        ),
    ] {
        let error = connect_error(answer).await;
        let ConnectError::Incompatible { reason, .. } = &error else {
            panic!("{error:?}")
        };
        assert!(reason.contains(expected), "{reason}");
    }
}

#[tokio::test]
async fn a_daemon_that_sees_other_files_is_refused() {
    let other = HelloAnswer { root_directory: Some(elsewhere()), ..hello() };
    let error = connect_error(encode(&other)).await;
    let ConnectError::OtherFileSystem { .. } = &error else { panic!("{error:?}") };

    let fake = FakeDaemon::start(|request| match command_in(request) {
        "watchgoose-hello" => encode(&hello()),
        _ => encode(&started_watch(request, Some(elsewhere()))),
    });
    let gander = Gander::connect_to(&fake.socket).await.expect("connected");
    let root = temp_root();
    let error = gander.watch(&root).await.expect_err("it's another directory");
    assert_eq!(error, Error::DaemonSeesSomethingElse { path: root.path });
}

#[tokio::test]
async fn a_directory_that_was_just_replaced_is_looked_at_again() {
    let is_first = AtomicBool::new(true);
    let fake = FakeDaemon::start(move |request| match command_in(request) {
        "watchgoose-hello" => encode(&hello()),
        _ => {
            let earlier = is_first.swap(false, Ordering::Relaxed).then(elsewhere);
            encode(&started_watch(request, earlier))
        }
    });
    let gander = Gander::connect_to(&fake.socket).await.expect("connected");
    let root = temp_root();
    gander.watch(&root).await.expect("the second answer fits");
}

#[tokio::test]
async fn another_development_build_is_refused() {
    let other = SchemaFingerprint("0".repeat(16));
    let ours = ProtocolVersion::LATEST.fingerprint();
    for fingerprint in [Some(other), None].into_iter().filter(|theirs| *theirs != ours) {
        let error = connect_error(encode(&HelloAnswer { fingerprint, ..hello() })).await;
        let ConnectError::Incompatible { reason, .. } = &error else {
            panic!("{error:?}")
        };
        assert!(reason.contains("another development build"), "{reason}");
        assert!(reason.contains("restart the daemon"), "{reason}");
    }
}

#[tokio::test]
async fn an_error_of_the_daemon_isnt_taken_for_an_old_version() {
    let error = connect_error(encode(&json!({"error": "can't look at /"}))).await;
    let ConnectError::Failed { reason, .. } = &error else { panic!("{error:?}") };
    assert!(reason.contains("can't look at /"), "{reason}");
}

#[test]
fn a_request_for_another_daemon_is_refused_whatever_it_contains() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let hello: HelloAnswer = client.send_bser(&["watchgoose-hello"]);
    let mut ask = |command: &str, instance: &InstanceId, version: u32, request: Value| {
        let envelope = json!({
            "protocol_version": version, "instance_id": instance, "request": request,
        });
        let answer: Answer<()> = client.send_bser(&(command, envelope));
        answer.watchgoose_error
    };
    let latest = ProtocolVersion::LATEST.0;
    let other = InstanceId("other".to_owned());
    for command in ["watchgoose-query", "watchgoose-watch", "watchgoose-from-the-future"]
    {
        for version in [latest, latest + 1] {
            for request in [Value::Null, json!({"path": 5}), json!([1])] {
                let error = ask(command, &other, version, request);
                assert_eq!(
                    error,
                    Some(RequestError::OtherInstance),
                    "{command} {version}"
                );
            }
        }
    }
    let ours = ask("watchgoose-query", &hello.instance_id, latest, Value::Null);
    assert_eq!(ours, None, "a bad request for this daemon isn't refused like that");
}

#[tokio::test]
async fn a_daemon_of_another_version_or_build_has_replaced_ours() {
    let refusals = [
        RequestError::OtherInstance,
        RequestError::UnsupportedVersion(UnsupportedVersion {
            requested: ProtocolVersion::LATEST,
            supported: vec![ProtocolVersion(99)],
        }),
        RequestError::OtherBuild(OtherBuild {
            requested: SchemaFingerprint("0".repeat(16)),
            supported: None,
        }),
    ];
    for refusal in refusals {
        let refused = Answer::<()> {
            protocol_version: Some(ProtocolVersion(99)),
            answer: None,
            error: Some("no".to_owned()),
            watchgoose_error: Some(refusal.clone()),
        };
        let fake = FakeDaemon::start(move |request| {
            if contains(request, "watchgoose-hello") {
                encode(&hello())
            } else if contains(request, "watchgoose-watch") {
                encode(&started_watch(request, None))
            } else {
                encode(&refused)
            }
        });
        let gander = Gander::connect_to(&fake.socket).await.expect("connected");
        let root = temp_root();
        let editor = gander.watch(&root).await.expect("root watched");
        let gone = Error::DaemonGone {
            socket: fake.socket.clone(),
            reason: "another daemon has taken its place".to_owned(),
        };
        let after = "c:0000000000000001:1".parse().expect("clock is valid");
        let query = editor.query(Query::default()).await;
        assert_eq!(query, Err(gone.clone()), "{refusal:?}");
        assert_eq!(
            editor.wait(wait_after(after)).await,
            Err(gone.clone()),
            "{refusal:?}"
        );
        let mut subscription = editor.subscribe(Query::default(), Duration::ZERO);
        assert_eq!(subscription.next().await, Err(gone), "{refusal:?}");
    }
}

async fn watch_with_hanging_daemon(root: &Path) -> (FakeDaemon, WatchedRoot) {
    let fake = FakeDaemon::start(|request| match command_in(request) {
        "watchgoose-hello" => encode(&hello()),
        "watchgoose-watch" => encode(&started_watch(request, None)),
        _ => {
            thread::park();
            Vec::new()
        }
    });
    let gander = Gander::connect_to(&fake.socket).await.expect("connected");
    let watched = gander.watch(root).await.expect("root watched");
    (fake, watched)
}

#[tokio::test(start_paused = true)]
async fn a_daemon_that_hangs_ends_a_wait_with_the_programs_own_timeout() {
    let root = temp_root();
    let (_fake, editor) = watch_with_hanging_daemon(&root).await;
    let timeout = Duration::from_secs(5);
    let after = "c:0000000000000001:1".parse().expect("clock is valid");
    let wait = Wait { after, settle: Duration::ZERO, timeout: Some(timeout) };
    let error = editor.wait(wait).await;
    assert_eq!(error, Err(Error::TimedOut { root: root.to_path_buf(), timeout }));
}

#[tokio::test(start_paused = true)]
async fn the_request_of_a_dropped_call_counts_towards_the_timeout_of_the_next() {
    let root = temp_root();
    let (_fake, editor) = watch_with_hanging_daemon(&root).await;
    let limit = Duration::from_secs(10);
    let query = Query { timeout: Some(limit), ..Query::default() };
    let mut results = editor.subscribe(query, Duration::ZERO);
    timeout(limit / 2, results.next()).await.expect_err("the daemon hangs");
    let start = Instant::now();
    let error = Error::TimedOut { root: root.to_path_buf(), timeout: limit };
    assert_eq!(results.next().await, Err(error));
    assert_eq!(start.elapsed(), limit);
}

async fn watch_with_answers(
    root: &Path,
    answer: Value,
    after_start: Vec<u8>,
) -> (FakeDaemon, WatchedRoot) {
    let fake = FakeDaemon::start(move |request| {
        if contains(request, "watchgoose-hello") {
            encode(&hello())
        } else if contains(request, "watchgoose-watch") {
            [encode(&started_watch(request, None)), after_start.clone()].concat()
        } else {
            encode(&answer)
        }
    });
    let gander = Gander::connect_to(&fake.socket).await.expect("connected");
    let watched = gander.watch(root).await.expect("root watched");
    (fake, watched)
}

#[tokio::test]
async fn an_answer_has_to_be_in_the_version_that_was_asked_for_and_say_one_thing() {
    let latest = ProtocolVersion::LATEST;
    let synced = json!({"clock": {"watch": 1, "tick": 1}, "crawl": null});
    let unreadable = "the response can't be read: ";
    for (answer, expected) in [
        (
            json!({
                "protocol_version": latest, "error": "too many queries",
                "watchgoose_error": {"quota": 7},
            }),
            "too many queries".to_owned(),
        ),
        (json!({"error": "invalid request"}), "invalid request".to_owned()),
        (
            json!({"protocol_version": latest.0 + 1, "answer": synced}),
            format!("{unreadable}it's in another version of the protocol"),
        ),
        (
            json!({"protocol_version": latest, "answer": synced, "error": "both"}),
            format!("{unreadable}it isn't either a response or an error"),
        ),
        (
            json!({"protocol_version": latest, "watchgoose_error": "not_watched"}),
            format!("{unreadable}it isn't either a response or an error"),
        ),
        (
            json!({"protocol_version": latest}),
            format!("{unreadable}it isn't either a response or an error"),
        ),
    ] {
        let root = temp_root();
        let (_fake, watched) = watch_with_answers(&root, answer, Vec::new()).await;
        let error = watched.sync(SyncMode::Normal, None).await;
        assert_eq!(error, Err(Error::DaemonFailed { reason: expected }));
    }
}

#[tokio::test]
async fn a_strange_last_message_ends_the_watch() {
    let latest = ProtocolVersion::LATEST;
    let ended = |end: Value| encode(&json!({"protocol_version": latest, "answer": end}));
    let refused = json!({"protocol_version": latest, "error": "x", "watchgoose_error": "not_watched"});
    let unreadable = "its reason can't be read: ";
    for (end, expected) in [
        (ended(json!({"other": "a new reason"})), "a new reason".to_owned()),
        (encode(&json!({"error": "it broke"})), "it broke".to_owned()),
        (
            b"{\"error\": \"JSON\"}\n".to_vec(),
            format!("{unreadable}the response isn't version 2 of BSER"),
        ),
    ] {
        let root = temp_root();
        let (_fake, watched) = watch_with_answers(&root, refused.clone(), end).await;
        let error = watched.sync(SyncMode::Normal, None).await;
        let reason = EndReason::ByDaemon { reason: expected };
        assert_eq!(error, Err(Error::WatchEnded { root: root.to_path_buf(), reason }));
    }
}

#[tokio::test]
async fn an_answer_that_isnt_bser_is_an_error() {
    let endless = [&b"\0\x02\0\0\0\0\x06"[..], &(1_i64 << 60).to_ne_bytes()].concat();
    let error = connect_error(endless).await;
    let ConnectError::Failed { .. } = &error else { panic!("{error:?}") };
    for answer in [&b"HTTP/1.1 400 Bad Request\r\n\r\n"[..], b"\0\x02\0\0\0\0\x02\0"] {
        let error = connect_error(answer.to_vec()).await;
        let ConnectError::Failed { .. } = &error else { panic!("{error:?}") };
    }
}

#[tokio::test]
async fn a_directory_that_cant_be_watched_gives_the_same_error_as_in_process() {
    let daemon = Daemon::start();
    let root = temp_root();
    let file = root.join("file");
    fs::write(&file, "").expect("file written");
    let gander = connected(&daemon).await;
    for path in [file, root.join("missing")] {
        let ours = gander.watch(&path).await.expect_err("it isn't a directory");
        let theirs = Gander::new().watch(&path).await.expect_err("it isn't a directory");
        assert_eq!(ours, theirs);
    }
    let config = root.join(".watchmanconfig");
    fs::write(&config, "no").expect("file written");
    for mode in [0o644, 0] {
        set_mode(&config, mode);
        let ours = gander.watch(&root).await.expect_err("the config is invalid");
        let theirs = Gander::new().watch(&root).await.expect_err("the config is invalid");
        let without_prefix = |error: &Error| {
            let Error::CantWatch { reason, error, .. } = error else {
                panic!("{error:?}")
            };
            (reason.clone(), *error)
        };
        assert_eq!(without_prefix(&ours), without_prefix(&theirs), "{mode:o}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn running_out_of_descriptors_only_fails_that_call() {
    let daemon = Daemon::start();
    let root = temp_root();
    let gander = connected(&daemon).await;
    let editor = gander.watch(&root).await.expect("root watched");
    editor.clock().await.expect("query answered");

    let no_descriptors = NoDescriptors::new();
    let error = editor.clock().await.expect_err("there is no free descriptor");
    drop(no_descriptors);
    let Error::DaemonFailed { reason } = &error else { panic!("{error:?}") };
    let expected = "each waiting subscription and each tree that it watches needs one; raise the \
                    program's limit on open files";
    assert!(reason.contains(expected), "{reason}");
    editor.clock().await.expect("the watch goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_that_comes_and_goes_is_gone_or_watched() {
    const ROUNDS: usize = 5_000;
    let daemon = Daemon::start();
    let root = temp_root();
    let path = root.join("dir");
    let gander = connected(&daemon).await;
    let is_over = Arc::new(AtomicBool::new(false));
    let toggling = thread::spawn({
        let path = path.clone();
        let is_over = is_over.clone();
        move || {
            while !is_over.load(Ordering::Relaxed) {
                fs::create_dir(&path).expect("directory created");
                fs::remove_dir(&path).expect("directory removed");
            }
        }
    });
    for _ in 0..ROUNDS {
        #[cfg_attr(watchgoose_nightly, expect(non_exhaustive_omitted_patterns))]
        match gander.watch(&path).await {
            Ok(_) | Err(Error::DaemonSeesSomethingElse { .. }) => {}
            Err(Error::CantWatch { error: Some(error), .. }) => {
                assert_eq!(error.kind(), ErrnoKind::Gone, "{error:?}");
            }
            Err(error) => panic!("{error:?}"),
        }
    }
    is_over.store(true, Ordering::Relaxed);
    toggling.join().expect("no panic");
}

// <llm-prose>
// `Gander::connect_watchgoose` checks the daemon itself, so even when it runs
// `watchgoose`, it returns its own error rather than the text of `watchgoose`'s check.
// </llm-prose>
#[test]
fn connecting_through_the_program_gives_the_same_errors() {
    let name = "connect::connecting_through_the_program_gives_the_same_errors";
    if env::var_os(FINDS_THE_PROGRAM).is_some() {
        let runtime = Builder::new_current_thread().enable_all().build();
        let runtime = runtime.expect("it starts");
        let error = runtime.block_on(Gander::connect_watchgoose());
        let error = error.expect_err("the daemon is elsewhere");
        let Error::CantConnect(ConnectError::OtherFileSystem { .. }) = &error else {
            panic!("{error:?}")
        };
        return;
    }
    let tool = ToolDir::new();
    let other = HelloAnswer { root_directory: Some(elsewhere()), ..hello() };
    create_state_dir(tool.path());
    FakeDaemon::listen(&socket(tool.path()), move |_| encode(&other));
    let bin = program_in_path(tool.path());
    run_again(name, bin.path());
}

#[test]
fn an_invalid_request_is_answered_in_its_own_encoding() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let nested = (0..200).fold(json!([]), |inner, _| json!([inner]));
    let answer: BTreeMap<String, String> = client.send_bser(&nested);
    assert!(answer["error"].contains("invalid BSER"), "{answer:?}");
}

#[test]
fn native_commands_are_refused_as_json() {
    let daemon = Daemon::start();
    let answer = daemon.connect().send(&json!(["watchgoose-query", {}]));
    let error = answer["error"].as_str().expect("there is an error");
    assert!(error.contains("BSER"), "{error}");
}

// <llm-prose>
/// Connecting looks up `watchgoose` in `PATH`, so tests re-run themselves with `PATH`
/// restricted to `path`.
// </llm-prose>
fn run_again(name: &str, path: &Path) {
    let program = env::current_exe().expect("the test has a path");
    let mut command = Command::new(program);
    command.args(["--exact", "--nocapture", name]).env("PATH", path);
    command.env(FINDS_THE_PROGRAM, path);
    let output = output(&mut command);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(stdout.contains("1 passed"), "{stdout}");
}

fn program_in_path(dir: &Path) -> TempDir {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let command = watchgoose(dir);
    let mut script = "#!/bin/sh\n".to_owned();
    for (name, value) in command.get_envs() {
        let name = name.to_str().expect("it is UTF-8");
        script += &match value.map(|value| value.to_str().expect("it is UTF-8")) {
            Some(value) => format!("export {name}={}\n", quote(value)),
            None => format!("unset {name}\n"),
        };
    }
    let words = [command.get_program()].into_iter().chain(command.get_args());
    let words = words.map(|word| quote(word.to_str().expect("it is UTF-8")));
    script += &format!("exec {} \"$@\"\n", words.collect::<Vec<_>>().join(" "));
    let bin = TempDir::new().expect("directory created");
    let watchgoose = bin.path().join("watchgoose");
    fs::write(&watchgoose, script).expect("file written");
    set_mode(&watchgoose, 0o755);
    bin
}

const FINDS_THE_PROGRAM: &str = "WATCHGOOSE_TEST_FINDS_THE_PROGRAM";

#[test]
fn connecting_finds_the_daemon_but_never_starts_it() {
    if env::var_os(FINDS_THE_PROGRAM).is_some() {
        return connect_through_the_program();
    }
    let empty = TempDir::new().expect("directory created");
    let name = "connect::connecting_finds_the_daemon_but_never_starts_it";
    run_again(name, empty.path());

    let tool = ToolDir::new();
    let bin = program_in_path(tool.path());
    run_again(name, bin.path());
}

#[test]
fn a_dropped_connect_ends_the_program_that_it_runs() {
    if let Some(bin) = env::var_os(FINDS_THE_PROGRAM) {
        return drop_connect(&Path::new(&bin).join("watchgoose.pid"));
    }
    let bin = TempDir::new().expect("directory created");
    let program = bin.path().join("watchgoose");
    fs::write(&program, "#!/bin/sh\necho $$ > \"$0.pid\"\nkill -STOP $$\n")
        .expect("file written");
    set_mode(&program, 0o755);
    run_again("connect::a_dropped_connect_ends_the_program_that_it_runs", bin.path());
}

#[tokio::main(flavor = "current_thread")]
async fn drop_connect(pid_file: &Path) {
    let pid = async {
        loop {
            let pid = fs::read_to_string(pid_file).unwrap_or_default();
            if let Some(pid) = pid.strip_suffix('\n') {
                return pid.to_owned();
            }
            yield_now().await;
        }
    };
    let pid = select! {
        _ = Gander::connect_watchgoose() => panic!("the program never answers"),
        pid = timeout(RECEIVE_TIMEOUT, pid) => pid.expect("the program starts"),
    };
    let process = Path::new("/proc").join(&pid);
    let ends = async {
        while process.exists() {
            yield_now().await;
        }
    };
    if timeout(Duration::from_secs(10), ends).await.is_err() {
        let pid = Pid::from_raw(pid.parse().expect("it is a number"));
        kill_process(pid.expect("it isn't zero"), Signal::KILL).expect("it is there");
        panic!("the program is still there");
    }
}

#[tokio::main]
async fn connect_through_the_program() {
    let bin = env::var_os(FINDS_THE_PROGRAM).expect("the outer test sets it");
    let is_installed = Path::new(&bin).join("watchgoose").exists();
    let error = Gander::connect_watchgoose().await.expect_err("nothing runs");
    if !is_installed {
        let Error::CantConnect(ConnectError::NoProgram { .. }) = &error else {
            panic!("{error:?}")
        };
        return;
    }
    let Error::CantConnect(ConnectError::NotRunning { socket }) = &error else {
        panic!("{error:?}")
    };
    let expected = format!(
        "watchgoose isn't running on {}. Run `watchgoose start` (with `--socket` if that \
         isn't its default socket), then try again",
        socket.display()
    );
    assert!(error.to_string().contains(&expected), "{error}");
    assert!(!socket.exists(), "nothing was started");
    let state_dir = socket.parent().expect("the socket is in a directory");
    let files = fs::read_dir(state_dir).expect("directory read").count();
    assert_eq!(files, 0, "nothing tried to start");

    output(Command::new("watchgoose").arg("start"));
    let root = temp_root();
    let [started, found] =
        [Gander::connect_watchgoose().await, Gander::connect_watchgoose().await]
            .map(|watchgoose| watchgoose.expect("it runs now"));
    let started = started.watch(&root).await.expect("root watched");
    let found = found.watch(&root).await.expect("root watched");
    let clock = started.clock().await.expect("query answered");
    let delta = found.since(clock).await.expect("query answered");
    assert_eq!(
        delta.changes,
        Changes::Delta { changed: Vec::new(), removed: Vec::new() },
        "both use one watch"
    );
}
