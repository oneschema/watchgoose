// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Statistics about the watches in this process, for reporting what gander is doing.
//! [`LocalRoot::stats`](crate::LocalRoot::stats) returns the statistics for a single
//! root.
// </llm-prose>

use crate::reasons::{CrawlReason, LossReason, Uncovered};
use std::{collections::BTreeMap, time::Duration};
pub use watchgoose_core::platform::{
    FileSystem, JournalLosses, JournalStep, JournalUse, WatcherStats, WindowsStats,
};

// <llm-prose>
/// Statistics for a root, returned by [`LocalRoot::stats`](crate::LocalRoot::stats).
///
/// Fields such as [`PastSync::ended_ago`] are relative to when these statistics were
/// collected.
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootStats {
    pub syncs: SyncStats,
    // <llm-prose>
    /// How many times gander detected lost events or couldn't rule out a loss. See
    /// [`View::last_loss`](crate::view::View::last_loss).
    // </llm-prose>
    pub losses: u64,
    pub last_loss: Option<PastLoss>,
    // <llm-prose>
    /// As of the last sync.
    // </llm-prose>
    pub watcher: WatcherStats,
    pub view: ViewSize,
    // <llm-prose>
    /// See [`View::uncovered`](crate::view::View::uncovered).
    // </llm-prose>
    pub uncovered: BTreeMap<Uncovered, usize>,
    pub checks: CheckStatus,
}

// <llm-prose>
/// Sync statistics for a root since the watch began.
///
/// These don't count calls to [`LocalRoot::sync`](crate::LocalRoot::sync), because gander
/// also syncs in the background and callers can share a sync.
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub worked: u64,
    pub failed: u64,
    // <llm-prose>
    /// Successful crawls (syncs that read the whole tree), by reason.
    // </llm-prose>
    pub crawls: BTreeMap<CrawlReason, u64>,
    // <llm-prose>
    /// The last successful sync.
    // </llm-prose>
    pub last: Option<PastSync>,
    pub last_crawl: Option<PastSync>,
    // <llm-prose>
    /// Duration of the slowest successful sync.
    // </llm-prose>
    pub slowest: Option<Duration>,
    pub running_for: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PastSync {
    pub ended_ago: Duration,
    // <llm-prose>
    /// Includes time spent waiting for events.
    // </llm-prose>
    pub took: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PastLoss {
    pub reason: LossReason,
    pub noticed_ago: Duration,
}

// <llm-prose>
/// Path counts for a view, excluding hidden paths.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewSize {
    // <llm-prose>
    /// All non-directory paths.
    // </llm-prose>
    pub files: usize,
    // <llm-prose>
    /// Includes the root, unless it's hidden.
    // </llm-prose>
    pub directories: usize,
    // <llm-prose>
    /// Deleted paths that the view still remembers (see
    /// [`View::forgotten`](crate::view::View::forgotten)).
    // </llm-prose>
    pub deleted: usize,
}

// <llm-prose>
/// Status of a root's background checks: when gander last looked at its uncovered paths
/// (see [`Uncovered`]), and when it will next.
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckStatus {
    // <llm-prose>
    /// `None` until the root is crawled for the first time.
    // </llm-prose>
    pub last: Option<LastCheck>,
    // <llm-prose>
    /// Time until the next check is due, or zero while a check is running or waiting for
    /// another sync to finish.
    ///
    /// This is `None` when no check is scheduled, for one of these reasons:
    ///
    /// - Gander hasn't crawled the tree yet, so [`last`](Self::last) is also `None`.
    /// - The root has no uncovered paths. After lost events, a check is still scheduled
    ///   if a caller is waiting in [`WatchedRoot::wait`](crate::WatchedRoot::wait) or a
    ///   subscription.
    /// - No caller has used the root since the last check, and no caller is waiting in
    ///   [`WatchedRoot::wait`](crate::WatchedRoot::wait) or a subscription.
    /// - Syncs are failing.
    // </llm-prose>
    pub next_due_in: Option<Duration>,
    // <llm-prose>
    /// Minimum pause between the end of one check and the start of the next, except after
    /// lost events. It increases when checks take longer.
    // </llm-prose>
    pub pause: Duration,
}

// <llm-prose>
/// The last successful check, or the last crawl if it happened later. A crawl triggered
/// only because the root itself changed doesn't count.
// </llm-prose>
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastCheck {
    // <llm-prose>
    /// How long ago the check started. Changes made after that point may have been
    /// missed.
    // </llm-prose>
    pub started_ago: Duration,
    pub ended_ago: Duration,
    // <llm-prose>
    /// Time spent looking at the tree, excluding time spent waiting for events or a
    /// thread.
    // </llm-prose>
    pub took: Duration,
}

// <llm-prose>
/// Once [`lost_request_blocks`] reaches this limit, no more roots can be watched.
// </llm-prose>
pub const LOST_REQUEST_LIMIT: usize = watchgoose_sys::LOST_REQUEST_LIMIT;

// <llm-prose>
/// Returns the process-wide count of Windows event requests that haven't ended after
/// their root stopped being watched.
///
/// Some of these requests may never end. Each holds 1 MiB of memory that can't be freed
/// while Windows may still write to it. Once the count reaches [`LOST_REQUEST_LIMIT`], no
/// more roots can be watched until some requests end or the process restarts.
///
/// The count is normally 0, or briefly higher right after a watch ends. Long-running
/// programs should warn if it stays above 0. On other operating systems, this always
/// returns 0.
// </llm-prose>
pub fn lost_request_blocks() -> usize {
    watchgoose_sys::lost_request_blocks()
}
