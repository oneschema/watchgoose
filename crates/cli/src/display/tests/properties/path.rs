// SPDX-License-Identifier: MPL-2.0

use super::{
    check_claims, check_escapes, check_width,
    generators::{
        check_status, count, events, millis, outside_text, path, printable_path,
        system_error, tree, uncovered_group, unreliable_tree,
    },
    words_of,
};
use crate::display::{
    path_status::write_path_status,
    root_status::write_root_status,
    tests::samples::{
        all_reasons, bytes, checks, group, lacking_changes,
        path::{stat as sample_stat, uncovered, watched_path},
        root::healthy_root,
        up_to_date,
    },
    theme::Symbols,
};
use hegel::{TestCase, generators as gs};
use watchgoose_types::{
    config::{IgnoreRule, IgnoreSource, IgnoredPart},
    path_status::{
        DeletedPath, Directory, DirectoryContents, DiskEntry, Entry, IgnoredPath, InView,
        KnownPath, OnDisk, PathCoverage, PathState, PathStatus, PresentPath, WatchedPath,
    },
    root_status::{CheckStatus, EventStatus, RootState},
    stat::{
        Access, DeviceId, FileId, FileKind, GroupId, Permissions, Stat, Timestamp,
        UnixAccess, UserId, WindowsAccess,
    },
    uncovered::UncoveredReason,
    units::ByteSize,
};

#[hegel::composite]
fn path_status(tc: &TestCase) -> PathStatus {
    let state = match tc.draw(gs::integers::<u8>().max_value(6)) {
        0 => PathState::NotWatched,
        1 => PathState::Restoring(tc.draw(path())),
        2 => {
            let rule = tc.draw(ignore_rule());
            let root = tc.draw(path());
            PathState::Ignored(Box::new(IgnoredPath {
                root,
                rule,
                on_disk: tc.draw(on_disk()),
            }))
        }
        _ => PathState::Watched(Box::new(tc.draw(watched()))),
    };
    PathStatus { path: tc.draw(path()), state }
}

#[hegel::composite]
fn watched(tc: &TestCase) -> WatchedPath {
    WatchedPath {
        root: tc.draw(path()),
        tree: tc.draw(tree()),
        event_problem: tc.draw(events()).problem,
        on_disk: tc.draw(on_disk()),
        known: tc.draw(gs::optional(known())),
        ignored_contents: None,
        checks: tc.draw(check_status()),
    }
}

#[hegel::composite]
fn known(tc: &TestCase) -> KnownPath {
    let in_view = match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => InView::NeverSeen,
        1 => InView::Deleted(DeletedPath {
            last_known: tc.draw(gs::optional(stat())),
            found_ago_ms: tc.draw(gs::optional(millis())),
        }),
        _ => InView::Present(PresentPath {
            entry: tc.draw(entry()),
            found_ago_ms: tc.draw(gs::optional(millis())),
        }),
    };
    let mut coverage = PathCoverage::Covered;
    if tc.draw(gs::booleans()) {
        coverage = uncovered(tc.draw(uncovered_group()).reason, None);
        if let PathCoverage::Uncovered(uncovered) = &mut coverage {
            uncovered.directory = tc.draw(gs::optional(path()));
        }
    }
    KnownPath { in_view, coverage }
}

#[hegel::composite]
fn entry(tc: &TestCase) -> Entry {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => Entry::File(tc.draw(stat())),
        1 => Entry::Directory(Directory {
            stat: tc.draw(gs::optional(stat())),
            contents: tc.draw(contents()),
        }),
        _ => Entry::Unreadable(tc.draw(system_error())),
    }
}

#[hegel::composite]
fn contents(tc: &TestCase) -> DirectoryContents {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => DirectoryContents::Entries(tc.draw(count())),
        1 => DirectoryContents::Ignored(tc.draw(ignore_rule())),
        _ => DirectoryContents::Unreadable(tc.draw(system_error())),
    }
}

#[hegel::composite]
fn ignore_rule(tc: &TestCase) -> IgnoreRule {
    let sources = [
        IgnoreSource::UserIgnoreDirs,
        IgnoreSource::ProjectIgnoreDirs,
        IgnoreSource::ProjectIgnoreVcs,
        IgnoreSource::DefaultIgnoreVcs,
        IgnoreSource::Other(tc.draw(outside_text())),
    ];
    let parts = [
        IgnoredPart::Directory,
        IgnoredPart::Contents,
        IgnoredPart::SubdirectoryContents,
    ];
    IgnoreRule {
        directory: tc.draw(path()),
        part: tc.draw(gs::sampled_from(parts.to_vec())),
        source: tc.draw(gs::sampled_from(sources.to_vec())),
    }
}

#[hegel::composite]
fn on_disk(tc: &TestCase) -> OnDisk {
    match tc.draw(gs::integers::<u8>().max_value(2)) {
        0 => OnDisk::Missing,
        1 => OnDisk::Unknown(tc.draw(outside_text())),
        _ => OnDisk::Present(DiskEntry {
            stat: tc.draw(stat()),
            target: tc.draw(gs::optional(path())),
        }),
    }
}

