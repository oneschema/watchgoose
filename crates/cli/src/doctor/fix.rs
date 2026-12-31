// SPDX-License-Identifier: MPL-2.0

use crate::{
    display::command_line::CommandLine,
    sysctl::{Sysctl, Way},
};
use std::{
    fmt,
    path::{Path, PathBuf},
};
#[cfg(unix)]
use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
};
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

    pub fn apply<F>(&self, system_root: &Path, way: Way, restart: F) -> Result<(), String>
    where
        F: FnOnce(&InstanceId) -> Result<(), String>,
    {
        match self {
            Self::RestartDaemon(daemon) => restart(daemon),
            Self::MakePrivate(directory) => make_private(directory),
            Self::RaiseLimit(sysctl) => sysctl.apply(system_root, way),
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

#[cfg(unix)]
fn make_private(directory: &Path) -> Result<(), String> {
    fs::set_permissions(directory, Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())
}

#[cfg(windows)]
fn make_private(_directory: &Path) -> Result<(), String> {
    Err("this isn't possible on this system".to_owned())
}
