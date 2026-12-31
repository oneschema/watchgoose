// SPDX-License-Identifier: MPL-2.0

use super::SYNC_TIMEOUT;
use std::{
    fmt,
    time::{Duration, Instant},
};
#[cfg(test)]
use tokio_util::sync::CancellationToken;

// <llm-prose>
/// Shares one timeout across several waits, giving each wait only the remaining time.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct TimeLimit {
    started: Instant,
    pub(super) timeout: Duration,
    // <llm-prose>
    /// Lets tests expire the timeout early. We leak the token so `TimeLimit` stays
    /// `Copy`.
    // </llm-prose>
    #[cfg(test)]
    pub(super) ended: &'static CancellationToken,
}

impl TimeLimit {
    // <llm-prose>
    /// A command's timeout runs from when its request arrived (see `Caller::asked`), so
    /// use this only for waits with their own timeout.
    // </llm-prose>
    pub(super) fn new(timeout: Duration) -> Self {
        Self::since(Instant::now(), timeout)
    }

    pub fn since(started: Instant, timeout: Duration) -> Self {
        Self {
            started,
            timeout,
            #[cfg(test)]
            ended: Box::leak(Box::default()),
        }
    }

    pub(super) fn left(self) -> Duration {
        #[cfg(test)]
        if self.ended.is_cancelled() {
            return Duration::ZERO;
        }
        self.timeout.saturating_sub(self.started.elapsed())
    }

    pub(super) fn or_default(limit: Option<Self>) -> Self {
        limit.unwrap_or_else(|| Self::new(SYNC_TIMEOUT))
    }

    #[cfg(test)]
    pub(crate) fn end(self) {
        self.ended.cancel();
    }
}

impl fmt::Display for TimeLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} milliseconds", self.timeout.as_millis())
    }
}
