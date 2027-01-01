// SPDX-License-Identifier: MPL-2.0

use super::{path_status, root_status};
use crate::{
    bser,
    caller::Caller,
    commands::Handler,
    display::{command_line::Shell, path_status::write_path_status, theme::Styles},
    events::EventSender,
    peer::{Client, ClientId, Peer},
    registry::testing::{MovedAway, ReplacedAbove, TestRoot, block, write_unnoticed},
    session::Session,
    terminal::display_options,
    value::Value,
};
use serde::de::DeserializeOwned;
use std::{fs, path::Path};
use watchgoose_types::{
    config::{IgnoreRule, IgnoreSource, IgnoredPart},
    path_status::{
        DirectoryContents, Entry, InView, KnownPath, OnDisk, PathCoverage, PathState,
        PathStatus, WatchedPath,
    },
    paths::PathBytes,
    root_status::{LossReason, RootState, RootStatus, TreeState, WatchedRoot},
    stat::{FileKind, Stat},
    units::ByteSize,
};

fn ask<T: DeserializeOwned>(test: &TestRoot, run: Handler, path: &Path) -> T {
    let host = test.host();
    let peer = Peer { client: Client::Owner, pid: None };
    let (events, _received) = EventSender::new();
    let mut session = Session::new(ClientId(1), host, peer, Caller::internal(), events);
    let args = [Value::text("a status command"), Value::path(path)];
    let reply = block(run(&mut session, &args)).expect("the command works");
    let messages = reply.into_messages();
    let [message] = messages.as_slice() else { panic!("there is one answer") };
    bser::from_value(&Value::Object(message.clone())).expect("the answer is valid")
}

fn ask_root(test: &TestRoot) -> WatchedRoot {
    let run: Handler = |session, args| Box::pin(root_status(session, args));
    let status: RootStatus = ask(test, run, test.root.path());
    match status.state {
        RootState::Watched(watched) => *watched,
        state @ (RootState::NotWatched | RootState::Restoring | RootState::Ended(_)) => {
            panic!("the root is watched: {state:?}")
        }
    }
}

fn ask_known(test: &TestRoot, name: &str) -> (KnownPath, OnDisk) {
    let WatchedPath { known, on_disk, .. } = ask_path(test, name);
    (known.expect("the tree has been read"), on_disk)
}

fn stats(known: &KnownPath, on_disk: &OnDisk) -> [Stat; 2] {
    let InView::Present(present) = &known.in_view else { panic!("{known:?} is there") };
    let Entry::File(view) = present.entry else { panic!("{known:?} is a file") };
    let OnDisk::Present(disk) = on_disk else { panic!("{on_disk:?} is there") };
    [view, disk.stat]
}

fn path_status_of(test: &TestRoot, name: &str) -> PathStatus {
    let run: Handler = |session, args| Box::pin(path_status(session, args));
    ask(test, run, &test.root.path().join(name))
}

fn ask_path(test: &TestRoot, name: &str) -> WatchedPath {
    match path_status_of(test, name).state {
        PathState::Watched(watched) => *watched,
        state @ (PathState::NotWatched
        | PathState::Restoring(_)
        | PathState::Ignored(_)) => panic!("the path is watched: {state:?}"),
    }
}

#[test]
fn the_status_doesnt_wait_for_a_sync_or_start_one() {
    let test = TestRoot::new();
    let root = &test.root;
    let old = root.path().join("old");
    fs::write(&old, "old").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");

    let held = root.hold_syncs();
    fs::write(root.path().join("new"), "").expect("file written");
    held.wait_for_sync();
    fs::write(&old, "longer").expect("file written");

    let TreeState::Read(tree) = ask_root(&test).tree else { panic!("it has been read") };
    assert!(tree.sync_running_for_ms.is_some(), "{tree:?}");
    let expected =
        KnownPath { in_view: InView::NeverSeen, coverage: PathCoverage::Covered };
    assert_eq!(ask_known(&test, "new").0, expected);
    let (old, on_disk) = ask_known(&test, "old");
    assert_eq!(stats(&old, &on_disk).map(|stat| stat.size), [ByteSize(3), ByteSize(6)]);
    drop(held);

    block(root.sync_fully(None)).expect("the root can be read");
    let requested = root.hooks().requested_modes.len();
    for name in ["new", "old"] {
        let (known, on_disk) = ask_known(&test, name);
        let [view, disk] = stats(&known, &on_disk);
        assert_eq!(view, disk, "{name}");
    }
    ask_root(&test);
    assert_eq!(root.hooks().requested_modes.len(), requested, "nothing asked for a sync");
}

