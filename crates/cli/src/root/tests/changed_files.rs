// SPDX-License-Identifier: MPL-2.0

use super::imp::{FAILED_SYNC, HASH_OF_AND_AFTER, LinkedFile, files_since, has_error};
use crate::{
    caller::Caller,
    clock::ClockSpec,
    error::CommandError,
    query::Query,
    registry::testing::{TestRoot, block, parse_query, small_runtime},
    root::{
        Root, SyncError,
        actor::{RootActor, tests::finish_jobs},
        evaluation::Scope,
        time_limit::TimeLimit,
    },
    utf8::AcceptedStrings,
    value::Value,
};
use std::{
    fs, io::Write, mem, os::unix::fs::symlink, path::PathBuf, sync::Arc, time::Duration,
};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use watchy::SyncMode;

fn hash_of_file() -> Arc<Query> {
    parse_query(&[
        ("expression", Value::Array(["name", "file"].map(Value::text).to_vec())),
        ("fields", Value::Array(vec![Value::text("content.sha1hex")])),
    ])
}

#[test]
fn a_query_that_reads_an_unexpected_file_syncs_again() {
    let test = TestRoot::new();
    let root = &test.root;
    let linked = LinkedFile::new(root);
    let link = linked.link.clone();
    root.hooks().requested_modes.clear();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(&link, "no longer empty").expect("file written");
    }));
    let output = block(root.query(&hash_of_file(), &Caller::internal()));
    let output = output.expect("the query is valid");
    let modes = mem::take(&mut root.hooks().requested_modes);
    assert_eq!(modes, [SyncMode::Normal, SyncMode::Events]);
    let hash = Value::text("6796fb70eea84c7e5c598fd6ec625d1f5db58afe");
    assert_eq!(Value::from(output.files), Value::Array(vec![hash]));
}

#[test]
fn a_query_that_doesnt_want_to_wait_has_an_error_for_a_changed_file() {
    let test = TestRoot::new();
    let root = &test.root;
    let file = root.path().join("file");
    let link = root.path().join("link");
    fs::write(&file, "old").expect("file written");
    symlink("old", &link).expect("symlink created");
    block(root.sync_fully(None)).expect("the root can be read");
    let held = root.hold_syncs();
    fs::write(root.path().join("new"), "").expect("file written");
    held.wait_for_sync();
    fs::write(&file, "new contents").expect("file written");
    fs::remove_file(&link).expect("symlink removed");
    symlink("new target", &link).expect("symlink created");
    for (name, field) in [("file", "content.sha1hex"), ("link", "symlink_target")] {
        let query = parse_query(&[
            ("sync_timeout", Value::Int(0)),
            ("expression", Value::Array(["name", name].map(Value::text).to_vec())),
            ("fields", Value::Array(vec![Value::text(field)])),
        ]);
        let caller = Caller::internal();
        let output = root.query(&query, &caller);
        let output = block(async { timeout(Duration::from_secs(30), output).await });
        let output = output.expect("the query doesn't wait for the sync");
        let files = Value::from(output.expect("the query is valid").files);
        let [contents] = files.as_array().expect("this is a list") else {
            panic!("there is one file: {files:?}");
        };
        assert!(has_error(contents), "{field}: {contents:?}");
    }
    drop(held);
}

#[test]
fn a_contradiction_that_the_last_search_finds_is_reported() {
    let test = TestRoot::new();
    let root = &test.root;
    let linked = LinkedFile::new(root);
    change_after_each_search(root, linked.link.clone());
    let output = block(root.query(&hash_of_file(), &Caller::internal()));
    root.hooks().after_search = None;
    let files = Value::from(output.expect("the query is valid").files);
    let [hash] = files.as_array().expect("this is a list") else {
        panic!("there is one file: {files:?}");
    };
    assert!(has_error(hash), "{hash:?}");
    linked.assert_reported(root);
}

#[test]
fn a_query_runs_again_if_an_access_time_is_of_another_file() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "").expect("file written");
    fs::write(root.path().join("other"), "").expect("file written");
    let query = parse_query(&[
        ("expression", Value::Array(["name", "file"].map(Value::text).to_vec())),
        ("fields", Value::Array(vec![Value::text("atime")])),
    ]);
    root.hooks().requested_modes.clear();
    let replaced = path.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::rename(replaced.with_file_name("other"), &replaced).expect("renamed");
    }));
    let output = block(root.query(&query, &Caller::internal()));
    let files = Value::from(output.expect("the query is valid").files);
    let [accessed] = files.as_array().expect("this is a list") else {
        panic!("there is one file: {files:?}");
    };
    assert!(matches!(accessed, Value::Int(_)), "{accessed:?}");
    assert_eq!(root.hooks().requested_modes, [SyncMode::Normal, SyncMode::Events]);
}

#[test]
fn a_contradiction_that_warming_finds_is_reported() {
    let test = TestRoot::with_config(r#"{"content_hash_warming": true}"#);
    let root = &test.root;
    let linked = LinkedFile::new(root);
    fs::write(&linked.link, "new contents").expect("file written");
    block(root.inspect(RootActor::warm_hashes));
    finish_jobs(root);
    linked.assert_reported(root);
}

fn change_after_each_search(root: &Arc<Root>, path: PathBuf) {
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        let file = fs::File::options().append(true).open(&path);
        file.expect("file opened").write_all(b"x").expect("file written");
        change_after_each_search(&searched, path);
    }));
}

