// SPDX-License-Identifier: MPL-2.0

use super::support::*;
use std::process::Command;

// <llm-prose>
// Browsers write a `Zone.Identifier` stream for every downloaded file. If its event
// included the colon, watchy would treat it as lost events and crawl.
// </llm-prose>
#[test]
fn an_event_about_a_stream_names_the_file() {
    let (_dir, root) = temp_root();
    fs::create_dir(root.join("d")).expect("the directory is made");
    fs::write(root.join("d/f.txt"), "x").expect("the file is written");
    let stream = root.join("d").join("f.txt:Zone.Identifier");
    type Change = fn(&Path) -> io::Result<()>;
    let changes: [(&str, Change); 4] = [
        ("a new stream", |stream| fs::write(stream, "ZoneId=3")),
        ("a stream that is written again", |stream| {
            fs::write(stream, "ZoneId=4, longer")
        }),
        ("a copy of a file with a stream", |stream| {
            let dir = stream.parent().expect("the file is in a directory");
            fs::copy(dir.join("f.txt"), dir.join("copy.txt")).map(drop)
        }),
        ("a stream that is removed", |stream| fs::remove_file(stream)),
    ];
    let mut watcher = Watcher::new(&root);
    watcher.settle();
    for (name, change) in changes {
        let before = watcher.store.last_change();
        change(&stream).expect("the change works");
        watcher.sync(SyncMode::Events);
        let log = watcher.log.borrow();
        assert_eq!(watcher.engine.last_crawl(), None, "{name}: {log:?}");
        assert!(watcher.store.last_change() > before, "{name}: {log:?}");
        assert_eq!(watcher.view(), view_from_scratch(&root), "{name}: {log:?}");
        assert!(!log.iter().any(|line| line.contains(':') && line.contains("Zone")));
        drop(log);
        watcher.settle();
    }
}

// <llm-prose>
// Watchy opens every path with a case-insensitive flag. Inside a case-sensitive
// directory, such as one created by WSL, Windows must ignore that flag.
// </llm-prose>
#[test]
fn names_that_differ_in_case_are_two_files_if_the_directory_says_so() {
    let (_dir, root) = temp_root();
    let dir = root.join("d");
    fs::create_dir(&dir).expect("the directory is made");
    let path = dir.to_str().expect("the path is Unicode").trim_start_matches(r"\\?\");
    let output = Command::new("fsutil")
        .args(["file", "setCaseSensitiveInfo", path, "enable"])
        .output()
        .expect("fsutil runs");
    if !output.status.success() {
        println!("skipped: {}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    let (mut sys, _late) = native(&root);
    sys.open_handles().expect("the root opens");
    let [small, large] = ["d/a", "d/A"]
        .map(|path| RelPath::new(path.as_bytes()).expect("the path is valid"));
    let mut watcher = Watcher::new(&root);
    watcher.settle();
    fs::write(dir.join("a"), "1").expect("the file is written");
    fs::write(dir.join("A"), "four").expect("the file is written");
    assert_eq!(sys.stat(&small).expect("the file is there").size, 1);
    assert_eq!(sys.stat(&large).expect("the file is there").size, 4);
    watcher.sync(SyncMode::Events);
    assert_eq!(watcher.view(), view_from_scratch(&root), "{:?}", watcher.log);

    fs::remove_file(dir.join("a")).expect("the file is removed");
    let error = sys.stat(&small).expect_err("only the other file is there");
    assert_eq!(error.kind(), ErrnoKind::Gone);
    watcher.sync(SyncMode::Events);
    assert_eq!(watcher.view(), view_from_scratch(&root), "{:?}", watcher.log);
    fs::rename(dir.join("A"), dir.join("a")).expect("the file is renamed");
    watcher.sync(SyncMode::Events);
    assert_eq!(watcher.view(), view_from_scratch(&root), "{:?}", watcher.log);
    sys.close_handles();
}
