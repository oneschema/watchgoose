// SPDX-License-Identifier: MPL-2.0

use crate::{
    actor::{ForgetRequest, Message, Reply, SyncRequest, Waiter},
    error::{EndReason, Error},
    ignore::IgnoreRules,
    mailbox,
    runtime::{Deadline, TimedOut},
    schedule::{Checks, Requested},
    sync::{SyncMode, Wait, WaitOutcome},
    view::View,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    runtime::Handle,
    select,
    sync::{mpsc::UnboundedSender, watch},
};
use watchgoose_core::path::RelPath;

#[derive(Clone, Debug)]
pub(crate) enum Published {
    Watching(Arc<View>),
    Unwatched(Arc<View>),
    GanderStopped(Arc<View>),
    Refused { view: Arc<View>, reason: EndReason },
    Crashed,
}

impl Published {
    fn has_ended(&self) -> bool {
        match self {
            Self::Watching(_) => false,
            Self::Unwatched(_)
            | Self::GanderStopped(_)
            | Self::Refused { .. }
            | Self::Crashed => true,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RootHandle {
    pub(crate) root: PathBuf,
    pub(crate) rules: Option<Arc<IgnoreRules>>,
    pub(crate) mailbox: UnboundedSender<Message>,
    pub(crate) published: watch::Receiver<Published>,
    pub(crate) runtime: Handle,
}

impl RootHandle {
    pub(crate) fn path(&self) -> &Path {
        &self.root
    }

    pub(crate) fn ignore_rules(&self) -> Option<&IgnoreRules> {
        self.rules.as_deref()
    }

    pub(crate) fn runtime(&self) -> &Handle {
        &self.runtime
    }

    pub(crate) fn is_same_watch(&self, other: &Self) -> bool {
        self.mailbox.same_channel(&other.mailbox)
    }

    pub(crate) fn is_watching(&self) -> bool {
        !self.published.borrow().has_ended()
    }

    pub(crate) fn view(&self) -> Result<Arc<View>, Error> {
        match &*self.published.borrow() {
            Published::Watching(view)
            | Published::Unwatched(view)
            | Published::GanderStopped(view)
            | Published::Refused { view, .. } => Ok(view.clone()),
            Published::Crashed => Err(self.ended(EndReason::Crashed)),
        }
    }

    pub(crate) async fn sync(
        &self,
        mode: SyncMode,
        timeout: Option<Duration>,
    ) -> Result<Arc<View>, Error> {
        self.sync_until(mode, None, Deadline::new(timeout)).await
    }

    pub(crate) async fn sync_until(
        &self,
        mode: SyncMode,
        max_age: Option<Duration>,
        deadline: Deadline,
    ) -> Result<Arc<View>, Error> {
        let requested = match mode {
            SyncMode::Crawl => Requested::Crawl,
            SyncMode::Normal => Requested::Normal,
            SyncMode::Events => Requested::Events,
            SyncMode::None => {
                if !self.is_watching() {
                    return Err(self.why_it_ended().await);
                }
                let view = self.view()?;
                // <llm-prose>
                // Until a sync has succeeded, the view can be missing files without the
                // result saying so.
                // </llm-prose>
                if view.is_synced() {
                    return Ok(view);
                }
                Requested::Normal
            }
        };
        let asked = deadline.asked;
        let answer = self
            .ask(|reply| Message::Sync(SyncRequest { requested, max_age, asked, reply }));
        match deadline.limit(answer).await {
            Ok(answer) => answer?,
            Err(timed_out) => Err(self.timed_out(timed_out)),
        }
    }

    pub(crate) async fn forget_deleted(&self, min_age: Duration) -> Result<(), Error> {
        self.ask(|reply| Message::ForgetDeleted(ForgetRequest { min_age, reply })).await
    }

    pub(crate) async fn look_again(&self, paths: Vec<RelPath>) -> Result<(), Error> {
        self.ask(|reply| Message::LookAgain { paths, reply }).await
    }

    pub(crate) async fn wait(
        &self,
        wait: Wait,
        checks: Checks,
    ) -> Result<WaitOutcome, Error> {
        let Wait { after, settle, timeout } = wait;
        let deadline = Deadline::new(timeout).at();
        self.ask(|reply| Message::Wait(Waiter { after, settle, checks, deadline, reply }))
            .await?
    }

    pub(crate) async fn ask<T, F>(&self, message: F) -> Result<T, Error>
    where
        F: FnOnce(Reply<T>) -> Message,
    {
        match mailbox::ask(&self.mailbox, message).await {
            Some(answer) => Ok(answer),
            None => Err(self.why_it_ended().await),
        }
    }

    pub(crate) async fn unless_ended<T, F>(&self, call: F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        select! {
            biased;
            error = self.why_it_ended() => Err(error),
            result = call => result,
        }
    }

    // <llm-prose>
    /// A caller can see its request dropped before the root's task publishes the end
    /// state, so we wait for it.
    // </llm-prose>
    pub(crate) async fn why_it_ended(&self) -> Error {
        let mut published = self.published.clone();
        match published.wait_for(Published::has_ended).await.as_deref() {
            Ok(Published::Crashed) => self.ended(EndReason::Crashed),
            Ok(Published::Unwatched(_)) => self.ended(EndReason::Unwatched),
            Ok(Published::Refused { reason, .. }) => self.ended(reason.clone()),
            Ok(Published::Watching(_) | Published::GanderStopped(_)) | Err(_) => {
                Error::GanderStopped
            }
        }
    }

    fn ended(&self, reason: EndReason) -> Error {
        Error::WatchEnded { root: self.root.clone(), reason }
    }

    // <llm-prose>
    /// Returns after the root's task has dropped the engine.
    // </llm-prose>
    pub(crate) async fn closed(&self) {
        let mut published = self.published.clone();
        while published.changed().await.is_ok() {}
    }

    pub(super) fn timed_out(&self, TimedOut(timeout): TimedOut) -> Error {
        Error::TimedOut { root: self.root.clone(), timeout }
    }
}
