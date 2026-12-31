// SPDX-License-Identifier: MPL-2.0

mod debug;
mod log;
mod queries;
pub mod server;
mod states;
mod subscriptions;
mod triggers;
pub mod watches;

use crate::{
    error::CommandError,
    native,
    peer::Client,
    protocol,
    query::Freshness,
    root::SyncError,
    session::{Mode, Reply, Session},
    status, system,
    value::Value,
};
use std::{
    io,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

// <llm-prose>
/// Handlers receive the full request array, so index 0 is the command name and
/// `check_count` includes it.
// </llm-prose>
pub type Handler = for<'a> fn(&'a mut Session, &'a [Value]) -> Answering<'a>;
pub type Answering<'a> =
    Pin<Box<dyn Future<Output = Result<Reply, CommandError>> + Send + 'a>>;

pub struct Command {
    pub name: &'static str,
    pub run: Handler,
    permission: Permission,
    availability: Availability,
    path_argument: PathArgument,
    pub protocol: Protocol,
}

impl Command {
    const fn owner(name: &'static str, path: PathArgument, run: Handler) -> Self {
        Self {
            name,
            run,
            permission: Permission::Owner,
            availability: Availability::Daemon,
            path_argument: path,
            protocol: Protocol::Watchman,
        }
    }

    const fn anyone(name: &'static str, path: PathArgument, run: Handler) -> Self {
        Self { permission: Permission::Anyone, ..Self::owner(name, path, run) }
    }

    const fn native(name: &'static str, run: Handler) -> Self {
        Self { protocol: Protocol::Native, ..Self::owner(name, PathArgument::None, run) }
    }

    const fn or_command_line(self) -> Self {
        Self { availability: Availability::DaemonOrCommandLine, ..self }
    }

    const fn status(name: &'static str, path: PathArgument, run: Handler) -> Self {
        Self { protocol: Protocol::Status, ..Self::owner(name, path, run) }
    }

    pub async fn answer(
        &self,
        session: &mut Session,
        args: &[Value],
    ) -> Result<Reply, CommandError> {
        match self.protocol {
            Protocol::Watchman => (self.run)(session, args).await,
            Protocol::Status | Protocol::Native => {
                Ok(protocol::answer(self, session, args).await)
            }
        }
    }

    fn all() -> impl Iterator<Item = &'static Self> {
        COMMANDS.iter().copied().flatten()
    }

    pub fn find(name: &str) -> Option<&'static Self> {
        Self::all().find(|command| command.name == name)
    }

    pub fn is_versioned(&self) -> bool {
        match self.protocol {
            Protocol::Status | Protocol::Native => true,
            Protocol::Watchman => false,
        }
    }

    pub fn has_path(&self) -> bool {
        match self.path_argument {
            PathArgument::None => false,
            PathArgument::Required
            | PathArgument::RequiredAsGiven
            | PathArgument::AsGivenOrCurrent => true,
        }
    }

    pub fn parse<'a>(
        request: &'a Value,
        session: &Session,
    ) -> Result<(&'static Self, &'a [Value]), CommandError> {
        let args =
            request.as_array().filter(|args| !args.is_empty()).ok_or_else(|| {
                CommandError::validation(
                    "invalid command (expected an array with some elements!)",
                )
            })?;
        let name = args[0].as_str().ok_or_else(|| {
            CommandError::validation(
                "invalid command: expected element 0 to be the command name",
            )
        })?;
        let command = Self::find(name)
            .ok_or_else(|| CommandError::validation(format!("unknown command {name}")))?;
        match (&session.host.mode, command.availability) {
            (Mode::CommandLine, Availability::Daemon) => {
                return Err(CommandError::validation(format!(
                    "command {name} not available in this mode"
                )));
            }
            (Mode::CommandLine, Availability::DaemonOrCommandLine)
            | (
                Mode::Daemon { .. },
                Availability::Daemon | Availability::DaemonOrCommandLine,
            ) => {}
        }
        match (session.peer.client, command.permission) {
            (Client::OtherUser, Permission::Owner) => Err(CommandError::failed(format!(
                "you must be the process owner to execute '{name}'"
            ))),
            (Client::OtherUser, Permission::Anyone)
            | (Client::Owner, Permission::Owner | Permission::Anyone) => {
                Ok((command, args))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Permission {
    Owner,
    Anyone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Availability {
    Daemon,
    DaemonOrCommandLine,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    Watchman,
    Status,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathArgument {
    None,
    Required,
    // <llm-prose>
    /// The command-line tool makes the path absolute without resolving symlinks. These
    /// commands must work when the root's file system is stuck, and `watch-del` must work
    /// for a missing directory too. If no root matches the path as given, the daemon
    /// resolves it.
    // </llm-prose>
    RequiredAsGiven,
    // <llm-prose>
    /// Uses the client's current directory when no path is given, and otherwise behaves
    /// like `RequiredAsGiven`.
    // </llm-prose>
    AsGivenOrCurrent,
}

macro_rules! run {
    ($command:path) => {
        |session, args| Box::pin($command(session, args))
    };
}
use run;

macro_rules! run_native {
    ($command:path) => {
        |session, args| Box::pin(native::reply($command(session, args)))
    };
}

const COMMANDS: &[&[Command]] = &[
    watches::COMMANDS,
    queries::COMMANDS,
    subscriptions::COMMANDS,
    states::COMMANDS,
    triggers::COMMANDS,
    log::COMMANDS,
    server::COMMANDS,
    debug::COMMANDS,
    WATCHY_COMMANDS,
];

const WATCHY_COMMANDS: &[Command] = &[
    Command::status("daemon-status", PathArgument::None, run!(status::daemon_status)),
    Command::status(
        "root-status",
        PathArgument::AsGivenOrCurrent,
        run!(status::root_status),
    ),
    Command::status(
        "path-status",
        PathArgument::RequiredAsGiven,
        run!(status::path_status),
    ),
    Command::anyone("watchy-hello", PathArgument::None, run!(protocol::hello)),
    Command::native("watchy-look-again", run_native!(native::look_again)),
    Command::native("watchy-query", run_native!(native::query)),
    Command::native("watchy-sync", run_native!(native::sync)),
    Command::native("watchy-wait", run_native!(native::wait)),
    Command::native("watchy-watch", run_native!(native::watch)),
];

fn check_count(args: &[Value], count: usize) -> Result<(), CommandError> {
    if args.len() == count {
        return Ok(());
    }
    let name = args[0].as_str().unwrap_or_default();
    Err(CommandError::failed(format!("wrong number of arguments to '{name}'")))
}

fn parse_freshness(value: &Value) -> Option<Freshness> {
    value.as_unsigned().map(|ms| Freshness::from_timeout(Duration::from_millis(ms)))
}

fn sync_failed(error: SyncError) -> CommandError {
    CommandError::failed(format!("synchronization failed: {error}"))
}

// <llm-prose>
/// Replaces the command's path argument with an absolute path, resolving symlinks unless
/// the command takes it as given. Panics if `args` is empty.
// </llm-prose>
pub fn resolve_path_argument(args: &mut Vec<Value>) -> Result<(), CommandError> {
    let Some(command) = args[0].as_str().and_then(Command::find) else { return Ok(()) };
    let resolve: fn(&Path) -> io::Result<PathBuf> = match command.path_argument {
        PathArgument::None => return Ok(()),
        PathArgument::Required => system::canonicalize,
        PathArgument::RequiredAsGiven | PathArgument::AsGivenOrCurrent => {
            watchy_sys::absolute
        }
    };
    if command.path_argument == PathArgument::AsGivenOrCurrent && args.len() == 1 {
        args.push(Value::text("."));
    }
    let Some(path) = args.get(1) else {
        return Err(CommandError::validation("wrong number of arguments"));
    };
    let path = path.as_path().ok_or_else(|| {
        CommandError::validation(
            "second argument must be a string expressing the path to the watch",
        )
    })?;
    let resolved = resolve(&path).map_err(|error| {
        CommandError::validation(format!(
            "Could not resolve {} to the canonical watch path: {error}",
            path.display()
        ))
    })?;
    args[1] = Value::path(&resolved);
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn native_commands_can_be_recognized_by_their_names() {
        for command in Command::all() {
            let is_native = command.protocol == Protocol::Native;
            assert!(
                !is_native || command.name.starts_with("watchy-"),
                "{}",
                command.name
            );
        }
    }

    #[test]
    fn the_tool_doesnt_look_at_a_root_that_may_be_stuck() {
        let resolve = |command| {
            let mut args = [command, "/no such directory"].map(Value::text).to_vec();
            resolve_path_argument(&mut args).map(|()| args[1].clone())
        };
        for command in
            ["debug-root-status", "debug-watcher-info", "root-status", "watch-del"]
        {
            let path = Value::path(Path::new("/no such directory"));
            assert_eq!(resolve(command), Ok(path), "{command}");
        }
        resolve("clock").expect_err("there is no such directory");
    }
}
