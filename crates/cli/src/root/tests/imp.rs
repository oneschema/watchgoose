// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    clock::{Clock, ClockSpec},
    error::CommandError,
    events::EventSender,
    expr::Horizon,
    names::{SubscriptionName, TriggerName},
    query::{Audience, Baseline, Freshness, Position, Query, Settle},
    registry::{
        IdleAnswer, IfNotWatched,
        testing::{
            TestRoot, block, block_pool, parse_query, small_runtime, trigger_spec,
            wait_until, watched_paths,
        },
    },
    root::{
        QueryOutput, Root,
        actor::{Look, tests::subscribe},
        error::SyncError,
        evaluation::{Evaluation, Scope},
        time_limit::TimeLimit,
    },
    rows::{RenderContext, RowName},
    search::Search,
    trigger::{TriggerDefinition, TriggerSpec},
    utf8::AcceptedStrings,
    value::Value,
};
use gander::{
    Errno, ErrnoKind, Error as LibraryError, RelPath, SyncMode, Wait, view::Tick,
};
use rustix::io::Errno as RawErrno;
use std::{
    fs::{self, FileTimes},
    future::ready,
    mem,
    path::PathBuf,
    pin::pin,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};
use tokio::{select, task::yield_now, time::timeout};
use tokio_util::sync::CancellationToken;

#[test]
fn a_timeout_covers_waiting_for_the_library() {
    let test = TestRoot::new();
    let timeout = Duration::from_millis(50);
    let held = test.root.hold_syncs();
    fs::write(test.root.path().join("file"), "").expect("file written");
    let result = block(test.root.update(SyncMode::Events, Some(TimeLimit::new(timeout))));
    let error = result.expect_err("the sync has to wait");
    assert_eq!(error.to_string(), SyncError::TimedOut(timeout).to_string());
    drop(held);
    block(test.root.sync_fully(None)).expect("syncs go on");
}

#[test]
fn an_answer_never_has_a_newer_clock_than_its_files() {
    let test = TestRoot::new();
    let root = &test.root;
    let snapshot = root.view_for_test();
    fs::write(root.path().join("file"), "").expect("file written");
    block(root.sync_fully(None)).expect("the root is there");
    assert!(root.now(&snapshot) <= snapshot.clock().tick());
    assert!(root.now(&root.view_for_test()) > snapshot.clock().tick());
}

pub(super) const FAILED_SYNC: SyncError = SyncError::TimedOut(Duration::from_secs(1));
pub(super) const HASH_OF_AND_AFTER: &str = "be941a2bcd3813cb1ff8cb40c6e3a6163da05b89";

fn add_trigger(test: &TestRoot) -> Result<(), CommandError> {
    let spec = trigger_spec(&test.root, "t", "true");
    block(test.registry.set_trigger(&test.root, spec)).map(drop)
}

// <llm-prose>
/// The sync with the returned mode may still be running when this returns.
// </llm-prose>
fn wait_for_mode(root: &Root) -> SyncMode {
    let requested = root.hooks().sync_requested.clone();
    loop {
        let modes = mem::take(&mut root.hooks().requested_modes);
        if let Some(mode) = modes.first() {
            return *mode;
        }
        let requested =
            async { timeout(Duration::from_secs(30), requested.notified()).await };
        block(requested).expect("something asks for a sync");
    }
}

pub(super) fn has_error(field: &Value) -> bool {
    field.as_object().is_some_and(|field| field.contains_key("error"))
}

#[test]
fn a_client_that_gave_a_time_hears_that_a_newer_file_is_gone() {
    let test = TestRoot::new();
    let root = &test.root;
    let file = root.path().join("file");
    let Clock { tick: since, .. } = root.latest_clock();
    let forgotten = root.view_for_test().forgotten().through.tick;
    let sync = || block(root.sync_fully(None)).expect("the root can be read");
    fs::write(&file, "a large file").expect("file written");
    sync();
    let large = ["size", "gt"].map(Value::text).into_iter().chain([Value::Int(10)]);
    let gone = Value::Array(vec![Value::Bytes(b"file".to_vec()), Value::Bool(false)]);
    let caller = Caller::internal();
    let assert_lost = || {
        for (client_since, lost) in [
            (Value::Int(0), vec![gone.clone()]),
            (Value::text(root.latest_clock().to_string()), Vec::new()),
        ] {
            let query = parse_query(&[
                ("since", client_since),
                ("expression", Value::Array(large.clone().collect())),
                ("fields", Value::Array(["name", "exists"].map(Value::text).into())),
            ]);
            let position = Some(Position { since, forgotten });
            let changes = root.changes_since(&query, position, Audience::Client, &caller);
            let files = Value::from(block(changes).expect("the query is valid").files);
            let files = files.as_table().expect("there are two fields");
            let files: Vec<Value> =
                files.rows().map(|row| Value::Array(row.to_vec())).collect();
            assert_eq!(files, lost);
        }
    };
    fs::write(&file, "small").expect("file written");
    sync();
    assert_lost();
    fs::remove_file(&file).expect("file removed");
    sync();
    assert_lost();
}

