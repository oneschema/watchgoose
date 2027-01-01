// SPDX-License-Identifier: MPL-2.0

use crate::{
    client::WatchedRoot,
    clock::Clock,
    error::Error,
    query::{Query, QueryResult},
    running::{FollowedRoot, RunningRequests},
    runtime::now,
    sync::{SyncMode, UnreadablePath, Wait, WaitOutcome},
};
use std::time::{Duration, Instant};
use watchgoose_core::store::Doubts;

const ANSWER_GRACE: Duration = Duration::from_millis(50);
// <llm-prose>
/// Caps the shift in `Progress::search`, which would otherwise overflow at 32 timeouts.
// </llm-prose>
const MAX_DOUBLINGS: u32 = 16;

// <llm-prose>
/// A subscription to a query, created by [`WatchedRoot::subscribe`], that returns new
/// results as the root changes.
///
/// [`next`] waits for the next result. How to handle an error depends on which one it is:
///
/// - After [`Error::WatchEnded`], [`DaemonGone`], or [`GanderStopped`], every later call
///   fails too. Create a new subscription from a new handle.
/// - After [`InvalidFilter`] or [`Ignored`], the query itself has to change.
/// - After other errors, you can call `next` again, but not in a tight loop because it
///   can fail again immediately (for example, while the root is unavailable).
///
/// Dropping a `next` or [`next_timeout`] future loses no changes. The request continues
/// in the background and a later call receives its result, so a result after a long pause
/// can be old, with another following if anything changed since. Drop the subscription to
/// stop the request.
///
/// [`WatchedRoot::subscribe`]: crate::WatchedRoot::subscribe
/// [`next`]: Self::next
/// [`Error::WatchEnded`]: crate::Error::WatchEnded
/// [`DaemonGone`]: crate::Error::DaemonGone
/// [`GanderStopped`]: crate::Error::GanderStopped
/// [`InvalidFilter`]: crate::Error::InvalidFilter
/// [`Ignored`]: crate::Error::Ignored
/// [`next_timeout`]: Self::next_timeout
// </llm-prose>
#[derive(Clone, Debug)]
pub struct Subscription {
    root: WatchedRoot,
    progress: Progress,
    running: RunningRequests,
}

impl Subscription {
    pub(crate) fn new(root: WatchedRoot, query: Query, settle: Duration) -> Self {
        Self {
            root,
            progress: Progress::new(query, settle),
            running: RunningRequests::default(),
        }
    }

    // <llm-prose>
    /// Waits for the next result.
    ///
    /// The first call runs the query without waiting for a change. See
    /// [`WatchedRoot::subscribe`] for when later results arrive.
    ///
    /// [`WatchedRoot::subscribe`]: crate::WatchedRoot::subscribe
    // </llm-prose>
    pub async fn next(&mut self) -> Result<QueryResult, Error> {
        let result = self.next_before(None).await?;
        Ok(result.expect("without a deadline, there is always a result"))
    }

    // <llm-prose>
    /// Like [`next`], but returns `Ok(None)` if there's nothing to report within
    /// `timeout`.
    ///
    /// The next call resumes where this one left off, so no change is lost. A slow sync
    /// can also return `Ok(None)`. It keeps running in the background, and a later call
    /// can use it if it succeeds.
    ///
    /// This can take longer than `timeout` because each query gets a minimum time to
    /// finish:
    ///
    /// - 50 milliseconds at first.
    /// - Double after each query that times out, up to almost an hour.
    /// - Reset to 50 milliseconds after a query finishes in time.
    ///
    /// A zero timeout doesn't wait for new changes, but can still take time to fetch a
    /// result.
    ///
    /// [`Query::timeout`] still applies, even when it's shorter than this minimum. If a
    /// query exceeds it, or the daemon stops responding while waiting for a change, this
    /// returns [`Error::TimedOut`] instead of `Ok(None)`.
    ///
    /// [`next`]: Self::next
    /// [`Query::timeout`]: crate::Query::timeout
    /// [`Error::TimedOut`]: crate::Error::TimedOut
    // </llm-prose>
    pub async fn next_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<QueryResult>, Error> {
        self.next_before(now().checked_add(timeout)).await
    }

