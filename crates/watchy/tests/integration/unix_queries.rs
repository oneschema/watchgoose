// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::watchy,
    helpers::{reliable, set_mode, test_dir},
    mirror::{Mirror, changed_paths, written_file},
};
use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
#[cfg(target_os = "linux")]
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
#[cfg(target_os = "linux")]
use std::ptr;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::Path,
    thread,
    time::{Duration, Instant, SystemTime},
};
use watchy::{
    Changes, Clock, Errno, Filter, PathState, Query, RelPath, RemovalReason, RemovedPath,
    SyncMode, Timestamp, UnreadablePath,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paths_can_be_longer_than_the_system_limit() {
    let dir = test_dir();
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let name = "d".repeat(200);
    let flags = OFlags::RDONLY | OFlags::DIRECTORY;
    let mut deepest = open(dir.path(), flags, Mode::empty()).expect("directory opened");
    for _ in 0..25 {
        mkdirat(&deepest, &name, Mode::RWXU).expect("directory created");
        deepest =
            openat(&deepest, &name, flags, Mode::empty()).expect("directory opened");
    }
    let create = OFlags::WRONLY | OFlags::CREATE;
    let file = openat(&deepest, "file", create, Mode::RUSR | Mode::WUSR);
    File::from(file.expect("file created")).write_all(b"1").expect("file written");
    let first = Query { sync: reliable(), ..Query::default() };
    let first = root.query(first).await.expect("query answered");
    assert_eq!(first.unreadable, []);
    assert_eq!(changed_paths(&first.changes).len(), 27);

    let file = openat(&deepest, "file", OFlags::WRONLY, Mode::empty());
    File::from(file.expect("file opened")).write_all(b"22").expect("file written");
    let path = format!("{}file", format!("{name}/").repeat(25));
    written_file(&root, first.clock, SyncMode::Normal, &path, 2).await;
}

fn after_new_mode(since: Clock) -> Query {
    Query { since: Some(since), sync: reliable(), ..Query::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_directories_are_reported_and_recover() {
    let dir = test_dir();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).expect("directory created");
    fs::write(locked.join("file"), "file").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    assert_eq!(changed_paths(&first.changes), [".", "locked", "locked/file"]);

    set_mode(&locked, 0o000);
    if File::open(&locked).is_ok() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let second = root.query(after_new_mode(first.clock)).await.expect("query answered");
    set_mode(&locked, 0o755);
    let Changes::Delta { changed, removed } = second.changes else {
        panic!("the clock is from this root")
    };
    let state = changed.iter().find(|file| file.path.as_bytes() == b"locked");
    let state = &state.expect("the directory is reported").state;
    let PathState::UnreadableDir { error, .. } = state else {
        panic!("{state:?} is a directory that can't be listed")
    };
    assert_eq!(*error, Errno::from_unix(13));
    let removed: Vec<_> = removed.into_iter().map(|removed| removed.path).collect();
    assert_eq!(removed, [RelPath::new(b"locked/file").expect("path is valid")]);

    let third = root.query(after_new_mode(second.clock)).await.expect("query answered");
    let changed = changed_paths(&third.changes);
    for path in ["locked", "locked/file"] {
        assert!(changed.iter().any(|changed| changed == path), "{changed:?} has {path}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn files_in_a_directory_that_cannot_be_searched_are_reported() {
    let dir = test_dir();
    let locked = dir.path().join("locked");
    let file = locked.join("file");
    fs::create_dir(&locked).expect("directory created");
    fs::write(&file, "contents").expect("file written");
    set_mode(&locked, 0o444);
    if fs::metadata(&file).is_ok() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    set_mode(&locked, 0o755);
    assert_eq!(changed_paths(&first.changes), [".", "locked", "locked/file"]);
    let Changes::Fresh { files } = first.changes else { panic!("there was no clock") };
    assert_eq!(files[2].state, PathState::Unknown { error: Errno::from_unix(13) });
    let path = RelPath::new(b"locked/file").expect("path is valid");
    assert_eq!(first.unreadable, [UnreadablePath { path, error: Errno::from_unix(13) }]);

    let mut mirror = Mirror::new(root);
    mirror.sync = reliable();
    mirror.check().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_filter_does_not_hide_directories_that_cannot_be_read() {
    let dir = test_dir();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).expect("directory created");
    fs::write(locked.join("main.rs"), "contents").expect("file written");
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let filter = Filter::Glob("**/*.rs".to_owned());
    let query = |since| Query {
        since,
        filter: filter.clone(),
        sync: reliable(),
        ..Query::default()
    };
    let first = root.query(query(None)).await.expect("query answered");
    assert_eq!(first.unreadable, []);

    set_mode(&locked, 0o000);
    if File::open(&locked).is_ok() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let delta = root.query(query(Some(first.clock))).await.expect("query answered");
    let fresh = root.query(query(None)).await.expect("query answered");
    set_mode(&locked, 0o755);
    let path = RelPath::new(b"locked").expect("path is valid");
    let unreadable = [UnreadablePath { path, error: Errno::from_unix(13) }];
    assert_eq!(delta.unreadable, unreadable);
    assert_eq!(fresh.unreadable, unreadable);
    assert_eq!(changed_paths(&fresh.changes), [""; 0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreachable_files_are_not_reported_as_gone() {
    let dir = test_dir();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).expect("directory created");
    for name in ["kept", "deleted"] {
        fs::write(locked.join(name), "contents").expect("file written");
    }
    let root = watchy().await.watch(dir.path()).await.expect("root watched");
    let first = root.query(Query::default()).await.expect("query answered");
    let reasons = |changes| {
        let Changes::Delta { removed, .. } = changes else {
            panic!("the clock is from this root")
        };
        let row = |removed: RemovedPath| {
            let is_gone = match removed.reason {
                RemovalReason::Gone { .. } => true,
                RemovalReason::Unreachable { .. } => false,
                RemovalReason::Filtered { .. } => panic!("there is no filter"),
            };
            (removed.path.to_string(), is_gone)
        };
        removed.into_iter().map(row).collect::<BTreeMap<_, _>>()
    };
    set_mode(&locked, 0o300);
    if File::open(&locked).is_ok() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    let second = root.query(after_new_mode(first.clock)).await.expect("query answered");
    let both = [("locked/deleted".to_owned(), false), ("locked/kept".to_owned(), false)];
    assert_eq!(reasons(second.changes), BTreeMap::from(both));

    fs::remove_file(locked.join("deleted")).expect("file removed");
    set_mode(&locked, 0o755);
    let third = root.query(after_new_mode(second.clock)).await.expect("query answered");
    let gone = [("locked/deleted".to_owned(), true)];
    assert_eq!(reasons(third.changes), BTreeMap::from(gone));
}

// <llm-prose>
// macOS returns negative nanoseconds here, whereas watchy's `Timestamp` always counts
// nanoseconds forward from `secs`.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_time_before_1970_is_reported() {
    let dir = test_dir();
    let path = dir.path().join("old");
    let file = File::create(&path).expect("file created");
    let time = SystemTime::UNIX_EPOCH - Duration::from_millis(1_500);
    file.set_modified(time).expect("time set");
    drop(file);
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    mirror.update().await.expect("root is there");
    let old = &mirror.states[&RelPath::new(b"old").expect("path is valid")].state;
    let metadata = fs::metadata(&path).expect("the file is there");
    assert!(old.matches(&metadata), "{old:?} is the state of the file");
    let expected = Timestamp { secs: -2, nanos: 500_000_000 };
    assert_eq!(old.stat().map(|stat| stat.mtime), Some(expected));
}

// <llm-prose>
// inotify generates no event for writes through a memory mapping. Because the page is
// already dirty, the second write doesn't change the timestamps either, leaving the close
// event as the only sign of it.
// </llm-prose>
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_through_mmap_is_reported_once_the_file_is_closed() {
    const LEN: usize = 4096;
    let dir = test_dir();
    let path = dir.path().join("mapped");
    fs::write(&path, [b'a'; LEN]).expect("file written");
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    let file = File::options().read(true).write(true).open(&path).expect("file opened");
    // <llm-prose>
    // SAFETY: Passing a null address without `MAP_FIXED` lets the kernel choose an unused
    // address, so the new mapping doesn't replace any existing memory.
    // </llm-prose>
    let mapping = unsafe {
        let access = ProtFlags::READ | ProtFlags::WRITE;
        mmap(ptr::null_mut(), LEN, access, MapFlags::SHARED, &file, 0)
    };
    let first_byte = mapping.expect("file mapped").cast::<u8>();
    // <llm-prose>
    // SAFETY: `first_byte` points to the start of a writable `LEN`-byte mapping of a
    // `LEN`-byte file, which stays mapped until after the last call to `write`, and no
    // references to that memory exist.
    // </llm-prose>
    let write = |byte| unsafe { first_byte.write_volatile(byte) };
    write(b'b');
    // <llm-prose>
    // We sleep first so watchy won't report the file again for having recent timestamps,
    // then crawl so it records the first write's ctime before the close.
    // </llm-prose>
    thread::sleep(Duration::from_millis(2_100));
    let crawl = Query { sync: SyncMode::Crawl, ..Query::default() };
    mirror.root.query(crawl).await.expect("query answered");
    mirror.update().await.expect("root is there");
    write(b'c');
    // <llm-prose>
    // SAFETY: `first_byte` and `LEN` are the exact address and length of the mapping
    // created above, no references to it exist, and nothing accesses that memory
    // afterward.
    // </llm-prose>
    unsafe { munmap(first_byte.cast(), LEN) }.expect("file unmapped");
    drop(file);
    mirror.check().await;
}

// <llm-prose>
// `write` sets the same contents and mtime every time, so after the second write to
// `file`, only the ctime tells `matches` that it changed.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_state_matches_only_the_file_that_was_reported() {
    let dir = test_dir();
    let path = dir.path().join("file");
    let copy = dir.path().join("copy");
    let write = |path: &Path| {
        let mut file = File::create(path).expect("file created");
        file.write_all(b"contents").expect("file written");
        file.set_modified(SystemTime::UNIX_EPOCH).expect("time set");
    };
    write(&path);
    let mut mirror =
        Mirror::new(watchy().await.watch(dir.path()).await.expect("root watched"));
    mirror.update().await.expect("root is there");
    let state = &mirror.states[&RelPath::new(b"file").expect("path is valid")].state;
    let matches = |path: &Path| {
        let by_metadata = state.matches(&fs::metadata(path).expect("the file is there"));
        let file = File::open(path).expect("the file is there");
        let by_file = state.matches_file(&file).expect("the open file has metadata");
        assert_eq!(by_file, by_metadata, "both ways to ask agree");
        by_file
    };
    assert!(matches(&path), "nothing has changed");
    write(&copy);
    assert!(!matches(&copy), "this is another file");
    write(&path);
    assert!(!matches(&path), "the file was written again");
}

#[tokio::test]
async fn contents_come_only_from_the_reported_file() {
    let dir = test_dir();
    let base = dir.path();
    fs::write(base.join("file"), "contents").expect("file written");
    symlink("target", base.join("link")).expect("symlink created");
    let mut mirror = Mirror::new(watchy().await.watch(base).await.expect("root watched"));
    mirror.update().await.expect("root is there");
    let state =
        |name: &[u8]| &mirror.states[&RelPath::new(name).expect("path is valid")].state;
    let read = |state: &PathState, name: &str| {
        let contents = state.read_file(&base.join(name), Vec::new(), Vec::write_all);
        contents.expect("nothing fails")
    };
    let file = state(b"file");
    let link = state(b"link");
    assert_eq!(read(file, "file"), Some(b"contents".to_vec()));
    assert_eq!(read(link, "link"), None);
    let target = |name: &str| link.read_link(&base.join(name)).expect("nothing fails");
    assert_eq!(target("link"), Some("target".into()));

    let _socket = UnixListener::bind(base.join("socket")).expect("socket created");
    fs::create_dir(base.join("dir")).expect("directory created");
    fs::write(base.join("other"), "contents").expect("file written");
    for name in ["link", "socket", "dir", "other", "other/below", "gone"] {
        assert_eq!(read(file, name), None, "{name}");
    }
    for name in ["file", "socket", "dir", "other/below", "gone"] {
        assert_eq!(target(name), None, "{name}");
    }

    let too_long = base.join("x".repeat(300));
    link.read_link(&too_long).expect_err("the name is too long");
    for state in [*file, PathState::Unknown { error: Errno::from_unix(5) }] {
        assert_eq!(state.read_link(&too_long).expect("nothing is opened"), None);
    }
}

// <llm-prose>
// Background checks mustn't help this test pass. We therefore wait until every path is
// covered and change each file only once, because on illumos a change makes a file
// uncovered again.
// </llm-prose>
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "takes 15 seconds, and longer on illumos"]
async fn events_are_enough_once_everything_is_covered() {
    const FILES: usize = 1_500;
    const PER_DIR: usize = 50;
    let base = test_dir();
    let root = base.path().join("root");
    let file = |index: usize| root.join(format!("d{}/f{index}", index / PER_DIR));
    for index in 0..FILES {
        fs::create_dir_all(file(index).parent().expect("files are in directories"))
            .expect("directory created");
        fs::write(file(index), b"old").expect("file written");
    }
    let mut mirror =
        Mirror::new(watchy().await.watch(&root).await.expect("root watched"));
    let patience = Instant::now() + Duration::from_secs(90);
    loop {
        mirror.update().await.expect("root is there");
        let result = mirror.root.query(Query::default()).await.expect("query answered");
        if result.uncovered.is_empty() {
            break;
        }
        assert!(Instant::now() < patience, "{:?} are left", result.uncovered);
        thread::sleep(Duration::from_secs(1));
    }
    for index in 0..FILES {
        let path = file(index);
        match index % 6 {
            0 => {
                // <llm-prose>
                // We don't use `fs::write` because on illumos the event for its write can
                // be lost: its truncation generates an event, and watchy could start
                // watching the file again during the write.
                // </llm-prose>
                let file = File::options().write(true).open(&path);
                file.expect("file opened").write_all(b"new").expect("file written");
            }
            1 => fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .expect("mode set"),
            2 => fs::remove_file(&path).expect("file removed"),
            3 => fs::rename(&path, path.with_extension("moved")).expect("file moved"),
            4 => {
                // <llm-prose>
                // On macOS, this directory may be over the registration limit, so we
                // create `inside` in it before moving the directory into the root.
                // </llm-prose>
                let new = base.path().join("new");
                fs::create_dir(&new).expect("directory created");
                fs::write(new.join("inside"), b"new").expect("file written");
                fs::remove_file(&path).expect("file removed");
                fs::rename(&new, &path).expect("directory moved");
            }
            _ => {
                let replacement = path.with_extension("tmp");
                fs::write(&replacement, b"replaced").expect("file written");
                fs::rename(&replacement, &path).expect("file replaced");
            }
        }
        mirror.check().await;
    }
}