// <llm-prose>
/// Creates `file` in the root with a hard link outside it, so writes through `link`
/// generate no event.
// </llm-prose>
pub(super) struct LinkedFile {
    pub(super) link: PathBuf,
    _outside: tempfile::TempDir,
}

impl LinkedFile {
    pub(super) fn new(root: &Root) -> Self {
        let outside = tempfile::tempdir().expect("directory created");
        let link = outside.path().join("link");
        fs::write(&link, "old").expect("file written");
        fs::hard_link(&link, root.path().join("file")).expect("link created");
        block(root.sync_fully(None)).expect("the root can be read");
        Self { link, _outside: outside }
    }

    // <llm-prose>
    /// `SyncMode::Events` skips uncovered paths, so the next sync sees the change only if
    /// `file` was reported.
    // </llm-prose>
    #[track_caller]
    pub(super) fn assert_reported(&self, root: &Root) {
        block(root.update(SyncMode::Events, None)).expect("the root can be read");
        let size = fs::metadata(&self.link).expect("file exists").len();
        let name = RelPath::new(b"file").expect("the name is valid");
        let view = root.view_for_test();
        let file = view.file(&name).expect("the file is there");
        assert_eq!(file.stat().map(|stat| stat.size), Some(size));
    }
}

// <llm-prose>
// Two hard links make `file` uncovered so watchgoose runs background checks, and an
// active `wait` ensures another check is always scheduled.
// </llm-prose>
#[test]
fn the_status_says_when_the_next_check_is_due() {
    let test = TestRoot::new();
    let root = &test.root;
    let _linked = LinkedFile::new(root);
    let after = root.view_for_test().clock();
    let never = Wait { after, settle: Duration::MAX, timeout: None };
    let status = block(async {
        let mut waiting = pin!(root.watched.wait(never));
        select! {
            biased;
            _ = &mut waiting => panic!("nothing settles for that long"),
            () = ready(()) => {}
        }
        root.status().await
    });
    let checks = status.as_object().and_then(|status| status.get("watchgoose_checks"));
    let checks = checks.and_then(Value::as_object).expect("the root is watched");
    for name in ["last_took_ms", "ms_since_last", "ms_until_next"] {
        assert!(checks[name].as_unsigned().is_some(), "{name}: {checks:?}");
    }
}

pub(super) fn files_since(since: Value, field: &str) -> Arc<Query> {
    parse_query(&[
        ("since", since),
        ("expression", Value::Array(["type", "f"].map(Value::text).to_vec())),
        ("fields", Value::Array(vec![Value::text(field)])),
    ])
}

pub(super) fn listed(output: QueryOutput) -> Vec<String> {
    let Value::Array(files) = output.files.into() else { panic!("it is a list") };
    let name = |file: &Value| {
        let name = file.as_string().expect("the row is a name");
        String::from_utf8(name.to_vec()).expect("the name is UTF-8")
    };
    let mut names: Vec<String> = files.iter().map(name).collect();
    names.sort_unstable();
    names
}

#[test]
fn an_answer_with_only_doubts_needs_a_job() {
    let test = TestRoot::new();
    test.create_linked("a.c");
    let evaluation = |since: Tick| {
        let clock = Clock { era: test.root.era, tick: since };
        Evaluation {
            root: Arc::clone(&test.root),
            query: files_since(Value::text(clock.to_string()), "name"),
            audience: Audience::Client,
            scope: Scope::Requested { cursor: None },
            caller: Caller::internal(),
        }
    };
    while !test.has_doubt("a.c") {
        fs::write(test.root.path().join("a.c"), "").expect("file written");
        for _ in 0..2 {
            block(test.root.sync_fully(None)).expect("the root can be read");
        }
    }
    let now = test.root.latest_clock().tick;
    let answer = evaluation(now)
        .answer_without_changes(&test.root.snapshot_for_test())
        .expect("the query works");
    assert!(answer.is_none());
}

