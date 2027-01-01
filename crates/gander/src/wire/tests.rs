// SPDX-License-Identifier: MPL-2.0

use super::convert::{Wire, error_from_message, error_to_message, from_counts};
use crate::{
    clock::{Clock, WatchId},
    error::Error,
    filter::Filter,
    ignore::{IgnoreRule, IgnoreRules, IgnoreSource, IgnoredPart},
    path_state::PathState,
    query::{
        Changes, FileState, OnFresh, Query, QueryResult, RemovalReason, RemovedPath,
    },
    reasons::{CrawlReason, LossReason, Uncovered},
    sync::{SyncMode, UnreadablePath},
};
use hegel::{TestCase, generators as gs};
use serde::{Serialize, de::DeserializeOwned};
use std::{collections::BTreeMap, fmt::Debug, path::PathBuf, time::Duration};
use watchgoose_core::{
    errno::{Errno, ErrnoKind},
    path::RelPath,
    stat::{
        BirthTime, DeviceId, FileId, FileKind, Gid, Ino, InoHigh, Permissions, Stat,
        Timestamp, Uid,
    },
    store::Tick,
};
use watchgoose_types::{
    limits::LimitKind,
    paths::PathBytes,
    query, stat,
    uncovered::{Refusal, UncoveredReason},
};

#[track_caller]
fn check<T>(value: T)
where
    T: Wire<Message: Serialize + DeserializeOwned> + Clone + Debug + PartialEq,
{
    let sent = serde_bser::ser::serialize(Vec::new(), value.clone().to_message());
    let sent = sent.expect("the message can be encoded");
    let received = serde_bser::from_slice(&sent).expect("the message can be decoded");
    assert_eq!(T::from_message(received), Ok(value));
}

fn one_of<T: Clone + Debug + Send + Sync + 'static>(tc: &TestCase, values: &[T]) -> T {
    tc.draw(gs::sampled_from(values.to_vec()))
}

fn maybe<T, F: FnOnce(&TestCase) -> T>(tc: &TestCase, make: F) -> Option<T> {
    tc.draw(gs::booleans()).then(|| make(tc))
}

fn several<T, F: Fn(&TestCase) -> T>(tc: &TestCase, make: F) -> Vec<T> {
    let count = tc.draw(gs::integers::<usize>().max_value(3));
    (0..count).map(|_| make(tc)).collect()
}

fn number(tc: &TestCase) -> u64 {
    tc.draw(gs::integers())
}

fn time(tc: &TestCase) -> Duration {
    Duration::from_nanos(tc.draw(gs::integers::<u64>().max_value(i64::MAX as u64)))
}

fn path(tc: &TestCase) -> RelPath {
    // <llm-prose>
    // `b"\xed\xa0\x80"` isn't valid UTF-8, but it is valid WTF-8, which Windows requires.
    // </llm-prose>
    let names = several(tc, |tc| one_of(tc, &[&b"a"[..], b"\xed\xa0\x80", b"\xc3\xa4"]));
    RelPath::new(&names.join(&b'/')).expect("path is valid")
}

fn errno(tc: &TestCase) -> Errno {
    let kinds = [ErrnoKind::Gone, ErrnoKind::Denied, ErrnoKind::Busy, ErrnoKind::Other];
    Errno::new(one_of(tc, &kinds), tc.draw(gs::integers()))
}

fn stat(tc: &TestCase) -> Stat {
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
    let time = |tc: &TestCase| Timestamp {
        secs: tc.draw(gs::integers()),
        nanos: tc.draw(gs::integers::<u32>().max_value(999_999_999)),
    };
    Stat {
        kind: one_of(tc, &kinds),
        id: FileId {
            dev: DeviceId(number(tc)),
            ino: Ino(number(tc)),
            ino_high: InoHigh(number(tc)),
        },
        size: number(tc),
        permissions: Permissions::new(tc.draw(gs::integers())),
        uid: Uid(tc.draw(gs::integers())),
        gid: Gid(tc.draw(gs::integers())),
        nlink: number(tc),
        mtime: time(tc),
        ctime: time(tc),
        birth: birth(tc),
    }
}

