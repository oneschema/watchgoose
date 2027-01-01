// SPDX-License-Identifier: MPL-2.0

use super::{answer, error, parse, utf8};
use crate::harness::{terminal::terminal_tool, *};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::Path,
    thread,
};

#[test]
fn a_directory_is_watched_once() {
    let dir = ToolDir::started();
    let root = temp_root();
    fs::create_dir_all(root.join("src")).expect("directories created");
    fs::create_dir_all(root.join("target/out")).expect("directories created");
    fs::write(root.join(".watchmanconfig"), r#"{"ignore_dirs": ["target"]}"#)
        .expect("file written");
    let watch = |path: &Path| answer(dir.path(), &["watch", utf8(path)]);
    let expected = |path: &Path, root: &Path, is_new: bool| json!({"path": path, "root": root, "is_new": is_new});
    let src = root.join("src");
    let ignored = root.join("target/out");
    assert_eq!(watch(&root), expected(&root, &root, true));
    assert_eq!(watch(&root), expected(&root, &root, false));
    assert_eq!(watch(&src), expected(&src, &root, false));
    assert_eq!(watch(&ignored), expected(&ignored, &ignored, true));
    let list = answer(dir.path(), &["list"]);
    assert_eq!(paths_in(&list), [json!(*root), json!(ignored)]);

    let of_src = error(dir.path(), &["unwatch", utf8(&src)]);
    let hint = format!("run `watchgoose unwatch {}`", root.path.display());
    assert!(of_src.contains(&hint), "{of_src}");
    let unwatch = |path: &Path| answer(dir.path(), &["unwatch", utf8(path)]);
    assert_eq!(unwatch(&ignored), json!({"root": ignored}));
    assert_eq!(unwatch(&root), json!({"root": *root}));
    let again = error(dir.path(), &["unwatch", utf8(&root)]);
    assert_eq!(again, format!("{} isn't watched", root.path.display()));
    assert_eq!(answer(dir.path(), &["list"]), json!({"roots": []}));
}

#[test]
fn an_ignored_directory_gets_its_own_watch_while_the_project_is_restored() {
    let daemon = Daemon::start();
    let root = temp_root();
    let ignored = root.join("target/out");
    fs::create_dir_all(&ignored).expect("directories created");
    fs::write(root.join(".watchmanconfig"), r#"{"ignore_dirs": ["target"]}"#)
        .expect("file written");
    watch(&mut daemon.connect(), &root);
    let dir = daemon.stop();
    make_stuck(&root);
    let daemon = Daemon::start_in(dir);
    let [answer] = watch_while_stuck(&daemon, &root, [&ignored]);
    let expected = json!({"path": ignored, "root": ignored, "is_new": true});
    assert_eq!(answer, expected);
}

#[test]
fn a_watch_is_only_new_for_one_of_several_tools() {
    let daemon = Daemon::start();
    let root = temp_root();
    make_stuck(&root);
    let answers = watch_while_stuck(&daemon, &root, [&*root; 4]);
    let new = answers.iter().filter(|answer| answer["is_new"] == json!(true)).count();
    assert_eq!(new, 1, "{answers:?}");
}

fn watch_while_stuck<const N: usize>(
    daemon: &Daemon,
    stuck: &Path,
    paths: [&Path; N],
) -> [Value; N] {
    let mut log = daemon.connect();
    log.send(&json!(["log-level", "debug"]));
    thread::scope(|scope| {
        let tools = paths.map(|path| {
            scope.spawn(|| answer(daemon.dir.path(), &["watch", utf8(path)]))
        });
        for _ in 0..N {
            wait_for_log(&mut log, "dispatch_command: watch\n");
        }
        let stuck = stuck.join(".watchgoose-test-stuck");
        let mut release =
            OpenOptions::new().write(true).open(&stuck).expect("FIFO opened");
        fs::remove_file(&stuck).expect("FIFO removed");
        release.write_all(&[0; 100]).expect("written");
        let answers = tools.map(|tool| tool.join().expect("the tool ends"));
        // <llm-prose>
        // Without a writer, opening the FIFO blocks. The daemon may have found it just before we
        // deleted it, and open it only now.
        // </llm-prose>
        drop(release);
        answers
    })
}

#[test]
fn the_innermost_watch_of_a_directory_is_named() {
    let (daemon, mut client, root) = start_watching_files(&["src/file"]);
    let src = root.join("src");
    watch(&mut client, &src);
    let answer = answer(daemon.dir.path(), &["watch", utf8(&src)]);
    assert_eq!(answer, json!({"path": src, "root": src, "is_new": false}));
}

#[test]
fn a_directory_that_is_watched_already_can_still_be_unsaved() {
    let dir = ToolDir::new();
    answer(dir.path(), &["start"]);
    let state = state_dir(dir.path()).join("state");
    fs::remove_file(&state).expect("file removed");
    fs::create_dir(&state).expect("directory created");
    let root = temp_root();
    let src = root.join("src");
    fs::create_dir(&src).expect("directory created");
    for (path, is_new) in [(&*root, true), (&*root, false), (&src, false)] {
        let mut watch = watchgoose(dir.path());
        let Outcome { stdout, stderr, .. } =
            Outcome::of(watch.args(["--json", "watch"]).arg(path));
        let expected = json!({"path": path, "root": *root, "is_new": is_new});
        assert_eq!(parse::<Value>(&stdout), expected);
        assert!(stderr.contains("can't be saved to"), "{stderr}");
    }

    fs::remove_dir(&state).expect("directory removed");
    let other = temp_root();
    answer(dir.path(), &["watch", utf8(&other)]);
    let again = Outcome::of(watchgoose(dir.path()).arg("watch").arg(&*root));
    assert_eq!((again.code, again.stderr.as_str()), (Some(0), ""), "it is saved now");
}

#[test]
fn a_directory_with_ignored_contents_gets_a_watch_of_its_own() {
    let dir = ToolDir::started();
    let root = temp_root();
    for name in [".git/refs", ".jj"] {
        fs::create_dir_all(root.join(name)).expect("directories created");
    }
    answer(dir.path(), &["watch", utf8(&root)]);
    for (name, is_new) in [(".git/refs", true), (".jj", true), (".git", false)] {
        let answer = answer(dir.path(), &["watch", utf8(&root.join(name))]);
        assert_eq!(answer["is_new"], json!(is_new), "{name}: {answer}");
    }
}

#[test]
fn unwatch_says_how_many_triggers_it_deleted() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let unwatch = || {
        let mut command = terminal_tool(daemon.dir.path());
        Outcome::of_success(command.arg("unwatch").arg(&*root))
    };
    client.send(&json!(["watch", *root]));
    for name in ["build", "test"] {
        client.send(&json!(["trigger", *root, {"name": name, "command": ["true"]}]));
    }
    let text = unwatch();
    assert!(text.ends_with("\n  Its 2 triggers were deleted.\n"), "{text}");
    client.send(&json!(["watch", *root]));
    let text = unwatch();
    assert!(text.ends_with("any more\n"), "{text}");
}

#[test]
fn the_current_directory_is_the_default() {
    let dir = ToolDir::started();
    let root = temp_root();
    let run = |args: &[&str]| -> Value {
        let mut command = watchgoose(dir.path());
        parse(&Outcome::of_success(command.current_dir(&*root).arg("--json").args(args)))
    };
    assert_eq!(run(&["watch"])["root"], json!(*root));
    assert_eq!(run(&["unwatch"])["root"], json!(*root));
}

#[test]
fn only_a_directory_can_be_watched() {
    let dir = ToolDir::new();
    let root = temp_root();
    let file = root.join("file");
    fs::write(&file, "").expect("file written");
    let of_file = error(dir.path(), &["watch", utf8(&file)]);
    assert_eq!(of_file, format!("{} isn't a directory", file.display()));
    let missing = error(dir.path(), &["watch", utf8(&root.join("missing"))]);
    assert!(missing.contains("No such file or directory"), "{missing}");
    assert!(!socket(dir.path()).exists(), "no daemon was started for this");
}

#[test]
fn a_path_that_isnt_utf8_only_works_without_json() {
    let daemon = Daemon::start();
    let root = temp_root();
    let odd = root.join(OsStr::from_bytes(b"odd\xff"));
    fs::create_dir(&odd).expect("directory created");
    let of_json = Outcome::of_failure(
        watchgoose(daemon.dir.path()).args(["--json", "watch"]).arg(&odd),
        1,
    );
    let of_json: Value = parse(&of_json);
    let expected = "the path isn't UTF-8, so `--json` can't be used with it";
    assert_eq!(of_json, json!({"error": expected}));
    let text = Outcome::of_success(watchgoose(daemon.dir.path()).arg("watch").arg(&odd));
    assert!(text.ends_with("/odd\\xff is watched now\n"), "{text}");
}
