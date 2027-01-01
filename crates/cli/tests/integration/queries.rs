// SPDX-License-Identifier: MPL-2.0

use crate::harness::*;
use rustix::fs::{CWD, FileType, Mode, mknodat};
use serde::{Deserialize, de::IgnoredAny};
use serde_bser::bytestring::ByteString;
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File, FileTimes, Permissions},
    io::{BufRead, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        net::UnixListener,
    },
    path::Path,
    process::Stdio,
    time::{Duration, Instant, UNIX_EPOCH},
};

#[test]
fn a_pattern_that_backtracks_too_much_is_an_error() {
    let (_daemon, mut client, root) = start_watching();
    let query = json!({"expression": ["pcre", "(a+)+$"], "fields": ["name"]});
    let answer = client.send(&json!(["subscribe", root, "slow", query]));
    assert_eq!(answer["subscribe"], json!("slow"), "{answer}");
    assert_eq!(names(&client.receive()), set(&[]));

    // <llm-prose>
    // Matching 20 `a`s and a `b` exceeds the daemon's step limit but not PCRE2's default,
    // so this fails only if the daemon sets its own limit.
    // </llm-prose>
    fs::write(root.join("a".repeat(20) + "b"), "").expect("file written");
    let message = client.receive();
    assert_eq!(message["canceled"], json!(true), "{message}");
    assert_eq!(message["subscription"], json!("slow"));
    let error = message["error"].as_str().expect("there is an error");
    assert!(error.contains("`(a+)+$` failed"), "{error}");

    let answer = client.send(&json!(["query", root, query]));
    assert_eq!(answer["error"], message["error"], "{answer}");
}

#[test]
fn each_file_is_listed_once() {
    let (_daemon, mut client, root) = start_watching();
    fs::create_dir(root.join("src")).expect("directory created");
    fs::write(root.join("src/a.c"), "").expect("file written");
    let clock = client.send(&json!(["clock", root]))["clock"].clone();
    // <llm-prose>
    // With `path` or `glob`, `since` adds files changed after the clock instead of
    // excluding unchanged ones. Because the `clock` command doesn't wait for the daemon
    // to notice the write, that clock can be from before the daemon saw `src/a.c`, so
    // `src/a.c` can show up via `since` too.
    // </llm-prose>
    let mut query = json!({
        "expression": ["type", "f"],
        "path": ["src"],
        "glob": ["src/*.c", "**/a.*"],
        "fields": ["name"],
    });
    assert_eq!(client.query(&root, &query)["files"], json!(["src/a.c"]));
    query["since"] = clock;
    assert_eq!(client.query(&root, &query)["files"], json!(["src/a.c"]));
}

#[test]
fn the_root_itself_is_never_reported() {
    let (_daemon, mut client, root) = start_watching();
    fs::write(root.join("a.c"), "").expect("file written");
    let clock = client.query(&root, &json!({}))["clock"].clone();
    fs::set_permissions(&root.path, Permissions::from_mode(0o711)).expect("mode set");
    for query in [
        json!({}),
        json!({"since": clock}),
        json!({"expression": ["type", "d"]}),
        json!({"expression": ["type", "d"], "since": clock}),
        json!({"path": [""]}),
        json!({"glob": ["*", "**"]}),
        json!({"suffix": ""}),
    ] {
        let mut query = query;
        query["fields"] = json!(["name"]);
        let reported = names(&client.query(&root, &query));
        assert!(reported.is_subset(&set(&["a.c"])), "{query}: {reported:?}");
    }
}

#[test]
fn the_same_path_can_be_given_with_different_depths() {
    let (_daemon, mut client, root) = start_watching();
    fs::create_dir_all(root.join("a/b/c")).expect("directories created");
    let at = |depth: i64| json!({"path": "a", "depth": depth});
    for (paths, expected) in [
        (json!([at(0)]), set(&["a/b"])),
        (json!([at(1), at(0)]), set(&["a/b", "a/b/c"])),
        (json!([at(0), at(-1)]), set(&["a/b", "a/b/c"])),
        (json!([at(0), "a"]), set(&["a/b", "a/b/c"])),
    ] {
        let answer = client.query(&root, &json!({"path": paths, "fields": ["name"]}));
        assert_eq!(names(&answer), expected, "{paths}");
    }
}

