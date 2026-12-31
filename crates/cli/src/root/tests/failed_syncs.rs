// SPDX-License-Identifier: MPL-2.0

use super::*;

fn rename_before_search(root: &Arc<Root>, from: &'static str, to: &'static str) {
    let renamed = root.clone();
    root.hooks().before_search =
        Some(Box::new(move || rename_during_failing_sync(&renamed, from, to)));
}

fn ask(root: &Arc<Root>, query: &Arc<Query>) -> QueryOutput {
    block(root.query(query, &Caller::internal())).expect("the query is valid")
}

#[test]
fn a_query_searches_the_view_of_its_own_sync() {
    let test = TestRoot::new();
    let root = &test.root;
    fs::write(root.path().join("file"), "").expect("file written");
    rename_before_search(root, "file", "renamed");
    let first = ask(root, &files_since(Value::Null, "name"));
    let clock = Value::text(first.clock.to_string());
    assert_eq!(first.warning, None);
    assert_eq!(listed(first), ["file"]);
    let second = ask(root, &files_since(clock, "name"));
    assert_eq!(listed(second), ["file", "one", "renamed", "two"]);
}

#[test]
fn a_query_with_a_cursor_searches_the_view_of_its_own_sync() {
    let test = TestRoot::new();
    let root = &test.root;
    let query = files_since(Value::text("n:cursor"), "name");
    ask(root, &query);
    fs::write(root.path().join("file"), "").expect("file written");
    rename_before_search(root, "file", "renamed");
    assert_eq!(listed(ask(root, &query)), ["file"]);
    assert_eq!(listed(ask(root, &query)), ["file", "one", "renamed", "two"]);
}