#[test]
fn a_query_whose_client_leaves_moves_no_cursor() {
    let test = TestRoot::new();
    let root = &test.root;
    let gone = CancellationToken::new();
    let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
    root.hooks().before_cursor_moves = Some(Box::new(move || gone.cancel()));
    let query = files_since(Value::text("n:c"), "name");
    let output = block(root.query(&query, &caller)).map(drop);
    assert_eq!(output, Err(CommandError::query_exec("the client has left")));
    assert!(block(root.cursors()).is_empty());
}

#[test]
fn a_query_without_changes_needs_no_job() {
    let runtime = small_runtime();
    let test = TestRoot::on_runtime("{}", runtime.handle().clone());
    let root = &test.root;
    let mut query = parse_query(&[("sync_timeout", Value::Int(0))]);
    Arc::make_mut(&mut query).since = Some(ClockSpec::Clock(root.latest_clock()));
    let release = block_pool(&runtime);
    let output = runtime.block_on(root.query(&query, &Caller::internal()));
    let output = output.expect("the query is valid");
    assert!(output.files.is_empty());
    assert!(!output.is_fresh_instance);
    drop(release);

    fs::write(root.path().join("file"), "").expect("file written");
    runtime.block_on(root.sync_fully(None)).expect("the root can be read");
    let output = runtime.block_on(root.query(&query, &Caller::internal()));
    assert!(!output.expect("the query is valid").files.is_empty());
}

#[test]
fn a_settle_that_runs_out_of_time_during_a_sync_says_so() {
    let test = TestRoot::new();
    let settle =
        Settle { period: Duration::from_millis(20), timeout: Duration::from_secs(60) };
    test.root.hooks().next_failure = Some(FAILED_SYNC);
    let error = block(test.root.wait_until_settled(settle));
    let error = error.expect_err("the sync fails");
    let expected = "timed out waiting for settle 20ms in 60000ms";
    assert!(error.to_string().ends_with(expected), "{error}");
}

#[test]
fn a_query_ends_when_its_client_leaves() {
    let test = TestRoot::new();
    let root = &test.root;
    // <llm-prose>
    // Watchgoose distrusts timestamps under two seconds old, so a new root can be
    // reported as changed again during that window. That would wake the query below and
    // hide a bug where a sleeping query ignores its client leaving.
    // </llm-prose>
    let quiet =
        Settle { period: Duration::from_secs(3), timeout: Duration::from_secs(60) };
    block(root.wait_until_settled(quiet)).expect("nothing changes");
    root.hooks().requested_modes.clear();
    let left = Err(CommandError::query_exec("the client has left"));
    let week = Value::Int(7 * 24 * 60 * 60 * 1000);
    let settle = [("settle_period", week.clone()), ("settle_timeout", week)];
    let gone = CancellationToken::new();
    let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
    thread::scope(|scope| {
        let query = parse_query(&settle);
        let waiting = scope.spawn(move || block(root.query(&query, &caller)).map(drop));
        while wait_for_mode(root) != SyncMode::Normal {}
        gone.cancel();
        assert_eq!(waiting.join().expect("the query doesn't panic"), left);
    });

    fs::write(root.path().join("file"), "").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let gone_caller = Caller::client(gone, AcceptedStrings::Any);
    let no_files = ("expression", Value::text("false"));
    for spec in [
        vec![],
        vec![no_files.clone()],
        vec![no_files.clone(), ("glob", Value::Array(vec![Value::text("other")]))],
        vec![no_files, ("glob", Value::Array(vec![Value::text("no directory/?")]))],
        vec![("suffix", Value::text("other"))],
    ] {
        let changes = block(root.changes_since(
            &parse_query(&spec),
            None,
            Audience::Client,
            &gone_caller,
        ));
        assert_eq!(changes.map(drop), left);
    }
}