#[hegel::composite]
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
    let access = if tc.draw(gs::booleans()) {
        Access::Unix(UnixAccess {
            permissions: Permissions(tc.draw(gs::integers::<u32>().max_value(0o7777))),
            user: UserId(tc.draw(gs::integers::<u32>())),
            group: GroupId(tc.draw(gs::integers::<u32>())),
        })
    } else {
        Access::Windows(WindowsAccess { read_only: tc.draw(gs::booleans()) })
    };
    Stat {
        kind: tc.draw(gs::sampled_from(kinds.to_vec())),
        size: ByteSize(tc.draw(count())),
        access,
        links: tc.draw(count()),
        modified: tc.draw(timestamp()),
        changed: tc.draw(timestamp()),
        created: tc.draw(gs::optional(timestamp())),
        device: DeviceId(tc.draw(count())),
        file: FileId(tc.draw(gs::integers::<u128>())),
    }
}

#[hegel::composite]
fn timestamp(tc: &TestCase) -> Timestamp {
    let secs =
        tc.draw(gs::integers::<i64>()) >> tc.draw(gs::integers::<u32>().max_value(63));
    Timestamp { secs, nanos: tc.draw(gs::integers::<u32>().max_value(999_999_999)) }
}

#[hegel::test]
fn path_status_has_no_foreign_escapes(tc: TestCase) {
    let status = tc.draw(path_status());
    check_escapes(&tc, &status, write_path_status);
}

#[hegel::test(test_cases = 1000)]
fn path_status_doesnt_vouch_for_an_unreliable_root(tc: TestCase) {
    let tree = tc.draw(unreliable_tree());
    let mut watched = WatchedPath { tree, ..tc.draw(watched()) };
    if tc.draw(gs::booleans()) {
        watched.root = bytes("/root");
    }
    let state = PathState::Watched(Box::new(watched));
    let status = PathStatus { path: bytes("/root"), state };
    check_claims(&status, write_path_status);
}

#[hegel::test(test_cases = 1000)]
fn path_status_only_promises_advice_that_root_status_has(tc: TestCase) {
    let reason = tc.draw(gs::sampled_from(all_reasons()));
    let lacks_changes = tc.draw(gs::booleans());
    let tree = if lacks_changes { lacking_changes() } else { up_to_date() };
    let events = EventStatus { losses: None, ..tc.draw(events()) };
    let mut root = healthy_root();
    let RootState::Watched(watched_root) = &mut root.state else {
        panic!("the sample is watched: {root:?}")
    };
    let is_reliable = !lacks_changes && events.problem.is_none();
    watched_root.tree = tree.clone();
    watched_root.events = events.clone();
    watched_root.uncovered = vec![group(reason.clone(), 1, &[])];
    let has_advice = words_of(&root, write_root_status).contains(Symbols::ASCII.action);

    let entry = Entry::File(sample_stat(FileKind::File, 0));
    let mut watched = watched_path(entry, uncovered(reason, None));
    watched.tree = tree;
    watched.event_problem = events.problem;
    let state = PathState::Watched(Box::new(watched));
    let text = words_of(&PathStatus { path: bytes("/a"), state }, write_path_status);
    let promises = text.contains("To see what you can do about it");
    assert!(has_advice || !promises, "root-status has no advice: {text}");
    assert!(promises || !has_advice || !is_reliable, "it isn't mentioned: {text}");
}

#[hegel::test]
fn path_status_fits_in_narrow_terminals(tc: TestCase) {
    let path = tc.draw(printable_path());
    let contents = DirectoryContents::Entries(tc.draw(count()));
    let stat = Some(sample_stat(FileKind::Dir, tc.draw(count())));
    let entry = Entry::Directory(Directory { stat, contents });
    let mut watched = watched_path(entry, uncovered(UncoveredReason::SeveralLinks, None));
    watched.root = path.clone();
    watched.checks = CheckStatus { pause_ms: tc.draw(millis()), ..checks() };
    let state = PathState::Watched(Box::new(watched));
    let status = PathStatus { path: path.clone(), state };
    check_width(&tc, &status, &path, write_path_status);
}

#[hegel::test(test_cases = 1000)]
fn every_difference_in_the_metadata_is_visible(tc: TestCase) {
    let view = tc.draw(stat());
    let other = tc.draw(stat());
    let disk = match tc.draw(gs::integers::<u8>().max_value(9)) {
        0 => view,
        1 => Stat { kind: other.kind, ..view },
        2 => Stat { size: other.size, ..view },
        3 => Stat { access: other.access, ..view },
        4 => Stat { links: other.links, ..view },
        5 => Stat { modified: other.modified, ..view },
        6 => Stat { changed: other.changed, ..view },
        7 => Stat { created: other.created, ..view },
        8 => Stat { device: other.device, ..view },
        _ => Stat { file: other.file, ..view },
    };
    let mut watched = watched_path(Entry::File(view), PathCoverage::Covered);
    watched.on_disk = OnDisk::Present(DiskEntry { stat: disk, target: None });
    let state = PathState::Watched(Box::new(watched));
    let text = words_of(&PathStatus { path: bytes("/a"), state }, write_path_status);
    // <llm-prose>
    // The line above the values already contains " disk ", so only a second match is a
    // disk value.
    // </llm-prose>
    let has_value_of_disk = text.matches(" disk ").count() > 1;
    assert_eq!(has_value_of_disk, view != disk, "{text}");
}