// <llm-prose>
// Because jj asks only for names and looks at disk itself, it may have seen a file
// between queries.
// </llm-prose>
#[test]
fn files_that_come_and_go_are_reported_each_time() {
    let (_daemon, mut client, root) = start_watching();
    let known = root.join("known");
    fs::write(&known, "").expect("file written");
    let mut query = json!({"fields": ["name"]});
    query["since"] = client.query(&root, &query)["clock"].clone();
    fs::remove_file(&known).expect("file removed");
    query["since"] = client.query(&root, &query)["clock"].clone();
    for _ in 0..2 {
        for name in ["known", "new"] {
            fs::write(root.join(name), "").expect("file written");
            fs::remove_file(root.join(name)).expect("file removed");
        }
        let answer = client.query(&root, &query);
        assert_eq!(answer["is_fresh_instance"], json!(false), "{answer}");
        assert_eq!(names(&answer), set(&["known", "new"]));
        query["since"] = answer["clock"].clone();
    }
    assert_eq!(names(&client.query(&root, &query)), set(&[]));
}

// <llm-prose>
// Because the daemon never saw what was at `new`, it can't rule out `["type", "f"]`.
// </llm-prose>
#[test]
fn a_file_that_nobody_saw_has_unknown_fields() {
    let (_daemon, mut client, root) = start_watching();
    let clock = client.query(&root, &json!({}))["clock"].clone();
    fs::write(root.join("new"), "text").expect("file written");
    fs::remove_file(root.join("new")).expect("file removed");
    let query = json!({
        "since": clock,
        "expression": ["type", "f"],
        "fields": ["name", "exists", "size", "mode", "type"],
    });
    let expected = json!([{"name": "new", "exists": false, "size": null, "mode": null, "type": "?"}]);
    assert_eq!(client.query(&root, &query)["files"], expected);
}

#[test]
fn a_clock_from_before_a_requested_recrawl_still_works() {
    let (_daemon, mut client, root) = start_watching_files(&["changed", "removed"]);
    let first = client.query(&root, &json!({"since": "n:cursor"}));
    fs::write(root.join("changed"), "changed").expect("file written");
    fs::remove_file(root.join("removed")).expect("file removed");
    client.query(&root, &json!({}));
    let answer = client.send(&json!(["debug-recrawl", root]));
    assert_eq!(answer.get("error"), None, "{answer}");
    for since in [first["clock"].clone(), json!("n:cursor")] {
        let query = json!({"since": since, "fields": ["name", "exists"]});
        let answer = client.query(&root, &query);
        assert!(!is_fresh(&answer), "{answer}");
        let expected = existence(&[("changed", true), ("removed", false)]);
        assert_eq!(reported_existence(&answer), expected, "{since}");
    }

    let answer = client.query(&root, &json!({"since": "n:cursor"}));
    let clock = answer["clock"].as_str().expect("the clock is a string");
    let (_, tick) = clock.rsplit_once(':').expect("the clock has a tick");
    let tick: u64 = tick.parse().expect("the tick is a number");
    let shown = client.send(&json!(["debug-show-cursors", root]));
    let expected = json!({"version": answer["version"], "cursors": {"n:cursor": tick}});
    assert_eq!(shown, expected);
}

#[test]
fn a_project_can_turn_off_the_warning_about_recrawls() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    for is_suppressed in [false, true] {
        let config = json!({"suppress_recrawl_warnings": is_suppressed});
        let root = configured_root(&mut client, &config);
        client.send(&json!(["debug-recrawl", root]));
        let answer = client.query(&root, &json!({}));
        let warning = "Recrawled this watch 1 time, most recently because:\n\
                       debug-recrawl\n\
                       You don't have to do anything: a client asked for this with that \
                       command. This warning goes away when the daemon restarts\n";
        let expected = (!is_suppressed).then_some(warning);
        assert_eq!(answer["warning"].as_str(), expected);
    }
}

