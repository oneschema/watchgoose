// SPDX-License-Identifier: MPL-2.0

use crate::{harness::*, protocol::in_both_versions};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    io::{Read, Write},
    net::Shutdown,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
};
use tempfile::TempDir;

#[test]
fn a_trigger_runs_its_command_for_files_that_match() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let runs = CommandRuns::new();
    let root = temp_root();
    fs::create_dir(root.join("src")).expect("directory created");
    fs::write(root.join("src/a.c"), "123").expect("file written");
    fs::write(root.join("src/a.h"), "").expect("file written");
    watch(&mut client, &root);
    let script = "{ cat; pwd -P; echo \"$WATCHMAN_TRIGGER $*\"; } > \"$0\"";
    let trigger = json!({
        "name": "build",
        "expression": ["suffix", "c"],
        "relative_root": "src",
        "command": ["sh", "-c", script, runs.pipe, "first"],
        "append_files": true,
        "stdin": ["name", "size"],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let expected = format!(
        "[{{\"name\":\"a.c\",\"size\":3}}]\n{}\nbuild first a.c\n",
        root.join("src").display()
    );
    runs.wait_for(|output| output == expected);

    set_trigger(&mut client, &root, &trigger, "already_defined");
    fs::write(root.join("src/b.c"), "").expect("file written");
    runs.wait_for(|output| output.contains("\"b.c\""));
}

#[test]
fn files_arent_lost_if_a_command_cant_start() {
    let (daemon, mut client, root) = start_watching_files(&["a.txt"]);
    let runs = CommandRuns::new();
    let mut log = daemon.connect();
    log.send(&json!(["log-level", "error"]));
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "txt"],
        "command": ["sh", "-c", "echo \"$*\" > \"$0\"", runs.pipe],
        "append_files": true,
        "chdir": "later",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let line = wait_for_log(&mut log, "t failed: ");
    let expected = format!("can't run sh in {}", root.join("later").display());
    assert!(line.contains(&expected), "{line}");

    // <llm-prose>
    // Because the command hasn't received `a.txt` yet, any change in the root makes the
    // daemon retry it, even though `later` doesn't match the trigger's expression.
    // </llm-prose>
    fs::create_dir(root.join("later")).expect("directory created");
    runs.wait_for(|output| output == "a.txt\n");
}

#[test]
fn a_failed_start_says_when_the_next_one_is() {
    let (daemon, mut client, root) = start_watching_files(&["a.txt"]);
    let program = daemon.dir.path().join("program");
    // <llm-prose>
    // Keeping `file` open for writing prevents the program from starting.
    // </llm-prose>
    let mut file = fs::File::create(&program).expect("file created");
    file.write_all(b"#!/bin/sh\n").expect("file written");
    let mode = fs::Permissions::from_mode(0o755);
    fs::set_permissions(&program, mode).expect("mode set");
    let mut log = daemon.connect();
    log.send(&json!(["log-level", "error"]));
    let trigger = json!({"name": "t", "command": [program]});
    set_trigger(&mut client, &root, &trigger, "created");
    let line = wait_for_log(&mut log, "t failed: ");
    assert!(line.contains(&root.display().to_string()), "{line}");
    assert!(
        line.trim_end().ends_with("(os error 26). It is tried again in 1 s"),
        "{line}"
    );
}

#[test]
fn the_older_form_of_the_command_defines_the_same_kind_of_trigger() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let runs = CommandRuns::new();
    let root = temp_root();
    fs::write(root.join("a b.c"), "123").expect("file written");
    fs::write(root.join("a.h"), "").expect("file written");
    watch(&mut client, &root);
    let script = "{ cat; echo \"$WATCHMAN_TRIGGER: $*\"; } > \"$0\"";
    let command = json!(["sh", "-c", script, runs.pipe, "first"]);
    let mut request = json!(["trigger", root, "old", "*.c", "--"]);
    let words = command.as_array().expect("the command is a list");
    request.as_array_mut().expect("the request is a list").extend(words.iter().cloned());
    let answer = client.send(&request);
    assert_eq!(answer["disposition"], json!("created"), "{answer}");

    let definition = json!({
        "name": "old",
        "expression": ["anyof", ["match", "*.c", "wholename"]],
        "command": command,
        "append_files": true,
        "stdin": ["name", "exists", "new", "size", "mode"],
    });
    let triggers = client.send(&json!(["trigger-list", root]));
    assert_eq!(triggers["triggers"], json!([definition]));

    let mode =
        fs::metadata(root.join("a b.c")).expect("file exists").permissions().mode();
    let input = json!([{
        "name": "a b.c", "exists": true, "new": true, "size": 3, "mode": mode,
    }]);
    let output = runs.wait_for(|output| output.ends_with("old: first a b.c\n"));
    let json = output.lines().next().expect("the input is one line");
    let json: Value = serde_json::from_str(json).expect("the input is JSON");
    assert_eq!(json, input);
}

