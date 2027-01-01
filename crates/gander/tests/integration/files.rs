// SPDX-License-Identifier: MPL-2.0

use crate::{
    backend::gander,
    helpers::{PATIENCE, reliable, runtime, test_dir},
    mirror::changed_paths,
};
#[cfg(unix)]
use gander::Errno;
use gander::{
    ErrnoKind, Error, FileChange, FileClock, FileKind, FileObservation, FileSubscription,
    Notice, Query, TargetState, view::Tick,
};
use std::{
    collections::BTreeSet,
    env,
    fs::{self, File},
    future::ready,
    path::Path,
    time::Duration,
};
#[cfg(unix)]
use std::{
    ffi::OsStr,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
};
use tokio::{
    select,
    task::{JoinSet, yield_now},
    time::timeout,
};

pub(crate) async fn next(changes: &mut FileSubscription) -> FileObservation {
    let next = timeout(PATIENCE, changes.next()).await;
    next.expect("a result comes in time").expect("the runtime is running")
}

// <llm-prose>
/// One save can produce several results.
// </llm-prose>
pub(crate) async fn expect_size(
    changes: &mut FileSubscription,
    size: usize,
) -> FileObservation {
    loop {
        let seen = next(changes).await;
        if let TargetState::Present { stat } = seen.state
            && stat.size == size as u64
        {
            return seen;
        }
    }
}

pub(crate) fn write(path: &Path, contents: &str) {
    fs::write(path, contents).expect("file written");
}

fn save_by_rename(path: &Path, contents: &str) {
    let new = path.with_extension("new");
    write(&new, contents);
    fs::rename(new, path).expect("file renamed");
}

fn save_by_removal(path: &Path, contents: &str) {
    fs::remove_file(path).expect("file removed");
    write(path, contents);
}

#[tokio::test]
async fn every_way_to_save_a_file_is_reported() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    write(&path, "");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    for settle in [Duration::ZERO, Duration::from_millis(50)] {
        let mut changes = settings.subscribe(settle);
        let first = next(&mut changes).await;
        let notice =
            if cfg!(windows) { Notice::AtNextCheck } else { Notice::EventDriven };
        assert_eq!((first.change, first.notice), (FileChange::Initial, notice));
        for (size, save) in [write, save_by_rename, save_by_removal].iter().enumerate() {
            let contents = "x".repeat(size + 1);
            save(&path, &contents);
            let seen = expect_size(&mut changes, contents.len()).await;
            assert_eq!(seen.change, FileChange::Changed);
            let file = File::open(settings.path()).expect("the file is there");
            assert!(seen.matches_file(&file).expect("metadata read"));
        }
        write(&path, "");
    }
}

#[tokio::test]
async fn an_old_result_doesnt_match_a_new_file() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    write(&path, "old");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let seen = settings.query().await.expect("the runtime is running");
    save_by_rename(&path, "new");
    let file = File::open(&path).expect("the file is there");
    assert!(!seen.matches_file(&file).expect("metadata read"));

    let changed = settings.since(seen.clock).await.expect("the runtime is running");
    assert_eq!(changed.change, FileChange::Changed);
    assert!(changed.matches_file(&file).expect("metadata read"));
}

#[tokio::test]
async fn a_file_can_appear_in_a_missing_directory() {
    let dir = test_dir();
    let path = dir.path().join("a/b/settings");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let mut changes = settings.subscribe(Duration::ZERO);
    assert_eq!(next(&mut changes).await.state, TargetState::Missing);
    fs::create_dir_all(dir.path().join("a/b")).expect("directories created");
    write(&path, "x");
    expect_size(&mut changes, 1).await;
    fs::remove_dir_all(dir.path().join("a")).expect("directories removed");
    while next(&mut changes).await.state != TargetState::Missing {}
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_file_is_followed() {
    let dir = test_dir();
    for name in ["home", "dotfiles"] {
        fs::create_dir(dir.path().join(name)).expect("directory created");
    }
    let file = dir.path().join("dotfiles/settings");
    let link = dir.path().join("home/settings");
    write(&file, "");
    symlink("../dotfiles/settings", &link).expect("symlink created");
    let settings = gander().await.watch_file(&link).await.expect("file watched");
    let mut changes = settings.subscribe(Duration::ZERO);
    next(&mut changes).await;
    for (size, save) in [write, save_by_rename, save_by_removal].iter().enumerate() {
        let contents = "x".repeat(size + 1);
        save(&file, &contents);
        expect_size(&mut changes, contents.len()).await;
    }
}

#[tokio::test]
async fn a_dropped_wait_loses_nothing() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    write(&path, "");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let mut changes = settings.subscribe(Duration::from_millis(50));
    next(&mut changes).await;
    write(&path, "x");
    let seen = async {
        let mut limit = Duration::from_millis(1);
        loop {
            if let Ok(seen) = timeout(limit, changes.next()).await {
                return seen.expect("the runtime is running");
            }
            limit += Duration::from_millis(1);
        }
    };
    let seen = timeout(PATIENCE, seen).await.expect("a result comes in time");
    assert_eq!(seen.change, FileChange::Changed);
}

