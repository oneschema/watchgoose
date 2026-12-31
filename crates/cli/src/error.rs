// SPDX-License-Identifier: MPL-2.0

use std::fmt::Display;
use thiserror::Error;
use watchy::Errno;
use watchy_scm::ScmError;

// <llm-prose>
/// A command failure whose `Display` text becomes the `error` field of the answer.
///
/// Some clients match on that text, so follow Watchman's phrasing:
///
/// - Keep prefixes such as `watchman::QueryParseError`.
/// - Keep phrases such as `unable to resolve root`, which prompts Mercurial to send
///   `watch` and retry.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CommandError {
    #[error("{0}")]
    Failed(String),
    #[error("watchman::CommandValidationError: failed to validate command: {0}")]
    Validation(String),
    #[error("watchman::QueryParseError: failed to parse query: {0}")]
    QueryParse(String),
    #[error("watchman::QueryExecError: query failed: {0}")]
    QueryExec(String),
    // <llm-prose>
    /// Git or jj failed or timed out, so there is no merge base or comparison with it.
    /// Intentionally formats like `QueryExec`.
    // </llm-prose>
    #[error("watchman::QueryExecError: query failed: {0}")]
    SourceControl(String),
    #[error("watchman::RootResolveError: failed to resolve root: {0}")]
    RootResolve(String),
}

impl CommandError {
    pub fn failed<M: Display>(message: M) -> Self {
        Self::Failed(message.to_string())
    }

    pub fn not_a_daemon() -> Self {
        Self::failed("this isn't a daemon")
    }

    pub fn validation<M: Display>(message: M) -> Self {
        Self::Validation(message.to_string())
    }

    pub fn duplicate_key(key: &str) -> Self {
        Self::validation(format!("the key `{key}` is there twice"))
    }

    pub fn query_parse<M: Display>(message: M) -> Self {
        Self::QueryParse(message.to_string())
    }

    pub fn query_exec<M: Display>(message: M) -> Self {
        Self::QueryExec(message.to_string())
    }

    // <llm-prose>
    /// Only Git, jj, or repository failures become `SourceControl`, which a subscription
    /// survives. The remaining variants mean the watch or daemon has ended.
    // </llm-prose>
    pub fn from_scm(error: &ScmError) -> Self {
        match error {
            ScmError::Watch(_) | ScmError::OtherWatch { .. } | ScmError::Stopped => {
                Self::query_exec(error)
            }
            ScmError::Spawn { .. }
            | ScmError::Pipe { .. }
            | ScmError::Failed { .. }
            | ScmError::TimedOut { .. }
            | ScmError::Output { .. }
            | ScmError::UnknownRevision(_)
            | ScmError::SeveralCommits(_)
            | ScmError::NoMergeBase(_)
            | ScmError::Conflicted(_)
            | ScmError::UnknownToBoth { .. }
            | ScmError::Lookup { .. }
            | ScmError::InvalidGitFile { .. }
            | _ => Self::source_control(error),
        }
    }

    pub fn source_control<M: Display>(message: M) -> Self {
        Self::SourceControl(message.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{error}")]
pub struct WatchError {
    pub error: CommandError,
    pub errno: Option<Errno>,
}

impl WatchError {
    pub fn refused(reason: String) -> Self {
        CommandError::RootResolve(reason).into()
    }
}

impl From<CommandError> for WatchError {
    fn from(error: CommandError) -> Self {
        Self { error, errno: None }
    }
}