#[test]
fn a_project_can_limit_the_hashes_that_are_kept() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"content_hash_max_items": 2}));
    for name in ["a", "b", "c"] {
        fs::write(root.join(name), name).expect("file written");
    }
    client.query(&root, &json!({"fields": ["name", "content.sha1hex"]}));
    let stats = client.send(&json!(["debug-contenthash", root]));
    assert_eq!(stats["cacheStore"], json!(4), "{stats}");
    assert_eq!(stats["size"], json!(2), "{stats}");
}

#[test]
fn only_bser_clients_get_names_that_arent_utf8() {
    let (daemon, mut client, root) = start_watching();
    // <llm-prose>
    // We query after each write so every file gets its own tick, since files from one
    // sync share a tick with an unknown order.
    // </llm-prose>
    let names = [&b"\xff"[..], b"\xfe", "é".as_bytes()];
    for name in names {
        fs::write(root.join(OsStr::from_bytes(name)), "").expect("file written");
        client.query(&root, &json!({}));
    }
    let warning = "2 files whose names aren't UTF-8 were left out, because JSON has no way to represent them. \
                   Clients that use BSER get them";
    let query = json!({"fields": ["name"]});
    let answer = client.query(&root, &query);
    assert_eq!(answer["files"], json!(["é"]));
    assert_eq!(answer["warning"], json!(warning));

    let request = json!(["query", root, query]);
    let answer: BserFiles = daemon.connect().send_bser(&request);
    let latest_first = names.iter().rev().map(|name| ByteString::from(name.to_vec()));
    assert_eq!(answer, BserFiles { files: latest_first.collect(), warning: None });

    // <llm-prose>
    // Over BSER the daemon sends every name, so the tool has to omit the whole `files`
    // field when printing JSON.
    // </llm-prose>
    for (options, files, warning) in [
        (&[][..], json!(["é"]), warning),
        (
            &["--server-encoding=bser"],
            Value::Null,
            "The field `files` was left out, because it has a string that isn't UTF-8, and \
             JSON has no way to represent it. Clients that use BSER get it",
        ),
    ] {
        let mut tool = daemon.tool();
        let mut tool = tool
            .args(options)
            .arg("-j")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("command started");
        let mut stdin = tool.stdin.take().expect("stdin is a pipe");
        stdin.write_all(request.to_string().as_bytes()).expect("request sent");
        drop(stdin);
        let output = tool.wait_with_output().expect("command ran");
        let answer: Value =
            serde_json::from_slice(&output.stdout).expect("the answer is JSON");
        assert_eq!(answer["files"], files);
        assert_eq!(answer["warning"], json!(warning));
    }
}

#[test]
fn a_json_request_with_bytes_that_arent_utf8_is_refused() {
    let (daemon, _client, root) = start_watching();
    for (name, reason) in [
        (&br"\udcff"[..], "lone leading surrogate in hex escape"),
        (b"\xff", "invalid unicode code point"),
    ] {
        let head = json!(["query", root]).to_string();
        let head = head.strip_suffix(']').expect("the request is a list");
        let head = format!("{head},{{\"expression\":[\"name\",\"");
        let column = head.len() + name.len();
        let request = [head.as_bytes(), name, b"\"]}]\n"].concat();
        let mut client = daemon.connect();
        client.stream.get_mut().write_all(&request).expect("request sent");
        let error = client.receive()["error"].clone();
        let start = format!("invalid json: {reason} at line 1 column {column}");
        assert_eq!(error, json!(start));
        let end = client.stream.fill_buf().expect("the connection is closed");
        assert_eq!(end, b"");
    }
}

#[test]
fn the_tool_needs_bser_for_an_argument_that_isnt_utf8() {
    let (daemon, _client, root) = start_watching();
    let odd = root.join(OsStr::from_bytes(b"\xff"));
    fs::create_dir(&odd).expect("directory created");
    let failed = daemon.tool().arg("watch").arg(&odd).output().expect("command ran");
    assert!(!failed.status.success(), "{}", failed.status);
    let stderr = String::from_utf8(failed.stderr).expect("the message is UTF-8");
    let expected = "it has a string that isn't UTF-8, and JSON has no way to represent it. Use BSER \
                    instead, for example with --server-encoding=bser";
    assert!(stderr.contains(expected), "{stderr}");

    let mut tool = daemon.tool();
    let worked = output(tool.args(["--server-encoding=bser", "watch"]).arg(&odd));
    let answer: Value = serde_json::from_slice(&worked.stdout).expect("it is JSON");
    let warning = "The field `watch` was left out, because it has a string that isn't UTF-8, \
                   and JSON has no way to represent it. Clients that use BSER get it";
    assert_eq!(answer.get("watch"), None);
    assert_eq!(answer["warning"], json!(warning));
}

