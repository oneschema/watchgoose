// SPDX-License-Identifier: MPL-2.0

use crate::{
    actor::Message,
    clock::{Clock, WatchId},
    error::Error,
    file::WatchedFile,
    files::FilesHandle,
    ignore::{Ignore, IgnoreRules, only_entries},
    options::{Options, WatchOptions},
    query::{Query, QueryResult},
    root::RootHandle,
    roots::RootsHandle,
    schedule::Checks,
    stats::RootStats,
    subscription::Subscription,
    sync::{SyncMode, Synced, Wait, WaitOutcome},
    view::View,
};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::runtime::Handle;
use watchgoose_core::{
    directory_fds::DirectoryFds,
    file_watch::FileWatchId,
    full_crawls::FullCrawls,
    path::RelPath,
    store::{Doubts, HiddenPaths},
};
use watchgoose_sys::{EventReach, absolute};

// <llm-prose>
/// A [`Gander`](crate::Gander) that runs its watches in this process.
///
/// Use it when you need your own ignore rules ([`watch_with`](Self::watch_with)), view
/// snapshots ([`LocalRoot::view`]), or [`LocalRoot::unwatch`] to wait until a watch ends.
/// Convert it into a `Gander` with [`Gander::from`](crate::Gander::from).
// </llm-prose>
#[derive(Clone)]
pub struct LocalGander {
    runtime: Handle,
    directory_fds: DirectoryFds,
    roots: RootsHandle,
    files: FilesHandle,
}

impl LocalGander {
    // <llm-prose>
    /// See [`Gander::new`].
    ///
    /// [`Gander::new`]: crate::Gander::new
    // </llm-prose>
    pub fn new() -> Self {
        Self::with_options(Options::default())
    }

    // <llm-prose>
    /// Like [`new`](Self::new), with `options`.
    ///
    /// Panics if called outside a Tokio runtime.
    // </llm-prose>
    pub fn with_options(options: Options) -> Self {
        let Options { directory_fds } = options;
        let runtime = Handle::current();
        Self {
            roots: RootsHandle::spawn(
                EventReach::Tree,
                directory_fds.clone(),
                runtime.clone(),
            ),
            files: FilesHandle::spawn(),
            runtime,
            directory_fds,
        }
    }

    // <llm-prose>
    /// See [`Gander::watch`].
    ///
    /// [`Gander::watch`]: crate::Gander::watch
    // </llm-prose>
    pub async fn watch<P: AsRef<Path>>(&self, path: P) -> Result<LocalRoot, Error> {
        self.watch_with(path, WatchOptions::default()).await
    }

    // <llm-prose>
    /// Like [`watch`](Self::watch), with `options`.
    ///
    /// If this `LocalGander` already watches the directory, `options` must match the ones
    /// that started the watch, or this fails with
    /// [`Error::WatchedWithOtherRules`](crate::Error::WatchedWithOtherRules). For
    /// `options.ignore`, gander compares the choices themselves rather than which paths
    /// they leave out, so `Ignore::Project` doesn't match `Ignore::Rules` with the
    /// project's own rules. Two choices match in these cases:
    ///
    /// - [`Ignore::Project`](crate::Ignore::Project) matches `Ignore::Project` even if
    ///   `.watchmanconfig` has changed since the watch started. The file isn't read
    ///   again.
    /// - [`Ignore::Rules`](crate::Ignore::Rules) matches `Ignore::Rules` with the same
    ///   rules in the same order, and [`Ignore::Nothing`](crate::Ignore::Nothing) matches
    ///   an empty rule list.
    /// - [`Ignore::Function`](crate::Ignore::Function) matches only clones of the same
    ///   [`HiddenPaths`](crate::HiddenPaths). Two calls to
    ///   [`HiddenPaths::new`](crate::HiddenPaths::new) don't match.
    ///
    /// To watch a directory with two different choices at the same time, use two
    /// `LocalGander` instances. To change a watch's choice, call [`LocalRoot::unwatch`]
    /// and watch the directory again. Dropping the handles isn't enough, because the
    /// watch stays alive while its [`Gander`](crate::Gander) exists.
    ///
    /// ```no_run
    /// use gander::{Ignore, WatchOptions};
    ///
    /// # async fn example(gander: gander::LocalGander) -> Result<(), gander::Error> {
    /// let options = WatchOptions { ignore: Ignore::Nothing, ..WatchOptions::default() };
    /// let root = gander.watch_with("project", options).await?;
    /// # Ok(())
    /// # }
    /// ```
    // </llm-prose>
    pub async fn watch_with<P: AsRef<Path>>(
        &self,
        path: P,
        options: WatchOptions,
    ) -> Result<LocalRoot, Error> {
        let root = self.roots.watch(path.as_ref(), options).await?;
        Ok(LocalRoot { roots: self.roots.clone(), root })
    }