#[cfg(windows)]
fn birth(tc: &TestCase) -> Option<BirthTime> {
    BirthTime::from_windows(tc.draw(gs::integers()))
}

#[cfg(not(windows))]
fn birth(_: &TestCase) -> Option<BirthTime> {
    None
}

fn loss(tc: &TestCase) -> LossReason {
    let error = errno(tc);
    let losses = [
        LossReason::TooManyEvents,
        LossReason::TimedOut,
        LossReason::LossUnknown(error),
        LossReason::SystemCall(error),
        LossReason::OutOfMemory,
        LossReason::EventsDropped,
        LossReason::TooManyPaths,
        LossReason::Other("a_newer_one".to_owned()),
    ];
    one_of(tc, &losses)
}

fn crawl(tc: &TestCase) -> CrawlReason {
    let lost = CrawlReason::EventsLost(loss(tc));
    let reasons = [
        CrawlReason::FirstSync,
        CrawlReason::Requested,
        lost,
        CrawlReason::RootChanged,
        CrawlReason::Other("a_newer_one".to_owned()),
    ];
    one_of(tc, &reasons)
}

fn uncovered(tc: &TestCase) -> BTreeMap<Uncovered, usize> {
    let reasons = [
        Uncovered::Refused(errno(tc)),
        Uncovered::NoEvents,
        Uncovered::Unreadable,
        Uncovered::SeveralLinks,
        Uncovered::MountPoint,
        Uncovered::Unsettled,
        Uncovered::Unregistered,
        Uncovered::KeepsChanging,
        Uncovered::UnreportedDeletes,
        Uncovered::Other("a_newer_one".to_owned()),
    ];
    several(tc, |tc| (one_of(tc, &reasons), tc.draw(gs::integers())))
        .into_iter()
        .collect()
}

fn filter(tc: &TestCase, depth: u8) -> Filter {
    let kinds = if depth == 0 { 3 } else { 6 };
    let below = |tc: &TestCase| filter(tc, depth - 1);
    match tc.draw(gs::integers::<u8>().max_value(kinds)) {
        0 => Filter::Everything,
        1 => Filter::Kind(FileKind::Dir),
        2 => Filter::Below(path(tc)),
        3 => Filter::Glob(tc.draw(gs::text().max_size(5))),
        4 => Filter::AllOf(several(tc, below)),
        5 => Filter::AnyOf(several(tc, below)),
        _ => Filter::Not(Box::new(below(tc))),
    }
}

#[hegel::test]
fn queries_survive_the_trip(tc: TestCase) {
    let modes = [SyncMode::Normal, SyncMode::Events, SyncMode::Crawl, SyncMode::None];
    check(Query {
        since: maybe(&tc, |tc| clock_of(tc, WatchId(number(tc)))),
        sync: one_of(&tc, &modes),
        max_age: maybe(&tc, time),
        filter: filter(&tc, 3),
        on_fresh: one_of(&tc, &[OnFresh::ListFiles, OnFresh::OmitFiles]),
        timeout: maybe(&tc, time),
    });
}

fn clock_of(tc: &TestCase, watch: WatchId) -> Clock {
    Clock { watch, tick: Tick(number(tc)) }
}

