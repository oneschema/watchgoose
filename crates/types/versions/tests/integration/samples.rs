// SPDX-License-Identifier: MPL-2.0

use serde_json::json;
use watchgoose_types_versions::{
    ProtocolVersion, SchemaFingerprint,
    v1::{
        config::{
            ConfigFile, DaemonConfig, DaemonSettings, FullCrawls, IgnoreRule,
            IgnoreSource, IgnoredPart, RootConfig, Setting, SettingSource,
        },
        daemon_status::{DaemonStatus, LogTarget, ProcessMemory},
        error::{SystemError, SystemErrorKind},
        hello::{HelloAnswer, InstanceId, RequestOptions},
        limits::{Limit, LimitKind},
        native_stat::NativeFileId,
        path_status::{
            DeletedPath, Directory, DirectoryContents, DiskEntry, Entry, IgnoredPath,
            InView, KnownPath, OnDisk, PathCoverage, PathState, PathStatus, PresentPath,
            UncoveredPath, WatchedPath,
        },
        paths::PathBytes,
        root_status::{
            AssertedState, CheckStatus, EventLosses, EventProblem, EventSource,
            EventStatus, FailingTree, FinishedRun, FirstRead, LastCheck, LossReason,
            QueryStatus, QueryTimes, ReadTree, RootState, RootStatus, RunOutcome, Signal,
            StatePhase, Subscription, TreeSize, TreeState, Trigger, TriggerDefinition,
            TriggerRun, UnreadablePath, UnreadablePaths, WatchedRoot, WholeTreeReads,
        },
        stat::{
            Access, DeviceId, FileId, FileKind, GroupId, Permissions, Stat, Timestamp,
            UnixAccess, UserId, WindowsAccess,
        },
        uncovered::{
            LookedAtBy, Refusal, UncoveredExample, UncoveredGroup, UncoveredReason,
        },
        units::{ByteSize, Micros, Millis, ProcessId, Unsigned},
    },
};

pub fn path(path: &str) -> PathBytes {
    PathBytes(path.as_bytes().to_vec())
}

pub fn denied() -> SystemError {
    SystemError {
        kind: SystemErrorKind::Denied,
        code: Some(13),
        message: "Permission denied (os error 13)".to_owned(),
    }
}

fn by_default<T>(value: T) -> Setting<T> {
    Setting { value, source: SettingSource::Default }
}

pub fn hello_answers() -> Vec<HelloAnswer> {
    let complete = HelloAnswer {
        protocol_versions: vec![ProtocolVersion::INITIAL],
        daemon_version: "0.1.0".to_owned(),
        instance_id: InstanceId("00112233445566778899aabbccddeeff".to_owned()),
        fingerprint: Some(SchemaFingerprint("0123456789abcdef".to_owned())),
        root_directory: Some(NativeFileId {
            dev: Unsigned(66_306),
            ino: Unsigned(2),
            ino_high: Unsigned(0),
        }),
        program_modified: Some(Timestamp { secs: 1_798_592_400, nanos: 5 }),
    };
    let with_nulls = HelloAnswer {
        fingerprint: None,
        root_directory: None,
        program_modified: None,
        ..complete.clone()
    };
    vec![complete, with_nulls]
}

pub fn request_options() -> Vec<RequestOptions> {
    vec![
        RequestOptions { protocol_version: None, fingerprint: None },
        RequestOptions {
            protocol_version: Some(ProtocolVersion::INITIAL),
            fingerprint: Some(SchemaFingerprint("0123456789abcdef".to_owned())),
        },
    ]
}

// --- Roots ---

