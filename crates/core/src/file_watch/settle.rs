// SPDX-License-Identifier: MPL-2.0

use std::time::{Duration, Instant};

// <llm-prose>
/// How long a file has to stay unchanged before a waiting caller hears about a change.
///
/// The duration is private so callers can't add it to an `Instant` without checking for
/// overflow. Because a caller can pass any `Duration`, `last_change + settle` can
/// overflow, which means the file never settles.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub(super) struct Settle(Duration);

impl Settle {
    pub(super) fn new(settle: Duration) -> Self {
        Self(settle)
    }

    pub(super) fn due(self, last_change: Option<Instant>) -> Due {
        match last_change {
            Some(last) if !self.0.is_zero() => {
                last.checked_add(self.0).map_or(Due::Never, Due::At)
            }
            Some(_) | None => Due::Now,
        }
    }

    pub(super) fn is_over(self, last_change: Option<Instant>, now: Instant) -> bool {
        match self.due(last_change) {
            Due::Now => true,
            Due::At(end) => end <= now,
            Due::Never => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Due {
    Now,
    At(Instant),
    Never,
}
