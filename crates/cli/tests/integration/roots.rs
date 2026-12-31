// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use serde_json::json;
use std::fs;

#[test]
fn watch_project_never_picks_a_watch_that_ignores_the_directory() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"ignore_dirs": ["skip"]}));
    let project = root.join("skip/project");
    fs::create_dir_all(&project).expect("directories created");
    let answer = client.send(&json!(["watch-project", project]));
    assert_eq!(answer["watch"], json!(project), "{answer}");
    assert_eq!(answer.get("relative_path"), None, "{answer}");
}
