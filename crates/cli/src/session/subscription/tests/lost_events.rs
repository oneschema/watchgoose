// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::Clock,
    registry::testing::{ClosedAbove, block, write_unnoticed},
    session::testing::TestSession,
    value::{Object, Value, object},
};
use rustix::process::geteuid;

fn warns_since(message: &Object, clock: Clock) -> bool {
    let expected = format!("changes made after {clock} can be missing");
    let warning = message.get("warning").and_then(Value::as_str);
    warning.is_some_and(|warning| warning.contains(&expected))
}

#[test]
fn a_subscription_without_changes_hears_that_events_were_lost() {
    let mut test = TestSession::new();
    let expression = Value::Array(["suffix", "txt"].map(Value::text).to_vec());
    test.subscribe(expression, &[], &[]).expect("the subscription is valid");
    let before = write_unnoticed(&test.test_root.root);
    for has_warning in [true, false] {
        for is_news in [true, false] {
            block(test.root.tell_subscribers());
            let messages = test.handle_events();
            assert_eq!(messages.len(), usize::from(is_news), "{messages:?}");
            for message in &messages {
                assert_eq!(message["files"], Value::Array(Vec::new()));
                assert_eq!(message.contains_key("warning"), has_warning);
                assert_eq!(warns_since(message, before), has_warning, "{message:?}");
            }
        }
        block(test.root.sync_fully(None)).expect("the root can be read");
    }
}

#[test]
fn a_client_that_was_warned_hears_when_the_root_can_be_read_again() {
    if geteuid().is_root() {
        println!("skipped: the superuser can read every directory");
        return;
    }
    for is_warned_at_once in [false, true] {
        let mut test = TestSession::new();
        test.write("a");
        if !is_warned_at_once {
            test.subscribe_to_files(&[], &[]);
            test.write("b");
        }
        let closed = ClosedAbove::new(&test.root);
        let first = if is_warned_at_once {
            let type_f = Value::Array(["type", "f"].map(Value::text).to_vec());
            let spec = object([
                ("sync_timeout", Value::Int(0)),
                ("expression", type_f),
                ("fields", Value::Array(vec![Value::text("name")])),
            ]);
            test.subscribe_with(&spec, false, false, &[], &[]).expect("it is valid")
        } else {
            block(test.root.tell_subscribers());
            test.handle_events()
        };
        assert!(first[0].contains_key("warning"), "{first:?}");
        drop(closed);
        block(test.root.sync_fully(None)).expect("the root can be read again");
        // <llm-prose>
        // The root's task makes the announcement after answering `sync_fully`, and before
        // handling this `inspect`.
        // </llm-prose>
        block(test.root.inspect(|_| ()));
        let messages = test.handle_events();
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0]["files"], Value::Array(Vec::new()));
        assert!(!messages[0].contains_key("warning"), "{messages:?}");
    }
}

#[test]
fn answers_say_since_when_changes_can_be_missing() {
    let mut test = TestSession::new();
    test.subscribe_to_files(&[], &["busy"]);
    test.enter("busy");
    let root = Value::path(test.root.path());
    for _ in 0..2 {
        let before = write_unnoticed(&test.test_root.root);
        for (timeout, is_warned) in [(0, true), (60_000, false)] {
            let options = Value::object([("sync_timeout", Value::Int(timeout))]);
            for command in ["query", "clock", "flush-subscriptions"] {
                let request = [Value::text(command), root.clone(), options.clone()];
                let messages =
                    block(test.session.answer(&Value::Array(request.to_vec())))
                        .into_messages();
                let answer = messages.last().expect("there is an answer");
                assert_eq!(answer.get("error"), None);
                assert_eq!(answer.contains_key("warning"), is_warned, "{answer:?}");
                assert_eq!(warns_since(answer, before), is_warned, "{answer:?}");
            }
        }
    }
}