// <llm-prose>
// Because this runtime is single-threaded, a call's request can't get a reply before
// `select!` drops it.
// </llm-prose>
#[tokio::test]
async fn a_caller_that_drops_each_wait_at_once_hears_of_a_change() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let mut changes = settings.subscribe(Duration::ZERO);
    let hears_of = async |changes: &mut FileSubscription, size: Option<u64>| loop {
        select! {
            biased;
            seen = changes.next() => {
                let seen = seen.expect("the runtime is running");
                if seen.state.stat().map(|stat| stat.size) == size {
                    return;
                }
            }
            () = ready(()) => yield_now().await,
        }
    };
    let first = timeout(PATIENCE, hears_of(&mut changes, None)).await;
    first.expect("the first result comes");
    write(&path, "x");
    let seen = timeout(PATIENCE, hears_of(&mut changes, Some(1))).await;
    seen.expect("the change is reported");
}

#[test]
fn a_watch_ends_with_its_runtime() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    let runtime = runtime();
    let settings = runtime.block_on(async {
        gander().await.watch_file(&path).await.expect("file watched")
    });
    drop(runtime);
    let expected = Err(Error::GanderStopped);
    let runtime = crate::helpers::runtime();
    assert_eq!(runtime.block_on(settings.query()), expected);
}

#[tokio::test]
async fn clocks_tell_what_changed_and_belong_to_one_watch() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    let gander = gander().await;
    let settings = gander.watch_file(&path).await.expect("file watched");
    let missing = settings.query().await.expect("the runtime is running");
    assert_eq!(
        (missing.state, missing.change, missing.may_have_missed),
        (TargetState::Missing, FileChange::Initial, false)
    );
    write(&path, "x");
    let created = settings.since(missing.clock).await.expect("the runtime is running");
    assert_eq!(created.change, FileChange::Changed);
    let stat = created.state.stat().expect("the file is there");
    assert_eq!(stat.size, 1);

    let again = gander.watch_file(&path).await.expect("file watched");
    let foreign = again.since(created.clock).await.expect("the runtime is running");
    assert_eq!(foreign.state, created.state);
    assert_eq!((foreign.change, foreign.may_have_missed), (FileChange::Changed, true));

    let tick = Tick(created.clock.tick.0 + 1_000);
    let future = FileClock { tick, ..created.clock };
    let seen = settings.next_after(future, Duration::ZERO).await;
    let seen = seen.expect("the runtime is running");
    assert_eq!((seen.change, seen.may_have_missed), (FileChange::Changed, true));

    fs::remove_file(&path).expect("file removed");
    let removed = settings.since(created.clock).await.expect("the runtime is running");
    assert_eq!(
        (removed.state, removed.change),
        (TargetState::Missing, FileChange::Changed)
    );
    drop(settings);
    let removed = again.since(foreign.clock).await.expect("the other watch goes on");
    assert_eq!(removed.state, TargetState::Missing);
}

// <llm-prose>
// Without events for every write, a file with recent timestamps still counts as changed.
// </llm-prose>
#[cfg(target_os = "linux")]
#[tokio::test]
async fn an_untouched_file_is_unchanged() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    write(&path, "x");
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let first = settings.query().await.expect("the runtime is running");
    write(&dir.path().join("other"), "");
    let second = settings.since(first.clock).await.expect("the runtime is running");
    let expected =
        FileObservation { clock: second.clock, change: FileChange::Unchanged, ..first };
    assert_eq!(second, expected);
}

#[tokio::test]
async fn a_clone_and_a_subscription_keep_the_watch() {
    let dir = test_dir();
    let path = dir.path().join("settings");
    let gander = gander().await;
    let settings = gander.watch_file(&path).await.expect("file watched");
    let clone = settings.clone();
    let mut changes = settings.subscribe(Duration::ZERO);
    drop((settings, gander));
    assert_eq!(next(&mut changes).await.state, TargetState::Missing);
    write(&path, "x");
    let seen = clone.query().await.expect("the runtime is running");
    assert_eq!(seen.state.stat().map(|stat| stat.size), Some(1));
    drop(clone);
    expect_size(&mut changes, 1).await;
}

#[tokio::test]
async fn a_relative_path_is_made_absolute() {
    let gander = gander().await;
    let manifest = gander.watch_file("Cargo.toml").await.expect("file watched");
    let expected = env::current_dir().expect("it exists").join("Cargo.toml");
    assert_eq!(manifest.path(), expected);
    let seen = manifest.query().await.expect("the runtime is running");
    let file = File::open(manifest.path()).expect("the file is there");
    assert!(seen.matches_file(&file).expect("metadata read"));

    let error = gander.watch_file("").await.expect_err("there is no path");
    let Error::CantWatch { path, .. } = &error else { panic!("{error:?}") };
    assert_eq!(path, Path::new(""));
}

