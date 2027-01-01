// SPDX-License-Identifier: MPL-2.0

use crate::{clock::Clock, reasons::CrawlReason};
use std::time::Duration;
use watchgoose_core::{errno::Errno, path::RelPath};

// <llm-prose>
/// Controls how (or whether) a query or [`WatchedRoot::sync`](crate::WatchedRoot::sync)
/// brings the view up to date.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncMode {
    // <llm-prose>
    /// Looks at paths that operating system events point to, plus _uncovered_ paths where
    /// events don't report every change (see [`Uncovered`]). Gander crawls (reads the
    /// whole tree) if events may have been lost or if nothing has read the tree yet.
    ///
    /// This is fast when few paths are uncovered. On a file system without events, such
    /// as NFS, every path is uncovered and this mode is as slow as `Crawl`.
    /// [`QueryResult::uncovered`] reports how many paths are uncovered.
    ///
    /// Results include every change that finished before the query started, unless
    /// [`Query::max_age`] allows reusing an earlier sync. The main exceptions are:
    ///
    /// - Paths uncovered due to an operating system defect (`Unsettled`, `Unregistered`,
    ///   and `UnreportedDeletes`), until a background check looks at them. Checks are
    ///   normally at least [`CHECK_INTERVAL`] apart and run only while the root is in
    ///   use: a caller has queried or synced it since the last check, or is waiting in
    ///   [`WatchedRoot::wait`] or a subscription's `next` or `next_timeout`
    ///   ([`SyncMode::None`] queries don't count). After a quiet period, the first query
    ///   can therefore return an old state for these paths.
    /// - On macOS, changes anywhere in the root while the system is behind on events. It
    ///   can fall minutes behind, for example when a program replaces one file thousands
    ///   of times per second. Nothing in the result flags this, though a later query
    ///   reports the change.
    /// - On macOS and Windows, writes to a file held open by a program, until the file is
    ///   closed (or flushed, on Windows).
    ///
    /// [`SyncMode::Crawl`] normally finds these changes. [What a query can
    /// miss](crate#what-a-query-can-miss) also describes writes through `mmap`.
    ///
    /// [`CHECK_INTERVAL`]: crate::CHECK_INTERVAL
    /// [`Query::max_age`]: crate::Query::max_age
    /// [`QueryResult::uncovered`]: crate::QueryResult::uncovered
    /// [`Uncovered`]: crate::Uncovered
    /// [`WatchedRoot::wait`]: crate::WatchedRoot::wait
    // </llm-prose>
    #[default]
    Normal,
    // <llm-prose>
    /// Looks only at paths that events point to, so results can miss changes to any
    /// uncovered path until the next check.
    ///
    /// Otherwise identical to `Normal`. Subscriptions use this mode after each wait.
    // </llm-prose>
    Events,
    // <llm-prose>
    /// Crawls the whole tree without relying on events.
    ///
    /// Cost grows with the tree size, but this finds changes that events miss as long as
    /// they change the metadata visible on this machine. (A network file system can show
    /// old metadata for a while.)
    // </llm-prose>
    Crawl,
    // <llm-prose>
    /// Skips syncing, so the result can be out of date.
    ///
    /// If no sync has succeeded yet for this root, this syncs first and can fail like any
    /// other sync. The view can also be from a sync that failed halfway and omit existing
    /// files.
    // </llm-prose>
    None,
}

// <llm-prose>
/// Result of [`WatchedRoot::sync`].
///
/// Concurrent callers can share a single sync, so a caller asking for
/// [`SyncMode::Normal`] can see a crawl because another caller asked for
/// [`SyncMode::Crawl`].
///
/// [`WatchedRoot::sync`]: crate::WatchedRoot::sync
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Synced {
    // <llm-prose>
    /// Clock of this sync. Pass it as [`Query::since`](crate::Query::since) to get
    /// changes found after this sync.
    // </llm-prose>
    pub clock: Clock,
    pub crawl: Option<CrawlReason>,
}

// <llm-prose>
/// Parameters for [`WatchedRoot::wait`](crate::WatchedRoot::wait).
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    // <llm-prose>
    /// Clock to wait for changes after. If it's from another watch (for example, one that
    /// has since ended), the wait assumes something has changed.
    // </llm-prose>
    pub after: Clock,
    // <llm-prose>
    /// Duration with no further changes required after a change before the wait returns,
    /// so a burst of changes is reported once. Once this time passes, the change has
    /// _settled_.
    ///
    /// Lost events since `after` are an exception: the wait normally continues until
    /// gander crawls again, and if it returns earlier, it doesn't wait for `settle` (see
    /// [`WatchedRoot::wait`](crate::WatchedRoot::wait)).
    // </llm-prose>
    pub settle: Duration,
    // <llm-prose>
    /// Maximum time to wait from the start of the call, or `None` for no limit. The wait
    /// returns `WaitOutcome::Changed` only if a change settles before the timeout
    /// expires.
    ///
    /// With the daemon, this timer starts when the daemon receives the request, so
    /// delivery delay can let a slightly later change still end the wait. See
    /// [`WatchedRoot::wait`](crate::WatchedRoot::wait) for what happens if the daemon
    /// stops responding.
    // </llm-prose>
    pub timeout: Option<Duration>,
}

// <llm-prose>
/// Reason [`WatchedRoot::wait`](crate::WatchedRoot::wait) returned.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    // <llm-prose>
    /// A change occurred and settled (see [`Wait::settle`]), or events were lost (see
    /// [`WatchedRoot::wait`](crate::WatchedRoot::wait)).
    // </llm-prose>
    Changed,
    // <llm-prose>
    /// The timeout expired before any change settled.
    // </llm-prose>
    TimedOut,
}

// <llm-prose>
/// A path whose metadata gander couldn't read, or a directory it couldn't list.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnreadablePath {
    pub path: RelPath,
    pub error: Errno,
}