#[test]
fn a_new_directory_is_only_on_the_disk() {
    let test = TestRoot::new();
    let root = &test.root;
    block(root.sync_fully(None)).expect("the root can be read");
    let _held = root.hold_syncs();
    fs::create_dir(root.path().join("new")).expect("directory created");
    fs::write(root.path().join("new/a"), "").expect("file written");
    let (known, on_disk) = ask_known(&test, "new");
    assert_eq!(known.in_view, InView::NeverSeen);
    let OnDisk::Present(entry) = &on_disk else { panic!("{on_disk:?} is there") };
    assert_eq!(entry.stat.kind, FileKind::Dir);
}

#[test]
fn a_directory_with_ignored_contents_isnt_compared_with_the_disk() {
    let test = TestRoot::new();
    let root = &test.root;
    let objects = root.path().join(".git/objects");
    fs::create_dir_all(objects.join("ab")).expect("directory created");
    block(root.sync_fully(None)).expect("the root can be read");
    // <llm-prose>
    // Without holding syncs, a sync after the renames below could update the view before
    // `path-status` checks for a change.
    // </llm-prose>
    let _held = root.hold_syncs();
    fs::create_dir(objects.join("cd")).expect("directory created");
    let (known, _) = ask_known(&test, ".git/objects");
    let InView::Present(present) = &known.in_view else { panic!("{known:?} is there") };
    let Entry::Directory(directory) = &present.entry else {
        panic!("{known:?} is a directory")
    };
    let expected = IgnoreRule {
        directory: PathBytes(b".git".to_vec()),
        part: IgnoredPart::SubdirectoryContents,
        source: IgnoreSource::DefaultIgnoreVcs,
    };
    assert_eq!(directory.contents, DirectoryContents::Ignored(expected));

    let text = || {
        let status = path_status_of(&test, ".git/objects");
        let mut text = String::new();
        write_path_status(
            &mut text,
            &status,
            &display_options(
                Shell { socket: None, config_file: None, home: None },
                Styles::default(),
            ),
        )
        .expect("a String has room");
        text
    };
    let touched = text();
    assert!(!touched.contains("has changed"), "{touched}");
    let other = root.path().join("other");
    fs::create_dir(&other).expect("directory created");
    fs::rename(&objects, root.path().join("old")).expect("directory renamed");
    fs::rename(&other, &objects).expect("directory renamed");
    let replaced = text();
    assert!(replaced.contains("has changed since watchgoose looked"), "{replaced}");
}

#[test]
fn a_loss_has_its_reason_and_the_tree_is_known_to_lack_changes() {
    let test = TestRoot::new();
    write_unnoticed(&test.root);
    let before = ask_root(&test);
    let losses = before.events.losses.expect("events were lost");
    assert_eq!((losses.count, losses.last_reason), (1, LossReason::EventsDropped));
    let TreeState::Read(tree) = before.tree else { panic!("it has been read") };
    assert!(tree.lacks_changes);
    assert_eq!(ask_path(&test, "a").tree, TreeState::Read(tree));

    block(test.root.sync_fully(None)).expect("the root can be read");
    let after = ask_root(&test);
    let TreeState::Read(tree) = after.tree else { panic!("it has been read") };
    assert!(!tree.lacks_changes);
    assert_eq!(after.events.losses.map(|losses| losses.count), Some(1));
}

#[test]
fn a_root_with_a_symlink_in_its_place_still_has_a_status() {
    let test = TestRoot::new();
    let _replaced = ReplacedAbove::new(&test.root);
    ask_root(&test);
}

#[test]
fn a_root_that_is_gone_is_failing_and_still_has_a_status() {
    let test = TestRoot::new();
    let _away = MovedAway::new(&test.root);
    let TreeState::Failing(failing) = ask_root(&test).tree else {
        panic!("the root is gone")
    };
    assert_eq!(failing.error.code, Some(2));
}
