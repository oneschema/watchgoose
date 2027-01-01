// SPDX-License-Identifier: MPL-2.0

pub use watchgoose_core::uncovered::LookedAtBy;
use watchgoose_core::{engine, errno::Errno, platform, uncovered};

// <llm-prose>
/// Why a path is _uncovered_, meaning the operating system doesn't report every change to
/// it.
///
/// Queries with the default sync mode look at uncovered paths, so their results are
/// right. The exceptions are [`Unsettled`](Self::Unsettled),
/// [`Unregistered`](Self::Unregistered), and
/// [`UnreportedDeletes`](Self::UnreportedDeletes), which come from operating system
/// defects. Only background checks look at those paths, so a query can miss a change to
/// them until the next check.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Uncovered {
    // <llm-prose>
    /// Watching the path failed with this error. For example:
    ///
    /// - `ENOSPC` on Linux: the `fs.inotify.max_user_watches` limit is reached.
    /// - `EAGAIN` on illumos: the event port is at or near `process.max-port-events`.
    // </llm-prose>
    Refused(Errno),
    // <llm-prose>
    /// The path is on a file system gander doesn't recognize or that can change without
    /// generating events, such as NFS or FUSE. On macOS, a directory on a different
    /// volume from the root can have this reason too.
    // </llm-prose>
    NoEvents,
    // <llm-prose>
    /// Gander couldn't read the path's metadata or list the directory.
    // </llm-prose>
    Unreadable,
    // <llm-prose>
    /// The file has several hard links, or had several while at this path. An event names
    /// only the link that was used.
    // </llm-prose>
    SeveralLinks,
    // <llm-prose>
    /// Something is mounted below the root at this path, where events don't report every
    /// change. Only Linux uses this reason.
    // </llm-prose>
    MountPoint,
    // <llm-prose>
    /// Gander started watching the path, but a change already in progress then may not
    /// generate an event. Only illumos uses this reason, and it can take a long time to
    /// clear, or never clear.
    // </llm-prose>
    Unsettled,
    // <llm-prose>
    /// Gander doesn't keep this directory open, for example because
    /// [`DirectoryFds`](crate::DirectoryFds) allows no more. In directories that aren't
    /// open, macOS misses some file deletions. Only macOS uses this reason.
    // </llm-prose>
    Unregistered,
    // <llm-prose>
    /// Entries in this directory kept disappearing during a sync, so gander lists it
    /// again in a later sync.
    // </llm-prose>
    KeepsChanging,
    // <llm-prose>
    /// The directory is on a Windows volume where a name can be deleted without an event,
    /// as on ReFS when there is another open file handle to the file being deleted. Only
    /// Windows uses this reason, for every directory on a non-NTFS file system.
    // </llm-prose>
    UnreportedDeletes,
    // <llm-prose>
    /// A reason name from a newer daemon that this version doesn't recognize.
    // </llm-prose>
    Other(String),
}

impl Uncovered {
    // <llm-prose>
    /// Returns whether queries and checks both look at this path, or only checks. For
    /// [`Other`](Self::Other), we can't know, so this returns [`LookedAtBy::OnlyChecks`],
    /// which promises less.
    // </llm-prose>
    pub fn looked_at_by(&self) -> LookedAtBy {
        match self {
            Self::Refused(_)
            | Self::NoEvents
            | Self::Unreadable
            | Self::SeveralLinks
            | Self::MountPoint
            | Self::KeepsChanging => LookedAtBy::QueriesAndChecks,
            Self::Unsettled
            | Self::Unregistered
            | Self::UnreportedDeletes
            | Self::Other(_) => LookedAtBy::OnlyChecks,
        }
    }
}

impl From<uncovered::Uncovered> for Uncovered {
    fn from(reason: uncovered::Uncovered) -> Self {
        match reason {
            uncovered::Uncovered::Refused(error) => Self::Refused(error),
            uncovered::Uncovered::NoEvents => Self::NoEvents,
            uncovered::Uncovered::Unreadable => Self::Unreadable,
            uncovered::Uncovered::SeveralLinks => Self::SeveralLinks,
            uncovered::Uncovered::MountPoint => Self::MountPoint,
            uncovered::Uncovered::Unsettled => Self::Unsettled,
            uncovered::Uncovered::Unregistered => Self::Unregistered,
            uncovered::Uncovered::KeepsChanging => Self::KeepsChanging,
            uncovered::Uncovered::UnreportedDeletes => Self::UnreportedDeletes,
        }
    }
}

