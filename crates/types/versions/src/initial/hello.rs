// SPDX-License-Identifier: MPL-2.0

use super::{native_stat::NativeFileId, stat::Timestamp};
use crate::{ProtocolVersion, SchemaFingerprint};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// <llm-prose>
/// This response isn't versioned, because clients request it before knowing which protocol
/// versions the daemon speaks.
///
/// Never remove or change any of its fields.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct HelloAnswer {
    pub protocol_versions: Vec<ProtocolVersion>,
    pub daemon_version: String,
    pub instance_id: InstanceId,
    // <llm-prose>
    /// Fingerprint of the newest entry in `protocol_versions`, or `null` if it's
    /// released.
    // </llm-prose>
    #[serde(default)]
    pub fingerprint: Option<SchemaFingerprint>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub root_directory: Option<NativeFileId>,
    // <llm-prose>
    /// Modification time of the daemon's executable, read at startup. Null in release
    /// builds or if the daemon couldn't read it.
    // </llm-prose>
    #[serde(default)]
    pub program_modified: Option<Timestamp>,
}

// <llm-prose>
/// A random identifier that changes each time the daemon starts.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct InstanceId(pub String);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestOptions {
    // <llm-prose>
    /// Defaults to version 1 when `null` or omitted, even if the daemon supports newer
    /// versions.
    // </llm-prose>
    pub protocol_version: Option<ProtocolVersion>,
    // <llm-prose>
    /// When set, the request fails unless the daemon's fingerprint for `protocol_version`
    /// matches.
    // </llm-prose>
    #[serde(default)]
    pub fingerprint: Option<SchemaFingerprint>,
}
