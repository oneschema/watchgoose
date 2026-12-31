// SPDX-License-Identifier: MPL-2.0

use crate::helpers::{PATIENCE, test_dir};
use std::{
    collections::BTreeSet,
    fs,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{spawn, sync::Barrier, task::yield_now};
use watchy::{
    LocalWatchy, Query, RelPath, SyncMode,
    view::{Doubts, File, Latest, Stamp, View, Which},
};

fn contents(view: &View) -> Vec<(RelPath, Latest, Stamp, Stamp)> {
    let mut files = view.files(&RelPath::root(), Which::Everything);
    let mut contents = Vec::new();
    while let Some((path, file)) = files.next() {
        contents.push((path.to_path(), file.state(), file.created(), file.changed()));
    }
    contents
}

fn paths(view: &View) -> BTreeSet<String> {
    let mut files = view.files(&RelPath::root(), Which::Existing);
    let mut paths = BTreeSet::new();
    while let Some((path, _)) = files.next() {
        paths.insert(path.to_path().to_string());
    }
    paths
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sync_neither_waits_for_a_snapshot_nor_changes_it() {
    let dir = test_dir();
    let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
    fs::write(&a, "").expect("file written");
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    let snapshot = root.view().expect("the view is whole");
    let before = (snapshot.clock(), contents(&snapshot));

    fs::remove_file(&a).expect("file removed");
    fs::write(&b, "").expect("file written");
    root.sync(SyncMode::Normal, None).await.expect("the root is there");
    assert_eq!((snapshot.clock(), contents(&snapshot)), before);
    let after = root.view().expect("the view is whole");
    let exists = |path: &[u8]| {
        let path = RelPath::new(path).expect("path is valid");
        after.file(&path).map(File::exists)
    };
    assert_eq!([exists(b"a"), exists(b"b")], [Some(false), Some(true)]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_snapshot_only_lists_changes_that_it_knows() {
    let dir = test_dir();
    let file = dir.path().join("file");
    fs::write(&file, "").expect("file written");
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    let other = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    let before = root.clock().await.expect("query answered");
    let old = root.view().expect("the view is whole");
    fs::remove_file(&file).expect("file removed");
    let deleted = root.sync(SyncMode::Crawl, None).await.expect("the root is there");
    let view = root.view().expect("the view is whole");
    let changed = |view: &View, clock| -> Option<BTreeSet<String>> {
        let changed = view.changed_since(clock, Doubts::LeaveOut)?;
        // <llm-prose>
        // On Windows, the root itself can change a little later than the file in it.
        // </llm-prose>
        let paths = changed.map(|(path, _)| path.to_string());
        Some(paths.filter(|path| path != ".").collect())
    };
    let file = BTreeSet::from(["file".to_owned()]);
    assert_eq!(changed(&view, before), Some(file));
    assert_eq!(changed(&view, view.clock()), Some(BTreeSet::new()));
    assert_eq!(changed(&old, deleted.clock), None, "the clock is newer");
    let foreign = other.clock().await.expect("query answered");
    assert_eq!(changed(&view, foreign), None, "the clock is from another watch");

    root.forget_deleted(Duration::ZERO).await.expect("the root is watched");
    let view = root.view().expect("the view is whole");
    assert_eq!(changed(&view, before), None, "`file` is forgotten");
    assert_eq!(changed(&view, view.clock()), Some(BTreeSet::new()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readers_never_see_a_part_of_a_sync() {
    const FILES: usize = 500;
    let dir = test_dir();
    let [a, b] = ["a", "b"].map(|name| dir.path().join(name));
    fs::create_dir(&a).expect("directory created");
    for index in 0..FILES {
        fs::write(a.join(format!("f{index}")), "").expect("file written");
    }
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    let is_done = Arc::new(AtomicBool::new(false));
    let have_started = Arc::new(Barrier::new(5));
    let readers = [(); 4].map(|()| {
        let root = root.clone();
        let is_done = is_done.clone();
        let have_started = have_started.clone();
        let look = move || {
            let paths = paths(&root.view().expect("the view is whole"));
            let below =
                |dir: &str| paths.iter().filter(|path| path.starts_with(dir)).count();
            (below("a/"), below("b/"))
        };
        spawn(async move {
            // <llm-prose>
            // Panicking before the barrier would leave the other tasks waiting at it
            // forever, so we assert afterward.
            // </llm-prose>
            let first = look();
            have_started.wait().await;
            assert_eq!(first, (FILES, 0));
            while !is_done.load(Ordering::SeqCst) {
                let found = look();
                assert!([(FILES, 0), (0, FILES)].contains(&found), "{found:?}");
                yield_now().await;
            }
            look()
        })
    });
    have_started.wait().await;
    for index in 0..101 {
        let (from, to) = if index % 2 == 0 { (&a, &b) } else { (&b, &a) };
        fs::rename(from, to).expect("directory renamed");
        root.sync(SyncMode::Normal, None).await.expect("the root is there");
    }
    // <llm-prose>
    // On HFS+, the event for the last rename can be late.
    // </llm-prose>
    root.sync(SyncMode::Crawl, None).await.expect("the root is there");
    is_done.store(true, Ordering::SeqCst);
    for reader in readers {
        assert_eq!(reader.await.expect("each view is whole"), (0, FILES));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readers_dont_hold_up_a_sync_forever() {
    let dir = test_dir();
    let root = LocalWatchy::new().watch(dir.path()).await.expect("root watched");
    root.clock().await.expect("query answered");
    let is_done = Arc::new(AtomicBool::new(false));
    let have_started = Arc::new(Barrier::new(9));
    let readers = [(); 8].map(|()| {
        let root = root.clone();
        let is_done = is_done.clone();
        let have_started = have_started.clone();
        spawn(async move {
            have_started.wait().await;
            let without_sync = Query { sync: SyncMode::None, ..Query::default() };
            let mut held = root.view().expect("the view is whole");
            let mut look = async || {
                let result = root.query(without_sync.clone()).await;
                let result = result.expect("the root is there");
                assert!(result.clock >= held.clock());
                held = root.view().expect("the view is whole");
                assert!(held.clock() >= result.clock);
            };
            look().await;
            while !is_done.load(Ordering::SeqCst) {
                look().await;
            }
        })
    });
    have_started.wait().await;
    for index in 0..100 {
        let name = format!("f{index}");
        fs::write(dir.path().join(&name), "").expect("file written");
        let synced = root.sync(SyncMode::Normal, Some(PATIENCE)).await;
        let synced = synced.expect("the sync gets its turn");
        let view = root.view().expect("the view is whole");
        assert!(view.clock() >= synced.clock);
        let path = RelPath::new(name.as_bytes()).expect("path is valid");
        assert!(view.file(&path).is_some_and(File::exists));
    }
    is_done.store(true, Ordering::SeqCst);
    for reader in readers {
        reader.await.expect("each view is whole");
    }
}
