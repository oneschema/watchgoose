// SPDX-License-Identifier: MPL-2.0

use crate::system::{
    AddressError, StateDirError, canonicalize, check_address, check_state_file,
    default_address, lock_path, prepare_state_dir,
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};
use thiserror::Error;

type FindStateDir = fn(Option<PathBuf>) -> Result<PathBuf, StateDirError>;

#[derive(Clone, Debug, Default)]
pub struct PathOptions {
    pub socket: Option<PathBuf>,
    pub state_file: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub pid_file: Option<PathBuf>,
    pub test_state_dir: Option<PathBuf>,
}

impl PathOptions {
    pub fn resolve(self) -> Result<Paths, PathError> {
        self.resolve_in(prepare_state_dir)
    }

    fn resolve_in(self, state_dir: FindStateDir) -> Result<Paths, PathError> {
        let Self { socket, state_file, log_file, pid_file, test_state_dir } = self;
        for (what, path) in
            [("sockname", &socket), ("statefile", &state_file), ("pidfile", &pid_file)]
        {
            check_absolute(what, path.as_deref())?;
        }
        let log = log_file.map(LogTarget::parse).transpose()?;
        if let Some(state_file) = &state_file {
            check_state_file(state_file, test_state_dir.as_deref())?;
        }
        if let (Some(socket), Some(state_file), Some(log)) = (&socket, &state_file, &log)
        {
            // <llm-prose>
            // When all three paths are supplied, we don't create or check the state
            // directory.
            // </llm-prose>
            check_address(socket)?;
            return Ok(Paths {
                socket: socket.clone(),
                state_file: state_file.clone(),
                log: log.clone(),
                pid_file,
            });
        }
        let dir = state_dir(test_state_dir)?;
        let socket = socket.unwrap_or_else(|| default_address(&dir));
        check_address(&socket)?;
        Ok(Paths {
            socket,
            state_file: state_file.unwrap_or_else(|| dir.join("state")),
            log: log.unwrap_or_else(|| LogTarget::File(dir.join("log"))),
            pid_file,
        })
    }
}

fn check_absolute(what: &'static str, path: Option<&Path>) -> Result<(), PathError> {
    match path {
        Some(path) if !path.is_absolute() => {
            Err(PathError::NotAbsolute { what, path: path.to_owned() })
        }
        Some(_) | None => Ok(()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub socket: PathBuf,
    pub state_file: PathBuf,
    pub log: LogTarget,
    pub pid_file: Option<PathBuf>,
}

impl Paths {
    // <llm-prose>
    /// Call this before opening any of these files.
    ///
    /// Because we write to the log and truncate the pidfile, a shared path could destroy
    /// the state file. `/dev/null` may be shared.
    // </llm-prose>
    pub fn check_separate(&self) -> Result<(), SharedPath> {
        let lock = lock_path(self);
        let mut files = vec![("socket", &self.socket), ("lock file", &lock)];
        match &self.log {
            LogTarget::File(log) => files.push(("log", log)),
            LogTarget::Stderr => {}
        }
        files.extend(self.pid_file.as_ref().map(|pid_file| ("pidfile", pid_file)));
        files.push(("state file", &self.state_file));
        let mut found = BTreeMap::new();
        for (what, path) in files {
            if path == Path::new("/dev/null") {
                continue;
            }
            if let Some(other) = found.insert(resolved(path), what) {
                return Err(SharedPath { path: path.clone(), files: [other, what] });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error(
    "{} can't be both the {} and the {} of the daemon. Give each of them a path of its own",
    path.display(), files[0], files[1]
)]
pub struct SharedPath {
    path: PathBuf,
    files: [&'static str; 2],
}

fn resolved(path: &Path) -> PathBuf {
    let in_directory =
        || Some(canonicalize(path.parent()?).ok()?.join(path.file_name()?));
    canonicalize(path).ok().or_else(in_directory).unwrap_or_else(|| path.to_owned())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogTarget {
    Stderr,
    File(PathBuf),
}

impl LogTarget {
    const STDERR: &str = "-";

    fn parse(path: PathBuf) -> Result<Self, PathError> {
        if path == Path::new(Self::STDERR) {
            return Ok(Self::Stderr);
        }
        check_absolute("logfile", Some(&path))?;
        Ok(Self::File(path))
    }

    pub fn as_path(&self) -> &Path {
        match self {
            Self::Stderr => Path::new(Self::STDERR),
            Self::File(path) => path,
        }
    }
}

#[derive(Debug, Error)]
pub enum PathError {
    #[error("{what} must be an absolute file path but {} was provided.", path.display())]
    NotAbsolute { what: &'static str, path: PathBuf },
    #[error(transparent)]
    Address(#[from] AddressError),
    #[error(transparent)]
    StateDir(#[from] StateDirError),
}
