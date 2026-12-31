// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::watchy,
    helpers::{PATIENCE, reliable, root_is_missing, set_of, test_dir},
    mirror::changed_paths,
};
use std::{collections::BTreeSet, fs, future::ready, path::Path, time::Duration};
use tempfile::TempDir;
#[cfg(target_os = "linux")]
use tokio::spawn;
use tokio::{select, task::yield_now, time::timeout};
#[cfg(target_os = "linux")]
use watchy::{Changes, Clock, SyncMode, Wait, WaitOutcome};
use watchy::{Error, Filter, Query, QueryResult, RelPath, WatchedRoot};

fn present(result: &QueryResult) -> BTreeSet<String> {
    changed_paths(&result.changes).into_iter().collect()
}

async fn all_entries(root: &WatchedRoot) -> BTreeSet<String> {
    let query = Query { sync: reliable(), ..Query::default() };
    present(&root.query(query).await.expect("root is there"))
}

fn directory_with_trees() -> TempDir {
    let dir = test_dir();
    for tree in [".git/objects/ab", "sub/deep/deeper"] {
        fs::create_dir_all(dir.path().join(tree)).expect("directories created");
    }
    for file in ["file", ".git/HEAD", "sub/file", "sub/deep/file"] {
        fs::write(dir.path().join(file), "").expect("file written");
    }
    let config = r#"{"ignore_dirs": ["sub"]}"#;
    fs::write(dir.path().join(".watchmanconfig"), config).expect("file written");
    dir
}

const ENTRIES: [&str; 5] = [".", ".git", ".watchmanconfig", "file", "sub"];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_names_in_the_directory_are_reported() {
    let dir = directory_with_trees();
    let watchy = watchy().await;
    let entries = watchy.watch_entries(dir.path()).await.expect("directory watched");
    assert_eq!(all_entries(&entries).await, set_of(&ENTRIES));
    assert_eq!(entries.ignore_rules(), None);
    assert_eq!(watchy.roots().await, Ok(Vec::new()));

    let sub = RelPath::new(b"sub").expect("path is valid");
    let deep = RelPath::new(b"sub/deep").expect("path is valid");
    let below = Query { filter: Filter::Below(deep), ..Query::default() };
    let root = entries.path().to_owned();
    let expected = Err(Error::Ignored { root, path: sub });
    assert_eq!(entries.query(below).await.map(drop), expected);
}

