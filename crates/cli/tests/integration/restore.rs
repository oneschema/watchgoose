// SPDX-License-Identifier: MPL-2.0

use crate::harness::{
    mounts::{SEES_MOUNTS, run_with_mounts},
    *,
};
use serde_json::{Value, json};
use std::{
    env, fs, io,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

fn stop_and_block_a_root() -> (TempDir, TempPath, TempPath) {
    let (daemon, mut client, good) = start_watching_files(&["file"]);
    let stuck = watched_root(&mut client);
    drop(client);
    let dir = daemon.stop();
    make_stuck(&stuck);
    (dir, good, stuck)
}

#[test]
fn a_stuck_root_can_be_deleted() {
    let (dir, good, stuck) = stop_and_block_a_root();
    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    // <llm-prose>
    // `sync_timeout` also applies while the daemon is still restoring the root.
    // </llm-prose>
    for request in [
        json!(["query", *stuck, {"sync_timeout": 1}]),
        json!(["state-enter", *stuck, {"name": "state", "sync_timeout": 1}]),
        json!(["state-leave", *stuck, {"name": "state", "sync_timeout": 1}]),
    ] {
        let answer = client.send(&request);
        let error = answer["error"].as_str().expect("the root is stuck");
        assert!(error.contains("within 1 milliseconds"), "{error}");
    }
    let answer = client.send(&json!(["watch-del", *stuck]));
    assert_eq!(answer["watch-del"], json!(true), "{answer}");
    assert_eq!(answer["root"], json!(*stuck), "{answer}");
    let list = client.send(&json!(["watch-list"]));
    assert_eq!(list["roots"], json!([*good]), "{list}");
}

#[test]
fn a_restarted_daemon_works_while_a_root_is_stuck() {
    let (dir, good, stuck) = stop_and_block_a_root();
    let mut expected = vec![json!(*good), json!(*stuck)];
    expected.sort_by_key(Value::to_string);
    // <llm-prose>
    // `stop` sends a signal, so this first restart tests signal shutdown while
    // `shutdown-server` is tested below.
    // </llm-prose>
    let dir = Daemon::start_in(dir).stop();
    let mut daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let answer = client.query(&good, &json!({"fields": ["name"]}));
    assert_eq!(answer["files"], json!(["file"]), "{answer}");
    let list = client.send(&json!(["watch-list"]));
    assert_eq!(list["roots"], json!(expected), "{list}");

    let status = client.send(&json!(["debug-status"]));
    let roots = status["roots"].as_array().expect("roots is a list");
    let is_done = |path: &Value| {
        let root = roots.iter().find(|root| root["path"] == *path);
        root.expect("the root is listed")["done_initial"].clone()
    };
    assert_eq!(is_done(&json!(*good)), json!(true), "{status}");
    assert_eq!(is_done(&json!(*stuck)), json!(false), "{status}");
    let answer = client.send(&json!(["debug-root-status", *stuck]));
    assert_eq!(answer["root_status"]["done_initial"], json!(false), "{answer}");
    let link = temp_root();
    let link = link.join("link");
    symlink(&*stuck, &link).expect("symlink created");
    let answer = client.send(&json!(["debug-root-status", link]));
    assert_eq!(answer["root_status"]["path"], json!(*stuck), "{answer}");
    let answer = client.send(&json!(["debug-watcher-info", *stuck]));
    assert_eq!(answer["watcher-debug-info"]["watcher"], Value::Null, "{answer}");

    let answer = client.send(&json!(["shutdown-server"]));
    assert_eq!(answer["shutdown-server"], json!(true), "{answer}");
    drop(client);
    // <llm-prose>
    // `stop` sends a signal, and the daemon must exit without one.
    // </llm-prose>
    let status = daemon.child.wait().expect("the daemon is a child");
    assert!(status.success(), "{status}");
    let dir = daemon.stop();

    fs::remove_file(stuck.join(".watchgoose-test-stuck")).expect("FIFO removed");
    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let answer = client.send(&json!(["clock", *stuck]));
    assert!(answer.get("error").is_none(), "{answer}");
    let list = client.send(&json!(["watch-list"]));
    assert_eq!(list["roots"], json!(expected), "{list}");
}

#[test]
fn a_daemon_starts_and_warns_if_the_disk_is_full() {
    let name = "restore::a_daemon_starts_and_warns_if_the_disk_is_full";
    if let Some(paths) = env::var_os(SEES_MOUNTS) {
        let paths: Vec<PathBuf> = env::split_paths(&paths).collect();
        return start_on_a_full_disk(&paths[1].join("full"));
    }
    let root = temp_root();
    fs::create_dir(root.join("full")).expect("directory created");
    let script = "mount -t tmpfs -o size=64k tmpfs full";
    run_with_mounts(name, script, Path::new("unused"), &root);
}

fn start_on_a_full_disk(disk: &Path) {
    let dir = TempDir::new_in(disk).expect("directory created");
    write_config(dir.path(), "");
    let filler = disk.join("filler");
    let full = fs::write(&filler, vec![0; 1024 * 1024]).expect_err("the disk is small");
    assert_eq!(full.kind(), io::ErrorKind::StorageFull);

    let daemon = Daemon::start_in(dir);
    let mut client = daemon.connect();
    let root = temp_root();
    let answer = client.send(&json!(["watch", *root]));
    assert_eq!(answer["watch"], json!(*root), "{answer}");
    let warning = answer["warning"].as_str().expect("there is a warning");
    assert!(warning.contains("can't be saved to"), "{warning}");
    assert!(warning.contains("No space left on device"), "{warning}");

    fs::remove_file(filler).expect("file removed");
    let daemon = Daemon::start_in(daemon.stop());
    let listed = daemon.connect().send(&json!(["watch-list"]));
    assert_eq!(listed["roots"], json!([*root]), "the daemon saves when it exits");
}
