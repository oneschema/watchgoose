// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    lock::DaemonLock,
    registry::testing::{block_pool, small_runtime, trigger_spec},
    value::object,
};
use std::slice;
use tokio::sync::oneshot::error::TryRecvError;

fn has_save_warning(registry: &Registry) -> bool {
    let mut answer = Object::new();
    registry.add_save_warning(&mut answer);
    answer.contains_key("warning")
}

#[test]
fn a_watch_and_its_end_are_saved_before_the_client_hears_of_them() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let state_file = dir.join("state");
    let registry = registry(&state_file);
    for index in 0..20 {
        let path = dir.join(index.to_string());
        fs::create_dir(&path).expect("directory created");
        let root = block(registry.resolve(&path, IfNotWatched::Watch));
        let root = root.expect("the root can be watched");
        let watched = state(vec![state_entry(&path, Vec::new())]);
        assert!(read_state(&state_file).is_same_as(&watched));
        assert_eq!(block(registry.end_watch(&root, "the test ends it")), Ok(true));
        assert!(read_state(&state_file).is_same_as(&state(Vec::new())));
    }
    block(registry.shut_down());
}

#[test]
fn many_watches_that_change_at_once_are_saved_once() {
    let dir = tempfile::tempdir().expect("directory created");
    let dir = dir.path().canonicalize().expect("directory exists");
    let state_file = dir.join("state");
    let paths: Vec<PathBuf> = (0..5).map(|name| dir.join(name.to_string())).collect();
    for path in &paths {
        fs::create_dir(path).expect("directory created");
    }
    fs::write(paths[4].join(".watchmanconfig"), "not json").expect("file written");
    let entries = paths.iter().map(|path| state_entry(path, vec![]));
    write_state(&state_file, &state(entries.collect()));
    let registry = load(&state_file);
    let take_saves = || block(registry.take_saves());
    assert_eq!(watched_paths(&registry), paths[..4]);
    assert_eq!(take_saves(), 1);
    assert_eq!(block(registry.end_all("the test ends them")), Ok(paths));
    assert_eq!(watched_paths(&registry), Vec::<PathBuf>::new());
    assert_eq!(take_saves(), 1);
    let saved = read_state(&state_file);
    assert!(saved.is_same_as(&state(Vec::new())), "{saved:?}");
    assert_eq!(block(registry.end_all("the test ends them")), Ok(Vec::new()));
    assert_eq!(take_saves(), 0);
    block(registry.shut_down());
}

#[test]
fn an_addition_by_another_client_is_saved_before_the_answer() {
    let runtime = small_runtime();
    let saved = SavedWatch::new();
    fs::remove_file(&saved.state_file).expect("file removed");
    let registry = start_registry(
        Arc::default(),
        Some(saved.state_file.clone()),
        Limits::default(),
        runtime.handle().clone(),
    );
    let actor = runtime.block_on(registry.open(&saved.root, Arc::default()));
    let actor = Box::new(actor.expect("the root can be watched"));
    let watch = actor.root().key();
    let spec = |root: &Root| Box::new(trigger_spec(root, "t", "true"));
    let specs = [spec(actor.root()), spec(actor.root())];
    let release = block_pool(&runtime);

    let send = |message| registry.messages.send(message).expect("it is running");
    let (reply, added) = oneshot::channel();
    send(Message::Add { actor, reply });
    let (reply, mut found) = oneshot::channel();
    send(Message::WaitForSave { reply });
    let mut defined = specs.map(|spec| {
        let (reply, answer) = oneshot::channel();
        send(Message::SetTrigger { watch: watch.clone(), spec, reply });
        answer
    });
    // <llm-prose>
    // By the time `paths()` answers, the registry has processed all the messages above.
    // </llm-prose>
    assert_eq!(runtime.block_on(registry.paths()), Ok(vec![saved.root.clone()]));
    assert_eq!(found.try_recv(), Err(TryRecvError::Empty));
    assert_eq!(defined[1].try_recv(), Err(TryRecvError::Empty));

    drop(release);
    runtime.block_on(async {
        added.await.expect("the root is added");
        found.await.expect("the watch is saved");
        for (answer, expected) in
            defined.into_iter().zip([Disposition::Created, Disposition::AlreadyDefined])
        {
            assert_eq!(answer.await, Ok(Ok(expected)));
        }
    });
    assert!(saved.is_saved(), "{:?}", read_state(&saved.state_file));
    runtime.block_on(registry.shut_down());
}

