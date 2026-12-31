// SPDX-License-Identifier: MPL-2.0

use crate::{
    command::TIME_LIMIT,
    id::{CommitId, Revision},
};
use std::{io, path::PathBuf};
use thiserror::Error;
use tokio::runtime::is_rt_shutdown_err;
use watchy::Error as WatchError;

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ScmError {
    #[error("can't run `{program}`, which is needed for this repository: {error}")]
    Spawn { program: &'static str, error: io::Error },
    #[error("can't talk to `{program}`: {error}")]
    Pipe { program: &'static str, error: io::Error },
    #[error("`{command}` failed in {}: {message}", dir.display())]
    Failed { command: String, dir: PathBuf, message: String },
    #[error(
        "`{command}` in {} didn't finish within {} minutes, so it was stopped",
        dir.display(),
        TIME_LIMIT.as_secs() / 60
    )]
    TimedOut { command: String, dir: PathBuf },
    #[error("`{command}` printed something that watchy doesn't understand")]
    Output { command: String },
    #[error("no commit is called `{0}` in this repository")]
    UnknownRevision(Revision),
    #[error("`{0}` stands for more than one commit")]
    SeveralCommits(Revision),
    #[error("`{0}` and the working copy have no common ancestor")]
    NoMergeBase(Revision),
    #[error("the merge base {0} has conflicts, so no files can be compared with it")]
    Conflicted(CommitId),
    #[error(
        "no commit is called `{name}` in this repository. jj can't find one either: {jj}"
    )]
    UnknownToBoth { name: Revision, jj: Box<Self> },
    #[error("can't look for a repository at {}: {error}", path.display())]
    Lookup { path: PathBuf, error: io::Error },
    #[error(
        "the file {} should name a Git repository, but {reason}. Git doesn't work in this \
         directory until the file is repaired or removed",
        path.display()
    )]
    InvalidGitFile { path: PathBuf, reason: String },
    #[error(transparent)]
    Watch(#[from] WatchError),
    #[error(
        "this `Comparer` is for a watch of {}, but the repository or the view is from another \
         watch. After you watch a directory again, make a new `Comparer` and find the \
         repository again",
        root.display()
    )]
    OtherWatch { root: PathBuf },
    #[error("the Tokio runtime has shut down, so the work for this call was dropped")]
    Stopped,
}

impl ScmError {
    pub(crate) fn unless_stopped<F>(error: io::Error, describe: F) -> Self
    where
        F: FnOnce(io::Error) -> Self,
    {
        if is_rt_shutdown_err(&error) { Self::Stopped } else { describe(error) }
    }
}
