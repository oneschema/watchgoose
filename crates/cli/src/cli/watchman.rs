// SPDX-License-Identifier: MPL-2.0

use super::{
    DAEMON_LABEL,
    daemon::{DaemonOptions, run_daemon},
    launch::{Connection, LaunchError, Launcher, Location},
    print_help,
};
use crate::{
    bser,
    conversation::{BSER, Conversation, JSON},
    environment::{Environment, Limits},
    error::CommandError,
    events::EventSender,
    json::Style,
    logging::{LogOutput, Threshold, print_line},
    paths::Paths,
    pdu::{Encoding, Message, read_command, write_message},
    peer::{Client, ClientId, Peer},
    runtime::{self, Workers},
    session::{Host, Mode, Session, WATCHMAN_VERSION, response},
    system::bytes_of,
    value::Value,
};
use clap::{CommandFactory, FromArgMatches, Parser};
use std::{
    ffi::OsString,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};
use tracing::info_span;

const TOOL_LABEL: &str = "cli";

const COMMON_COMMANDS: &str = "\
Common commands:
  shutdown-server            Stop the daemon

The command `list-capabilities` lists every command, each with `cmd-` before its name.";

/// Watches files and tells you when they change, using Watchman's commands
#[derive(Debug, Parser)]
#[command(
    name = "watchman",
    no_binary_name = true,
    disable_version_flag = true,
    after_help = COMMON_COMMANDS
)]
struct Args {
    /// Show the version of Watchman that this is compatible with
    #[arg(short = 'v', long)]
    version: bool,

    /// Path to the daemon's socket
    #[arg(
        short = 'U',
        long = "sockname",
        visible_short_alias = 'u',
        visible_alias = "unix-listener-path",
        value_name = "PATH"
    )]
    socket: Option<PathBuf>,

    // <llm-prose>
    // Watchman's Python client passes this on every operating system even though only
    // Windows uses it, so we ignore it.
    // </llm-prose>
    #[arg(long, value_name = "PATH", hide = true)]
    named_pipe_path: Option<OsString>,

    #[command(flatten)]
    daemon: DaemonOptions,

    #[arg(long, value_name = "DIR", hide = true)]
    test_state_dir: Option<PathBuf>,

    /// Keep printing messages from the daemon, for example from a subscription
    #[arg(short = 'p', long)]
    persistent: bool,

    /// Read one command from stdin, as JSON or BSER
    #[arg(short = 'j', long)]
    json_command: bool,

    /// How to print messages: json, bser or bser-v2
    #[arg(long, value_name = "ENCODING", value_parser = parse_encoding)]
    output_encoding: Option<Encoding>,

    /// How to talk to the daemon: json, bser or bser-v2
    #[arg(long, value_name = "ENCODING", value_parser = parse_encoding)]
    server_encoding: Option<Encoding>,

    /// Run the daemon in this process
    #[arg(short = 'f', long)]
    foreground: bool,

    /// Print indented JSON, even if stdout isn't a terminal
    #[arg(long, overrides_with = "no_pretty")]
    pretty: bool,

    /// Print each JSON message on one line
    #[arg(long, overrides_with = "pretty")]
    no_pretty: bool,

    /// Fail if the daemon isn't running, instead of running the command without it
    #[arg(long)]
    no_local: bool,

    /// The command to run, followed by its arguments
    #[arg(value_name = "COMMAND")]
    command: Vec<OsString>,
}

impl Args {
    fn parse_as(name: &str, args: &[OsString]) -> Result<Self, clap::Error> {
        let usage = format!("{name} [OPTIONS] [COMMAND]...");
        let mut command = Self::command().override_usage(usage);
        let matches = command.try_get_matches_from_mut(args)?;
        Self::from_arg_matches(&matches)
    }

    fn location(&self) -> Location {
        Location {
            socket: self.socket.clone(),
            test_state_dir: self.test_state_dir.clone(),
        }
    }
}

fn parse_encoding(name: &str) -> Result<Encoding, String> {
    match name {
        "json" => Ok(Encoding::Json(Style::Compact)),
        "bser" => Ok(Encoding::Bser(bser::Version::V1)),
        "bser-v2" => Ok(BSER),
        _ => Err("use one of json, bser or bser-v2".to_owned()),
    }
}

