// SPDX-License-Identifier: MPL-2.0

use crate::connect_error::ConnectError;
use std::{
    error::Error as StdError,
    io, iter,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use watchgoose_core::{errno::Errno, path::RelPath};
use watchgoose_sys::os_errno;

// <llm-prose>
/// Why a gander operation failed.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum Error {
    // <llm-prose>
    /// Starting a watch failed, for example because:
    ///
    /// - no directory exists at `path`,
    /// - `.watchmanconfig` is invalid, or
    /// - the directory's file system doesn't report every change (see
    ///   [`WatchOptions::full_crawls`](crate::WatchOptions::full_crawls)).
    // </llm-prose>
    #[error("can't watch `{}`: {reason}", path.display())]
    CantWatch {
        path: PathBuf,
        reason: String,
        // <llm-prose>
        /// The operating system's error, if one caused the failure.
        // </llm-prose>
        error: Option<Errno>,
    },
    // <llm-prose>
    /// This [`Gander`](crate::Gander) already watches `root` with a different
    /// [`WatchOptions`](crate::WatchOptions).
    /// [`LocalGander::watch_with`](crate::LocalGander::watch_with) explains when two
    /// `WatchOptions` values count as the same.
    // </llm-prose>
    #[error(
        "`{}` is already watched with other `WatchOptions`; ask for the same options, or use \
         another `Gander`",
        root.display()
    )]
    WatchedWithOtherRules { root: PathBuf },
    // <llm-prose>
    /// This handle's watch has ended (`reason` explains why). Every later call on it
    /// fails the same way, so call [`Gander::watch`](crate::Gander::watch) to get a new
    /// handle.
    // </llm-prose>
    #[error("the watch of `{}` has ended, because {reason}; watch it again", root.display())]
    WatchEnded { root: PathBuf, reason: EndReason },
    // <llm-prose>
    /// This [`Gander`](crate::Gander)'s Tokio runtime has shut down or lacks an I/O
    /// driver, or a bug in gander stopped it. Create another `Gander`.
    // </llm-prose>
    #[error(
        "this `Gander` has stopped, because its Tokio runtime has shut down or has no I/O driver"
    )]
    GanderStopped,
    // <llm-prose>
    /// Connecting to the daemon failed. Only `Gander::connect_watchgoose` and related
    /// methods return this.
    // </llm-prose>
    #[error("can't use watchgoose's daemon: {0}")]
    CantConnect(ConnectError),
    // <llm-prose>
    /// The daemon exited or was replaced by another one, so gander can't tell what
    /// changed since the last answer.
    ///
    /// Other directory handles from the same [`Gander`](crate::Gander) fail too, and
    /// gander never reconnects automatically, so connect and watch the root again.
    /// Handles from [`watch_file`](crate::Gander::watch_file) and
    /// [`watch_entries`](crate::Gander::watch_entries) don't use the daemon and keep
    /// working.
    // </llm-prose>
    #[error(
        "the daemon on {} is gone: {reason}; connect again, and watch again",
        socket.display()
    )]
    DaemonGone { socket: PathBuf, reason: String },
    // <llm-prose>
    /// A request to the daemon failed, which says nothing about the root's state.
    ///
    /// This can be because the daemon couldn't handle the request, gander couldn't parse
    /// its answer, or this program couldn't send it (for example, too many open files to
    /// connect, or a request longer than the limit). `reason` says which.
    // </llm-prose>
    #[error("the daemon can't respond: {reason}")]
    DaemonFailed { reason: String },
    // <llm-prose>
    /// The daemon sees something different at `path` than your program does.
    ///
    /// This can happen if:
    ///
    /// - one of the two has its own mount there, such as `/tmp` in a sandbox,
    /// - the path resolves differently in each process, such as `/proc/self`, or
    /// - the directory at `path` was just replaced.
    ///
    /// Only [`Gander::watch`](crate::Gander::watch) returns this error.
    // </llm-prose>
    #[error(
        "the daemon sees something else at `{}` than this program, so its results would be about \
         other files; use `Gander::new` for this path",
        path.display()
    )]
    DaemonSeesSomethingElse { path: PathBuf },
    // <llm-prose>
    /// Gander couldn't open or list `root`, for example because it was deleted. The root
    /// stays watched, and queries work again once gander can open and list a directory
    /// there.
    // </llm-prose>
    #[error("the root `{}` can't be reached: {error}", root.display())]
    RootUnavailable { root: PathBuf, error: Errno },
    // <llm-prose>
    /// The filter is nested too deeply (see [`Filter`]), or one of its globs can't be
    /// parsed.
    ///
    /// [`Filter`]: crate::Filter
    // </llm-prose>
    #[error("invalid filter: {reason}")]
    InvalidFilter { reason: String },
    // <llm-prose>
    /// A query used [`Filter::Below`](crate::Filter::Below) on a directory whose contents
    /// the watch leaves out, or a path inside it. `path` is that directory, relative to
    /// `root`.
    // </llm-prose>
    #[error(
        "the watch of `{}` leaves out paths at or below `{path}`; to see them, use \
         `Gander::watch` for that path, or `Gander::watch_file` if it's a file",
        root.display()
    )]
    Ignored { root: PathBuf, path: RelPath },
    // <llm-prose>
    /// A query or sync exceeded its timeout. When using the daemon, a
    /// [`WatchedRoot::wait`](crate::WatchedRoot::wait) with a timeout also returns this
    /// if the daemon doesn't answer.
    // </llm-prose>
    #[error("the response about `{}` took longer than {timeout:?}", root.display())]
    TimedOut { root: PathBuf, timeout: Duration },
}

