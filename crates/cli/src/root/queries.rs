// SPDX-License-Identifier: MPL-2.0

use crate::{
    caller::Caller,
    value::{Value, count, ms, precise_ms},
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use tokio::sync::{
    Notify,
    mpsc::{self, error::TrySendError},
    watch,
};
use watchgoose_types::{
    root_status::{QueryStatus, QueryTimes},
    units::ProcessId,
};

const MOST_RECENT: usize = 20;
const USUAL_FROM: usize = 256;
pub(super) const MAX_UNREAD: usize = 256;

// <llm-prose>
/// Waking the root's task on every query adds about 9% CPU time for small queries, so the
/// task drains this channel only when somebody asks or when it is half full.
// </llm-prose>
#[derive(Debug)]
pub(super) struct StartedQueries {
    unread: mpsc::Sender<watch::Receiver<QueryRecord>>,
    is_half_full: Notify,
    not_recorded: AtomicUsize,
}

impl StartedQueries {
    #[expect(clippy::disallowed_methods, reason = "nobody waits for a record")]
    pub(super) fn new() -> (Self, Queries) {
        let (sender, unread) = mpsc::channel(MAX_UNREAD);
        let started = Self {
            unread: sender,
            is_half_full: Notify::new(),
            not_recorded: AtomicUsize::new(0),
        };
        let queries = Queries {
            unread,
            recorded: 0,
            running: Vec::new(),
            recent: Vec::new(),
            answered: AnsweredQueries::default(),
        };
        (started, queries)
    }

    pub(super) fn add(
        &self,
        caller: &Caller,
        started: Instant,
        step: Step,
    ) -> QueryProgress {
        let (progress, query) = watch::channel(QueryRecord {
            client: caller.pid,
            started,
            settled: started,
            step,
            ended: None,
            files: None,
        });
        match self.unread.try_send(query) {
            Ok(()) if self.unread.capacity() <= MAX_UNREAD / 2 => {
                self.is_half_full.notify_one();
            }
            Ok(()) | Err(TrySendError::Closed(_)) => {}
            Err(TrySendError::Full(_)) => {
                self.not_recorded.fetch_add(1, Ordering::Relaxed);
            }
        }
        QueryProgress(progress)
    }

    pub(super) async fn half_full(&self) {
        self.is_half_full.notified().await;
    }

    pub(super) fn not_recorded(&self) -> usize {
        self.not_recorded.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(super) struct QueryProgress(watch::Sender<QueryRecord>);

impl QueryProgress {
    fn update<F: FnOnce(&mut QueryRecord)>(&self, change: F) {
        self.0.send_if_modified(|record| {
            change(record);
            false
        });
    }

    pub(super) fn wait_for_sync(&self) {
        let since = Instant::now();
        self.update(|record| {
            record.settled = since;
            record.step = Step::WaitingForSync { since };
        });
    }

    pub(super) fn generate(&self) {
        self.update(|record| {
            let waited = record.step.waited_for_sync(Instant::now());
            record.step = Step::Generating { waited };
        });
    }

    pub(super) fn succeed(self, files: usize) {
        self.update(|record| record.files = Some(files));
    }
}

impl Drop for QueryProgress {
    fn drop(&mut self) {
        self.update(|record| record.ended = Some(Instant::now()));
    }
}

#[derive(Debug)]
pub(super) struct Queries {
    unread: mpsc::Receiver<watch::Receiver<QueryRecord>>,
    recorded: usize,
    // <llm-prose>
    /// Finished queries remain here until `read` removes them.
    // </llm-prose>
    running: Vec<watch::Receiver<QueryRecord>>,
    recent: Vec<QueryRecord>,
    answered: AnsweredQueries,
}

impl Queries {
    // <llm-prose>
    /// We cap the loop at the current queue length so a busy client can't starve the
    /// root's task.
    // </llm-prose>
    pub(super) fn read(&mut self) {
        for _ in 0..self.unread.len() {
            let Ok(query) = self.unread.try_recv() else { break };
            self.recorded += 1;
            self.running.push(query);
        }
        let ended = self.running.extract_if(.., |query| query.has_changed().is_err());
        for query in ended {
            let query = *query.borrow();
            self.recent.push(query);
            if let Some(took) = query.answered_in() {
                self.answered.add(took);
            }
        }
        self.recent.sort_by_key(|query| query.ended);
        let excess = self.recent.len().saturating_sub(MOST_RECENT);
        self.recent.drain(..excess);
    }

    pub(super) fn status(&mut self, not_recorded: usize) -> QueryStatus {
        self.read();
        QueryStatus {
            count: (self.recorded + not_recorded) as u64,
            running: self.running.len() as u64,
            times: self.answered.times(),
        }
    }

    pub(super) fn describe(&mut self, not_recorded: usize) -> (Value, Value) {
        self.read();
        let now = Instant::now();
        let running = self.running.iter().map(|query| query.borrow().running(now));
        let recent = self.recent.iter().rev().map(|query| query.recent(now));
        let past = Value::object([
            ("count", count(self.recorded + not_recorded)),
            ("not_recorded", count(not_recorded)),
            ("recent", Value::Array(recent.collect())),
        ]);
        (Value::Array(running.collect()), past)
    }
}

#[derive(Debug, Default)]
struct AnsweredQueries {
    latest: VecDeque<Duration>,
    slowest: Duration,
}

impl AnsweredQueries {
    fn add(&mut self, took: Duration) {
        if self.latest.len() == USUAL_FROM {
            self.latest.pop_front();
        }
        self.latest.push_back(took);
        self.slowest = self.slowest.max(took);
    }

    fn times(&self) -> Option<QueryTimes> {
        let mut latest: Vec<_> = self.latest.iter().copied().collect();
        latest.sort_unstable();
        let usual = *latest.get(latest.len() / 2)?;
        Some(QueryTimes { usual_us: usual.into(), slowest_us: self.slowest.into() })
    }
}

#[derive(Clone, Copy, Debug)]
struct QueryRecord {
    client: Option<ProcessId>,
    started: Instant,
    settled: Instant,
    step: Step,
    ended: Option<Instant>,
    files: Option<usize>,
}

impl QueryRecord {
    fn answered_in(&self) -> Option<Duration> {
        self.files?;
        Some(self.ended? - self.settled)
    }

    // <llm-prose>
    /// These are Watchman's field names.
    // </llm-prose>
    fn running(&self, now: Instant) -> Value {
        let waited = self.step.waited_for_sync(now);
        Value::object([
            ("elapsed-milliseconds", ms(now - self.started)),
            ("cookie-sync-duration-milliseconds", ms(waited)),
            ("state", Value::text(self.step.name())),
            ("client-pid", self.client_pid()),
        ])
    }

    fn recent(&self, now: Instant) -> Value {
        let ended = self.ended.unwrap_or(now);
        Value::object([
            ("client-pid", self.client_pid()),
            ("ms_ago", ms(now - ended)),
            ("took_ms", precise_ms(ended - self.started)),
            ("waited_for_sync_ms", precise_ms(self.step.waited_for_sync(ended))),
            ("files", self.files.map_or(Value::Null, count)),
        ])
    }

    fn client_pid(&self) -> Value {
        self.client.map_or(Value::Null, |ProcessId(pid)| Value::Int(pid.into()))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    WaitingForSettle,
    WaitingForSync { since: Instant },
    Generating { waited: Duration },
}

impl Step {
    fn name(self) -> &'static str {
        match self {
            Self::WaitingForSettle => "WaitingForSettle",
            Self::WaitingForSync { .. } => "WaitingForCookieSync",
            Self::Generating { .. } => "Generating",
        }
    }

    fn waited_for_sync(self, now: Instant) -> Duration {
        match self {
            Self::WaitingForSettle => Duration::ZERO,
            Self::WaitingForSync { since } => now - since,
            Self::Generating { waited } => waited,
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn add(started: &StartedQueries) -> QueryProgress {
        let now = Instant::now();
        started.add(&Caller::internal(), now, Step::WaitingForSync { since: now })
    }

    #[test]
    fn a_query_that_ends_last_is_the_most_recent_one() {
        let (started, mut queries) = StartedQueries::new();
        let slow = add(&started);
        slow.update(|record| record.client = Some(ProcessId(7)));
        for _ in 0..2 * MOST_RECENT {
            drop(add(&started));
        }
        drop(slow);
        queries.read();
        assert_eq!(queries.recent.len(), MOST_RECENT);
        let latest = queries.recent.last().expect("queries have ended");
        assert_eq!(latest.client, Some(ProcessId(7)));
    }

    #[test]
    fn queries_that_dont_fit_only_count() {
        let (started, mut queries) = StartedQueries::new();
        let running: Vec<_> = (0..MAX_UNREAD + 10).map(|_| add(&started)).collect();
        assert_eq!(started.not_recorded(), 10);
        queries.read();
        assert_eq!((queries.recorded, queries.running.len()), (MAX_UNREAD, MAX_UNREAD));
        drop(running);
        queries.read();
        assert_eq!((queries.running.len(), queries.recent.len()), (0, MOST_RECENT));
    }

    #[test]
    fn the_usual_time_follows_the_latest_queries_and_the_slowest_stays() {
        let ms = Duration::from_millis;
        let mut answered = AnsweredQueries::default();
        assert_eq!(answered.times(), None);
        answered.add(ms(900));
        for _ in 0..USUAL_FROM {
            answered.add(ms(3));
        }
        let times = |usual: Duration| QueryTimes {
            usual_us: usual.into(),
            slowest_us: ms(900).into(),
        };
        assert_eq!(answered.times(), Some(times(ms(3))));
        for _ in 0..=USUAL_FROM / 2 {
            answered.add(ms(5));
        }
        assert_eq!(answered.times(), Some(times(ms(5))));
    }

    #[test]
    fn only_the_time_after_settling_counts_and_only_with_an_answer() {
        let started = Instant::now();
        let ms = Duration::from_millis;
        let answered = QueryRecord {
            client: None,
            started,
            settled: started + ms(500),
            step: Step::Generating { waited: ms(1) },
            ended: Some(started + ms(502)),
            files: Some(0),
        };
        assert_eq!(answered.answered_in(), Some(ms(2)));
        assert_eq!(QueryRecord { files: None, ..answered }.answered_in(), None);
    }

    #[test]
    fn the_wait_for_a_sync_starts_after_settling() {
        let started = Instant::now();
        let since = started + Duration::from_secs(5);
        let now = since + Duration::from_millis(3);
        assert_eq!(Step::WaitingForSettle.waited_for_sync(since), Duration::ZERO);
        let step = Step::WaitingForSync { since };
        assert_eq!(step.waited_for_sync(now), Duration::from_millis(3));
        let step = Step::Generating { waited: Duration::from_millis(3) };
        assert_eq!(
            step.waited_for_sync(now + Duration::from_secs(9)),
            Duration::from_millis(3)
        );
    }
}