pub fn main(name: &str, args: &[OsString]) -> ExitCode {
    let args = match Args::parse_as(name, args) {
        Ok(args) => args,
        Err(error) => {
            if error.use_stderr() {
                let _ = error.print();
                return ExitCode::FAILURE;
            }
            let printed = print_help(&error);
            return finish(
                TOOL_LABEL,
                printed.map_err(|error| CliError::Failed(cant_write(&error))),
            );
        }
    };
    let (label, result) = if args.version {
        let written = writeln!(io::stdout(), "{WATCHMAN_VERSION}");
        (TOOL_LABEL, written.map_err(|error| CliError::Failed(cant_write(&error))))
    } else if args.foreground {
        let result = run_daemon(&args.location(), &args.daemon);
        (DAEMON_LABEL, result.map_err(CliError::Failed))
    } else {
        (TOOL_LABEL, run_client(args))
    };
    finish(label, result)
}

fn finish(label: &str, result: Result<(), CliError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::AlreadyPrinted) => ExitCode::FAILURE,
        Err(CliError::Failed(message)) => {
            // <llm-prose>
            // Using `error!` would hide the failure when `--log-level=0` is set.
            // </llm-prose>
            print_line(label, &message);
            ExitCode::FAILURE
        }
    }
}

enum CliError {
    AlreadyPrinted,
    Failed(String),
}

impl From<String> for CliError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<LaunchError> for CliError {
    fn from(error: LaunchError) -> Self {
        Self::Failed(match error {
            LaunchError::CannotConnect { socket, error, reason } => {
                let socket = socket.display();
                let reason = reason.map(|reason| format!("\n{reason}"));
                let reason = reason.unwrap_or_default();
                format!("unable to talk to your watchman on {socket}! ({error}){reason}")
            }
            LaunchError::Failed(message) => message,
        })
    }
}

fn run_client(args: Args) -> Result<(), CliError> {
    LogOutput::install(Threshold::Errors);
    let _span = info_span!("cli", label = %TOOL_LABEL).entered();
    let message = read_request(&args)?;
    let sent_bser = message.as_ref().and_then(|message| match message.encoding {
        Encoding::Json(_) => None,
        Encoding::Bser(_) => Some(message.encoding),
    });
    let is_pretty =
        if args.no_pretty { false } else { args.pretty || io::stdout().is_terminal() };
    let output = Output {
        encoding: args.output_encoding.or(sent_bser).unwrap_or(Encoding::Json(
            if is_pretty { Style::Pretty } else { Style::Compact },
        )),
        is_persistent: args.persistent,
        command: message.as_ref().and_then(command_name).unwrap_or_default(),
    };
    // <llm-prose>
    // We talk JSON to the daemon when printing JSON so the daemon can omit only
    // individual non-UTF-8 file names. Converting a BSER answer here would force us to
    // drop the whole `files` field.
    // </llm-prose>
    let server_encoding =
        args.server_encoding.or(sent_bser).unwrap_or(match output.encoding {
            Encoding::Json(_) => JSON,
            Encoding::Bser(_) => Encoding::Bser(bser::Version::V1),
        });
    let checked = match &message {
        Some(Message { duplicate_key: Some(key), .. }) => {
            Err(CommandError::duplicate_key(key))
        }
        Some(_) | None => Ok(()),
    };
    if let Err(error) = checked {
        return output.refuse(&error);
    }
    let request = message.map(|message| message.value);

    let launcher = Launcher::new(args.location(), args.daemon.clone())?;
    let stream = match launcher.connect()? {
        Connection::Running(stream) => stream,
        Connection::NotRunning(error) if args.no_local => {
            return Err(launcher.cannot_connect(error, None).into());
        }
        Connection::NotRunning(_) => {
            return run_without_daemon(launcher.paths, request, &output);
        }
    };
    let mut conversation = Conversation::new(&stream);
    match request {
        Some(request) => {
            Ok(output.converse(&mut conversation, &request, server_encoding)?)
        }
        None => Ok(()),
    }
}