#[test]
fn a_failed_save_is_a_warning_until_it_has_worked() {
    let dir = tempfile::tempdir().expect("directory created");
    let state_dir = dir.path().join("later");
    let state_file = state_dir.join("state");
    let registry = registry(&state_file);
    let warning = || {
        let mut answer = object([("warning", Value::text("other"))]);
        registry.add_save_warning(&mut answer);
        answer["warning"].as_str().expect("the warning is a string").to_owned()
    };
    assert_eq!(warning(), "other");
    block(registry.inspect(|actor| actor.saver.note_change()));
    block(registry.retry_save());
    let expected = format!(
        "other\nThe watches and triggers can't be saved to {}",
        state_file.display()
    );
    assert!(warning().starts_with(&expected), "{}", warning());

    fs::create_dir(&state_dir).expect("directory created");
    block(registry.retry_save());
    assert!(state_file.exists());
    assert_eq!(warning(), "other");

    // <llm-prose>
    // This also checks that `shut_down` retries a failed save once more.
    // </llm-prose>
    fs::remove_dir_all(&state_dir).expect("directory deleted");
    block(registry.inspect(|actor| actor.saver.note_change()));
    block(registry.retry_save());
    fs::create_dir(&state_dir).expect("directory created");
    block(registry.shut_down());
    assert!(state_file.exists());
}

// <llm-prose>
// Occupying the blocking pool's only thread keeps the save from starting, simulating an
// unresponsive network file system.
// </llm-prose>
#[test]
fn a_save_that_hangs_doesnt_keep_the_registry() {
    let runtime = small_runtime();
    let saved = SavedWatch::new();
    let short = Duration::from_millis(100);
    let limits = Limits { close: short, unwatch: short, ..Limits::default() };
    let registry = start_registry(
        Arc::default(),
        Some(saved.state_file.clone()),
        limits,
        runtime.handle().clone(),
    );
    let release = block_pool(&runtime);
    runtime.block_on(async {
        registry.inspect(|actor| actor.saver.note_change()).await;
        assert_eq!(registry.save_before_exit().await.as_deref(), Some(SAVE_IS_SLOW));
        let (stop, mut requests) = StopRequest::new();
        let stopping = registry.stop_once_saved(stop).await;
        assert_eq!(stopping, Err(CommandError::failed(NOT_SAVED_YET)));
        requests.try_recv().expect_err("the daemon goes on");
        registry.shut_down().await;
    });
    assert!(saved.is_saved(), "the file is as it was");
    drop(release);
}

#[test]
fn nothing_changes_after_the_decision_to_stop() {
    let saved = SavedWatch::new();
    let registry = load(&saved.state_file);
    let root = block(registry.resolve(&saved.root, IfNotWatched::Fail));
    let root = root.expect("the root is watched");
    let other = saved.root.with_file_name("other");
    fs::create_dir(&other).expect("directory created");
    let (stop, mut requests) = StopRequest::new();
    assert_eq!(block(registry.stop_once_saved(stop)), Ok(()));

    let exiting = CommandError::from(DaemonExiting);
    let name = TriggerName::new("t").expect("it is short");
    assert_eq!(block(registry.remove_trigger(&root, &name)), Err(exiting.clone()));
    requests.try_recv().expect("the daemon is asked to stop");
    let spec = trigger_spec(&root, "u", "true");
    assert_eq!(block(registry.set_trigger(&root, spec)), Err(exiting));
    block(registry.resolve(&other, IfNotWatched::Watch)).expect_err("it is too late");
    let reason = "the test ends it";
    assert_eq!(block(registry.end_watch(&root, reason)), Err(DaemonExiting));
    assert_eq!(block(registry.forget_watch(&saved.root, reason)), Err(DaemonExiting));
    assert_eq!(block(registry.end_all(reason)), Err(DaemonExiting));
    assert_eq!(watched_paths(&registry), slice::from_ref(&saved.root));

    block(registry.shut_down());
    assert_eq!(block(registry.paths()), Err(DaemonExiting));
    assert_eq!(block(registry.trigger_definitions(&root)), Err(DaemonExiting));
    assert_eq!(block(registry.wait_for_save()), Err(DaemonExiting));
    assert!(saved.is_saved(), "{:?}", read_state(&saved.state_file));
}