#[test]
fn a_query_tries_every_retry_for_a_file_that_keeps_changing() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("log");
    fs::write(&path, "").expect("file written");
    let query = files_since(Value::Null, "content.sha1hex");
    root.hooks().requested_modes.clear();
    change_after_each_search(root, path);
    let output = block(root.query(&query, &Caller::internal()));
    let files = Value::from(output.expect("the query is valid").files);
    let [hash] = files.as_array().expect("this is a list") else {
        panic!("there is one file: {files:?}");
    };
    assert!(has_error(hash), "{hash:?}");
    let mut hooks = root.hooks();
    // <llm-prose>
    // `docs/watchman-compatibility.md` promises five retries.
    // </llm-prose>
    let (first, tries) = hooks.requested_modes.split_first().expect("it syncs");
    assert_eq!(*first, SyncMode::Normal);
    assert_eq!(tries, [SyncMode::Events; 5]);
    // <llm-prose>
    // The hook holds an `Arc<Root>`, so leaving it set creates a cycle and leaks the
    // root.
    // </llm-prose>
    hooks.after_search = None;
}

#[test]
fn a_query_that_runs_again_doesnt_get_more_time() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    for has_time in [false, true] {
        fs::write(&path, "before").expect("file written");
        block(root.sync_fully(None)).expect("the root can be read");
        let path = path.clone();
        let limit = TimeLimit::new(Duration::from_secs(60));
        root.hooks().after_search = Some(Box::new(move || {
            fs::write(path, "and after").expect("file written");
            if !has_time {
                limit.end();
            }
        }));
        let query = hash_of_file();
        let scope = Scope::Requested { cursor: None };
        let caller = Caller::internal();
        let output = root.answer_client(
            &query,
            None,
            scope,
            root.snapshot_for_test(),
            Some(limit),
            &caller,
        );
        let files = Value::from(block(output).expect("the query is valid").files);
        let [hash] = files.as_array().expect("this is a list") else {
            panic!("there is one file: {files:?}");
        };
        if has_time {
            assert_eq!(*hash, Value::text(HASH_OF_AND_AFTER));
        } else {
            assert!(has_error(hash), "{hash:?}");
        }
    }
}

#[test]
fn a_query_that_cant_sync_again_returns_what_it_has() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "before").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path, "and after").expect("file written");
        searched.hooks().next_failure = Some(FAILED_SYNC);
    }));
    let fields = ["size", "content.sha1hex"].map(Value::text).to_vec();
    let mut query = parse_query(&[("fields", Value::Array(fields))]);
    let run = |query: &Arc<Query>| {
        let output = block(root.query(query, &Caller::internal()));
        let output = output.expect("there is an answer");
        let Value::Table(files) = Value::from(output.files) else {
            panic!("the query asks for two fields");
        };
        (output.clock, files.cells)
    };
    let (clock, cells) = run(&query);
    let [Value::Int(6), hash] = &cells[..] else {
        panic!("there is one file with its earlier size: {cells:?}");
    };
    assert!(has_error(hash), "{hash:?}");
    Arc::make_mut(&mut query).since = Some(ClockSpec::Clock(clock));
    let (_, cells) = run(&query);
    assert_eq!(cells, [Value::Int(9), Value::text(HASH_OF_AND_AFTER)]);
}

#[test]
fn a_query_that_ends_the_watch_fails_even_if_it_has_an_answer() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "before").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path, "and after").expect("file written");
        let refused = SyncError::FullCrawls("it needs full crawls".to_owned());
        searched.hooks().next_failure = Some(refused);
    }));
    let output = block(root.query(&hash_of_file(), &Caller::internal()));
    let refused = "synchronization failed: it needs full crawls";
    assert_eq!(output.map(drop), Err(CommandError::query_exec(refused)));
}

#[test]
fn a_failed_second_search_isnt_replaced_by_the_first() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "before").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let gone = CancellationToken::new();
    let caller = Caller::client(gone.clone(), AcceptedStrings::Any);
    let limit = TimeLimit::new(Duration::from_secs(60));
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path, "and after").expect("file written");
        searched.hooks().after_search = Some(Box::new(move || {
            limit.end();
            gone.cancel();
        }));
    }));
    let query = files_since(Value::Null, "content.sha1hex");
    let scope = Scope::Requested { cursor: None };
    let output = root.answer_client(
        &query,
        None,
        scope,
        root.snapshot_for_test(),
        Some(limit),
        &caller,
    );
    let left = Err(CommandError::query_exec("the client has left"));
    assert_eq!(block(output).map(drop), left);
    assert!(limit.ended.is_cancelled(), "the query searches again");
}

#[test]
fn a_query_that_runs_again_needs_only_one_thread_of_the_pool() {
    let runtime = small_runtime();
    let test = TestRoot::on_runtime("{}", runtime.handle().clone());
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "before").expect("file written");
    root.hooks().after_search =
        Some(Box::new(move || fs::write(path, "and after").expect("file written")));
    let query = hash_of_file();
    let output = runtime.block_on(root.query(&query, &Caller::internal()));
    let files = Value::from(output.expect("the query is valid").files);
    assert_eq!(files, Value::Array(vec![Value::text(HASH_OF_AND_AFTER)]));
    drop(test);
}