#[hegel::test]
fn results_survive_the_trip(tc: TestCase) {
    let watch = WatchId(number(&tc));
    let file = |tc: &TestCase| {
        let (stat, error) = (stat(tc), errno(tc));
        let states = [
            PathState::Known { stat },
            PathState::UnreadableDir { stat, error },
            PathState::Unknown { error },
        ];
        let state = one_of(tc, &states);
        let (created, changed) = (clock_of(tc, watch), clock_of(tc, watch));
        FileState { path: path(tc), state, created, changed }
    };
    let removed = |tc: &TestCase| {
        let last_known = maybe(tc, stat);
        let reasons = [
            RemovalReason::Gone { last_known },
            RemovalReason::Unreachable { last_known },
            RemovalReason::Filtered { stat: stat(tc) },
        ];
        let reason = one_of(tc, &reasons);
        let (created, changed) = (clock_of(tc, watch), clock_of(tc, watch));
        RemovedPath { path: path(tc), reason, created, changed }
    };
    let changes = match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => Changes::Fresh { files: several(&tc, file) },
        1 => Changes::FreshWithoutFiles,
        _ => {
            Changes::Delta { changed: several(&tc, file), removed: several(&tc, removed) }
        }
    };
    let unreadable = |tc: &TestCase| UnreadablePath { path: path(tc), error: errno(tc) };
    check(QueryResult {
        clock: clock_of(&tc, watch),
        changes,
        has_unnamed_root_changes: tc.draw(gs::booleans()),
        uncovered: uncovered(&tc),
        unreadable: several(&tc, unreadable),
        crawl: maybe(&tc, crawl),
        events_lost_since: maybe(&tc, |tc| clock_of(tc, watch)),
    });
}

#[hegel::test]
fn ignore_rules_survive_the_trip(tc: TestCase) {
    let parts = [
        IgnoredPart::Directory,
        IgnoredPart::Contents,
        IgnoredPart::SubdirectoryContents,
    ];
    let sources = [
        IgnoreSource::UserIgnoreDirs,
        IgnoreSource::ProjectIgnoreDirs,
        IgnoreSource::ProjectIgnoreVcs,
        IgnoreSource::DefaultIgnoreVcs,
        IgnoreSource::Other("a_newer_one".to_owned()),
    ];
    let rule = |tc: &TestCase| IgnoreRule {
        directory: path(tc),
        part: one_of(tc, &parts),
        source: one_of(tc, &sources),
    };
    check(IgnoreRules(several(&tc, rule)));
}

#[test]
fn errors_keep_what_they_say() {
    let root = PathBuf::from("/home/user/src");
    let error = Errno::from_unix(2);
    let timeout = Duration::from_millis(7);
    for error in [
        Error::CantWatch {
            path: root.clone(),
            reason: "it isn't a directory".to_owned(),
            error: Some(error),
        },
        Error::RootUnavailable { root: root.clone(), error },
        Error::InvalidFilter { reason: "a glob".to_owned() },
        Error::Ignored { root: root.clone(), path: RelPath::root() },
        Error::TimedOut { root: root.clone(), timeout },
    ] {
        let message = error_to_message(error.clone()).expect("the daemon can send it");
        assert_eq!(error_from_message(message, &root, Some(timeout)), Ok(error));
    }
}

#[test]
fn reasons_that_are_the_same_here_are_added_up() {
    let message = |limit, count| query::UncoveredCount {
        reason: UncoveredReason::Refused(Refusal {
            error: Errno::from_unix(28).to_message(),
            limit,
        }),
        count: u64::to_message(count),
    };
    let counts =
        from_counts(vec![message(Some(LimitKind::InotifyWatches), 2), message(None, 3)]);
    let expected = BTreeMap::from([(Uncovered::Refused(Errno::from_unix(28)), 5)]);
    assert_eq!(counts, Ok(expected));
    from_counts(vec![message(None, u64::MAX), message(None, 1)])
        .expect_err("the sum is too large");
}

#[test]
fn a_time_has_less_than_a_second_of_nanoseconds() {
    let time = |nanos| Timestamp::from_message(stat::Timestamp { secs: -2, nanos });
    assert_eq!(time(999_999_999), Ok(Timestamp { secs: -2, nanos: 999_999_999 }));
    time(1_000_000_000).expect_err("that's one second");
}

#[test]
fn a_path_that_leads_out_of_the_root_is_refused() {
    for path in [&b"../a"[..], b"/a", b"a//b", b"a/.", b"a\0"] {
        let message = PathBytes(path.to_vec());
        RelPath::from_message(message).expect_err("it isn't a path in the root");
    }
}
