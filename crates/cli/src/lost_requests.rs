// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Warns when Windows keeps memory for closed roots' event requests.
//!
//! Each closed root's request holds 1 MiB until it ends, or until the daemon exits if it
//! never does. At `LOST_REQUEST_LIMIT` such requests, no more roots can be watched, and
//! nothing else reports this.
// </llm-prose>

use gander::stats::{LOST_REQUEST_LIMIT, lost_request_blocks};
use std::{convert::Infallible, future::pending, mem, time::Duration};
use tokio::time::{Instant, MissedTickBehavior, interval};
use tracing::warn;

const INTERVAL: Duration = Duration::from_secs(20);

const PATIENCE: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
struct Warnings {
    above_zero_since: Option<Instant>,
    has_warned_late: bool,
    has_warned_at_limit: bool,
}

impl Warnings {
    fn check(&mut self, lost: usize, now: Instant) -> Option<String> {
        if lost == 0 {
            *self = Self::default();
            return None;
        }
        let since = *self.above_zero_since.get_or_insert(now);
        if lost < LOST_REQUEST_LIMIT {
            self.has_warned_at_limit = false;
        } else if !mem::replace(&mut self.has_warned_at_limit, true) {
            return Some(format!(
                "{lost} requests for file system events of closed roots never ended, \
                 which is the limit. Windows may still write to their memory \
                 ({lost} MiB), so it can't be freed, and no more roots can be \
                 watched. Restart the daemon to free it."
            ));
        }
        if now.duration_since(since) >= PATIENCE
            && !mem::replace(&mut self.has_warned_late, true)
        {
            return Some(format!(
                "{lost} requests for file system events of closed roots haven't ended \
                 for more than a minute. Windows may still write to their memory \
                 ({lost} MiB), so it can't be freed. At {LOST_REQUEST_LIMIT} such \
                 requests, no more roots can be watched. A restart of the daemon frees \
                 the memory."
            ));
        }
        None
    }
}

pub async fn warn_about_lost_requests() -> Infallible {
    if !cfg!(windows) {
        pending::<()>().await;
    }
    let mut ticks = interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut warnings = Warnings::default();
    loop {
        ticks.tick().await;
        if let Some(warning) = warnings.check(lost_request_blocks(), Instant::now()) {
            warn!("{warning}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_that_stays_above_zero_is_warned_about_once() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut warnings = Warnings::default();
        assert_eq!(warnings.check(0, at(0)), None);
        assert_eq!(warnings.check(2, at(20)), None, "a root was just closed");
        assert_eq!(warnings.check(1, at(40)), None);
        let warning = warnings.check(1, at(80)).expect("a minute has passed");
        assert!(warning.starts_with("1 requests"), "{warning}");
        assert!(warning.contains("restart"), "{warning}");
        assert_eq!(warnings.check(3, at(100)), None, "only once");
        assert_eq!(warnings.check(0, at(120)), None);
        assert_eq!(warnings.check(1, at(140)), None, "the minute starts again");
        assert!(warnings.check(1, at(200)).is_some());
    }

    #[test]
    fn the_limit_is_warned_about_at_once() {
        let now = Instant::now();
        let mut warnings = Warnings::default();
        let warning = warnings.check(LOST_REQUEST_LIMIT, now).expect("the limit");
        assert!(warning.contains("which is the limit"), "{warning}");
        assert!(warning.contains("Restart the daemon"), "{warning}");
        assert_eq!(warnings.check(LOST_REQUEST_LIMIT, now), None, "only once");
        assert_eq!(warnings.check(LOST_REQUEST_LIMIT - 1, now), None);
        assert!(warnings.check(LOST_REQUEST_LIMIT, now).is_some(), "it came back");
    }
}
