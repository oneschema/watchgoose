// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Queries always stat the root, so they find a new file directly in the root without an
//! event. These tests put changes in `dir` instead.
// </llm-prose>

use crate::harness::*;
use serde_json::json;
use std::fs;

#[test]
fn an_event_shows_a_new_file_to_the_next_query() {
    let daemon = Daemon::start_with_events();
    let mut client = daemon.connect();
    let root = temp_root();
    let outside = temp_root();
    fs::create_dir(root.join("dir")).expect("directory created");
    fs::write(outside.join("new"), "").expect("file written");
    watch(&mut client, &root);
    let query = json!({"fields": ["name"]});
    assert_eq!(names(&client.query(&root, &query)), set(&["dir"]));
    fs::rename(outside.join("new"), root.join("dir/new")).expect("file moved");
    assert_eq!(names(&client.query(&root, &query)), set(&["dir", "dir/new"]));
}

#[test]
fn an_event_shows_a_new_file_to_a_subscriber() {
    let daemon = Daemon::start_with_events();
    let mut client = daemon.connect();
    let root = temp_root();
    fs::create_dir(root.join("dir")).expect("directory created");
    watch(&mut client, &root);
    client.subscribe(&root, "s", &json!({"fields": ["name"]}));
    fs::write(root.join("dir/new"), "").expect("file written");
    client.wait_for_file("dir/new");
}

// <llm-prose>
// jj queries once and exits, so the first answer has to be right. Writing through a hard
// link outside the root generates no event.
// </llm-prose>
#[test]
fn a_query_finds_a_write_through_a_link_outside_the_root() {
    let daemon = Daemon::start_with_events();
    let mut client = daemon.connect();
    let root = temp_root();
    let outside = temp_root();
    fs::create_dir(root.join("dir")).expect("directory created");
    fs::write(root.join("dir/linked"), "").expect("file written");
    fs::hard_link(root.join("dir/linked"), outside.join("link")).expect("link created");
    watch(&mut client, &root);
    let files = json!(["type", "f"]);
    let query = json!({"expression": files, "fields": ["name", "size"]});
    let first = client.query(&root, &query);
    assert_eq!(first["files"], json!([{"name": "dir/linked", "size": 0}]));

    fs::write(outside.join("link"), "changed").expect("file written");
    let since = json!({
        "since": first["clock"],
        "expression": files,
        "fields": ["name", "size"],
    });
    let answer = client.query(&root, &since);
    let expected = json!([{"name": "dir/linked", "size": 7}]);
    assert_eq!(answer["files"], expected, "{answer}");
}

// <llm-prose>
// The outside hard link is created while the file is watched. On Linux and macOS, neither
// creating it nor writing through it generates an event, so a normal query can miss the
// write.
// </llm-prose>
#[test]
fn a_crawl_finds_a_change_without_an_event() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let outside = temp_root();
    fs::create_dir(root.join("dir")).expect("directory created");
    fs::write(root.join("dir/linked"), "").expect("file written");
    let config = json!({"watchgoose_always_crawl": true}).to_string();
    fs::write(root.join(".watchmanconfig"), config).expect("file written");
    watch(&mut client, &root);
    fs::hard_link(root.join("dir/linked"), outside.join("link")).expect("link created");
    let query = json!({"expression": ["name", "linked"], "fields": ["name", "size"]});
    for (contents, size) in [("", 0), ("changed", 7)] {
        fs::write(outside.join("link"), contents).expect("file written");
        let answer = client.query(&root, &query);
        let expected = json!([{"name": "dir/linked", "size": size}]);
        assert_eq!(answer["files"], expected, "{answer}");
    }
}
