// SPDX-License-Identifier: MPL-2.0

use super::{
    DAY, HOUR, MINUTE, NOW, bytes, checks, denied, gone, group, in_home, lacking_changes,
    limit_reached, target_rule, up_to_date, vcs_rule,
};
use std::time::Duration;
use watchgoose_types::{
    path_status::{
        DeletedPath, Directory, DirectoryContents, DiskEntry, Entry, IgnoredPath, InView,
        KnownPath, OnDisk, PathCoverage, PathState, PathStatus, PresentPath,
        UncoveredPath, WatchedPath,
    },
    root_status::{EventProblem, FirstRead, LossReason, TreeState, WholeTreeReads},
    stat::{
        Access, DeviceId, FileId, FileKind, GroupId, Permissions, Stat, Timestamp,
        UnixAccess, UserId, WindowsAccess,
    },
    uncovered::{UncoveredGroup, UncoveredReason},
    units::{ByteSize, Millis},
};

fn before_now(before: Duration, nanos: u32) -> Timestamp {
    Timestamp { secs: NOW - before.as_secs() as i64, nanos }
}

pub fn stat(kind: FileKind, size: u64) -> Stat {
    let permissions = Permissions(if kind == FileKind::Dir { 0o755 } else { 0o644 });
    Stat {
        kind,
        size: ByteSize(size),
        access: Access::Unix(UnixAccess {
            permissions,
            user: UserId(1000),
            group: GroupId(100),
        }),
        links: 1,
        modified: before_now(26 * HOUR, 123_456_789),
        changed: before_now(26 * HOUR, 125_000_000),
        created: None,
        device: DeviceId(49),
        file: FileId(8_675_309),
    }
}

fn disk(stat: Stat) -> OnDisk {
    OnDisk::Present(DiskEntry { stat, target: None })
}

fn file(size: u64) -> Entry {
    Entry::File(stat(FileKind::File, size))
}

fn directory(entries: u64) -> Entry {
    let stat = Some(stat(FileKind::Dir, 4096));
    Entry::Directory(Directory { stat, contents: DirectoryContents::Entries(entries) })
}

pub fn watched_path(entry: Entry, coverage: PathCoverage) -> WatchedPath {
    let found_ago_ms = Some((3 * MINUTE).into());
    WatchedPath {
        root: in_home("dev/omicron"),
        tree: up_to_date(),
        event_problem: None,
        on_disk: match &entry {
            Entry::File(stat) => disk(*stat),
            Entry::Directory(directory) => {
                disk(directory.stat.unwrap_or(stat(FileKind::Dir, 4096)))
            }
            Entry::Unreadable(error) => OnDisk::Unknown(error.message.clone()),
        },
        known: Some(KnownPath {
            in_view: InView::Present(PresentPath { entry, found_ago_ms }),
            coverage,
        }),
        ignored_contents: None,
        checks: checks(),
    }
}

fn status(path: &str, watched: WatchedPath) -> PathStatus {
    let path = in_home(&format!("dev/omicron/{path}"));
    PathStatus { path, state: PathState::Watched(Box::new(watched)) }
}

pub fn covered_path() -> PathStatus {
    status("Cargo.toml", watched_path(file(12_345), PathCoverage::Covered))
}

pub fn uncovered(reason: UncoveredReason, directory: Option<&str>) -> PathCoverage {
    let UncoveredGroup { reason, looked_at_by, .. } = group(reason, 1, &[]);
    let directory = directory.map(in_home);
    PathCoverage::Uncovered(UncoveredPath { reason, looked_at_by, directory })
}

pub fn linked_path() -> PathStatus {
    let coverage = uncovered(UncoveredReason::SeveralLinks, None);
    status("target/debug/nexus", watched_path(file(48_000_000), coverage))
}

pub fn unwatched_path() -> PathStatus {
    let coverage = uncovered(limit_reached(), Some("dev/omicron/docs/images"));
    status("docs/images/rack.svg", watched_path(file(1), coverage))
}

pub fn hiding_path() -> PathStatus {
    let coverage = uncovered(UncoveredReason::Unregistered, None);
    status("sled-agent", watched_path(directory(1), coverage))
}

