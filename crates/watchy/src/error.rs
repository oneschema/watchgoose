// SPDX-License-Identifier: MPL-2.0

use crate::connect_error::ConnectError;
use std::{
    error::Error as StdError,
    io, iter,
    path::{Path, PathBuf},
    time::Duration,
};
use thiserror::Error;
use watchy_core::{errno::Errno, path::RelPath};
use watchy_sys::os_errno;

// <llm-prose>
/// Why a watchy operation failed.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum Error {
    // <llm-prose>
    /// Starting a watch failed, for example because no directory exists at `path` or
    /// `.watchmanconfig` is invalid.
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
    /// This [`Watchy`](crate::Watchy) already watches `root` with a different
    /// [`WatchOptions::ignore`](crate::WatchOptions::ignore) setting.
    /// [`LocalWatchy::watch_with`](crate::LocalWatchy::watch_with) explains when two
    /// settings count as the same.
    // </llm-prose>
    #[error(
        "`{}` is already watched with other rules about ignored paths; ask for the same \
         rules, or use another `Watchy`",
        root.display()
    )]
    WatchedWithOtherRules { root: PathBuf },
    // <llm-prose>
    /// This handle's watch has ended (`reason` explains why). Every later call on it
    /// fails the same way, so call [`Watchy::watch`](crate::Watchy::watch) to get a new
    /// handle.
    // </llm-prose>
    #[error("the watch of `{}` has ended, because {reason}; watch it again", root.display())]
    WatchEnded { root: PathBuf, reason: EndReason },
    // <llm-prose>
    /// This [`Watchy`](crate::Watchy)'s Tokio runtime has shut down or lacks an I/O
    /// driver, or a bug in watchy stopped it. Create another `Watchy`.
    // </llm-prose>
    #[error(
        "this `Watchy` has stopped, because its Tokio runtime has shut down or has no I/O driver"
    )]
    WatchyStopped,
    // <llm-prose>
    /// Connecting to the daemon failed. Only `Watchy::connect` and related methods return
    /// this.
    // </llm-prose>
    #[error("can't use watchy's daemon: {0}")]
    CantConnect(ConnectError),
    // <llm-prose>
    /// The daemon exited or was replaced by another one, so watchy can't tell what
    /// changed since the last answer.
    ///
    /// Other directory handles from the same [`Watchy`](crate::Watchy) fail too, and
    /// watchy never reconnects automatically, so connect and watch the root again.
    /// Handles from [`watch_file`](crate::Watchy::watch_file) and
    /// [`watch_entries`](crate::Watchy::watch_entries) don't use the daemon and keep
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
    /// This can be because the daemon couldn't handle the request, watchy couldn't parse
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
    /// Only [`Watchy::watch`](crate::Watchy::watch) returns this error.
    // </llm-prose>
    #[error(
        "the daemon sees something else at `{}` than this program, so its results would be about \
         other files; use `Watchy::new` for this path",
        path.display()
    )]
    DaemonSeesSomethingElse { path: PathBuf },
    // <llm-prose>
    /// Watchy couldn't open or list `root`, for example because it was deleted. The root
    /// stays watched, and queries work again once watchy can open and list a directory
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
         `Watchy::watch` for that path, or `Watchy::watch_file` if it's a file",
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
    /// Something panicked while watching the root: either watchy has a bug, or your
    /// [`Ignore::Function`](crate::Ignore::Function) panicked.
    ///
    /// For a [`WatchedFile`](crate::WatchedFile), it's always a watchy bug and ends all
    /// file watches on the same [`LocalWatchy`](crate::LocalWatchy), so watch each file
    /// again.
    // </llm-prose>
    #[error("it crashed, which is a bug in watchy or in the function that ignores paths")]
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
    /// The daemon ended the watch, for example because somebody ran `watchy unwatch`.
    // </llm-prose>
    #[error("the daemon ended it: {reason}")]
    ByDaemon { reason: String },
}
