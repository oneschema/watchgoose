// SPDX-License-Identifier: MPL-2.0

mod command_lines;
mod daemon;
mod output;
mod service;
mod stop;
mod strange_daemons;
mod style;
mod watches;

use crate::harness::*;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    path::Path,
    process::{Child, Command},
};
use watchy_types::version::ProtocolVersion;

pub fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).expect("it is UTF-8")
}

pub fn parse<T: DeserializeOwned>(line: &str) -> T {
    assert_eq!(line.find('\n'), Some(line.len() - 1), "it is one line: {line}");
    serde_json::from_str(line).expect("it is valid JSON")
}

pub fn answer(dir: &Path, args: &[&str]) -> Value {
    parse(&Outcome::of_success(watchy(dir).arg("--json").args(args)))
}

pub fn error(dir: &Path, args: &[&str]) -> String {
    let answer: Value =
        parse(&Outcome::of_failure(watchy(dir).arg("--json").args(args), 1));
    answer["error"].as_str().expect("there is an error").to_owned()
}

pub fn start_in_foreground<F>(daemon: &mut Command, client: F) -> Child
where
    F: Fn() -> Command,
{
    let mut daemon = daemon.spawn().expect("daemon started");
    wait_until(RECEIVE_TIMEOUT, "the daemon answers", || {
        assert_eq!(daemon.try_wait().expect("it is a child"), None);
        Outcome::of(&mut client()).code == Some(0)
    });
    daemon
}

pub fn utf8(path: &Path) -> &str {
    path.to_str().expect("it is UTF-8")
}

pub fn own_build() -> String {
    let release = env!("CARGO_PKG_VERSION");
    match ProtocolVersion::LATEST.fingerprint() {
        Some(_) => format!("{release} (development build, program file modified 20"),
        None => release.to_owned(),
    }
}
