// SPDX-License-Identifier: MPL-2.0

use super::daemon::DaemonOptions;
use crate::{
    paths::{PathOptions, Paths},
    system::{ToolStream, connect, is_not_running},
};
use std::{io, path::PathBuf};
use thiserror::Error;

#[derive(Clone, Debug, Default)]
pub struct Location {
    pub socket: Option<PathBuf>,
    pub test_state_dir: Option<PathBuf>,
}

impl Location {
    pub fn paths(&self, options: &DaemonOptions) -> Result<Paths, String> {
        self.path_options(options).resolve().map_err(|error| error.to_string())
    }

    fn path_options(&self, options: &DaemonOptions) -> PathOptions {
        PathOptions {
            socket: self.socket.clone(),
            state_file: options.statefile.clone(),
            log_file: options.logfile.clone(),
            pid_file: options.pidfile.clone(),
            test_state_dir: self.test_state_dir.clone(),
        }
    }
}

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error(
        "can't connect to the daemon on {}: {error}{}",
        socket.display(),
        reason.as_deref().map(|reason| format!("\n{reason}")).unwrap_or_default()
    )]
    CannotConnect { socket: PathBuf, error: io::Error, reason: Option<String> },
    #[error("{0}")]
    Failed(String),
}

impl From<String> for LaunchError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Debug)]
pub enum Connection {
    Running(ToolStream),
    NotRunning(io::Error),
}

pub struct Launcher {
    pub paths: Paths,
}

impl Launcher {
    pub fn new(location: Location, options: DaemonOptions) -> Result<Self, String> {
        let paths = location.paths(&options)?;
        Ok(Self { paths })
    }

    pub fn connect(&self) -> Result<Connection, LaunchError> {
        match connect(&self.paths.socket) {
            Ok(stream) => Ok(Connection::Running(stream)),
            Err(error) if is_not_running(&error) => Ok(Connection::NotRunning(error)),
            Err(error) => Err(self.cannot_connect(error, None)),
        }
    }

    pub fn cannot_connect(
        &self,
        error: io::Error,
        reason: Option<String>,
    ) -> LaunchError {
        LaunchError::CannotConnect { socket: self.paths.socket.clone(), error, reason }
    }
}