    // <llm-prose>
    /// See [`Gander::watch_entries`].
    ///
    /// [`Gander::watch_entries`]: crate::Gander::watch_entries
    // </llm-prose>
    pub async fn watch_entries<P: AsRef<Path>>(
        &self,
        path: P,
    ) -> Result<LocalRoot, Error> {
        let roots = RootsHandle::spawn(
            EventReach::Directory,
            self.directory_fds.clone(),
            self.runtime.clone(),
        );
        let options = WatchOptions {
            ignore: Ignore::Function(HiddenPaths::new(only_entries)),
            full_crawls: FullCrawls::Allow,
        };
        let root = roots.watch(path.as_ref(), options).await?;
        Ok(LocalRoot { roots, root })
    }

    // <llm-prose>
    /// See [`Gander::watch_file`].
    ///
    /// [`Gander::watch_file`]: crate::Gander::watch_file
    // </llm-prose>
    pub async fn watch_file<P: AsRef<Path>>(
        &self,
        path: P,
    ) -> Result<WatchedFile, Error> {
        let path = path.as_ref();
        let absolute = absolute(path).map_err(|error| Error::cant_watch(path, &error))?;
        let id = FileWatchId(WatchId::random().0);
        self.files.watch(absolute, id).await.map(WatchedFile)
    }

    // <llm-prose>
    /// See [`Gander::roots`].
    ///
    /// [`Gander::roots`]: crate::Gander::roots
    // </llm-prose>
    pub async fn roots(&self) -> Result<Vec<PathBuf>, Error> {
        self.roots.paths().await
    }
}

impl Default for LocalGander {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LocalGander {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalGander").finish_non_exhaustive()
    }
}

// <llm-prose>
/// A [`WatchedRoot`](crate::WatchedRoot) whose watch runs in this process.
///
/// Convert it into a `WatchedRoot` with [`WatchedRoot::from`](crate::WatchedRoot::from).
// </llm-prose>
#[derive(Clone)]
pub struct LocalRoot {
    roots: RootsHandle,
    pub(crate) root: RootHandle,
}

impl LocalRoot {
    // <llm-prose>
    /// See [`WatchedRoot::path`].
    ///
    /// [`WatchedRoot::path`]: crate::WatchedRoot::path
    // </llm-prose>
    pub fn path(&self) -> &Path {
        self.root.path()
    }

    // <llm-prose>
    /// See [`WatchedRoot::ignore_rules`].
    ///
    /// [`WatchedRoot::ignore_rules`]: crate::WatchedRoot::ignore_rules
    // </llm-prose>
    pub fn ignore_rules(&self) -> Option<&IgnoreRules> {
        self.root.ignore_rules()
    }

    // <llm-prose>
    /// See [`WatchedRoot::query`].
    ///
    /// [`WatchedRoot::query`]: crate::WatchedRoot::query
    // </llm-prose>
    pub async fn query(&self, query: Query) -> Result<QueryResult, Error> {
        self.root.query(query).await
    }

    // <llm-prose>
    /// Like [`query`](Self::query), except `doubts` controls whether to include files
    /// with [`File::has_doubt`](crate::view::File::has_doubt) set.
    ///
    /// A caller that leaves them out hears about them after the next background check.
    // </llm-prose>
    pub async fn query_with(
        &self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        self.root.query_with(query, doubts).await
    }

    // <llm-prose>
    /// See [`WatchedRoot::since`].
    ///
    /// [`WatchedRoot::since`]: crate::WatchedRoot::since
    // </llm-prose>
    pub async fn since(&self, clock: Clock) -> Result<QueryResult, Error> {
        self.query(Query { since: Some(clock), ..Query::default() }).await
    }

    // <llm-prose>
    /// See [`WatchedRoot::sync`].
    ///
    /// [`WatchedRoot::sync`]: crate::WatchedRoot::sync
    // </llm-prose>
    pub async fn sync(
        &self,
        mode: SyncMode,
        timeout: Option<Duration>,
    ) -> Result<Synced, Error> {
        let view = self.sync_view(mode, timeout).await?;
        Ok(Synced { clock: view.clock(), crawl: view.crawl() })
    }

    // <llm-prose>
    /// Like [`sync`](Self::sync), but returns the view snapshot that the sync produced.
    ///
    /// Use this instead of calling `sync` followed by [`view`](Self::view) when you need
    /// results as complete as a [`query`](Self::query). Because `view` returns the newest
    /// snapshot, a later failed sync can leave it missing files that exist.
    // </llm-prose>
    pub async fn sync_view(
        &self,
        mode: SyncMode,
        timeout: Option<Duration>,
    ) -> Result<Arc<View>, Error> {
        self.root.sync(mode, timeout).await
    }

