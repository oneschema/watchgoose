// SPDX-License-Identifier: MPL-2.0

use super::root_status;
use crate::{
    bser,
    caller::Caller,
    commands::Handler,
    events::EventSender,
    peer::{Client, ClientId, Peer},
    registry::testing::{MovedAway, ReplacedAbove, TestRoot, block, write_unnoticed},
    session::{Mode, Session},
    value::Value,
};
use serde::de::DeserializeOwned;
use std::{fs, path::Path};
use watchy_types::root_status::{
    LossReason, RootState, RootStatus, TreeState, WatchedRoot,
};

fn ask<T: DeserializeOwned>(test: &TestRoot, run: Handler, path: &Path) -> T {
    let host = test.host(Mode::CommandLine);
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
    drop(held);

    block(root.sync_fully(None)).expect("the root can be read");
    let requested = root.hooks().requested_modes.len();
    ask_root(&test);
    assert_eq!(root.hooks().requested_modes.len(), requested, "nothing asked for a sync");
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