#[test]
fn a_command_is_told_what_happened() {
    let files = ["src/a.c", "src/b.c", "src/work/output"];
    let (daemon, mut client, root) = start_watching_files(&files);
    let runs = CommandRuns::new();
    let output_file = root.join("src/work/output");
    let longer = "something much longer than what the command prints";
    fs::write(&output_file, longer).expect("file written");
    let script = "echo \"$PWD\"; wc -l | tr -d ' '; printf '%s,%s,%s,%s,%s,%s' \
                  \"$WATCHMAN_SINCE\" \"$WATCHMAN_CLOCK\" \"$WATCHMAN_FILES_OVERFLOW\" \
                  \"$WATCHMAN_RELATIVE_ROOT\" \"$WATCHMAN_ROOT\" \"$WATCHMAN_SOCK\" > \"$0\"";
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "c"],
        "relative_root": "src",
        "command": ["sh", "-c", script, runs.pipe],
        "stdin": "NAME_PER_LINE",
        "max_files_stdin": 1,
        "chdir": "work",
        "stdout": ">output",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let first = runs.wait_for(|output| !output.is_empty());
    let first: Vec<&str> = first.split(',').collect();
    let relative_root = root.join("src").display().to_string();
    let [since, clock, overflow, env_relative_root, env_root, env_socket] = first[..]
    else {
        panic!("the command writes six values: {first:?}");
    };
    assert_eq!(since, "");
    assert_eq!(overflow, "true");
    assert_eq!(env_relative_root, relative_root);
    assert_eq!(env_root, root.display().to_string());
    assert_eq!(env_socket, socket(daemon.dir.path()).display().to_string());
    let output = fs::read_to_string(&output_file).expect("file read");
    assert_eq!(output, format!("{relative_root}/work\n1\n"));

    fs::write(root.join("src/c.c"), "").expect("file written");
    let second = runs.wait_for(|output| output.starts_with("c:"));
    let second: Vec<&str> = second.split(',').collect();
    assert_ne!(second[0], second[1]);
    assert_ne!(second[1], clock);
}

#[test]
fn a_command_can_trust_pwd() {
    let (_daemon, mut client, root) = start_watching_files(&["src/a.c", "src/work/b.c"]);
    let runs = CommandRuns::new();
    // <llm-prose>
    // We run `env` instead of a shell because most shells fix a wrong `PWD` on startup,
    // which would hide a mistake by the daemon.
    // </llm-prose>
    let trigger = json!({
        "name": "t",
        "relative_root": "src",
        "command": ["env"],
        "chdir": "../src/work",
        "stdout": format!(">{}", runs.pipe.display()),
    });
    set_trigger(&mut client, &root, &trigger, "created");
    let expected = format!("PWD={}", root.join("src/work").display());
    let env = runs.wait_for(|output| !output.is_empty());
    assert!(env.lines().any(|line| line == expected), "{env}");
}

#[test]
fn a_command_doesnt_get_the_repository_of_whoever_started_the_daemon() {
    let dir = TempDir::new().expect("directory created");
    let mut command = command(dir.path());
    command.env("GIT_DIR", "/somewhere/.git").env("UNKNOWN_TO_WATCHGOOSE", "1");
    let daemon = Daemon::start_with(dir, command);
    let mut client = daemon.connect();
    let root = watched_root(&mut client);
    fs::write(root.join("file"), "").expect("file written");
    let runs = CommandRuns::new();
    let stdout = format!(">{}", runs.pipe.display());
    let trigger = json!({"name": "t", "command": ["env"], "stdout": stdout});
    set_trigger(&mut client, &root, &trigger, "created");
    let env = runs.wait_for(|output| !output.is_empty());
    assert!(!env.contains("GIT_DIR="), "{env}");
    let inherited = env.lines().any(|line| line == "UNKNOWN_TO_WATCHGOOSE=1");
    assert!(inherited, "a daemon in the foreground keeps its environment: {env}");
}

#[test]
fn a_command_with_too_many_files_still_runs() {
    // <llm-prose>
    // With `append_files`, the daemon caps the command's arguments and environment at 200
    // KiB.
    // </llm-prose>
    let files: Vec<_> = (0..1500).map(|number| format!("{number:0>200}")).collect();
    let (_daemon, mut client, root) = start_watching_files(&files);
    let runs = CommandRuns::new();
    let script = "echo \"$WATCHMAN_FILES_OVERFLOW\" > \"$0\"";
    let trigger = json!({
        "name": "t", "command": ["sh", "-c", script, runs.pipe], "append_files": true,
    });
    set_trigger(&mut client, &root, &trigger, "created");
    assert_eq!(runs.wait_for(|output| !output.is_empty()), "true\n");
}

