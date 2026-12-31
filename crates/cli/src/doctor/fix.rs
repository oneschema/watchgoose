// SPDX-License-Identifier: MPL-2.0

use crate::{display::command_line::CommandLine, sysctl::Sysctl};
use std::{fmt, path::PathBuf};
use watchy_types::hello::InstanceId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fix {
    Automatic(Change),
    Suggestion { advice: String, commands: Vec<CommandLine> },
}

impl Fix {
    pub fn advice<S: Into<String>>(advice: S) -> Self {
        Self::suggestion(advice, [])
    }

    pub fn suggestion<S: Into<String>, const N: usize>(
        advice: S,
        commands: [CommandLine; N],
    ) -> Self {
        Self::Suggestion { advice: advice.into(), commands: commands.into() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    RestartDaemon(InstanceId),
    MakePrivate(PathBuf),
    RaiseLimit(Sysctl),
}

impl Change {
    pub fn commands(&self) -> Vec<CommandLine> {
        match self {
            Self::RaiseLimit(sysctl) => sysctl.commands().into(),
            Self::RestartDaemon(_) | Self::MakePrivate(_) => Vec::new(),
        }
    }
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RestartDaemon(_) => {
                f.write_str("restart the daemon, which keeps all watches")
            }
            Self::MakePrivate(path) => {
                write!(f, "take away the permissions of others for {}", path.display())
            }
            Self::RaiseLimit(sysctl) => f.write_str(&sysctl.change()),
        }
    }
}
