// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    registry::testing::{block, parse_query},
    session::testing::{TestSession, assert_files},
    value::Value,
};
use std::fs;

impl TestSession {
    // <llm-prose>
    /// The window to give `a.c` a doubt is short, so we loop until `a.c` has an unsent
    /// doubt.
    // </llm-prose>
    fn with_doubt(defer: &[&str], drop: &[&str]) -> Self {
        let mut test = Self::new();
        test.test_root.create_linked("a.c");
        let suffix = Value::Array(["suffix", "c"].map(Value::text).to_vec());
        test.subscribe(suffix, defer, drop).expect("the subscription is valid");
        loop {
            test.write_and_announce("a.c");
            assert_files(&test.handle_events(), &["a.c"]);
            test.write_and_announce("a.log");
            let messages = test.handle_events();
            if test.test_root.has_doubt("a.c") {
                assert_eq!(messages, []);
                return test;
            }
        }
    }
}

#[test]
fn a_doubt_is_sent_to_a_client_that_asks() {
    let mut test = TestSession::with_doubt(&[], &[]);
    assert_files(&test.take_messages(), &["a.c"]);
}

#[test]
fn a_query_lists_a_doubt_from_before_its_clock() {
    let test = TestSession::with_doubt(&[], &[]);
    let clock = Value::text(test.root.latest_clock().to_string());
    let term = Value::Array(vec![Value::text("since"), clock.clone()]);
    let unchanged = Value::Array(vec![Value::text("not"), term.clone()]);
    let fields = ("fields", Value::Array(vec![Value::text("name")]));
    let sync_nothing = ("sync_timeout", Value::Int(0));
    for since in [("since", clock), ("expression", term), ("expression", unchanged)] {
        let query = parse_query(&[since, fields.clone(), sync_nothing.clone()]);
        let output = block(test.root.query(&query, &Caller::internal()));
        let output = output.expect("the query works");
        let Value::Array(files) = output.files.into() else { panic!("it is a list") };
        assert!(files.contains(&Value::Bytes(b"a.c".to_vec())), "{files:?}");
    }
}

#[test]
fn a_doubt_from_before_a_state_is_sent_after_it() {
    let mut test = TestSession::with_doubt(&["build"], &["checkout"]);
    let build = test.enter("build");
    let checkout = test.enter("checkout");
    test.leave(checkout);
    assert_files(&test.handle_events(), &[]);
    test.leave(build);
    assert_files(&test.handle_events(), &["a.c"]);
}

// <llm-prose>
// The change during `checkout` replaces `a.c`'s doubt, but watchgoose remembers it may
// have changed earlier, so the session still sends `a.c` when it hears `checkout` began.
// </llm-prose>
#[test]
fn a_doubt_that_a_change_replaces_is_sent_before_the_state_ends() {
    for is_deleted in [false, true] {
        let mut test = TestSession::with_doubt(&[], &["checkout"]);
        let checkout = test.enter("checkout");
        if is_deleted {
            let file = test.root.path().join("a.c");
            fs::remove_file(file).expect("file removed");
            block(test.root.sync_fully(None)).expect("the root can be read");
        } else {
            test.write("a.c");
        }
        assert_files(&test.handle_events(), &["a.c"]);
        test.leave(checkout);
        assert_files(&test.handle_events(), &[]);
    }
}

#[test]
fn a_doubt_about_the_directory_is_announced_to_a_client_that_asks() {
    let mut test = TestSession::new();
    let dir = test.root.path().join("src");
    fs::create_dir(&dir).expect("directory created");
    block(test.root.sync_fully(None)).expect("the root can be read");
    test.subscribe_below("src", true);
    test.take_messages();
    let library = test.root.library().clone();
    let crawl = || {
        block(library.sync(gander::SyncMode::Crawl, None)).expect("the root can be read");
    };
    loop {
        let file = dir.join("file.log");
        fs::write(&file, "").expect("file written");
        fs::remove_file(&file).expect("file removed");
        crawl();
        block(test.root.tell_subscribers());
        test.handle_events();
        crawl();
        block(test.root.tell_subscribers());
        let messages = test.handle_events();
        if test.test_root.has_doubt("src") {
            assert_eq!(messages, []);
            break;
        }
    }
    test.write_and_announce("other");
    test.handle_events();
    assert_eq!(test.take_messages().len(), 1);
}
