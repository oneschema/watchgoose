// SPDX-License-Identifier: MPL-2.0

use crate::{
    client::WatchedRoot,
    error::Error,
    query::{Query, QueryResult},
    runtime::{Deadline, TimedOut, now, output_of},
    subscription::Source,
    sync::{Wait, WaitOutcome},
};
use std::time::{Duration, Instant};
use tokio::{runtime::Handle, task::JoinSet};
use watchgoose_core::store::Doubts;

const OLD_ERROR: Duration = Duration::from_secs(10);

// <llm-prose>
/// A subscription's in-flight request runs in a task so that dropping `next`'s future
/// doesn't cancel it. Otherwise, a caller that often drops `next`, such as in a `select!`
/// loop, would never get a result.
// </llm-prose>
#[derive(Debug)]
pub(crate) struct Running<T> {
    request: JoinSet<Ended<T>>,
    is_second_try: bool,
}

impl<T: Send + 'static> Running<T> {
    fn is_running(&self) -> bool {
        !self.request.is_empty()
    }

    // <llm-prose>
    /// Waits for the running request or starts one with `start`.
    ///
    /// If that request failed at least `OLD_ERROR` ago, we retry once because the cause
    /// may be gone. We retry only once so a caller that seldom calls and drops each call
    /// still sees a persistent error.
    ///
    /// The result can come from a request started by an earlier call, from before the
    /// watch ended, so callers must wrap this in `unless_ended`.
    // </llm-prose>
    pub(crate) async fn get<F, R>(
        &mut self,
        runtime: &Handle,
        start: F,
    ) -> Result<T, Error>
    where
        F: Fn() -> R,
        R: Future<Output = Result<T, Error>> + Send + 'static,
    {
        loop {
            let is_new = self.request.is_empty();
            if is_new {
                let answer = start();
                let request = async { Ended { answer: answer.await, at: now() } };
                self.request.spawn_on(request, runtime);
            }
            let ended = self.request.join_next().await;
            match output_of(ended.expect("we have just spawned it")) {
                Some(Ended { answer, at }) => {
                    let is_old_error = answer.is_err() && at + OLD_ERROR <= now();
                    if !is_old_error || self.is_second_try {
                        self.is_second_try = false;
                        return answer;
                    }
                    self.is_second_try = true;
                }
                // <llm-prose>
                // An earlier call's runtime shut down and canceled the request.
                // </llm-prose>
                None if !is_new => {}
                None => return Err(Error::GanderStopped),
            }
        }
    }
}

impl<T: 'static> Default for Running<T> {
    fn default() -> Self {
        Self { request: JoinSet::new(), is_second_try: false }
    }
}

impl<T: 'static> Clone for Running<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

#[derive(Debug)]
struct Ended<T> {
    answer: Result<T, Error>,
    at: Instant,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RunningRequests {
    wait: Running<WaitOutcome>,
    search: Running<QueryResult>,
}

pub(crate) struct FollowedRoot<'a> {
    pub(crate) root: &'a WatchedRoot,
    pub(crate) running: &'a mut RunningRequests,
}

impl Source for FollowedRoot<'_> {
    async fn search(
        &mut self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        let Self { root, running: RunningRequests { search, wait: _ } } = self;
        let deadline = Deadline::new(query.timeout);
        loop {
            let is_from_earlier_call = search.is_running();
            let start = || {
                let root = WatchedRoot::clone(root);
                let query = query.clone();
                async move { root.query_with(query, doubts).await }
            };
            let limited = async {
                match deadline.limit(search.get(&root.runtime(), start)).await {
                    Ok(Err(Error::TimedOut { .. })) if is_from_earlier_call => Ok(None),
                    Ok(answer) => answer.map(Some),
                    Err(TimedOut(timeout)) => {
                        Err(Error::TimedOut { root: root.path().to_owned(), timeout })
                    }
                }
            };
            if let Some(result) = root.unless_ended(limited).await? {
                return Ok(result);
            }
        }
    }

    async fn wait(&mut self, wait: Wait) -> Result<WaitOutcome, Error> {
        let Self { root, running } = self;
        // <llm-prose>
        // An earlier call already saw a change, but never received its search result.
        // </llm-prose>
        if running.search.is_running() {
            return Ok(WaitOutcome::Changed);
        }
        if wait.timeout != Some(Duration::ZERO) || running.wait.is_running() {
            let start = || {
                let root = WatchedRoot::clone(root);
                async move { root.wait(Wait { timeout: None, ..wait }).await }
            };
            let runtime = root.runtime();
            let waiting = root.unless_ended(running.wait.get(&runtime, start));
            if let Ok(outcome) = Deadline::new(wait.timeout).limit(waiting).await {
                return outcome;
            }
        }
        // <llm-prose>
        // Even if a spawned wait is running, it might not have reached the root's task or
        // the daemon yet, so we check directly whether a change is already there.
        // </llm-prose>
        let outcome = root.wait(Wait { timeout: Some(Duration::ZERO), ..wait }).await?;
        match outcome {
            WaitOutcome::Changed => running.wait = Running::default(),
            WaitOutcome::TimedOut => {}
        }
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::ready};
    use tokio::{
        select,
        task::yield_now,
        time::{advance, sleep},
    };

    struct Request {
        running: Running<&'static str>,
        started: Cell<u32>,
        failing: u32,
    }

    impl Request {
        fn new(failing: u32) -> Self {
            Self { running: Running::default(), started: Cell::new(0), failing }
        }

        async fn get(&mut self) -> Result<&'static str, Error> {
            let Self { running, started, failing } = self;
            let start = || {
                started.set(started.get() + 1);
                let fails = started.get() <= *failing;
                ready(if fails { Err(Error::GanderStopped) } else { Ok("a response") })
            };
            running.get(&Handle::current(), start).await
        }

        async fn drop_a_call(&mut self) -> Option<Result<&'static str, Error>> {
            let answer = select! {
                biased;
                answer = self.get() => Some(answer),
                () = ready(()) => None,
            };
            yield_now().await;
            answer
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_error_isnt_for_a_later_call() {
        let mut request = Request::new(1);
        assert_eq!(request.drop_a_call().await, None);
        advance(OLD_ERROR).await;
        assert_eq!(request.get().await, Ok("a response"));

        let mut request = Request::new(1);
        assert_eq!(request.drop_a_call().await, None);
        advance(OLD_ERROR / 2).await;
        assert_eq!(request.get().await, Err(Error::GanderStopped), "it isn't old");
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_that_seldom_calls_hears_of_an_error_that_lasts() {
        let mut request = Request::new(u32::MAX);
        for _ in 0..2 {
            assert_eq!(request.drop_a_call().await, None);
            sleep(OLD_ERROR).await;
        }
        assert_eq!(request.drop_a_call().await, Some(Err(Error::GanderStopped)));
        assert_eq!(request.started.get(), 2);
    }
}
