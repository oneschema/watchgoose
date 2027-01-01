// SPDX-License-Identifier: MPL-2.0

use super::imp::SYNC_TIMEOUT;
use crate::{caller::Caller, error::CommandError};
use std::{
    fmt,
    time::{Duration, Instant},
};
use tokio::time::timeout;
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

    // <llm-prose>
    /// Returns `None` if the timeout expires, even if `work` finishes right after.
    // </llm-prose>
    pub(super) async fn run<F: Future>(
        self,
        work: F,
        caller: &Caller,
    ) -> Result<Option<F::Output>, CommandError> {
        // <llm-prose>
        // `timeout` starts `work` even with no time left. It also returns the output if
        // `work` finishes and the timeout expires before a poll, so we check `left` again
        // at the end.
        // </llm-prose>
        caller.check()?;
        let left = self.left();
        if left.is_zero() {
            return Ok(None);
        }
        let work = async { timeout(left, work).await.ok() };
        #[cfg(test)]
        let work = async { self.ended.run_until_cancelled(work).await.flatten() };
        let output = caller.unless_gone(work).await?;
        Ok(output.filter(|_| !self.left().is_zero()))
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
