// SPDX-License-Identifier: MPL-2.0

use crate::harness::{
    mounts::{SEES_MOUNTS, run_with_mounts},
    *,
};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tempfile::TempDir;
use watchy::{Changes, EndReason, Error, Filter, Query, RelPath, SyncMode};

// <llm-prose>
/// A small directory on `proc`, whose type watchy doesn't know.
// </llm-prose>
const UNKNOWN_TYPE: &str = "/proc/sys/fs/inotify";

fn refused_root(root: &Path, file_system: &str) -> String {
    format!(
        "the file system of {} ({file_system}) doesn't report every change, so every query \
         would have to read the whole tree. To allow this, set full-crawls = \"allow\" in \
         watchy's config.toml and restart the daemon",
        root.display()
    )
}

fn daemon_with(setting: &str) -> Daemon {
    let dir = TempDir::new().expect("directory created");
    write_config(dir.path(), &format!("full-crawls = \"{setting}\""));
    Daemon::start_in(dir)
}

fn restart_with(daemon: Daemon, setting: &str) -> Daemon {
    let dir = daemon.stop();
    write_config(dir.path(), &format!("full-crawls = \"{setting}\""));
    Daemon::start_in(dir)
}

fn refused_nested(root: &Path) -> String {
    format!(
        "the file system of {root}/net (devpts) doesn't report every change, so every query \
         would have to read all of that directory. To leave it out, add \"net\" to ignore_dirs \
         in {root}/.watchmanconfig. To allow this, set full-crawls = \"allow-nested\" in \
         watchy's config.toml and restart the daemon",
        root = root.display()
    )
}

fn assert_refused(response: &Value, reason: &str) {
    let error = response["error"].as_str().unwrap_or_else(|| panic!("{response}"));
    assert!(error.ends_with(reason), "{error}");
}

