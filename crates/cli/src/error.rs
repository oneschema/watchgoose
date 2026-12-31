// SPDX-License-Identifier: MPL-2.0

use std::fmt::Display;
use thiserror::Error;
use watchy::Errno;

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
    #[error("watchman::RootResolveError: failed to resolve root: {0}")]
    RootResolve(String),
}

impl CommandError {
    pub fn failed<M: Display>(message: M) -> Self {
        Self::Failed(message.to_string())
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
