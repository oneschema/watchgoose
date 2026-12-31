// SPDX-License-Identifier: MPL-2.0

use crate::{ProtocolVersion, latest::hello::RequestOptions};

impl From<ProtocolVersion> for RequestOptions {
    fn from(version: ProtocolVersion) -> Self {
        Self { protocol_version: Some(version), fingerprint: version.fingerprint() }
    }
}
