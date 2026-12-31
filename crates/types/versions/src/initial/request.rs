// SPDX-License-Identifier: MPL-2.0

use super::units::Unsigned;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct WatchId(pub Unsigned);
