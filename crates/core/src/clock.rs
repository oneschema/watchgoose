// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Detects when the system clock moves back. After a setback, a file can be written again
//! with the same timestamps, so watchy could miss the write.
// </llm-prose>

use crate::{
    dirs::DirSys,
    stat::{Stat, Timestamp},
};
use std::time::Duration;

// <llm-prose>
/// How far back the _start time_ (system clock minus uptime) can move beyond the allowed
/// drift. This allows for an interruption between clock reads and for `adjtime`, which on
/// illumos can slow the system clock by one part in 16.
// </llm-prose>
const TOLERANCE_NANOS: i128 = 1_000_000_000;

// <llm-prose>
/// NTP adjusts the system clock but not always uptime, so the start time can slowly move
/// back. We allow 1 millisecond per second of uptime, twice what NTP slews by.
// </llm-prose>
const UPTIME_FOR_EACH_DRIFT: i128 = 1_000;

// <llm-prose>
/// Without this limit, a call one day after the previous one would miss a setback of a
/// minute.
// </llm-prose>
const MOST_DRIFT_NANOS: i128 = 500_000_000;

// <llm-prose>
// `check` can miss a setback as large as this sum.
// </llm-prose>
const _: () = assert!(
    TOLERANCE_NANOS + MOST_DRIFT_NANOS
        < Timestamp::RACY_WINDOW_SECS as i128 * NANOS_PER_SEC
);

// <llm-prose>
/// Since the previous `check`, the system clock may have run fast by up to 1 second per 8
/// seconds of uptime. Programs such as chrony can slew by about one part in 12.
// </llm-prose>
const UPTIME_FOR_EACH_GAIN: i128 = 8;

const NANOS_PER_SEC: i128 = 1_000_000_000;

#[derive(Clone, Debug, Default)]
pub(crate) struct ClockWatch {
    started: Option<Started>,
    // <llm-prose>
    /// The latest time the system clock could have shown up to the last `check`. This can
    /// be later than any time we read from it.
    // </llm-prose>
    highest: Option<Timestamp>,
}

impl ClockWatch {
    pub(crate) fn check(&mut self, now: Moment) -> Option<Setback> {
        let as_of_now = Started { at: now.latest_start(), uptime: now.uptime_before };
        let before = self.started.replace(as_of_now)?;
        let passed = now.uptime_after.saturating_sub(before.uptime);
        let most_gained = nanos(passed) / UPTIME_FOR_EACH_GAIN;
        let without = timestamp(before.at + nanos(now.uptime_after) + most_gained);
        self.highest = self.highest.max(Some(without));
        // <llm-prose>
        // Without this `max`, setbacks that are each too small to report would never add
        // up to one that we report.
        // </llm-prose>
        let started = Started {
            at: as_of_now.at.max(before.at - before.drift_until(now.uptime_before)),
            ..as_of_now
        };
        // <llm-prose>
        // `started.at` comes from `latest_start`, but we compare it with
        // `earliest_start`, so an interruption between the reads can only make a setback
        // look larger.
        // </llm-prose>
        if started.at - now.earliest_start() > TOLERANCE_NANOS {
            // <llm-prose>
            // Returning early leaves `as_of_now` in `self.started`, so the next call
            // compares against the system clock after the setback.
            // </llm-prose>
            return Some(Setback {
                // <llm-prose>
                // In the worst case, the system clock was set back right after the
                // previous `check`.
                // </llm-prose>
                lowest: timestamp(
                    now.earliest_start() + nanos(before.uptime) - most_gained,
                ),
                without,
            });
        }
        self.started = Some(started);
        None
    }

    // <llm-prose>
    /// Call this before relying on the system clock, for example to trust a directory's
    /// mtime. Without it, the next `check` wouldn't notice if the system clock was set
    /// forward and then back again.
    // </llm-prose>
    pub(crate) fn rely_on(&mut self, now: Moment) {
        let started = self.started.as_mut().expect("`check` is called before `rely_on`");
        started.at = started.at.max(now.latest_start());
    }

    pub(crate) fn highest(&self, now: Moment) -> Timestamp {
        self.highest.map_or(now.clock, |highest| highest.max(now.clock))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Setback {
    // <llm-prose>
    /// The earliest time the system clock could have shown after the setback.
    // </llm-prose>
    pub(crate) lowest: Timestamp,
    // <llm-prose>
    /// The latest time the system clock could have shown if it hadn't been set back.
    // </llm-prose>
    pub(crate) without: Timestamp,
}

impl Setback {
    // <llm-prose>
    /// Returns whether a file with this metadata could be changed after the setback and
    /// keep the same timestamps.
    // </llm-prose>
    pub(crate) fn can_repeat(self, stat: &Stat) -> bool {
        stat.is_racy_when_observed_at(self.lowest)
            // <llm-prose>
            // The call above ignores an mtime far after `lowest`. On file systems such as
            // FAT, a write sets only the mtime, so a write before the setback could have
            // left an mtime up to `without`.
            // </llm-prose>
            || stat.mtime.is_racy_when_observed_at(self.lowest)
                && stat.mtime <= self.without
    }
}

// <llm-prose>
/// A reading of the system clock between two readings of uptime.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub struct Moment {
    pub(crate) uptime_before: Duration,
    pub(crate) clock: Timestamp,
    pub(crate) uptime_after: Duration,
}

impl Moment {
    // <llm-prose>
    /// Creates a `Moment` for a [`Platform`](crate::platform::Platform) that reads the
    /// system clock itself. Read the three values in this order.
    // </llm-prose>
    pub fn new(
        uptime_before: Duration,
        clock: Timestamp,
        uptime_after: Duration,
    ) -> Self {
        Self { uptime_before, clock, uptime_after }
    }

    pub(crate) fn now<D: DirSys>(dirs: &mut D) -> Self {
        Self::new(dirs.uptime(), dirs.now(), dirs.uptime())
    }

    fn latest_start(self) -> i128 {
        self.start(self.uptime_before)
    }

    fn earliest_start(self) -> i128 {
        self.start(self.uptime_after)
    }

    fn start(self, uptime: Duration) -> i128 {
        i128::from(self.clock.secs) * NANOS_PER_SEC + i128::from(self.clock.nanos)
            - nanos(uptime)
    }
}

#[derive(Clone, Copy, Debug)]
struct Started {
    at: i128,
    uptime: Duration,
}

impl Started {
    fn drift_until(self, uptime: Duration) -> i128 {
        let passed = uptime.saturating_sub(self.uptime);
        (nanos(passed) / UPTIME_FOR_EACH_DRIFT).min(MOST_DRIFT_NANOS)
    }
}

fn nanos(uptime: Duration) -> i128 {
    i128::try_from(uptime.as_nanos()).expect("an uptime fits")
}

fn timestamp(nanos: i128) -> Timestamp {
    let part = |nanos| i64::try_from(nanos).expect("the time is close to the clock's");
    Timestamp::from_raw(
        part(nanos.div_euclid(NANOS_PER_SEC)),
        part(nanos.rem_euclid(NANOS_PER_SEC)),
    )
}
