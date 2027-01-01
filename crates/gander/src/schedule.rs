// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! `Schedule` never reads the current time itself, so tests can supply any `Instant`.
// </llm-prose>

use crate::stats::{self, CheckStatus};
use std::time::{Duration, Instant};
use watchgoose_core::{
    engine::{CrawlReason, SyncMode},
    ports::SETTLE,
};

// <llm-prose>
/// Without this delay, continuous changes would keep the root's task syncing nonstop.
// </llm-prose>
const EVENTS_INTERVAL: Duration = Duration::from_millis(50);
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
// <llm-prose>
/// Linux and illumos generate no event when a directory above the root is renamed. Every
/// sync looks up the root's path again, so syncing at least this often while a caller
/// waits with `Checks::WhenDue` lets it find out.
// </llm-prose>
const ROOT_INTERVAL: Duration = Duration::from_secs(1);
// <llm-prose>
/// The shortest pause between the end of a background check or crawl and the next check:
/// 10 seconds, or 30 seconds on illumos.
///
/// Only the first check after events are lost can run sooner.
// </llm-prose>
// <llm-prose>
// On illumos, gander counts a path as covered only after watching it for `SETTLE`.
// Spacing checks by `SETTLE` means each check can cover everything the previous one
// watched.
// </llm-prose>
pub const CHECK_INTERVAL: Duration =
    if cfg!(target_os = "illumos") { SETTLE } else { Duration::from_secs(10) };
const MAX_REST: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Demand {
    pub(crate) requested: Option<Requested>,
    pub(crate) waiting: Option<Checks>,
    pub(crate) view: ViewFacts,
}

