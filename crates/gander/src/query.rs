// SPDX-License-Identifier: MPL-2.0

use crate::{
    clock::Clock,
    filter::Filter,
    path_state::PathState,
    reasons::{CrawlReason, Uncovered},
    sync::{SyncMode, UnreadablePath},
    view::View,
};
use std::{collections::BTreeMap, time::Duration};
use watchgoose_core::{
    path::RelPath,
    stat::Stat,
    store::{History, State},
};

// <llm-prose>
/// Parameters for [`WatchedRoot::query`](crate::WatchedRoot::query). By default, a query
/// returns every path after syncing with [`SyncMode::Normal`].
// </llm-prose>
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    // <llm-prose>
    /// A clock from an earlier result, to return only what changed after it.
    ///
    /// If this is `None`, or if gander can't tell what changed after it (see
    /// [`Changes`]), `on_fresh` decides the result (every matching path by default).
    // </llm-prose>
    pub since: Option<Clock>,
    // <llm-prose>
    /// How to sync the view before running the query. See [`SyncMode`].
    // </llm-prose>
    pub sync: SyncMode,
    // <llm-prose>
    /// Allows reusing an earlier sync instead of syncing again. `None` requires a new
    /// sync.
    ///
    /// An earlier sync qualifies if it succeeded, was at least as thorough as `sync`, and
    /// started at most this long before the query. If a later sync failed halfway, the
    /// query syncs again. When an earlier sync is reused, the result is only sure to
    /// include changes that finished before that sync started.
    // </llm-prose>
    pub max_age: Option<Duration>,
    // <llm-prose>
    /// Which paths to report.
    // </llm-prose>
    pub filter: Filter,
    // <llm-prose>
    /// What to return for a fresh result, when `since` is `None` or gander can't build a
    /// delta from it. See [`Changes`] for when that happens.
    // </llm-prose>
    pub on_fresh: OnFresh,
    // <llm-prose>
    /// How long a query may take, including the sync, before failing with
    /// [`Error::TimedOut`](crate::Error::TimedOut). `None` means no limit.
    ///
    /// After a timeout, the sync continues in the background, so a later query can be
    /// faster. The call can overrun by the time spent compiling the filter's globs.
    // </llm-prose>
    pub timeout: Option<Duration>,
}

// <llm-prose>
/// What a query returns when it can't build a delta from [`Query::since`].
// </llm-prose>
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnFresh {
    // <llm-prose>
    /// Returns every matching path as [`Changes::Fresh`].
    // </llm-prose>
    #[default]
    ListFiles,
    // <llm-prose>
    /// Returns [`Changes::FreshWithoutFiles`] without listing paths. Use this if you scan
    /// the tree yourself, because the list can be very long.
    // </llm-prose>
    OmitFiles,
}

// <llm-prose>
/// The result returned by [`WatchedRoot::query`](crate::WatchedRoot::query) and
/// [`Subscription::next`](crate::Subscription::next).
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryResult {
    // <llm-prose>
    /// The clock for this result. Pass it as [`Query::since`] to get only later changes.
    // </llm-prose>
    pub clock: Clock,
    // <llm-prose>
    /// The delta since [`Query::since`], or a fresh result.
    // </llm-prose>
    pub changes: Changes,
    // <llm-prose>
    /// `true` if [`WatchOptions::ignore`](crate::WatchOptions::ignore) hides the root (so
    /// `changes` can't list it) and the root's own metadata or the names directly in it
    /// may have changed since [`Query::since`].
    ///
    /// This is about names created, removed, or renamed directly in the root, not changes
    /// to the entries themselves (such as writing to a file directly in the root). A name
    /// directly in the root may have come and gone without gander knowing which one, so
    /// list the root too if you inspect files yourself.
    // </llm-prose>
    pub has_unnamed_root_changes: bool,
    // <llm-prose>
    /// Counts of _uncovered_ paths in the root by reason, including hidden paths and
    /// paths the filter leaves out.
    ///
    /// Query time depends on these counts, and [`SyncMode`] explains which changes to
    /// uncovered paths can be missing until a background check runs. For a directory,
    /// that includes changes to files directly in it.
    // </llm-prose>
    pub uncovered: BTreeMap<Uncovered, usize>,
    // <llm-prose>
    /// Paths gander couldn't read, such as a directory it lacks permission to list.
    ///
    /// Because files below an unreadable path can be missing, it's listed even if it
    /// doesn't match the filter. Paths with
    /// [`Visibility::Hidden`](crate::Visibility::Hidden) are listed too, since paths
    /// below them may not be hidden. Paths with
    /// [`Visibility::HiddenWithContents`](crate::Visibility::HiddenWithContents) aren't.
    ///
    /// An empty list doesn't mean nothing is missing, because there can still be
    /// uncovered paths.
    // </llm-prose>
    pub unreadable: Vec<UnreadablePath>,
    // <llm-prose>
    /// Why the last sync crawled (read the whole tree), or `None` if it didn't.
    ///
    /// If results keep reporting `EventsLost`, every query is slow, so fix what the
    /// [`LossReason`](crate::LossReason) points to. For example, `EventsDropped` on Linux
    /// means the inotify queue overflowed, and the `fs.inotify.max_queued_events` sysctl
    /// sets its size.
    // </llm-prose>
    pub crawl: Option<CrawlReason>,
    // <llm-prose>
    /// Set if events were or may have been lost and gander hasn't crawled since, and
    /// `None` otherwise.
    ///
    /// This is a sync's clock: the loss can have missed only changes that finished after
    /// that sync started. (On macOS, late events mean it can also have missed an older
    /// change.)
    ///
    /// A query that runs its own sync normally gets `None`, because that sync crawls
    /// after a loss.
    // </llm-prose>
    pub events_lost_since: Option<Clock>,
}

