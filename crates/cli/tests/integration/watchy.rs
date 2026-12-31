// SPDX-License-Identifier: MPL-2.0

mod command_lines;
mod daemon;
mod output;
mod stop;
mod style;

use crate::harness::*;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::path::Path;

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
