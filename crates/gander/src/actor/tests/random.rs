// SPDX-License-Identifier: MPL-2.0

use super::helpers::{
    Finish, READ_EVENTS, ROOT, SECOND, StartedJob, TestRoot, contents, create,
    doubtful_hard_link, exists, hard_link, millis, scale, settle, simulate,
};
use crate::{
    clock::Clock,
    error::Error,
    runtime::{Deadline, now},
    schedule::{CHECK_INTERVAL, Checks},
    sync::{SyncMode as QuerySync, Wait, WaitOutcome},
    view::{Latest, View},
};
use hegel::{TestCase, generators as gs};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    task::{JoinHandle, spawn_local},
    time::advance,
};
use watchgoose_core::{
    engine::{Limits, SyncMode},
    errno::Errno,
    path::RelPath,
};
use watchgoose_sim::fs::{EIO, ENOENT, Op};

#[derive(Clone, Copy, Debug)]
enum End {
    Stopped,
    Crashed,
}

struct AskedSync {
    asked: Instant,
    max_age: Option<Duration>,
    known: Clock,
    // <llm-prose>
    /// Count of files created so far, because `now()` can't order actions in the same
    /// step.
    // </llm-prose>
    created_before: usize,
    deadline: Option<Instant>,
    task: JoinHandle<(Result<Arc<View>, Error>, Instant)>,
}

struct AskedWait {
    wait: Wait,
    asked: Instant,
    checks: Checks,
    created_before: usize,
    deadline: Option<Instant>,
    task: JoinHandle<WaitAnswer>,
}

struct WaitAnswer {
    outcome: Result<WaitOutcome, Error>,
    answered: Instant,
}

const EVENT_CALLS: [&str; 3] = ["read mount table", "FIONREAD", "read inotify"];

#[derive(Clone, Debug)]
struct JobFacts {
    mode: Option<SyncMode>,
    failed_calls: Vec<FailedCall>,
}

#[derive(Clone, Debug)]
struct FailedCall {
    call: String,
    error: Errno,
    // <llm-prose>
    /// True once the job has started its first `getdents`.
    // </llm-prose>
    is_after_listing: bool,
}

// <llm-prose>
/// Derived from snapshots and failed system calls instead of asking `View` the same
/// questions the actor does.
// </llm-prose>
#[derive(Clone, Debug)]
struct Publication {
    at: Instant,
    clock: Clock,
    news: Option<Clock>,
    states: BTreeMap<RelPath, Latest>,
    doubts: BTreeSet<RelPath>,
    is_loss: bool,
    // <llm-prose>
    /// True if the job crawled to make up for lost events, including if events were lost
    /// after that crawl in the same job.
    // </llm-prose>
    has_made_up: bool,
    last_loss: Option<Errno>,
    // <llm-prose>
    /// End of a pause after lost events where waiters are answered although the view
    /// lacks changes. The schedule may also pause when this is `None`.
    // </llm-prose>
    rests_until: Option<Instant>,
    lacks_changes: bool,
    failure: Option<Errno>,
}

