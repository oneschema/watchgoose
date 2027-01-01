// SPDX-License-Identifier: MPL-2.0

use crate::ignore::Ignore;
use watchgoose_core::{directory_fds::DirectoryFds, full_crawls::FullCrawls};

// <llm-prose>
/// Settings shared by all roots of a [`Gander`](crate::Gander), passed to
/// [`LocalGander::with_options`](crate::LocalGander::with_options).
///
/// These apply only to in-process watches.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct Options {
    // <llm-prose>
    /// The maximum number of directories gander keeps open on macOS across all roots.
    ///
    /// By default, every [`Gander`](crate::Gander) in the process shares one limit. See
    /// [`DirectoryFds`](crate::DirectoryFds) for why gander keeps directories open.
    // </llm-prose>
    pub directory_fds: DirectoryFds,
}

// <llm-prose>
/// Settings for one root, passed to
/// [`LocalGander::watch_with`](crate::LocalGander::watch_with). Watches in the daemon
/// can't use them.
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct WatchOptions {
    // <llm-prose>
    /// Which paths the watch leaves out of
    /// [`QueryResult::changes`](crate::QueryResult::changes), such as a build directory.
    /// By default, the project decides (see [`Ignore`]).
    ///
    /// Changes to ignored paths don't end a wait, with one exception: changing the root's
    /// metadata, or creating or deleting an entry directly in the root, still ends a wait
    /// even if the root or that entry is ignored (see
    /// [`QueryResult::has_unnamed_root_changes`](crate::QueryResult::has_unnamed_root_changes)).
    ///
    /// Ignoring a directory with many short-lived files also helps queries on other
    /// paths. Gander remembers only a limited number of deleted paths, and once one is
    /// forgotten, a query with a clock from before that deletion gets a fresh result.
    /// Deletions of ignored paths don't count toward that limit.
    // </llm-prose>
    pub ignore: Ignore,
    // <llm-prose>
    /// Whether to accept directories on a file system that doesn't report every change,
    /// where every query has to read the whole directory. By default, the watch is
    /// refused (see [`FullCrawls`]).
    // </llm-prose>
    pub full_crawls: FullCrawls,
}