// <llm-prose>
// The files are sparse, and hashing one takes minutes.
// </llm-prose>
#[test]
fn a_query_for_hashes_ends_when_the_client_leaves() {
    for files in [1, 8] {
        let test = TestRoot::new();
        let root = &test.root;
        for index in 0..files {
            let file = fs::File::create(root.path().join(index.to_string()));
            file.expect("file created").set_len(1 << 40).expect("size set");
        }
        block(root.update(SyncMode::Crawl, None)).expect("the root can be read");
        let query = files_since(Value::Null, "content.sha1hex");
        let gone = CancellationToken::new();
        let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
        let result = block(async {
            let mut asking = pin!(root.query(&query, &caller));
            // <llm-prose>
            // The cache lookup happens right before reading the file, so a miss means
            // hashing has started.
            // </llm-prose>
            let has_started = async {
                while root.hash_stats().misses == 0 {
                    yield_now().await;
                }
            };
            select! {
                result = &mut asking => result,
                () = has_started => {
                    gone.cancel();
                    asking.await
                }
            }
        });
        let left = CommandError::query_exec("the client has left");
        assert_eq!(result.map(drop), Err(left), "{files} files");
        // <llm-prose>
        // The query can return before its job exits, and the job holds a clone of
        // `query`, so we wait until only our `Arc` remains.
        // </llm-prose>
        let deadline = Instant::now() + Duration::from_secs(60);
        while Arc::strong_count(&query) > 1 {
            assert!(Instant::now() < deadline, "the hashing ends");
            thread::yield_now();
        }
        assert_eq!(root.hash_stats().misses, 1, "no other file is hashed");
    }
}

#[test]
fn a_search_checks_for_its_client_with_files_that_it_doesnt_want() {
    const FILES: usize = 100;
    let test = TestRoot::new();
    let root = &test.root;
    fs::create_dir_all(root.path().join("dir/sub")).expect("directories created");
    for index in 0..FILES {
        let file = root.path().join(format!("dir/sub/{index}"));
        fs::write(file, "").expect("file written");
    }
    block(root.sync_fully(None)).expect("the root can be read");
    let globs = Value::Array(vec![Value::text("dir/*/none")]);
    let query = parse_query(&[("glob", globs)]);
    let view = root.view_for_test();
    let now = root.now(&view);
    let horizon = Horizon { era: root.era, now, forgotten: view.forgotten() };
    let context =
        RenderContext { root: root.on_disk(), hashes: &root.hashes, era: root.era };
    let caller = Caller::internal();
    let baseline = Baseline::Fresh;
    let audience = Audience::Client;
    let search =
        Search::run(&query, view, baseline, horizon, audience, &context, &caller);
    let checks = search.expect("the query works").checks;
    assert!(checks >= FILES, "{checks} checks");
}

#[test]
fn an_access_time_is_the_current_one() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    let file = fs::File::create(&path).expect("file created");
    let set_accessed = move |secs: u64| {
        let time = UNIX_EPOCH + Duration::new(secs, 123_456_789);
        file.set_times(FileTimes::new().set_accessed(time)).expect("time set");
    };
    set_accessed(1_000);
    block(root.sync_fully(None)).expect("the root can be read");
    root.hooks().after_search = Some(Box::new(move || set_accessed(2_000)));
    let names = ["atime", "atime_ms", "atime_us", "atime_ns", "atime_f"];
    let names = names.map(Value::text).to_vec();
    let query = parse_query(&[("fields", Value::Array(names))]);
    let output = block(root.query(&query, &Caller::internal()));
    let files = Value::from(output.expect("the query is valid").files);
    let Value::Table(files) = files else { panic!("there are several fields") };
    let expected = [
        Value::Int(2_000),
        Value::Int(2_000_123),
        Value::Int(2_000_123_456),
        Value::Int(2_000_123_456_789),
        Value::Real(2_000.123_456_789),
    ];
    assert_eq!(files.cells, expected);
}

#[test]
fn a_change_during_a_query_is_in_the_next_answer() {
    let test = TestRoot::new();
    let root = &test.root;
    let changed = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(changed.path().join("late"), "").expect("file written");
        block(changed.sync_fully(None)).expect("the root can be read");
    }));
    let run = |position: Option<Position>| {
        let output = block(root.changes_since(
            &parse_query(&[]),
            position,
            Audience::Trigger,
            &Caller::internal(),
        ));
        output.expect("the query is valid")
    };
    let first = run(None);
    assert_eq!(first.names, []);
    let second = run(Some(first.position()));
    let names: Vec<_> = second.names.iter().map(RowName::as_bytes).collect();
    assert_eq!(names, [b"late"]);
}