fn ended(status: &Value, reason: &str) {
    assert_eq!(status["state"], json!({"ended": reason}), "{status}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_root_that_needs_full_crawls_is_refused() {
    let root = Path::new(UNKNOWN_TYPE);
    let refused = refused_root(root, "proc");
    for setting in ["refuse", "allow-nested"] {
        let daemon = daemon_with(setting);
        let mut client = daemon.connect();
        for command in ["watch", "watch-project"] {
            assert_refused(&client.send(&json!([command, root])), &refused);
        }
        let error = connected(&daemon).await.watch(root).await.expect_err("refused");
        let expected = Error::CantWatch {
            path: root.to_owned(),
            reason: refused.clone(),
            error: None,
        };
        assert_eq!(error, expected);
        let list = client.send(&json!(["watch-list"]));
        assert_eq!(list["roots"], json!([]), "{list}");
        let status = client.send(&json!(["root-status", root]));
        assert_eq!(status["state"], json!("not_watched"), "a new watch isn't saved");
    }

    let daemon = daemon_with("allow");
    let mut client = daemon.connect();
    for command in ["watch", "watch-project"] {
        let response = client.send(&json!([command, root]));
        assert_eq!(response["watch"], json!(root), "{response}");
    }
    let watched = connected(&daemon).await.watch(root).await.expect("it is allowed");
    let limit = RelPath::new(b"max_user_watches").expect("path is valid");
    let query = Query { filter: Filter::Below(limit.clone()), ..Query::default() };
    let result = watched.query(query).await.expect("it is allowed");
    let Changes::Fresh { files } = &result.changes else { panic!("{result:?}") };
    let paths: Vec<_> = files.iter().map(|file| &file.path).collect();
    assert_eq!(paths, [&limit]);
}

#[test]
fn a_refused_root_comes_back_with_its_triggers_once_it_is_allowed() {
    let root = Path::new(UNKNOWN_TYPE);
    let refused = refused_root(root, "proc");
    let daemon = daemon_with("allow");
    let mut client = daemon.connect();
    watch(&mut client, root);
    let trigger = json!({"name": "t", "command": ["true"]});
    set_trigger(&mut client, root, &trigger, "created");
    let list = json!(["trigger-list", root]);
    let triggers = client.send(&list)["triggers"].clone();
    drop(client);

    let daemon = restart_with(daemon, "refuse");
    let mut client = daemon.connect();
    assert_refused(&client.send(&list), "is not watched");
    assert_refused(&client.send(&json!(["watch", root])), &refused);
    ended(&client.send(&json!(["root-status", root])), &refused);
    drop(client);

    let daemon = restart_with(daemon, "allow");
    assert_eq!(daemon.connect().send(&list)["triggers"], triggers);
}

#[test]
fn doctor_explains_a_refused_root() {
    let daemon = daemon_with("allow");
    watch(&mut daemon.connect(), Path::new(UNKNOWN_TYPE));
    let daemon = restart_with(daemon, "refuse");
    let refused = refused_root(Path::new(UNKNOWN_TYPE), "proc");
    let doctor = watchy(daemon.dir.path()).args(["doctor", "--json"]).output();
    let report = String::from_utf8(doctor.expect("doctor ran").stdout);
    let report = report.expect("the report is UTF-8");
    let reason = serde_json::to_string(&refused).expect("it can be written");
    assert!(report.contains(reason.trim_matches('"')), "{report}");
}

// <llm-prose>
/// Runs `test` in a mount namespace, with a directory that has an empty directory `net`.
// </llm-prose>
fn with_root<F: FnOnce(&Path)>(name: &str, test: F) {
    if let Some(paths) = env::var_os(SEES_MOUNTS) {
        let paths: Vec<PathBuf> = env::split_paths(&paths).collect();
        return test(&paths[1]);
    }
    let root = temp_root();
    fs::create_dir(root.join("net")).expect("directory created");
    fs::write(root.join("file"), "").expect("file written");
    run_with_mounts(name, "true", Path::new("unused"), &root);
}

// <llm-prose>
/// `devpts` stands for a network drive, because a user can mount it without a server.
// </llm-prose>
fn mount_net(root: &Path) {
    let mut mount = Command::new("mount");
    mount.args(["-t", "devpts", "devpts"]).arg(root.join("net"));
    assert!(mount.status().expect("mount is installed").success());
}

#[test]
fn a_mount_below_the_root_needs_the_setting() {
    with_root("full_crawls::a_mount_below_the_root_needs_the_setting", |root| {
        mount_net(root);
        let daemon = daemon_with("refuse");
        let mut client = daemon.connect();
        for command in ["watch", "watch-project"] {
            assert_refused(&client.send(&json!([command, root])), &refused_nested(root));
        }
        drop(client);
        let mut daemon = daemon;
        for setting in ["allow-nested", "allow"] {
            daemon = restart_with(daemon, setting);
            let mut client = daemon.connect();
            watch(&mut client, root);
            let response = client.query(root, &json!({"fields": ["name"]}));
            assert_eq!(names(&response), set(&["file", "net", "net/ptmx"]), "{response}");
        }
        let net = root.join("net");
        watch(&mut daemon.connect(), &net);
        daemon = restart_with(daemon, "refuse");
        let mut client = daemon.connect();
        let query = client.send(&json!(["query", root, {"fields": ["name"]}]));
        assert_refused(&query, &refused_nested(root));
        ended(&client.send(&json!(["root-status", root])), &refused_nested(root));
        let config = root.join(".watchmanconfig");
        fs::write(config, r#"{"ignore_dirs": ["net"]}"#).expect("file written");
        watch(&mut client, root);
        let response = client.query(root, &json!({"fields": ["name"]}));
        assert_eq!(names(&response), set(&[".watchmanconfig", "file"]), "{response}");
        // <llm-prose>
        // `net` was a root of its own, so its status isn't that of the root above it.
        // </llm-prose>
        let status = client.send(&json!(["root-status", net]));
        ended(&status, &refused_root(&net, "devpts"));
    });
}

#[test]
fn a_mount_during_a_watch_ends_it_and_keeps_its_triggers() {
    let name = "full_crawls::a_mount_during_a_watch_ends_it_and_keeps_its_triggers";
    with_root(name, |root| {
        let daemon = daemon_with("refuse");
        let mut client = daemon.connect();
        watch(&mut client, root);
        let trigger = json!({"name": "t", "command": ["true"]});
        set_trigger(&mut client, root, &trigger, "created");
        let list = json!(["trigger-list", root]);
        let triggers = client.send(&list)["triggers"].clone();
        let mut subscriber = daemon.connect();
        subscriber.subscribe(root, "s", &json!({"fields": ["name"]}));
        mount_net(root);
        let canceled = subscriber.receive_until(|it| it["canceled"] == json!(true));
        assert_eq!(canceled["subscription"], json!("s"), "{canceled}");
        assert_eq!(canceled["reason"], json!(refused_nested(root)), "{canceled}");
        ended(&client.send(&json!(["root-status", root])), &refused_nested(root));
        assert_refused(&client.send(&json!(["watch", root])), &refused_nested(root));

        let mut unmount = Command::new("umount");
        unmount.arg(root.join("net"));
        assert!(unmount.status().expect("umount is installed").success());
        watch(&mut client, root);
        assert_eq!(client.send(&list)["triggers"], triggers);
    });
}

#[test]
fn a_lease_ends_with_the_reason() {
    with_root("full_crawls::a_lease_ends_with_the_reason", |root| {
        let daemon = daemon_with("refuse");
        let runtime = tokio::runtime::Runtime::new().expect("runtime created");
        runtime.block_on(async {
            let watchy = connected(&daemon).await;
            let expected = Error::WatchEnded {
                root: root.to_owned(),
                reason: EndReason::RefusedByDaemon { reason: refused_nested(root) },
            };
            let watched = watchy.watch(root).await.expect("nothing is mounted");
            watched.sync(SyncMode::Normal, None).await.expect("nothing is mounted");
            mount_net(root);
            let error = watched.query(Query::default()).await.expect_err("refused");
            assert_eq!(error, expected);
            let mut results = watched.subscribe(Query::default(), Duration::ZERO);
            assert_eq!(results.next().await.expect_err("refused"), expected);
            // <llm-prose>
            // `watch` doesn't wait until the tree is read, so the first query fails.
            // </llm-prose>
            let watched = watchy.watch(root).await.expect("the root is allowed");
            let error = watched.query(Query::default()).await.expect_err("refused");
            assert_eq!(error, expected);
        });
    });
}
