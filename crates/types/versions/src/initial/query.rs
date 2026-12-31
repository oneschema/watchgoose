// SPDX-License-Identifier: MPL-2.0

use super::{request::WatchId, units::Unsigned};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Clock {
    pub watch: WatchId,
    pub tick: Unsigned,
}
