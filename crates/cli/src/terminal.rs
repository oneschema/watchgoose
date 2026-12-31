// SPDX-License-Identifier: MPL-2.0

use crate::{
    conversions,
    display::{
        command_line::Shell,
        page::{Columns, Options},
        theme::{Styles, Symbols},
        time::Clock,
    },
    system::terminal_width,
};
use jiff::tz::TimeZone;
use std::{env, io::IsTerminal};
use watchy_types::paths::PathBytes;

const DEFAULT_WIDTH: usize = 80;

pub fn home() -> Option<PathBytes> {
    env::home_dir().as_deref().map(conversions::path)
}

pub fn display_options(shell: Shell<'_>, styles: Styles) -> Options<'_> {
    let symbols = if shows_unicode() { Symbols::UNICODE } else { Symbols::ASCII };
    let width = terminal_width().unwrap_or(DEFAULT_WIDTH);
    Options { styles, symbols, width: Columns(width), shell, clock: clock() }
}

pub fn clock() -> Clock {
    Clock { zone: TimeZone::try_system().unwrap_or(TimeZone::UTC) }
}

fn variable(name: &str) -> Option<String> {
    let value = env::var_os(name)?.to_string_lossy().into_owned();
    (!value.is_empty()).then_some(value)
}

pub fn supports_colors<T: IsTerminal>(stream: &T) -> bool {
    if !stream.is_terminal() || variable("NO_COLOR").is_some() {
        return false;
    }
    if cfg!(windows) {
        variable("WT_SESSION").is_some() || variable("TERM").is_some()
    } else {
        variable("TERM").is_some_and(|terminal| terminal != "dumb")
    }
}

fn shows_unicode() -> bool {
    if cfg!(windows) {
        return variable("WT_SESSION").is_some();
    }
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"].into_iter().find_map(variable);
    locale.is_some_and(|locale| {
        let locale = locale.to_ascii_lowercase();
        locale.contains("utf-8") || locale.contains("utf8")
    })
}
