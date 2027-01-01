// SPDX-License-Identifier: MPL-2.0

use super::time::{Clock, local_time};
use watchgoose_types::stat::Timestamp;

pub fn build(version: &str, modified: Option<Timestamp>, clock: &Clock) -> String {
    match modified.and_then(|modified| development_build(modified, clock)) {
        Some(build) => format!("{version} ({build})"),
        None => version.to_owned(),
    }
}

pub fn development_build(modified: Timestamp, clock: &Clock) -> Option<String> {
    Some(format!(
        "development build, program file modified {}",
        local_time(modified, clock)?
    ))
}
