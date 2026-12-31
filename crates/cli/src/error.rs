// SPDX-License-Identifier: MPL-2.0

use std::fmt::Display;
use thiserror::Error;

// <llm-prose>
/// A command failure whose `Display` text becomes the `error` field of the answer.
///
/// Some clients match on that text, so follow Watchman's phrasing.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum CommandError {
    #[error("{0}")]
    Failed(String),
    #[error("watchman::CommandValidationError: failed to validate command: {0}")]
    Validation(String),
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
}