fn root_config() -> RootConfig {
    RootConfig {
        always_crawl: by_default(false),
        content_hash_max_items: by_default(131_072),
        content_hash_warming: Setting {
            value: true,
            source: SettingSource::Other("a_newer_one".to_owned()),
        },
        gc_age_ms: by_default(Millis(43_200_000)),
        gc_interval_ms: by_default(None),
        idle_timeout_ms: Setting {
            value: Some(Millis(1000)),
            source: SettingSource::Project,
        },
        ignored: vec![
            IgnoreRule {
                directory: path("target"),
                part: IgnoredPart::Directory,
                source: IgnoreSource::UserIgnoreDirs,
            },
            IgnoreRule {
                directory: path("out"),
                part: IgnoredPart::Directory,
                source: IgnoreSource::Other("a_newer_one".to_owned()),
            },
            IgnoreRule {
                directory: path(".git"),
                part: IgnoredPart::Directory,
                source: IgnoreSource::DefaultIgnoreVcs,
            },
        ],
        settle_ms: by_default(Millis(20)),
        suppress_recrawl_warnings: by_default(false),
    }
}

fn checks() -> CheckStatus {
    CheckStatus {
        last: Some(LastCheck { started_ago_ms: Millis(4000), took_us: Micros(150) }),
        next_due_ms: Some(Millis(6000)),
        pause_ms: Millis(10_000),
    }
}

fn no_checks() -> CheckStatus {
    CheckStatus { last: None, next_due_ms: None, pause_ms: Millis(10_000) }
}

fn quiet_root(tree: TreeState, source: EventSource) -> WatchedRoot {
    WatchedRoot {
        tree,
        watched_for_ms: Millis(12_000),
        size: TreeSize { files: 0, directories: 0, deleted: 0 },
        events: EventStatus {
            source,
            registered: 0,
            received: 0,
            losses: None,
            problem: None,
        },
        queries: QueryStatus { count: 0, running: 0, times: None },
        checks: no_checks(),
        uncovered: Vec::new(),
        unreadable: UnreadablePaths { count: 0, examples: Vec::new() },
        subscriptions: Vec::new(),
        triggers: Vec::new(),
        states: Vec::new(),
        config: root_config(),
        limits: Vec::new(),
    }
}

fn uncovered_groups() -> Vec<UncoveredGroup> {
    let full = SystemError {
        kind: SystemErrorKind::Other,
        code: Some(28),
        message: "No space left on device (os error 28)".to_owned(),
    };
    let queries = LookedAtBy::QueriesAndChecks;
    let checks = LookedAtBy::OnlyChecks;
    let refused = |error, limit| UncoveredReason::Refused(Refusal { error, limit });
    let reasons = [
        (refused(full, Some(LimitKind::InotifyWatches)), queries),
        (refused(denied(), None), queries),
        (UncoveredReason::NoEvents, queries),
        (UncoveredReason::Unreadable, queries),
        (UncoveredReason::SeveralLinks, queries),
        (UncoveredReason::MountPoint, queries),
        (UncoveredReason::KeepsChanging, queries),
        (UncoveredReason::Unsettled, checks),
        (UncoveredReason::Unregistered, checks),
        (UncoveredReason::UnreportedDeletes, checks),
        (UncoveredReason::Other("a_newer_one".to_owned()), checks),
    ];
    let group = |(reason, looked_at_by)| UncoveredGroup {
        reason,
        looked_at_by,
        count: 2,
        examples: [path("/home/user/src/a"), PathBytes(b"/home/user/\xff".to_vec())]
            .map(|path| UncoveredExample { path })
            .into(),
    };
    reasons.into_iter().map(group).collect()
}