// <llm-prose>
/// Why a sync crawled (read the whole tree).
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum CrawlReason {
    // <llm-prose>
    /// No sync had crawled the tree successfully yet.
    // </llm-prose>
    FirstSync,
    // <llm-prose>
    /// A caller requested a crawl with [`SyncMode::Crawl`](crate::SyncMode::Crawl).
    // </llm-prose>
    Requested,
    // <llm-prose>
    /// Events may have been lost.
    // </llm-prose>
    EventsLost(LossReason),
    // <llm-prose>
    /// The root was replaced with another directory, or its owner, group, permissions, or
    /// ACL may have changed, which can affect which files below it gander can read.
    // </llm-prose>
    RootChanged,
    // <llm-prose>
    /// A reason name from a newer daemon that this version doesn't recognize.
    // </llm-prose>
    Other(String),
}

impl From<engine::CrawlReason> for CrawlReason {
    fn from(reason: engine::CrawlReason) -> Self {
        match reason {
            engine::CrawlReason::FirstSync => Self::FirstSync,
            engine::CrawlReason::Requested => Self::Requested,
            engine::CrawlReason::EventsLost(reason) => Self::EventsLost(reason.into()),
            engine::CrawlReason::RootChanged => Self::RootChanged,
        }
    }
}

// <llm-prose>
/// Why events may be missing, forcing gander to crawl again. Variants are ordered so that
/// later ones can hide more changes than earlier ones.
// </llm-prose>
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum LossReason {
    // <llm-prose>
    /// On macOS, so many events arrived that a sync stopped waiting for the latest ones
    /// and crawled instead. No events are lost.
    // </llm-prose>
    TooManyEvents,
    // <llm-prose>
    /// The latest events didn't arrive in time. Only macOS uses this reason.
    // </llm-prose>
    TimedOut,
    // <llm-prose>
    /// Gander can't tell whether the kernel dropped events, because reading the data that
    /// reports drops failed with this error. This happens only on illumos, for example in
    /// a chroot.
    // </llm-prose>
    LossUnknown(Errno),
    // <llm-prose>
    /// Reading the events failed with this error.
    // </llm-prose>
    SystemCall(Errno),
    // <llm-prose>
    /// The illumos kernel failed to allocate memory for an event or for watching a file.
    /// Another process can be the cause.
    // </llm-prose>
    OutOfMemory,
    // <llm-prose>
    /// Too many events were queued and some were dropped. On macOS, this also includes
    /// other cases where the system requests a rescan of the whole tree.
    // </llm-prose>
    EventsDropped,
    // <llm-prose>
    /// Events named more paths than gander keeps for one sync.
    // </llm-prose>
    TooManyPaths,
    // <llm-prose>
    /// A reason name from a newer daemon that this version doesn't recognize.
    // </llm-prose>
    Other(String),
}

impl From<platform::LossReason> for LossReason {
    fn from(reason: platform::LossReason) -> Self {
        match reason {
            platform::LossReason::TooManyEvents => Self::TooManyEvents,
            platform::LossReason::TimedOut => Self::TimedOut,
            platform::LossReason::LossUnknown(error) => Self::LossUnknown(error),
            platform::LossReason::SystemCall(error) => Self::SystemCall(error),
            platform::LossReason::OutOfMemory => Self::OutOfMemory,
            platform::LossReason::EventsDropped => Self::EventsDropped,
            platform::LossReason::TooManyPaths => Self::TooManyPaths,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_agrees_about_who_looks_at_a_path() {
        for reason in [
            uncovered::Uncovered::Refused(Errno::from_unix(28)),
            uncovered::Uncovered::NoEvents,
            uncovered::Uncovered::Unreadable,
            uncovered::Uncovered::SeveralLinks,
            uncovered::Uncovered::MountPoint,
            uncovered::Uncovered::Unsettled,
            uncovered::Uncovered::Unregistered,
            uncovered::Uncovered::KeepsChanging,
            uncovered::Uncovered::UnreportedDeletes,
        ] {
            assert_eq!(Uncovered::from(reason).looked_at_by(), reason.looked_at_by());
        }
    }
}
