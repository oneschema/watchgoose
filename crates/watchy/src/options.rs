// SPDX-License-Identifier: MPL-2.0

use crate::ignore::Ignore;
use watchy_core::directory_fds::DirectoryFds;

// <llm-prose>
/// Settings shared by all roots of a [`Watchy`](crate::Watchy), passed to
/// [`LocalWatchy::with_options`](crate::LocalWatchy::with_options).
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct Options {
    // <llm-prose>
    /// The maximum number of directories watchy keeps open on macOS across all roots.
    ///
    /// By default, every [`Watchy`](crate::Watchy) in the process shares one limit. See
    /// [`DirectoryFds`](crate::DirectoryFds) for why watchy keeps directories open.
    // </llm-prose>
    pub directory_fds: DirectoryFds,
}

// <llm-prose>
/// Settings for one root, passed to
/// [`LocalWatchy::watch_with`](crate::LocalWatchy::watch_with).
// </llm-prose>
#[derive(Clone, Debug, Default)]
pub struct WatchOptions {
    // <llm-prose>
    /// Which paths the watch leaves out of its [`View`](crate::view::View), such as a
    /// build directory. By default, it leaves out nothing (see [`Ignore`]).
    ///
    /// Changes to ignored paths don't end a wait, with one exception: changing the root's
    /// metadata, or creating or deleting an entry directly in the root, still ends a wait
    /// even if the root or that entry is ignored.
    ///
    /// Watchy remembers only a limited number of deleted paths. Deletions of ignored
    /// paths don't count toward that limit.
    // </llm-prose>
    pub ignore: Ignore,
}