pub fn unreadable_path() -> PathStatus {
    let entry = Entry::Directory(Directory {
        stat: Some(stat(FileKind::Dir, 4096)),
        contents: DirectoryContents::Unreadable(denied()),
    });
    let coverage = uncovered(UncoveredReason::Unreadable, None);
    status("secrets", watched_path(entry, coverage))
}

pub fn changed_paths() -> Vec<PathStatus> {
    let covered = || watched_path(file(5), PathCoverage::Covered);
    let mut written = covered();
    let written_stat = Stat {
        modified: before_now(Duration::ZERO, 0),
        changed: before_now(Duration::ZERO, 0),
        ..stat(FileKind::File, 6)
    };
    written.on_disk = disk(written_stat);
    let mut linked = covered();
    linked.on_disk = disk(Stat { links: 2, ..written_stat });
    let mut known_link =
        watched_path(file(5), uncovered(UncoveredReason::SeveralLinks, None));
    known_link.on_disk = disk(Stat { links: 2, ..written_stat });
    let mut created = covered();
    created.known =
        Some(KnownPath { in_view: InView::NeverSeen, coverage: PathCoverage::Covered });
    let coverage = uncovered(UncoveredReason::Unregistered, Some("dev/omicron"));
    let mut removed = watched_path(file(5), coverage);
    removed.on_disk = OnDisk::Missing;
    let mut stuck = covered();
    stuck.on_disk = OnDisk::Unknown("the file system doesn't respond".to_owned());
    let mut hidden = covered();
    hidden.on_disk = OnDisk::Unknown("Permission denied (os error 13)".to_owned());
    hidden.known = Some(KnownPath {
        in_view: InView::NeverSeen,
        coverage: uncovered(UncoveredReason::Unreadable, Some("dev/omicron/closed")),
    });
    let paths = [written, linked, known_link, created, removed, stuck, hidden];
    paths.into_iter().map(|path| status("notes.txt", path)).collect()
}

pub fn directories() -> Vec<PathStatus> {
    let covered = |entry| watched_path(entry, PathCoverage::Covered);
    let empty = covered(directory(0));
    let mut created = covered(directory(0));
    created.known =
        Some(KnownPath { in_view: InView::NeverSeen, coverage: PathCoverage::Covered });
    let contents = DirectoryContents::Ignored(vcs_rule());
    let ignored =
        Entry::Directory(Directory { stat: Some(stat(FileKind::Dir, 0)), contents });
    let coverage = uncovered(UncoveredReason::NoEvents, Some("dev/omicron"));
    let ignored_on_network = watched_path(ignored.clone(), coverage);
    let mut touched = covered(ignored.clone());
    touched.on_disk = disk(stat(FileKind::Dir, 4096));
    let mut replaced = covered(ignored);
    replaced.on_disk = disk(Stat { file: FileId(1), ..stat(FileKind::Dir, 4096) });
    let root = Entry::Directory(Directory {
        stat: None,
        contents: DirectoryContents::Entries(3),
    });
    let root = PathStatus {
        path: in_home("dev/omicron"),
        state: PathState::Watched(Box::new(covered(root))),
    };
    vec![
        root,
        status("empty", empty),
        status("new", created),
        status(".git/objects", touched),
        status(".git/objects", replaced),
        status(".git/objects", ignored_on_network),
    ]
}

pub fn paths_with_recent_changes() -> Vec<PathStatus> {
    let found = |found_ago_ms| {
        let mut path = watched_path(file(5), PathCoverage::Covered);
        let entry = file(5);
        path.known.as_mut().expect("it is known").in_view =
            InView::Present(PresentPath { entry, found_ago_ms });
        status("notes.txt", path)
    };
    let gone = InView::Deleted(DeletedPath { found_ago_ms: None, last_known: None });
    let coverage = uncovered(UncoveredReason::Unsettled, None);
    let unsettled = status("new.txt", watched_path(file(5), coverage));
    vec![found(Some(Millis(0))), found(None), missing_path(gone), unsettled]
}

