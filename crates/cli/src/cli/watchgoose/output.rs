// SPDX-License-Identifier: MPL-2.0

use crate::{
    bser,
    cli::launch::LaunchError,
    conversation::JSON,
    display::{
        command_line::Shell, page::WriteText, printable::Printable, theme::Styles,
    },
    pdu::write_message,
    system::Warn,
    terminal,
    value::Value,
};
use clap::ColorChoice;
use owo_colors::{OwoColorize, Style};
use serde::Serialize;
use std::{
    io::{self, IsTerminal, Write},
    process::ExitCode,
};
use watchgoose_types::paths::PathBytes;

#[derive(Debug)]
pub enum Failure {
    Failed(String),
    Mistake(String),
    Usage { text: String, colored: String },
    NotRunning(String),
    ProblemsFound,
}

impl Failure {
    fn exit_code(&self) -> ExitCode {
        ExitCode::from(match self {
            Self::Failed(_) | Self::ProblemsFound => 1,
            Self::Mistake(_) | Self::Usage { .. } => 2,
            Self::NotRunning(_) => 3,
        })
    }

    pub fn message(&self) -> String {
        match self {
            Self::Failed(message)
            | Self::Mistake(message)
            | Self::NotRunning(message)
            | Self::Usage { text: message, colored: _ } => message.clone(),
            Self::ProblemsFound => "there are problems".to_owned(),
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<LaunchError> for Failure {
    fn from(error: LaunchError) -> Self {
        let message = error.to_string();
        match error {
            LaunchError::NotRunning { .. } => Self::NotRunning(message),
            LaunchError::CannotConnect { .. } | LaunchError::Failed(_) => {
                Self::Failed(message)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Json,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub format: Format,
    pub color: ColorChoice,
    pub socket: Option<PathBytes>,
    pub config_file: Option<PathBytes>,
}

impl Output {
    pub fn answer<T: Serialize>(
        &self,
        answer: &T,
        write: WriteText<T>,
    ) -> Result<(), Failure> {
        match self.format {
            Format::Text => self.text(answer, write),
            Format::Json => Self::json(answer),
        }
    }

    pub fn text<T>(&self, answer: &T, write: WriteText<T>) -> Result<(), Failure> {
        let text = self.render(&io::stdout(), answer, write);
        let mut stdout = io::stdout().lock();
        let printed = stdout.write_all(text.as_bytes()).and_then(|()| stdout.flush());
        printed.map_err(cannot_print)
    }

    pub fn json<T: Serialize>(answer: &T) -> Result<(), Failure> {
        let answer = bser::to_value(answer).map_err(|error| error.to_string())?;
        if !answer.is_utf8() {
            return Err(not_utf8());
        }
        write_message(&mut io::stdout().lock(), &answer, JSON).map_err(cannot_print)
    }

    pub fn fail(&self, failure: &Failure) -> ExitCode {
        let mut stderr = io::stderr().lock();
        let _ = match (self.format, failure) {
            (
                Format::Text,
                Failure::Failed(message)
                | Failure::Mistake(message)
                | Failure::NotRunning(message),
            ) => {
                let styles = self.styles(&stderr);
                writeln!(stderr, "{}", styled("error:", styles.problem, message, &styles))
            }
            (Format::Text, Failure::Usage { text, colored }) => {
                if self.shows_colors(&stderr) {
                    writeln!(stderr, "{colored}")
                } else {
                    writeln!(stderr, "error: {text}")
                }
            }
            (Format::Text | Format::Json, Failure::ProblemsFound) => Ok(()),
            (Format::Json, failure) => {
                let error = Value::object([("error", Value::Text(failure.message()))]);
                write_message(&mut stderr, &error, JSON)
            }
        };
        failure.exit_code()
    }

    pub fn warn(&self) -> Warn {
        match self.format {
            Format::Text if self.shows_colors(&io::stderr()) => |message| {
                print_warning(message, &Styles::colored());
            },
            Format::Text => |message| print_warning(message, &Styles::default()),
            Format::Json => |message| {
                let warning = Value::object([("warning", Value::text(message))]);
                let _ = write_message(&mut io::stderr(), &warning, JSON);
            },
        }
    }

    fn shows_colors<S: IsTerminal>(&self, stream: &S) -> bool {
        match self.color {
            ColorChoice::Always => true,
            ColorChoice::Auto => terminal::supports_colors(stream),
            ColorChoice::Never => false,
        }
    }

    fn styles<S: IsTerminal>(&self, stream: &S) -> Styles {
        if self.shows_colors(stream) { Styles::colored() } else { Styles::default() }
    }

    pub fn shell<'a>(&'a self, home: Option<&'a PathBytes>) -> Shell<'a> {
        let Self { format: _, color: _, socket, config_file } = self;
        Shell { socket: socket.as_ref(), config_file: config_file.as_ref(), home }
    }

    fn render<S: IsTerminal, T>(
        &self,
        stream: &S,
        answer: &T,
        write: WriteText<T>,
    ) -> String {
        let home = terminal::home();
        let options =
            terminal::display_options(self.shell(home.as_ref()), self.styles(stream));
        let mut text = String::new();
        write(&mut text, answer, &options).expect("a String accepts all writes");
        text
    }
}

fn harmless(message: &str) -> String {
    let mut text = String::with_capacity(message.len());
    for line in message.split_inclusive('\n') {
        let (line, end) = line.strip_suffix('\n').map_or((line, ""), |line| (line, "\n"));
        text.push_str(Printable::new(line).as_str());
        text.push_str(end);
    }
    text
}

fn print_warning(message: &str, styles: &Styles) {
    let warning = styled("warning:", styles.warning, message, styles);
    let _ = writeln!(io::stderr(), "{warning}");
}

fn styled(prefix: &str, style: Style, message: &str, styles: &Styles) -> String {
    format!("{} {}", prefix.style(style), styled_text(message, styles))
}

pub fn styled_text(message: &str, styles: &Styles) -> String {
    let message = harmless(message);
    if styles.command == Style::new() {
        return message;
    }
    let lines = message.split('\n').map(|line| {
        let command = line.trim_start();
        if line.starts_with("  ") && command.starts_with("watchgoose ") {
            let indent = &line[..line.len() - command.len()];
            return format!("{indent}{}", command.style(styles.command));
        }
        let mut text = String::new();
        let mut rest = line;
        while let Some((before, code, after)) = next_code(rest) {
            text.push_str(before);
            text.push_str(&code.style(styles.command).to_string());
            rest = after;
        }
        text + rest
    });
    lines.collect::<Vec<_>>().join("\n")
}

// <llm-prose>
/// File names can contain backticks, so we highlight only backtick spans at word
/// boundaries.
// </llm-prose>
fn next_code(text: &str) -> Option<(&str, &str, &str)> {
    let (before, rest) = text.split_once('`')?;
    let (code, after) = rest.split_once('`')?;
    let starts_word = before.is_empty() || before.ends_with([' ', '(']);
    let ends_word = !after.starts_with(|c: char| c.is_alphanumeric() || c == '`');
    (starts_word && ends_word && !code.is_empty()).then_some((before, code, after))
}

pub fn not_utf8() -> Failure {
    let error = "the response has a path that isn't UTF-8, and JSON has no way to represent it. Leave out `--json` \
                 to see it";
    Failure::Failed(error.to_owned())
}

pub fn cannot_print(error: io::Error) -> Failure {
    Failure::Failed(format!("can't write to stdout: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_backticks_become_colors() {
        let colors = Styles::colored();
        let show = |message| styled("error:", colors.problem, message, &colors);
        let command = |text: &str| text.style(colors.command).to_string();
        let error = "error:".style(colors.problem).to_string();
        for (message, expected) in [
            ("run `watchgoose list`.", format!("run {}.", command("watchgoose list"))),
            (
                "run:\n\n  watchgoose list",
                format!("run:\n\n  {}", command("watchgoose list")),
            ),
            ("/a`b is not `x`", "/a`b is not `x`".to_owned()),
            ("/a`b`c", "/a`b`c".to_owned()),
            ("\u{1b}[31m", r"\u{1b}[31m".to_owned()),
        ] {
            assert_eq!(show(message), format!("{error} {expected}"));
            let plain = Styles::default();
            let harmless = message.replace('\u{1b}', r"\u{1b}");
            let shown = styled("error:", plain.problem, message, &plain);
            assert_eq!(shown, format!("error: {harmless}"));
        }
    }
}
