// SPDX-License-Identifier: MPL-2.0

use std::{
    future::pending,
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use tokio::time::{Instant, Interval, MissedTickBehavior, interval, sleep_until};

#[derive(Debug)]
pub(crate) struct Ticks(Option<Interval>);

impl Ticks {
    pub(crate) fn every(period: Option<Duration>) -> Self {
        Self(period.map(|period| {
            let mut ticks = interval(period);
            ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
            ticks
        }))
    }

    pub(crate) async fn tick(&mut self) {
        match &mut self.0 {
            Some(ticks) => {
                ticks.tick().await;
            }
            None => pending().await,
        }
    }

    pub(crate) async fn until<F: FnMut() -> bool>(&mut self, mut is_done: F) {
        while !is_done() {
            self.tick().await;
        }
    }
}

// <llm-prose>
/// Polling interval after `QUIET_AFTER` of quiet. A root's event buffer must not overflow
/// within this interval (see "Windows" in `docs/design.md`).
// </llm-prose>
const QUIET_PERIOD: Duration = Duration::from_millis(100);

const QUIET_AFTER: Duration = Duration::from_secs(5);

// <llm-prose>
/// Interval for a root's once-a-second job looking for changes without events. It must be
/// a multiple of `QUIET_PERIOD`.
// </llm-prose>
const LOOK_PERIOD: Duration = Duration::from_secs(1);

// <llm-prose>
/// Schedule for a root's task when nothing wakes it for new events.
///
/// Roots align their polls to multiples of their period from a shared instant so quiet
/// roots wake the process together. Their once-a-second jobs take turns instead, because
/// each runs on the blocking pool and running them at the same time would start a thread
/// for almost every root.
// </llm-prose>
#[derive(Debug)]
pub(crate) struct RootTicks {
    period: Option<Duration>,
    next: Instant,
    busy_until: Instant,
    // <llm-prose>
    /// How far before the end of a `LOOK_PERIOD` this root's turn falls.
    // </llm-prose>
    turn: Duration,
    next_look: Instant,
}

impl RootTicks {
    pub(crate) fn every(period: Option<Duration>) -> Self {
        static ROOTS: AtomicU32 = AtomicU32::new(0);
        let turns = (LOOK_PERIOD.as_millis() / QUIET_PERIOD.as_millis()) as u32;
        let turn = QUIET_PERIOD * (ROOTS.fetch_add(1, Ordering::Relaxed) % turns);
        let now = Instant::now();
        let mut ticks = Self {
            period,
            next: now,
            busy_until: now + QUIET_AFTER,
            turn,
            next_look: now,
        };
        ticks.note_look();
        ticks
    }

    pub(crate) fn is_look_due(&self) -> bool {
        Instant::now() >= self.next_look
    }

    pub(crate) fn note_look(&mut self) {
        self.next_look =
            next_multiple(Instant::now() + self.turn, LOOK_PERIOD) - self.turn;
    }

    pub(crate) fn note_activity(&mut self) {
        let Some(period) = self.period else { return };
        let now = Instant::now();
        self.busy_until = now + QUIET_AFTER;
        self.next = self.next.min(next_multiple(now, period));
    }

    // <llm-prose>
    /// The task's `select!` often drops this future early, so `self.next` must advance
    /// only after `sleep_until` returns, or polls would be skipped.
    // </llm-prose>
    pub(crate) async fn tick(&mut self) {
        let Some(period) = self.period else { return pending().await };
        sleep_until(self.next).await;
        let now = Instant::now();
        let period =
            if now < self.busy_until { period } else { QUIET_PERIOD.max(period) };
        self.next = next_multiple(now, period);
    }
}

// <llm-prose>
// A runtime's clock can be behind `SHARED`, for example in a test with its own paused
// clock.
// </llm-prose>
fn next_multiple(now: Instant, period: Duration) -> Instant {
    static SHARED: OnceLock<Instant> = OnceLock::new();
    let shared = *SHARED.get_or_init(|| now);
    match now.checked_duration_since(shared) {
        Some(since) => now + time_to_next_multiple(since, period),
        None => now + period,
    }
}

fn time_to_next_multiple(since: Duration, period: Duration) -> Duration {
    period - Duration::from_nanos_u128(since.as_nanos() % period.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn until_asks_once_at_the_start_and_then_after_each_tick() {
        let period = Duration::from_secs(1);
        let mut ticks = Ticks::every(Some(period));
        let started = Instant::now();
        let mut asked = 0;
        ticks
            .until(|| {
                asked += 1;
                asked == 4
            })
            .await;
        assert_eq!((asked, started.elapsed()), (4, period * 2));
    }

    const PERIOD: Duration = Duration::from_millis(50);

    async fn tick_times(
        ticks: &mut RootTicks,
        since: Instant,
        count: usize,
    ) -> Vec<u128> {
        let mut times = Vec::new();
        for _ in 0..count {
            ticks.tick().await;
            times.push(since.elapsed().as_millis());
        }
        times
    }

    #[tokio::test(start_paused = true)]
    async fn a_root_ticks_slower_after_a_quiet_time_and_fast_again_after_activity() {
        let start = Instant::now();
        next_multiple(start, PERIOD);
        let mut ticks = RootTicks::every(Some(PERIOD));
        let busy = tick_times(&mut ticks, start, 101).await;
        let expected: Vec<u128> = (0..=100).map(|tick| tick * 50).collect();
        assert_eq!(busy, expected);
        assert_eq!(tick_times(&mut ticks, start, 3).await, [5100, 5200, 5300]);
        tokio::time::advance(Duration::from_millis(20)).await;
        ticks.note_activity();
        assert_eq!(tick_times(&mut ticks, start, 3).await, [5350, 5400, 5450]);
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_roots_tick_together() {
        let start = Instant::now();
        next_multiple(start, PERIOD);
        let mut first = RootTicks::every(Some(PERIOD));
        tokio::time::advance(Duration::from_millis(137)).await;
        let mut second = RootTicks::every(Some(PERIOD));
        tokio::time::advance(QUIET_AFTER + Duration::from_millis(137)).await;
        let first = tick_times(&mut first, start, 4).await;
        let second = tick_times(&mut second, start, 3).await;
        assert_eq!(first[1..], [5300, 5400, 5500]);
        assert_eq!(second[1..], [5600, 5700]);
    }

    #[test]
    fn ticks_go_on_after_many_periods() {
        let millis = Duration::from_millis;
        for (since, expected) in [
            (millis(0), millis(50)),
            (millis(49), millis(1)),
            (millis(50), millis(50)),
            (PERIOD * u32::MAX + millis(120), millis(30)),
        ] {
            assert_eq!(time_to_next_multiple(since, PERIOD), expected, "{since:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn roots_take_turns_to_look() {
        next_multiple(Instant::now(), PERIOD);
        tokio::time::advance(LOOK_PERIOD * 3 + Duration::from_millis(37)).await;
        let mut roots: Vec<RootTicks> =
            (0..10).map(|_| RootTicks::every(Some(PERIOD))).collect();
        for _ in 0..3 {
            let noted = Instant::now();
            let mut due: Vec<Duration> = roots
                .iter_mut()
                .map(|root| {
                    root.note_look();
                    root.next_look - noted
                })
                .collect();
            due.sort();
            assert!(due.iter().all(|due| !due.is_zero() && *due <= LOOK_PERIOD));
            due.dedup();
            assert_eq!(due.len(), 10, "{due:?}");
            assert!(due.windows(2).all(|pair| pair[1] - pair[0] == QUIET_PERIOD));
            tokio::time::advance(Duration::from_millis(263)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_period_there_is_no_tick() {
        let mut ticks = RootTicks::every(None);
        ticks.note_activity();
        let ticked = tokio::time::timeout(Duration::from_secs(3600), ticks.tick()).await;
        assert!(ticked.is_err(), "no tick comes");
    }
}
