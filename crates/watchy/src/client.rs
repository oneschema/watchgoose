// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::Clock,
    error::Error,
    ignore::IgnoreRules,
    local::{LocalRoot, LocalWatchy},
    query::{Query, QueryResult},
    sync::{SyncMode, Synced, Wait, WaitOutcome},
};
use std::{
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use watchy_core::path::RelPath;

macro_rules! on_backend {
    ($enum:ident, $self:ident, $backend:ident => $call:expr) => {
        match &$self.0 {
            $enum::Local($backend) => $call,
        }
    };
}

// <llm-prose>
/// The entry point to watchy for watching directories.
///
/// Clones of a `Watchy` share the same watches.
///
/// A root stays watched until the `Watchy`, its clones, and every [`WatchedRoot`] created
/// from them are dropped. Watches then end in the background (call [`LocalRoot::unwatch`]
/// to wait until one has ended).
///
/// [`Watchy::new`]: crate::Watchy::new
/// [`LocalRoot::unwatch`]: crate::LocalRoot::unwatch
// </llm-prose>
#[derive(Clone)]
pub struct Watchy(WatchyBackend);

impl Watchy {
    // <llm-prose>
    /// Creates a `Watchy` that watches in this process.
    ///
    /// Its watches run on the current Tokio runtime, which needs the I/O and time drivers
    /// (`enable_all` turns on both). See [Tokio](crate#tokio) for runtime details.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime.
    ///
    /// Tokio can also panic later if its blocking pool, where watchy runs blocking jobs,
    /// is empty and the operating system refuses to start a thread (see `ulimit -u`). To
    /// avoid that, set a long `thread_keep_alive` on the runtime builder and run one
    /// blocking job early.
    // </llm-prose>
    pub fn new() -> Self {
        LocalWatchy::new().into()
    }

    // <llm-prose>
    /// Starts watching a directory and returns a handle to it.
    ///
    /// If the directory is already watched, this returns another handle to the same
    /// watch. It fails with [`Error::WatchedWithOtherRules`] if that watch uses ignore
    /// rules other than the default [`Ignore::Project`] (see
    /// [`LocalWatchy::watch_with`]).
    ///
    /// This returns without waiting for the tree to be read. Watchy reads it in the
    /// background, and queries made in the meantime wait for that read. Dropping the
    /// future can still leave the directory watched.
    ///
    /// Fails if `path` isn't a directory, if the operating system can't watch it, or if
    /// the project's `.watchmanconfig` is invalid.
    ///
    /// By default, the watch leaves out whatever `.watchmanconfig` ignores and most
    /// contents of the root's own source control directories, such as `.git` (see
    /// [`Ignore::Project`]). To look inside `.git`, watch it as its own root:
    ///
    /// ```no_run
    /// # async fn example(watchy: watchy::Watchy) -> Result<(), watchy::Error> {
    /// // Lists `.git/objects`, but nothing in it.
    /// let project = watchy.watch("project").await?;
    /// // Lists everything in `objects`.
    /// let git = watchy.watch("project/.git").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`Error::WatchedWithOtherRules`]: crate::Error::WatchedWithOtherRules
    /// [`Ignore::Project`]: crate::Ignore::Project
    /// [`LocalWatchy::watch_with`]: crate::LocalWatchy::watch_with
    // </llm-prose>
    pub async fn watch<P: AsRef<Path>>(&self, path: P) -> Result<WatchedRoot, Error> {
        match &self.0 {
            WatchyBackend::Local(watchy) => {
                watchy.watch(path).await.map(WatchedRoot::from)
            }
        }
    }

    // <llm-prose>
    /// Returns the roots that this `Watchy` and its clones watch with [`watch`], with
    /// symlinks resolved.
    ///
    /// [`watch`]: Self::watch
    // </llm-prose>
    pub async fn roots(&self) -> Result<Vec<PathBuf>, Error> {
        on_backend!(WatchyBackend, self, watchy => watchy.roots().await)
    }

    // <llm-prose>
    /// Returns the underlying [`LocalWatchy`].
    // </llm-prose>
    pub fn local(&self) -> Option<&LocalWatchy> {
        match &self.0 {
            WatchyBackend::Local(local) => Some(local),
        }
    }
}

impl From<LocalWatchy> for Watchy {
    fn from(local: LocalWatchy) -> Self {
        Self(WatchyBackend::Local(local))
    }
}

impl Default for Watchy {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Watchy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Watchy").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum WatchyBackend {
    Local(LocalWatchy),
}

// <llm-prose>
/// A handle to a watched root.
///
/// Calling [`Watchy::watch`] on an unwatched directory starts a _watch_. That watch ends
/// in any of these ways:
///
/// - The `Watchy`, its clones, and every handle created from them are dropped. Dropping
///   only this handle doesn't end the watch.
/// - Watchy or your [`Ignore::Function`] panics while watching the root (see
///   [`EndReason::Crashed`]).
/// - Someone calls [`LocalRoot::unwatch`], or the `Watchy`'s Tokio runtime shuts down.
///
/// Each handle is tied to the watch it was created for. Once that watch ends, queries
/// through the handle (as well as [`sync`], [`clock`], `wait`, and `look_again`) fail
/// even if the same path is watched again, while `path`, `ignore_rules`, and `local`
/// still work. Call `Watchy::watch` to get a handle to the new watch.
///
/// If the root is on a network file system whose server is gone, calls wait for it. If
/// your program can't wait:
///
/// - Set [`Query::timeout`] or pass a timeout to [`sync`], so the call fails with
///   [`Error::TimedOut`].
/// - Wrap [`clock`] and [`since`] in `tokio::time::timeout`, because they don't take a
///   timeout.
///
/// [`EndReason::Crashed`]: crate::EndReason::Crashed
/// [`Ignore::Function`]: crate::Ignore::Function
/// [`LocalRoot::unwatch`]: crate::LocalRoot::unwatch
/// [`Error::TimedOut`]: crate::Error::TimedOut
/// [`Query::timeout`]: crate::Query::timeout
/// [`sync`]: Self::sync
/// [`clock`]: Self::clock
/// [`since`]: Self::since
// </llm-prose>
#[derive(Clone)]
pub struct WatchedRoot(RootBackend);

impl WatchedRoot {
    // <llm-prose>
    /// Returns the root's path, with symlinks resolved.
    // </llm-prose>
    pub fn path(&self) -> &Path {
        on_backend!(RootBackend, self, root => root.path())
    }

    // <llm-prose>
    /// Returns the ignore rules for this watch, or `None` if [`Ignore::Function`] is
    /// used.
    ///
    /// [`Ignore::Function`]: crate::Ignore::Function
    // </llm-prose>
    pub fn ignore_rules(&self) -> Option<&IgnoreRules> {
        on_backend!(RootBackend, self, root => root.ignore_rules())
    }

    // <llm-prose>
    /// Syncs according to [`Query::sync`] and runs `query`.
    ///
    /// If you drop the future, you get no result, though a sync the query requested can
    /// still run.
    ///
    /// [`Query::sync`]: crate::Query::sync
    // </llm-prose>
    pub async fn query(&self, query: Query) -> Result<QueryResult, Error> {
        on_backend!(RootBackend, self, root => root.query(query).await)
    }

    // <llm-prose>
    /// Returns what changed after `clock`.
    ///
    /// This runs a query with no filter and the default sync mode, [`SyncMode::Normal`].
    ///
    /// [`SyncMode::Normal`]: crate::SyncMode::Normal
    // </llm-prose>
    pub async fn since(&self, clock: Clock) -> Result<QueryResult, Error> {
        self.query(Query { since: Some(clock), ..Query::default() }).await
    }

    // <llm-prose>
    /// Brings watchy's in-memory _view_ of the tree up to date.
    ///
    /// The view then includes changes that finished before the call, except those `mode`
    /// can miss (see [`SyncMode`]).
    ///
    /// [`SyncMode::None`] leaves the view unchanged, unless no sync has succeeded yet, in
    /// which case it syncs like [`SyncMode::Normal`].
    ///
    /// If you drop the future, the sync can still run.
    ///
    /// [`SyncMode`]: crate::SyncMode
    /// [`SyncMode::None`]: crate::SyncMode::None
    /// [`SyncMode::Normal`]: crate::SyncMode::Normal
    // </llm-prose>
    pub async fn sync(
        &self,
        mode: SyncMode,
        timeout: Option<Duration>,
    ) -> Result<Synced, Error> {
        on_backend!(RootBackend, self, root => root.sync(mode, timeout).await)
    }

    // <llm-prose>
    /// Syncs and returns the resulting [`Clock`], marking a point in the root's history.
    ///
    /// A later query passing this clock as [`Query::since`] returns what watchy finds
    /// after this call. That can include changes made before the call, because watchy
    /// finds some changes late (see [`SyncMode::Normal`]).
    ///
    /// [`Query::since`]: crate::Query::since
    /// [`SyncMode::Normal`]: crate::SyncMode::Normal
    // </llm-prose>
    pub async fn clock(&self) -> Result<Clock, Error> {
        self.sync(SyncMode::Normal, None).await.map(|synced| synced.clock)
    }

    // <llm-prose>
    /// Waits until something in the root changes after `wait.after` and then nothing else
    /// changes for `wait.settle`.
    ///
    /// Also returns once `wait.timeout` expires. Dropping the future cancels the wait.
    ///
    /// Some notes on which changes end a wait:
    ///
    /// - A wait has no filter, so changes left out by your query's filter end it too.
    ///   Always wait with the clock from your latest result, even if that result was
    ///   empty. With an older clock, that change ends every wait immediately.
    /// - Changes to paths hidden by [`WatchOptions::ignore`] don't end a wait. The root
    ///   is the exception: a wait ends if its metadata changes, or if any name directly
    ///   in it is created or deleted, even a hidden one (see
    ///   [`QueryResult::has_unnamed_root_changes`]).
    /// - A change to [`QueryResult::unreadable`] ends a wait, even for a directory hidden
    ///   with [`Visibility::Hidden`], because files you care about may be missing below
    ///   it.
    /// - If events are lost, the wait ends once watchy has read the whole tree again,
    ///   even if nothing changed. A query with your clock may then return
    ///   [`Changes::Fresh`].
    /// - If events are lost again while watchy is reading the tree, or soon after, the
    ///   wait can end before watchy reads the tree once more, so the snapshot from
    ///   [`LocalRoot::view`] can be missing changes. Run a query instead, because with
    ///   the default sync mode a query reads the tree before it returns.
    /// - A change to an _uncovered_ path, where events don't report every change (for
    ///   example on a network file system), may end the wait only after watchy checks the
    ///   path in the background or a query finds the change.
    ///
    /// [`WatchOptions::ignore`]: crate::WatchOptions::ignore
    /// [`QueryResult::has_unnamed_root_changes`]:
    /// crate::QueryResult::has_unnamed_root_changes
    /// [`QueryResult::unreadable`]: crate::QueryResult::unreadable
    /// [`Visibility::Hidden`]: crate::Visibility::Hidden
    /// [`Changes::Fresh`]: crate::Changes::Fresh
    /// [`LocalRoot::view`]: crate::LocalRoot::view
    /// [`Error::TimedOut`]: crate::Error::TimedOut
    // </llm-prose>
    pub async fn wait(&self, wait: Wait) -> Result<WaitOutcome, Error> {
        on_backend!(RootBackend, self, root => root.wait(wait).await)
    }

    // <llm-prose>
    /// Makes the next sync look at `paths`, which are relative to the root.
    ///
    /// Call this when a file on disk doesn't match what a query reported, for example
    /// after [`PathState::read_file`] returns `None`, because watchy may have missed the
    /// change (see [What a query can miss](crate#what-a-query-can-miss)).
    ///
    /// If watchy finds no change to a path, the next delta usually omits it, though an
    /// unchanged file whose timestamps are too recent to trust can still be listed again.
    /// If the delta omits a file you still need to read, retry with the state you already
    /// have (`read_file` has the steps).
    ///
    /// A later query sees what the sync finds unless it uses [`Query::max_age`] or
    /// [`SyncMode::None`], which can return without running a new sync. A sync also
    /// starts on its own soon, so callers in `wait` hear about any changed path. Passing
    /// very many paths causes the next sync to read the whole tree.
    ///
    /// [`PathState::read_file`]: crate::PathState::read_file
    /// [`Query::max_age`]: crate::Query::max_age
    /// [`SyncMode::None`]: crate::SyncMode::None
    // </llm-prose>
    pub async fn look_again(&self, paths: Vec<RelPath>) -> Result<(), Error> {
        on_backend!(RootBackend, self, root => root.look_again(paths).await)
    }

    // <llm-prose>
    /// Returns the underlying [`LocalRoot`].
    // </llm-prose>
    pub fn local(&self) -> Option<&LocalRoot> {
        match &self.0 {
            RootBackend::Local(local) => Some(local),
        }
    }
}

impl From<LocalRoot> for WatchedRoot {
    fn from(local: LocalRoot) -> Self {
        Self(RootBackend::Local(local))
    }
}

impl fmt::Debug for WatchedRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatchedRoot").field("root", &self.path()).finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum RootBackend {
    Local(LocalRoot),
}