#[tokio::test]
async fn a_caller_that_drops_each_call_at_once_hears_of_an_error() {
    let base = test_dir();
    let path = base.path().join("dir");
    fs::create_dir(&path).expect("directory created");
    let entries = watchy().await.watch_entries(&path).await.expect("directory watched");
    let mut results = entries.subscribe(Query::default(), Duration::ZERO);
    results.next().await.expect("root is there");
    fs::remove_dir(&path).expect("directory removed");
    let hears_of_it = async {
        loop {
            select! {
                biased;
                result = results.next() => match result {
                    Ok(_) => {}
                    Err(error) => return error,
                },
                () = ready(()) => yield_now().await,
            }
        }
    };
    let error = timeout(PATIENCE, hears_of_it).await.expect("it is reported");
    assert_eq!(error, root_is_missing(&entries));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subscription_hears_about_new_entries() {
    let dir = directory_with_trees();
    let watchy = watchy().await;
    let entries = watchy.watch_entries(dir.path()).await.expect("directory watched");
    let mut results = entries.subscribe(Query::default(), Duration::ZERO);
    drop((watchy, entries));
    results.next().await.expect("root is there");
    for name in ["new", "newer"] {
        fs::create_dir(dir.path().join(name)).expect("directory created");
        let hears_of_it = async {
            while !present(&results.next().await.expect("root is there")).contains(name) {
            }
        };
        timeout(PATIENCE, hears_of_it).await.expect("it is reported");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_complete_watch_of_the_same_directory_is_another_one() {
    let dir = directory_with_trees();
    let watchy = watchy().await;
    let first = watchy.watch_entries(dir.path()).await.expect("directory watched");
    let tree = watchy.watch(dir.path()).await.expect("root watched");
    let second = watchy.watch_entries(dir.path()).await.expect("directory watched");
    assert_eq!(first.path(), tree.path());
    for entries in [first, second] {
        assert_eq!(all_entries(&entries).await, set_of(&ENTRIES));
    }
    let in_tree = [".", ".git", ".git/HEAD", ".git/objects", ".watchmanconfig", "file"];
    assert_eq!(all_entries(&tree).await, set_of(&in_tree));
    assert_eq!(watchy.roots().await, Ok(vec![tree.path().to_owned()]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_directory_that_comes_back_is_followed() {
    let base = test_dir();
    let path = base.path().join("settings");
    fs::create_dir(&path).expect("directory created");
    let watchy = watchy().await;
    let entries = watchy.watch_entries(&path).await.expect("directory watched");
    assert_eq!(all_entries(&entries).await, set_of(&["."]));
    fs::remove_dir(&path).expect("directory removed");
    let gone = entries.query(Query { sync: reliable(), ..Query::default() }).await;
    assert_eq!(gone, Err(root_is_missing(&entries)));
    fs::create_dir(&path).expect("directory created");
    fs::write(path.join("a"), "").expect("file written");
    assert_eq!(all_entries(&entries).await, set_of(&[".", "a"]));
}

#[tokio::test]
async fn only_a_directory_has_entries() {
    let dir = test_dir();
    let file = dir.path().join("file");
    fs::write(&file, "").expect("file written");
    let watchy = watchy().await;
    for path in [file.as_path(), &dir.path().join("missing"), Path::new("")] {
        let entries = watchy.watch_entries(path).await.map(drop);
        assert_eq!(entries, watchy.watch(path).await.map(drop), "{path:?}");
        let error = entries.expect_err("it isn't a directory");
        let Error::CantWatch { .. } = &error else { panic!("{error:?}") };
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_change_in_a_subdirectory_isnt_reported() {
    async fn delta(
        root: &WatchedRoot,
        since: Clock,
        sync: SyncMode,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let query = Query { since: Some(since), sync, ..Query::default() };
        let result = root.query(query).await.expect("root is there");
        let Changes::Delta { removed, .. } = &result.changes else {
            panic!("the clock is valid")
        };
        let removed = removed.iter().map(|file| file.path.to_string()).collect();
        (present(&result), removed)
    }

    let nothing = (BTreeSet::new(), BTreeSet::new());
    let dir = directory_with_trees();
    let path = |name| dir.path().join(name);
    let watchy = watchy().await;
    let entries = watchy.watch_entries(dir.path()).await.expect("directory watched");
    let mut clock = entries.clock().await.expect("root is there");
    let settled = async {
        while delta(&entries, clock, SyncMode::Crawl).await != nothing {
            clock = entries.clock().await.expect("root is there");
        }
    };
    timeout(PATIENCE, settled).await.expect("the timestamps get older");

    let wait = Wait { after: clock, settle: Duration::ZERO, timeout: None };
    let waiting = spawn({
        let entries = entries.clone();
        async move { entries.wait(wait).await }
    });
    fs::create_dir(path("sub/new")).expect("directory created");
    fs::write(path("sub/file"), "changed").expect("file written");
    fs::write(path(".git/index.lock"), "").expect("file written");
    for sync in [SyncMode::Events, SyncMode::Normal, SyncMode::Crawl] {
        assert_eq!(delta(&entries, clock, sync).await, nothing, "{sync:?}");
    }
    assert!(!waiting.is_finished(), "nothing in the directory has changed");
    fs::write(path("new"), "").expect("file written");
    let waited = waiting.await.expect("no panic");
    assert_eq!(waited, Ok(WaitOutcome::Changed));
    let changes = delta(&entries, clock, SyncMode::Normal).await;
    assert_eq!(changes, (set_of(&[".", "new"]), set_of(&[])));

    let after = entries.clock().await.expect("root is there");
    fs::rename(path("sub"), path("renamed")).expect("directory renamed");
    let changes = delta(&entries, after, SyncMode::Normal).await;
    assert_eq!(changes, (set_of(&[".", "renamed"]), set_of(&["sub"])));

    let after = entries.clock().await.expect("root is there");
    fs::remove_dir_all(path("renamed")).expect("directory removed");
    let changes = delta(&entries, after, SyncMode::Normal).await;
    assert_eq!(changes, (set_of(&["."]), set_of(&["renamed"])));
}
