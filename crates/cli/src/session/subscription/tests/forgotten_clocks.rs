// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::write_unnoticed;
use std::slice;

impl TestSession {
    // <llm-prose>
    /// Calling [`Self::forget_deleted`] afterwards forgets this subscription's `since`
    /// clock, so every file counts as changed since it.
    // </llm-prose>
    fn subscribe_since_now(&mut self) {
        self.write("old");
        let clock = Value::text(self.root.latest_clock().to_string());
        let expression = Value::Array(vec![Value::text("since"), clock]);
        self.subscribe(expression).expect("the subscription is valid");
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
    test.subscribe(Value::text("true")).expect("the subscription is valid");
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
    test.subscribe_since_now();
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
