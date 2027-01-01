// SPDX-License-Identifier: MPL-2.0

use crate::{
    display::human::in_parentheses,
    system::{OwnFile, open_and_lock},
};
use std::{
    fs::{self, File},
    io::{self, Seek, Write},
    path::{Path, PathBuf},
};
use thiserror::Error;
use tracing::warn;
use watchgoose_types::units::ProcessId;

// <llm-prose>
/// A lock file held until this value is dropped or the process exits.
///
/// We never delete the lock file, because one daemon could otherwise keep the lock on the
/// deleted file while a second daemon creates and locks a new file at the same path.
/// Another program can still delete it, so check `own_file` before deleting or replacing
/// any file a second daemon would also use.
// </llm-prose>
#[derive(Debug)]
pub struct DaemonLock {
    _file: File,
    own_file: OwnFile,
}

impl DaemonLock {
    // <llm-prose>
    /// Succeeds even if writing our process ID fails (for example, on a full disk),
    /// because the lock itself doesn't depend on the ID and a missing ID
    /// (`LockOwner::Daemon(None)`) is handled.
    // </llm-prose>
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        let (lock, written) = Self::lock_and_write(path)?;
        if let Err(error) = written {
            warn!("{error}. The lock works anyway, but it doesn't say whose it is");
        }
        Ok(lock)
    }

    pub fn acquire_pid_file(path: &Path) -> Result<Self, LockError> {
        let (lock, written) = Self::lock_and_write(path)?;
        written.map(|()| lock)
    }

    fn lock_and_write(path: &Path) -> Result<(Self, Result<(), LockError>), LockError> {
        let mut file = open_and_lock(path)?;
        let own_file = OwnFile::opened(path, &file)
            .map_err(|error| LockError::Open { path: path.to_owned(), error })?;
        let written = file
            .set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| write!(file, "{}", ProcessId::current()))
            .map_err(|error| LockError::Write { path: path.to_owned(), error });
        Ok((Self { _file: file, own_file }, written))
    }

    pub fn own_file(&self) -> &OwnFile {
        &self.own_file
    }
}

#[derive(Debug, Error)]
pub enum LockError {
    #[error("Failed to open lock file {} for write: {error}", path.display())]
    Open { path: PathBuf, error: io::Error },
    #[error(
        "Failed to lock {}: another daemon{} is using it",
        path.display(),
        in_parentheses(*owner)
    )]
    Held { path: PathBuf, owner: Option<ProcessId> },
    #[cfg(unix)]
    #[error("Failed to lock {}: {error}", path.display())]
    Lock { path: PathBuf, error: io::Error },
    #[error("Failed to write to lock file {}: {error}", path.display())]
    Write { path: PathBuf, error: io::Error },
}

impl LockError {
    pub fn held(path: &Path) -> Self {
        Self::Held { path: path.to_owned(), owner: owner_in(path) }
    }
}

// <llm-prose>
/// May return an earlier daemon's process ID if the new daemon hasn't written its own
/// yet.
// </llm-prose>
pub fn owner_in(path: &Path) -> Option<ProcessId> {
    fs::read_to_string(path).ok()?.parse().ok().map(ProcessId)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockOwner {
    Nobody,
    Daemon(Option<ProcessId>),
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn a_symlink_isnt_followed() {
        let dir = tempfile::tempdir().expect("directory created");
        let target = dir.path().join("target");
        let path = dir.path().join("lock");
        fs::write(&target, "contents").expect("file written");
        symlink(&target, &path).expect("symlink created");
        DaemonLock::acquire(&path).expect_err("the lock is a symlink");
        assert_eq!(fs::read_to_string(&target).expect("file read"), "contents");
    }

    #[test]
    fn a_second_daemon_is_told_who_has_the_lock() {
        let dir = tempfile::tempdir().expect("directory created");
        let path = dir.path().join("lock");
        let first = DaemonLock::acquire(&path).expect("nobody has the lock");
        let error = DaemonLock::acquire(&path).expect_err("the lock is held");
        let lock = path.display();
        let pid = ProcessId::current();
        let expected =
            format!("Failed to lock {lock}: another daemon (process {pid}) is using it");
        assert_eq!(error.to_string(), expected);

        fs::write(&path, "").expect("file written");
        let error = DaemonLock::acquire(&path).expect_err("the lock is held");
        let expected = format!("Failed to lock {lock}: another daemon is using it");
        assert_eq!(error.to_string(), expected);
        drop(first);
        DaemonLock::acquire(&path).expect("the lock was released");
    }
}
