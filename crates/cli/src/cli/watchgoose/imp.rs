// SPDX-License-Identifier: MPL-2.0

use super::{
    commands::Tool,
    doctor::{self, DoctorOptions},
    install::{Action, InstallOptions},
    output::{Failure, Format, Output, cannot_print, styled_text},
    schema::SelfCommand,
};
use crate::{
    build::{VERSION, program_modified},
    cli::{
        daemon::{DaemonOptions, StartedBy, run_daemon},
        imp::print_help,
        launch::Location,
        watchman,
    },
    commands::Command as WatchmanCommand,
    conversions,
    display::{
        answers::{VersionAnswer, write_version},
        command_line::{Arg, Shell},
        printable::Printable,
        theme::Styles,
    },
    paths::DefaultFiles,
};
use clap::{
    ColorChoice, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum,
    builder::styling::{AnsiColor, Effects},
    error::{ContextKind, ContextValue, ErrorKind},
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::ExitCode,
};
use watchgoose_sys::absolute;
use watchgoose_types::paths::PathBytes;

const STYLES: clap::builder::Styles = clap::builder::Styles::styled()
    .header(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .usage(AnsiColor::Green.on_default().effects(Effects::BOLD))
    .literal(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .placeholder(AnsiColor::Cyan.on_default())
    .error(AnsiColor::Red.on_default().effects(Effects::BOLD))
    .valid(AnsiColor::Cyan.on_default().effects(Effects::BOLD))
    .invalid(AnsiColor::Yellow.on_default().effects(Effects::BOLD));

const AFTER_HELP: &str = "\
Without a command, `watchgoose` shows a short status of the current directory
or, if it isn't watched, of the daemon. Only `watchgoose install` and
`watchgoose start` start the daemon.
Human-readable output can change in any release, so scripts should use `--json`.
New fields can appear in the JSON, so ignore those that you don't know.

If a command stops responding, run `watchgoose doctor` in another terminal. It
checks whether the daemon responds within five seconds.

Exit codes:
  0  The command worked
  1  The command failed, or `doctor` has found a problem
  2  The command line has a mistake
  3  The daemon isn't running";

/// Watches directories and tells programs what changed in them
#[derive(Debug, Parser)]
#[command(
    name = "watchgoose",
    bin_name = "watchgoose",
    no_binary_name = true,
    version,
    after_help = AFTER_HELP,
    styles = STYLES
)]
struct Cli {
    #[command(flatten, next_help_heading = "Global options")]
    globals: Globals,

    #[command(subcommand)]
    command: Option<Command>,
}

const SOCKET_OPTIONS: [&str; 3] = ["--socket", "--sockname", "--unix-listener-path"];

#[derive(Debug, clap::Args)]
struct Globals {
    /// Print JSON
    #[arg(long, global = true)]
    json: bool,

    /// When to use colors
    #[arg(long, global = true, value_name = "WHEN", default_value = "auto")]
    color: ColorChoice,

    /// Path to the daemon's socket. A different path uses a separate daemon, with its own log
    /// and saved watches in `<PATH>.files`
    #[arg(
        long,
        global = true,
        aliases = ["sockname", "unix-listener-path"],
        value_name = "PATH"
    )]
    socket: Option<PathBuf>,

    /// Path to your settings (default: ~/.config/watchgoose/config.toml)
    #[arg(long, global = true, value_name = "PATH")]
    config_file: Option<PathBuf>,

    #[arg(long, global = true, value_name = "DIR", hide = true)]
    test_state_dir: Option<PathBuf>,
}

impl Globals {
    fn output(&self) -> Output {
        let format = if self.json { Format::Json } else { Format::Text };
        Output {
            format,
            color: self.color,
            socket: self.socket.as_deref().and_then(absolute_path),
            config_file: self.config_file.as_deref().and_then(absolute_path),
        }
    }

    fn location(self) -> Result<Location, String> {
        let Self { json: _, color: _, socket, config_file, test_state_dir } = self;
        let socket = socket.map(|socket| {
            absolute(&socket).map_err(|error| {
                format!("--socket={} can't be used: {error}", socket.display())
            })
        });
        Ok(Location {
            socket: socket.transpose()?,
            config_file,
            test_state_dir,
            default_files: DefaultFiles::OfSocket,
        })
    }
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Watch a directory
    Watch {
        /// The directory (default: the current directory)
        #[arg(value_name = "DIR", default_value = ".", hide_default_value = true)]
        directory: PathBuf,
    },

    /// Stop watching a directory, and delete its triggers
    Unwatch {
        /// The watched directory (default: the current directory)
        #[arg(value_name = "DIR", default_value = ".", hide_default_value = true)]
        directory: PathBuf,
    },

    /// List the watched directories
    List,

    /// Start watchgoose in the background, and say where its socket is
    ///
    /// If you ran `watchgoose install`, this starts the service. To start watchgoose in
    /// the foreground, pass in `--foreground`.
    #[command(mut_group("DaemonOptions", |options| options.requires("foreground")))]
    Start {
        /// Run the daemon in this process, for example for a service manager
        #[arg(long)]
        foreground: bool,

        #[command(flatten, next_help_heading = "Options for `--foreground`")]
        options: DaemonOptions,
    },

