// SPDX-License-Identifier: MPL-2.0

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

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