#[test]
fn a_change_before_the_decision_to_stop_is_saved_first() {
    for is_caller_there in [true, false] {
        let runtime = small_runtime();
        let saved = SavedWatch::new();
        fs::remove_file(&saved.state_file).expect("file removed");
        let registry = start_registry(
            Arc::default(),
            Some(saved.state_file.clone()),
            Limits::default(),
            runtime.handle().clone(),
        );
        let actor = runtime.block_on(registry.open(&saved.root, Arc::default()));
        let actor = Box::new(actor.expect("the root can be watched"));
        let watch = actor.root().key();
        let release = block_pool(&runtime);
        let send = |message| registry.messages.send(message).expect("it is running");
        let (stop, mut requests) = StopRequest::new();
        let (reply, decision) = oneshot::channel();
        send(Message::StopOnceSaved(StopOnceSaved { stop, reply }));
        let decision = is_caller_there.then_some(decision);
        // <llm-prose>
        // Once `paths()` answers, the first save has started without the watch.
        // </llm-prose>
        runtime.block_on(registry.paths()).expect("it is running");
        let (reply, added) = oneshot::channel();
        send(Message::Add { actor, reply });
        runtime.block_on(registry.paths()).expect("it is running");
        drop(release);
        runtime.block_on(async {
            added.await.expect("the watch is added");
            if let Some(decision) = decision {
                assert_eq!(decision.await, Ok(Ok(())));
            }
        });
        let watched = state(vec![state_entry(&saved.root, Vec::new())]);
        assert!(read_state(&saved.state_file).is_same_as(&watched));
        let (reply, ended) = oneshot::channel();
        let end = "the test ends it".into();
        send(Message::EndWatch { watch, end, reply });
        let is_refused = runtime.block_on(ended).is_err();
        assert_eq!(is_refused, is_caller_there, "without a caller, the daemon goes on");
        assert_eq!(requests.try_recv().is_ok(), is_caller_there);
        runtime.block_on(registry.shut_down());
    }
}

#[test]
fn a_daemon_that_never_saves_isnt_stopped() {
    let registry = registry_with_config(UserConfig::default());
    let (stop, mut requests) = StopRequest::new();
    let error = block(registry.stop_once_saved(stop)).expect_err("nothing is saved");
    assert!(error.to_string().contains("doesn't save"), "{error}");
    requests.try_recv().expect_err("the daemon goes on");
}

#[test]
fn a_damaged_state_file_is_kept() {
    let state_dir = || tempfile::tempdir().expect("directory created");
    let dir = state_dir();
    write_state(&dir.path().join("state"), &state(Vec::new()));
    let whole = fs::read(dir.path().join("state")).expect("file read");
    for contents in [
        &b"{"[..],
        b"[]",
        &br#"{"watched": [7]}"#[..],
        b"",
        &[0; 100],
        &whole[..2],
        &whole[..whole.len() - 1],
        &[&whole[..], b"\0"].concat(),
    ] {
        let dir = state_dir();
        let state_file = dir.path().join("state");
        fs::write(&state_file, contents).expect("file written");
        load(&state_file);
        let kept = fs::read(dir.path().join("state.bad"));
        assert_eq!(kept.expect("there is a copy"), contents);
        assert_eq!(read_state(&state_file), state(Vec::new()));
    }
}

