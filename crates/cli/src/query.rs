// SPDX-License-Identifier: MPL-2.0

use std::time::Duration;

pub const DEFAULT_SYNC_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    AllowStale,
    Within(Duration),
}

impl Freshness {
    pub fn from_timeout(timeout: Duration) -> Self {
        if timeout.is_zero() { Self::AllowStale } else { Self::Within(timeout) }
    }
}