    /// Stop the daemon, and wait until it has ended
    Stop,

    /// Print the path of the daemon's socket
    Socket,

    /// Show the daemon, its limits and everything that it watches
    DaemonStatus,

    /// Show how watching a directory is going
    RootStatus {
        /// A path in the watched directory (default: the current directory)
        #[arg(default_value = ".", hide_default_value = true)]
        path: PathBuf,
    },

    /// Show what watchgoose knows about one path, and whether the operating system
    /// reports its changes
    PathStatus {
        /// The path, which doesn't have to exist
        path: PathBuf,
    },

    /// Find out why watchgoose may not work well, and how to fix it
    Doctor(DoctorOptions),

    /// Print the version of this program
    Version,

    #[cfg_attr(
        not(target_os = "illumos"),
        doc = "Install watchgoose as a service that starts when you log in, and as `watchman`"
    )]
    #[cfg_attr(
        target_os = "illumos",
        doc = "Install watchgoose as a service that starts when the system boots, and as `watchman`"
    )]
    ///
    /// Run this from your normal login shell. The service keeps that shell's PATH so that the
    /// daemon and your triggers find the same programs. It also keeps the environment variables
    /// that say where Git and jj's settings are. If you change PATH or those variables, or if you
    /// move watchgoose, run `watchgoose uninstall` and then `watchgoose install`.
    ///
    /// Programs made for Watchman look for `watchman` in PATH. If the directory containing
    #[cfg_attr(
        unix,
        doc = "`watchgoose` is in PATH, this command also creates `watchman` there, as a symlink to `watchgoose`."
    )]
    #[cfg_attr(
        windows,
        doc = "`watchgoose` is in PATH, this command also creates `watchman.exe` there, which starts `watchgoose`."
    )]
    /// It never replaces an existing file.
    Install(InstallOptions),

    /// Undo `watchgoose install`, but keep your settings, saved watches and triggers
    ///
    /// If you installed `watchman` with `--watchman-dir`, use the same option here.
    Uninstall(InstallOptions),

    #[cfg(windows)]
    #[command(hide = true)]
    Supervise,

    /// Print information that is built into watchgoose
    #[command(name = "self", subcommand)]
    Itself(SelfCommand),

    /// Use Watchman's command line, as in `watchgoose watchman watch-list`
    #[command(disable_help_flag = true, override_usage = "watchgoose watchman [ARGS]...")]
    Watchman {
        /// What you would write after `watchman`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<OsString>,
    },
}

pub fn main(args: &[OsString]) -> ExitCode {
    // <llm-prose>
    // Clap returns help as an error without the parsed `--color` value, so we extract it
    // ourselves.
    // </llm-prose>
    let mut parser = Cli::command().color(color_in(args));
    let matches = parser.try_get_matches_from_mut(args);
    let parsed = matches.and_then(|matches| Cli::from_arg_matches(&matches));
    let Cli { globals, command } = match parsed {
        Ok(cli) => cli,
        Err(error) if error.use_stderr() => {
            return report_mistake(&harmless_error(error, args), args);
        }
        Err(error) if error.kind() == ErrorKind::DisplayVersion => {
            let output = output_for(args);
            return finish(&output, print_version(&output));
        }
        Err(help) => {
            let printed = print_help(&help).map_err(cannot_print);
            return finish(&output_for(args), printed);
        }
    };
    let output = globals.output();
    let Some(command) = command else {
        return finish(&output, with_tool(globals, &output, Tool::overview));
    };
    let result = match command {
        Command::Watchman { args: _ } => {
            let message =
                "`watchman` has to be the first argument. Its options come after it";
            let error = Cli::command().error(ErrorKind::ArgumentConflict, message);
            return report_mistake(&error, args);
        }
        Command::Install(options) => globals
            .location()
            .map_err(Failure::Failed)
            .and_then(|location| options.run(Action::Install, &location, &output)),
        Command::Uninstall(options) => globals
            .location()
            .map_err(Failure::Failed)
            .and_then(|location| options.run(Action::Uninstall, &location, &output)),
        #[cfg(windows)]
        Command::Supervise => globals
            .location()
            .and_then(|location| crate::cli::service::supervise(&location))
            .map_err(Failure::Failed),
        Command::Start { foreground: true, options } => globals
            .location()
            .and_then(|location| {
                run_daemon(&location, &options, StartedBy::SomethingElse)
            })
            .map_err(Failure::Failed),
        Command::Version => print_version(&output),
        Command::Itself(command) => command.run(),
        Command::Doctor(options) => globals
            .location()
            .map_err(Failure::Failed)
            .and_then(|location| doctor::run(options, location, &output)),
        Command::Watch { directory } => {
            with_tool(globals, &output, |tool| tool.watch(&directory))
        }
        Command::Unwatch { directory } => {
            with_tool(globals, &output, |tool| tool.unwatch(&directory))
        }
        Command::List => with_tool(globals, &output, Tool::list),
        Command::Start { foreground: false, options: _ } => {
            with_tool(globals, &output, Tool::start)
        }
        Command::Stop => with_tool(globals, &output, Tool::stop),
        Command::Socket => with_tool(globals, &output, Tool::socket),
        Command::DaemonStatus => with_tool(globals, &output, Tool::daemon_status),
        Command::RootStatus { path } => {
            with_tool(globals, &output, |tool| tool.root_status(&path))
        }
        Command::PathStatus { path } => {
            with_tool(globals, &output, |tool| tool.path_status(&path))
        }
    };
    finish(&output, result)
}