#[test]
fn a_damaged_state_file_that_cant_be_moved_isnt_replaced() {
    let dir = tempfile::tempdir().expect("directory created");
    let state_file = dir.path().join("state");
    let aside = dir.path().join("state.bad");
    fs::create_dir_all(aside.join("in the way")).expect("directories created");
    fs::write(&state_file, "{").expect("file written");
    let registry = load(&state_file);
    let read = |path: &Path| fs::read_to_string(path).expect("file read");
    assert_eq!(read(&state_file), "{");
    assert!(has_save_warning(&registry));

    fs::remove_dir_all(&aside).expect("directory deleted");
    block(registry.retry_save());
    assert_eq!(read(&aside), "{");
    assert_ne!(read(&state_file), "{");
    assert!(!has_save_warning(&registry));
}

// <llm-prose>
// Removing read permissions wouldn't prevent reading when tests run as the superuser.
// </llm-prose>
#[test]
fn a_state_file_that_cant_be_read_is_left_alone() {
    let saved = SavedWatch::new();
    fs::remove_file(&saved.state_file).expect("file removed");
    fs::create_dir(&saved.state_file).expect("directory created");
    let registry = load(&saved.state_file);
    let other = saved.root.with_file_name("other");
    fs::create_dir(&other).expect("directory created");
    block(registry.resolve(&other, IfNotWatched::Watch)).expect("the root is watched");
    assert!(has_save_warning(&registry));
    // <llm-prose>
    // Even once the state file becomes readable, the daemon has never read its watches,
    // so overwriting it would lose them.
    // </llm-prose>
    fs::remove_dir(&saved.state_file).expect("directory removed");
    write_state(&saved.state_file, &saved.contents);
    block(registry.retry_save());
    assert!(has_save_warning(&registry));
    block(registry.shut_down());
    assert!(saved.is_saved(), "{:?}", read_state(&saved.state_file));
}

#[test]
fn no_other_daemon_gets_the_state_file_while_a_trigger_runs() {
    let dir = tempfile::tempdir().expect("directory created");
    let state_file = dir.path().join("state");
    let registry = registry(&state_file);
    let root = dir.path().join("root");
    fs::create_dir(&root).expect("directory created");
    fs::write(root.join("file"), "").expect("file written");
    let root = block(registry.resolve(&root, IfNotWatched::Watch));
    let root = root.expect("the root can be watched");
    let pid_file = dir.path().join("pid");
    let script =
        "trap 'sleep 0.5; exit' TERM; echo $$ > \"$0\"; while :; do sleep 0.01; done";
    let command = ["sh", "-c", script].map(Value::text);
    let command = command.into_iter().chain([Value::path(&pid_file)]).collect();
    let definition = Value::object([
        ("name", Value::text("t")),
        ("command", Value::Array(command)),
        ("expression", Value::Array(["name", "file"].map(Value::text).to_vec())),
    ]);
    let spec = TriggerSpec::parse(TriggerDefinition::new(definition), &root);
    let spec = spec.expect("the trigger is valid");
    block(registry.set_trigger(&root, spec)).expect("it can start");
    let read_pid = || fs::read_to_string(&pid_file).unwrap_or_default();
    wait_until("the command runs", || read_pid().ends_with('\n'));
    let process = Path::new("/proc").join(read_pid().trim_end());
    assert!(process.exists(), "the command is still running");

    let lock = StateFile::lock_path(&state_file);
    DaemonLock::acquire(&lock).expect_err("the registry has the lock");
    thread::scope(|scope| {
        scope.spawn(|| block(registry.shut_down()));
        wait_until("the lock is released", || DaemonLock::acquire(&lock).is_ok());
        assert!(!process.exists(), "the command has ended");
    });
}