    async fn next_before(
        &mut self,
        deadline: Option<Instant>,
    ) -> Result<Option<QueryResult>, Error> {
        let Self { root, progress, running } = self;
        progress.next_before(FollowedRoot { root, running }, deadline).await
    }
}

pub(crate) trait Source {
    async fn search(
        &mut self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error>;
    async fn wait(&mut self, wait: Wait) -> Result<WaitOutcome, Error>;
}

#[derive(Clone, Debug)]
pub(crate) struct Progress {
    query: Query,
    settle: Duration,
    // <llm-prose>
    /// Updated on every successful query, even when `note_result` suppresses the result.
    // </llm-prose>
    last: Option<LastResult>,
    attempt: Option<Attempt>,
}

impl Progress {
    pub(crate) fn new(query: Query, settle: Duration) -> Self {
        Self { query, settle, last: None, attempt: None }
    }

    pub(crate) async fn next_before<S: Source>(
        &mut self,
        mut root: S,
        deadline: Option<Instant>,
    ) -> Result<Option<QueryResult>, Error> {
        loop {
            let time_left = || deadline.map(|d| d.saturating_duration_since(now()));
            // <llm-prose>
            // After `WaitOutcome::Changed`, the change is already in the view (even one a
            // background check found), so `SyncMode::Events` is enough.
            // </llm-prose>
            let mut query = self.query.clone();
            if let Some(LastResult { clock: after, .. }) = self.last {
                let wait = Wait { after, settle: self.settle, timeout: time_left() };
                match root.wait(wait).await? {
                    WaitOutcome::Changed => {}
                    WaitOutcome::TimedOut => return Ok(None),
                }
                query.since = Some(after);
                query.sync = SyncMode::Events;
                query.max_age = None;
            }
            let time_left = time_left();
            let Some(result) = self.search(&mut root, query, time_left).await? else {
                return Ok(None);
            };
            if self.note_result(&result) {
                return Ok(Some(result));
            }
            // <llm-prose>
            // Without this, continuous writes to filtered-out files could keep the loop
            // running well past the deadline.
            // </llm-prose>
            if deadline.is_some_and(|deadline| deadline <= now()) {
                return Ok(None);
            }
        }
    }

    async fn search<S: Source>(
        &mut self,
        root: &mut S,
        mut query: Query,
        time_left: Option<Duration>,
    ) -> Result<Option<QueryResult>, Error> {
        // <llm-prose>
        // Retries widen `max_age` to accept any sync started since the first try, because
        // a timed-out or dropped query's sync keeps running in the background and
        // otherwise retries could keep timing out. We store `self.attempt` before
        // awaiting so it survives a dropped future.
        // </llm-prose>
        let earlier_attempt = self.attempt;
        if let Some(Attempt { started, .. }) = earlier_attempt {
            let age = query.max_age.unwrap_or_default();
            let elapsed = now().saturating_duration_since(started);
            query.max_age = Some(age.saturating_add(elapsed));
        }
        let attempt = earlier_attempt.unwrap_or(Attempt { started: now(), timeouts: 0 });
        self.attempt = Some(attempt);
        // <llm-prose>
        // Fetching a result takes a moment, so even with zero time left we raise
        // `time_left` to at least `grace`. A shorter `Query::timeout` still wins.
        // </llm-prose>
        let grace = ANSWER_GRACE.saturating_mul(1 << attempt.timeouts.min(MAX_DOUBLINGS));
        let own_timeout = query.timeout;
        let time_left = time_left.map(|left| left.max(grace));
        query.timeout = own_timeout.into_iter().chain(time_left).min();
        let is_callers_timeout = query.timeout != own_timeout;
        let doubts = match self.last {
            None => Doubts::Include,
            Some(_) => Doubts::LeaveOut,
        };
        let result = root.search(query, doubts).await;
        self.attempt = match &result {
            Err(Error::TimedOut { .. }) => {
                let timeouts = attempt.timeouts.saturating_add(1);
                Some(Attempt { timeouts, ..attempt })
            }
            Ok(_) | Err(_) => None,
        };
        match result {
            Err(Error::TimedOut { .. }) if is_callers_timeout => Ok(None),
            result => result.map(Some),
        }
    }

