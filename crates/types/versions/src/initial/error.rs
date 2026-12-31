// SPDX-License-Identifier: MPL-2.0

use super::paths::PathBytes;
use crate::{ProtocolVersion, SchemaFingerprint};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RequestError {
    UnsupportedVersion(UnsupportedVersion),
    OtherBuild(OtherBuild),
    // <llm-prose>
    /// The request names a different daemon instance.
    // </llm-prose>
    OtherInstance,
    // <llm-prose>
    /// The daemon is exiting, so it canceled a wait.
    // </llm-prose>
    Exiting,
    CantWatch(CantWatch),
    NotWatched,
    RootUnavailable(SystemError),
    InvalidFilter(String),
    Ignored(PathBytes),
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UnsupportedVersion {
    pub requested: ProtocolVersion,
    pub supported: Vec<ProtocolVersion>,
}

// <llm-prose>
/// The client and daemon were built with different types for the same protocol version.
/// This happens only for an unreleased version.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OtherBuild {
    pub requested: SchemaFingerprint,
    // <llm-prose>
    /// Null if the daemon has released this version.
    // </llm-prose>
    pub supported: Option<SchemaFingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CantWatch {
    pub path: PathBytes,
    pub reason: String,
    pub error: Option<SystemError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SystemError {
    pub kind: SystemErrorKind,
    // <llm-prose>
    /// Null when there is no system error code, for example if the file system didn't
    /// answer.
    // </llm-prose>
    pub code: Option<i32>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SystemErrorKind {
    Gone,
    Denied,
    Busy,
    Other,
}