fn read_request(args: &Args) -> Result<Option<Message>, String> {
    if args.json_command {
        let message = read_command(io::stdin().lock());
        return message
            .map(Some)
            .map_err(|error| format!("failed to parse command from stdin: {error}"));
    }
    if args.command.is_empty() {
        return Ok(None);
    }
    let words = args.command.iter().map(|word| {
        let bytes = bytes_of(word).into_owned();
        String::from_utf8(bytes)
            .map_or_else(|error| Value::Bytes(error.into_bytes()), Value::Text)
    });
    let value = Value::Array(words.collect());
    Ok(Some(Message { value, duplicate_key: None, encoding: JSON }))
}

fn command_name(request: &Message) -> Option<String> {
    request.value.as_array()?.first()?.as_str().map(str::to_owned)
}

struct Output {
    encoding: Encoding,
    is_persistent: bool,
    command: String,
}

impl Output {
    fn converse(
        &self,
        conversation: &mut Conversation<'_>,
        request: &Value,
        encoding: Encoding,
    ) -> Result<(), String> {
        let mut message = conversation.exchange(request, encoding)?;
        loop {
            self.print(&message)?;
            if !self.is_persistent {
                return Ok(());
            }
            message = conversation.receive()?;
        }
    }

    // <llm-prose>
    /// We bypass `print` because it formats pretty `version` answers as text, dropping
    /// `cli_validated`.
    // </llm-prose>
    fn refuse(&self, error: &CommandError) -> Result<(), CliError> {
        let mut message = response([("error", Value::Text(error.to_string()))]);
        message.insert("cli_validated".to_owned(), Value::Bool(true));
        write_message(&mut io::stdout(), &Value::Object(message), self.encoding)
            .map_err(|error| cant_write(&error))?;
        Err(CliError::AlreadyPrinted)
    }

    fn print(&self, message: &Value) -> Result<(), String> {
        let mut stdout = io::stdout().lock();
        let result = match self.encoding {
            Encoding::Json(Style::Pretty) if self.command == "version" => {
                write_version(&mut stdout, message)
            }
            encoding @ (Encoding::Json(_) | Encoding::Bser(_)) => {
                write_message(&mut stdout, message, encoding)
            }
        };
        result.map_err(|error| cant_write(&error))
    }
}

fn cant_write(error: &io::Error) -> String {
    format!("can't write to stdout: {error}")
}

fn write_version<W: Write>(out: &mut W, message: &Value) -> io::Result<()> {
    for key in ["error", "version", "buildinfo"] {
        if let Some(text) = message.get(key).and_then(Value::as_str) {
            writeln!(out, "{key}: {text}")?;
        }
    }
    Ok(())
}

fn run_without_daemon(
    paths: Paths,
    request: Option<Value>,
    output: &Output,
) -> Result<(), CliError> {
    let Some(request) = request else {
        return Err(CliError::Failed("the daemon isn't running".to_owned()));
    };
    let runtime = runtime::start(Workers::One)
        .map_err(|error| format!("can't start the Tokio runtime: {error}"))?;
    let environment = Environment { socket: paths.socket, limits: Limits::default() };
    let environment = Arc::new(environment);
    let host = Host { environment, log: paths.log, mode: Mode::CommandLine };
    let peer = Peer { client: Client::Owner, pid: None };
    let mut session = Session::new(ClientId(0), host, peer, EventSender::new().0);
    let mut has_failed = false;
    for message in runtime.block_on(session.answer(&request)).into_messages() {
        has_failed |= message.contains_key("error");
        output.print(&Value::Object(message))?;
    }
    if has_failed { Err(CliError::AlreadyPrinted) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Command;

    #[test]
    fn the_help_only_names_commands_that_exist() {
        let named: Vec<&str> = COMMON_COMMANDS
            .lines()
            .filter_map(|line| line.strip_prefix("  ")?.split_whitespace().next())
            .collect();
        assert_eq!(named.len(), 1);
        for name in named {
            assert!(Command::find(name).is_some(), "{name}");
        }
    }
}
