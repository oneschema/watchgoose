// SPDX-License-Identifier: MPL-2.0

use super::testing::TestSession;
use crate::{
    caller::Caller,
    registry::{
        IfNotWatched,
        testing::{TestRoot, block, block_pool, small_runtime},
    },
    utf8::{AcceptedStrings, LeftOut, fit_for_json},
    value::{Object, Value, object},
};
use hegel::{TestCase, generators as gs};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::Path,
    slice, thread,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

// --- Debug commands ---

impl TestSession {
    async fn debug(&mut self, command: &str) -> Object {
        let mut request = vec![Value::text(command)];
        if command != "debug-status" {
            request.push(Value::path(self.root.path()));
        }
        self.session.answer(&Value::Array(request)).await.into_messages().remove(0)
    }
}

fn object_in<'a>(object: &'a Object, field: &str) -> &'a Object {
    object[field].as_object().expect("it is an object")
}

#[test]
fn debug_status_answers_while_a_root_is_stuck() {
    let mut test = TestSession::new();
    let dir = tempfile::tempdir().expect("directory created");
    let watching = test.test_root.registry.resolve(dir.path(), IfNotWatched::Watch);
    let other = block(watching).expect("the root can be watched");
    block(other.sync_fully(None)).expect("the root can be read");
    let root = test.root.clone();
    let held = root.hold_syncs();
    fs::write(root.path().join("file"), "").expect("file written");
    thread::scope(|scope| {
        let stuck = scope.spawn(|| block(root.sync_fully(None)));
        held.wait_for_sync();
        let answer = block(test.debug("debug-status"));
        let roots = answer["roots"].as_array().expect("roots is a list");
        let roots = roots.iter().map(|status| {
            let status = status.as_object().expect("it is an object");
            (status["path"].as_path().expect("it is a path"), status)
        });
        let roots: BTreeMap<Cow<'_, Path>, &Object> = roots.collect();
        assert_eq!(roots.len(), 2, "{answer:?}");
        assert_eq!(roots[other.path()]["done_initial"], Value::Bool(true));
        // <llm-prose>
        // We don't assert that `other` has no sync running, because its task can start
        // one in the background.
        // </llm-prose>
        let syncs = object_in(roots[root.path()], "watchgoose_syncs");
        assert!(syncs["running_for_ms"].as_int().is_some(), "{syncs:?}");
        drop(held);
        stuck.join().expect("no panic").expect("the root can be read");
    });
}

#[test]
fn debug_commands_dont_need_the_blocking_pool() {
    let runtime = small_runtime();
    let test_root = TestRoot::on_runtime("{}", runtime.handle().clone());
    let mut test = TestSession::on(test_root);
    let release = block_pool(&runtime);
    runtime.block_on(async {
        let answer = test.debug("debug-status").await;
        let roots = answer["roots"].as_array().expect("roots is a list");
        assert_eq!(roots.len(), 1, "{answer:?}");
        let answer = test.debug("debug-root-status").await;
        assert!(!object_in(&answer, "root_status").is_empty());
        let answer = test.debug("debug-watcher-info").await;
        let info = object_in(&answer, "watcher-debug-info");
        assert!(!object_in(info, "watcher").is_empty());
    });
    drop(release);
    drop(test);
}

#[test]
fn debug_commands_dont_keep_a_root() {
    let mut test = TestSession::new();
    let before = test.test_root.end_if_idle(Instant::now());
    for command in ["debug-status", "debug-root-status", "debug-watcher-info"] {
        block(test.debug(command));
        let after = test.test_root.end_if_idle(Instant::now());
        assert_eq!(after, before, "{command} doesn't change when the root is idle");
    }
    block(test.debug("clock"));
    assert_ne!(test.test_root.end_if_idle(Instant::now()), before);
}

#[test]
fn a_root_that_isnt_utf8_doesnt_hide_the_others() {
    let mut test = TestSession::new();
    let dir = tempfile::tempdir().expect("directory created");
    let odd = dir.path().join(OsStr::from_bytes(b"\xff"));
    fs::create_dir(&odd).expect("directory created");
    let watching = test.test_root.registry.resolve(&odd, IfNotWatched::Watch);
    let _odd = block(watching).expect("the root can be watched");
    let listed = |answer: &Object| answer["roots"].as_array().map(<[Value]>::len);
    assert_eq!(listed(&block(test.debug("debug-status"))), Some(2));
    test.session.caller =
        Caller::client(CancellationToken::new(), AcceptedStrings::OnlyUtf8);
    let answer = block(test.debug("debug-status"));
    assert_eq!(listed(&answer), Some(1));
    let warning = answer["warning"].as_str().expect("it is a string");
    assert!(warning.contains("UTF-8"), "{warning}");
}