fn busy_root() -> WatchedRoot {
    let mut uncovered = uncovered_groups();
    for group in &mut uncovered {
        group.examples.truncate(1);
    }
    let read = TreeState::Read(ReadTree {
        sync_running_for_ms: Some(Millis(3)),
        lacks_changes: true,
    });
    let state = |name: &str, phase| AssertedState { name: name.to_owned(), phase };
    WatchedRoot {
        size: TreeSize { files: 30_000, directories: 1200, deleted: 7 },
        events: EventStatus {
            source: EventSource::Inotify,
            registered: 1201,
            received: 90_000,
            losses: Some(EventLosses {
                count: 3,
                last_ago_ms: Millis(120_000),
                last_reason: LossReason::EventsDropped,
            }),
            problem: Some(EventProblem::ReadsWholeTree(WholeTreeReads {
                reason: LossReason::EventsDropped,
                syncs_in_a_row: 3,
            })),
        },
        queries: QueryStatus {
            count: 87,
            running: 1,
            times: Some(QueryTimes {
                usual_us: Micros(1300),
                slowest_us: Micros(2_345_678),
            }),
        },
        checks: checks(),
        uncovered,
        unreadable: UnreadablePaths {
            count: 1,
            examples: vec![UnreadablePath {
                path: path("/home/user/src/secret"),
                error: denied(),
            }],
        },
        subscriptions: vec![
            Subscription { name: "jj".to_owned(), process_id: Some(ProcessId(4123)) },
            Subscription { name: "editor".to_owned(), process_id: None },
        ],
        triggers: triggers(),
        states: vec![
            state("hg.update", StatePhase::Entering),
            state("hg.transaction", StatePhase::Asserted),
            state("other", StatePhase::Leaving),
        ],
        limits: vec![Limit {
            kind: LimitKind::InotifyWatches,
            used_by_watchgoose: 1201,
            allowed: Some(8192),
        }],
        ..quiet_root(read, EventSource::Inotify)
    }
}

fn triggers() -> Vec<Trigger> {
    let quiet = Trigger {
        name: "quiet".to_owned(),
        definition: None,
        was_restored: true,
        running: None,
        last_run: None,
    };
    let definition = TriggerDefinition {
        command: vec![path("make"), path("a b")],
        relative_root: Some(path("src")),
        expression: Some(json!([
            "anyof",
            ["match", "*.c", "wholename"],
            ["size", "gt", 5]
        ])),
    };
    let build = Trigger {
        name: "build".to_owned(),
        definition: Some(definition),
        was_restored: false,
        running: Some(TriggerRun { started_ago_ms: Millis(3000), files: 2 }),
        last_run: None,
    };
    let all_files = TriggerDefinition {
        command: vec![path("x")],
        relative_root: None,
        expression: None,
    };
    let kill = Signal { number: 9, name: Some("SIGKILL".to_owned()) };
    let outcomes = [
        RunOutcome::Exited(1),
        RunOutcome::Signalled(kill),
        RunOutcome::NotStarted(Some("can't run make".to_owned())),
        RunOutcome::NotStarted(None),
        RunOutcome::Replaced,
        RunOutcome::Unknown(denied()),
        RunOutcome::Other("a_newer_one".to_owned()),
    ];
    let ended = outcomes.into_iter().map(|outcome| Trigger {
        definition: Some(all_files.clone()),
        last_run: Some(FinishedRun {
            ended_ago_ms: Millis(12_000),
            took_ms: Millis(150),
            files: 1,
            outcome,
        }),
        ..quiet.clone()
    });
    [quiet.clone(), build].into_iter().chain(ended).collect()
}

pub fn root_statuses() -> Vec<RootStatus> {
    let watched = |root| RootState::Watched(Box::new(root));
    let reading =
        TreeState::FirstRead(FirstRead { running_for_ms: Some(Millis(12_000)) });
    let failing = TreeState::Failing(FailingTree {
        error: denied(),
        failing_for_ms: Some(Millis(180_000)),
    });
    let lossy = |source, last_reason| {
        let read =
            TreeState::Read(ReadTree { sync_running_for_ms: None, lacks_changes: false });
        let mut root = quiet_root(read, source);
        let last_ago_ms = Millis(1);
        root.events.losses = Some(EventLosses { count: 1, last_ago_ms, last_reason });
        root
    };
    let mut without_journal =
        quiet_root(reading.clone(), EventSource::ReadDirectoryChanges);
    without_journal.events.problem = Some(EventProblem::JournalUnusable(denied()));
    let mut with_unknown_problem = quiet_root(reading.clone(), EventSource::Inotify);
    with_unknown_problem.events.problem =
        Some(EventProblem::Other("a_newer_one".to_owned()));
    let states = [
        RootState::NotWatched,
        RootState::Restoring,
        RootState::Ended("watch-del".to_owned()),
        watched(busy_root()),
        watched(quiet_root(failing, EventSource::FsEvents)),
        watched(without_journal),
        watched(with_unknown_problem),
        watched(lossy(EventSource::Inotify, LossReason::Other("a_newer_one".to_owned()))),
        watched(lossy(EventSource::EventPorts, LossReason::OutOfMemory)),
        watched(lossy(EventSource::EventPorts, LossReason::LossUnknown(denied()))),
        watched(lossy(
            EventSource::Other("a_newer_one".to_owned()),
            LossReason::OutOfMemory,
        )),
        watched(lossy(EventSource::FsEvents, LossReason::TimedOut)),
        watched(lossy(EventSource::FsEvents, LossReason::TooManyEvents)),
        watched(lossy(EventSource::Inotify, LossReason::TooManyPaths)),
        watched(lossy(EventSource::Inotify, LossReason::SystemCall(denied()))),
    ];
    let root = |state| RootStatus { path: path("/home/user/src"), state };
    states.into_iter().map(root).collect()
}