#[test]
fn a_slow_query_doesnt_hold_up_syncs() {
    let test = TestRoot::new();
    let root = &test.root;
    let (search, is_searching) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    root.hooks().after_search = Some(Box::new(move || {
        search.send(()).expect("the test waits for this");
        released.recv().expect_err("nothing is sent");
    }));
    thread::scope(|scope| {
        let slow =
            scope.spawn(|| block(root.query(&parse_query(&[]), &Caller::internal())));
        is_searching.recv_timeout(Duration::from_secs(60)).expect("it searches");
        fs::write(root.path().join("file"), "").expect("file written");
        let limit = TimeLimit::new(Duration::from_secs(60));
        let synced = block(root.sync_fully(Some(limit)));
        drop(release);
        synced.map(drop).expect("the root can be read");
        slow.join().expect("no panic").expect("the query is valid");
    });
}

#[test]
fn subscriptions_and_triggers_keep_a_root() {
    let test = TestRoot::new();
    let root = &test.root;
    let much_later = || {
        let age = root.settings.idle_reap_age.expect("there is a default");
        Instant::now() + 2 * age
    };
    let is_kept = |answer| match answer {
        IdleAnswer::Ended => false,
        IdleAnswer::AskAgain(_) => true,
    };
    let (subscriber, _) = subscribe(root);
    assert!(is_kept(test.end_if_idle(much_later())));
    let before = Instant::now();
    drop(subscriber);
    let age = root.settings.idle_reap_age.expect("there is a default");
    let IdleAnswer::AskAgain(Some(idle_at)) = test.end_if_idle(before) else {
        panic!("the root has just been used");
    };
    assert!(idle_at >= before + age, "the idle time has just begun");

    add_trigger(&test).expect("the root is watched");
    assert!(is_kept(test.end_if_idle(much_later())));
    let name = TriggerName::new("t").expect("the name is short");
    assert_eq!(block(test.registry.remove_trigger(root, &name)), Ok(true));
    assert_eq!(test.end_if_idle(much_later()), IdleAnswer::Ended);
}

