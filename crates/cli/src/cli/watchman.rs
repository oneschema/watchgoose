// SPDX-License-Identifier: MPL-2.0

use super::{
    DAEMON_LABEL,
    daemon::{DaemonOptions, StartedBy, run_daemon},
    launch::{Connection, LaunchError, Launcher, Location, SiteSpawner},
    print_help,
};
use crate::{
    bser,
    caller::Caller,
    commands::{
        Command, resolve_path_argument,
        server::{ONLY_IF_SAVED, parse_only_if_saved},
    },
    conversation::{BSER, Conversation, JSON},
    environment::{Environment, Limits},
    error::CommandError,
    events::EventSender,
    json::Style,
    logging::{LogOutput, Threshold, print_line},
    paths::{DefaultFiles, Paths},
    pdu::{Encoding, Message, read_command, write_message},
    peer::{Client, ClientId, Peer},
    registry::Registry,
    runtime::{self, Workers},
    session::{Host, Mode, Session, WATCHMAN_VERSION, response},
    system::bytes_of,
    user_config::UserConfig,
    value::Value,
};
use clap::{CommandFactory, FromArgMatches, Parser};
use std::{
    env,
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
  watch-project <DIR>        Watch the project that contains a directory
  watch-list                 List the watched directories
  watch-del <DIR>            Stop watching a directory
  since <DIR> <CLOCK>        List what changed after a token from `clock`
  clock <DIR>                Print a token for this point in the watch's history
  shutdown-server            Stop the daemon

`watchy watchman list-capabilities` prints all capabilities, including the commands.
Each command appears with the prefix `cmd-`, which isn't part of its name.
watchy also has commands of its own. To see them, run `watchy --help`.";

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

    /// Path to your settings (default: ~/.config/watchy/config.toml)
    #[arg(long, value_name = "PATH")]
    config_file: Option<PathBuf>,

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

    /// If the daemon isn't running, don't start it. Try running the command without it, which fails
    /// for some commands
    #[arg(long)]
    no_spawn: bool,

    /// With --no-spawn, fail if the daemon isn't running, instead of running the command without it
    #[arg(long)]
    no_local: bool,

    /// Start the daemon directly, even if the config file sets a command to start it
    #[arg(short = 'S', long)]
    no_site_spawner: bool,

    #[arg(long, hide = true)]
    spawned: bool,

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
            config_file: self.config_file.clone(),
            test_state_dir: self.test_state_dir.clone(),
            default_files: DefaultFiles::OfUser,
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

pub fn runs_the_daemon(args: &[OsString]) -> bool {
    let mut options = args.iter().take_while(|arg| *arg != "--");
    match Args::parse_as("watchman", args) {
        Ok(args) => args.foreground && args.command.is_empty(),
        // <llm-prose>
        // When parsing fails, we let Watchman's parser report the mistake only if the
        // first argument is an option and `-f` or `--foreground` appears before any `--`.
        // In all other cases, `runs_the_daemon` returns false and watchy's parser handles
        // the arguments.
        // </llm-prose>
        Err(_) => {
            args.first().is_some_and(|arg| arg.as_encoded_bytes().starts_with(b"-"))
                && options.any(|arg| arg == "--foreground" || arg == "-f")
        }
    }
}

pub fn accepts(args: &[OsString]) -> bool {
    Args::parse_as("watchman", args).is_ok()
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
        let started_by = if args.spawned {
            StartedBy::CommandLineTool
        } else {
            StartedBy::SomethingElse
        };
        let result = run_daemon(&args.location(), &args.daemon, started_by);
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

fn warn(message: &str) {
    // <llm-prose>
    // `warn!` would print nothing because the client logs only errors.
    // </llm-prose>
    print_line(TOOL_LABEL, &format!("warning: {message}"));
}

fn run_client(args: Args) -> Result<(), CliError> {
    LogOutput::install(Threshold::Errors);
    let _span = info_span!("cli", label = %TOOL_LABEL).entered();
    let mut message = read_request(&args)?;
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
    let checked = match &mut message {
        Some(Message { duplicate_key: Some(key), .. }) => {
            Err(CommandError::duplicate_key(key))
        }
        Some(Message { value: Value::Array(words), .. })
            if output.command == "shutdown-server" =>
        {
            parse_only_if_saved(words)
        }
        Some(Message { value: Value::Array(words), .. }) if !words.is_empty() => {
            resolve_path_argument(words).map(|()| false)
        }
        Some(_) | None => Ok(false),
    };
    let only_if_saved = match checked {
        Ok(only_if_saved) => only_if_saved,
        Err(error) => return output.refuse(&error),
    };
    let request = message.map(|message| message.value);

    let site_spawner = if args.no_site_spawner {
        SiteSpawner::Ignored
    } else {
        SiteSpawner::AsConfigured
    };
    let launcher =
        Launcher::new(args.location(), args.daemon.clone(), site_spawner, warn)?;
    // <llm-prose>
    // Watchman honors `WATCHMAN_NO_SPAWN` like `--no-spawn`, and its tests set it so
    // commands can't start a daemon by mistake.
    // </llm-prose>
    let may_spawn = !args.no_spawn && env::var_os("WATCHMAN_NO_SPAWN").is_none();
    let stream = match launcher.connect()? {
        Connection::Running(stream) => stream,
        Connection::NotRunning(_)
            if Command::find(&output.command).is_some_and(Command::is_versioned) =>
        {
            let error = Value::text("the daemon isn't running");
            output.print(&Value::Object(response([("error", error)])))?;
            return Err(CliError::AlreadyPrinted);
        }
        Connection::NotRunning(_) if may_spawn => launcher.start()?.stream,
        Connection::NotRunning(error) if args.no_local => {
            return Err(launcher.cannot_connect(error, None).into());
        }
        Connection::NotRunning(_) => {
            return run_without_daemon(
                launcher.config?,
                launcher.paths,
                request,
                &output,
            );
        }
    };
    // <llm-prose>
    // `check` rejects a daemon in another container, and `shutdown-server` is how the
    // user stops one.
    // </llm-prose>
    if output.command != "shutdown-server" {
        launcher.check(&stream)?;
    }
    let mut conversation = Conversation::new(&stream);
    if only_if_saved
        && conversation.instance_id(server_encoding).map_err(String::from)?.is_none()
    {
        return output.refuse(&CommandError::failed(format!(
            "the program that listens on {} wasn't stopped. It doesn't know watchy's protocol, so \
             it would probably ignore '{ONLY_IF_SAVED}', and stop even if its watches aren't \
             saved. Check which program it is",
            launcher.paths.socket.display()
        )));
    }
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
    config: Arc<UserConfig>,
    paths: Paths,
    request: Option<Value>,
    output: &Output,
) -> Result<(), CliError> {
    let Some(request) = request else {
        return Err(CliError::Failed("the daemon isn't running".to_owned()));
    };
    let runtime = runtime::start(Workers::One)
        .map_err(|error| format!("can't start the Tokio runtime: {error}"))?;
    let environment = Environment::new(config, paths.socket, Limits::default());
    let environment = Arc::new(environment);
    let registry = Registry::start(environment.clone(), &runtime);
    let host = Host { environment, registry, log: paths.log, mode: Mode::CommandLine };
    let peer = Peer { client: Client::Owner, pid: None };
    let mut caller = Caller::internal();
    caller.accepted = output.encoding.accepted_strings();
    let mut session = Session::new(ClientId(0), host, peer, caller, EventSender::new().0);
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

    #[test]
    fn the_help_only_names_commands_that_exist() {
        let named: Vec<&str> = COMMON_COMMANDS
            .lines()
            .filter_map(|line| line.strip_prefix("  ")?.split_whitespace().next())
            .collect();
        assert_eq!(named.len(), 6);
        for name in named {
            assert!(Command::find(name).is_some(), "{name}");
        }
    }
}
