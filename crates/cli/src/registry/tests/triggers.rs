// SPDX-License-Identifier: MPL-2.0

use super::{
    imp::{SavedWatch, load, write_state},
    read_state, registry, state, state_entry,
};
use crate::{
    names::TriggerName,
    registry::{
        Disposition, IfNotWatched, Registry,
        actor::{IdleAnswer, Subscribers},
        testing::{block, trigger, trigger_spec, watched_paths},
    },
    root::Root,
    trigger::Origin,
    value::Value,
};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Barrier},
    thread,
    time::{Duration, Instant},
};

#[test]
fn two_clients_can_define_the_same_trigger() {
    let watch = SavedWatch::new();
    let registry = registry(&watch.state_file);
    let root = block(registry.resolve(&watch.root, IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let name = TriggerName::new("t").expect("the name is short");
    for _ in 0..200 {
        let begin = Barrier::new(2);
        let define = || {
            let spec = trigger_spec(&root, "t", "true");
            begin.wait();
            block(registry.set_trigger(&root, spec)).expect("it can start")
        };
        let dispositions = thread::scope(|scope| {
            let clients = [scope.spawn(define), scope.spawn(define)];
            clients.map(|client| client.join().expect("no panic"))
        });
        assert!(dispositions.contains(&Disposition::Created), "{dispositions:?}");
        assert!(dispositions.contains(&Disposition::AlreadyDefined), "{dispositions:?}");
        assert_eq!(block(registry.remove_trigger(&root, &name)), Ok(true));
    }
    block(registry.shut_down());
}

#[test]
fn triggers_that_have_stopped_are_forgotten() {
    let dir = tempfile::tempdir().expect("directory created");
    let registry = registry(&dir.path().join("state"));
    for name in ["a", "b", "c"] {
        let path = dir.path().join(name);
        fs::create_dir(&path).expect("directory created");
        let root = block(registry.resolve(&path, IfNotWatched::Watch));
        let root = root.expect("the root can be watched");
        let spec = trigger_spec(&root, "t", "true");
        block(registry.set_trigger(&root, spec)).expect("the trigger starts");
        assert_eq!(block(registry.end_watch(&root, "the test ends it")), Ok(true));
        while block(registry.inspect(|actor| actor.running_jobs())) > 0 {
            thread::yield_now();
        }
    }
}

#[test]
fn a_watch_and_its_saved_triggers_end_together() {
    type End = fn(&Registry, &Root);
    let ends: [End; 3] = [
        |registry, root| {
            assert_eq!(block(registry.end_watch(root, "the test ends it")), Ok(true));
        },
        |registry, root| {
            let ended = block(registry.end_all("the test ends it"));
            assert_eq!(ended, Ok(vec![root.path().to_owned()]));
        },
        |registry, root| {
            let forgotten = block(registry.forget_watch(root.path(), "the test ends it"));
            assert_eq!(forgotten, Ok(Some(root.path().to_owned())));
        },
    ];
    for end in ends {
        let saved = SavedWatch::new();
        let broken = Value::object([("name", Value::text("t"))]);
        let entry = state(vec![state_entry(&saved.root, vec![broken])]);
        write_state(&saved.state_file, &entry);
        let registry = load(&saved.state_file);
        assert!(read_state(&saved.state_file).is_same_as(&entry));
        let root = block(registry.resolve(&saved.root, IfNotWatched::Fail));
        let root = root.expect("the root is watched");
        end(&registry, &root);
        assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
        let state_after = read_state(&saved.state_file);
        assert!(state_after.is_same_as(&state(Vec::new())), "{state_after:?}");
        block(registry.shut_down());
    }
}

// <llm-prose>
// If the broken saved `t` stayed in the state file alongside the new trigger, the next
// daemon would keep the broken `t` and drop the new, working one. Unparsed triggers are
// written first, and loading keeps only the first trigger with a given name.
// </llm-prose>
#[test]
fn a_new_trigger_takes_the_place_of_a_saved_one() {
    let saved = SavedWatch::new();
    let broken = Value::object([("name", Value::text("t"))]);
    write_state(&saved.state_file, &state(vec![state_entry(&saved.root, vec![broken])]));
    let registry = load(&saved.state_file);
    let root = block(registry.resolve(&saved.root, IfNotWatched::Fail));
    let root = root.expect("the root is watched");
    let spec = trigger_spec(&root, "t", "true");
    let disposition = block(registry.set_trigger(&root, spec));
    assert_eq!(disposition, Ok(Disposition::Created));
    assert!(saved.is_saved(), "{:?}", read_state(&saved.state_file));
    block(registry.shut_down());
}

#[test]
fn a_trigger_knows_whether_it_had_a_predecessor() {
    let saved = SavedWatch::new();
    let broken = Value::object([("name", Value::text("broken"))]);
    let entry = state_entry(&saved.root, vec![trigger("t", "true"), broken]);
    write_state(&saved.state_file, &state(vec![entry]));
    let registry = load(&saved.state_file);
    let root = block(registry.resolve(&saved.root, IfNotWatched::Fail));
    let root = root.expect("the root is watched");
    for (name, command, disposition, origin) in [
        ("t", "true", Disposition::AlreadyDefined, Origin::StateFile),
        ("t", "false", Disposition::Replaced, Origin::Replacement),
        ("broken", "true", Disposition::Created, Origin::Replacement),
        ("new", "true", Disposition::Created, Origin::New),
    ] {
        let spec = trigger_spec(&root, name, command);
        assert_eq!(block(registry.set_trigger(&root, spec)), Ok(disposition));
        let listed = block(registry.list()).expect("the registry is running");
        let started =
            listed[0].triggers.iter().find(|t| t.spec.name().to_string() == name);
        assert_eq!(started.map(|t| t.origin), Some(origin), "{name} {command}");
    }
    block(registry.shut_down());
}

#[test]
fn triggers_that_cant_be_loaded_arent_lost_silently() {
    let dir = tempfile::tempdir().expect("directory created");
    let root = dir.path().join("root");
    fs::create_dir(&root).expect("directory created");
    let state_file = dir.path().join("state");
    let entry = Value::object([
        ("path", Value::path(&root)),
        ("triggers", Value::text("not a list")),
    ]);
    let contents = state(vec![entry]);
    write_state(&state_file, &contents);
    let registry = load(&state_file);
    assert_eq!(watched_paths(&registry).len(), 1, "the root is still watched");
    assert_eq!(read_state(&dir.path().join("state.bad")), contents);
    block(registry.shut_down());
}

#[test]
fn a_trigger_that_couldnt_be_restored_is_kept_until_it_is_deleted() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let state_file = dir.join("state");
    let root = dir.join("root");
    fs::create_dir(&root).expect("directory created");
    // <llm-prose>
    // With no command, these triggers can't be restored and stay in `unparsed_triggers`.
    // </llm-prose>
    let state_with = |names: &[&str]| {
        let triggers =
            names.iter().map(|name| Value::object([("name", Value::text(*name))]));
        state(vec![state_entry(&root, triggers.collect())])
    };
    write_state(&state_file, &state_with(&["a", "b"]));
    let saved = || read_state(&state_file);
    let registry = load(&state_file);
    assert!(saved().is_same_as(&state_with(&["a", "b"])), "{:?}", saved());

    let watched = block(registry.resolve(&root, IfNotWatched::Fail));
    let watched = watched.expect("the root is watched");
    let name = TriggerName::new("a").expect("the name is short");
    assert_eq!(block(registry.remove_trigger(&watched, &name)), Ok(true));
    assert!(saved().is_same_as(&state_with(&["b"])), "{:?}", saved());

    let command = watched;
    let watched = Arc::clone(&command);
    drop(command);
    let last_left = Instant::now();
    let subscribers = Subscribers { count: 0, last_left };
    let far_future = last_left + Duration::from_secs(1 << 30);
    let idle = registry.end_if_idle(&watched, subscribers, far_future, "it is idle");
    assert_ne!(block(idle), IdleAnswer::Ended, "that would lose the trigger");

    block(registry.end_watch(&watched, "the test ends it"))
        .expect("the registry is running");
    let nothing = state(Vec::new());
    assert!(saved().is_same_as(&nothing), "{:?}", saved());
}