#[test]
fn a_root_whose_path_isnt_utf8_is_left_out_of_a_json_list() {
    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct Roots {
        roots: Vec<ByteString>,
        warning: Option<String>,
    }

    let (daemon, mut client, root) = start_watching();
    let odd = root.join(OsStr::from_bytes(b"\xff"));
    fs::create_dir(&odd).expect("directory created");
    let bytes = |path: &Path| ByteString::from(path.as_os_str().as_bytes().to_vec());
    let mut bser = daemon.connect();
    let _: IgnoredAny = bser.send_bser(&("watch", bytes(&odd)));

    let warning = "1 root whose path isn't UTF-8 was left out, because JSON has no way to represent it. \
                   Clients that use BSER get it";
    let answer = client.send(&json!(["watch-list"]));
    assert_eq!(answer["roots"], json!([root]));
    assert_eq!(answer["warning"], json!(warning));
    let roots: Roots = bser.send_bser(&("watch-list",));
    assert_eq!(roots, Roots { roots: vec![bytes(&root), bytes(&odd)], warning: None });

    let answer = client.send(&json!(["watch-del-all"]));
    assert_eq!(answer["roots"], json!([root]));
    assert_eq!(answer["warning"], json!(warning));
    assert_eq!(client.send(&json!(["watch-list"]))["roots"], json!([]));
}

#[test]
fn queries_can_choose_files_in_different_ways() {
    let (_daemon, mut client, root) = start_watching();
    fs::create_dir_all(root.join("src/lib/deep")).expect("directories created");
    for name in ["src/a.c", "src/lib/b.c", "src/lib/deep/c.c", ".hidden"] {
        fs::write(root.join(name), "").expect("file written");
    }
    for (query, expected) in [
        (json!({"path": ["src/a.c"]}), set(&["src/a.c"])),
        (json!({"glob": ["SRC/*.C"], "case_sensitive": false}), set(&["src/a.c"])),
        // <llm-prose>
        // By default, queries follow the volume's case sensitivity, which ignores case on
        // most Macs, so we set `case_sensitive: true` to match nothing everywhere.
        // </llm-prose>
        (json!({"glob": ["SRC/*.C"], "case_sensitive": true}), set(&[])),
        (json!({"glob": ["*"]}), set(&["src"])),
        (json!({"glob": ["*"], "glob_includedotfiles": true}), set(&["src", ".hidden"])),
        (
            json!({"suffix": ["C"], "relative_root": "src\\lib"}),
            set(&["b.c", "deep/c.c"]),
        ),
        (json!({"glob": ["lib/*.c"], "relative_root": "src"}), set(&["lib/b.c"])),
        (json!({"omit_changed_files": true}), set(&[])),
        (json!({"empty_on_fresh_instance": true, "since": "c:0:0"}), set(&[])),
    ] {
        let mut query = query;
        query["fields"] = json!(["name"]);
        let answer = client.query(&root, &query);
        assert!(is_fresh(&answer), "{query}");
        assert_eq!(names(&answer), expected, "{query}");
    }
}

#[test]
fn types_can_be_queried_and_reported() {
    let (_daemon, mut client, root) = start_watching();
    mknodat(CWD, root.join("fifo"), FileType::Fifo, Mode::RUSR, 0).expect("pipe created");
    let _socket = UnixListener::bind(root.join("socket")).expect("socket created");
    fs::write(root.join("file"), "").expect("file written");
    for (letter, name) in [("p", "fifo"), ("s", "socket"), ("f", "file")] {
        let query = json!({"expression": ["type", letter], "fields": ["name", "type"]});
        let answer = client.query(&root, &query);
        assert_eq!(answer["files"], json!([{"name": name, "type": letter}]));
    }
}

