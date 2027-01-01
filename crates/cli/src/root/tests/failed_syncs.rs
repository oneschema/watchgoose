// SPDX-License-Identifier: MPL-2.0

use super::{
    imp::{HASH_OF_AND_AFTER, files_since, listed},
    merge_bases::{repository_root, since_main},
};
use crate::{
    caller::Caller,
    query::Query,
    registry::testing::{TestRoot, block, parse_query, rename_during_failing_sync},
    root::{QueryOutput, Root},
    value::Value,
};
use std::{fs, os::unix::fs::symlink, sync::Arc};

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

#[test]
fn a_comparison_uses_the_view_of_its_querys_sync() {
    let test = repository_root();
    let root = &test.root;
    fs::write(root.path().join("file"), "").expect("file written");
    let renamed = root.clone();
    root.hooks().before_comparison =
        Some(Box::new(move || rename_during_failing_sync(&renamed, "file", "renamed")));
    let first = ask(root, &files_since(since_main(), "name"));
    assert_eq!(listed(first), ["file"]);
}

#[test]
fn a_query_that_runs_again_searches_the_view_of_its_second_sync() {
    let test = TestRoot::new();
    let root = &test.root;
    let path = root.path().join("file");
    fs::write(&path, "before").expect("file written");
    symlink("target", root.path().join("link")).expect("symlink created");
    let searched = root.clone();
    root.hooks().after_search = Some(Box::new(move || {
        fs::write(path, "and after").expect("file written");
        rename_before_search(&searched, "link", "renamed");
    }));
    let is_link = Value::Array(["type", "l"].map(Value::text).to_vec());
    let is_file = Value::Array(["name", "file"].map(Value::text).to_vec());
    let either = Value::Array(vec![Value::text("anyof"), is_link, is_file]);
    let fields = Value::Array(["name", "content.sha1hex"].map(Value::text).to_vec());
    let query = parse_query(&[("expression", either), ("fields", fields)]);
    let Value::Table(files) = Value::from(ask(root, &query).files) else {
        panic!("the query asks for two fields");
    };
    let mut rows: Vec<_> = files.rows().map(<[Value]>::to_vec).collect();
    rows.sort_by_key(|row| row[0].as_str().map(str::to_owned));
    let expected = [
        [Value::Bytes(b"file".to_vec()), Value::text(HASH_OF_AND_AFTER)],
        [Value::Bytes(b"link".to_vec()), Value::Null],
    ];
    assert_eq!(rows, expected);
}
