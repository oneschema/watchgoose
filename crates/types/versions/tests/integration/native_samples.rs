// SPDX-License-Identifier: MPL-2.0

use crate::samples::{denied, path};
use watchgoose_types_versions::{
    ProtocolVersion, SchemaFingerprint,
    v1::{
        config::{IgnoreRule, IgnoreSource, IgnoredPart},
        error::{CantWatch, OtherBuild, RequestError, UnsupportedVersion},
        hello::InstanceId,
        native_stat::{NativeFileId, NativeStat, WindowsTime},
        paths::PathBytes,
        query::{
            Changes, Clock, CrawlReason, Delta, Doubts, FileState, Filter, LastKnown,
            OnFresh, Query, QueryResult, RemovalReason, RemovedPath, ReportedState,
            Search, SyncMode, UncoveredCount, UnreadableDir,
        },
        request::{Answer, Request, RootRequest, WatchId, WatchRequest, WatchedTree},
        root_status::{LossReason, UnreadablePath},
        stat::{FileKind, Timestamp},
        sync::{LookAgain, Sync, Synced, Wait, WaitOutcome, WillLookAgain},
        uncovered::{Refusal, UncoveredReason},
        units::{Nanos, Unsigned},
        watch::{SeenPath, StartedWatch, WatchEnd},
    },
};

const WATCH: WatchId = WatchId(Unsigned(-0x0123_4567_89ab_cdef));

fn request<T>(command: &str, request: T) -> (String, Request<T>) {
    let request = Request {
        protocol_version: ProtocolVersion::INITIAL,
        instance_id: InstanceId("00112233445566778899aabbccddeeff".to_owned()),
        request,
    };
    (command.to_owned(), request)
}

fn root_request<T>(command: &str, question: T) -> (String, Request<RootRequest<T>>) {
    request(command, RootRequest { target: tree(), question })
}

fn tree() -> WatchedTree {
    WatchedTree { root: path("/home/user/src"), watch: WATCH }
}

fn answer<T>(answer: T) -> Answer<T> {
    Answer {
        protocol_version: Some(ProtocolVersion::INITIAL),
        answer: Some(answer),
        error: None,
        watchgoose_error: None,
    }
}

fn stat(kind: FileKind) -> NativeStat {
    NativeStat {
        kind,
        id: NativeFileId {
            dev: Unsigned(66_306),
            ino: Unsigned(-1),
            ino_high: Unsigned(0),
        },
        size: Unsigned((1 << 53) + 1),
        permissions: 0o644,
        uid: 1000,
        gid: u32::MAX,
        nlink: Unsigned(1),
        mtime: Timestamp { secs: -2, nanos: 500_000_000 },
        ctime: Timestamp { secs: 1_798_592_400, nanos: 999_999_999 },
        birth: None,
    }
}

// --- Directories ---

pub fn watch_requests() -> [(String, Request<WatchRequest>); 1] {
    let watch = WatchRequest { path: path("/home/user/src"), mounts: vec![path("mnt")] };
    [request("watchgoose-watch", watch)]
}

pub fn watch_of_odd_path() -> [(String, Request<WatchRequest>); 1] {
    let odd = PathBytes(b"/home/user/\xff".to_vec());
    [request("watchgoose-watch", WatchRequest { path: odd, mounts: Vec::new() })]
}

pub fn started_watches() -> [Answer<StartedWatch>; 1] {
    let mount = |name, id| SeenPath { path: path(name), id };
    let rule =
        |directory, part, source| IgnoreRule { directory: path(directory), part, source };
    let vcs = IgnoreSource::DefaultIgnoreVcs;
    let directory = stat(FileKind::Dir).id;
    [answer(StartedWatch {
        target: tree(),
        directory,
        mounts: vec![mount("mnt", Some(directory)), mount("gone", None)],
        ignore_rules: vec![
            rule("target", IgnoredPart::Directory, IgnoreSource::UserIgnoreDirs),
            rule("out", IgnoredPart::Directory, IgnoreSource::ProjectIgnoreDirs),
            rule(".hg", IgnoredPart::Contents, IgnoreSource::ProjectIgnoreVcs),
            rule(".git", IgnoredPart::SubdirectoryContents, vcs),
            rule(
                "out",
                IgnoredPart::Directory,
                IgnoreSource::Other("a_newer_one".to_owned()),
            ),
        ],
    })]
}

pub fn watch_ends() -> [Answer<WatchEnd>; 3] {
    [
        WatchEnd::RootUnavailable(denied()),
        WatchEnd::Refused("it needs full crawls".to_owned()),
        WatchEnd::Other("watch-del".to_owned()),
    ]
    .map(answer)
}

fn clock(tick: i64) -> Clock {
    Clock { watch: WATCH, tick: Unsigned(tick) }
}

pub fn queries() -> Vec<(String, Request<RootRequest<Search>>)> {
    let plain = Query {
        since: None,
        sync: SyncMode::Normal,
        max_age: None,
        filter: Filter::Everything,
        on_fresh: OnFresh::ListFiles,
        timeout: None,
    };
    let filter = Filter::AllOf(vec![
        Filter::AnyOf(vec![Filter::Below(path("src")), Filter::Glob("*.rs".to_owned())]),
        Filter::Not(Box::new(Filter::Kind(FileKind::Dir))),
    ]);
    let full = Query {
        since: Some(clock(-1)),
        sync: SyncMode::Events,
        max_age: Some(Nanos(0)),
        filter,
        on_fresh: OnFresh::OmitFiles,
        timeout: Some(Nanos(i64::MAX as u64)),
    };
    let search =
        |query, doubts| root_request("watchgoose-query", Search { query, doubts });
    vec![search(plain, Doubts::Include), search(full, Doubts::LeaveOut)]
}