fn finish(output: &Output, result: Result<(), Failure>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => output.fail(&failure),
    }
}

fn with_tool<F>(globals: Globals, output: &Output, run: F) -> Result<(), Failure>
where
    F: FnOnce(&Tool) -> Result<(), Failure>,
{
    run(&Tool::new(globals.location()?, output.clone())?)
}

fn absolute_path<P: AsRef<Path>>(path: P) -> Option<PathBytes> {
    absolute(path.as_ref()).ok().as_deref().map(conversions::path)
}

fn color_in(args: &[OsString]) -> ColorChoice {
    let color = values_of("--color", args)
        .find_map(|value| ColorChoice::from_str(value, false).ok());
    color.unwrap_or_default()
}

fn values_of<'a>(option: &str, args: &'a [OsString]) -> impl Iterator<Item = &'a str> {
    let options = args.iter().take_while(|arg| *arg != "--");
    options.enumerate().filter_map(move |(index, arg)| {
        match arg.to_str()?.strip_prefix(option)? {
            "" => args.get(index + 1)?.to_str(),
            value => value.strip_prefix('='),
        }
    })
}

fn print_version(output: &Output) -> Result<(), Failure> {
    let version = VERSION.to_owned();
    let answer = VersionAnswer { version, program_modified: program_modified() };
    output.answer(&answer, write_version)
}

fn output_for(args: &[OsString]) -> Output {
    let mut options = args.iter().take_while(|arg| *arg != "--");
    let format =
        if options.any(|arg| arg == "--json") { Format::Json } else { Format::Text };
    let socket = SOCKET_OPTIONS.iter().find_map(|name| values_of(name, args).next());
    let config_file = values_of("--config-file", args).next();
    Output {
        format,
        color: color_in(args),
        socket: socket.and_then(absolute_path),
        config_file: config_file.and_then(absolute_path),
    }
}

fn report_mistake(error: &clap::Error, args: &[OsString]) -> ExitCode {
    let output = output_for(args);
    let failure = describe_mistake(error, args, output.shell(None));
    output.fail(&failure)
}

// <llm-prose>
/// Clap's errors echo arguments that may contain control characters. Escaping the
/// rendered error would break its colors, so we escape the arguments and re-parse.
// </llm-prose>
fn harmless_error(error: clap::Error, args: &[OsString]) -> clap::Error {
    let harmless = args.iter().map(|arg| {
        let arg = Printable::path(&conversions::path(Path::new(arg)), None);
        OsString::from(arg.as_str())
    });
    let harmless: Vec<OsString> = harmless.collect();
    if harmless == args {
        return error;
    }
    Cli::try_parse_from(harmless).err().unwrap_or(error)
}

fn describe_mistake(error: &clap::Error, args: &[OsString], shell: Shell<'_>) -> Failure {
    let context = |kind| {
        #[cfg_attr(watchgoose_nightly, expect(non_exhaustive_omitted_patterns))]
        match error.get(kind) {
            Some(ContextValue::String(text)) => Some(text.as_str()),
            Some(_) | None => None,
        }
    };
    let of_watchman =
        context(ContextKind::InvalidSubcommand).and_then(WatchmanCommand::find);
    if let Some(WatchmanCommand { name, .. }) = of_watchman {
        let command = shell.watchman(&[Arg::Is(name)]);
        return Failure::Mistake(format!(
            "`{name}` is a command of Watchman. To use it, run:\n\n  \
             {command}\n\n\
             To see watchgoose's own commands, run `watchgoose --help`."
        ));
    }
    if context(ContextKind::InvalidSubcommand) == Some("status") {
        let root_status = shell.watchgoose(&[Arg::Is("root-status")]);
        return Failure::Mistake(format!(
            "there is no command `status`. To see the status of this directory, run \
             `{root_status}`"
        ));
    }
    let hint = "Watchman's command line has this option. To use it, start with `watchgoose watchman`.";
    let has_hint = error.kind() == ErrorKind::UnknownArgument && watchman::accepts(args);
    let message = error.to_string();
    let mut text =
        message.strip_prefix("error: ").unwrap_or(&message).trim_end().to_owned();
    let mut colored = error.render().ansi().to_string().trim_end().to_owned();
    if has_hint {
        text = format!("{text}\n\n{hint}");
        colored = format!("{colored}\n\n{}", styled_text(hint, &Styles::colored()));
    }
    Failure::Usage { text, colored }
}
