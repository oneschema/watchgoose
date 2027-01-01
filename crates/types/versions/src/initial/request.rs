// SPDX-License-Identifier: MPL-2.0

use super::{error::RequestError, hello::InstanceId, paths::PathBytes, units::Unsigned};
use crate::ProtocolVersion;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// <llm-prose>
/// Envelope sent by `Gander::connect_watchgoose` with commands such as
/// `watchgoose-query`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Request<T> {
    pub protocol_version: ProtocolVersion,
    pub instance_id: InstanceId,
    pub request: T,
}

// <llm-prose>
/// The daemon's response to a `Request`, with either `answer` or `error` present.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Answer<T> {
    pub protocol_version: Option<ProtocolVersion>,
    pub answer: Option<T>,
    pub error: Option<String>,
    pub watchgoose_error: Option<RequestError>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchRequest {
    pub path: PathBytes,
    // <llm-prose>
    /// Mount points the client sees below `path`, relative to `path`. The daemon adds the
    /// ones it sees and returns the file ID it finds at each.
    // </llm-prose>
    pub mounts: Vec<PathBytes>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RootRequest<T> {
    pub target: WatchedTree,
    pub question: T,
}

// <llm-prose>
/// Identifies the watch a request targets. Clients receive this in `StartedWatch` and
/// send it back unchanged.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WatchedTree {
    pub root: PathBytes,
    // <llm-prose>
    /// Watch tied to the handle, preventing responses from a later watch of the same
    /// directory.
    // </llm-prose>
    pub watch: WatchId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct WatchId(pub Unsigned);