    // <llm-prose>
    /// Returns the newest snapshot of the view without syncing or waiting for a running
    /// sync.
    ///
    /// Use this to search the tree in ways a [`Query`] can't express. Until a sync has
    /// succeeded, the snapshot can be missing files (see
    /// [`View::is_synced`](crate::view::View::is_synced)). Holding the snapshot blocks
    /// nothing, but it uses memory (see [`View`](crate::view::View)).
    ///
    /// This still works after [`unwatch`](LocalRoot::unwatch), and fails with
    /// [`Error::WatchEnded`](crate::Error::WatchEnded) and
    /// [`EndReason::Crashed`](crate::EndReason::Crashed) if the watch has crashed.
    // </llm-prose>
    pub fn view(&self) -> Result<Arc<View>, Error> {
        self.root.view()
    }

    // <llm-prose>
    /// See [`WatchedRoot::clock`].
    ///
    /// [`WatchedRoot::clock`]: crate::WatchedRoot::clock
    // </llm-prose>
    pub async fn clock(&self) -> Result<Clock, Error> {
        self.sync(SyncMode::Normal, None).await.map(|synced| synced.clock)
    }

    // <llm-prose>
    /// See [`WatchedRoot::subscribe`].
    ///
    /// [`WatchedRoot::subscribe`]: crate::WatchedRoot::subscribe
    // </llm-prose>
    pub fn subscribe(&self, query: Query, settle: Duration) -> Subscription {
        Subscription::new(self.clone().into(), query, settle)
    }

    // <llm-prose>
    /// Returns statistics about the root's view, syncs, and checks, without waiting for a
    /// sync.
    // </llm-prose>
    pub async fn stats(&self) -> Result<RootStats, Error> {
        self.root.ask(Message::Stats).await
    }

    // <llm-prose>
    /// See [`WatchedRoot::look_again`].
    ///
    /// [`WatchedRoot::look_again`]: crate::WatchedRoot::look_again
    // </llm-prose>
    pub async fn look_again(&self, paths: Vec<RelPath>) -> Result<(), Error> {
        self.root.look_again(paths).await
    }

    // <llm-prose>
    /// See [`WatchedRoot::wait`].
    ///
    /// [`WatchedRoot::wait`]: crate::WatchedRoot::wait
    // </llm-prose>
    pub async fn wait(&self, wait: Wait) -> Result<WaitOutcome, Error> {
        self.root.wait(wait, Checks::WhenDue).await
    }

    // <llm-prose>
    /// Like [`WatchedRoot::wait`](crate::WatchedRoot::wait), without triggering checks of
    /// uncovered paths ([`Uncovered`](crate::Uncovered)) or crawling after lost events.
    ///
    /// This saves work when you don't need to hear about changes immediately, but a
    /// change that only a check finds or announces may never end this wait unless another
    /// caller triggers a check.
    ///
    /// A loss of events ends this wait as soon as gander notices it, and the wait also
    /// ends when another call (such as a query) crawls after a loss.
    ///
    /// On illumos, gander sometimes can't tell whether events were lost, for example in a
    /// chroot. That ends a wait once. After that, until the problem clears, only changes
    /// that generate an event or that another call finds will end this wait.
    ///
    /// On Linux and illumos, this doesn't notice if a directory above the root is
    /// renamed. The next query or sync does.
    // </llm-prose>
    pub async fn wait_for_events(&self, wait: Wait) -> Result<WaitOutcome, Error> {
        self.root.wait(wait, Checks::Never).await
    }

    // <llm-prose>
    /// Forgets paths that were deleted at least `min_age` ago to save memory.
    ///
    /// Gander remembers deleted paths so queries can report deletions after their
    /// [`Query::since`] clock. A query with a clock from before a forgotten deletion gets
    /// a fresh result ([`Changes::Fresh`](crate::Changes::Fresh)).
    ///
    /// Unless `min_age` is zero, a deletion can stay longer than `min_age`:
    ///
    /// - Up to two seconds longer, because deletion times are stored in whole seconds.
    /// - Up to one-eighth of the gap before the sync that found the deletion, in case the
    ///   system clock moved back. After a day without a sync, that is three hours.
    ///
    /// If you drop the future after the request is accepted, the paths are still
    /// forgotten.
    // </llm-prose>
    pub async fn forget_deleted(&self, min_age: Duration) -> Result<(), Error> {
        self.root.forget_deleted(min_age).await
    }

    // <llm-prose>
    /// Stops watching the root.
    ///
    /// Queries, syncs, and waits on this watch (including waits already in progress) then
    /// fail with [`Error::WatchEnded`](crate::Error::WatchEnded) and
    /// [`EndReason::Unwatched`](crate::EndReason::Unwatched). This returns once any
    /// running sync finishes and the watch has closed everything it had open, though on
    /// macOS the system can close the event stream's files a moment later. Dropping the
    /// future after the request is accepted still ends the watch.
    ///
    /// If the watch has already stopped, this fails once any running sync finishes, or
    /// immediately if the runtime has shut down.
    // </llm-prose>
    pub async fn unwatch(&self) -> Result<(), Error> {
        self.roots.unwatch(self.root.clone()).await
    }
}

impl fmt::Debug for LocalRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalRoot").field("root", &self.path()).finish_non_exhaustive()
    }
}