#[cfg(unix)]
#[tokio::test]
async fn the_end_of_a_path_can_need_a_directory() {
    let dir = test_dir();
    write(&dir.path().join("file"), "x");
    fs::create_dir(dir.path().join("dir")).expect("directory created");
    for (link, target) in [("to_file", "file"), ("to_dir", "dir")] {
        symlink(target, dir.path().join(link)).expect("symlink created");
    }
    let gander = gander().await;
    for name in ["file", "dir", "missing", "to_file", "to_dir"] {
        for end in ["", "/", "/.", "/./", "/..", "/../"] {
            let path = dir.path().join(format!("{name}{end}"));
            let watched = gander.watch_file(&path).await.expect("file watched");
            let seen = watched.query().await.expect("the runtime is running");
            match File::open(&path) {
                Ok(file) => {
                    let is_same = seen.matches_file(&file).expect("metadata read");
                    assert!(is_same, "{path:?}: {seen:?}");
                }
                Err(_) => assert_eq!(seen.state, TargetState::Missing, "{path:?}"),
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_name_doesnt_have_to_be_utf8() {
    let dir = test_dir();
    // <llm-prose>
    // Some file systems reject non-UTF-8 names.
    // </llm-prose>
    let path = dir.path().join(OsStr::from_bytes(b"\xff"));
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    assert_eq!(settings.path(), path);
    if fs::write(&path, "x").is_ok() {
        let seen = settings.query().await.expect("the runtime is running");
        assert_eq!(seen.state.stat().map(|stat| stat.size), Some(1));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cant_be_seen_is_unknown() {
    let dir = test_dir();
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).expect("directory created");
    let path = locked.join("settings");
    write(&path, "x");
    let set_mode = |mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(&locked, mode).expect("mode set");
    };
    set_mode(0o000);
    let expected = match fs::metadata(&path) {
        Ok(_) => return println!("skipped: this user can read everything"),
        Err(error) => Errno::from_unix(error.raw_os_error().expect("it has a number")),
    };
    let settings = gander().await.watch_file(&path).await.expect("file watched");
    let seen = settings.query().await;
    set_mode(0o700);
    let state = seen.expect("the runtime is running").state;
    assert_eq!(state, TargetState::Unknown { error: expected });
    let seen = settings.query().await.expect("the runtime is running");
    assert_eq!(seen.state.stat().map(|stat| stat.size), Some(1));
}

#[tokio::test]
async fn a_file_in_an_ignored_directory_is_reported() {
    let dir = test_dir();
    let config = dir.path().join(".watchmanconfig");
    write(&config, r#"{"ignore_dirs": ["build"]}"#);
    fs::create_dir(dir.path().join("build")).expect("directory created");
    let path = dir.path().join("build/log");
    let gander = gander().await;
    let root = gander.watch(dir.path()).await.expect("root watched");
    let log = gander.watch_file(&path).await.expect("file watched");
    let mut changes = log.subscribe(Duration::ZERO);
    next(&mut changes).await;
    write(&path, "x");
    expect_size(&mut changes, 1).await;
    let roots = gander.roots().await.expect("the runtime is running");
    assert_eq!(roots, [root.path()], "a file isn't a root");
}

#[tokio::test]
async fn many_files_are_watched_at_once() {
    const FILES: usize = 200;
    let dir = test_dir();
    let gander = gander().await;
    let mut subscriptions = Vec::new();
    for index in 0..FILES {
        let path = dir.path().join(index.to_string());
        let file = gander.watch_file(&path).await.expect("file watched");
        let mut changes = file.subscribe(Duration::ZERO);
        next(&mut changes).await;
        subscriptions.push(changes);
    }
    let mut waiting = JoinSet::new();
    for mut changes in subscriptions {
        waiting.spawn(async move { expect_size(&mut changes, 1).await });
    }
    for index in 0..FILES {
        write(&dir.path().join(index.to_string()), "x");
    }
    let seen = timeout(PATIENCE, waiting.join_all()).await.expect("all are reported");
    assert_eq!(seen.len(), FILES);
}

#[tokio::test]
async fn a_directory_can_be_watched_once_it_exists() {
    let dir = test_dir();
    let path = dir.path().join("a/snippets");
    let gander = gander().await;
    let missing = gander.watch(&path).await.expect_err("it doesn't exist yet");
    let Error::CantWatch { error: Some(error), .. } = &missing else {
        panic!("{missing:?}")
    };
    assert_eq!(error.kind(), ErrnoKind::Gone);

    let directory = gander.watch_file(&path).await.expect("path watched");
    let mut changes = directory.subscribe(Duration::ZERO);
    assert_eq!(next(&mut changes).await.state, TargetState::Missing);
    fs::create_dir_all(&path).expect("directories created");
    let is_dir = |seen: FileObservation| {
        seen.state.stat().is_some_and(|stat| stat.kind == FileKind::Dir)
    };
    while !is_dir(next(&mut changes).await) {}
    let root = gander.watch(&path).await.expect("root watched");
    write(&path.join("new"), "");
    let query = Query { sync: reliable(), ..Query::default() };
    let result = root.query(query).await.expect("root is there");
    let paths: BTreeSet<_> = changed_paths(&result.changes).into_iter().collect();
    assert_eq!(paths, BTreeSet::from([".".to_owned(), "new".to_owned()]));
}