// --- Names that aren't UTF-8 ---

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct OddString(Vec<u8>);

impl OddString {
    fn is_utf8(&self) -> bool {
        str::from_utf8(&self.0).is_ok()
    }
}

#[hegel::composite]
fn odd_strings(tc: &TestCase) -> OddString {
    // <llm-prose>
    // `\udcff` is literal ASCII that looks like a JSON escape, and it must stay
    // unchanged.
    // </llm-prose>
    let pieces: Vec<&[u8]> =
        vec![b"a", b"\\udcff", "é".as_bytes(), b"\xc3", b"\xff", b"\xed\xb3\xbf"];
    let pieces = gs::vecs(gs::sampled_from(pieces)).min_size(1).max_size(3);
    OddString(tc.draw(pieces).concat())
}

#[derive(Clone, Debug)]
struct OddFile {
    name: OddString,
    symlink_target: Option<OddString>,
}

impl TestSession {
    fn run(&mut self, command: &str, args: &[Value]) -> Object {
        let head = [Value::text(command), Value::path(self.root.path())];
        let answer = self.answer([&head, args].concat());
        assert_eq!(answer.get("error"), None);
        answer
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Listing {
    files: Vec<Vec<Value>>,
    warning: Option<Value>,
}

impl Listing {
    fn new(message: &Object, columns: &[&str], accepted: AcceptedStrings) -> Self {
        let mut files: Vec<Vec<Value>> = match &message["files"] {
            Value::Array(files) => files.iter().map(|f| vec![f.clone()]).collect(),
            Value::Table(table) => {
                let wanted: Vec<_> = columns
                    .iter()
                    .map(|column| table.columns.iter().position(|c| c == column))
                    .map(|index| index.expect("the column was asked for"))
                    .collect();
                let rows = table.rows();
                rows.map(|row| wanted.iter().map(|i| row[*i].clone()).collect()).collect()
            }
            Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Real(_)
            | Value::Bytes(_)
            | Value::Text(_)
            | Value::Object(_) => panic!("files is a list: {message:?}"),
        };
        files.sort_by_key(|row| format!("{row:?}"));
        if accepted == AcceptedStrings::OnlyUtf8 {
            let message = Value::Object(message.clone());
            assert_eq!(fit_for_json(&message), Ok(Cow::Borrowed(&message)));
        }
        Self { files, warning: message.get("warning").cloned() }
    }
}

#[hegel::test(test_cases = 300)]
fn every_kind_of_answer_leaves_out_what_the_client_cant_read(tc: TestCase) {
    let names = tc.draw(gs::vecs(odd_strings()).max_size(5));
    let names: BTreeSet<OddString> = names.into_iter().collect();
    let files: Vec<OddFile> = names
        .into_iter()
        .map(|name| {
            let is_symlink = tc.draw(gs::booleans());
            let symlink_target = is_symlink.then(|| tc.draw(odd_strings()));
            OddFile { name, symlink_target }
        })
        .collect();
    let accepted = [AcceptedStrings::Any, AcceptedStrings::OnlyUtf8];
    let accepted = tc.draw(gs::sampled_from(accepted.to_vec()));

    let mut test = TestSession::new();
    test.session.caller.accepted = accepted;
    let fields = ["name", "exists", "symlink_target"];
    test.subscribe_to_fields(&fields, Value::Array(vec![Value::text("true")]), &[], &[])
        .expect("the subscription is valid");
    let clock = Value::text(test.root.latest_clock().to_string());
    let path_of = |name: &OddString| test.root.path().join(OsStr::from_bytes(&name.0));
    for OddFile { name, symlink_target } in &files {
        match symlink_target {
            Some(target) => symlink(OsStr::from_bytes(&target.0), path_of(name)),
            None => fs::write(path_of(name), ""),
        }
        .expect("file created");
    }
    block(test.root.sync_fully(None)).expect("the root can be read");
    block(test.root.tell_subscribers());

    let takes = |string: &OddString| accepted == AcceptedStrings::Any || string.is_utf8();
    let listed: Vec<_> = files.iter().filter(|file| takes(&file.name)).collect();
    let left_out = LeftOut {
        files: files.len() - listed.len(),
        symlink_targets: listed
            .iter()
            .filter(|file| file.symlink_target.as_ref().is_some_and(|t| !takes(t)))
            .count(),
        roots: 0,
    };
    let without_targets = LeftOut { symlink_targets: 0, ..left_out };
    let expect = |row: &dyn Fn(&OddFile) -> Vec<Value>, left_out: LeftOut| {
        let mut files: Vec<_> = listed.iter().map(|file| row(file)).collect();
        files.sort_by_key(|row| format!("{row:?}"));
        Listing { files, warning: left_out.warning().map(Value::Text) }
    };
    let bytes = |string: &OddString| Value::Bytes(string.0.clone());
    let name_only = expect(&|file| vec![bytes(&file.name)], without_targets);
    let existing =
        expect(&|file| vec![bytes(&file.name), Value::Bool(true)], without_targets);
    let complete = expect(
        &|file| {
            let target = file.symlink_target.as_ref().filter(|target| takes(target));
            let target = target.map_or(Value::Null, bytes);
            vec![bytes(&file.name), Value::Bool(true), target]
        },
        left_out,
    );

    let messages = test.handle_events();
    if files.is_empty() {
        assert_eq!(messages, Vec::<Object>::new());
    } else {
        let [message] = messages.as_slice() else {
            panic!("the subscription hears about every change: {messages:?}");
        };
        assert_eq!(Listing::new(message, &fields, accepted), complete);
    }

    let list = |names: &[&str]| {
        Value::Array(names.iter().map(|name| Value::text(*name)).collect())
    };
    for since in [None, Some(clock.clone())] {
        let mut ask = |fields: &[&str]| {
            let mut query = object([("fields", list(fields))]);
            query.extend(since.clone().map(|since| ("since".to_owned(), since)));
            let answer = test.run("query", &[Value::Object(query)]);
            Listing::new(&answer, fields, accepted)
        };
        assert_eq!(ask(&["name"]), name_only);
        assert_eq!(ask(&fields), complete);
        assert_eq!(
            ask(&["type"]).files.len(),
            listed.len(),
            "a file is left out even if its name wasn't asked for",
        );
    }
    for answer in [test.run("find", &[]), test.run("since", slice::from_ref(&clock))] {
        assert_eq!(Listing::new(&answer, &fields[..2], accepted), existing);
    }

    let clock = Value::text(test.root.latest_clock().to_string());
    for file in &files {
        fs::remove_file(test.root.path().join(OsStr::from_bytes(&file.name.0)))
            .expect("file removed");
    }
    let deleted =
        expect(&|file| vec![bytes(&file.name), Value::Bool(false)], without_targets);
    let query = Value::object([("fields", list(&fields[..2])), ("since", clock.clone())]);
    let answer = test.run("query", &[query]);
    assert_eq!(Listing::new(&answer, &fields[..2], accepted), deleted);
}

#[test]
fn a_subscription_follows_the_encoding_of_its_client() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &[]);
    let path = test.root.path().join(OsStr::from_bytes(b"\xff"));
    let warning = LeftOut { files: 1, ..LeftOut::default() }.warning();
    for (accepted, files, warning) in [
        (AcceptedStrings::Any, vec![Value::Bytes(b"\xff".to_vec())], None),
        (AcceptedStrings::OnlyUtf8, Vec::new(), warning.map(Value::Text)),
    ] {
        test.session.caller.accepted = accepted;
        fs::write(&path, format!("{accepted:?}")).expect("file written");
        block(test.root.sync_fully(None)).expect("the root can be read");
        block(test.root.tell_subscribers());
        let messages = test.handle_events();
        let [message] = messages.as_slice() else {
            panic!("there is one message: {messages:?}");
        };
        assert_eq!(message["files"], Value::Array(files));
        assert_eq!(message.get("warning"), warning.as_ref());
    }
}

// --- A daemon that is exiting ---

#[test]
fn no_command_mistakes_a_daemon_that_exits_for_one_without_watches() {
    let mut test = TestSession::new();
    let root = Value::path(test.root.path());
    block(test.test_root.registry.shut_down());
    for (command, args) in [
        ("watch-list", vec![]),
        ("watch-del", vec![root.clone()]),
        ("watch-del-all", vec![]),
        ("trigger-list", vec![root.clone()]),
        ("trigger-del", vec![root.clone(), Value::text("t")]),
        ("debug-status", vec![]),
        ("debug-root-status", vec![root.clone()]),
        ("root-status", vec![root.clone()]),
        ("path-status", vec![root]),
    ] {
        let request = [Value::text(command)].into_iter().chain(args).collect();
        let answer = test.answer(request);
        let error = answer.get("error").and_then(Value::as_str);
        let error = error.unwrap_or_else(|| panic!("{command} fails: {answer:?}"));
        assert!(error.ends_with("the daemon is exiting"), "{command}: {error}");
    }
}
