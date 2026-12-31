// SPDX-License-Identifier: MPL-2.0

use super::{Root, time_limit::TimeLimit};
use crate::{error::CommandError, names::StateName, system::is_permanent};
use std::{path::PathBuf, time::Duration};
use thiserror::Error;
use watchy::{Errno, ErrnoKind, Error as LibraryError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEnd {
    pub reason: String,
    pub cause: EndCause,
}

impl From<&str> for WatchEnd {
    fn from(reason: &str) -> Self {
        reason.to_owned().into()
    }
}

impl From<String> for WatchEnd {
    fn from(reason: String) -> Self {
        Self { reason, cause: EndCause::Other }
    }
}

impl From<&SyncError> for WatchEnd {
    fn from(error: &SyncError) -> Self {
        let cause = match error {
            SyncError::RootUnreadable { error, .. } => EndCause::RootLost(*error),
            SyncError::Library(_) | SyncError::TimedOut(_) | SyncError::Ended(_) => {
                EndCause::Other
            }
        };
        Self { reason: error.to_string(), cause }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndCause {
    DaemonExits,
    RootLost(Errno),
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum SyncError {
    #[error("{0}")]
    Library(LibraryError),
    #[error(
        "timed out waiting for the file system to be read within {} milliseconds",
        .0.as_millis()
    )]
    TimedOut(Duration),
    #[error("opendir({}) -> {error}. Root is inaccessible", path.display())]
    RootUnreadable { path: PathBuf, error: Errno },
    #[error("{0}")]
    Ended(String),
}

impl SyncError {
    pub(super) fn unreadable(root: &Root, error: Errno) -> Self {
        Self::RootUnreadable { path: root.path().to_owned(), error }
    }

    pub(super) fn for_state(&self, name: &StateName) -> CommandError {
        CommandError::failed(format!(
            "state {name} isn't asserted, because the synchronization failed: {self}"
        ))
    }

    // <llm-prose>
    /// The library receives only the remaining time of a `TimeLimit` and reports that on
    /// timeout, so this restores the full timeout the client sent.
    // </llm-prose>
    pub(super) fn with_limit(self, limit: Option<TimeLimit>) -> Self {
        match (self, limit) {
            (Self::TimedOut(_), Some(limit)) => Self::TimedOut(limit.timeout),
            (error, _) => error,
        }
    }

    // <llm-prose>
    /// Errors such as running out of file descriptors can go away on their own, so
    /// keeping the watch avoids losing clients' subscriptions and triggers.
    // </llm-prose>
    pub fn ends_watch(&self) -> bool {
        match self {
            Self::RootUnreadable { error, .. } => match error.kind() {
                ErrnoKind::Gone | ErrnoKind::Denied => true,
                ErrnoKind::Busy => false,
                ErrnoKind::Other => is_permanent(*error),
            },
            Self::Library(
                LibraryError::WatchEnded { .. } | LibraryError::WatchyStopped,
            )
            | Self::Ended(_) => true,
            Self::Library(
                LibraryError::CantWatch { .. }
                | LibraryError::WatchedWithOtherRules { .. }
                | LibraryError::CantConnect(_)
                | LibraryError::DaemonGone { .. }
                | LibraryError::DaemonFailed { .. }
                | LibraryError::DaemonSeesSomethingElse { .. }
                | LibraryError::RootUnavailable { .. }
                | LibraryError::InvalidFilter { .. }
                | LibraryError::Ignored { .. }
                | LibraryError::TimedOut { .. }
                | _,
            )
            | Self::TimedOut(_) => false,
        }
    }
}

impl From<LibraryError> for SyncError {
    fn from(error: LibraryError) -> Self {
        if let LibraryError::TimedOut { timeout, .. } = error {
            Self::TimedOut(timeout)
        } else if let LibraryError::RootUnavailable { root, error } = error {
            // <llm-prose>
            // Operating systems differ on whether opening or listing the root fails, so
            // we use Watchman's `opendir` message for both.
            // </llm-prose>
            Self::RootUnreadable { path: root, error }
        } else {
            Self::Library(error)
        }
    }
}
