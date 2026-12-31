// SPDX-License-Identifier: MPL-2.0

mod debug;
mod log;
pub mod server;

use crate::{
    error::CommandError,
    peer::Client,
    session::{Mode, Reply, Session},
    value::Value,
};
use std::pin::Pin;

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
}

impl Command {
    const fn owner(name: &'static str, run: Handler) -> Self {
        Self {
            name,
            run,
            permission: Permission::Owner,
            availability: Availability::Daemon,
        }
    }

    const fn anyone(name: &'static str, run: Handler) -> Self {
        Self { permission: Permission::Anyone, ..Self::owner(name, run) }
    }

    const fn or_command_line(self) -> Self {
        Self { availability: Availability::DaemonOrCommandLine, ..self }
    }

    pub async fn answer(
        &self,
        session: &mut Session,
        args: &[Value],
    ) -> Result<Reply, CommandError> {
        (self.run)(session, args).await
    }

    fn all() -> impl Iterator<Item = &'static Self> {
        COMMANDS.iter().copied().flatten()
    }

    pub fn find(name: &str) -> Option<&'static Self> {
        Self::all().find(|command| command.name == name)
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

macro_rules! run {
    ($command:path) => {
        |session, args| Box::pin($command(session, args))
    };
}
use run;

const COMMANDS: &[&[Command]] = &[log::COMMANDS, server::COMMANDS, debug::COMMANDS];

fn check_count(args: &[Value], count: usize) -> Result<(), CommandError> {
    if args.len() == count {
        return Ok(());
    }
    let name = args[0].as_str().unwrap_or_default();
    Err(CommandError::failed(format!("wrong number of arguments to '{name}'")))
}