#[test]
fn a_trigger_waits_for_a_source_control_command() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"settle": 0}));
    let runs = CommandRuns::new();
    fs::create_dir(root.join(".hg")).expect("directory created");
    let lock = root.join(".hg/wlock");
    fs::write(&lock, "").expect("file written");
    client.query(&root, &json!({}));
    let trigger = json!({
        "name": "t",
        "command": ["sh", "-c", "cat > \"$0\"", runs.pipe],
        "stdin": "NAME_PER_LINE",
        "expression": ["allof", ["type", "f"], ["exists"]],
    });
    set_trigger(&mut client, &root, &trigger, "created");
    // <llm-prose>
    // The daemon notifies subscriptions and triggers together, so once the subscription
    // sees each file, the trigger has been told while `.hg/wlock` still exists.
    // </llm-prose>
    client.subscribe(&root, "s", &json!({"fields": ["name"], "defer_vcs": false}));
    for number in 0..5 {
        let name = number.to_string();
        fs::write(root.join(&name), "").expect("file written");
        client.wait_for_file(&name);
    }
    fs::remove_file(&lock).expect("file removed");
    // <llm-prose>
    // Because `exists` excludes deleted files, `.hg/wlock` can appear in the output only
    // if a run started while the lock existed.
    // </llm-prose>
    runs.wait_for(|output| {
        assert!(!output.contains(".hg/wlock"), "{output}");
        output.contains("4\n")
    });
}

// <llm-prose>
// Watchman ignores unknown fields, which means a misspelled `expression` would silently
// replace a trigger with one matching every file.
// </llm-prose>
#[test]
fn a_trigger_with_an_unknown_field_changes_nothing() {
    let (daemon, mut client, root) = start_watching_files(&["a.c", "b.h"]);
    let runs = CommandRuns::new();
    let trigger = json!({
        "name": "t",
        "expression": ["suffix", "c"],
        "command": ["sh", "-c", "{ echo \"since $WATCHMAN_SINCE\"; sort; } > \"$0\"", runs.pipe],
        "stdin": "NAME_PER_LINE",
    });
    set_trigger(&mut client, &root, &trigger, "created");
    runs.wait_for(|output| output == "since \na.c\n");
    for (name, field) in [("t", "expresion"), ("t", "glob"), ("new", "expresion")] {
        let mistaken = json!({"name": name, "command": ["true"], field: ["suffix", "c"]});
        let request = json!(["trigger", *root, mistaken]);
        let expected = format!(
            "watchman::CommandValidationError: failed to validate command: unknown trigger \
             field `{field}`. Use `expression` to select files. The trigger hasn't changed"
        );
        assert_eq!(client.send(&request)["error"], json!(expected));
        for request in in_both_versions(&request) {
            let mut stream = daemon.connect().stream.into_inner();
            stream.write_all(&request).expect("request sent");
            stream.shutdown(Shutdown::Write).expect("the daemon is connected");
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).expect("the daemon answers");
            let answer = String::from_utf8_lossy(&answer);
            assert!(answer.contains(&expected), "{answer:?}");
        }
    }
    let list = json!(["trigger-list", *root]);
    assert_eq!(client.send(&list)["triggers"], json!([trigger]));
    fs::write(root.join("c.c"), "").expect("file written");
    runs.wait_for(|output| output.starts_with("since c:") && output.ends_with("\nc.c\n"));
    let daemon = Daemon::start_in(daemon.stop());
    assert_eq!(daemon.connect().send(&list)["triggers"], json!([trigger]));
}

#[test]
fn only_json_input_lacks_names_that_arent_utf8() {
    let (_daemon, mut client, root) = start_watching();
    fs::write(root.join("a"), "").expect("file written");
    fs::write(root.join(OsStr::from_bytes(b"\xff")), "").expect("file written");
    client.query(&root, &json!({}));
    let one = "1 file whose name isn't UTF-8 was left out, because JSON has no way to represent it. Clients \
               that use BSER get it";
    // <llm-prose>
    // We pipe stdin through `od` because the test reads the pipe as UTF-8.
    // </llm-prose>
    let script = "{ od -An -c; echo \"$#: $WATCHGOOSE_WARNING\"; } > \"$0\"";
    for (number, (expression, stdin, input, args, warning)) in [
        (json!(["true"]), json!(["name"]), "[\"a\"]\n", 2, one),
        (json!(["not", ["name", "a"]]), json!(["name", "size"]), "[]\n", 1, one),
        (json!(["true"]), json!("NAME_PER_LINE"), "377\na\n", 2, ""),
    ]
    .into_iter()
    .enumerate()
    {
        let runs = CommandRuns::new();
        let trigger = json!({
            "name": number.to_string(),
            "expression": expression,
            "command": ["sh", "-c", script, runs.pipe],
            "append_files": true,
            "stdin": stdin,
        });
        set_trigger(&mut client, &root, &trigger, "created");
        let output = runs.wait_for(|output| !output.is_empty());
        let (dump, rest) = output.split_at(output.find('\n').expect("a line") + 1);
        let dump = dump.split_whitespace().collect::<String>().replace("\\n", "\n");
        assert_eq!(dump, input);
        assert_eq!(rest, format!("{args}: {warning}\n"));
    }
}
