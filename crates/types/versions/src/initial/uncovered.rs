// SPDX-License-Identifier: MPL-2.0

use super::{error::SystemError, limits::LimitKind, paths::PathBytes};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UncoveredGroup {
    pub reason: UncoveredReason,
    pub looked_at_by: LookedAtBy,
    pub count: u64,
    // <llm-prose>
    /// This holds up to three paths and is always empty in `daemon-status`.
    // </llm-prose>
    pub examples: Vec<UncoveredExample>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UncoveredExample {
    pub path: PathBytes,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LookedAtBy {
    QueriesAndChecks,
    OnlyChecks,
}
