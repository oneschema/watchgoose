// SPDX-License-Identifier: MPL-2.0

use super::{
    build::build,
    page::{Lead, Options, Page, Text},
    printable::Printable,
    theme::Level,
};
use owo_colors::Style;
#[cfg(test)]
use schemars::JsonSchema;
use serde::Serialize;
use std::fmt;
use watchy_types::{paths::PathBytes, stat::Timestamp};

// <llm-prose>
/// Another version of the `watchy` library can run `watchy start --json` and
/// `watchy socket --json`, so both answers must keep `socket`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct StartAnswer {
    pub socket: PathBytes,
    pub is_new: Option<bool>,
}

pub fn write_start(
    out: &mut dyn fmt::Write,
    StartAnswer { socket, is_new }: &StartAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let styles = page.styles();
    let text = Text::new().words(styles.heading, "watchy");
    let text = match is_new {
        Some(true) | None => text.words(styles.fine, "is running now"),
        Some(false) => text.plain("is running already"),
    };
    page.line(page.marked(0, Level::Fine), &text)?;
    let socket = Text::new().plain("Its socket is").word(Style::new(), page.path(socket));
    page.line(Lead::indent(2), &socket)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct StopAnswer {
    pub was_running: bool,
}

pub fn write_stop(
    out: &mut dyn fmt::Write,
    StopAnswer { was_running }: &StopAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    let mut page = Page::new(out, options);
    let (level, text) = if *was_running {
        (Level::Fine, "has stopped")
    } else {
        (Level::Note, "wasn't running")
    };
    let headline = Text::new().words(page.styles().heading, "watchy").plain(text);
    page.line(page.marked(0, level), &headline)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct SocketAnswer {
    pub socket: PathBytes,
}

// <llm-prose>
/// Never shortens the path to `~`, so `$(watchy socket)` works in a shell.
// </llm-prose>
pub fn write_socket(
    out: &mut dyn fmt::Write,
    SocketAnswer { socket }: &SocketAnswer,
    _: &Options<'_>,
) -> fmt::Result {
    writeln!(out, "{}", Printable::path(socket, None).as_str())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(JsonSchema))]
pub struct VersionAnswer {
    pub version: String,
    pub program_modified: Option<Timestamp>,
}

pub fn write_version(
    out: &mut dyn fmt::Write,
    VersionAnswer { version, program_modified }: &VersionAnswer,
    options: &Options<'_>,
) -> fmt::Result {
    writeln!(out, "watchy {}", build(version, *program_modified, &options.clock))
}