pub fn query_results() -> Vec<Answer<QueryResult>> {
    let quiet = QueryResult {
        clock: clock(7),
        changes: Changes::FreshWithoutFiles,
        has_unnamed_root_changes: false,
        uncovered: Vec::new(),
        unreadable: Vec::new(),
        crawl: None,
        events_lost_since: None,
    };
    let file = |name, state| FileState {
        path: path(name),
        state,
        created: Unsigned(1),
        changed: Unsigned(6),
    };
    let on_windows = NativeStat { birth: Some(WindowsTime(7)), ..stat(FileKind::File) };
    let secret = UnreadableDir { stat: stat(FileKind::Dir), error: denied() };
    let files = vec![
        file("a", ReportedState::Known(on_windows)),
        file("secret", ReportedState::UnreadableDir(secret)),
        file("unknown", ReportedState::Unknown(denied())),
    ];
    let removed = |name, reason| RemovedPath {
        path: path(name),
        reason,
        created: Unsigned(1),
        changed: Unsigned(6),
    };
    let last_known = LastKnown { stat: Some(stat(FileKind::File)) };
    let removed = vec![
        removed("gone", RemovalReason::Gone(last_known)),
        removed("beyond", RemovalReason::Unreachable(LastKnown { stat: None })),
        removed("filtered", RemovalReason::Filtered(stat(FileKind::Symlink))),
    ];
    let refused = Refusal { error: denied(), limit: None };
    let count = |reason, count| UncoveredCount { reason, count: Unsigned(count) };
    let busy = QueryResult {
        changes: Changes::Delta(Delta { changed: files.clone(), removed }),
        has_unnamed_root_changes: true,
        uncovered: vec![
            count(UncoveredReason::Refused(refused), 2),
            count(UncoveredReason::SeveralLinks, 1),
            count(UncoveredReason::Other("a_newer_one".to_owned()), 4),
        ],
        unreadable: vec![UnreadablePath { path: path("secret"), error: denied() }],
        crawl: Some(CrawlReason::EventsLost(LossReason::TooManyEvents)),
        events_lost_since: Some(Unsigned(5)),
        ..quiet.clone()
    };
    let fresh = QueryResult { changes: Changes::Fresh(files), ..quiet.clone() };
    [quiet, busy, fresh].map(answer).into()
}

pub fn syncs() -> [(String, Request<RootRequest<Sync>>); 2] {
    [
        Sync { mode: SyncMode::Crawl, timeout: None },
        Sync { mode: SyncMode::None, timeout: Some(Nanos(1)) },
    ]
    .map(|sync| root_request("watchgoose-sync", sync))
}

pub fn synced() -> [Answer<Synced>; 6] {
    [
        None,
        Some(CrawlReason::FirstSync),
        Some(CrawlReason::Requested),
        Some(CrawlReason::RootChanged),
        Some(CrawlReason::Other("a_newer_one".to_owned())),
        Some(CrawlReason::EventsLost(LossReason::Other("a_newer_one".to_owned()))),
    ]
    .map(|crawl| answer(Synced { clock: clock(7), crawl }))
}

pub fn waits() -> [(String, Request<RootRequest<Wait>>); 1] {
    let wait = Wait { after: clock(7), settle: Nanos(20_000_000), timeout: None };
    [root_request("watchgoose-wait", wait)]
}

pub fn wait_outcomes() -> [Answer<WaitOutcome>; 2] {
    [WaitOutcome::Changed, WaitOutcome::TimedOut].map(answer)
}

pub fn look_again() -> [(String, Request<RootRequest<LookAgain>>); 1] {
    let paths = vec![path(""), path("src/a.rs")];
    [root_request("watchgoose-look-again", LookAgain { paths })]
}

pub fn will_look_again() -> [Answer<WillLookAgain>; 1] {
    [answer(WillLookAgain {})]
}

// --- Refusals ---

fn refusal(version: Option<ProtocolVersion>, error: Option<RequestError>) -> Answer<()> {
    Answer {
        protocol_version: version,
        answer: None,
        error: Some("what went wrong".to_owned()),
        watchgoose_error: error,
    }
}

pub fn refusals_without_a_common_version() -> [Answer<()>; 2] {
    let unsupported = RequestError::UnsupportedVersion(UnsupportedVersion {
        requested: ProtocolVersion(1),
        supported: vec![ProtocolVersion(7), ProtocolVersion(8)],
    });
    [refusal(None, None), refusal(Some(ProtocolVersion(8)), Some(unsupported))]
}

pub fn refusals() -> Vec<Answer<()>> {
    let other_build = |supported| {
        let requested = SchemaFingerprint("0123456789abcdef".to_owned());
        RequestError::OtherBuild(OtherBuild { requested, supported })
    };
    let cant_watch = |error| {
        let reason = "it isn't a directory".to_owned();
        RequestError::CantWatch(CantWatch { path: path("/home/user/src"), reason, error })
    };
    let errors = [
        other_build(None),
        other_build(Some(SchemaFingerprint("fedcba9876543210".to_owned()))),
        RequestError::OtherInstance,
        RequestError::Exiting,
        cant_watch(None),
        cant_watch(Some(denied())),
        RequestError::NotWatched,
        RequestError::RootUnavailable(denied()),
        RequestError::InvalidFilter("a glob".to_owned()),
        RequestError::Ignored(path(".git/objects")),
        RequestError::TimedOut,
    ];
    let refused = |error| refusal(Some(ProtocolVersion::INITIAL), Some(error));
    errors.into_iter().map(refused).collect()
}
