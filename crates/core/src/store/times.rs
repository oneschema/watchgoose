// SPDX-License-Identifier: MPL-2.0

use super::Tick;
use std::sync::Arc;

// <llm-prose>
/// Whole seconds since the Unix epoch.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnixTime(pub i64);

// <llm-prose>
/// A tick paired with a time by which its changes were found.
///
/// `found_by` never decreases as ticks advance, even if the system clock moves back, so
/// it can be hours in the future. Don't show it as the time of a change.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub tick: Tick,
    pub found_by: UnixTime,
}

const MIN_COMPACT_LEN: usize = 1024;

#[derive(Clone, Debug)]
pub(super) struct Times {
    // <llm-prose>
    /// Each entry starts a run of ticks sharing one time, and both `tick` and `found_by`
    /// strictly increase.
    // </llm-prose>
    runs: Arc<Vec<Stamp>>,
    // <llm-prose>
    /// Because `compact` visits every path, we set this run-count threshold to at least
    /// twice the runs that remain.
    // </llm-prose>
    compact_at: usize,
}

impl Times {
    pub(super) fn new() -> Self {
        Self { runs: Arc::default(), compact_at: MIN_COMPACT_LEN }
    }

    // <llm-prose>
    /// `tick` must be newer than every previously recorded tick.
    ///
    /// If `time` is earlier than the last run's because the system clock moved back,
    /// `tick` keeps the last run's time so a client asking what changed since then still
    /// hears about it.
    // </llm-prose>
    pub(super) fn record(&mut self, tick: Tick, time: UnixTime) {
        if self.runs.last().is_none_or(|last| last.found_by < time) {
            Arc::make_mut(&mut self.runs).push(Stamp { tick, found_by: time });
        }
    }

    pub(super) fn stamp(&self, tick: Tick) -> Stamp {
        let later = self.runs.partition_point(|run| run.tick <= tick);
        let time = later.checked_sub(1).map(|index| self.runs[index].found_by);
        Stamp { tick, found_by: time.unwrap_or_default() }
    }

    // <llm-prose>
    /// Returns a tick before every change recorded at `time` or later.
    ///
    /// Returns `None` if every run is earlier than `time`, and the caller then uses the
    /// current tick.
    // </llm-prose>
    pub(super) fn last_tick_before(&self, time: UnixTime) -> Option<Tick> {
        let first = self.runs.partition_point(|run| run.found_by < time);
        self.runs.get(first).map(|run| Tick(run.tick.0 - 1))
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.runs.len()
    }

    pub(super) fn needs_compacting(&self) -> bool {
        self.runs.len() >= self.compact_at
    }

    // <llm-prose>
    /// `used` must include the tick of every change the caller can still report, or a
    /// client can miss a change. The last run is always kept because `record` needs its
    /// time.
    // </llm-prose>
    pub(super) fn compact<I: IntoIterator<Item = Tick>>(&mut self, used: I) {
        let mut is_used = vec![false; self.runs.len()];
        for tick in used {
            let later = self.runs.partition_point(|run| run.tick <= tick);
            if let Some(index) = later.checked_sub(1) {
                is_used[index] = true;
            }
        }
        if let Some(last) = is_used.last_mut() {
            *last = true;
        }
        let runs = self.runs.iter().zip(is_used);
        self.runs =
            Arc::new(runs.filter_map(|(run, is_used)| is_used.then_some(*run)).collect());
        self.compact_at = (2 * self.runs.len()).max(MIN_COMPACT_LEN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};

    fn times(runs: &[(u64, i64)]) -> Times {
        let mut times = Times::new();
        for (tick, secs) in runs {
            times.record(Tick(*tick), UnixTime(*secs));
        }
        times
    }

    #[test]
    fn a_time_includes_its_whole_second() {
        let times = times(&[(1, 10), (2, 10), (4, 12), (5, 11), (7, 13)]);
        let time_of = |tick| times.stamp(Tick(tick)).found_by;
        assert_eq!([1, 2, 4, 5, 7].map(time_of), [10, 10, 12, 12, 13].map(UnixTime));
        for (secs, expected) in [
            (10, Some(Tick(0))),
            (11, Some(Tick(3))),
            (12, Some(Tick(3))),
            (13, Some(Tick(6))),
            (14, None),
        ] {
            assert_eq!(times.last_tick_before(UnixTime(secs)), expected, "{secs}");
        }
    }

    #[hegel::test(test_cases = 2_000)]
    fn a_change_is_newer_than_every_time_up_to_its_own(tc: TestCase) {
        let mut times = Times::new();
        let mut kept: Vec<Stamp> = Vec::new();
        let mut time = 0;
        for tick in 1..=tc.draw(gs::integers::<u64>().max_value(30)) {
            time += tc.draw(gs::integers::<i64>().min_value(-3).max_value(3));
            times.record(Tick(tick), UnixTime(time));
            let stamp = times.stamp(Tick(tick));
            assert!(stamp.found_by >= UnixTime(time));
            kept.push(stamp);
            if tc.draw(gs::integers::<u8>().max_value(5)) == 0 {
                kept.retain(|_| tc.draw(gs::booleans()));
                times.compact(kept.iter().map(|stamp| stamp.tick));
            }
            for change in &kept {
                assert_eq!(times.stamp(change.tick), *change);
                for time in (-100..100).map(UnixTime) {
                    let before = times.last_tick_before(time).unwrap_or(Tick(tick));
                    assert_eq!(before < change.tick, time <= change.found_by, "{time:?}");
                }
            }
        }
    }

    #[test]
    fn only_times_that_are_used_are_kept() {
        let mut times = times(&[(1, 10), (3, 11), (5, 12), (7, 13)]);
        times.compact([Tick(4)]);
        assert_eq!(times.stamp(Tick(4)).found_by, UnixTime(11));
        assert_eq!(times.runs.len(), 2);
        assert!(times.last_tick_before(UnixTime(11)) < Some(Tick(4)));
        assert!(times.last_tick_before(UnixTime(12)) >= Some(Tick(4)));
    }
}