pub fn statuses_of_odd_paths() -> [RootStatus; 1] {
    let odd = PathBytes(b"/home/user/\xff".to_vec());
    [RootStatus { path: odd, state: RootState::NotWatched }]
}

// --- Daemon ---

pub fn daemon_statuses() -> Vec<DaemonStatus> {
    let config = DaemonConfig {
        file: Some(ConfigFile {
            path: Some(path("/home/user/config.toml")),
            exists: true,
        }),
        settings: DaemonSettings {
            always_crawl: by_default(false),
            full_crawls: by_default(FullCrawls::Refuse),
            idle_timeout_ms: by_default(Some(Millis(432_000_000))),
            ignore_dirs: Setting {
                value: vec![path("target")],
                source: SettingSource::User,
            },
            max_open_directories: by_default(None),
            only_watch_directories_with: Setting {
                value: Some(vec![".git".to_owned()]),
                source: SettingSource::User,
            },
            settle_ms: by_default(Millis(20)),
            start_daemon_with: Setting {
                value: Some(path("/usr/local/bin/start-watchgoose")),
                source: SettingSource::User,
            },
        },
    };
    let limit = |kind, allowed| Limit { kind, used_by_watchgoose: 5, allowed };
    let busy = DaemonStatus {
        daemon_version: "0.1.0".to_owned(),
        program_modified: None,
        process_id: ProcessId(41_327),
        uptime_ms: Millis(190_800_000),
        memory: Some(ProcessMemory {
            now: ByteSize(84_300_000),
            peak: ByteSize(90_000_000),
        }),
        socket: Some(path("/run/user/1000/watchgoose/sock")),
        log: LogTarget::File(Some(path("/home/user/.local/state/watchgoose/log"))),
        config: config.clone(),
        limits: vec![
            limit(LimitKind::InotifyWatches, Some(8192)),
            limit(LimitKind::OpenDirectories, Some(4096)),
            limit(LimitKind::PortEvents, None),
            limit(LimitKind::Other("a_newer_one".to_owned()), None),
        ],
        roots: root_statuses().into_iter().take(2).collect(),
    };
    let quiet = DaemonStatus {
        memory: None,
        log: LogTarget::Stderr,
        config: DaemonConfig { file: None, ..config },
        limits: Vec::new(),
        roots: Vec::new(),
        ..busy.clone()
    };
    let elsewhere =
        DaemonStatus { log: LogTarget::Other("a_newer_one".to_owned()), ..quiet.clone() };
    vec![busy, quiet, elsewhere]
}

// --- Paths ---

