// SPDX-License-Identifier: MPL-2.0

use super::{
    imp::{SavedWatch, load, read_state_file, write_state},
    read_state, state, state_entry,
};
use crate::{
    registry::{
        IfNotWatched, Registry, RootInUse,
        actor::Message,
        testing::{block, registry_with_config, runtime, trigger, watched_paths},
    },
    trigger::TriggerDefinition,
    user_config::UserConfig,
    value::Value,
};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use std::{
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    slice, thread,
};
use tempfile::TempDir;
use tokio::sync::oneshot;

#[test]
fn a_root_that_cant_be_watched_yet_stays_in_the_state_file() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let state_file = dir.join("state");
    let good = dir.join("good");
    let bad = dir.join("bad");
    for root in [&good, &bad] {
        fs::create_dir(root).expect("directory created");
    }
    let bad_entry = state_entry(&bad, vec![trigger("a", "true")]);
    let unknown = Value::object([("name", Value::text("from the future"))]);
    let good_entry = state_entry(&good, vec![unknown, trigger("b", "true")]);
    let gone = state_entry(&dir.join("gone"), Vec::new());
    let expected = state(vec![bad_entry.clone(), good_entry.clone()]);
    write_state(&state_file, &state(vec![bad_entry, gone, good_entry]));
    let config_file = bad.join(".watchmanconfig");
    fs::write(&config_file, "not json").expect("file written");

    let first = load(&state_file);
    assert_eq!(watched_paths(&first), slice::from_ref(&good));
    let saved = read_state(&state_file);
    assert!(saved.is_same_as(&expected), "{saved:?}");
    block(first.shut_down());

    fs::remove_file(config_file).expect("file removed");
    let second = load(&state_file);
    assert_eq!(watched_paths(&second), [bad.clone(), good]);
    let root =
        block(second.resolve(&bad, IfNotWatched::Fail)).expect("the root is watched");
    assert!(
        block(second.trigger_definitions(&root)).expect("the registry is running")[0]
            .is_same_as(&TriggerDefinition::new(trigger("a", "true")))
    );
    block(second.shut_down());
}

