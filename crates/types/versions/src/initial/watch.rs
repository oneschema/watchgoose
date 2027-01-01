// SPDX-License-Identifier: MPL-2.0

use super::{
    config::IgnoreRule, error::SystemError, native_stat::NativeFileId, paths::PathBytes,
    request::WatchedTree,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StartedWatch {
    pub target: WatchedTree,
    // <llm-prose>
    /// The ID the daemon sees for the directory at the path.
    // </llm-prose>
    pub directory: NativeFileId,
    // <llm-prose>
    /// What the daemon sees at each mount point below `directory`.
    // </llm-prose>
    pub mounts: Vec<SeenPath>,
    pub ignore_rules: Vec<IgnoreRule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SeenPath {
    pub path: PathBytes,
    #[serde(deserialize_with = "Option::deserialize")]
    pub id: Option<NativeFileId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchEnd {
    RootUnavailable(SystemError),
    // <llm-prose>
    /// The daemon's settings don't allow the watch, so the next one ends too.
    // </llm-prose>
    Refused(String),
    Other(String),
}
