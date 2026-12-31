// SPDX-License-Identifier: MPL-2.0

#[cfg(feature = "daemon")]
use crate::error::Error;
use std::{
    future::{pending, poll_fn},
    panic::{AssertUnwindSafe, catch_unwind, resume_unwind},
    pin::pin,
    task::Poll,
    thread,
    time::{Duration, Instant},
};
#[cfg(feature = "daemon")]
use tokio::task;
use tokio::{
    task::JoinError,
    time::{self, sleep_until, timeout_at},
};

#[cfg(feature = "daemon")]
pub(crate) async fn on_pool<T, F>(job: F) -> Result<T, Error>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    output_of(task::spawn_blocking(job).await).ok_or(Error::WatchyStopped)
}

pub(crate) fn output_of<T>(ended: Result<T, JoinError>) -> Option<T> {
    match ended {
        Ok(output) => Some(output),
        Err(error) => match error.try_into_panic() {
            Ok(panic) => resume_unwind(panic),
            Err(_) => None,
        },
    }
}

// <llm-prose>
/// We use `catch_unwind` instead of checking `thread::panicking` in `Drop`, because
/// `thread::panicking` also returns true if the program panics and drops its runtime with
/// our tasks.
// </llm-prose>
pub(crate) async fn catch_panic<F: Future>(future: F) -> thread::Result<F::Output> {
    let mut future = pin!(future);
    poll_fn(|cx| {
        let polled = catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx)));
        match polled {
            Ok(polled) => polled.map(Ok),
            Err(panic) => Poll::Ready(Err(panic)),
        }
    })
    .await
}

// <llm-prose>
/// The steps of a query share a `Deadline` so the timeout doesn't reset at each step.
// </llm-prose>
#[derive(Clone, Copy, Debug)]
pub(crate) struct Deadline {
    pub(crate) asked: Instant,
    pub(crate) timeout: Option<Duration>,
    grace: Duration,
}

impl Deadline {
    pub(crate) fn new(timeout: Option<Duration>) -> Self {
        Self { asked: now(), timeout, grace: Duration::ZERO }
    }

    #[cfg(feature = "daemon")]
    pub(crate) fn with_grace(timeout: Option<Duration>, grace: Duration) -> Self {
        Self { grace, ..Self::new(timeout) }
    }

    pub(crate) fn at(self) -> Option<Instant> {
        self.asked.checked_add(self.timeout?.saturating_add(self.grace))
    }

    pub(crate) fn has_passed(self) -> bool {
        self.at().is_some_and(|at| at < now())
    }

    pub(crate) async fn limit<F: Future>(self, future: F) -> Result<F::Output, TimedOut> {
        match self.timeout.zip(self.at()) {
            Some((timeout, at)) => {
                timeout_at(at.into(), future).await.map_err(|_| TimedOut(timeout))
            }
            None => Ok(future.await),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimedOut(pub(crate) Duration);

// <llm-prose>
/// Uses Tokio's clock, which tests can pause.
// </llm-prose>
pub(crate) fn now() -> Instant {
    time::Instant::now().into_std()
}

pub(crate) async fn sleep_until_time(time: Option<Instant>) {
    match time {
        Some(time) => sleep_until(time.into()).await,
        None => pending().await,
    }
}
