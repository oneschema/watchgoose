// SPDX-License-Identifier: MPL-2.0

use super::{
    config::DaemonConfig,
    limits::Limit,
    paths::PathBytes,
    root_status::RootStatus,
    stat::Timestamp,
    units::{ByteSize, Millis, ProcessId},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DaemonStatus {
    pub daemon_version: String,
    pub program_modified: Option<Timestamp>,
    pub process_id: ProcessId,
    pub uptime_ms: Millis,
    pub memory: Option<ProcessMemory>,
    // <llm-prose>
    /// This is null in JSON answers when the path isn't UTF-8. The same applies to the
    /// path in `log` and to `config.file.path`.
    // </llm-prose>
    pub socket: Option<PathBytes>,
    pub log: LogTarget,
    pub config: DaemonConfig,
    pub limits: Vec<Limit>,
    pub roots: Vec<RootStatus>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessMemory {
    pub now: ByteSize,
    pub peak: ByteSize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LogTarget {
    Stderr,
    File(Option<PathBytes>),
    // <llm-prose>
    /// A target from a newer daemon, for display only.
    // </llm-prose>
    #[serde(untagged)]
    Other(String),
}
