// SPDX-License-Identifier: MPL-2.0

use super::{own_build, parse};
use crate::harness::{
    terminal::{in_terminal, terminal_tool, words},
    *,
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs::{self, File},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};
use watchy_types::version::ProtocolVersion;

#[test]
fn an_answer_that_cant_be_printed_is_an_error() {
    let dir = ToolDir::new();
    let of_watchman = ["--help", "--version", "version", "list-capabilities"];
    let of_watchman = of_watchman.map(|arg| {
        let mut command = command(dir.path());
        command.args(["--no-spawn", "--output-encoding=bser", arg]);
        command
    });
    let of_watchy = [
        &["--help"][..],
        &["help", "start"],
        &["start", "--help"],
        &["--version"],
        &["--version", "--json"],
        &["socket"],
        &["socket", "--json"],
    ];
    let of_watchy = of_watchy.map(|args| {
        let mut command = watchy(dir.path());
        command.args(args);
        command
    });
    for mut command in of_watchman.into_iter().chain(of_watchy) {
        let full = File::options().write(true).open("/dev/full").expect("file opened");
        let error = Outcome::of_failure(command.stdout(full), 1);
        assert!(error.contains("can't write to stdout: "), "{command:?}: {error}");
    }
}

#[test]
fn the_version_names_the_build() {
    let dir = ToolDir::new();
    let run = |args: &[&str]| Outcome::of_success(watchy(dir.path()).args(args));
    let text = run(&["version"]);
    assert!(text.starts_with(&format!("watchy {}", own_build())), "{text}");
    assert_eq!(run(&["--version"]), text);
    let json = run(&["version", "--json"]);
    assert_eq!(run(&["--version", "--json"]), json);
    let json: Value = parse(&json);
    let modified = fs::metadata(BINARY).expect("the program is there").mtime();
    let is_released = ProtocolVersion::LATEST.fingerprint().is_none();
    let modified = (!is_released).then_some(modified);
    assert_eq!(json["version"], json!(env!("CARGO_PKG_VERSION")));
    assert_eq!(json["program_modified"].get("secs"), modified.map(Value::from).as_ref());
}

#[test]
fn errors_have_colors_but_never_those_of_an_argument() {
    let dir = ToolDir::new();
    let run = |args: &[&str]| Outcome::of(watchy(dir.path()).args(args)).stderr;
    for args in
        [&["foo\u{1b}[31m"][..], &["start", "--no-pretty\u{1b}[31m"], &["version", "x"]]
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
    assert!(own.contains("watchy watchman watch-list") && !own.contains('`'), "{own}");
    let own = run(&["--socket=/s", "watch-list"]);
    assert!(own.contains("\n  watchy watchman --sockname /s watch-list\n"), "{own}");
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
    let colored = Outcome::of_success(&mut help(&["--color", "always", "help", "start"]));
    assert!(colored.contains('\u{1b}'), "{colored}");
}

#[test]
fn a_socket_that_json_cant_hold_is_an_error_before_a_daemon_starts() {
    let dir = ToolDir::new();
    let socket = dir.path().join(OsStr::from_bytes(b"odd\xff"));
    for command in ["socket", "start"] {
        let mut tool = watchy(dir.path());
        tool.arg("--socket").arg(&socket).args([command, "--json"]);
        let error: Value = parse(&Outcome::of_failure(&mut tool, 1));
        let error = error["error"].as_str().expect("there is an error");
        assert!(error.starts_with("the answer has a path that isn't UTF-8"), "{error}");
    }
    assert!(!socket.exists(), "no daemon was started for this");
}
