// SPDX-License-Identifier: MPL-2.0

#[cfg(any(target_os = "linux", windows))]
use crate::helpers::{runtime, test_dir};
use crate::ignore::project;
#[cfg(target_os = "linux")]
use crate::{
    helpers::PATIENCE,
    mirror::changed_paths,
    namespace::{run_mount, unmount, with_mount_privileges},
};
#[cfg(any(target_os = "linux", windows))]
use std::fs;
#[cfg(target_os = "linux")]
use std::time::Instant;
#[cfg(windows)]
use watchy::LocalRoot;
use watchy::{FileKind, LocalWatchy, TargetState};
#[cfg(target_os = "linux")]
use watchy::{Query, SyncMode, Watchy};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_can_be_watched_although_a_rule_hides_it() {
    let dir = project(Some(r#"{"ignore_dirs": ["target"]}"#));
    let watchy = LocalWatchy::new();
    let _root = watchy.watch(dir.path()).await.expect("root watched");
    for path in ["target/debug", ".git/objects/ab/c"] {
        let file = watchy.watch_file(dir.path().join(path)).await.expect("file watched");
        let seen = file.query().await.expect("query answered");
        match seen.state {
            TargetState::Present { stat } => assert_eq!(stat.kind, FileKind::File),
            TargetState::Missing | TargetState::Unknown { .. } => {
                panic!("{path} is there: {seen:?}")
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_mount_elsewhere_isnt_a_change_of_a_mount_point_in_the_directory() {
    let name =
        "local_files::a_mount_elsewhere_isnt_a_change_of_a_mount_point_in_the_directory";
    with_mount_privileges(name, || {
        runtime().block_on(async {
            let dir = test_dir();
            let other = test_dir();
            let mount_point = dir.path().join("mounted");
            fs::create_dir(&mount_point).expect("directory created");
            run_mount("tmpfs", "size=1M", &mount_point);
            let entries = Watchy::new().watch_entries(dir.path()).await;
            let entries = entries.expect("directory watched");
            let mut clock = entries.clock().await.expect("query answered");
            let mut is_reported = async |sync| {
                let query = Query { since: Some(clock), sync, ..Query::default() };
                let result = entries.query(query).await.expect("query answered");
                clock = result.clock;
                changed_paths(&result.changes).iter().any(|path| path == "mounted")
            };
            let end = Instant::now() + PATIENCE;
            while is_reported(SyncMode::Crawl).await {
                assert!(Instant::now() < end, "the timestamps get older");
            }
            run_mount("tmpfs", "size=1M", other.path());
            assert!(!is_reported(SyncMode::Normal).await, "something else was mounted");
            unmount(other.path());
            assert!(!is_reported(SyncMode::Normal).await, "something else was unmounted");
            unmount(&mount_point);
            assert!(is_reported(SyncMode::Normal).await, "it was unmounted");
            run_mount("tmpfs", "size=1M", &mount_point);
            assert!(is_reported(SyncMode::Normal).await, "it was mounted again");
        })
    });
}

#[cfg(windows)]
#[test]
fn a_watch_of_entries_gets_no_events_from_subdirectories() {
    const FILES: u64 = 100;
    let dir = test_dir();
    fs::create_dir_all(dir.path().join("sub/deep")).expect("directories created");
    runtime().block_on(async {
        let watchy = LocalWatchy::new();
        let entries = watchy.watch_entries(dir.path()).await.expect("directory watched");
        let tree = watchy.watch(dir.path()).await.expect("root watched");
        let events = async |root: &LocalRoot| {
            root.clock().await.expect("query answered");
            root.stats().await.expect("root is there").watcher.events
        };
        let before = (events(&entries).await, events(&tree).await);
        for index in 0..FILES {
            let path = dir.path().join(format!("sub/deep/{index}"));
            fs::write(path, "").expect("file written");
        }
        assert!(events(&tree).await >= before.1 + FILES, "a complete watch has them");
        assert!(events(&entries).await < before.0 + FILES);
    });
}
