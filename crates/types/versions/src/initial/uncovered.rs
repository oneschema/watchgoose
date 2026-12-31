// SPDX-License-Identifier: MPL-2.0

use super::{error::SystemError, limits::LimitKind};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UncoveredReason {
    Refused(Refusal),
    NoEvents,
    Unreadable,
    SeveralLinks,
    MountPoint,
    KeepsChanging,
    Unsettled,
    Unregistered,
    UnreportedDeletes,
    // <llm-prose>
    /// A name from a newer daemon that callers should only display.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Refusal {
    pub error: SystemError,
    pub limit: Option<LimitKind>,
}
