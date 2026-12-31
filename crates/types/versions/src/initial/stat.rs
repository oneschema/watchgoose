// SPDX-License-Identifier: MPL-2.0

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    File,
    #[serde(rename = "directory")]
    Dir,
    Symlink,
    Fifo,
    Socket,
    #[serde(rename = "character_device")]
    CharDevice,
    BlockDevice,
    Unknown,
}

// <llm-prose>
/// A UTC timestamp relative to 1970-01-01. Because `nanos` always counts forward, 1.5
/// seconds before the epoch is `secs: -2, nanos: 500_000_000`.
// </llm-prose>
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}
