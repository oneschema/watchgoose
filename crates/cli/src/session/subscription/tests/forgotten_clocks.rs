// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    query::{Audience, Query},
    registry::testing::{block, write_unnoticed},
    session::testing::{TestSession, assert_files, files_in, fold},
    states::StateId,
    value::{Object, Value, object},
};
use hegel::{TestCase, generators as gs};
use std::{collections::BTreeSet, fs, path::Path, slice, sync::Arc};
use watchgoose_sys::CaseSensitivity;

impl TestSession {
    // <llm-prose>
    /// Calling [`Self::forget_deleted`] afterwards forgets this subscription's `since`
    /// clock, so every file counts as changed since it.
    // </llm-prose>
    fn subscribe_since_now(&mut self, defer: &[&str], drop: &[&str]) {
        self.write("old");
        let clock = Value::text(self.root.latest_clock().to_string());
        let expression = Value::Array(vec![Value::text("since"), clock]);
        self.subscribe(expression, defer, drop).expect("the subscription is valid");
        self.write_and_announce("temporary");
        fs::remove_file(self.root.path().join("temporary")).expect("file removed");
        block(self.root.sync_fully(None)).expect("the root can be read");
        block(self.root.tell_subscribers());
        self.take_messages();
    }
}

#[track_caller]
fn assert_complete_list(messages: &[Object], file: &str) {
    let is_list = |message: &&Object| message.contains_key("files");
    let lists: Vec<&Object> = messages.iter().filter(is_list).collect();
    let [list] = lists.as_slice() else {
        panic!("there is one list of files: {messages:?}");
    };
    assert_eq!(list["is_fresh_instance"], Value::Bool(true));
    assert!(files_in(messages).contains(Path::new(file)), "{messages:?}");
}

#[test]
fn a_subscription_starts_over_after_a_loss() {
    let mut test = TestSession::new();
    test.write("old");
    test.subscribe(Value::text("true"), &[], &[]).expect("the subscription is valid");
    test.take_messages();
    write_unnoticed(&test.test_root.root);
    block(test.root.sync_fully(None)).expect("the root can be read");
    block(test.root.tell_subscribers());
    let messages = test.handle_events();
    let has_complete_list = messages.iter().any(|message| {
        message.get("is_fresh_instance") == Some(&Value::Bool(true))
            && files_in(slice::from_ref(message)).contains(Path::new("old"))
    });
    assert!(has_complete_list, "{messages:?}");

    test.write_and_announce("new");
    let messages = test.handle_events();
    assert_files(&messages, &["new"]);
}

#[test]
fn a_subscription_hears_that_its_clock_is_forgotten() {
    let mut test = TestSession::new();
    test.subscribe_since_now(&[], &[]);
    test.forget_deleted();
    assert_complete_list(&test.handle_events(), "old");
    test.forget_deleted();
    block(test.root.tell_subscribers());
    test.write_and_announce("new");
    let messages = test.handle_events();
    assert_files(&messages, &["new"]);
    for message in &messages {
        assert_eq!(message["is_fresh_instance"], Value::Bool(false));
    }
}

#[test]
fn a_dropped_state_doesnt_hide_that_a_clock_is_forgotten() {
    for is_deferred in [false, true] {
        let mut test = TestSession::new();
        test.subscribe_since_now(&["build"], &["checkout"]);
        let build = is_deferred.then(|| test.enter("build"));
        let checkout = test.enter("checkout");
        test.handle_events();
        test.forget_deleted();
        test.leave(checkout);
        for _ in 0..2 {
            let checkout = test.enter("checkout");
            block(test.root.sync_fully(None)).expect("the root can be read");
            test.leave(checkout);
        }
        if let Some(build) = build {
            assert_files(&test.handle_events(), &[]);
            test.leave(build);
        }
        assert_complete_list(&test.handle_events(), "old");
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Write(&'static str),
    Remove(&'static str),
    ForgetDeleted,
    // <llm-prose>
    /// Events pile up between `Deliver` steps as they do for a busy session, because only
    /// `Deliver` calls `handle_events`.
    // </llm-prose>
    Deliver,
    ToggleDeferring,
    // <llm-prose>
    /// The client would never hear about files changed during a dropping state, so this
    /// step makes no file changes.
    // </llm-prose>
    PassDroppingState {
        forgets: bool,
    },
}

#[hegel::composite]
fn steps(tc: &TestCase) -> Step {
    let names = gs::sampled_from(vec!["a", "b"]);
    match tc.draw(gs::integers::<u8>().max_value(9)) {
        0 | 1 => Step::Write(tc.draw(names)),
        2 | 3 => Step::Remove(tc.draw(names)),
        4 => Step::ForgetDeleted,
        5 | 6 => Step::Deliver,
        7 => Step::ToggleDeferring,
        _ => Step::PassDroppingState { forgets: tc.draw(gs::booleans()) },
    }
}

impl Step {
    fn run(self, test: &mut TestSession, deferring: &mut Option<StateId>) {
        let sync = |test: &TestSession| {
            block(test.root.sync_fully(None)).expect("the root can be read");
        };
        match self {
            Self::Write(name) => test.write(name),
            Self::Remove(name) => {
                let _ = fs::remove_file(test.root.path().join(name));
                sync(test);
            }
            Self::ForgetDeleted => test.forget_deleted(),
            Self::Deliver => block(test.root.tell_subscribers()),
            Self::ToggleDeferring => match deferring.take() {
                Some(id) => test.leave(id),
                None => *deferring = Some(test.enter("build")),
            },
            Self::PassDroppingState { forgets } => {
                let id = test.enter("checkout");
                if forgets {
                    test.forget_deleted();
                }
                sync(test);
                test.leave(id);
            }
        }
    }
}

#[hegel::test(test_cases = 1_000)]
fn messages_fold_even_if_clocks_are_forgotten(tc: TestCase) {
    let mut test = TestSession::new();
    let mut deferring = None;
    test.write("a");
    test.write("b");
    let clock = Value::text(test.root.latest_clock().to_string());
    for step in tc.draw(gs::vecs(steps()).max_size(3)) {
        step.run(&mut test, &mut deferring);
    }
    let expression = Value::Array(vec![Value::text("since"), clock]);
    let fields = ["name", "exists"];
    let first =
        test.subscribe_to_fields(&fields, expression.clone(), &["build"], &["checkout"]);
    let mut files = BTreeSet::new();
    fold(&mut files, &first.expect("the subscription is valid"));
    for step in tc.draw(gs::vecs(steps()).min_size(4).max_size(16)) {
        step.run(&mut test, &mut deferring);
        if let Step::Deliver = step {
            fold(&mut files, &test.handle_events());
        }
    }
    if let Some(id) = deferring {
        test.leave(id);
    }
    block(test.root.tell_subscribers());
    fold(&mut files, &test.handle_events());

    let spec = object([
        ("expression", expression),
        ("fields", Value::Array(fields.map(Value::text).to_vec())),
    ]);
    let query = Query::parse(&spec, CaseSensitivity::Sensitive);
    let query = Arc::new(query.expect("the query is valid"));
    let output = block(test.root.changes_since(
        &query,
        None,
        Audience::Client,
        &Caller::internal(),
    ));
    let output = output.expect("the query is valid");
    let mut expected = BTreeSet::new();
    let list = object([
        ("is_fresh_instance", Value::Bool(true)),
        ("files", output.files.into()),
    ]);
    fold(&mut expected, slice::from_ref(&list));
    assert_eq!(files, expected);
}