#[test]
fn a_root_that_is_watched_after_its_restore_failed_has_its_triggers() {
    let saved = SavedWatch::new();
    let config_file = saved.root.join(".watchmanconfig");
    fs::write(&config_file, "not json").expect("file written");
    let registry = load(&saved.state_file);
    assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
    fs::remove_file(config_file).expect("file removed");
    let root = block(registry.resolve(&saved.root, IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let definitions =
        block(registry.trigger_definitions(&root)).expect("the registry is running");
    let [definition] = definitions.as_slice() else { panic!("{definitions:?}") };
    assert!(definition.is_same_as(&TriggerDefinition::new(trigger("t", "true"))));
    assert!(saved.is_saved());
    block(registry.shut_down());
}

#[test]
fn a_saved_trigger_with_an_unknown_field_is_restored() {
    let saved = SavedWatch::new();
    let mut definition = trigger("t", "true").as_object().expect("it is one").clone();
    definition.insert("glob".to_owned(), Value::text("*.c"));
    let contents = state(vec![state_entry(&saved.root, vec![Value::Object(definition)])]);
    write_state(&saved.state_file, &contents);
    let registry = load(&saved.state_file);
    let listed = block(registry.list()).expect("the registry is running");
    assert_eq!(listed[0].triggers.len(), 1);
    assert!(read_state(&saved.state_file).is_same_as(&contents));
    block(registry.shut_down());
}

#[test]
fn a_saved_watch_that_cant_be_restored_can_be_deleted() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let state_file = dir.join("state");
    let paths = ["a", "b", "c"].map(|name| dir.join(name));
    for path in &paths {
        fs::create_dir(path).expect("directory created");
        fs::write(path.join(".watchmanconfig"), "not json").expect("file written");
    }
    let state_with = |paths: &[PathBuf]| {
        state(paths.iter().map(|path| state_entry(path, Vec::new())).collect())
    };
    let saved = || read_state(&state_file);
    write_state(&state_file, &state_with(&paths));
    let registry = load(&state_file);
    assert!(saved().is_same_as(&state_with(&paths)), "{:?}", saved());

    let [a, b, c] = paths;
    let link = dir.join("link");
    symlink(&a, &link).expect("symlink created");
    assert_eq!(block(registry.forget_watch(&link, "deleted")), Ok(Some(a.clone())));
    assert_eq!(block(registry.forget_watch(&a, "deleted")), Ok(None));
    assert!(saved().is_same_as(&state_with(&[b.clone(), c.clone()])), "{:?}", saved());
    assert_eq!(block(registry.end_all("the test ends them")), Ok(vec![b, c]));
    assert!(saved().is_same_as(&state_with(&[])), "{:?}", saved());
}

#[test]
fn saved_paths_that_can_never_be_watched_are_dropped() {
    let dir = tempfile::tempdir().expect("directory created");
    let state_file = dir.path().join("state");
    let file = dir.path().join("file");
    fs::write(&file, "").expect("file written");
    let gone = dir.path().join("gone");
    let below_file = file.join("below");
    let paths = [Path::new("/"), Path::new("."), &file, &gone, &below_file];
    let entries = paths.map(|path| Value::object([("path", Value::path(path))]));
    let contents = Value::object([("watched", Value::Array(entries.to_vec()))]);
    write_state(&state_file, &contents);
    let registry = load(&state_file);
    assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
    assert_eq!(block(registry.end_all("the test ends them")), Ok(Vec::new()));
}

#[test]
fn a_directory_that_is_saved_twice_becomes_one_watch() {
    let saved = SavedWatch::new();
    let entry = |triggers| state_entry(&saved.root, triggers);
    let [t, other, u] =
        [("t", "true"), ("t", "false"), ("u", "true")].map(|(n, c)| trigger(n, c));
    let entries = vec![entry(vec![t.clone()]), entry(vec![other, u.clone()])];
    write_state(&saved.state_file, &state(entries));
    let registry = load(&saved.state_file);
    assert_eq!(watched_paths(&registry), slice::from_ref(&saved.root));
    block(registry.shut_down());
    let state_after = read_state(&saved.state_file);
    let expected = state(vec![entry(vec![t, u])]);
    assert!(state_after.is_same_as(&expected), "{state_after:?}");
    let bad = saved.state_file.with_added_extension("bad");
    assert!(!bad.exists(), "the file isn't damaged");
}

#[test]
fn a_saved_path_that_leads_elsewhere_isnt_restored() {
    let saved = SavedWatch::new();
    let moved = saved.root.with_file_name("moved");
    fs::rename(&saved.root, &moved).expect("directory renamed");
    for target in [moved.as_path(), Path::new("/")] {
        symlink(target, &saved.root).expect("symlink created");
        write_state(&saved.state_file, &saved.contents);
        let registry = load(&saved.state_file);
        assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
        assert_eq!(read_state(&saved.state_file), state(Vec::new()));
        block(registry.shut_down());
        fs::remove_file(&saved.root).expect("symlink removed");
    }
}

// --- Watches that take long to restore ---

// <llm-prose>
/// Opening `stuck` blocks, like on an unresponsive network file system, until a test
/// writes to its FIFO (see `wait_while_stuck`).
// </llm-prose>
struct StuckRestore {
    registry: Registry,
    good: PathBuf,
    stuck: PathBuf,
    state_file: PathBuf,
    dir: PathBuf,
    _temp: TempDir,
}

impl StuckRestore {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("directory created");
        let dir = temp.path().canonicalize().expect("directory exists");
        let [good, stuck] = ["good", "stuck"].map(|name| dir.join(name));
        for path in [&good, &stuck] {
            fs::create_dir(path).expect("directory created");
        }
        let mode = Mode::RUSR | Mode::WUSR;
        mknodat(CWD, stuck.join(".watchgoose-test-stuck"), FileType::Fifo, mode, 0)
            .expect("FIFO created");
        let state_file = dir.join("state");
        let registry = registry_with_config(UserConfig::default());
        let this = Self { registry, good, stuck, state_file, dir, _temp: temp };
        write_state(&this.state_file, &this.saved(None));
        block(this.registry.load(read_state_file(&this.state_file)));
        this
    }

    fn saved(&self, other: Option<&Path>) -> Value {
        let trigger = vec![trigger("t", "true")];
        let good = state_entry(&self.good, trigger);
        let other = other.map(|path| state_entry(path, Vec::new()));
        let stuck = state_entry(&self.stuck, Vec::new());
        state([Some(good), other, Some(stuck)].into_iter().flatten().collect())
    }

    fn assert_saved(&self, other: Option<&Path>) {
        let saved = read_state(&self.state_file);
        assert!(saved.is_same_as(&self.saved(other)), "{saved:?}");
    }

    // <llm-prose>
    /// Enqueues `Message::Find` before returning, so later actions in the test are
    /// ordered after this request.
    // </llm-prose>
    fn ask_for_stuck_root(&self) -> oneshot::Receiver<Option<RootInUse>> {
        let (reply, answer) = oneshot::channel();
        let find = Message::Find { path: self.stuck.clone(), reply };
        self.registry.messages.send(find).expect("the registry is running");
        answer
    }

    // <llm-prose>
    /// Writing to the FIFO blocks until the restore of `stuck` reads it.
    // </llm-prose>
    fn release(&self) {
        fs::write(self.stuck.join(".watchgoose-test-stuck"), "").expect("FIFO written");
    }
}

