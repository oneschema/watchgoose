// SPDX-License-Identifier: MPL-2.0

use super::StartError;
use crate::{
    registry::testing::{TestRoot, block, small_runtime, wait_until},
    root::Root,
    trigger::{TriggerDefinition, definition::TriggerSpec},
    value::{Value, object},
};
use rustix::{
    fs::{CWD, Mode, mkfifoat},
    io::Errno,
};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use tokio::{task::spawn_blocking, time::timeout};

const PATIENCE: Duration = Duration::from_secs(30);

fn redirecting(root: &Root, script: &str, stdout: &str, stderr: &str) -> TriggerSpec {
    let command = ["sh", "-c", script].map(Value::text).to_vec();
    let definition = object([
        ("name", Value::text("t")),
        ("command", Value::Array(command)),
        ("stdout", Value::text(stdout)),
        ("stderr", Value::text(stderr)),
    ]);
    let definition = TriggerDefinition::new(Value::Object(definition));
    TriggerSpec::parse(definition, root).expect("the trigger is valid")
}

#[test]
fn a_used_up_quota_only_matters_for_the_input() {
    let quota = || io::Error::from(Errno::DQUOT);
    assert!(StartError::Input(quota()).is_retryable());
    let redirect = StartError::Redirect { path: PathBuf::from("out"), error: quota() };
    assert!(!redirect.is_retryable());
}

#[test]
fn an_abandoned_preparation_leaves_the_output_file_alone() {
    #[derive(Clone, Copy, Debug)]
    enum Next {
        NoFile,
        NewContents,
        NewTrigger,
    }
    for next in [Next::NoFile, Next::NewContents, Next::NewTrigger] {
        let test = TestRoot::new();
        let root = &test.root;
        fs::write(root.path().join("file"), "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        let dir = tempfile::tempdir().expect("directory created");
        let output = dir.path().join("output");
        let stdout = format!(">{}", output.display());
        let references = Arc::strong_count(root);
        let (arrived, has_arrived) = mpsc::channel();
        let (go_on, may_go_on) = mpsc::channel::<()>();
        root.hooks().before_redirect = Some(Box::new(move || {
            arrived.send(()).expect("the test waits for this");
            may_go_on.recv().expect("the test sends this");
        }));
        let set = |script| {
            let spec = redirecting(root, script, &stdout, ">/dev/null");
            block(test.registry.set_trigger(root, spec)).expect("the root is watched");
        };
        set("echo old");
        has_arrived.recv_timeout(PATIENCE).expect("the trigger starts");
        let name = redirecting(root, "", ">x", ">x").name().clone();
        let remove = || {
            assert_eq!(block(test.registry.remove_trigger(root, &name)), Ok(true));
        };
        let read = || fs::read_to_string(&output).ok();
        let expected = match next {
            Next::NoFile => {
                remove();
                None
            }
            Next::NewContents => {
                remove();
                fs::write(&output, "new\n").expect("file written");
                Some("new\n")
            }
            Next::NewTrigger => {
                set("echo new");
                wait_until("the new command writes", || {
                    read().as_deref() == Some("new\n")
                });
                remove();
                Some("new\n")
            }
        };
        go_on.send(()).expect("the job waits for this");
        wait_until("the job ends", || Arc::strong_count(root) <= references);
        assert_eq!(read().as_deref(), expected, "{next:?}");
    }
}

#[test]
fn a_pipe_without_a_reader_keeps_no_thread() {
    let runtime = small_runtime();
    let test = TestRoot::on_runtime("{}", runtime.handle().clone());
    let root = &test.root;
    fs::write(root.path().join("file"), "").expect("file written");
    let dir = tempfile::tempdir().expect("directory created");
    let pipe = dir.path().join("pipe");
    mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).expect("pipe created");
    let (arrived, has_arrived) = mpsc::channel();
    root.hooks().before_redirect = Some(Box::new(move || {
        arrived.send(()).expect("the test waits for this");
    }));
    let spec = redirecting(root, "true", &format!(">{}", pipe.display()), ">/dev/null");
    runtime.block_on(async {
        test.registry.set_trigger(root, spec).await.expect("the root is watched");
        has_arrived.recv_timeout(PATIENCE).expect("the trigger opens the pipe");
        let job = timeout(PATIENCE, spawn_blocking(|| {})).await;
        job.expect("the only thread is free").expect("the job ends normally");
    });
}

