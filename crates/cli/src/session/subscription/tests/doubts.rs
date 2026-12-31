// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::registry::testing::parse_query;

impl TestSession {
    // <llm-prose>
    /// The window to give `a.c` a doubt is short, so we loop until `a.c` has an unsent
    /// doubt.
    // </llm-prose>
    fn with_doubt() -> Self {
        let mut test = Self::new();
        test.test_root.create_linked("a.c");
        let suffix = Value::Array(["suffix", "c"].map(Value::text).to_vec());
        test.subscribe(suffix).expect("the subscription is valid");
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
    let mut test = TestSession::with_doubt();
    assert_files(&test.take_messages(), &["a.c"]);
}

#[test]
fn a_query_lists_a_doubt_from_before_its_clock() {
    let test = TestSession::with_doubt();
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