// <llm-prose>
// After the first sync fails, the root hasn't settled yet during the second sync, so the
// trigger has to notice on its own once the root settles.
// </llm-prose>
#[test]
fn a_trigger_first_runs_after_a_sync_that_works() {
    let test = TestRoot::with_config(r#"{"settle": 2000}"#);
    let root = &test.root;
    fs::write(root.path().join("file"), "").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let outside = tempfile::tempdir().expect("directory created");
    let output = outside.path().join("output");
    let command = [Value::text("touch"), Value::path(&output)];
    let definition = Value::object([
        ("name", Value::text("t")),
        ("command", Value::Array(command.to_vec())),
    ]);
    let spec = TriggerSpec::parse(TriggerDefinition::new(definition), root);
    root.hooks().requested_modes.clear();
    root.hooks().next_failure = Some(FAILED_SYNC);
    let spec = spec.expect("the trigger is valid");
    block(test.registry.set_trigger(root, spec)).expect("the root is watched");
    wait_until("the command runs", || output.exists());
    let modes = mem::take(&mut root.hooks().requested_modes);
    assert_eq!(modes, [SyncMode::Normal, SyncMode::Normal]);
    block(test.registry.end_watch(root, "the test ends it"))
        .expect("the registry is running");
}

#[test]
fn nothing_can_be_added_once_the_watch_has_ended() {
    let end_with_watch_del = |test: &TestRoot| {
        assert_eq!(
            block(test.registry.end_watch(&test.root, "the test ends it")),
            Ok(true)
        );
    };
    let shut_down = |test: &TestRoot| {
        block(test.registry.shut_down());
    };
    for end in [&end_with_watch_del as &dyn Fn(&TestRoot), &shut_down] {
        let test = TestRoot::new();
        end(&test);
        let (events, _) = EventSender::new();
        let name = SubscriptionName::new("sub");
        let error = block(test.root.subscribe(name, None, Value::Null, events));
        error.expect_err("the watch has ended");
        add_trigger(&test).expect_err("the watch has ended");
    }
}

#[test]
fn a_daemon_that_exits_unwatches_its_roots() {
    let test = TestRoot::new();
    block(test.registry.shut_down());
    let error = block(test.root.watched.sync(SyncMode::Events, None));
    error.expect_err("the library doesn't watch the root any more");
}

#[test]
fn a_setting_makes_every_query_crawl() {
    for (config, chosen) in [
        (r#"{"watchgoose_always_crawl": false}"#, SyncMode::Normal),
        (r#"{"watchgoose_always_crawl": true}"#, SyncMode::Crawl),
    ] {
        let test = TestRoot::with_config(config);
        let root = &test.root;
        let take_modes = || mem::take(&mut root.hooks().requested_modes);
        take_modes();
        let long_enough = Freshness::Within(Duration::from_secs(60));
        block(root.sync(long_enough, Instant::now())).expect("the root can be read");
        assert_eq!(take_modes(), [chosen]);
        block(root.sync(Freshness::AllowStale, Instant::now()))
            .expect("the root has been read");
        assert_eq!(take_modes(), [SyncMode::None]);
        block(root.recrawl()).expect("the root can be read");
        assert_eq!(take_modes(), [SyncMode::Crawl]);
        let settle = Settle { period: Duration::ZERO, timeout: Duration::from_secs(60) };
        block(root.wait_until_settled(settle)).expect("nothing changes");
        assert_eq!(take_modes(), [chosen]);

        add_trigger(&test).expect("the root is watched");
        assert_eq!(wait_for_mode(root), chosen);
        block(root.inspect(|actor| actor.look = Look::SyncAt(Instant::now())));
        assert_eq!(wait_for_mode(root), SyncMode::Events, "nobody asks for this one");
    }
}

#[test]
fn only_losing_the_root_ends_the_watch() {
    let path = PathBuf::from("/root");
    for (error, expected) in [
        (RawErrno::NOENT, true),
        (RawErrno::NOTDIR, true),
        (RawErrno::LOOP, true),
        (RawErrno::STALE, true),
        (RawErrno::PERM, true),
        (RawErrno::ACCESS, true),
        (RawErrno::MFILE, false),
        (RawErrno::NFILE, false),
        (RawErrno::NOMEM, false),
        (RawErrno::IO, false),
    ] {
        let error = Errno::from_unix(error.raw_os_error());
        let unavailable = LibraryError::RootUnavailable { root: path.clone(), error };
        let unreadable = SyncError::from(unavailable);
        assert_eq!(unreadable.ends_watch(), expected, "{error}");
        assert_eq!(
            unreadable.to_string(),
            format!("opendir(/root) -> {error}. Root is inaccessible"),
        );
    }
    // <llm-prose>
    // Windows error 5 is access denied, and 303 means a delete is pending while a program
    // still has the file open. A pending delete can still be canceled, so we keep the
    // watch.
    // </llm-prose>
    for (error, expected) in [
        (Errno::new(ErrnoKind::Denied, 5), true),
        (Errno::new(ErrnoKind::Busy, 303), false),
    ] {
        let unavailable = LibraryError::RootUnavailable { root: path.clone(), error };
        assert_eq!(SyncError::from(unavailable).ends_watch(), expected, "{error:?}");
    }
}

#[test]
fn a_command_that_has_just_arrived_keeps_an_idle_root() {
    let test = TestRoot::new();
    let root = &test.root;
    let age = root.settings.idle_reap_age.expect("there is a default");
    let much_later = Instant::now() + 2 * age;
    let command = block(test.registry.resolve(root.path(), IfNotWatched::Fail));
    let command = command.expect("the root is watched");
    let answer = test.end_if_idle(much_later);
    let recheck = Duration::from_secs(3600);
    assert_eq!(answer, IdleAnswer::AskAgain(Some(much_later + recheck)));
    assert_eq!(watched_paths(&test.registry), [root.path()]);
    drop(command);

    block(root.inspect(move |actor| actor.last_left = much_later));
    let answer = test.end_if_idle(much_later);
    assert_eq!(answer, IdleAnswer::AskAgain(Some(much_later + age)));
    assert_eq!(test.end_if_idle(much_later + age), IdleAnswer::Ended);
    assert_eq!(watched_paths(&test.registry), Vec::<PathBuf>::new());
}

#[test]
fn the_idle_time_starts_when_a_command_ends() {
    let test = TestRoot::new();
    let age = test.root.settings.idle_reap_age.expect("there is a default");
    let command = test.begin_command();
    let before = Instant::now();
    drop(command);
    let answer = test.end_if_idle(before + age);
    let IdleAnswer::AskAgain(Some(idle_at)) = answer else {
        panic!("the root was used after `before`: {answer:?}");
    };
    assert!(idle_at > before + age);
    assert_eq!(test.end_if_idle(idle_at), IdleAnswer::Ended);
}
