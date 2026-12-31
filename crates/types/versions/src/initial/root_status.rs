// SPDX-License-Identifier: MPL-2.0

use super::{error::SystemError, paths::PathBytes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LossReason {
    TooManyEvents,
    TimedOut,
    LossUnknown(SystemError),
    SystemCall(SystemError),
    OutOfMemory,
    EventsDropped,
    TooManyPaths,
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnreadablePath {
    pub path: PathBytes,
    pub error: SystemError,
}