#[test]
fn times_can_be_queried() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = temp_root();
    let file = File::create(root.join("file")).expect("file created");
    let old = UNIX_EPOCH + Duration::new(1_000, 123_456_789);
    file.set_times(FileTimes::new().set_modified(old)).expect("time set");
    watch(&mut client, &root);
    // <llm-prose>
    // - `[1001, "ctime"]` matches because setting mtime makes the kernel update ctime to
    //   the current time.
    // - `c:1:2` is a clock from another watch, so every existing file counts as changed
    //   since it.
    // </llm-prose>
    for (since, matches) in [
        (json!([1000, "mtime"]), true),
        (json!([1001, "mtime"]), false),
        (json!([1001, "ctime"]), true),
        (json!(["c:1:2", "oclock"]), true),
    ] {
        let expression = json!(["since", since[0], since[1]]);
        let query = json!({"expression": expression, "fields": ["name"]});
        let expected = if matches { set(&["file"]) } else { set(&[]) };
        assert_eq!(names(&client.query(&root, &query)), expected, "{since}");
    }
}

#[test]
fn metadata_is_the_same_as_on_the_disk() {
    let (_daemon, mut client, root) = start_watching_files(&["file"]);
    let path = root.join("file");
    fs::hard_link(&path, root.join("link")).expect("link created");
    let file = File::options().write(true).open(&path).expect("file opened");
    file.set_len(3).expect("size set");
    let old = UNIX_EPOCH + Duration::new(1_000, 123_456_789);
    file.set_times(FileTimes::new().set_modified(old)).expect("time set");
    let stat = fs::metadata(&path).expect("the file is there");
    let ctime = stat.ctime();
    let nanos = stat.ctime_nsec();
    let expected = json!({
        "exists": true,
        "new": true,
        "size": 3,
        "mode": stat.mode(),
        "uid": stat.uid(),
        "gid": stat.gid(),
        "ino": stat.ino().cast_signed(),
        "dev": stat.dev().cast_signed(),
        "nlink": 2,
        "type": "f",
        "mtime": 1_000,
        "mtime_ms": 1_000_123,
        "mtime_us": 1_000_123_456,
        "mtime_ns": 1_000_123_456_789_i64,
        "mtime_f": 1_000.0 + 123_456_789.0 * 1e-9,
        "ctime": ctime,
        "ctime_ms": ctime * 1_000 + nanos / 1_000_000,
        "ctime_us": ctime * 1_000_000 + nanos / 1_000,
        "ctime_ns": ctime * 1_000_000_000 + nanos,
        "ctime_f": ctime as f64 + nanos as f64 * 1e-9,
    });
    let fields = expected.as_object().expect("it is an object").keys();
    let query = json!({"path": ["file"], "fields": fields.collect::<Vec<_>>()});
    // <llm-prose>
    // We use BSER because `serde_json` parses some floating-point numbers inexactly.
    // </llm-prose>
    let answer: Value = client.send_bser(&json!(["query", *root, query]));
    assert_eq!(answer["files"], json!([expected]));
}

#[test]
fn a_changed_file_isnt_new() {
    let (_daemon, mut client, root) = start_watching();
    let mut clock = client.query(&root, &json!({}))["clock"].clone();
    let mut write_and_query = |contents: &str| {
        fs::write(root.join("file"), contents).expect("file written");
        let fields = json!(["new", "cclock", "oclock"]);
        let answer = client.query(&root, &json!({"since": clock, "fields": fields}));
        clock = answer["clock"].clone();
        answer["files"].clone()
    };
    let created = write_and_query("");
    assert_eq!(created[0]["new"], json!(true), "{created}");
    let changed = write_and_query("changed");
    assert_eq!(changed[0]["new"], json!(false), "{changed}");
    assert_eq!(changed[0]["cclock"], created[0]["cclock"]);
    assert_ne!(changed[0]["oclock"], created[0]["oclock"]);
}