impl Publication {
    fn new(before: &Self, job: &JobFacts, view: &View) -> Self {
        let known = before.clock.tick();
        let contents = contents(view);
        let changed: Vec<_> = contents
            .iter()
            .filter(|(_, _, _, changed)| changed.tick > known)
            .cloned()
            .collect();
        let failure = view.failing().map(|failing| failing.error);
        let reads_everything = job.mode.is_some_and(|mode| mode != SyncMode::EventsOnly)
            && failure.is_none();
        let makes_up = before.lacks_changes && reads_everything;
        let failed_calls = job.failed_calls.iter();
        let losses =
            failed_calls.filter(|failed| EVENT_CALLS.contains(&failed.call.as_str()));
        let loss = losses.clone().map(|failed| failed.error).max();
        // <llm-prose>
        // A crawl makes up for earlier losses and clears them from the engine, so the
        // same error later counts as a new loss. Losses after listing began stay.
        // `reads_everything` excludes `EventsOnly` because an `EventsOnly` sync doesn't
        // crawl after lost events.
        // </llm-prose>
        let has_crawled = reads_everything && view.crawl().is_some();
        let has_loss_before_listing =
            losses.clone().any(|failed| !failed.is_after_listing);
        let not_made_up = losses.filter(|failed| !has_crawled || failed.is_after_listing);
        let remaining_loss = not_made_up.map(|failed| failed.error).max();
        // <llm-prose>
        // While the view lacks changes, the engine keeps only the greater error, so
        // another failure is news only if its error is greater.
        // </llm-prose>
        let known_loss = before.last_loss.filter(|_| before.lacks_changes && !makes_up);
        let is_loss = loss > known_loss;
        let has_made_up = reads_everything && (before.lacks_changes || loss.is_some());
        let rests_until = match job.mode {
            _ if failure.is_some() => before.rests_until,
            Some(SyncMode::Normal | SyncMode::Events | SyncMode::Check) if makes_up => {
                Some(now() + CHECK_INTERVAL)
            }
            Some(SyncMode::Normal | SyncMode::Events | SyncMode::EventsOnly) | None
                if !has_made_up =>
            {
                before.rests_until
            }
            Some(_) | None => None,
        };
        // <llm-prose>
        // Files from `create_file` (`f*`) generate events, so they are news even with the
        // same state.
        // </llm-prose>
        let mut doubts = before.doubts.clone();
        let mut has_certain_change = false;
        for (path, state, created, _) in changed {
            let looks_the_same =
                created.tick <= known && before.states.get(&path) == Some(&state);
            let has_events = path.as_bytes().starts_with(b"f");
            if looks_the_same && !has_events {
                doubts.insert(path);
            } else {
                has_certain_change = true;
                doubts.remove(&path);
            }
        }
        let has_checked = job.mode == Some(SyncMode::Check) && failure.is_none();
        let announces_doubts = has_checked && !doubts.is_empty();
        let had_loss = before.lacks_changes || has_loss_before_listing;
        if has_checked || has_crawled && had_loss {
            doubts.clear();
        }
        let clock = view.clock();
        let ends_waits = is_loss || makes_up || has_certain_change || announces_doubts;
        let states = contents.into_iter().map(|(path, state, ..)| (path, state));
        Self {
            at: now(),
            clock,
            news: ends_waits.then_some(clock),
            states: states.collect(),
            doubts,
            is_loss,
            has_made_up,
            last_loss: remaining_loss.max(known_loss),
            rests_until,
            lacks_changes: view.events_lost_since().is_some(),
            failure,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Due {
    Failed(Errno),
    Settled(Instant),
    AfterCrawl(Instant),
    Nothing,
}

impl Due {
    fn new(published: &[Publication], wait: Wait, checks: Checks, now: Instant) -> Self {
        let last = published.last().expect("the first sync was published");
        if let Some(error) = last.failure {
            return Self::Failed(error);
        }
        let is_new = |p: &&Publication| p.news.is_some_and(|clock| clock > wait.after);
        let mut news = published.iter().filter(is_new);
        let Some(latest) = news.clone().next_back() else { return Self::Nothing };
        let has_new_loss = last.lacks_changes && news.any(|p| p.is_loss);
        let settle = if has_new_loss { Duration::ZERO } else { wait.settle };
        let settled = latest.at + settle;
        let is_resting = last.rests_until.is_some_and(|end| now < end);
        if last.lacks_changes && checks == Checks::WhenDue && !is_resting {
            Self::AfterCrawl(settled)
        } else {
            Self::Settled(settled)
        }
    }
}

struct Orders {
    test: TestRoot,
    created: Vec<(String, Instant)>,
    syncs: Vec<AskedSync>,
    waits: Vec<AskedWait>,
    forgets: Vec<JoinHandle<Result<(), Error>>>,
    running: Option<(StartedJob, JobFacts)>,
    finished: Option<JobFacts>,
    published: Vec<Publication>,
    last_sync: Instant,
    log_read: usize,
    end: Option<End>,
    newest: Clock,
}

impl Orders {
    async fn new(tc: &TestCase) -> Self {
        let paths_between_events = tc.draw(gs::sampled_from(vec![1, 1000]));
        let limits = Limits { paths_between_events, ..Limits::default() };
        let hard_link = if tc.draw(gs::booleans()) {
            hard_link().to_vec()
        } else {
            doubtful_hard_link().to_vec()
        };
        let mut test = TestRoot::with_limits(&hard_link, limits);
        test.finish_first_syncs().await;
        let newest = test.view().clock();
        let first = Publication {
            at: now(),
            clock: newest,
            news: None,
            states: contents(&test.view())
                .into_iter()
                .map(|(path, state, ..)| (path, state))
                .collect(),
            doubts: BTreeSet::new(),
            is_loss: false,
            has_made_up: false,
            last_loss: None,
            rests_until: None,
            lacks_changes: false,
            failure: None,
        };
        let log_read = test.world.borrow().log().len();
        Self {
            test,
            created: Vec::new(),
            syncs: Vec::new(),
            waits: Vec::new(),
            forgets: Vec::new(),
            running: None,
            finished: None,
            published: vec![first],
            last_sync: now(),
            log_read,
            end: None,
            newest,
        }
    }

    // <llm-prose>
    /// Forces a loss so a background check starts and can lose events again, with the
    /// second waiter's clock falling between the two losses.
    // </llm-prose>
    async fn lose_events(&mut self, tc: &TestCase) {
        self.test.world.borrow_mut().clear_faults();
        self.ask_to_wait(tc, Checks::WhenDue, None);
        self.check().await;
        self.finish_job();
        self.check().await;
        self.create_file();
        self.test.world.borrow_mut().fail_call(READ_EVENTS, EIO);
        self.elapse(SECOND).await;
        self.check().await;
        if tc.draw(gs::booleans()) {
            let call = tc.draw(gs::integers::<u64>().min_value(4).max_value(20));
            self.test.world.borrow_mut().fail_call(call, EIO);
        }
        self.finish_job();
        self.check().await;
        if tc.draw(gs::booleans()) {
            self.ask_to_wait(tc, Checks::WhenDue, None);
            self.check().await;
            self.finish_job();
        }
    }

    fn create_file(&mut self) {
        let name = format!("f{}", self.created.len());
        self.test.apply(create(&name));
        // <llm-prose>
        // Three seconds is enough to keep the new file from causing a doubt.
        // </llm-prose>
        self.test.apply(Op::AdvanceClock(3 * SECOND));
        self.created.push((name, now()));
    }

    fn ask_for_sync(&mut self, tc: &TestCase) {
        let modes = vec![QuerySync::Normal, QuerySync::Events, QuerySync::Crawl];
        let mode = tc.draw(gs::sampled_from(modes));
        let max_age = tc.draw(gs::optional(millis(3_000)));
        let timeout = tc.draw(gs::optional(millis(3_000)));
        let asked = now();
        let root = self.test.root.clone();
        let task = spawn_local(async move {
            let deadline = Deadline::new(timeout);
            (root.sync_until(mode, max_age, deadline).await, now())
        });
        self.syncs.push(AskedSync {
            asked,
            max_age,
            known: self.newest,
            created_before: self.created.len(),
            deadline: timeout.map(|timeout| asked + timeout),
            task,
        });
    }

    fn ask_to_wait(&mut self, tc: &TestCase, checks: Checks, timeout: Option<Duration>) {
        let last = self.published.len() - 1;
        let age = tc.draw(gs::integers::<usize>().max_value(last.min(3)));
        let wait = Wait {
            after: self.published[last - age].clock,
            settle: tc.draw(millis(2_000)),
            timeout,
        };
        let deadline = wait.timeout.map(|timeout| now() + timeout);
        let root = self.test.root.clone();
        let task = spawn_local(async move {
            let outcome = root.wait(wait, checks).await;
            WaitAnswer { outcome, answered: now() }
        });
        let created_before = self.created.len();
        let asked = now();
        self.waits.push(AskedWait {
            wait,
            asked,
            checks,
            created_before,
            deadline,
            task,
        });
    }

    fn finish_job(&mut self) {
        if let Some((job, facts)) = self.running.take() {
            job.finish(Finish::Normally);
            self.finished = Some(facts);
        }
    }

    // <llm-prose>
    /// A job makes all of its system calls before `started` reports it, so its failures
    /// are already in the log.
    // </llm-prose>
    fn read_failed_calls(&mut self) -> Vec<FailedCall> {
        let log = self.test.world.borrow().log();
        let mut failed = Vec::new();
        let mut call = "";
        let mut is_after_listing = false;
        for line in log[self.log_read..].lines() {
            match line.strip_prefix("  ! ") {
                Some(shown) => {
                    let error =
                        [ENOENT, EIO].into_iter().find(|e| format!("{e:?}") == shown);
                    failed.push(FailedCall {
                        call: call.to_owned(),
                        error: error.expect("the test asked for it"),
                        is_after_listing,
                    });
                }
                None => {
                    call = line.trim_start();
                    is_after_listing |= call == "getdents";
                }
            }
        }
        self.log_read = log.len();
        failed
    }

    async fn check(&mut self) {
        settle().await;
        while let Ok(job) = self.test.started.try_recv() {
            assert!(self.running.is_none(), "one job runs at a time");
            let facts =
                JobFacts { mode: job.mode, failed_calls: self.read_failed_calls() };
            self.running = Some((job, facts));
        }
        // <llm-prose>
        // Tasks finished since the last `check` may have been answered before the new
        // snapshot.
        // </llm-prose>
        let seen = self.published.len();
        if let Ok(view) = self.test.root.view() {
            assert!(view.clock() >= self.newest, "snapshots get newer");
            self.newest = view.clock();
            if let Some(job) = self.finished.take().filter(|_| self.end.is_none()) {
                self.note_publication(&job, &view);
            }
        }
        for index in (0..self.syncs.len()).rev() {
            if self.syncs[index].task.is_finished() {
                let sync = self.syncs.swap_remove(index);
                self.check_sync(sync, seen).await;
            } else {
                let deadline = self.syncs[index].deadline;
                assert!(
                    deadline.is_none_or(|at| at > now()),
                    "the caller is told in time"
                );
                assert!(self.end.is_none(), "the caller hears that the watch is over");
            }
        }
        for index in (0..self.waits.len()).rev() {
            if self.waits[index].task.is_finished() {
                let wait = self.waits.swap_remove(index);
                self.check_wait(wait, seen).await;
            } else {
                let deadline = self.waits[index].deadline;
                assert!(
                    deadline.is_none_or(|at| at > now()),
                    "the waiter is told in time"
                );
                self.check_waiting(&self.waits[index]);
                assert!(self.end.is_none(), "the waiter hears that the watch is over");
            }
        }
        for index in (0..self.forgets.len()).rev() {
            if self.forgets[index].is_finished() {
                let answer = self.forgets.swap_remove(index).await.expect("no panic");
                assert_eq!(answer.err(), self.expected_error());
            } else {
                assert!(self.end.is_none(), "the caller hears that the watch is over");
            }
        }
        if self.end.is_none() && self.running.is_none() {
            self.check_idle();
        }
    }

    fn note_publication(&mut self, job: &JobFacts, view: &View) {
        let before = self.published.last().expect("the first sync was published");
        let publication = Publication::new(before, job, view);
        if job.mode.is_some() {
            self.last_sync = now();
            if let Some(error) = publication.failure {
                let mut errors = job.failed_calls.iter().map(|failed| failed.error);
                assert!(errors.any(|injected| injected == error), "{error} was injected");
            }
        }
        self.published.push(publication);
    }

    fn check_idle(&self) {
        let last = self.published.last().expect("the first sync was published");
        let waits = self.waits.iter().filter(|wait| wait.checks == Checks::WhenDue);
        let since = waits.map(|wait| wait.asked.max(self.last_sync)).min();
        let since = if last.failure.is_some() { Some(self.last_sync) } else { since };
        assert!(since.is_none_or(|since| now() <= since + SECOND), "a sync is overdue");
    }

    fn check_waiting(&self, asked: &AskedWait) {
        let due = Due::new(&self.published, asked.wait, asked.checks, now());
        let is_over =
            |at: Instant| at <= now() && asked.deadline.is_none_or(|end| at <= end);
        let may_wait = match due {
            Due::Nothing => true,
            Due::Failed(_) => false,
            Due::Settled(at) => !is_over(at),
            Due::AfterCrawl(at) => !is_over(at) || self.running.is_some(),
        };
        assert!(may_wait, "the waiter should have been told: {due:?}");
    }

    async fn check_sync(&self, sync: AskedSync, seen: usize) {
        let AskedSync { asked, max_age, known, created_before, deadline, task } = sync;
        let (answer, answered) = task.await.expect("no panic");
        match answer {
            Ok(view) => {
                assert!(self.end.is_none());
                assert!(view.clock() >= known);
                for (name, created) in &self.created[..created_before] {
                    let can_be_missing =
                        max_age.is_some_and(|max_age| *created + max_age >= asked);
                    assert!(can_be_missing || exists(&view, name), "{name} is there");
                }
            }
            Err(Error::TimedOut { .. }) => assert_eq!(Some(answered), deadline),
            Err(error) => self.check_error(error, seen),
        }
    }

    async fn check_wait(&self, asked: AskedWait, seen: usize) {
        let AskedWait { wait, checks, deadline, task, .. } = asked;
        let WaitAnswer { outcome, answered } = task.await.expect("no panic");
        let has_ended =
            |at: Instant| at <= answered && deadline.is_none_or(|end| at <= end);
        let mut possible = (seen..=self.published.len()).map(|len| {
            let published = &self.published[..len];
            (Due::new(published, wait, checks, answered), published)
        });
        match outcome {
            Ok(WaitOutcome::Changed) => {
                let is_right = possible.clone().any(|(due, published)| match due {
                    Due::Settled(at) => has_ended(at),
                    Due::AfterCrawl(at) => {
                        has_ended(at) && published.iter().any(|p| p.has_made_up)
                    }
                    Due::Nothing | Due::Failed(_) => false,
                });
                assert!(is_right, "nothing to tell: {:?}", possible.collect::<Vec<_>>());
            }
            Ok(WaitOutcome::TimedOut) => {
                assert_eq!(Some(answered), deadline);
                let is_right = possible.any(|(due, _)| match due {
                    Due::Nothing | Due::AfterCrawl(_) => true,
                    Due::Settled(at) => !has_ended(at),
                    Due::Failed(_) => false,
                });
                assert!(is_right, "the change had settled by the deadline");
            }
            Err(error) => self.check_error(error, seen),
        }
    }

    fn check_error(&self, error: Error, seen: usize) {
        let mut failures = self.published[seen - 1..]
            .iter()
            .filter_map(|publication| publication.failure);
        let is_from_a_sync = failures.any(|failure| {
            error == Error::RootUnavailable { root: ROOT.into(), error: failure }
        });
        if !is_from_a_sync {
            assert_eq!(Some(error), self.expected_error());
        }
    }

    fn expected_error(&self) -> Option<Error> {
        self.end.map(|end| match end {
            End::Stopped => self.test.not_watched(),
            End::Crashed => self.test.crashed(),
        })
    }

    async fn step(&mut self, tc: &TestCase) {
        match tc.draw(gs::integers::<u8>().max_value(29)) {
            0..=3 => self.create_file(),
            4..=8 => self.ask_for_sync(tc),
            9..=11 => {
                let checks = vec![Checks::WhenDue, Checks::Never];
                let checks = tc.draw(gs::sampled_from(checks));
                self.ask_to_wait(tc, checks, tc.draw(gs::optional(millis(3_000))));
            }
            12 => {
                let root = self.test.root.clone();
                let forget = async move { root.forget_deleted(Duration::ZERO).await };
                self.forgets.push(spawn_local(forget));
            }
            13 | 14 if !self.syncs.is_empty() => {
                let last = self.syncs.len() - 1;
                let index = tc.draw(gs::integers::<usize>().max_value(last));
                self.syncs.swap_remove(index).task.abort();
            }
            15 if !self.waits.is_empty() => {
                let last = self.waits.len() - 1;
                let index = tc.draw(gs::integers::<usize>().max_value(last));
                self.waits.swap_remove(index).task.abort();
            }
            13..=20 => {
                self.finish_job();
            }
            26..=28 if self.running.is_none() && self.end.is_none() => {
                self.lose_events(tc).await;
            }
            21..=23 | 26..=28 => self.elapse(tc.draw(millis(2_500))).await,
            // <llm-prose>
            // A fake `ENOENT` on a stat makes the sync re-list the directory. If `EIO`
            // fails that listing, the sync fails after removing a file.
            // </llm-prose>
            24 | 25 => {
                let mut world = self.test.world.borrow_mut();
                for error in [ENOENT, EIO] {
                    let call = 1 + tc.draw(gs::integers::<u64>().max_value(15));
                    world.fail_call(call, error);
                }
            }
            _ => {
                // <llm-prose>
                // `check_sync` rejects successful syncs once `end` is set, so we check
                // earlier results first.
                // </llm-prose>
                self.check().await;
                match self.running.take() {
                    Some((job, _)) if tc.draw(gs::booleans()) => {
                        self.end.get_or_insert(End::Crashed);
                        job.finish(Finish::WithPanic);
                    }
                    running => {
                        self.running = running;
                        self.end.get_or_insert(End::Stopped);
                        self.test.unwatch();
                    }
                }
            }
        }
        if tc.draw(gs::booleans()) {
            self.check().await;
        }
    }

    async fn answer_last_waits(&mut self) {
        self.test.world.borrow_mut().clear_faults();
        let end = now() + 4 * SECOND;
        while now() < end && !self.waits.is_empty() {
            self.finish_job();
            self.elapse(Duration::from_millis(1)).await;
        }
        for wait in &self.waits {
            assert!(
                wait.checks == Checks::Never || self.created.len() == wait.created_before,
                "the waiter hears about the last file"
            );
        }
    }

    // <llm-prose>
    /// Stepping one millisecond at a time lets `check` catch a caller that isn't answered
    /// by its deadline.
    // </llm-prose>
    async fn elapse(&mut self, time: Duration) {
        let end = now() + time;
        while now() < end {
            self.check().await;
            advance(Duration::from_millis(1).min(end - now())).await;
        }
    }
}

#[hegel::test(test_cases = 400 * scale())]
fn every_caller_gets_one_right_answer(tc: TestCase) {
    simulate(async {
        let mut orders = Orders::new(&tc).await;
        if tc.draw(gs::booleans()) {
            orders.lose_events(&tc).await;
        }
        for _ in 0..tc.draw(gs::integers::<u8>().max_value(40)) {
            orders.step(&tc).await;
        }
        orders.check().await;
        while !orders.syncs.is_empty() {
            assert!(orders.running.is_some(), "a sync is running for the callers");
            orders.finish_job();
            orders.check().await;
        }
        if orders.end.is_none() {
            orders.answer_last_waits().await;
        }
        orders.test.unwatch();
        orders.end.get_or_insert(End::Stopped);
        orders.finish_job();
        orders.check().await;
        assert!(orders.waits.is_empty() && orders.forgets.is_empty());
        orders.test.root.closed().await;
    });
}