pub fn paths_with_unusual_metadata() -> Vec<PathStatus> {
    let covered = |stat| watched_path(Entry::File(stat), PathCoverage::Covered);
    let file = stat(FileKind::File, 0);
    let mut everything = covered(file);
    everything.on_disk = disk(Stat {
        kind: FileKind::Fifo,
        size: ByteSize(48_123_456),
        access: Access::Unix(UnixAccess {
            permissions: Permissions(0o7751),
            user: UserId(0),
            group: GroupId(4_000_000),
        }),
        links: 1200,
        modified: Timestamp { nanos: 123_456_889, ..file.modified },
        changed: before_now(Duration::ZERO, 0),
        created: None,
        device: DeviceId(0x10302),
        file: FileId(u128::from(u64::MAX)),
    });
    let odd_times = Stat {
        modified: Timestamp { secs: -2, nanos: 500_000_000 },
        changed: Timestamp { secs: NOW + 7200, nanos: 0 },
        ..file
    };
    let impossible_times = Stat {
        modified: Timestamp { secs: i64::MIN, nanos: 0 },
        changed: Timestamp { secs: i64::MAX, nanos: 999_999_999 },
        ..file
    };
    let mut symlink = covered(stat(FileKind::Symlink, 9));
    symlink.on_disk = OnDisk::Present(DiskEntry {
        stat: stat(FileKind::Symlink, 9),
        target: Some(bytes("../a\nfile")),
    });
    let on_windows = Stat {
        access: Access::Windows(WindowsAccess { read_only: true }),
        created: Some(before_now(30 * DAY, 0)),
        device: DeviceId(0x1234_5678_9abc_def0),
        file: FileId(0x0001_0000_0000_0000_0000_0000_0000_002a),
        ..file
    };
    vec![
        status("notes.txt", everything),
        status("old", covered(odd_times)),
        status("impossible", covered(impossible_times)),
        status("link", symlink),
        status("windows.txt", covered(on_windows)),
    ]
}

pub fn paths_in_unreliable_roots() -> Vec<PathStatus> {
    let covered = || watched_path(file(5), PathCoverage::Covered);
    let mut in_missing_root = covered();
    in_missing_root.tree = TreeState::Failing(gone());
    let mut missing_root = in_missing_root.clone();
    missing_root.on_disk = OnDisk::Missing;
    let mut unread = covered();
    unread.tree = TreeState::FirstRead(FirstRead { running_for_ms: None });
    unread.known = None;
    let mut lossy = covered();
    lossy.tree = lacking_changes();
    let mut without_events = covered();
    let reason = LossReason::EventsDropped;
    without_events.event_problem =
        Some(EventProblem::ReadsWholeTree(WholeTreeReads { reason, syncs_in_a_row: 14 }));
    let mut without_journal = covered();
    without_journal.event_problem = Some(EventProblem::JournalUnusable(denied()));
    let mut unknown_problem = covered();
    unknown_problem.event_problem = Some(EventProblem::Other("queue_shared".to_owned()));
    let missing_root = PathStatus {
        path: in_home("dev/omicron"),
        state: PathState::Watched(Box::new(missing_root)),
    };
    let paths = [
        in_missing_root,
        unread,
        lossy,
        without_events,
        without_journal,
        unknown_problem,
    ];
    let paths = paths.into_iter().map(|path| status("notes.txt", path));
    [missing_root].into_iter().chain(paths).collect()
}

pub fn path_outside() -> PathStatus {
    PathStatus { path: bytes("/etc/hosts"), state: PathState::NotWatched }
}

pub fn ignored_paths() -> Vec<PathStatus> {
    let ignored = |path: &str, rule, on_disk| PathStatus {
        path: in_home(&format!("dev/omicron/{path}")),
        state: PathState::Ignored(Box::new(IgnoredPath {
            root: in_home("dev/omicron"),
            rule,
            on_disk,
        })),
    };
    vec![
        ignored("target/debug", target_rule(), disk(stat(FileKind::Dir, 4096))),
        ignored(".git/objects/ab", vcs_rule(), OnDisk::Missing),
    ]
}

pub fn missing_path(in_view: InView) -> PathStatus {
    let mut missing = watched_path(file(0), PathCoverage::Covered);
    missing.on_disk = OnDisk::Missing;
    missing.known.as_mut().expect("it is known").in_view = in_view;
    status("notes.txt", missing)
}

pub fn deleted() -> InView {
    let last_known = Some(stat(FileKind::File, 5));
    InView::Deleted(DeletedPath { last_known, found_ago_ms: Some(Millis(90_000)) })
}
