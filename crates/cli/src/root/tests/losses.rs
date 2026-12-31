// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::{MovedAway, write_unnoticed};
use std::time::SystemTime;

// <llm-prose>
// Even after the daemon crawls the tree again, a client may have observed a file state
// the daemon never saw.
// </llm-prose>
#[test]
fn a_clock_from_before_a_loss_gets_a_complete_list() {
    let test = TestRoot::new();
    let root = &test.root;
    fs::write(root.path().join("untouched"), "").expect("file written");
    block(root.sync_fully(None)).expect("the root can be read");
    let answer_since = |since: &Value| {
        let fields = Value::Array(vec![Value::text("name")]);
        let query = parse_query(&[("since", since.clone()), ("fields", fields)]);
        let answer = block(root.query(&query, &Caller::internal()));
        answer.expect("the query is valid")
    };
    // <llm-prose>
    // A timestamp in the same second as the first crawl always gives a complete list
    // anyway.
    // </llm-prose>
    let now = || SystemTime::now().duration_since(UNIX_EPOCH).expect("it's after 1970");
    let first_read = now().as_secs();
    wait_until("the second ends", || now().as_secs() > first_read);
    let time = i64::try_from(now().as_secs()).expect("the time is in range");
    let positions = [
        Value::text(root.latest_clock().to_string()),
        Value::Int(time),
        Value::text("n:cursor"),
    ];
    answer_since(&positions[2]);
    for since in &positions {
        assert!(!answer_since(since).is_fresh_instance, "{since:?}");
    }
    write_unnoticed(&test.root);
    for since in &positions {
        let answer = answer_since(since);
        assert!(answer.is_fresh_instance, "{since:?}");
        assert!(listed(answer).contains(&"untouched".to_owned()), "{since:?}");
    }
    let clock = Value::text(root.latest_clock().to_string());
    for since in [&clock, &positions[2]] {
        assert!(!answer_since(since).is_fresh_instance, "{since:?}");
    }
}

#[test]
fn an_answer_says_that_events_were_lost() {
    let test = TestRoot::new();
    let root = &test.root;
    let query = parse_query(&[("sync_timeout", Value::Int(0))]);
    let run = || {
        let output = block(root.query(&query, &Caller::internal()));
        output.expect("the query is valid").warning
    };
    assert_eq!(run(), None);
    let is_known_to_be_empty = || {
        let file = RelPath::new(b"dir/file").expect("the path is valid");
        let view = root.view_for_test();
        let stat = view.file(&file).expect("the file is known").stat();
        stat.expect("the file can be read").size == 0
    };
    write_unnoticed(&test.root);
    assert!(is_known_to_be_empty(), "the view lacks the write");
    let warning = run().expect("there is a warning");
    assert!(warning.contains("lost some events"), "{warning}");
    block(root.sync_fully(None)).expect("the root can be read");
    assert!(!is_known_to_be_empty(), "a sync makes up for the loss");
    assert_eq!(run(), None);
}

// <llm-prose>
// Once watchy can no longer use the clock in a `since` term, that term matches every
// file, so `old` starts matching without changing.
// </llm-prose>
#[test]
fn a_forgotten_clock_in_an_expression_gives_a_complete_answer() {
    let test = TestRoot::new();
    let root = &test.root;
    let write = |name: &str| fs::write(root.path().join(name), "").expect("written");
    let run = |query: &Arc<Query>, since: Tick| {
        let clock = Clock { era: root.era, tick: since };
        let mut query = query.clone();
        Arc::make_mut(&mut query).since = Some(ClockSpec::Clock(clock));
        let output = block(root.query(&query, &Caller::internal()));
        output.expect("the query is valid")
    };
    write("old");
    run(&parse_query(&[]), Tick(0));
    let term = [Value::text("since"), Value::text(root.latest_clock().to_string())];
    let query = parse_query(&[
        ("expression", Value::Array(term.to_vec())),
        ("fields", Value::Array(vec![Value::text("name")])),
    ]);
    write("deleted");
    run(&query, Tick(0));
    fs::remove_file(root.path().join("deleted")).expect("file removed");
    run(&query, Tick(0));

    let assert_output = |since: Tick, is_fresh: bool, expected: &[&str]| {
        let output = run(&query, since);
        let files = Value::from(output.files);
        let names = files.as_str_list().expect("the query asks only for names");
        assert_eq!(names, expected);
        assert_eq!(output.is_fresh_instance, is_fresh);
    };
    let before = root.latest_clock().tick;
    assert_output(before, false, &[]);
    block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");
    assert_output(before, true, &["old"]);
    assert_output(root.latest_clock().tick, false, &[]);
}

// <llm-prose>
// When `asks_before` is true, the client's `since` clock is already past the deletion, so
// only the older clock in the expression requires a complete list.
// </llm-prose>
#[test]
fn a_complete_list_comes_once_on_a_quiet_root() {
    for asks_before in [false, true] {
        let test = TestRoot::new();
        let root = &test.root;
        let write = |name: &str| fs::write(root.path().join(name), "").expect("written");
        let sync = || block(root.sync_fully(None)).expect("the root can be read");
        write("old");
        sync();
        let term = ["since", &root.latest_clock().to_string()].map(Value::text);
        let mut query = parse_query(&[
            ("expression", Value::Array(term.to_vec())),
            ("sync_timeout", Value::Int(0)),
        ]);
        write("deleted");
        sync();
        let before = root.latest_clock();
        fs::remove_file(root.path().join("deleted")).expect("file removed");
        sync();
        Arc::make_mut(&mut query).since = Some(ClockSpec::Clock(before));
        let mut ask = || {
            let output = block(root.query(&query, &Caller::internal()));
            let output = output.expect("the query is valid");
            Arc::make_mut(&mut query).since = Some(ClockSpec::Clock(output.clock));
            output.is_fresh_instance
        };
        if asks_before {
            assert!(!ask());
        }
        block(root.forget_deleted(Duration::ZERO)).expect("the root is watched");
        assert_eq!([ask(), ask(), ask()], [true, false, false]);
    }
}

#[test]
fn answers_have_a_warning_until_a_sync_works() {
    let test = TestRoot::new();
    let root = &test.root;
    let warning = |root: &Root| root.warning(&root.view_for_test(), &[]);
    for mode in [SyncMode::Events, SyncMode::Crawl] {
        let away = MovedAway::new(root);
        let expected = warning(root).expect("there is a warning");
        assert!(expected.contains("No such file or directory"), "{expected}");
        block(root.update(SyncMode::None, None)).expect("the root has been read");
        assert_eq!(warning(root), Some(expected));
        drop(away);
        block(root.update(mode, None)).expect("the root can be read");
        assert_eq!(warning(root), None, "{mode:?}");
    }
}

#[test]
fn a_success_from_before_a_failure_doesnt_end_it() {
    let test = TestRoot::new();
    let root = &test.root;
    let mode = SyncMode::Events;
    let view = block(root.sync_library(mode, None)).expect("the root can be read");
    let _away = MovedAway::new(root);
    let late = |reply| Message::Synced { mode, view, reply };
    block(root.ask(late)).expect("the root is watched");
    assert!(root.warning(&root.view_for_test(), &[]).is_some());
}
