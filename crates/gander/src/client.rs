// SPDX-License-Identifier: MPL-2.0

#[cfg(feature = "daemon")]
use crate::daemon::{DaemonGander, DaemonRoot};
use crate::{
    clock::Clock,
    error::Error,
    file::WatchedFile,
    ignore::IgnoreRules,
    local::{LocalGander, LocalRoot},
    query::{Query, QueryResult},
    subscription::Subscription,
    sync::{SyncMode, Synced, Wait, WaitOutcome},
};
use std::{
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::runtime::Handle;
use watchgoose_core::{path::RelPath, store::Doubts};

macro_rules! on_backend {
    ($enum:ident, $self:ident, $backend:ident => $call:expr) => {
        match &$self.0 {
            $enum::Local($backend) => $call,
            #[cfg(feature = "daemon")]
            $enum::Daemon($backend) => $call,
        }
    };
}

// <llm-prose>
/// The entry point to gander for watching directories and files.
///
/// [`Gander::new`] watches everything in this process. With `Gander::connect_watchgoose`,
/// the daemon watches directory trees, while this process still watches single files and
/// directory entries. Clones of a `Gander` share the same watches.
///
/// A root stays watched until the `Gander`, its clones, and every [`WatchedRoot`] and
/// [`Subscription`] created from them are dropped. In-process watches then end in the
/// background (call [`LocalRoot::unwatch`] to wait until one has ended). The daemon
/// instead keeps a watch alive until it stays idle too long, so the next program doesn't
/// have to wait for the tree to be read.
///
/// [`Gander::new`]: crate::Gander::new
/// [`LocalRoot::unwatch`]: crate::LocalRoot::unwatch
// </llm-prose>
#[derive(Clone)]
pub struct Gander(GanderBackend);

impl Gander {
    // <llm-prose>
    /// Creates a `Gander` that watches in this process.
    ///
    /// Its watches run on the current Tokio runtime, which needs the I/O and time drivers
    /// (`enable_all` turns on both). See [Tokio](crate#tokio) for runtime details.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime.
    ///
    /// Tokio can also panic later if its blocking pool, where gander runs blocking jobs,
    /// is empty and the operating system refuses to start a thread (see `ulimit -u`). To
    /// avoid that, set a long `thread_keep_alive` on the runtime builder and run one
    /// blocking job early.
    // </llm-prose>
    pub fn new() -> Self {
        LocalGander::new().into()
    }

    // <llm-prose>
    /// Connects to watchgoose's daemon.
    ///
    /// This never starts the daemon. If it isn't running, `connect_watchgoose` fails with
    /// [`ConnectError::NotRunning`]. Users start it with `watchgoose start`, or a service
    /// manager runs `watchgoose start --foreground`.
    ///
    /// Watches created with [`watch`] then run in the daemon, and programs watching the
    /// same directory share one watch.
    ///
    /// [`watch_file`] and [`watch_entries`] don't use the daemon. They watch in this
    /// process, as with [`new`](Self::new), and continue working if the daemon exits.
    /// None of the rest of this documentation applies to them.
    ///
    /// To find the daemon, `connect_watchgoose` runs the `watchgoose` command from
    /// `watchgoose-cli`, which must be on `PATH`. Each call runs that command, so connect
    /// once and reuse the `Gander`.
    ///
    /// Requests need a Tokio runtime with the I/O and time drivers. Dropping a request's
    /// future stops the daemon's work on it too, although a sync that has already started
    /// keeps running. Subscriptions differ: if you drop the future returned by `next`,
    /// the request continues, and your next call to `next` gets the result.
    ///
    /// # If the daemon hangs
    ///
    /// These calls won't return, so wrap them in `tokio::time::timeout` if your program
    /// can't wait:
    ///
    /// - `connect_watchgoose` and `connect_to`
    /// - `watch`
    /// - `clock`, `since`, and `look_again`
    /// - a query, sync, or wait without a timeout
    /// - `next` on a [`Subscription`] (`next_timeout` does return)
    ///
    /// # Differences from `new`
    ///
    /// - The daemon ends a watch if the directory is gone or can't be read, and calls
    ///   then fail with [`Error::WatchEnded`] and [`EndReason::RootUnavailable`]. (In
    ///   this process, calls fail with [`Error::RootUnavailable`] and the watch
    ///   continues.)
    /// - Because watches are shared, someone else can end one your program uses, for
    ///   example with `watchgoose unwatch`. The reason is then [`EndReason::ByDaemon`].
    /// - The daemon applies the user's `config.toml`, ignores directories in
    ///   `ignore-dirs`, and refuses to watch `/` or directories excluded by
    ///   `only-watch-directories-with`. Its setting `full-crawls` has the meaning of
    ///   [`WatchOptions::full_crawls`](crate::WatchOptions::full_crawls).
    ///
    /// A tool such as source control has to account for the user's `ignore-dirs`, because
    /// a tracked directory listed there is omitted from results without an error. Read
    /// [`WatchedRoot::ignore_rules`] and scan those directories yourself.
    ///
    /// Your program and the daemon can see different files at the same path, for example
    /// when one has its own mount there. `watch` then fails with
    /// [`Error::DaemonSeesSomethingElse`]. A mount added later that only one of them sees
    /// isn't noticed.
    ///
    /// In a user namespace where your user has a different ID than in the daemon (such as
    /// under `unshare -r`), results have the owner the daemon sees.
    /// [`PathState::matches_file`] then always returns `false`, and `read_file` and
    /// `read_link` return `None`.
    ///
    /// # Errors
    ///
    /// Fails with [`Error::CantConnect`], with a [`ConnectError`] describing why.
    ///
    /// # Panics
    ///
    /// Panics if called outside a Tokio runtime. Tokio can also panic later, as
    /// [`new`](Self::new) describes.
    ///
    /// [`watch`]: Self::watch
    /// [`watch_entries`]: Self::watch_entries
    /// [`watch_file`]: Self::watch_file
    /// [`Error::WatchEnded`]: crate::Error::WatchEnded
    /// [`EndReason::RootUnavailable`]: crate::EndReason::RootUnavailable
    /// [`Error::RootUnavailable`]: crate::Error::RootUnavailable
    /// [`EndReason::ByDaemon`]: crate::EndReason::ByDaemon
    /// [`WatchedRoot::ignore_rules`]: crate::WatchedRoot::ignore_rules
    /// [`Error::DaemonSeesSomethingElse`]: crate::Error::DaemonSeesSomethingElse
    /// [`PathState::matches_file`]: crate::PathState::matches_file
    /// [`Error::CantConnect`]: crate::Error::CantConnect
    /// [`ConnectError`]: crate::ConnectError
    /// [`ConnectError::NotRunning`]: crate::ConnectError::NotRunning
    // </llm-prose>
    #[cfg(feature = "daemon")]
    pub async fn connect_watchgoose() -> Result<Self, Error> {
        Ok(Self(GanderBackend::Daemon(DaemonGander::connect().await?)))
    }

    // <llm-prose>
    /// Like `connect_watchgoose`, but connects directly to the daemon listening on
    /// `socket`, without running `watchgoose`.
    // </llm-prose>
    #[cfg(feature = "daemon")]
    pub async fn connect_to<P: AsRef<Path>>(socket: P) -> Result<Self, Error> {
        let gander = DaemonGander::connect_to(socket.as_ref().to_owned()).await?;
        Ok(Self(GanderBackend::Daemon(gander)))
    }

    // <llm-prose>
    /// Starts watching a directory and returns a handle to it.
    ///
    /// If the directory is already watched, this returns another handle to the same
    /// watch. It fails with [`Error::WatchedWithOtherRules`] if that watch uses options
    /// other than the default ones (see [`LocalGander::watch_with`]).
    ///
    /// This returns without waiting for the tree to be read. Gander reads it in the
    /// background, and queries made in the meantime wait for that read. Dropping the
    /// future can still leave the directory watched.
    ///
    /// Fails if `path` isn't a directory, if the operating system can't watch it, or if
    /// the project's `.watchmanconfig` is invalid.
    ///
    /// It also fails if the directory's file system doesn't report every change, such as
    /// NFS or FUSE, because every query would have to read the whole tree. If only a
    /// directory below it has such a file system, the first query fails instead, with
    /// [`EndReason::NeedsFullCrawls`]. [`WatchOptions::full_crawls`] can allow both.
    ///
    /// By default, the watch leaves out whatever `.watchmanconfig` ignores and most
    /// contents of the root's own source control directories, such as `.git` (see
    /// [`Ignore::Project`]). To look inside `.git`, watch it as its own root:
    ///
    /// ```no_run
    /// # async fn example(gander: gander::Gander) -> Result<(), gander::Error> {
    /// // Lists `.git/objects`, but nothing in it.
    /// let project = gander.watch("project").await?;
    /// // Lists everything in `objects`.
    /// let git = gander.watch("project/.git").await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// To watch a directory without its subdirectories, such as a home directory with
    /// settings files, use [`watch_entries`].
    ///
    /// To watch a directory that may not exist yet, wait for it with [`watch_file`]
    /// first:
    ///
    /// ```no_run
    /// use std::{path::Path, time::Duration};
    /// use gander::{ErrnoKind, Error, FileKind, Gander, Query, WatchedRoot};
    ///
    /// async fn watch_once_there(gander: &Gander, path: &Path) -> Result<WatchedRoot, Error> {
    ///     let directory = gander.watch_file(path).await?;
    ///     let mut changes = directory.subscribe(Duration::ZERO);
    ///     loop {
    ///         let seen = changes.next().await?;
    ///         if seen.state.stat().is_none_or(|stat| stat.kind != FileKind::Dir) {
    ///             continue;
    ///         }
    ///         match gander.watch(path).await {
    ///             // The directory has just been removed again.
    ///             Err(Error::CantWatch { error: Some(error), .. })
    ///                 if error.kind() == ErrnoKind::Gone => {}
    ///             watched => return watched,
    ///         }
    ///     }
    /// }
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Error> {
    ///     let gander = Gander::new();
    ///     let snippets = watch_once_there(&gander, Path::new("snippets")).await?;
    ///     println!("{:?}", snippets.query(Query::default()).await?.changes);
    ///     Ok(())
    /// }
    /// ```
    ///
    /// [`Error::WatchedWithOtherRules`]: crate::Error::WatchedWithOtherRules
    /// [`EndReason::NeedsFullCrawls`]: crate::EndReason::NeedsFullCrawls
    /// [`WatchOptions::full_crawls`]: crate::WatchOptions::full_crawls
    /// [`Ignore::Project`]: crate::Ignore::Project
    /// [`LocalGander::watch_with`]: crate::LocalGander::watch_with
    /// [`watch_entries`]: Self::watch_entries
    /// [`watch_file`]: Self::watch_file
    // </llm-prose>
    pub async fn watch<P: AsRef<Path>>(&self, path: P) -> Result<WatchedRoot, Error> {
        match &self.0 {
            GanderBackend::Local(gander) => {
                gander.watch(path).await.map(WatchedRoot::from)
            }
            #[cfg(feature = "daemon")]
            GanderBackend::Daemon(gander) => {
                let root = gander.watch(path.as_ref()).await?;
                Ok(WatchedRoot(RootBackend::Daemon(root)))
            }
        }
    }

    // <llm-prose>
    /// Watches a directory without descending into its subdirectories, for example a home
    /// directory with settings files.
    ///
    /// Because this returns a [`WatchedRoot`], queries, subscriptions, and filters work
    /// as usual. Results include the directory itself and the names directly in it,
    /// including `.git` and similar directories. No ignore rules apply, `.watchmanconfig`
    /// isn't read, and [`WatchedRoot::ignore_rules`] returns `None`.
    ///
    /// Subdirectories are listed, but never opened:
    ///
    /// - A subdirectory is reported when it is created, deleted, or renamed, or when its
    ///   owner or permissions change. On Windows, a change to its ACL may not be
    ///   reported.
    /// - It normally isn't reported when something inside it changes, even though that
    ///   can update its size, link count, mtime, and ctime. As a result, a fresh result
    ///   can show newer values for those fields than the last delta did.
    /// - On illumos and macOS, a change inside a subdirectory can still be reported if
    ///   the watched directory changed at the same time.
    /// - If something is mounted on a subdirectory, or it is a btrfs subvolume, changes
    ///   to its size, link count, mtime, or ctime can be reported on every operating
    ///   system.
    ///
    /// Each call starts a separate watch that is never shared with `watch` or another
    /// call. The watch ends when its handles and subscriptions are dropped, and
    /// `Gander::roots` doesn't list it. If the directory is deleted, calls fail with
    /// [`Error::RootUnavailable`] and work again once it is back.
    ///
    /// ```no_run
    /// # async fn example(gander: gander::Gander) -> Result<(), gander::Error> {
    /// let home = gander.watch_entries("/home/me").await?;
    /// let result = home.query(gander::Query::default()).await?;
    /// println!("{:?}", result.changes);
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// [`WatchedRoot::ignore_rules`]: crate::WatchedRoot::ignore_rules
    /// [`Error::RootUnavailable`]: crate::Error::RootUnavailable
    // </llm-prose>
    pub async fn watch_entries<P: AsRef<Path>>(
        &self,
        path: P,
    ) -> Result<WatchedRoot, Error> {
        self.0.in_this_process().watch_entries(path).await.map(WatchedRoot::from)
    }

    // <llm-prose>
    /// Watches a single path, such as a settings file.
    ///
    /// Neither the path nor the directories above it have to exist yet. Each call starts
    /// its own watch, even if the path is already watched. Relative paths are made
    /// absolute using the current directory at the time of the call.
    ///
    /// Ignore rules don't apply, so this also works for a file inside an ignored
    /// directory.
    ///
    /// The example below reloads a settings file. When reading or parsing fails, it keeps
    /// the old settings and retries later, because the problem can go away without the
    /// file changing. If the file changes while it is being read, another result normally
    /// follows, though not if a symlink in the middle of the path is switched to another
    /// target and back before the next check of the file. See `examples/reload.rs` in the
    /// crate's source for a complete program.
    ///
    /// ```no_run
    /// use std::{error::Error, path::Path, time::Duration};
    /// use tokio::time::timeout;
    /// use gander::Gander;
    ///
    /// # #[derive(Default)]
    /// # struct Settings;
    /// # fn apply(_: &Settings) {}
    /// /// Returns `None` if there is no file.
    /// fn load(path: &Path) -> Result<Option<Settings>, Box<dyn Error>> {
    ///     // ...
    /// #   let _ = path;
    /// #   Ok(None)
    /// }
    ///
    /// # async fn example(gander: Gander) -> Result<(), Box<dyn Error>> {
    /// let file = gander.watch_file("/home/me/.config/app/settings.json").await?;
    /// let mut changes = file.subscribe(Duration::from_millis(50));
    /// let mut settings = Settings::default();
    /// let mut must_retry = false;
    /// loop {
    ///     // The first result comes immediately, even if there is no file yet.
    ///     let limit = if must_retry { Duration::from_secs(5) } else { Duration::MAX };
    ///     if let Ok(change) = timeout(limit, changes.next()).await {
    ///         change?;
    ///     }
    ///     let loaded = load(file.path());
    ///     must_retry = loaded.is_err();
    ///     match loaded {
    ///         Ok(Some(new)) => settings = new,
    ///         Ok(None) => {}
    ///         Err(error) => eprintln!("can't load the settings, trying again: {error}"),
    ///     }
    ///     apply(&settings);
    /// }
    /// # }
    /// ```
    // </llm-prose>
    pub async fn watch_file<P: AsRef<Path>>(
        &self,
        path: P,
    ) -> Result<WatchedFile, Error> {
        self.0.in_this_process().watch_file(path).await
    }

    // <llm-prose>
    /// Returns the roots that this `Gander` and its clones watch with [`watch`], with
    /// symlinks resolved.
    ///
    /// Directories from [`watch_entries`] and paths from [`watch_file`] are omitted. With
    /// the daemon, roots watched only by other programs are omitted too.
    ///
    /// [`watch`]: Self::watch
    /// [`watch_entries`]: Self::watch_entries
    /// [`watch_file`]: Self::watch_file
    // </llm-prose>
    pub async fn roots(&self) -> Result<Vec<PathBuf>, Error> {
        on_backend!(GanderBackend, self, gander => gander.roots().await)
    }

    // <llm-prose>
    /// Returns the underlying [`LocalGander`], or `None` when connected to the daemon.
    // </llm-prose>
    pub fn local(&self) -> Option<&LocalGander> {
        match &self.0 {
            GanderBackend::Local(local) => Some(local),
            #[cfg(feature = "daemon")]
            GanderBackend::Daemon(_) => None,
        }
    }
}

impl From<LocalGander> for Gander {
    fn from(local: LocalGander) -> Self {
        Self(GanderBackend::Local(local))
    }
}

impl Default for Gander {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Gander {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gander").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum GanderBackend {
    Local(LocalGander),
    #[cfg(feature = "daemon")]
    Daemon(DaemonGander),
}

impl GanderBackend {
    fn in_this_process(&self) -> &LocalGander {
        match self {
            Self::Local(gander) => gander,
            #[cfg(feature = "daemon")]
            Self::Daemon(gander) => gander.local(),
        }
    }
}

// <llm-prose>
/// A handle to a watched root.
///
/// Calling [`Gander::watch`] on an unwatched directory starts a _watch_. That watch ends
/// in any of these ways:
///
/// - The `Gander`, its clones, and every handle and subscription created from them are
///   dropped. Dropping only this handle doesn't end the watch. With the daemon, the watch
///   still runs until it has been idle too long.
/// - Gander or your [`Ignore::Function`] panics while watching the root (see
///   [`EndReason::Crashed`]).
/// - In this process, someone calls [`LocalRoot::unwatch`], or the `Gander`'s Tokio
///   runtime shuts down.
/// - In the daemon, the root is gone or can't be read, someone runs a command such as
///   `watchgoose unwatch`, or the daemon exits.
///
/// Each handle is tied to the watch it was created for. Once that watch ends, queries
/// through the handle (as well as [`sync`], [`clock`], `wait`, and `look_again`) fail
/// even if the same path is watched again, while `path`, `ignore_rules`, and `local`
/// still work. Call `Gander::watch` to get a handle to the new watch.
///
/// If the root is on a network file system whose server is gone, calls wait for it,
/// including with the daemon. If your program can't wait:
///
/// - Set [`Query::timeout`] or pass a timeout to [`sync`], so the call fails with
///   [`Error::TimedOut`].
/// - Wrap [`clock`] and [`since`] in `tokio::time::timeout`, because they don't take a
///   timeout.
///
/// See [`Gander::watch_entries`] for how its watches differ.
///
/// [`EndReason::Crashed`]: crate::EndReason::Crashed
/// [`Ignore::Function`]: crate::Ignore::Function
/// [`LocalRoot::unwatch`]: crate::LocalRoot::unwatch
/// [`Gander::watch_entries`]: crate::Gander::watch_entries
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
    /// Returns the ignore rules for this watch, or `None` if [`Ignore::Function`] is used
    /// or the root came from [`Gander::watch_entries`].
    ///
    /// [`Gander::watch_entries`]: crate::Gander::watch_entries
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
        self.query_with(query, Doubts::Include).await
    }

    pub(crate) async fn query_with(
        &self,
        query: Query,
        doubts: Doubts,
    ) -> Result<QueryResult, Error> {
        on_backend!(RootBackend, self, root => root.query_with(query, doubts).await)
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
    /// Brings gander's in-memory _view_ of the tree up to date.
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
    /// A later query passing this clock as [`Query::since`] returns what gander finds
    /// after this call. That can include changes made before the call, because gander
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
    /// - If events are lost, the wait ends once gander has read the whole tree again,
    ///   even if nothing changed. A query with your clock may then return
    ///   [`Changes::Fresh`].
    /// - If events are lost again while gander is reading the tree, or soon after, the
    ///   wait can end before gander reads the tree once more, so the snapshot from
    ///   [`LocalRoot::view`] can be missing changes. Run a query instead, because with
    ///   the default sync mode a query reads the tree before it returns.
    /// - A change to an _uncovered_ path, where events don't report every change (for
    ///   example on a network file system), may end the wait only after gander checks the
    ///   path in the background or a query finds the change.
    ///
    /// With the daemon, a wait with a timeout fails with [`Error::TimedOut`] if the
    /// daemon doesn't answer, which can take up to 10 seconds longer than the timeout.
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
    /// Returns a [`Subscription`] that reruns `query` each time something changes.
    ///
    /// Nothing runs until you call `next` or `next_timeout` on the subscription. For the
    /// first result, the subscription runs `query` without waiting for a change, though
    /// it still waits for the sync `query` asks for (and on a new watch, for the first
    /// read of the tree). For each later result, the subscription:
    ///
    /// 1. Waits until something changes and then nothing else changes for `settle`.
    /// 2. Queries what changed since its previous run, syncing with [`SyncMode::Events`]
    ///    regardless of `query.sync` and `query.max_age`.
    ///
    /// Changes made after the root settles, but before that query runs, are included in
    /// that result too.
    ///
    /// Once `next` returns a result, the subscription has already moved on. If your
    /// program fails to apply it, the next result won't repeat it. To retry, query with
    /// the clock of the last result you applied. If your program must stay in step with
    /// the tree, use [`wait`](Self::wait) and [`query`](Self::query) instead (see
    /// [Subscribing, or waiting](crate#subscribing-or-waiting)).
    ///
    /// You get a later result if:
    ///
    /// - it lists changes, or is a fresh result ([`Changes::Fresh`]),
    /// - the root is hidden and its own metadata or names may have changed (see
    ///   [`QueryResult::has_unnamed_root_changes`]),
    /// - its list of unreadable paths differs from the previous run, or
    /// - its `events_lost_since` changed from `None` to `Some`, or back (it is `Some`
    ///   from when events are lost until gander reads the whole tree again, during which
    ///   results can miss changes).
    ///
    /// A file ruled out by the filter from its path alone, such as `notes.txt` with a
    /// glob for `*.c`, produces no result when it changes. If the filter rules it out
    /// only because of its kind, you get a result listing it in `removed`, because it may
    /// have matched before.
    ///
    /// # Long-running programs
    ///
    /// - Later results can report changes to uncovered paths late (see
    ///   [`SyncMode::Events`]).
    /// - If something in the root changes continuously, such as a log file, there may
    ///   never be a quiet stretch as long as `settle`, so no result arrives. Choose a
    ///   short `settle`, or call `next_timeout` and run a query yourself when it returns
    ///   `Ok(None)`.
    /// - If your program writes into the root, as a build tool does, exclude its output
    ///   with [`Query::filter`]. Otherwise, each build can start the next one.
    ///
    /// [`SyncMode::Events`]: crate::SyncMode::Events
    /// [`Changes::Fresh`]: crate::Changes::Fresh
    /// [`QueryResult::has_unnamed_root_changes`]:
    /// crate::QueryResult::has_unnamed_root_changes
    /// [`Query::filter`]: crate::Query::filter
    // </llm-prose>
    pub fn subscribe(&self, query: Query, settle: Duration) -> Subscription {
        Subscription::new(self.clone(), query, settle)
    }

    // <llm-prose>
    /// Makes the next sync look at `paths`, which are relative to the root.
    ///
    /// Call this when a file on disk doesn't match what a query reported, for example
    /// after [`PathState::read_file`] returns `None`, because gander may have missed the
    /// change (see [What a query can miss](crate#what-a-query-can-miss)).
    ///
    /// If gander finds no change to a path, the next delta usually omits it, though an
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
    /// Returns the underlying [`LocalRoot`], or `None` if this watch is in the daemon.
    // </llm-prose>
    pub fn local(&self) -> Option<&LocalRoot> {
        match &self.0 {
            RootBackend::Local(local) => Some(local),
            #[cfg(feature = "daemon")]
            RootBackend::Daemon(_) => None,
        }
    }

    pub(crate) async fn unless_ended<T, F>(&self, call: F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        match &self.0 {
            RootBackend::Local(root) => root.root.unless_ended(call).await,
            #[cfg(feature = "daemon")]
            RootBackend::Daemon(root) => root.unless_ended(call).await,
        }
    }

    // <llm-prose>
    /// Used by requests that continue after a call. Unlike local watches, daemon requests
    /// don't need `connect_watchgoose`'s runtime.
    // </llm-prose>
    pub(crate) fn runtime(&self) -> Handle {
        match &self.0 {
            RootBackend::Local(root) => root.root.runtime().clone(),
            #[cfg(feature = "daemon")]
            RootBackend::Daemon(_) => Handle::current(),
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
    #[cfg(feature = "daemon")]
    Daemon(DaemonRoot),
}