impl Error {
    pub(crate) fn cant_watch(path: &Path, error: &(dyn StdError + 'static)) -> Self {
        Self::CantWatch {
            path: path.to_owned(),
            reason: describe(error),
            error: errno_of(error),
        }
    }
}

pub(crate) fn describe(error: &(dyn StdError + 'static)) -> String {
    let messages: Vec<String> = with_causes(error).map(ToString::to_string).collect();
    messages.join(": ")
}

fn errno_of(error: &(dyn StdError + 'static)) -> Option<Errno> {
    with_causes(error).find_map(|error| {
        let os_error = || {
            let number = error.downcast_ref::<io::Error>()?.raw_os_error()?;
            Some(os_errno(number))
        };
        error.downcast_ref::<Errno>().copied().or_else(os_error)
    })
}

fn with_causes<'a>(
    error: &'a (dyn StdError + 'static),
) -> impl Iterator<Item = &'a (dyn StdError + 'static)> {
    iter::successors(Some(error), |&error| error.source())
}

// <llm-prose>
/// The `reason` in [`Error::WatchEnded`]. To continue, watch the directory again.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum EndReason {
    // <llm-prose>
    /// Your program called [`LocalRoot::unwatch`](crate::LocalRoot::unwatch).
    // </llm-prose>
    #[error("this program ended it")]
    Unwatched,
    // <llm-prose>
    /// Something panicked while watching the root: either gander has a bug, or your
    /// [`Ignore::Function`](crate::Ignore::Function) panicked.
    ///
    /// For a [`WatchedFile`](crate::WatchedFile), it's always a gander bug and ends all
    /// file watches on the same [`LocalGander`](crate::LocalGander), so watch each file
    /// again.
    // </llm-prose>
    #[error(
        "it crashed, which is a bug in watchgoose or in the function that ignores paths"
    )]
    Crashed,
    // <llm-prose>
    /// The directory is gone or can no longer be read.
    ///
    /// Only the daemon ends a watch for this reason. In this process, the watch stays
    /// active and calls fail with [`Error::RootUnavailable`] instead.
    // </llm-prose>
    #[error("the directory can't be reached: {error}")]
    RootUnavailable { error: Errno },
    // <llm-prose>
    /// The file system of a directory doesn't report every change, and
    /// [`WatchOptions::full_crawls`](crate::WatchOptions::full_crawls) doesn't allow it.
    ///
    /// Gander finds this out while it reads the directory, so the first query after
    /// [`Gander::watch`](crate::Gander::watch) can fail for this reason. It can also
    /// happen later, if something is mounted at or below the root. The daemon reports it
    /// as [`RefusedByDaemon`](Self::RefusedByDaemon).
    ///
    /// The next watch with the same options ends too, so don't watch again in a loop.
    // </llm-prose>
    #[error("{}", needs_full_crawls(path, file_system.as_deref()))]
    NeedsFullCrawls {
        // <llm-prose>
        /// The directory, relative to the root. It's the root's own path if the root
        /// itself is on such a file system.
        // </llm-prose>
        path: RelPath,
        // <llm-prose>
        /// The file system type, such as `nfs4`, if it's known. This is only for people
        /// to read. On macOS, it can also say that the directory is on a different volume
        /// from gander's temporary files.
        // </llm-prose>
        file_system: Option<String>,
    },
    // <llm-prose>
    /// The daemon's settings don't allow the watch. For example, a directory in it needs
    /// full crawls, and the `full-crawls` setting refuses it.
    ///
    /// The next watch will end the same way until the user changes something, so show
    /// them the reason and don't watch again in a loop.
    // </llm-prose>
    #[error("the daemon refuses it: {reason}")]
    RefusedByDaemon { reason: String },
    // <llm-prose>
    /// The daemon ended the watch, for example because somebody ran `watchgoose unwatch`.
    // </llm-prose>
    #[error("the daemon ended it: {reason}")]
    ByDaemon { reason: String },
}

fn needs_full_crawls(path: &RelPath, file_system: Option<&str>) -> String {
    let file_system = file_system.map(|name| format!(" ({name})")).unwrap_or_default();
    if path.is_root() {
        format!(
            "its file system{file_system} doesn't report every change, so every query would \
             have to read the whole tree (to allow this, set `WatchOptions::full_crawls` to \
             `FullCrawls::Allow`)"
        )
    } else {
        format!(
            "the file system of `{path}`{file_system} doesn't report every change, so every \
             query would have to read all of that directory (leave it out with \
             `WatchOptions::ignore`, or set `WatchOptions::full_crawls` to \
             `FullCrawls::AllowNested`)"
        )
    }
}