#[test]
fn a_stuck_restore_only_holds_up_its_own_root() {
    let test = StuckRestore::new();
    let StuckRestore { registry, good, stuck, dir, .. } = &test;
    let find = |path| block(registry.resolve(path, IfNotWatched::Fail));
    let root = find(good).expect("the root is watched");
    assert_eq!(
        block(registry.trigger_definitions(&root))
            .expect("the registry is running")
            .len(),
        1
    );
    assert_eq!(watched_paths(registry), [good.clone(), stuck.clone()]);
    test.assert_saved(None);

    let other = dir.join("other");
    fs::create_dir(&other).expect("directory created");
    block(registry.resolve(&other, IfNotWatched::Watch))
        .expect("the root can be watched");
    test.assert_saved(Some(&other));

    let waiting = test.ask_for_stuck_root();
    test.release();
    let root = block(waiting).expect("the registry is running");
    assert_eq!(root.map(|root| root.path().to_owned()).as_ref(), Some(stuck));
    assert_eq!(watched_paths(registry), [good.clone(), other.clone(), stuck.clone()]);
    block(registry.shut_down());
    test.assert_saved(Some(&other));
}

#[test]
fn a_restored_watch_doesnt_contain_what_it_ignores() {
    let test = StuckRestore::new();
    let StuckRestore { registry, stuck, .. } = &test;
    let config = r#"{"ignore_dirs": ["skip"]}"#;
    fs::write(stuck.join(".watchmanconfig"), config).expect("file written");
    fs::create_dir(stuck.join("skip")).expect("directory created");
    let project = runtime().spawn({
        let registry = registry.clone();
        let skip = stuck.join("skip");
        async move { registry.resolve_project(&skip, IfNotWatched::Watch).await }
    });
    test.release();
    let project = block(project).expect("the task ran").expect("the directory exists");
    assert_eq!(project.root.path(), stuck.join("skip"));
    block(registry.shut_down());
}

#[test]
fn the_registry_shuts_down_during_a_restore() {
    let test = StuckRestore::new();
    block(test.registry.shut_down());
    test.assert_saved(None);
}

#[test]
fn a_watch_can_be_deleted_while_it_is_restored() {
    let test = StuckRestore::new();
    let StuckRestore { registry, good, stuck, .. } = &test;
    let waiting = test.ask_for_stuck_root();
    let ended = block(registry.end_all("the test ends them"));
    assert_eq!(ended, Ok(vec![good.clone(), stuck.clone()]));
    let found = block(waiting).expect("the registry is running");
    assert!(found.is_none(), "{found:?}");
    test.release();
    while block(registry.inspect(|actor| actor.is_restoring())) {
        thread::yield_now();
    }
    assert_eq!(watched_paths(registry), Vec::<PathBuf>::new());
    block(registry.shut_down());
    assert_eq!(read_state(&test.state_file), state(Vec::new()));
}