    fn note_result(&mut self, result: &QueryResult) -> bool {
        let has_lost_events = result.events_lost_since.is_some();
        let last = self.last.replace(LastResult {
            clock: result.clock,
            unreadable: result.unreadable.clone(),
            has_lost_events,
        });
        !result.changes.is_empty()
            || result.has_unnamed_root_changes
            || last.is_none_or(|last| {
                last.unreadable != result.unreadable
                    || last.has_lost_events != has_lost_events
            })
    }
}

#[derive(Clone, Debug)]
struct LastResult {
    clock: Clock,
    unreadable: Vec<UnreadablePath>,
    has_lost_events: bool,
}

#[derive(Clone, Copy, Debug)]
struct Attempt {
    started: Instant,
    timeouts: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        filter::CompiledFilter, query::Changes, root::answer::answer, view::View,
    };
    use std::{
        cell::RefCell,
        collections::{BTreeMap, VecDeque},
        future::ready,
    };
    use tokio::{select, task::yield_now, time::advance};
    use watchgoose_core::{
        engine::{self, Engine},
        errno::Errno,
        inotify::Inotify,
        path::RelPath,
        platform::Platform,
        ports::Ports,
        store::{HiddenPaths, Visibility},
    };
    use watchgoose_sim::{
        dirs::SimDirs,
        fs::{CaseRule, Op},
        inotify::SimInotify,
        ports::SimPorts,
        world::{SharedWorld, World},
    };

    const ROOT: &str = "/root";
    const SETTLE: Duration = Duration::from_millis(123);
    const CHANGED: Result<WaitOutcome, Error> = Ok(WaitOutcome::Changed);

    #[derive(Debug)]
    struct Script {
        answers: RefCell<VecDeque<Result<QueryResult, Error>>>,
        wait_outcome: Result<WaitOutcome, Error>,
        asked: RefCell<Vec<Query>>,
        waits: RefCell<Vec<Wait>>,
    }

    impl Script {
        fn new(
            answers: Vec<Result<QueryResult, Error>>,
            wait_outcome: Result<WaitOutcome, Error>,
        ) -> Self {
            Self {
                answers: RefCell::new(answers.into()),
                wait_outcome,
                asked: RefCell::default(),
                waits: RefCell::default(),
            }
        }
    }

    impl Source for &Script {
        async fn search(
            &mut self,
            query: Query,
            _doubts: Doubts,
        ) -> Result<QueryResult, Error> {
            self.asked.borrow_mut().push(query);
            let answer = self.answers.borrow_mut().pop_front();
            answer.expect("the script is long enough")
        }

        async fn wait(&mut self, wait: Wait) -> Result<WaitOutcome, Error> {
            self.waits.borrow_mut().push(wait);
            self.wait_outcome.clone()
        }
    }

    async fn next(
        progress: &mut Progress,
        script: &Script,
        timeout: Duration,
    ) -> Result<Option<QueryResult>, Error> {
        progress.next_before(script, Some(now() + timeout)).await
    }

    fn result() -> QueryResult {
        QueryResult {
            clock: "c:0000000000000001:1".parse().expect("clock is valid"),
            changes: Changes::Fresh { files: Vec::new() },
            has_unnamed_root_changes: false,
            uncovered: BTreeMap::new(),
            unreadable: Vec::new(),
            crawl: None,
            events_lost_since: None,
        }
    }