#[test]
fn settling_takes_the_requested_time() {
    let daemon = Daemon::start();
    let mut client = daemon.connect();
    let root = configured_root(&mut client, &json!({"settle": 700}));
    client.subscribe(&root, "s", &json!({"fields": ["name"]}));
    let written = Instant::now();
    fs::write(root.join("a"), "").expect("file written");
    client.wait_for_file("a");
    assert!(written.elapsed() >= Duration::from_millis(700));

    let mut client = daemon.connect();
    let written = Instant::now();
    fs::write(root.join("b"), "").expect("file written");
    client.query(&root, &json!({"settle_period": 600, "settle_timeout": 30_000}));
    assert!(written.elapsed() >= Duration::from_millis(600));

    let query = json!({"settle_period": 3_600_000, "settle_timeout": 100});
    let answer = client.send(&json!(["query", root, query]));
    assert_eq!(
        answer["error"],
        json!(
            "watchman::QueryExecError: query failed: waitForSettle: timed out waiting for \
             settle 3600000ms in 100ms"
        ),
    );
}

#[test]
fn names_that_the_daemon_remembers_have_a_limit() {
    let (_daemon, mut client, root) = start_watching();
    let mut name_with_len = |kind: &str, len: usize| {
        let name = format!("n:{}", "x".repeat(len - 2));
        client.send(&match kind {
            "cursor" => json!(["query", root, {"since": name}]),
            "state" => json!(["state-enter", root, name]),
            "trigger" => {
                let command = ["true"];
                json!(["trigger", root, {"name": name, "command": command}])
            }
            other => panic!("{other} is one of the kinds above"),
        })
    };
    for kind in ["cursor", "state", "trigger"] {
        let answer = name_with_len(kind, 4096);
        assert_eq!(answer.get("error"), None, "{answer}");
        let answer = name_with_len(kind, 4097);
        let error = answer["error"].as_str().expect("the name is too long");
        let expected = format!(
            "the name of a {kind} can have at most 4096 bytes, but this one has 4097"
        );
        assert!(error.ends_with(&expected), "{error}");
    }
}

#[test]
fn a_glob_needs_its_relative_root() {
    let (_daemon, mut client, root) = start_watching();
    let mut query = json!({"glob": ["*"], "relative_root": "gone", "fields": ["name"]});
    let answer = client.send(&json!(["query", root, query]));
    let error = answer["error"].as_str().expect("the directory doesn't exist");
    let expected =
        "glob_generator could not resolve gone, check your relative_root parameter!";
    assert!(error.ends_with(expected), "{error}");

    // <llm-prose>
    // With `since`, this succeeds because `gone` may have existed at that clock, and then
    // the client must hear its files were removed.
    // </llm-prose>
    query["since"] = client.query(&root, &json!({}))["clock"].clone();
    assert_eq!(client.query(&root, &query)["files"], json!([]));
}

#[test]
fn a_pattern_can_be_too_long() {
    let (_daemon, mut client, root) = start_watching();
    for (len, is_allowed) in [(65536, true), (65537, false)] {
        let pattern = "a".repeat(len);
        for request in [
            json!(["query", root, {"glob": [pattern]}]),
            json!(["query", root, {"expression": ["match", pattern]}]),
            json!(["query", root, {"expression": ["imatch", pattern, "wholename"]}]),
            json!(["find", root, pattern]),
        ] {
            let answer = client.send(&request);
            if is_allowed {
                assert_eq!(answer["files"], json!([]), "{answer}");
            } else {
                let error = answer["error"].as_str().expect("the pattern is too long");
                let expected =
                    "a pattern can have at most 65536 bytes, but this one has 65537";
                assert!(error.ends_with(expected), "{error}");
            }
        }
    }
}

#[test]
fn a_pattern_with_many_brackets_doesnt_end_the_daemon() {
    let (_daemon, mut client, root) = start_watching();
    fs::write(root.join("file"), "").expect("file written");
    let brackets = "[".repeat(1000);
    for request in [
        json!(["query", root, {"expression": ["match", brackets]}]),
        json!(["query", root, {"expression": ["imatch", brackets, "wholename"]}]),
        json!(["query", root, {"glob": [brackets]}]),
        json!(["find", root, brackets]),
    ] {
        let answer = client.send(&request);
        assert_eq!(answer["files"], json!([]), "{answer}");
    }
}
