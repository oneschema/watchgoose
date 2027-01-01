// SPDX-License-Identifier: MPL-2.0

use super::{answer, own_build, parse, utf8};
use crate::harness::{
    terminal::{in_terminal, terminal_tool, words},
    *,
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};
use watchgoose_types::{
    daemon_status::DaemonStatus, path_status::PathStatus, root_status::RootStatus,
    version::ProtocolVersion,
};

#[test]
fn the_overview_is_about_the_current_directory() {
    let (daemon, _client, root) = start_watching_files(&["src/a"]);
    let elsewhere = temp_root();
    let overview = |directory: &Path, args: &[&str]| {
        let mut command = terminal_tool(daemon.dir.path());
        Outcome::of_success(command.current_dir(directory).args(args))
    };
    let of_root = overview(&root.join("src"), &[]);
    let headline = format!("✓ {} is up to date\n", root.path.display());
    assert!(of_root.starts_with(&headline), "{of_root}");
    let of_daemon = overview(&elsewhere, &[]);
    assert!(of_daemon.starts_with("✓ watchgoose "), "{of_daemon}");
    assert!(of_daemon.contains("run `watchgoose watch`"), "{of_daemon}");
    for text in [&of_root, &of_daemon] {
        assert!(text.contains("`watchgoose --help`"), "{text}");
    }
    let of_root: Value = parse(&overview(&root.join("src"), &["--json"]));
    assert_eq!(of_root["root_status"]["path"], json!(*root), "{of_root}");
    let of_daemon: Value = parse(&overview(&elsewhere, &["--json"]));
    let pid = json!(daemon.child.id());
    assert_eq!(of_daemon["daemon_status"]["process_id"], pid, "{of_daemon}");
    let list = answer(daemon.dir.path(), &["list"]);
    assert_eq!(paths_in(&list), [json!(*root)], "the overview watches nothing");
}

#[test]
fn the_overview_starts_no_daemon() {
    let dir = ToolDir::new();
    let text = Outcome::of_success(&mut terminal_tool(dir.path()));
    assert!(text.starts_with("• watchgoose isn't running\n"), "{text}");
    assert_eq!(answer(dir.path(), &[]), json!({"daemon_status": null}));
    assert!(!socket(dir.path()).exists());
}

#[test]
fn colors_and_symbols_depend_on_the_terminal() {
    let (daemon, _client, root) = start_watching();
    let root_status = || {
        let mut command = terminal_tool(daemon.dir.path());
        command.arg("root-status").arg(&*root);
        command
    };
    let path = root.path.display();
    let colored = format!("\u{1b}[1m{path}\u{1b}[0m \u{1b}[32;1mis up to date");
    let plain = format!("✓ {path} is up to date\n");
    let (_, text) = in_terminal(&mut root_status());
    assert!(text.contains(&colored), "{text}");
    let (_, text) = in_terminal(root_status().env("NO_COLOR", "1"));
    assert!(text.starts_with(&plain), "{text}");
    let (_, text) = in_terminal(root_status().arg("--color=never"));
    assert!(text.starts_with(&plain), "{text}");
    let (_, text) = in_terminal(root_status().env("LC_ALL", "C").env("TERM", "dumb"));
    assert!(text.starts_with('+') && text.is_ascii(), "{text}");
    let text = Outcome::of_success(&mut root_status());
    assert!(text.starts_with(&plain), "{text}");
    let text = Outcome::of_success(root_status().arg("--color=always"));
    assert!(text.contains(&colored), "{text}");
}

#[test]
fn an_answer_that_cant_be_printed_is_an_error() {
    let dir = ToolDir::new();
    let of_watchman = ["--help", "--version", "version", "list-capabilities"];
    let of_watchman = of_watchman.map(|arg| {
        let mut command = command(dir.path());
        command.args(["--no-spawn", "--output-encoding=bser", arg]);
        command
    });
    let of_watchgoose = [
        &["--help"][..],
        &["help", "watch"],
        &["watch", "--help"],
        &["--version"],
        &["--version", "--json"],
        &["socket"],
        &["socket", "--json"],
    ];
    let of_watchgoose = of_watchgoose.map(|args| {
        let mut command = watchgoose(dir.path());
        command.args(args);
        command
    });
    for mut command in of_watchman.into_iter().chain(of_watchgoose) {
        let full = File::options().write(true).open("/dev/full").expect("file opened");
        let error = Outcome::of_failure(command.stdout(full), 1);
        assert!(error.contains("can't write to stdout: "), "{command:?}: {error}");
    }
}