pub fn path_statuses() -> Vec<PathStatus> {
    let root = || path("/home/user/src");
    let stat = |kind| Stat {
        kind,
        size: ByteSize(12_345),
        access: Access::Unix(UnixAccess {
            permissions: Permissions(0o644),
            user: UserId(1000),
            group: GroupId(u32::MAX),
        }),
        links: 1,
        modified: Timestamp { secs: -2, nanos: 500_000_000 },
        changed: Timestamp { secs: i64::MAX, nanos: 999_999_999 },
        created: None,
        device: DeviceId(u64::MAX),
        file: FileId(7),
    };
    let on_windows = Stat {
        access: Access::Windows(WindowsAccess { read_only: true }),
        created: Some(Timestamp { secs: i64::MIN, nanos: 0 }),
        file: FileId(u128::MAX),
        ..stat(FileKind::Dir)
    };
    let disk = |stat| OnDisk::Present(DiskEntry { stat, target: None });
    let file = Entry::File(stat(FileKind::File));
    let watched_in = |tree, event_problem, on_disk, known| {
        PathState::Watched(Box::new(WatchedPath {
            root: root(),
            tree,
            event_problem,
            on_disk,
            known,
            ignored_contents: None,
            checks: checks(),
        }))
    };
    let watched = |in_view, on_disk, coverage| {
        let read =
            TreeState::Read(ReadTree { sync_running_for_ms: None, lacks_changes: false });
        let known = Some(KnownPath { in_view, coverage });
        watched_in(read, None, on_disk, known)
    };
    let present =
        |entry| InView::Present(PresentPath { entry, found_ago_ms: Some(Millis(3000)) });
    let covered = |entry| {
        let on_disk = disk(stat(FileKind::File));
        watched(present(entry), on_disk, PathCoverage::Covered)
    };
    let mut states = vec![
        PathState::NotWatched,
        PathState::Restoring(root()),
        PathState::Ignored(Box::new(IgnoredPath {
            root: root(),
            rule: root_config().ignored.pop().expect("there is a rule"),
            on_disk: OnDisk::Present(DiskEntry {
                stat: stat(FileKind::Symlink),
                target: Some(path("../target")),
            }),
        })),
        watched_in(
            TreeState::FirstRead(FirstRead { running_for_ms: None }),
            None,
            OnDisk::Missing,
            None,
        ),
        watched_in(
            TreeState::Failing(FailingTree {
                error: SystemError {
                    kind: SystemErrorKind::Other,
                    code: None,
                    message: "the file system doesn't respond".to_owned(),
                },
                failing_for_ms: None,
            }),
            Some(EventProblem::JournalUnusable(denied())),
            OnDisk::Unknown("the file system doesn't respond".to_owned()),
            Some(KnownPath {
                in_view: InView::NeverSeen,
                coverage: PathCoverage::Covered,
            }),
        ),
        watched(
            InView::Deleted(DeletedPath {
                last_known: Some(on_windows),
                found_ago_ms: Some(Millis(90_000)),
            }),
            disk(stat(FileKind::File)),
            PathCoverage::Uncovered(UncoveredPath {
                reason: UncoveredReason::Unreadable,
                looked_at_by: LookedAtBy::QueriesAndChecks,
                directory: Some(path("/home/user/src/secret")),
            }),
        ),
        watched(
            present(file.clone()),
            disk(stat(FileKind::File)),
            PathCoverage::Uncovered(UncoveredPath {
                reason: UncoveredReason::Unregistered,
                looked_at_by: LookedAtBy::OnlyChecks,
                directory: None,
            }),
        ),
    ];
    let directory = |stat, contents| Entry::Directory(Directory { stat, contents });
    let ignored = root_config().ignored.pop().expect("there is a rule");
    let kinds = [
        FileKind::File,
        FileKind::Dir,
        FileKind::Symlink,
        FileKind::Fifo,
        FileKind::Socket,
        FileKind::CharDevice,
        FileKind::BlockDevice,
        FileKind::Door,
        FileKind::Unknown,
    ];
    states.extend(kinds.map(|kind| covered(Entry::File(stat(kind)))));
    states.extend(
        [
            directory(None, DirectoryContents::Entries(3)),
            directory(Some(on_windows), DirectoryContents::Ignored(ignored)),
            directory(Some(on_windows), DirectoryContents::Unreadable(denied())),
            Entry::Unreadable(denied()),
        ]
        .map(covered),
    );
    let status = |state| PathStatus { path: path("/home/user/src/a"), state };
    states.into_iter().map(status).collect()
}