    fn timed_out() -> Error {
        Error::TimedOut { root: ROOT.into(), timeout: Duration::ZERO }
    }

    #[tokio::test(start_paused = true)]
    async fn a_query_gets_the_shorter_of_two_timeouts() {
        let hour = Duration::from_secs(3600);
        let minute = Duration::from_secs(60);
        for (own, callers) in [(hour, minute), (minute, hour)] {
            let query = Query { timeout: Some(own), ..Query::default() };
            let script = Script::new(vec![Ok(result()); 2], CHANGED);
            let mut progress = Progress::new(query, SETTLE);
            for _ in 0..2 {
                let next = next(&mut progress, &script, callers).await;
                assert_eq!(next, Ok(Some(result())));
            }
            let asked = script.asked.borrow();
            let timeouts: Vec<_> = asked.iter().map(|query| query.timeout).collect();
            assert_eq!(timeouts, [Some(minute); 2]);
            let waits = script.waits.borrow();
            let timeouts: Vec<_> = waits.iter().map(|wait| wait.timeout).collect();
            assert_eq!(timeouts, [Some(callers)]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_query_syncs_as_much_as_it_needs() {
        let own = Duration::from_secs(5);
        let step = Duration::from_secs(1);
        let query =
            Query { sync: SyncMode::Crawl, max_age: Some(own), ..Query::default() };
        let missing =
            Error::RootUnavailable { root: ROOT.into(), error: Errno::from_unix(2) };
        let (crawl, events) = (SyncMode::Crawl, SyncMode::Events);
        let (answers, expected): (Vec<_>, Vec<_>) = [
            (Err(timed_out()), (crawl, Some(own))),
            (Err(timed_out()), (crawl, Some(own + step))),
            (Err(missing), (crawl, Some(own + step * 2))),
            (Ok(result()), (crawl, Some(own))),
            (Ok(result()), (events, None)),
            (Err(timed_out()), (events, None)),
            (Ok(result()), (events, Some(step))),
            (Ok(result()), (events, None)),
        ]
        .into_iter()
        .unzip();
        let script = Script::new(answers, CHANGED);
        let mut progress = Progress::new(query, SETTLE);
        for _ in &expected {
            let _ = next(&mut progress, &script, Duration::from_secs(60)).await;
            advance(step).await;
        }
        let asked = script.asked.borrow();
        let asked: Vec<_> =
            asked.iter().map(|query| (query.sync, query.max_age)).collect();
        assert_eq!(asked, expected);
    }

    #[tokio::test]
    async fn a_call_after_one_that_was_dropped_can_use_the_same_sync() {
        struct Slow {
            asked: RefCell<Vec<Query>>,
        }

        impl Source for &Slow {
            async fn search(
                &mut self,
                query: Query,
                _doubts: Doubts,
            ) -> Result<QueryResult, Error> {
                self.asked.borrow_mut().push(query);
                yield_now().await;
                Ok(result())
            }

            async fn wait(&mut self, _wait: Wait) -> Result<WaitOutcome, Error> {
                CHANGED
            }
        }

        let slow = Slow { asked: RefCell::default() };
        let mut progress = Progress::new(Query::default(), SETTLE);
        select! {
            biased;
            _ = progress.next_before(&slow, None) => panic!("the query takes longer"),
            () = ready(()) => {}
        }
        for _ in 0..2 {
            assert_eq!(progress.next_before(&slow, None).await, Ok(Some(result())));
        }
        let asked = slow.asked.borrow();
        let accepts_older: Vec<bool> =
            asked.iter().map(|query| query.max_age.is_some()).collect();
        assert_eq!(accepts_older, [false, true, false]);
    }

    #[tokio::test]
    async fn later_results_wait_for_the_settle_time() {
        let answers = vec![Ok(result()), Ok(result())];
        let script = Script::new(answers, CHANGED);
        let mut progress = Progress::new(Query::default(), SETTLE);
        for _ in 0..2 {
            assert_eq!(progress.next_before(&script, None).await, Ok(Some(result())));
        }
        let waits = script.waits.borrow();
        let expected = Wait { after: result().clock, settle: SETTLE, timeout: None };
        assert_eq!(*waits, [expected]);
    }

    // <llm-prose>
    // Using 40 timeouts crosses 32, where the shift would overflow without
    // `MAX_DOUBLINGS`.
    // </llm-prose>
    #[tokio::test]
    async fn queries_that_take_too_long_get_more_and_more_time() {
        let mut answers = vec![Err(timed_out()); 40];
        answers.push(Ok(result()));
        answers.push(Ok(result()));
        let script = Script::new(answers, CHANGED);
        let mut progress = Progress::new(Query::default(), SETTLE);
        for _ in 0..40 {
            assert_eq!(next(&mut progress, &script, Duration::ZERO).await, Ok(None));
        }
        for _ in 0..2 {
            assert_eq!(
                next(&mut progress, &script, Duration::ZERO).await,
                Ok(Some(result()))
            );
        }
        let asked = script.asked.borrow();
        let timeouts: Vec<Duration> = asked.iter().filter_map(|q| q.timeout).collect();
        assert_eq!(timeouts[..4], [50, 100, 200, 400].map(Duration::from_millis));
        assert!(timeouts[..41].is_sorted());
        assert_eq!(timeouts[41], ANSWER_GRACE, "a response in time starts over");
    }

    #[tokio::test(start_paused = true)]
    async fn a_query_with_a_short_timeout_of_its_own_can_use_the_earlier_sync() {
        let own = Duration::from_millis(3);
        let query =
            Query { sync: SyncMode::Crawl, timeout: Some(own), ..Query::default() };
        let script = Script::new(vec![Err(timed_out()), Ok(result())], CHANGED);
        let mut progress = Progress::new(query, SETTLE);
        for expected in [Err(timed_out()), Ok(Some(result()))] {
            assert_eq!(next(&mut progress, &script, Duration::ZERO).await, expected);
            advance(own).await;
        }
        let asked = script.asked.borrow();
        let asked: Vec<_> = asked
            .iter()
            .map(|query| (query.sync, query.timeout, query.max_age))
            .collect();
        let crawl = SyncMode::Crawl;
        assert_eq!(asked, [(crawl, Some(own), None), (crawl, Some(own), Some(own))]);
    }

    #[tokio::test]
    async fn a_timeout_ends_even_if_other_files_keep_changing() {
        let nothing = QueryResult {
            changes: Changes::Delta { changed: Vec::new(), removed: Vec::new() },
            ..result()
        };
        let script = Script::new(vec![Ok(result()), Ok(nothing)], CHANGED);
        let mut progress = Progress::new(Query::default(), SETTLE);
        assert_eq!(
            next(&mut progress, &script, Duration::ZERO).await,
            Ok(Some(result()))
        );
        assert_eq!(next(&mut progress, &script, Duration::ZERO).await, Ok(None));
    }

    #[tokio::test]
    async fn a_result_can_be_only_about_lost_events() {
        let delta = |events_lost_since: Option<Clock>| QueryResult {
            changes: Changes::Delta { changed: Vec::new(), removed: Vec::new() },
            events_lost_since,
            ..result()
        };
        let lost = delta(Some(result().clock));
        let answers = [result(), lost.clone(), lost.clone(), delta(None), delta(None)];
        let script = Script::new(answers.map(Ok).to_vec(), CHANGED);
        let mut progress = Progress::new(Query::default(), SETTLE);
        let expected = [Some(result()), Some(lost), None, Some(delta(None)), None];
        for expected in expected {
            assert_eq!(next(&mut progress, &script, Duration::ZERO).await, Ok(expected));
        }
    }

    #[tokio::test]
    async fn a_result_can_be_only_about_unreadable_paths() {
        let delta = |unreadable: &[UnreadablePath]| QueryResult {
            changes: Changes::Delta { changed: Vec::new(), removed: Vec::new() },
            unreadable: unreadable.to_vec(),
            ..result()
        };
        let path = RelPath::new(b"dir").expect("path is valid");
        let unreadable = [UnreadablePath { path, error: Errno::from_unix(13) }];
        let answers = [&[][..], &unreadable, &unreadable, &[]];
        let answers = answers.map(|unreadable| Ok(delta(unreadable)));
        let script = Script::new(answers.into(), CHANGED);
        let mut progress = Progress::new(Query::default(), SETTLE);
        for expected in [&[][..], &unreadable, &[]] {
            assert_eq!(
                progress.next_before(&script, None).await,
                Ok(Some(delta(expected)))
            );
        }
    }

    struct Simulated<P>(RefCell<(Engine<P>, View)>);

    impl<P: Platform> Simulated<P> {
        fn sync(&self, mode: engine::SyncMode) {
            let (engine, view) = &mut *self.0.borrow_mut();
            view.sync(mode, Instant::now(), engine).expect("the root is there");
        }
    }

    impl<P: Platform> Source for &Simulated<P> {
        async fn search(
            &mut self,
            query: Query,
            doubts: Doubts,
        ) -> Result<QueryResult, Error> {
            self.sync(engine::SyncMode::Events);
            let filter = CompiledFilter::new(&query.filter).expect("filter is valid");
            let view = &self.0.borrow().1;
            let result = answer(view, &query, &filter, doubts, &|| false);
            Ok(result.expect("the result is wanted"))
        }

        async fn wait(&mut self, wait: Wait) -> Result<WaitOutcome, Error> {
            self.sync(engine::SyncMode::Check);
            let has_changed = self.0.borrow().1.last_change() > wait.after.tick();
            Ok(if has_changed { WaitOutcome::Changed } else { WaitOutcome::TimedOut })
        }
    }

    #[tokio::test]
    async fn a_name_that_came_and_went_in_a_hidden_root_leads_to_a_result() {
        async fn check<P: Platform>(platform: fn(SharedWorld) -> P) {
            const LONG_ENOUGH_TO_SETTLE: Duration = Duration::from_secs(40);
            let world = World::new(CaseRule::Sensitive, Duration::from_nanos(1));
            let apply = |ops: &[Op]| {
                world.borrow_mut().apply_all(ops);
                world.borrow_mut().apply(&Op::AdvanceClock(LONG_ENOUGH_TO_SETTLE));
            };
            apply(&[Op::Create("root/a".into())]);
            let hidden = HiddenPaths::new(|path| {
                if path.is_root() { Visibility::Hidden } else { Visibility::Reported }
            });
            let view = View::new(Some(hidden), now());
            let engine = Engine::new(platform(world.clone()));
            let root = Simulated(RefCell::new((engine, view)));
            let mut progress = Progress::new(Query::default(), SETTLE);
            for _ in 0..3 {
                apply(&[Op::Create("root/new".into())]);
                let result = progress.next_before(&root, Some(now())).await;
                assert_ne!(result, Ok(None), "`new` is new");
                apply(&[Op::Remove("root/new".into())]);
                let result = progress.next_before(&root, Some(now())).await;
                assert_ne!(result, Ok(None), "`new` is gone");
                apply(&[Op::Create("root/new".into()), Op::Remove("root/new".into())]);
                let result = progress.next_before(&root, Some(now())).await;
                assert_ne!(result, Ok(None), "`new` may have been there");
                for _ in 0..3 {
                    apply(&[]);
                    let result = progress.next_before(&root, Some(now())).await;
                    assert_eq!(result, Ok(None), "nothing has changed");
                }
            }
        }
        check(|world| Ports::new(SimDirs::new(world.clone()), SimPorts::new(world)))
            .await;
        check(|world| Inotify::new(SimDirs::new(world.clone()), SimInotify::new(world)))
            .await;
    }
}