#[test]
fn the_version_names_the_build() {
    let dir = ToolDir::new();
    let run = |args: &[&str]| Outcome::of_success(watchgoose(dir.path()).args(args));
    let text = run(&["version"]);
    assert!(text.starts_with(&format!("watchgoose {}", own_build())), "{text}");
    assert_eq!(run(&["--version"]), text);
    let json = run(&["version", "--json"]);
    assert_eq!(run(&["--version", "--json"]), json);
    let json: Value = parse(&json);
    let modified = fs::metadata(BINARY).expect("the program is there").mtime();
    let is_released = ProtocolVersion::LATEST.fingerprint().is_none();
    let modified = (!is_released).then_some(modified);
    assert_eq!(json["version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(json["program_modified"].get("secs"), modified.map(Value::from).as_ref());

    let daemon = Daemon::start();
    let status = answer(daemon.dir.path(), &["daemon-status"]);
    assert_eq!(status["program_modified"], json["program_modified"], "{status}");
}

#[test]
fn errors_have_colors_but_never_those_of_an_argument() {
    let dir = ToolDir::new();
    let run = |args: &[&str]| Outcome::of(watchgoose(dir.path()).args(args)).stderr;
    for args in
        [&["foo\u{1b}[31m"][..], &["list", "--no-pretty\u{1b}[31m"], &["version", "x"]]
    {
        let plain = run(&[args, &["--color=never"]].concat());
        assert!(plain.starts_with("error: ") && !plain.contains('\u{1b}'), "{plain}");
        let colored = run(&[args, &["--color=always"]].concat());
        assert!(colored.contains('\u{1b}'), "{colored}");
        let same = words(&colored) == words(&plain);
        assert!(same, "only the style differs: {colored} {plain}");
        assert!(!args[0].contains('\u{1b}') || plain.contains(r"\u{1b}[31m"), "{plain}");
    }
    let own = run(&["watch-list", "--color=always"]);
    assert!(
        own.contains("watchgoose watchman watch-list") && !own.contains('`'),
        "{own}"
    );
    let own = run(&["--socket=/s", "watch-list"]);
    assert!(own.contains("\n  watchgoose watchman --sockname /s watch-list\n"), "{own}");
}

#[test]
fn help_has_the_colors_that_the_user_wants() {
    let dir = ToolDir::new();
    let help = |args: &[&str]| {
        let mut command = terminal_tool(dir.path());
        command.args(args);
        command
    };
    let (_, plain) = in_terminal(&mut help(&["--color=never", "--help"]));
    assert!(!plain.contains('\u{1b}'), "{plain}");
    let colored = Outcome::of_success(&mut help(&["--color", "always", "help", "watch"]));
    assert!(colored.contains('\u{1b}'), "{colored}");
}

#[test]
fn names_in_errors_and_warnings_cant_control_the_terminal() {
    let daemon = Daemon::start();
    let root = temp_root();
    let odd = root.join("x\u{1b}]0;owned\u{7}");
    fs::create_dir(&odd).expect("directory created");
    let error =
        Outcome::of_failure(watchgoose(daemon.dir.path()).arg("unwatch").arg(&odd), 1);
    assert!(error.contains(r"x\u{1b}]0;owned\u{7}"), "{error}");
    set_mode(&odd, 0);
    let watched = Outcome::of(watchgoose(daemon.dir.path()).arg("watch").arg(&*root));
    set_mode(&odd, 0o700);
    assert!(watched.stderr.contains(r"x\u{1b}]0;owned\u{7}"), "{}", watched.stderr);
    for printed in [&error, &watched.stderr] {
        assert!(!printed.contains(['\u{1b}', '\u{7}']), "{printed:?}");
    }
}

#[test]
fn hints_name_the_socket_and_the_settings_that_the_user_gave() {
    let dir = ToolDir::new();
    let socket = dir.path().join("my sock");
    let config = config_file(dir.path());
    let mut command = watchgoose(dir.path());
    command.arg("--socket").arg(&socket).arg("--config-file").arg(&config);
    let text = Outcome::of_success(&mut command);
    let start = |config: &str| {
        let socket = socket.display();
        format!("watchgoose --socket '{socket}' start --config-file {config}")
    };
    let shown = words(&text).join(" ");
    assert!(shown.contains(&start("~/.config/watchgoose/config.toml")), "{text}");
    let error = Outcome::of_failure(command.arg("list"), 3);
    let start = start(utf8(&config));
    let expected =
        format!("error: watchgoose isn't running. Run `{start}`, then try again\n");
    assert_eq!(error, expected);
}

#[test]
fn json_has_the_whole_status() {
    let (daemon, _client, root) = start_watching_files(&["src/a"]);
    let tool = |args: &[&str]| {
        let mut command = terminal_tool(daemon.dir.path());
        command.current_dir(root.join("src")).arg("--json").args(args);
        Outcome::of_success(&mut command)
    };
    let status: DaemonStatus = parse(&tool(&["daemon-status"]));
    assert_eq!(status.process_id.0, daemon.child.id());
    let path = |path: &Path| path.to_str().expect("it is UTF-8").to_owned();
    let status: RootStatus = parse(&tool(&["root-status"]));
    assert_eq!(status.path.0, path(&root).into_bytes());
    let status: PathStatus = parse(&tool(&["path-status", "a"]));
    assert_eq!(status.path.0, path(&root.join("src/a")).into_bytes());
    let answer: Value = parse(&tool(&["root-status"]));
    let fields: Vec<_> = answer.as_object().expect("it is an object").keys().collect();
    assert_eq!(fields, ["path", "state"], "nothing here is about the protocol");
}

#[test]
fn a_socket_that_json_cant_hold_is_an_error_before_a_daemon_starts() {
    let dir = ToolDir::new();
    let socket = dir.path().join(OsStr::from_bytes(b"odd\xff"));
    for command in ["socket", "start"] {
        let mut tool = watchgoose(dir.path());
        tool.arg("--socket").arg(&socket).args([command, "--json"]);
        let error: Value = parse(&Outcome::of_failure(&mut tool, 1));
        let error = error["error"].as_str().expect("there is an error");
        assert!(error.starts_with("the response has a path that isn't UTF-8"), "{error}");
    }
    assert!(!socket.exists(), "no daemon was started for this");
}

const NEEDS_DAEMON: [&[&str]; 6] = [
    &["watch"],
    &["unwatch"],
    &["list"],
    &["daemon-status"],
    &["root-status"],
    &["path-status", "/etc"],
];

#[test]
fn without_a_daemon_most_commands_fail_and_start_none() {
    let dir = ToolDir::new();
    let expected = "watchgoose isn't running. Run `watchgoose start`, then try again";
    for args in NEEDS_DAEMON {
        let text = Outcome::of_failure(terminal_tool(dir.path()).args(args), 3);
        assert_eq!(text, format!("error: {expected}\n"), "{args:?}");
        let mut command = terminal_tool(dir.path());
        let json: Value =
            parse(&Outcome::of_failure(command.arg("--json").args(args), 3));
        assert_eq!(json, json!({"error": expected}), "{args:?}");
        assert!(!socket(dir.path()).exists());
    }
}

#[test]
fn warnings_are_text_or_json() {
    let daemon = Daemon::start();
    write_config(daemon.dir.path(), "ignore_dirs = []");
    let warning = "the daemon that is running keeps its settings";
    let text = Outcome::of(watchgoose(daemon.dir.path()).arg("daemon-status"));
    assert_eq!(text.code, Some(0));
    assert!(text.stderr.starts_with(&format!("warning: {warning}")), "{}", text.stderr);
    let json =
        Outcome::of(watchgoose(daemon.dir.path()).args(["daemon-status", "--json"]));
    let json: Value = parse(&json.stderr);
    let json = json["warning"].as_str().expect("there is a warning");
    assert!(json.starts_with(warning), "{json}");
}

#[test]
fn status_isnt_a_command_and_the_error_names_the_right_one() {
    let dir = ToolDir::new();
    let error = Outcome::of_failure(watchgoose(dir.path()).args(["status", "--json"]), 2);
    let error: Value = parse(&error);
    let expected = "there is no command `status`. To see the status of this directory, run \
                    `watchgoose root-status`";
    assert_eq!(error, json!({"error": expected}));
}
