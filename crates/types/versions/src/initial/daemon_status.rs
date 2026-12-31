// SPDX-License-Identifier: MPL-2.0

use super::units::ByteSize;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProcessMemory {
    pub now: ByteSize,
    pub peak: ByteSize,
}
