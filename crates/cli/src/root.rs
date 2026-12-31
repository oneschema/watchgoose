// SPDX-License-Identifier: MPL-2.0

mod actor;
mod barrier;
mod error;
mod journal;
mod snapshot;
mod status;
mod time_limit;
mod warning;

pub use actor::{End, RootActor};
pub use error::{SyncError, WatchEnd};
pub use snapshot::Snapshot;
pub use time_limit::TimeLimit;

use crate::{
    clock::{Clock, Era},
    config::{RootConfig, Settings, WrongType},
    error::CommandError,
    query::Freshness,
    registry::{Registry, WatchKey},
    runtime::{FreeOnPool, blocking},
    system::{canonicalize, plain_path},
};
#[cfg(test)]
use crate::{
    inspect::Inspect,
    sync_gate::{HeldSyncs, SyncGate},
};
use actor::{Message, Reply, RootStatus};
#[cfg(test)]
use std::sync::{Mutex, MutexGuard};
use std::{
    fmt,
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use watchy::{
    LocalRoot, SyncMode,
    mailbox::mailbox,
    view::{Tick, View},
    wire::Wire,
};
use watchy_sys::CaseSensitivity;

const RECRAWL_REASON: &str = "debug-recrawl";
const RETIRED_SETTING: &str = "watchy_trust_fsevents";
const SYNC_TIMEOUT: Duration = Duration::from_secs(60);

// <llm-prose>
/// A handle to the task in `actor` that owns a root's mutable state.
///
/// The mailbox is unbounded, but it can't grow without bound because callers wait for
/// each request's answer.
// </llm-prose>
pub struct Root {
    era: Era,
    config: RootConfig,
    settings: Settings,
    case: CaseSensitivity,
    started: Instant,
    watched: FreeOnPool<LocalRoot>,
    messages: mpsc::UnboundedSender<Message>,
    status: watch::Receiver<RootStatus>,
    registry: Registry,
    #[cfg(test)]
    hooks: Mutex<TestHooks>,
    #[cfg(test)]
    sync_gate: Arc<SyncGate>,
}

impl Root {
    pub fn create(
        watched: LocalRoot,
        daemon_started: SystemTime,
        config: RootConfig,
        case: CaseSensitivity,
        registry: Registry,
        #[cfg(test)] sync_gate: Arc<SyncGate>,
    ) -> Result<RootActor, CommandError> {
        let settings = Settings::new(&config)
            .map_err(|error: WrongType| CommandError::RootResolve(error.to_string()))?;
        let view = watched.view();
        let view = view.map_err(|error| CommandError::RootResolve(error.to_string()))?;
        if config.file.contains_key(RETIRED_SETTING) {
            warn!(
                "{}: the setting {RETIRED_SETTING} has no effect any more, because queries \
                 now use events on every system. Remove it from the config file. To read the \
                 whole tree in each query instead, set watchy_always_crawl to true",
                plain_path(watched.path()).display()
            );
        }
        let (messages, received) = mailbox();
        let (status_sender, status) = watch::channel(RootStatus::default());
        let root = Self {
            era: Era::new(daemon_started, view.clock().to_message().watch),
            config,
            settings,
            case,
            started: Instant::now(),
            watched: FreeOnPool::new(watched),
            messages,
            status,
            registry,
            #[cfg(test)]
            hooks: Mutex::default(),
            #[cfg(test)]
            sync_gate,
        };
        let root = Arc::new(root);
        Ok(RootActor::new(root, received, status_sender, &view))
    }

    // <llm-prose>
    /// Returns the path for answers and messages.
    // </llm-prose>
    pub fn path(&self) -> &Path {
        plain_path(self.watched.path())
    }

    pub fn config(&self) -> &RootConfig {
        &self.config
    }

    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    fn sync_mode(&self) -> SyncMode {
        if self.settings.always_crawl { SyncMode::Crawl } else { SyncMode::Normal }
    }

    pub(crate) fn era(&self) -> Era {
        self.era
    }

    pub(crate) fn key(&self) -> WatchKey {
        WatchKey { path: self.path().to_owned(), era: self.era }
    }

    pub(crate) fn idle_reap_age(&self) -> Option<Duration> {
        self.settings.idle_reap_age
    }

    pub async fn synced_clock(
        &self,
        freshness: Freshness,
        asked: Instant,
    ) -> Result<ClockOutput, SyncError> {
        let view = match freshness {
            // <llm-prose>
            // Because this answer includes no files, we skip syncing when `sync_timeout`
            // is 0.
            // </llm-prose>
            Freshness::AllowStale => Snapshot::new(self.watched.view()?),
            Freshness::Within(_) => self.sync(freshness, asked).await?.snapshot,
        };
        Ok(ClockOutput {
            clock: Clock { era: self.era, tick: self.now(&view) },
            warning: self.warning(&view, &view.unreadable()),
        })
    }

    #[cfg(test)]
    pub(crate) fn latest_clock(&self) -> Clock {
        Clock { era: self.era, tick: self.now(&self.view_for_test()) }
    }

    // <llm-prose>
    /// Picks the tick for an answer's clock without advancing it when a background sync
    /// finds nothing.
    ///
    /// Because the library also syncs in the background, we don't return
    /// `view.clock().tick()` directly. We cap `synced` at the snapshot's clock because
    /// `synced` can come from a sync that finished after this snapshot was taken.
    /// Otherwise, the client would never hear about changes in between.
    // </llm-prose>
    fn now(&self, view: &View) -> Tick {
        let synced = self.status.borrow().synced;
        view.last_change().max(synced.min(view.clock().tick()))
    }

    pub fn view(&self) -> Result<Arc<View>, CommandError> {
        self.watched.view().map_err(CommandError::failed)
    }

    // <llm-prose>
    /// Returns a time limit measured from `asked` so anything the caller waits for next
    /// shares the same timeout.
    // </llm-prose>
    pub async fn sync(
        &self,
        freshness: Freshness,
        asked: Instant,
    ) -> Result<RequestedSync, SyncError> {
        let (mode, timeout) = match freshness {
            Freshness::Within(timeout) => (self.sync_mode(), timeout),
            // <llm-prose>
            // A `sync_timeout` of 0 skips syncing, except `SyncMode::None` still syncs if
            // the tree has never been read so the answer won't silently omit files.
            // </llm-prose>
            Freshness::AllowStale => (SyncMode::None, SYNC_TIMEOUT),
        };
        let limit = TimeLimit::since(asked, timeout);
        let snapshot = self.update(mode, Some(limit)).await?;
        Ok(RequestedSync { snapshot })
    }

    pub async fn recrawl(&self) -> Result<(), CommandError> {
        let _ = self.ask(|reply| Message::CountRecrawl { reply }).await;
        info!("{}: {RECRAWL_REASON}: scheduling a tree recrawl", self.path().display());
        self.update(SyncMode::Crawl, None)
            .await
            .map(drop)
            .map_err(|error| CommandError::failed(format!("the recrawl failed: {error}")))
    }

    // <llm-prose>
    /// Syncs the view, notifies the root's task, and ends the watch if the root is lost.
    // </llm-prose>
    pub async fn update(
        &self,
        mode: SyncMode,
        limit: Option<TimeLimit>,
    ) -> Result<Snapshot, SyncError> {
        match self.sync_library(mode, limit).await {
            Ok(view) => {
                let synced = view.clone();
                // <llm-prose>
                // We wait for the root's task to publish this sync's tick so a client's
                // next answer can't get an older clock.
                // </llm-prose>
                let _ =
                    self.ask(|reply| Message::Synced { mode, view: synced, reply }).await;
                Ok(view)
            }
            Err(error) => {
                if !error.ends_watch() {
                    return Err(error);
                }
                let _ = self.registry.end_watch(self, &error).await;
                // <llm-prose>
                // Another caller may have ended the watch while this sync ran, and its
                // reason is more informative than the library's error.
                // </llm-prose>
                let ended = self.end_reason();
                Err(ended.map_or(error, SyncError::Ended))
            }
        }
    }

    pub(crate) async fn sync_library(
        &self,
        mode: SyncMode,
        limit: Option<TimeLimit>,
    ) -> Result<Snapshot, SyncError> {
        #[cfg(test)]
        {
            let mut hooks = self.hooks();
            hooks.requested_modes.push(mode);
            hooks.sync_requested.notify_one();
            if let Some(error) = hooks.next_failure.take() {
                return Err(error);
            }
        }
        if let Some(limit) = limit.filter(|limit| limit.left().is_zero()) {
            return Err(SyncError::TimedOut(limit.timeout));
        }
        let synced = self.watched.sync_view(mode, limit.map(TimeLimit::left)).await;
        synced
            .map(Snapshot::new)
            .map_err(|error| SyncError::from(error).with_limit(limit))
    }

    // <llm-prose>
    /// Returns a `WatchEnd` if the root's path now resolves to a different path.
    ///
    /// For example, if `/a/b` is watched and `/a` becomes a symlink to `/c`, commands for
    /// `/a/b` look for a root at `/c/b` and won't find this watch.
    // </llm-prose>
    pub(crate) async fn moved(&self) -> Option<WatchEnd> {
        let path = self.path().to_owned();
        blocking(move || moved(&path)).await
    }

    pub(crate) async fn closed(&self) {
        let mut status = self.status.clone();
        while status.changed().await.is_ok() {}
    }

    pub async fn forget_deleted(&self, min_age: Duration) -> Result<(), SyncError> {
        self.ask(|reply| Message::ForgetDeleted { min_age, reply }).await?
    }

    async fn ask<T, F>(&self, message: F) -> Result<T, SyncError>
    where
        F: FnOnce(Reply<T>) -> Message,
    {
        let (reply, answer) = oneshot::channel();
        self.send(message(reply));
        self.receive(answer).await
    }

    async fn receive<T>(&self, answer: oneshot::Receiver<T>) -> Result<T, SyncError> {
        match answer.await {
            Ok(answer) => Ok(answer),
            // <llm-prose>
            // The root's task drops requests only when the watch has ended or is about
            // to.
            // </llm-prose>
            Err(_) => Err(self.why_it_ended().await),
        }
    }

    async fn why_it_ended(&self) -> SyncError {
        let end = self.wait_for_end().await;
        let reason = end.map(|end| end.reason);
        SyncError::Ended(reason.unwrap_or_else(|| "root was cancelled".to_owned()))
    }

    pub(crate) fn end_reason(&self) -> Option<String> {
        self.status.borrow().ended.as_ref().map(|end| end.reason.clone())
    }

    async fn wait_for_end(&self) -> Option<WatchEnd> {
        let mut status = self.status.clone();
        status.wait_for(|status| status.ended.is_some()).await.ok()?.ended.clone()
    }

    fn send(&self, message: Message) {
        // <llm-prose>
        // Sending fails if the watch has ended, and callers that need an answer notice
        // when their reply channel drops.
        // </llm-prose>
        let _ = self.messages.send(message);
    }

    #[cfg(test)]
    pub(crate) fn view_for_test(&self) -> Arc<View> {
        self.view().expect("the library hasn't crashed")
    }

    #[cfg(test)]
    pub(crate) fn hold_syncs(&self) -> HeldSyncs {
        SyncGate::close(&self.sync_gate)
    }

    #[cfg(test)]
    pub(crate) fn hooks(&self) -> MutexGuard<'_, TestHooks> {
        self.hooks.lock().expect("no thread panicked with this lock")
    }

    #[cfg(test)]
    pub(crate) async fn inspect<T, F>(&self, run: F) -> T
    where
        T: Send + 'static,
        F: FnOnce(&mut RootActor) -> T + Send + 'static,
    {
        let result = self.ask(|reply| {
            Message::Inspect(Inspect(Box::new(move |actor| {
                let _ = reply.send(run(actor));
            })))
        });
        result.await.expect("the root is watched")
    }
}

impl fmt::Debug for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Root").field("path", &self.path()).finish_non_exhaustive()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        debug!("root: final ref on {}", self.path().display());
    }
}

// <llm-prose>
/// Like `Root::moved`, for a job on the blocking pool.
// </llm-prose>
pub fn moved(root: &Path) -> Option<WatchEnd> {
    // <llm-prose>
    // We leave errors such as a missing root to the next sync, which fails too and ends
    // the watch with an error explaining why.
    // </llm-prose>
    let resolved = canonicalize(root).ok()?;
    (resolved != root).then(|| {
        let reason = format!(
            "{} is now {}, because a directory above it was replaced with a symlink. Watch \
             it again under that name",
            root.display(),
            resolved.display()
        );
        reason.into()
    })
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestHooks {
    pub(crate) requested_modes: Vec<SyncMode>,
    pub(crate) sync_requested: Arc<Notify>,
    pub(crate) next_failure: Option<SyncError>,
}

#[derive(Clone, Debug)]
pub struct RequestedSync {
    pub snapshot: Snapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClockOutput {
    pub clock: Clock,
    pub warning: Option<String>,
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