impl Demand {
    fn wants_checks(&self) -> bool {
        self.waiting.is_some_and(Checks::are_wanted)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ViewFacts {
    pub(crate) is_failing: bool,
    pub(crate) has_lost_events: bool,
    pub(crate) needs_check: bool,
    // <llm-prose>
    /// Start time of the newest sync that found every earlier change reported by events.
    // </llm-prose>
    pub(crate) caught_up_at: Option<Instant>,
}

// <llm-prose>
/// Variants are ordered so each one finds everything the earlier ones do.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Requested {
    Events,
    Normal,
    Crawl,
}

impl Requested {
    fn mode(self) -> SyncMode {
        match self {
            Self::Events => SyncMode::Events,
            Self::Normal => SyncMode::Normal,
            Self::Crawl => SyncMode::Crawl,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Checks {
    Never,
    WhenDue,
}

impl Checks {
    pub(crate) fn are_wanted(self) -> bool {
        match self {
            Self::WhenDue => true,
            Self::Never => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncOutcome {
    Worked {
        // <llm-prose>
        /// Duration spent looking at the tree, excluding the wait for events.
        // </llm-prose>
        took: Duration,
        crawl: Option<CrawlReason>,
        // <llm-prose>
        /// Whether the view still has doubts that waiting callers haven't heard about
        /// (see `Store::has_doubts`).
        // </llm-prose>
        has_doubts: bool,
    },
    Failed,
}

#[derive(Debug)]
pub(crate) struct Schedule {
    // <llm-prose>
    /// When an `EventsOnly` sync is due: for the first sync, new events, or a retry after
    /// failure.
    // </llm-prose>
    events_due: Option<Instant>,
    last_sync: Instant,
    // <llm-prose>
    /// We store a timestamp rather than a `bool` because a use during a running check
    /// must still trigger another check.
    // </llm-prose>
    last_use: Option<Instant>,
    // <llm-prose>
    /// Crawls update this too, unless the crawl happened only because the root changed
    /// (`CrawlReason::RootChanged`) or left doubts (because only a check announces
    /// doubts).
    // </llm-prose>
    last_check: Option<LastCheck>,
    // <llm-prose>
    /// Non-crawl checks update this pause, along with background crawls that ran only
    /// because the root changed (`CrawlReason::RootChanged`). Other crawls don't, because
    /// a crawl can take much longer than a check and would needlessly delay the next
    /// check.
    // </llm-prose>
    rest: Duration,
    // <llm-prose>
    /// Pause that replaces `rest` when events are lost again, doubling with each
    /// consecutive crawl for lost events.
    // </llm-prose>
    recovery_rest: Option<Duration>,
}

impl Schedule {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            events_due: Some(now),
            last_sync: now,
            last_use: None,
            last_check: None,
            rest: CHECK_INTERVAL,
            recovery_rest: None,
        }
    }

    // <llm-prose>
    /// A due check takes priority over waiting queries, so nonstop queries can't postpone
    /// checks forever. It also answers those queries, except that a query asking for
    /// `Requested::Crawl` still needs its crawl afterwards unless events were lost.
    ///
    /// Unless events were lost, a regular sync runs before the check. Without it, a check
    /// right after a large checkout would count the time for all of those files and push
    /// the next check minutes away. That sync also answers waiting queries before a slow
    /// check starts.
    // </llm-prose>
    pub(crate) fn due(&self, now: Instant, demand: Demand) -> Option<SyncMode> {
        let is_due = |at: &Instant| *at <= now;
        let requested = demand.requested.map(Requested::mode);
        let Some(check) = self.next_check(demand).filter(is_due) else {
            let events = self.next_events(demand).filter(is_due);
            return requested.or(events.map(|_| SyncMode::EventsOnly));
        };
        let has_caught_up =
            demand.view.caught_up_at.is_some_and(|started| started >= check);
        if has_caught_up || demand.view.has_lost_events {
            Some(SyncMode::Check)
        } else {
            Some(requested.unwrap_or(SyncMode::Events))
        }
    }

    pub(crate) fn next(&self, demand: Demand) -> Option<Instant> {
        self.next_check(demand).into_iter().chain(self.next_events(demand)).min()
    }

    pub(crate) fn check_status(&self, demand: Demand, now: Instant) -> CheckStatus {
        let ago = |at| now.saturating_duration_since(at);
        CheckStatus {
            last: self.last_check.map(|LastCheck { started, ended, took }| {
                stats::LastCheck {
                    started_ago: ago(started),
                    ended_ago: ago(ended),
                    took,
                }
            }),
            next_due_in: self
                .next_check(demand)
                .map(|due| due.saturating_duration_since(now)),
            pause: self.rest,
        }
    }

    pub(crate) fn note_use(&mut self, now: Instant) {
        self.last_use = Some(now);
    }

    fn next_check(&self, demand: Demand) -> Option<Instant> {
        // <llm-prose>
        // A failed check doesn't advance `last_check`, so otherwise it would stay due
        // immediately.
        // </llm-prose>
        if demand.view.is_failing {
            return None;
        }
        let last_check = self.last_check?.ended;
        let is_in_use = demand.wants_checks() || self.last_use.is_some();
        let rest = if demand.wants_checks() && demand.view.has_lost_events {
            self.rest_before_recovery()
        } else if is_in_use && demand.view.needs_check {
            match self.recovery_rest {
                Some(rest) if demand.view.has_lost_events => rest,
                Some(_) | None => self.rest,
            }
        } else {
            return None;
        };
        last_check.checked_add(rest)
    }

    // <llm-prose>
    /// Usually there is no pause, so callers don't wait to hear about changes missing
    /// from the view. However, events can be lost again during that crawl (and on
    /// illumos, gander may have to assume they were), so `recovery_rest` keeps the root's
    /// task from crawling repeatedly.
    // </llm-prose>
    fn rest_before_recovery(&self) -> Duration {
        self.recovery_rest.unwrap_or(Duration::ZERO)
    }

    // <llm-prose>
    /// Returns false during the pause after a crawl for lost events. That way callers
    /// still hear about changes even though the view can be missing some, instead of
    /// hearing nothing for up to `MAX_REST`.
    // </llm-prose>
    pub(crate) fn owes_crawl(&self, view: ViewFacts, now: Instant) -> bool {
        let rest = self.rest_before_recovery();
        let is_resting = self.last_check.is_some_and(|last| now < last.ended + rest);
        view.has_lost_events && !is_resting
    }

    fn next_events(&self, demand: Demand) -> Option<Instant> {
        let root_due = demand.wants_checks().then(|| self.last_sync + ROOT_INTERVAL);
        self.events_due.into_iter().chain(root_due).min()
    }

    // <llm-prose>
    /// Returns false in two cases:
    ///
    /// - An `EventsOnly` sync is due soon, because unread events would make waiting for
    ///   them return over and over until that sync runs.
    /// - Syncs are failing, because new events must not pull the next retry forward.
    // </llm-prose>
    pub(crate) fn listens_for_events(&self, view: ViewFacts, now: Instant) -> bool {
        let is_due_soon = self.events_due.is_some_and(|due| due <= now + EVENTS_INTERVAL);
        !view.is_failing && !is_due_soon
    }

    pub(crate) fn note_events(&mut self) {
        self.events_due = Some(self.last_sync + EVENTS_INTERVAL);
    }

    pub(crate) fn note_sync(
        &mut self,
        mode: SyncMode,
        outcome: SyncOutcome,
        started: Instant,
        ended: Instant,
    ) {
        self.last_sync = ended;
        match outcome {
            SyncOutcome::Worked { took, crawl, has_doubts } => {
                self.events_due = None;
                // <llm-prose>
                // Crawling only because the root changed doesn't count as recovering from
                // lost events.
                // </llm-prose>
                let crawl = crawl.filter(|&reason| match reason {
                    CrawlReason::RootChanged => false,
                    CrawlReason::FirstSync
                    | CrawlReason::Requested
                    | CrawlReason::EventsLost(_) => true,
                });
                let has_looked_at_all = mode == SyncMode::Check || crawl.is_some();
                if has_looked_at_all && !has_doubts {
                    self.last_use = self.last_use.filter(|used| *used > started);
                    self.last_check = Some(LastCheck { started, ended, took });
                    self.note_check(crawl, took);
                }
            }
            SyncOutcome::Failed => {
                self.events_due = Some(ended + RETRY_INTERVAL);
            }
        }
    }

    fn note_check(&mut self, crawl: Option<CrawlReason>, took: Duration) {
        match crawl {
            Some(CrawlReason::FirstSync) => self.recovery_rest = None,
            // <llm-prose>
            // We don't reset `recovery_rest` here. Otherwise, a caller that repeatedly
            // requests crawls during which events are lost could keep all waiting callers
            // from hearing anything.
            // </llm-prose>
            Some(CrawlReason::Requested) => {}
            Some(CrawlReason::EventsLost(_)) => {
                let rest = self.recovery_rest.map_or(CHECK_INTERVAL, |rest| rest * 2);
                self.recovery_rest = Some(rest.min(MAX_REST));
            }
            Some(CrawlReason::RootChanged) | None => {
                self.recovery_rest = None;
                self.rest = rest_after(took);
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct LastCheck {
    started: Instant,
    ended: Instant,
    took: Duration,
}

// <llm-prose>
/// Caps a check's CPU use when choosing the pause after it:
///
/// - Up to 1.2 seconds, the pause is `100 * took` (at least `CHECK_INTERVAL`), so checks
///   use at most 1% of a CPU core.
/// - Up to about 13 seconds, the pause is `MAX_REST`, so a slow check doesn't delay the
///   next one for long.
/// - Above that, the pause is `9 * took`, so checks use at most 10% of a core.
// </llm-prose>
fn rest_after(took: Duration) -> Duration {
    let longest = took.saturating_mul(9).max(MAX_REST);
    took.saturating_mul(100).clamp(CHECK_INTERVAL, longest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegel::{TestCase, generators as gs};
    use watchgoose_core::platform::LossReason;

    const WORKED: SyncOutcome =
        SyncOutcome::Worked { took: Duration::ZERO, crawl: None, has_doubts: false };
    const LOST: CrawlReason = CrawlReason::EventsLost(LossReason::EventsDropped);
    const LATE: CrawlReason = CrawlReason::EventsLost(LossReason::TimedOut);

    const NO_FACTS: ViewFacts = ViewFacts {
        is_failing: false,
        has_lost_events: false,
        needs_check: false,
        caught_up_at: None,
    };
    const NOTHING: Demand = Demand { requested: None, waiting: None, view: NO_FACTS };
    const UNCOVERED: Demand =
        Demand { view: ViewFacts { needs_check: true, ..NO_FACTS }, ..NOTHING };
    const WAITING: Demand = Demand { waiting: Some(Checks::WhenDue), ..NOTHING };
    const WAITING_FOR_UNCOVERED: Demand =
        Demand { waiting: Some(Checks::WhenDue), ..UNCOVERED };

    fn failing(demand: Demand) -> Demand {
        Demand { view: ViewFacts { is_failing: true, ..demand.view }, ..demand }
    }

    fn lossy(demand: Demand) -> Demand {
        Demand { view: ViewFacts { has_lost_events: true, ..demand.view }, ..demand }
    }

    fn caught_up(demand: Demand, at: Instant) -> Demand {
        Demand { view: ViewFacts { caught_up_at: Some(at), ..demand.view }, ..demand }
    }

    fn millis(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    fn started(start: Instant) -> Schedule {
        let mut schedule = Schedule::new(start);
        assert_eq!(schedule.due(start, NOTHING), Some(SyncMode::EventsOnly));
        let first = SyncOutcome::Worked {
            took: Duration::ZERO,
            crawl: Some(CrawlReason::FirstSync),
            has_doubts: false,
        };
        schedule.note_sync(SyncMode::EventsOnly, first, start, start);
        schedule
    }

    #[test]
    fn nothing_is_due_while_nobody_uses_the_root() {
        let start = Instant::now();
        let mut schedule = started(start);
        assert_eq!(schedule.next(UNCOVERED), None);
        assert!(schedule.listens_for_events(NO_FACTS, start));
        schedule.note_events();
        assert_eq!(schedule.next(UNCOVERED), Some(start + millis(50)));
        assert!(
            !schedule.listens_for_events(NO_FACTS, start),
            "a sync is due soon anyway"
        );
    }

    #[test]
    fn each_use_is_followed_by_one_check() {
        let start = Instant::now();
        let mut schedule = started(start);
        schedule.note_use(start);
        assert_eq!(schedule.next(NOTHING), None, "there is nothing to check");
        let due = start + CHECK_INTERVAL;
        assert_eq!(schedule.next(UNCOVERED), Some(due));
        assert_eq!(schedule.due(due, UNCOVERED), Some(SyncMode::Events));
        schedule.note_sync(SyncMode::Events, WORKED, due, due);
        let caught_up = caught_up(UNCOVERED, due);
        assert_eq!(schedule.due(due, caught_up), Some(SyncMode::Check));
        schedule.note_sync(SyncMode::Check, WORKED, due, due);
        assert_eq!(schedule.next(UNCOVERED), None);
        assert_eq!(
            schedule.next_check(WAITING_FOR_UNCOVERED),
            Some(due + CHECK_INTERVAL)
        );
    }

    #[test]
    fn a_failed_sync_is_retried_after_a_second() {
        let start = Instant::now();
        let mut schedule = started(start);
        schedule.note_sync(SyncMode::Events, SyncOutcome::Failed, start, start);
        for demand in [NOTHING, WAITING, WAITING_FOR_UNCOVERED].map(failing) {
            assert_eq!(schedule.next(demand), Some(start + millis(1000)), "{demand:?}");
        }
        let retry = start + millis(1000);
        let is_failing = failing(NOTHING).view;
        assert!(!schedule.listens_for_events(is_failing, start));
        assert!(!schedule.listens_for_events(is_failing, start + millis(100)));
        schedule.note_sync(SyncMode::EventsOnly, WORKED, retry, retry);
        assert!(schedule.listens_for_events(NO_FACTS, retry));
    }

    #[test]
    fn many_events_before_a_check_dont_put_off_the_next_one() {
        let start = Instant::now();
        let mut schedule = started(start);
        let due = start + CHECK_INTERVAL;
        assert_eq!(schedule.due(due, WAITING_FOR_UNCOVERED), Some(SyncMode::Events));
        let took = millis(1500);
        let outcome = SyncOutcome::Worked { took, crawl: None, has_doubts: false };
        let ended = due + took;
        schedule.note_sync(SyncMode::Events, outcome, due, ended);
        let demand = caught_up(WAITING_FOR_UNCOVERED, due);
        assert_eq!(schedule.due(ended, demand), Some(SyncMode::Check));
        schedule.note_sync(SyncMode::Check, WORKED, ended, ended);
        let next = schedule.next_check(WAITING_FOR_UNCOVERED);
        assert_eq!(next, Some(ended + CHECK_INTERVAL));
    }

    #[test]
    fn a_check_follows_its_catch_up_after_a_delay() {
        let start = Instant::now();
        let mut schedule = started(start);
        let due = start + CHECK_INTERVAL;
        assert_eq!(schedule.due(due, WAITING_FOR_UNCOVERED), Some(SyncMode::Events));
        schedule.note_sync(SyncMode::Events, WORKED, due, due);
        let later = due + millis(500);
        let caught_up = caught_up(WAITING_FOR_UNCOVERED, due);
        assert_eq!(schedule.due(later, caught_up), Some(SyncMode::Check));
    }

    #[test]
    fn a_due_check_also_answers_queries() {
        let start = Instant::now();
        let mut schedule = started(start);
        let events = Demand { requested: Some(Requested::Events), ..UNCOVERED };
        let normal = Demand { requested: Some(Requested::Normal), ..UNCOVERED };
        let crawl = Demand { requested: Some(Requested::Crawl), ..UNCOVERED };
        schedule.note_use(start);
        assert_eq!(schedule.due(start, events), Some(SyncMode::Events));
        assert_eq!(schedule.due(start, normal), Some(SyncMode::Normal));
        let due = start + CHECK_INTERVAL;
        assert_eq!(schedule.due(due, events), Some(SyncMode::Events));
        assert_eq!(schedule.due(due, normal), Some(SyncMode::Normal));
        schedule.note_sync(SyncMode::Normal, WORKED, due, due);
        for demand in [events, normal] {
            let caught_up = caught_up(demand, due);
            assert_eq!(schedule.due(due, caught_up), Some(SyncMode::Check));
        }
        assert_eq!(schedule.due(due, crawl), Some(SyncMode::Crawl));
    }

    #[test]
    fn slow_checks_are_rare() {
        let start = Instant::now();
        let interval = |mode, crawl, took| {
            let mut schedule = started(start);
            let outcome = SyncOutcome::Worked { took, crawl, has_doubts: false };
            // <llm-prose>
            // Time spent waiting for events must not lengthen the pause.
            // </llm-prose>
            let end = start + 10 * took;
            schedule.note_sync(mode, outcome, start, end);
            let next = schedule.next_check(WAITING_FOR_UNCOVERED);
            next.expect("somebody waits").duration_since(end)
        };
        for (took, expected) in [
            (Duration::ZERO, CHECK_INTERVAL),
            (millis(1_000), Duration::from_secs(100)),
            (millis(1_200), Duration::from_secs(120)),
            (millis(13_000), Duration::from_secs(120)),
            (millis(60_000), Duration::from_secs(540)),
        ] {
            assert_eq!(interval(SyncMode::Check, None, took), expected, "{took:?}");
        }
        for reason in [CrawlReason::FirstSync, CrawlReason::Requested, LOST] {
            let interval = interval(SyncMode::Crawl, Some(reason), millis(60_000));
            assert_eq!(interval, CHECK_INTERVAL, "{reason:?}");
        }
    }

    #[test]
    fn a_check_is_due_as_soon_as_events_are_lost() {
        let start = Instant::now();
        let mut schedule = started(start);
        let checked = start + millis(8000);
        let took = millis(8000);
        let slow = SyncOutcome::Worked { took, crawl: None, has_doubts: false };
        schedule.note_sync(SyncMode::Check, slow, start, checked);
        let noted = checked + millis(50);
        schedule.note_sync(SyncMode::EventsOnly, WORKED, noted, noted);
        assert_eq!(schedule.due(noted, lossy(WAITING)), Some(SyncMode::Check));
        let without_checks =
            Demand { waiting: Some(Checks::Never), ..WAITING_FOR_UNCOVERED };
        assert_eq!(schedule.due(noted, lossy(without_checks)), None, "nobody needs it");
    }

    #[test]
    fn crawls_for_lost_events_get_rarer_if_each_one_loses_events() {
        let start = Instant::now();
        let mut schedule = started(start);
        let lost_again = SyncOutcome::Worked {
            took: millis(8000),
            crawl: Some(LOST),
            has_doubts: false,
        };
        let mut now = start;
        let mut rests = Vec::new();
        for _ in 0..6 {
            schedule.note_sync(SyncMode::Check, lost_again, now, now);
            let next = schedule.next_check(lossy(WAITING)).expect("events were lost");
            let uncovered = schedule.next_check(lossy(WAITING_FOR_UNCOVERED));
            assert_eq!(uncovered, Some(next));
            assert_eq!(schedule.due(next, lossy(WAITING)), Some(SyncMode::Check));
            rests.push(next - now);
            now = next;
        }
        let doubled = if cfg!(target_os = "illumos") {
            [30, 60, 120, 120, 120, 120]
        } else {
            [10, 20, 40, 80, 120, 120]
        };
        assert_eq!(rests, doubled.map(Duration::from_secs));

        schedule.note_sync(SyncMode::Check, WORKED, now, now);
        schedule.note_sync(SyncMode::EventsOnly, WORKED, now, now);
        assert_eq!(schedule.due(now, lossy(WAITING)), Some(SyncMode::Check));
    }

    #[test]
    fn a_crawl_that_leaves_doubts_doesnt_replace_a_check() {
        let start = Instant::now();
        let mut schedule = started(start);
        let due = start + CHECK_INTERVAL;
        assert_eq!(schedule.due(due, WAITING_FOR_UNCOVERED), Some(SyncMode::Events));
        let late = SyncOutcome::Worked {
            took: Duration::ZERO,
            crawl: Some(LATE),
            has_doubts: true,
        };
        schedule.note_sync(SyncMode::Events, late, due, due);
        let demand = caught_up(WAITING_FOR_UNCOVERED, due);
        assert_eq!(schedule.due(due, demand), Some(SyncMode::Check));
    }

    #[derive(Clone, Copy, Debug)]
    struct Limits {
        look: Duration,
        other_sync: Duration,
        delay: Duration,
    }

    impl Limits {
        // <llm-prose>
        /// The bound _B_ from "Uncovered paths and checks" in `docs/design.md`.
        // </llm-prose>
        fn bound(self) -> Duration {
            let missed_by = self.look;
            let rest = Duration::from_secs(120).max(9 * self.look);
            let running_job = self.other_sync + self.delay;
            let catch_up = self.other_sync + self.delay;
            missed_by + rest + running_job + catch_up + self.look
        }

        fn silence(self) -> Duration {
            2 * (self.look.max(self.other_sync) + self.delay)
        }
    }

    #[derive(Clone, Copy, Debug)]
    struct Look {
        started: Instant,
        ended: Instant,
        is_recovery: bool,
    }

    struct Simulation {
        limits: Limits,
        has_late_cookies: bool,
        has_uncovered: bool,
        doubted_since: Option<Instant>,
        can_doubt: bool,
        can_fail: bool,
        can_lose_events: bool,
        always_loses_events: bool,
        is_always_queried: bool,
        only_crawls: bool,
        now: Instant,
        schedule: Schedule,
        demand: Demand,
        waiting_since: Option<Instant>,
        used_since: Option<Instant>,
        silent_since: Option<Instant>,
        last_sync: Option<(Instant, SyncOutcome)>,
        last_failure: Option<Instant>,
        last_look: Option<Look>,
        last_check_took: Duration,
    }

    impl Simulation {
        fn new(tc: &TestCase, start: Instant) -> Self {
            let looks = vec![millis(400), millis(5_000), millis(300_000)];
            let syncs = vec![millis(400), millis(30_000)];
            let look = tc.draw(gs::sampled_from(looks));
            let other_sync = tc.draw(gs::sampled_from(syncs));
            let can_doubt = tc.draw(gs::booleans());
            let has_uncovered = tc.draw(gs::booleans());
            Self {
                has_late_cookies: tc.draw(gs::booleans()),
                has_uncovered,
                doubted_since: None,
                can_doubt,
                limits: Limits {
                    look,
                    other_sync: if can_doubt { other_sync.max(look) } else { other_sync },
                    delay: tc.draw(gs::sampled_from(vec![millis(0), millis(80)])),
                },
                can_fail: tc.draw(gs::booleans()),
                can_lose_events: tc.draw(gs::booleans()),
                always_loses_events: tc.draw(gs::booleans()),
                is_always_queried: tc.draw(gs::booleans()),
                only_crawls: tc.draw(gs::booleans()),
                now: start,
                schedule: Schedule::new(start),
                demand: if has_uncovered { UNCOVERED } else { NOTHING },
                waiting_since: None,
                used_since: None,
                silent_since: None,
                last_sync: None,
                last_failure: None,
                last_look: None,
                last_check_took: Duration::ZERO,
            }
        }

        fn in_use_since(&self) -> Option<Instant> {
            self.waiting_since.into_iter().chain(self.used_since).min()
        }

        // <llm-prose>
        /// The worst-case change arrives right after the last look starts, so the bound
        /// counts from `look.started` rather than `look.ended`.
        // </llm-prose>
        fn check_no_change_waits_too_long(&self) {
            let Some(look) = self.last_look else { return };
            let Some(in_use) = self.in_use_since() else { return };
            if !self.has_uncovered {
                return;
            }
            let since = look.started.max(in_use).max(self.last_failure.unwrap_or(in_use));
            let waited = self.now.saturating_duration_since(since);
            assert!(waited <= self.limits.bound(), "a change waited for {waited:?}");
        }

        fn check_no_doubt_waits_too_long(&self) {
            let Some(doubted) = self.doubted_since else { return };
            let Some(in_use) = self.in_use_since() else { return };
            let since = doubted.max(in_use).max(self.last_failure.unwrap_or(in_use));
            let waited = self.now.saturating_duration_since(since);
            assert!(waited <= self.limits.bound(), "a doubt waited for {waited:?}");
        }

        fn check_no_caller_is_ignored(&mut self) {
            let view = self.demand.view;
            let is_silent = self.demand.wants_checks()
                && !view.is_failing
                && self.last_look.is_some()
                && self.schedule.owes_crawl(view, self.now);
            if !is_silent {
                self.silent_since = None;
                return;
            }
            let silent = self.now - *self.silent_since.get_or_insert(self.now);
            assert!(
                silent <= self.limits.silence(),
                "callers heard nothing for {silent:?}"
            );
        }

        fn check_nothing_is_late(&self, due: Option<SyncMode>) {
            self.check_no_change_waits_too_long();
            self.check_no_doubt_waits_too_long();
            let Some((last_sync, _)) = self.last_sync else {
                assert_ne!(due, None, "the first sync is due");
                return;
            };
            let is_first_loss = self.demand.view.has_lost_events
                && self.last_look.is_some_and(|look| !look.is_recovery);
            if self.demand.requested == Some(Requested::Crawl) {
                let is_started =
                    [SyncMode::Crawl, SyncMode::Check].map(Some).contains(&due);
                assert!(is_started, "a crawl only waits for a due check: {due:?}");
            } else if self.demand.wants_checks()
                && is_first_loss
                && !self.demand.view.is_failing
            {
                assert_eq!(due, Some(SyncMode::Check), "a crawl is due immediately");
            }
            if self.demand.wants_checks() && self.now >= last_sync + millis(1000) {
                assert_ne!(due, None, "the path to the root is looked up again");
            }
        }

        fn check_nothing_is_early(&self, mode: SyncMode) {
            let Some((last_sync, outcome)) = self.last_sync else { return };
            match outcome {
                _ if self.demand.requested.is_some() && mode != SyncMode::Check => {}
                SyncOutcome::Failed => {
                    assert!(self.now >= last_sync + millis(1000), "{mode:?} fails often");
                }
                SyncOutcome::Worked { .. } if mode == SyncMode::Check => {
                    self.check_checks_are_rare();
                }
                SyncOutcome::Worked { .. } if mode == SyncMode::Events => {
                    let check = self.schedule.next_check(self.demand);
                    let check = check.expect("a check is planned");
                    assert!(check <= self.now, "the check is due");
                    let last = self.demand.view.caught_up_at;
                    assert!(last.is_none_or(|last| last < check), "one sync is enough");
                }
                SyncOutcome::Worked { .. } => {
                    assert!(self.now >= last_sync + millis(50), "syncs run too often");
                }
            }
        }

        fn check_checks_are_rare(&self) {
            assert!(self.in_use_since().is_some(), "an unused root isn't checked");
            assert!(self.demand.view.needs_check || self.demand.view.has_lost_events);
            let look = self.last_look.expect("the first sync is a crawl");
            let rest = self.now - look.ended;
            if self.demand.view.has_lost_events {
                assert!(!look.is_recovery || rest >= CHECK_INTERVAL);
                return;
            }
            let has_caught_up = self.demand.view.caught_up_at.is_some_and(|started| {
                started.saturating_duration_since(look.ended) >= CHECK_INTERVAL
            });
            assert!(has_caught_up, "a check follows another sync");
            assert!(rest >= CHECK_INTERVAL);
            let took = self.last_check_took;
            assert!(rest >= 9 * took, "checks use at most 10% of a core");
            if took <= millis(1_200) {
                assert!(rest >= 100 * took, "checks normally use at most 1% of a core");
            }
        }

        fn sync(&mut self, tc: &TestCase, mode: SyncMode) {
            let is_answered = mode != SyncMode::Check
                || self.demand.requested != Some(Requested::Crawl)
                || self.demand.view.has_lost_events;
            if self.demand.requested.is_some() && is_answered {
                self.demand.requested = None;
                self.schedule.note_use(self.now);
                self.used_since.get_or_insert(self.now);
            }
            let crawl = match mode {
                _ if self.last_look.is_none() => Some(CrawlReason::FirstSync),
                SyncMode::Crawl => Some(CrawlReason::Requested),
                SyncMode::Normal | SyncMode::Events | SyncMode::Check
                    if self.demand.view.has_lost_events =>
                {
                    Some(LOST)
                }
                SyncMode::Normal | SyncMode::Events | SyncMode::Check
                    if self.has_late_cookies && tc.draw(gs::booleans()) =>
                {
                    Some(LATE)
                }
                SyncMode::Normal
                | SyncMode::Events
                | SyncMode::Check
                | SyncMode::EventsOnly => None,
            };
            let looks_at_all = mode == SyncMode::Check || crawl.is_some();
            let settles_doubts = match crawl {
                Some(LOST | CrawlReason::FirstSync) => true,
                Some(_) | None => mode == SyncMode::Check,
            };
            let has_doubts = !settles_doubts
                && (self.doubted_since.is_some()
                    || self.can_doubt && tc.draw(gs::booleans()));
            let is_look = looks_at_all && !has_doubts;
            let limit =
                if looks_at_all { self.limits.look } else { self.limits.other_sync };
            let lasts = tc.draw(up_to(limit));
            let took = tc.draw(up_to(lasts));
            let is_loss_kept =
                mode == SyncMode::EventsOnly && self.demand.view.has_lost_events;
            let has_lost_events = is_loss_kept
                || self.can_lose_events
                    && (self.always_loses_events
                        || tc.draw(gs::integers::<u8>().max_value(4)) == 4);
            let has_failed =
                self.can_fail && tc.draw(gs::integers::<u8>().max_value(9)) == 9;
            let outcome = if has_failed {
                SyncOutcome::Failed
            } else {
                SyncOutcome::Worked { took, crawl, has_doubts }
            };
            let started = self.now;
            self.now += lasts;
            self.schedule.note_sync(mode, outcome, started, self.now);
            self.last_sync = Some((self.now, outcome));
            self.demand.view.is_failing = has_failed;
            self.check_no_change_waits_too_long();
            self.check_no_doubt_waits_too_long();
            if has_failed {
                self.last_failure = Some(self.now);
                self.demand.view.has_lost_events |= has_lost_events;
                if tc.draw(gs::booleans()) {
                    self.demand.view.caught_up_at = None;
                }
                return;
            }
            if mode != SyncMode::EventsOnly || crawl.is_some() {
                self.demand.view.caught_up_at = Some(started);
            }
            self.demand.view.has_lost_events = has_lost_events;
            self.doubted_since =
                has_doubts.then(|| self.doubted_since.unwrap_or(self.now));
            self.demand.view.needs_check = self.has_uncovered || has_doubts;
            if is_look {
                self.used_since = self.used_since.filter(|used| *used > started);
                let was_recovery = self.last_look.is_some_and(|look| look.is_recovery);
                let is_recovery = match crawl {
                    Some(CrawlReason::EventsLost(_)) => true,
                    Some(CrawlReason::Requested) => was_recovery,
                    Some(CrawlReason::FirstSync | CrawlReason::RootChanged) | None => {
                        false
                    }
                };
                self.last_look = Some(Look { started, ended: self.now, is_recovery });
                if crawl.is_none() {
                    self.last_check_took = took;
                }
            }
        }

        fn change_waiters(&mut self, tc: &TestCase) {
            let waiting = vec![None, None, Some(Checks::Never), Some(Checks::WhenDue)];
            self.demand.waiting = tc.draw(gs::sampled_from(waiting));
            self.waiting_since = self
                .demand
                .wants_checks()
                .then(|| self.waiting_since.unwrap_or(self.now));
        }
    }

    // <llm-prose>
    /// We often return `max` itself because the bound is close only when every step takes
    /// as long as it can.
    // </llm-prose>
    #[hegel::composite]
    fn up_to(tc: &TestCase, max: Duration) -> Duration {
        if tc.draw(gs::booleans()) {
            return max;
        }
        let max = u64::try_from(max.as_millis()).expect("the limits are short");
        millis(tc.draw(gs::integers::<u64>().max_value(max)))
    }

    #[hegel::test(test_cases = 5_000)]
    fn syncs_are_neither_late_nor_too_frequent(tc: TestCase) {
        let mut simulation = Simulation::new(&tc, Instant::now());
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(100)) {
            let is_queried = simulation.is_always_queried
                || tc.draw(gs::integers::<u8>().max_value(3)) == 3;
            if is_queried {
                let requested = match tc.draw(gs::integers::<u8>().max_value(15)) {
                    _ if simulation.only_crawls => Requested::Crawl,
                    15 => Requested::Crawl,
                    11..=14 => Requested::Events,
                    _ => Requested::Normal,
                };
                simulation.demand.requested = Some(requested);
            }
            let now = simulation.now;
            let demand = simulation.demand;
            let due = simulation.schedule.due(now, demand);
            simulation.check_nothing_is_late(due);
            simulation.check_no_caller_is_ignored();
            if let Some(mode) = due {
                simulation.check_nothing_is_early(mode);
                simulation.sync(&tc, mode);
                simulation.now += tc.draw(up_to(simulation.limits.delay));
                if tc.draw(gs::integers::<u8>().max_value(7)) == 7 {
                    simulation.change_waiters(&tc);
                }
                continue;
            }
            let nap = millis(1) + tc.draw(up_to(millis(600_000)));
            let next = simulation.schedule.next(demand);
            if let Some((last_sync, _)) = simulation.last_sync
                && demand.wants_checks()
            {
                let latest = last_sync + millis(1000);
                assert!(next.is_some_and(|next| next <= latest), "{next:?} is too late");
            }
            simulation.now = next.map_or(now + nap, |next| next.min(now + nap));
            let listens = simulation
                .schedule
                .listens_for_events(simulation.demand.view, simulation.now);
            if listens && tc.draw(gs::booleans()) {
                simulation.schedule.note_events();
            }
            if tc.draw(gs::integers::<u8>().max_value(7)) == 7 {
                simulation.change_waiters(&tc);
            }
        }
    }
}
