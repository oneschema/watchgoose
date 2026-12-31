// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::watchy,
    helpers::{LinkedRoot, reliable, test_dir},
    mirror::{Mirror, changed_paths, written_file},
};
use std::{
    fs::{self, File},
    io::Write,
    thread,
    time::Duration,
};
use watchy::{
    Changes, Clock, Error, FileKind, FileState, Filter, OnFresh, Query, QueryResult,
    RelPath, RemovalReason, SyncMode, Uncovered,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn since_reports_only_what_changed() {
    let dir = test_dir();
    fs::write(dir.path().join("old"), "old").expect("file written");
    // <llm-prose>
    // Without this sleep, macOS and illumos could list `old` in the second result because
    // watchy reports a file again when it changed shortly before the last stat.
    // </llm-prose>
    thread::sleep(Duration::from_millis(2_100));
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    assert_eq!(changed_paths(&first.changes), [".", "old"]);
    let clock = first.clock;

    fs::write(dir.path().join("new"), "new").expect("file written");
    let second = root.since(clock).await.expect("query answered");
    let mut changed = changed_paths(&second.changes);
    if cfg!(target_os = "macos") {
        // <llm-prose>
        // The event from writing `old` can arrive here if the system is far behind.
        // </llm-prose>
        changed.retain(|path| path != "old");
    }
    assert_eq!(changed, [".", "new"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_reports_paths_that_stop_matching() {
    let dir = test_dir();
    let path = dir.path().join("thing");
    fs::write(&path, "file").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let query = async |since, filter| {
        let query = Query { since, filter, ..Query::default() };
        root.query(query).await.expect("query answered")
    };
    let files = || Filter::Kind(FileKind::File);
    let first = query(None, files()).await;
    assert_eq!(changed_paths(&first.changes), ["thing"]);

    let reason_for_thing = |changes| {
        let Changes::Delta { changed, removed } = changes else {
            panic!("the clock is from this root")
        };
        assert_eq!(changed, []);
        let mut removed = removed.into_iter();
        let thing = removed.find(|removed| removed.path.as_bytes() == b"thing");
        thing.expect("the path is reported").reason
    };
    fs::remove_file(&path).expect("file removed");
    fs::create_dir(&path).expect("directory created");
    let second = query(Some(first.clock), files()).await;
    let dirs = query(None, Filter::Kind(FileKind::Dir)).await.changes;
    let Changes::Fresh { files: dirs } = dirs else { panic!("there was no clock") };
    let thing = dirs.iter().find(|file| file.path.as_bytes() == b"thing");
    let stat = *thing.and_then(|thing| thing.state.stat()).expect("it is a directory");
    assert_eq!(reason_for_thing(second.changes), RemovalReason::Filtered { stat });

    fs::remove_dir(&path).expect("directory removed");
    let third = query(Some(first.clock), files()).await;
    let last_known = Some(stat);
    assert_eq!(reason_for_thing(third.changes), RemovalReason::Gone { last_known });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_clock_gives_a_fresh_result() {
    let dir = test_dir();
    let other_dir = test_dir();
    let watchy = watchy().await;
    let other = watchy.watch(other_dir.path()).await.expect("root watched");
    let foreign = other.clock().await.expect("query answered");
    let root = watchy.watch(dir.path()).await.expect("root watched");
    let result = root.since(foreign).await.expect("query answered");
    let Changes::Fresh { files } = &result.changes else {
        panic!("a clock from another watch gives everything")
    };
    assert_eq!(files.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_without_a_sync_never_starts_out_empty() {
    let dir = test_dir();
    fs::write(dir.path().join("file"), "file").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let without_sync = Query { sync: SyncMode::None, ..Query::default() };
    let result = root.query(without_sync).await.expect("query answered");
    assert_eq!(changed_paths(&result.changes), [".", "file"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clocks_are_ordered_within_a_watch() {
    let dir = test_dir();
    let other_dir = test_dir();
    let watchy = watchy().await;
    let root = watchy.watch(dir.path()).await.expect("root watched");
    let other = watchy.watch(other_dir.path()).await.expect("root watched");
    let before = root.clock().await.expect("query answered");
    let path = dir.path().join("new");
    fs::write(&path, "new").expect("file written");
    let after = root.clock().await.expect("query answered");
    assert!(before < after, "{before} is before {after}");
    fs::write(&path, "changed").expect("file written");
    let new = written_file(&root, after, reliable(), "new", 7).await;
    let FileState { created, changed, .. } = new;
    assert!(before < created && created <= after, "{created} is when it was created");
    assert!(after < changed, "{changed} is when it was last changed");
    let foreign = other.clock().await.expect("query answered");
    assert_eq!(before.partial_cmp(&foreign), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_can_time_out() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let timeout = Duration::ZERO;
    let impatient = Query { timeout: Some(timeout), ..Query::default() };
    let timed_out = Error::TimedOut { root: root.path().to_owned(), timeout };
    assert_eq!(root.query(impatient).await, Err(timed_out));
    root.clock().await.expect("the root still answers");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_can_leave_out_the_files_of_a_fresh_result() {
    let dir = test_dir();
    fs::write(dir.path().join("old"), "").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let foreign: Clock = "c:0000000000000001:1".parse().expect("clock is valid");
    for since in [None, Some(foreign)] {
        let listed = Query { since, sync: reliable(), ..Query::default() };
        let listed = root.query(listed).await.expect("query answered");
        assert!(!listed.changes.is_empty());
        let omit = Query {
            since,
            sync: reliable(),
            on_fresh: OnFresh::OmitFiles,
            ..Query::default()
        };
        let result = root.query(omit).await.expect("query answered");
        assert!(!result.changes.is_empty());
        let expected = QueryResult {
            clock: result.clock,
            changes: Changes::FreshWithoutFiles,
            crawl: result.crawl.clone(),
            ..listed
        };
        assert_eq!(result, expected);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_can_only_be_nested_so_deeply() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let nested = |levels| {
        let everything = Filter::Everything;
        (1..levels).fold(everything, |filter, _| Filter::AnyOf(vec![filter]))
    };
    for (levels, is_valid) in [(50, true), (51, false), (10_000, false)] {
        let query = Query { filter: nested(levels), ..Query::default() };
        let answer = root.query(query).await;
        if is_valid {
            let result = answer.expect("the filter is valid");
            assert_eq!(changed_paths(&result.changes), ["."]);
        } else {
            let is_invalid = matches!(answer, Err(Error::InvalidFilter { .. }));
            assert!(is_invalid, "{levels}: {answer:?}");
        }
    }
}

// <llm-prose>
// Passing 1,100,000 paths exceeds what fits in a single daemon request.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn any_number_of_paths_can_be_looked_at_again() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let path = RelPath::new(b"file").expect("path is valid");
    root.look_again(vec![path; 1_100_000]).await.expect("the root is watched");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_ignores_changes_to_paths_that_it_rules_out() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let clock = root.clock().await.expect("query answered");
    fs::write(dir.path().join("ignored"), "contents").expect("file written");
    let filter = Filter::Glob("*.rs".to_owned());
    let query = Query { since: Some(clock), filter, ..Query::default() };
    let result = root.query(query).await.expect("query answered");
    let nothing = Changes::Delta { changed: Vec::new(), removed: Vec::new() };
    assert_eq!(result.changes, nothing);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_truncated_file_is_reported() {
    let dir = test_dir();
    let path = dir.path().join("file");
    fs::write(&path, "contents").expect("file written");
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    mirror.update().await.expect("root is there");
    let file = File::options().write(true).open(&path).expect("file opened");
    file.set_len(0).expect("file truncated");
    drop(file);
    mirror.check().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_to_a_file_that_is_still_open_is_reported() {
    let dir = test_dir();
    let mut log = File::create(dir.path().join("log")).expect("file created");
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    mirror.sync = SyncMode::Crawl;
    mirror.update().await.expect("root is there");
    log.write_all(b"line").expect("file written");
    mirror.check().await;

    mirror.sync = SyncMode::Normal;
    log.write_all(b"line").expect("file written");
    // <llm-prose>
    // On macOS and Windows, writes generate no event until the file closes, and
    // `mirror.check` here relies on events.
    // </llm-prose>
    if cfg!(any(target_os = "macos", windows)) {
        drop(log);
    }
    mirror.check().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_crawl_finds_a_link_outside_the_root() {
    let base = test_dir();
    let path = base.path().join("root");
    fs::create_dir(&path).expect("directory created");
    fs::write(path.join("file"), "contents").expect("file written");
    let mut mirror =
        Mirror::new(watchy().await.watch(&path).await.expect("root watched"));
    mirror.update().await.expect("root is there");
    fs::hard_link(path.join("file"), base.path().join("link")).expect("link created");
    mirror.sync = SyncMode::Crawl;
    mirror.check().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_finds_a_write_through_a_link_outside_the_root() {
    let dir = LinkedRoot::new();
    let root = watchy().await.watch(&dir.path).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    assert_eq!(first.uncovered.get(&Uncovered::SeveralLinks), Some(&1));
    fs::write(&dir.link, "contents").expect("file written");
    written_file(&root, first.clock, SyncMode::Normal, "file", 8).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_that_differs_can_be_looked_at_again() {
    let base = test_dir();
    let path = base.path().join("root");
    fs::create_dir(&path).expect("directory created");
    let file = path.join("file");
    fs::write(&file, "old").expect("file written");
    let root = watchy().await.watch(&path).await.expect("root watched");
    let name = RelPath::new(b"file").expect("the name is valid");
    let read = || async {
        let filter = Filter::Below(name.clone());
        let query = Query { sync: SyncMode::Events, filter, ..Query::default() };
        let found = root.query(query).await.expect("query answered").changes;
        let Changes::Fresh { files } = found else { panic!("there was no clock") };
        let state = files.first().expect("the file is there").state;
        let append = |contents: &mut Vec<u8>, piece: &[u8]| {
            contents.extend(piece);
            Ok(())
        };
        state.read_file(&file, Vec::new(), append).expect("file read")
    };
    assert_eq!(read().await.as_deref(), Some(b"old".as_slice()));
    let link = base.path().join("link");
    fs::hard_link(&file, &link).expect("link created");
    fs::write(&link, "new contents").expect("file written");
    if cfg!(target_os = "linux") {
        assert_eq!(read().await, None, "no event names the file");
    }
    root.look_again(vec![name.clone()]).await.expect("the root is watched");
    assert_eq!(read().await.as_deref(), Some(b"new contents".as_slice()));
}

// <llm-prose>
// On illumos, watchy doesn't watch a file with more than 8 hard links, so we go from 1
// link to 12 and back down to 7 to cross that threshold both ways.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_with_many_links_is_reported_under_each_name() {
    const LINKS: usize = 12;
    let dir = test_dir();
    let link = |index: usize| dir.path().join(format!("link{index}"));
    fs::write(link(0), "").expect("file written");
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    // <llm-prose>
    // Events for a write may mention only the written name, so watchy could miss the
    // change under the other names until a background check.
    // </llm-prose>
    mirror.sync = SyncMode::Crawl;
    mirror.update().await.expect("root is there");
    for index in 1..LINKS {
        fs::hard_link(link(0), link(index)).expect("link created");
        mirror.update().await.expect("root is there");
        mirror.check().await;
    }
    for (contents, removed) in [("one", 5), ("four", 0)] {
        fs::write(link(LINKS - 1), contents).expect("file written");
        mirror.update().await.expect("root is there");
        mirror.check().await;
        for index in 0..removed {
            fs::remove_file(link(index)).expect("link removed");
            mirror.update().await.expect("root is there");
            mirror.check().await;
        }
    }
}
