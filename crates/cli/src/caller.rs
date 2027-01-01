// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Tracks a request's caller so long queries can stop early once nobody wants the answer.
//! Blocking code calls `Caller::check` periodically, and async waits use
//! `Caller::unless_gone`.
// </llm-prose>

use crate::{error::CommandError, utf8::AcceptedStrings};
use std::time::{Duration, Instant};
use tokio::{select, time::sleep};
use tokio_util::sync::CancellationToken;
use watchgoose_types::units::ProcessId;

#[derive(Clone, Debug)]
pub struct Caller {
    kind: CallerKind,
    gone: CancellationToken,
    // <llm-prose>
    /// The connection updates this on each request because the daemon answers in the
    /// latest request's encoding. Subscription searches use it too.
    // </llm-prose>
    pub accepted: AcceptedStrings,
    // <llm-prose>
    /// The client's process ID if the operating system provides it, only for statistics.
    // </llm-prose>
    pub pid: Option<ProcessId>,
    // <llm-prose>
    /// When the client sent its latest request, starting its `sync_timeout`.
    // </llm-prose>
    pub asked: Instant,
}

impl Caller {
    pub fn client(gone: CancellationToken, accepted: AcceptedStrings) -> Self {
        Self {
            kind: CallerKind::Client,
            gone,
            accepted,
            pid: None,
            asked: Instant::now(),
        }
    }

    pub fn internal() -> Self {
        Self::client(CancellationToken::new(), AcceptedStrings::Any)
    }

    pub fn trigger(stop: CancellationToken, accepted: AcceptedStrings) -> Self {
        Self { kind: CallerKind::Trigger, ..Self::client(stop, accepted) }
    }

    pub fn check(&self) -> Result<(), CommandError> {
        if self.gone.is_cancelled() { Err(self.gone_error()) } else { Ok(()) }
    }

    pub async fn unless_gone<F: Future>(
        &self,
        work: F,
    ) -> Result<F::Output, CommandError> {
        self.gone.run_until_cancelled(work).await.ok_or_else(|| self.gone_error())
    }

    // <llm-prose>
    /// Like `unless_gone`, but allows `time` more after the client leaves so a program
    /// can send a command and exit without reading the answer, while still stopping work
    /// that never finishes.
    // </llm-prose>
    pub async fn unless_gone_for<F: Future>(
        &self,
        time: Duration,
        work: F,
    ) -> Result<F::Output, CommandError> {
        let gone = async {
            self.gone.cancelled().await;
            sleep(time).await;
        };
        select! {
            biased;
            output = work => Ok(output),
            () = gone => Err(self.gone_error()),
        }
    }

    fn gone_error(&self) -> CommandError {
        CommandError::query_exec(match self.kind {
            CallerKind::Client => "the client has left",
            CallerKind::Trigger => "the trigger was stopped",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallerKind {
    Client,
    Trigger,
}
