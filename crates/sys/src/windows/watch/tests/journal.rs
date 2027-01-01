// SPDX-License-Identifier: MPL-2.0

use super::support::*;

// <llm-prose>
// Each kind of change uses its own file so another change's record can't stand in for it.
// If our journal read mask missed one of these reasons, its record would be missing.
// </llm-prose>
#[test]
fn the_journal_has_the_file_and_the_parent_of_each_change() {
    let (_dir, root) = temp_root();
    fs::create_dir_all(root.join("t/removed-dir")).expect("the directories are made");
    fs::create_dir(root.join("elsewhere")).expect("the directory is made");
    let files = ["written", "truncated", "read-only", "deleted", "renamed", "replaced"];
    for name in files {
        fs::write(root.join("t").join(name), "x").expect("the file is written");
    }
    for name in ["linked", "replacing"] {
        fs::write(root.join("elsewhere").join(name), "x").expect("the file is written");
    }
    let (mut sys, _late) = native(&root);
    sys.open_handles().expect("the root opens");
    let parent = id_at(&mut sys, "t");
    // <llm-prose>
    // `linked` and `replacing` start in `elsewhere`, so only the hard link or rename
    // gives them a record with `t` as the parent.
    // </llm-prose>
    let changed = [
        ("a write", "t/written"),
        ("a truncation", "t/truncated"),
        ("an attribute change", "t/read-only"),
        ("a deletion", "t/deleted"),
        ("a rename", "t/renamed"),
        ("a hard link", "elsewhere/linked"),
        ("a rename over a file, the replaced one", "t/replaced"),
        ("a rename over a file, the new one", "elsewhere/replacing"),
        ("a deletion while another handle is open", "t/removed-dir"),
    ];
    let files: Vec<(&str, ListedId)> =
        changed.iter().map(|(change, path)| (*change, id_at(&mut sys, path))).collect();
    let before = sys.journal_state().expect("the volume has a journal");

    let t = root.join("t");
    fs::write(t.join("written"), "more").expect("the file is written");
    OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(t.join("truncated"))
        .expect("the file is truncated");
    let mut permissions =
        fs::metadata(t.join("read-only")).expect("the file is there").permissions();
    permissions.set_readonly(true);
    fs::set_permissions(t.join("read-only"), permissions).expect("attributes are set");
    fs::remove_file(t.join("deleted")).expect("the file is removed");
    fs::rename(t.join("renamed"), t.join("renamed-to")).expect("the file is renamed");
    fs::hard_link(root.join("elsewhere/linked"), t.join("link")).expect("a link is made");
    fs::rename(root.join("elsewhere/replacing"), t.join("replaced"))
        .expect("the file is replaced");
    let held = open_for_listing(&t.join("removed-dir"));
    fs::remove_dir(t.join("removed-dir")).expect("the directory is removed");

    let records = records_since(&mut sys, before);
    drop(held);
    for (change, file) in files {
        let record = JournalRecord { file, parent };
        assert!(records.contains(&record), "{change}: {records:?} has {record:?}");
    }
    sys.close_handles();
}

// <llm-prose>
// The engine reads whatever a journal record names, so if its own reads wrote journal
// records, it would loop forever.
// </llm-prose>
#[test]
fn looks_leave_no_records() {
    let (_dir, root) = temp_root();
    fs::create_dir(root.join("d")).expect("the directory is made");
    fs::write(root.join("d/f"), "x").expect("the file is written");
    let (mut sys, _late) = native(&root);
    sys.open_handles().expect("the root opens");
    let (dir, file) = (id_at(&mut sys, "d"), id_at(&mut sys, "d/f"));
    let before = sys.journal_state().expect("the volume has a journal");
    let mut watcher = Watcher::new(&root);
    watcher.sync(SyncMode::Crawl);
    watcher.sync(SyncMode::Crawl);
    for _ in 0..3 {
        watcher.sync(SyncMode::Events);
    }
    fs::read(root.join("d/f")).expect("the file is read");
    let is_ours = |record: &JournalRecord| {
        [dir, file].contains(&record.file) || record.parent == dir
    };
    let records = records_since(&mut sys, before);
    assert!(!records.iter().any(is_ours), "{records:?} has neither {dir:?} nor {file:?}");

    fs::write(root.join("d/f"), "more").expect("the file is written");
    let records = records_since(&mut sys, before);
    assert!(records.iter().any(is_ours), "a write has a record: {records:?}");
    sys.close_handles();
}

#[test]
fn a_deletion_that_returned_is_below_the_next_number() {
    const THREADS: usize = 8;
    const ROUNDS: usize = 125;
    let (_dir, root) = temp_root();
    if skips_other_volumes(&root) {
        return;
    }
    thread::scope(|scope| {
        for thread in 0..THREADS {
            let root = &root;
            scope.spawn(move || {
                let parent_name = format!("w{thread}");
                fs::create_dir(root.join(&parent_name)).expect("the directory is made");
                let (mut sys, _late) = native(root);
                sys.open_handles().expect("the root opens");
                let parent = id_at(&mut sys, &parent_name);
                for round in 0..ROUNDS {
                    let name = format!("{parent_name}/d{round}");
                    let path = root.join(&name);
                    fs::create_dir(&path).expect("the directory is made");
                    let file = id_at(&mut sys, &name);
                    let held = open_for_listing(&path);
                    let before = sys.journal_state().expect("the volume has a journal");
                    fs::remove_dir(&path).expect("the directory is removed");
                    let records = records_since(&mut sys, before);
                    drop(held);
                    let record = JournalRecord { file, parent };
                    assert!(records.contains(&record), "{name}: no record {record:?}");
                }
                sys.close_handles();
            });
        }
    });
}

#[test]
fn a_record_of_a_file_with_two_names_has_the_right_parent() {
    let (_dir, root) = temp_root();
    for dir in ["a", "b"] {
        fs::create_dir(root.join(dir)).expect("the directory is made");
    }
    let [first, second, renamed] = ["a/x", "b/y", "b/z"].map(|name| root.join(name));
    fs::write(&first, "x").expect("the file is written");
    fs::hard_link(&first, &second).expect("the link is made");
    let (mut sys, _late) = native(&root);
    sys.open_handles().expect("the root opens");
    let [a, b, file] = ["a", "b", "a/x"].map(|path| id_at(&mut sys, path));
    // <llm-prose>
    // On NTFS, a write records the directory with the lower file number. Because NTFS
    // reuses file numbers, either `a` or `b` can have the lower one.
    // </llm-prose>
    let either = [a, b];
    let mut expect_parent = |what: &str, allowed: &[ListedId], change: &dyn Fn()| {
        let before = sys.journal_state().expect("the volume has a journal");
        change();
        let mut records = records_since(&mut sys, before);
        records.retain(|record| record.file == file);
        assert!(!records.is_empty(), "{what}: the change has a record");
        assert!(
            records.iter().all(|record| allowed.contains(&record.parent)),
            "{what}: {records:?} only has parents from {allowed:?}"
        );
    };
    let write = |path: &Path| fs::write(path, "more").expect("the file is written");
    expect_parent("a write through the first name", &either, &|| write(&first));
    expect_parent("a write through the second name", &either, &|| write(&second));
    expect_parent("a rename of the second name", &[b], &|| {
        fs::rename(&second, &renamed).expect("the name is renamed");
    });
    expect_parent("a removal of the first name", &[a], &|| {
        fs::remove_file(&first).expect("the name is removed");
    });
    expect_parent("a write through the name that is left", &[b], &|| write(&renamed));
    sys.close_handles();
}
