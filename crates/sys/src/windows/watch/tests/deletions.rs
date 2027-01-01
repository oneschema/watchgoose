// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tests that syncs find deletions, including ones Windows doesn't report.
//!
//! ReFS generates no event when a file or directory is deleted while another handle to it
//! is open. Gander finds those deletions through the volume's change journal.
// </llm-prose>

use super::support::*;

fn delete_on_close(path: &Path) {
    let mut options = OpenOptions::new();
    options.access_mode(DELETE).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    drop(options.open(path).expect("the file opens"));
}

fn remove_dir_all(path: &Path) {
    fs::remove_dir_all(path).expect("the directory is removed");
}

fn build(parent: &Path) {
    fs::create_dir_all(parent.join("d/sub/deep")).expect("the directories are made");
    for dir in ["empty", "away"] {
        fs::create_dir(parent.join(dir)).expect("the directory is made");
    }
    for file in ["a", "b", "d/f0", "d/f1", "d/sub/deep/h"] {
        fs::write(parent.join(file), file).expect("the file is written");
    }
}

type Delete = fn(&Path);
const DELETIONS: &[(&str, Delete)] = &[
    ("remove_file", |parent| {
        fs::remove_file(parent.join("a")).expect("the file is removed");
    }),
    ("remove_file while its attributes are open", |parent| {
        let _held = open_for_attributes(&parent.join("a"));
        fs::remove_file(parent.join("a")).expect("the file is removed");
    }),
    ("delete on close", |parent| delete_on_close(&parent.join("a"))),
    ("delete on close while its attributes are open", |parent| {
        let _held = open_for_attributes(&parent.join("a"));
        delete_on_close(&parent.join("a"));
    }),
    ("remove_dir", |parent| {
        fs::remove_dir(parent.join("empty")).expect("the directory is removed");
    }),
    ("remove_dir while a listing is open", |parent| {
        let _held = open_for_listing(&parent.join("empty"));
        fs::remove_dir(parent.join("empty")).expect("the directory is removed");
    }),
    ("remove_dir_all of an empty directory", |parent| {
        remove_dir_all(&parent.join("empty"));
    }),
    ("remove_dir_all of a tree", |parent| remove_dir_all(&parent.join("d"))),
    ("a rename over a file that is open", |parent| {
        let _held = File::open(parent.join("b")).expect("the file opens");
        fs::rename(parent.join("a"), parent.join("b")).expect("the file is renamed");
    }),
    ("moving a directory while a listing of it is open", |parent| {
        let _held = open_for_listing(&parent.join("d"));
        fs::rename(parent.join("d"), parent.join("away/d")).expect("the directory moves");
    }),
];

#[test]
fn a_sync_finds_every_kind_of_deletion() {
    // <llm-prose>
    // The watch reports no event for its own root, so deleting directly inside the root
    // is a separate case.
    // </llm-prose>
    for parent in ["", "t"] {
        for (name, delete) in DELETIONS {
            let (_dir, root) = temp_root();
            let parent = root.join(parent);
            fs::create_dir_all(&parent).expect("the parent is made");
            build(&parent);
            let mut watcher = Watcher::new(&root);
            watcher.settle();
            let before = watcher.view();
            delete(&parent);
            watcher.sync(SyncMode::Events);
            assert_ne!(watcher.view(), before, "{name}: {:?}", watcher.log);
            assert_eq!(
                watcher.view(),
                view_from_scratch(&root),
                "{name}: {:?}",
                watcher.log
            );
        }
    }
}

#[test]
fn a_directory_that_is_made_again_has_its_new_name() {
    for removed_as in ["A", "a"] {
        for syncs_between in [true, false] {
            let (_dir, root) = temp_root();
            let parent = root.join("t");
            fs::create_dir_all(parent.join("a")).expect("the directories are made");
            let mut watcher = Watcher::new(&root);
            watcher.settle();
            remove_dir_all(&parent.join(removed_as));
            if syncs_between {
                watcher.sync(SyncMode::Events);
                assert_eq!(watcher.view(), view_from_scratch(&root), "{removed_as}");
            }
            fs::create_dir(parent.join("a")).expect("the directory is made");
            fs::write(parent.join("a/new"), "x").expect("the file is written");
            watcher.sync(SyncMode::Events);
            assert_eq!(
                watcher.view(),
                view_from_scratch(&root),
                "removed as {removed_as}, a sync in between: {syncs_between}: {:?}",
                watcher.log
            );
        }
    }
}

#[test]
fn a_sync_finds_a_deletion_while_another_handle_is_open() {
    let (_dir, root) = temp_root();
    fs::create_dir_all(root.join("t/d")).expect("the directories are made");
    fs::write(root.join("t/f"), "x").expect("the file is written");
    let mut watcher = Watcher::new(&root);
    watcher.settle();

    let held =
        [open_for_attributes(&root.join("t/f")), open_for_listing(&root.join("t/d"))];
    fs::remove_file(root.join("t/f")).expect("the file is removed");
    fs::remove_dir(root.join("t/d")).expect("the directory is removed");
    drop(held);
    watcher.sync(SyncMode::Events);
    let left: Vec<RelPath> = watcher.store.iter().map(|(path, ..)| path).collect();
    assert_eq!(left, [RelPath::root(), RelPath::new(b"t").expect("the path is valid")]);

    let stats = watcher
        .engine
        .platform()
        .watcher_stats()
        .windows
        .expect("the handles were opened");
    let reports_every_delete = match stats.file_system {
        FileSystem::Ntfs => true,
        FileSystem::Refs => false,
        FileSystem::Other | FileSystem::Unknown(_) => {
            panic!("the test volume is NTFS or ReFS, and not {:?}", stats.file_system)
        }
    };
    assert!(!stats.listings_without_ids);
    // <llm-prose>
    // On volumes that don't report these deletions, this checks that the journal led the
    // sync to `t` rather than a leftover event.
    // </llm-prose>
    let log = watcher.log.borrow();
    let has_removed = log.iter().any(|line| line.contains("Removed"));
    if reports_every_delete {
        assert!(has_removed, "{log:?}");
    } else {
        watcher.expect_journal();
        let has_records = |line: &String| {
            line.starts_with("journal: Ok(") && !line.starts_with("journal: Ok(0)")
        };
        assert!(log.iter().any(has_records), "{log:?}");
        assert!(!has_removed, "{log:?}");
    }
}