// <llm-prose>
/// The paths returned in a [`QueryResult`]. The root appears like any other path, with an
/// empty path.
///
/// A `Fresh` result lists every matching path, and you should replace your state with it.
/// A query returns a fresh result when:
///
/// - `since` is `None`,
/// - the clock is from another watch, such as one that has ended,
/// - gander has forgotten some paths deleted since the clock, or
/// - events were lost after the clock, so gander can't tell what came and went.
///
/// With [`OnFresh::OmitFiles`], the query returns
/// [`FreshWithoutFiles`](Self::FreshWithoutFiles) instead.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Changes {
    // <llm-prose>
    /// Every path that matches the filter.
    // </llm-prose>
    Fresh { files: Vec<FileState> },
    // <llm-prose>
    /// A fresh result without the path list, returned when [`Query::on_fresh`] is
    /// [`OnFresh::OmitFiles`].
    ///
    /// Anything in the root may have changed, so read the tree yourself. Because the
    /// result's clock predates your scan, a later query with it also reports changes made
    /// while you read.
    // </llm-prose>
    FreshWithoutFiles,
    // <llm-prose>
    /// What changed since the query's clock, in no particular order.
    // </llm-prose>
    Delta {
        // <llm-prose>
        /// Created or changed paths that now match the filter. When gander can't rule out
        /// a change, it reports one, so a path can appear here with the same state as
        /// before.
        // </llm-prose>
        changed: Vec<FileState>,
        // <llm-prose>
        /// Changed paths that are now gone, unreachable, or excluded by the filter.
        ///
        /// A path here may still exist. When a directory becomes unreadable, known paths
        /// below it appear with [`RemovalReason::Unreachable`], so check the reason
        /// before deleting your own data (such as a backup file). A
        /// [`Fresh`](Self::Fresh) result has no `removed` list and leaves these paths
        /// out. [`QueryResult::unreadable`] lists the unreadable directories in both
        /// cases.
        ///
        /// A path can appear here even though no earlier result included it, for example
        /// if it was created and deleted after the clock. Don't ignore it if you also
        /// read files yourself, since you may have seen it in between. For the same
        /// reason, a path can be listed again even after an earlier result reported it
        /// gone.
        // </llm-prose>
        removed: Vec<RemovedPath>,
    },
}

impl Changes {
    // <llm-prose>
    /// Returns `true` if this is an empty `Delta`.
    ///
    /// A `Fresh` result with no files returns `false`, because you still have to replace
    /// your state with it. [`FreshWithoutFiles`](Self::FreshWithoutFiles) returns `false`
    /// too, because anything can have changed.
    ///
    /// Other fields of [`QueryResult`] can still matter. This ignores:
    ///
    /// - [`unreadable`](QueryResult::unreadable), paths gander can't read.
    /// - [`events_lost_since`](QueryResult::events_lost_since), indicating changes may be
    ///   missing.
    /// - [`has_unnamed_root_changes`](QueryResult::has_unnamed_root_changes), for changes
    ///   to a hidden root's own metadata, or names created, removed, or renamed directly
    ///   in it.
    ///
    /// The clock is new too, so use it for the next query or wait.
    // </llm-prose>
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Fresh { .. } | Self::FreshWithoutFiles => false,
            Self::Delta { changed, removed } => changed.is_empty() && removed.is_empty(),
        }
    }
}

// <llm-prose>
/// A path that exists and matches the filter.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileState {
    pub path: RelPath,
    pub state: PathState,
    // <llm-prose>
    /// The clock of the sync that first found the path. It resets if gander sees the path
    /// deleted and recreated, or replaced by another kind of file (such as a directory
    /// where a file was).
    // </llm-prose>
    pub created: Clock,
    // <llm-prose>
    /// The clock of the sync that found the latest change to the path.
    // </llm-prose>
    pub changed: Clock,
}

impl FileState {
    pub(crate) fn new(
        view: &View,
        path: RelPath,
        state: State,
        history: History,
    ) -> Self {
        Self {
            path,
            state: PathState::new(state),
            created: view.clock_at(history.created),
            changed: view.clock_at(history.changed),
        }
    }
}

// <llm-prose>
/// A path in `Changes::Delta`'s `removed` list. It isn't necessarily deleted, and
/// `reason` says why it's listed.
///
/// If a path existed only between two syncs, `created` and `changed` are both the clock
/// of the sync that found out.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedPath {
    pub path: RelPath,
    pub reason: RemovalReason,
    pub created: Clock,
    pub changed: Clock,
}

impl RemovedPath {
    pub(crate) fn new(
        view: &View,
        path: RelPath,
        reason: RemovalReason,
        history: History,
    ) -> Self {
        Self {
            path,
            reason,
            created: view.clock_at(history.created),
            changed: view.clock_at(history.changed),
        }
    }
}

// <llm-prose>
/// Why a `Changes::Delta` lists a path in `removed`.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovalReason {
    // <llm-prose>
    /// Nothing exists at the path.
    // </llm-prose>
    Gone {
        // <llm-prose>
        /// The path's metadata from gander's last read, or `None` if that read failed or
        /// the path disappeared before gander could read it.
        // </llm-prose>
        last_known: Option<Stat>,
    },
    // <llm-prose>
    /// Gander can't read a directory above the path, so the path may still exist. Once
    /// gander can read the directory again, a later result says whether it does.
    // </llm-prose>
    Unreachable { last_known: Option<Stat> },
    // <llm-prose>
    /// The path exists, but doesn't match the filter.
    // </llm-prose>
    Filtered { stat: Stat },
}
