// SPDX-License-Identifier: MPL-2.0

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Limit {
    pub kind: LimitKind,
    // <llm-prose>
    /// Other programs can share the same limit, such as inotify watches, so watchgoose
    /// can hit the limit while this is below `allowed`.
    // </llm-prose>
    pub used_by_watchgoose: u64,
    pub allowed: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    InotifyWatches,
    OpenDirectories,
    PortEvents,
    // <llm-prose>
    /// A limit from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}