#[test]
fn a_command_that_waited_for_a_reader_gets_the_files_from_that_time_too() {
    let test = TestRoot::new();
    let root = &test.root;
    let write = |name: &str| {
        fs::write(root.path().join(name), "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
    };
    write("a");
    let dir = tempfile::tempdir().expect("directory created");
    let pipe = dir.path().join("pipe");
    mkfifoat(CWD, &pipe, Mode::RUSR | Mode::WUSR).expect("pipe created");
    let (arrived, has_arrived) = mpsc::channel();
    // <llm-prose>
    // The nested hook fires on the retry, proving the first open found no reader.
    // </llm-prose>
    let hooks_of = root.clone();
    root.hooks().before_redirect = Some(Box::new(move || {
        hooks_of.hooks().before_redirect = Some(Box::new(move || {
            arrived.send(()).expect("the test waits for this");
        }));
    }));
    let command = ["sh", "-c", "echo \"$@\"", "sh"].map(Value::text).to_vec();
    let definition = object([
        ("name", Value::text("t")),
        ("command", Value::Array(command)),
        ("append_files", Value::Bool(true)),
        ("stdout", Value::text(format!(">{}", pipe.display()))),
    ]);
    let definition = TriggerDefinition::new(Value::Object(definition));
    let spec = TriggerSpec::parse(definition, root).expect("the trigger is valid");
    block(test.registry.set_trigger(root, spec)).expect("the root is watched");
    has_arrived.recv_timeout(PATIENCE).expect("the trigger waits for a reader");
    write("b");
    let output = fs::read_to_string(pipe).expect("the command writes to the pipe");
    let files: BTreeSet<&str> = output.split_whitespace().collect();
    assert_eq!(files, BTreeSet::from(["a", "b"]));
}

#[test]
fn a_file_that_is_renamed_before_the_command_starts_keeps_its_contents() {
    let test = TestRoot::new();
    let root = &test.root;
    fs::write(root.path().join("file"), "").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let dir = tempfile::tempdir().expect("directory created");
    let at = |name: &str| dir.path().join(name);
    fs::write(at("out"), "old\n").expect("file written");
    mkfifoat(CWD, at("pipe"), Mode::RUSR | Mode::WUSR).expect("pipe created");
    let (arrived, has_arrived) = mpsc::channel();
    let hooks_of = root.clone();
    root.hooks().before_redirect = Some(Box::new(move || {
        hooks_of.hooks().before_redirect = Some(Box::new(move || {
            arrived.send(()).expect("the test waits for this");
        }));
    }));
    let redirect = |name| format!(">{}", at(name).display());
    let spec = redirecting(root, "echo new", &redirect("out"), &redirect("pipe"));
    let name = spec.name().clone();
    block(test.registry.set_trigger(root, spec)).expect("the root is watched");
    has_arrived.recv_timeout(PATIENCE).expect("the trigger gets to its stderr");
    fs::rename(at("out"), at("out.1")).expect("file renamed");
    let _reader = File::open(at("pipe")).expect("the trigger opens the pipe too");
    let read = |name| fs::read_to_string(at(name)).unwrap_or_default();
    wait_until("the command writes", || read("out") + &read("out.1") != "old\n");
    assert_eq!((read("out").as_str(), read("out.1").as_str()), ("new\n", "old\n"));
    assert_eq!(block(test.registry.remove_trigger(root, &name)), Ok(true));
}

#[test]
fn output_can_be_redirected_to_every_kind_of_file() {
    let test = TestRoot::new();
    let root = &test.root;
    for (contents, stdout, stderr, expected) in [
        (Some("a long old line\n"), ">out", ">/dev/null", "1\n"),
        (None, ">out", ">/dev/null", "1\n"),
        (Some("old\n"), ">>out", ">>out", "old\n1\n2\n"),
        (None, ">>out", ">>out", "1\n2\n"),
        (Some("old\n"), ">out", ">>out", "1\n2\n"),
        (Some("old\n"), ">out", ">out", "2\n"),
        (None, ">out", ">out", "2\n"),
        (None, ">link", ">>out", "1\n2\n"),
        (Some("old\n"), ">/dev/null", ">/dev/null", "old\n"),
    ] {
        let dir = tempfile::tempdir().expect("directory created");
        let out = dir.path().join("out");
        symlink("out", dir.path().join("link")).expect("symlink created");
        if let Some(contents) = contents {
            fs::write(&out, contents).expect("file written");
        }
        let in_dir = |redirect: &str| match redirect.rsplit_once('>') {
            Some((_, path)) if path.starts_with('/') => redirect.to_owned(),
            Some((prefix, path)) => {
                format!("{prefix}>{}/{path}", dir.path().display())
            }
            None => panic!("this is a redirect"),
        };
        let ended = dir.path().join("ended");
        let script = format!("echo 1; echo 2 >&2; : > '{}'", ended.display());
        let spec = redirecting(root, &script, &in_dir(stdout), &in_dir(stderr));
        let name = spec.name().clone();
        fs::write(root.path().join("file"), "").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        block(test.registry.set_trigger(root, spec)).expect("the root is watched");
        wait_until(&format!("the command with {stdout} {stderr} ends"), || {
            ended.exists()
        });
        let contents = fs::read_to_string(&out).expect("the output can be read");
        assert_eq!(contents, expected, "{stdout} {stderr}");
        assert_eq!(block(test.registry.remove_trigger(root, &name)), Ok(true));
    }
}
